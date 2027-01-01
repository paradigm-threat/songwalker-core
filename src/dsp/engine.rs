//! Audio Engine — renders an EventList to audio samples.
//!
//! The engine manages voices, processes events at the correct sample offsets,
//! and produces interleaved stereo f32 output. Supports oscillator synthesis,
//! sample-based playback, and composite instruments via the preset registry.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;

use crate::compiler::{EditorOrigin, Effect, EndMode, EventKind, EventList, InstrumentConfig, TrackParameter};
use super::automation::Automation;
use super::track_automation::{TrackAutomation, VoiceFilter};

use super::chorus::Chorus;
use super::anticipation::{DEFAULT_HORIZON, MAX_PRECURSOR_SECONDS, Notice, Precursor};
use super::composite::{CompositeInstrument, CompositeVoice};
use super::compressor::Compressor;
use super::delay::Delay;
use super::mixer::Mixer;
use super::reverb::Reverb;
use super::sampler::{Sampler, SamplerVoice};
use super::voice::Voice;
use super::vocal::{PreparedVoice, VocalVoice};
use crate::vocal::VocalOverlap;

mod phrase_schedule;
use phrase_schedule::PhraseSchedule;

/// A registered preset — either a sampler or a composite instrument.
#[derive(Debug, Clone)]
pub enum RegisteredPreset {
    Sampler(Sampler),
    Phrase(super::phrase::Engine),
    Composite(CompositeInstrument),
}

#[derive(Clone)]
struct ChipVoice {
    buffer: Arc<crate::chip::ChipBuffer>,
    cursor: f64,
    step: f64,
    velocity: f64,
    gate: bool,
    released: bool,
    release_sample: usize,
    chip_id: Option<usize>,
    fade: f64,
}

impl ChipVoice {
    fn start(
        buffer: Arc<crate::chip::ChipBuffer>,
        frequency: f64,
        velocity: f64,
        gate: bool,
        release_sample: usize,
        chip_id: Option<usize>,
    ) -> Self {
        let step = if buffer.pitched {
            (frequency / buffer.root_hz.max(1.0)).clamp(0.03125, 32.0)
        } else {
            1.0
        };
        Self {
            buffer,
            cursor: 0.0,
            step,
            velocity: velocity.clamp(0.0, 1.0),
            gate,
            released: false,
            release_sample,
            chip_id,
            fade: 1.0,
        }
    }

    fn next_sample(&mut self, bend: f64) -> (f64, f64) {
        let frames = self.buffer.left.len();
        if frames == 0 || self.fade <= 0.0 {
            return (0.0, 0.0);
        }
        if self.cursor >= frames as f64 {
            if let Some(start) = self.buffer.loop_start.filter(|start| *start < frames) {
                let span = (frames - start).max(1) as f64;
                self.cursor = start as f64 + (self.cursor - start as f64) % span;
            } else {
                return (0.0, 0.0);
            }
        }
        let index = self.cursor.floor() as usize;
        let frac = self.cursor - index as f64;
        let next = (index + 1).min(frames - 1);
        let left = f64::from(self.buffer.left[index]) * (1.0 - frac) + f64::from(self.buffer.left[next]) * frac;
        let right = f64::from(self.buffer.right[index]) * (1.0 - frac) + f64::from(self.buffer.right[next]) * frac;
        self.cursor += self.step * if self.buffer.pitched && bend != 0.0 { (bend / 12.0).exp2() } else { 1.0 };
        if self.released {
            self.fade -= 0.002;
        }
        let gain = self.velocity * self.fade.max(0.0);
        (left * gain, right * gain)
    }

    fn note_off(&mut self) {
        if self.gate {
            self.released = true;
        }
    }

    fn stop(&mut self) {
        self.fade = 0.0;
        self.released = true;
    }

    fn finished(&self) -> bool {
        self.fade <= 0.0
            || (self.cursor >= self.buffer.left.len() as f64 && self.buffer.loop_start.is_none())
    }
}

/// A unified voice that can be an oscillator, sampler, or composite.
#[derive(Clone)]
enum ActiveVoice {
    Oscillator(Voice),
    Sampler(SamplerVoice),
    Vocal(Box<VocalVoice>),
    Chip(ChipVoice),
    /// Composite voice: multiple sub-voices that play together.
    /// The usize is the release_sample for the composite group.
    Composite(Vec<CompositeVoice>, usize),
}

impl ActiveVoice {
    fn next_sample(&mut self, bend: f64) -> f64 {
        match self {
            ActiveVoice::Oscillator(v) => v.next_sample_bent(bend * 100.0),
            ActiveVoice::Sampler(v) => v.next_sample_bent((bend / 12.0).exp2()),
            ActiveVoice::Vocal(v) => v.next(),
            ActiveVoice::Chip(v) => v.next_sample(bend).0,
            ActiveVoice::Composite(voices, _) => {
                let mut sum = 0.0;
                for v in voices.iter_mut() {
                    sum += v.next_sample_bent(bend);
                }
                // Normalize by number of voices to prevent clipping
                if voices.len() > 1 {
                    sum / voices.len() as f64
                } else {
                    sum
                }
            }
        }
    }

    fn note_off(&mut self) {
        match self {
            ActiveVoice::Oscillator(v) => v.note_off(),
            ActiveVoice::Sampler(v) => v.note_off(),
            ActiveVoice::Vocal(_) => {},
            ActiveVoice::Chip(v) => v.note_off(),
            ActiveVoice::Composite(voices, _) => {
                for v in voices.iter_mut() {
                    v.note_off();
                }
            }
        }
    }

    fn is_finished(&self) -> bool {
        match self {
            ActiveVoice::Oscillator(v) => v.is_finished(),
            ActiveVoice::Sampler(v) => v.is_finished(),
            ActiveVoice::Vocal(v) => v.finished(),
            ActiveVoice::Chip(v) => v.finished(),
            ActiveVoice::Composite(voices, _) => voices.iter().all(|v| v.is_finished()),
        }
    }

    fn release_sample(&self) -> usize {
        match self {
            ActiveVoice::Oscillator(v) => v.release_sample,
            ActiveVoice::Sampler(v) => v.release_sample,
            ActiveVoice::Vocal(_) => usize::MAX,
            ActiveVoice::Chip(v) => v.release_sample,
            ActiveVoice::Composite(_, rs) => *rs,
        }
    }
}

/// Parse a note name (e.g. "C4", "F#3", "Bb5") into a MIDI note number.
pub fn note_to_midi(note: &str) -> Option<i32> {
    let bytes = note.as_bytes();
    if bytes.is_empty() {
        return None;
    }

    // Parse note name (A-G)
    let name = bytes[0] as char;
    let base_semitone = match name {
        'C' => 0,
        'D' => 2,
        'E' => 4,
        'F' => 5,
        'G' => 7,
        'A' => 9,
        'B' => 11,
        _ => return None,
    };

    let mut idx = 1;
    let mut semitone = base_semitone;

    // Parse accidental
    if idx < bytes.len() {
        match bytes[idx] as char {
            '#' => {
                semitone += 1;
                idx += 1;
            }
            'b' => {
                semitone -= 1;
                idx += 1;
            }
            _ => {}
        }
    }

    // Parse octave number
    let octave_str = &note[idx..];
    let octave: i32 = octave_str.parse().ok()?;

    // MIDI note number: C4 = 60
    octave
        .checked_add(1)?
        .checked_mul(12)?
        .checked_add(semitone)
}

/// Convert a MIDI note number to frequency using the given tuning pitch.
///
/// `tuning_pitch` is the frequency of A4 (MIDI 69). Default is 440.0 Hz.
/// Formula: `tuning_pitch * 2^((midi - 69) / 12)`
pub fn midi_to_frequency(midi: i32, tuning_pitch: f64) -> f64 {
    tuning_pitch * (2.0_f64).powf((midi as f64 - 69.0) / 12.0)
}

/// Note-to-frequency conversion matching the JS `noteToFrequency`.
///
/// Uses the standard A4 = 440 Hz tuning. For custom tuning, use
/// `note_to_midi()` + `midi_to_frequency()`.
pub fn note_to_frequency(note: &str) -> Option<f64> {
    note_to_frequency_with_tuning(note, 440.0)
}

/// Note-to-frequency conversion with configurable tuning pitch.
///
/// `tuning_pitch` is the frequency of A4. Common values: 440.0, 432.0.
pub fn note_to_frequency_with_tuning(note: &str, tuning_pitch: f64) -> Option<f64> {
    let midi = note_to_midi(note)?;
    Some(midi_to_frequency(midi, tuning_pitch))
}

/// Convert a frequency back to the nearest MIDI note number.
///
/// Inverse of `midi_to_frequency`. Used for zone lookup when we only have
/// the computed frequency from a note name.
fn note_to_midi_from_freq(freq: f64, tuning_pitch: f64) -> u8 {
    let midi = 69.0 + 12.0 * (freq / tuning_pitch).log2();
    midi.round().clamp(0.0, 127.0) as u8
}

/// Scheduled voice event for the engine.
struct ScheduledNote {
    /// Sample offset when the note starts.
    start_sample: usize,
    /// Sample offset when the note should be released (gate off).
    release_sample: usize,
    frequency: f64,
    tuning_pitch: f64,
    gain: f64,
    velocity: f64,
    /// Instrument configuration for this note.
    instrument: InstrumentConfig,
    route: VoiceRoute,
    vocal: Option<PreparedVoice>,
    composite: Option<Arc<CompositeInstrument>>,
    automation: Option<Arc<TrackAutomation>>,
}

impl PartialEq for ScheduledNote {
    fn eq(&self, other: &Self) -> bool {
        self.start_sample == other.start_sample && self.release_sample == other.release_sample
            && self.frequency == other.frequency && self.tuning_pitch == other.tuning_pitch
            && self.gain == other.gain && self.velocity == other.velocity && self.instrument == other.instrument
            && self.route == other.route && self.vocal == other.vocal && self.automation == other.automation
    }
}

fn grouped_syllables(notes: &[ScheduledNote]) -> HashMap<usize, Vec<super::english::Phone>> {
    let mut unfinished = HashMap::<(usize, usize), Vec<usize>>::new();
    let mut prepared = HashMap::new();
    for (index, note) in notes.iter().enumerate() {
        if note.instrument.waveform == "silence" { continue; }
        let (Some(cue), Some(instrument)) = (&note.instrument.voice_cue, note.instrument.voice_id)
            else { continue };
        let key = (cue.call, instrument);
        if !cue.pitched {
            unfinished.remove(&key);
        } else if cue.text.ends_with('-') {
            unfinished.entry(key).or_default().push(index);
        } else if let Some(mut parts) = unfinished.remove(&key) {
            parts.push(index);
            let words: Vec<&str> = parts.iter().map(|&part| {
                notes[part].instrument.voice_cue.as_ref().expect("voice cue").text.as_str()
            }).collect();
            if let Some(syllables) = super::english::pronounce_syllables(&words) {
                prepared.extend(parts.into_iter().zip(syllables));
            }
        }
    }
    prepared
}

fn prepare_vocals(notes: &mut [ScheduledNote], rate: f64) {
    let mut syllables = grouped_syllables(notes);
    let mut latest = HashMap::new();
    for index in 0..notes.len() {
        let note = &notes[index];
        if note.instrument.waveform == "silence" { continue; }
        let (Some(cue), Some(settings), Some(instrument)) = (
            &note.instrument.voice_cue, note.instrument.voice, note.instrument.voice_id,
        ) else { continue; };
        let pitch = cue.pitched.then_some(note.frequency);
        let length = note.release_sample - note.start_sample;
        let mut plan = match syllables.remove(&index) {
            Some(phones) => PreparedVoice::from_phones(&cue.text, &phones, settings, pitch, length, rate),
            None => PreparedVoice::new(&cue.text, settings, pitch, length, rate),
        };
        if cue.pitched && settings.overlap != VocalOverlap::Polyphonic && plan.frames > 0 {
            let key = (cue.call, instrument);
            let previous: Option<usize> = latest.insert(key, index);
            if let Some(prior) = previous {
                let older = &notes[prior];
                if older.start_sample < note.start_sample && older.release_sample > note.start_sample {
                    plan.previous = Some(prior);
                    plan.bend_frames = (older.release_sample - note.start_sample).min(note.release_sample - note.start_sample);
                    plan.hold = settings.overlap == VocalOverlap::Hold;
                }
            }
        }
        notes[index].vocal = Some(plan);
    }
}

#[derive(Debug, Clone)]
enum OrderedProcessor {
    Compressor(Compressor),
    Sidechain(Compressor, Option<usize>),
    Delay(Delay),
    Reverb(Reverb),
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct VoiceRoute {
    placement: Option<usize>,
    instrument: Option<usize>,
    effects: Option<usize>,
    send: Option<usize>,
}

#[derive(Clone, PartialEq)]
struct MonitorMix {
    audition: Option<HashSet<usize>>,
    muted: HashSet<usize>,
    backing: f64,
}

impl Default for MonitorMix {
    fn default() -> Self {
        Self { audition: None, muted: HashSet::new(), backing: 0.0 }
    }
}

impl MonitorMix {
    fn gain(&self, route: VoiceRoute) -> f64 {
        if route.instrument.is_some_and(|id| self.muted.contains(&id)) {
            0.0
        } else if self.audition.as_ref().is_some_and(|selected| {
            !route.placement.is_some_and(|id| selected.contains(&id))
        }) {
            self.backing
        } else {
            1.0
        }
    }
}

#[derive(Clone)]
struct RoutedVoice {
    voice: ActiveVoice,
    instance: usize,
    route: VoiceRoute,
    note_gain: f64,
    gain: f64,
    target: f64,
    ramp_frames: usize,
    automation: Option<Arc<TrackAutomation>>,
    filter: Option<VoiceFilter>,
    sample_rate: f64,
}

impl RoutedVoice {
    fn chip_id(&self) -> Option<usize> {
        match &self.voice {
            ActiveVoice::Chip(voice) => voice.chip_id,
            _ => None,
        }
    }

    fn next_frame(&mut self, frame: usize, overrides: &[(TrackParameter, f64)]) -> (f64, f64) {
        if self.ramp_frames > 0 {
            self.gain += (self.target - self.gain) / self.ramp_frames as f64;
            self.ramp_frames -= 1;
        }
        let mut values = self.automation.as_ref().map_or_else(Default::default, |curve| curve.at(frame));
        for &(parameter, value) in overrides {
            values.set(parameter, value);
        }
        if self.filter.is_none() && (values.cutoff.is_some() || values.resonance.is_some()) {
            self.filter = Some(VoiceFilter::new(self.sample_rate, &InstrumentConfig::default()));
        }
        let dry = match &mut self.voice {
            ActiveVoice::Chip(voice) => voice.next_sample(values.bend),
            _ => {
                let sample = self.voice.next_sample(values.bend);
                (sample, sample)
            }
        };
        let (left, right) = self.filter.as_mut().map_or(dry, |filter| filter.apply(dry, values));
        let gain = self.gain * values.gain();
        (left * gain, right * gain)
    }
}

/// Configuration for master effects applied to the final mix.
#[derive(Debug, Clone)]
pub struct MasterEffects {
    /// Delay effect configuration.
    pub delay: Option<DelayConfig>,
    /// Reverb effect configuration.
    pub reverb: Option<ReverbConfig>,
    /// Chorus effect configuration.
    pub chorus: Option<ChorusConfig>,
    /// Compressor configuration.
    pub compressor: Option<CompressorConfig>,
}

/// Configuration for the delay effect.
#[derive(Debug, Clone, Copy)]
pub struct DelayConfig {
    /// Delay time in seconds.
    pub time: f64,
    /// Feedback amount (0.0 to 1.0).
    pub feedback: f64,
    /// Dry/wet mix (0.0 to 1.0).
    pub mix: f64,
}

impl Default for DelayConfig {
    fn default() -> Self {
        Self {
            time: 0.25,
            feedback: 0.3,
            mix: 0.3,
        }
    }
}

/// Configuration for the reverb effect.
#[derive(Debug, Clone, Copy)]
pub struct ReverbConfig {
    /// Room size (0.0 to 1.0).
    pub room_size: f64,
    /// Damping (0.0 to 1.0).
    pub damping: f64,
    /// Dry/wet mix (0.0 to 1.0).
    pub mix: f64,
}

impl Default for ReverbConfig {
    fn default() -> Self {
        Self {
            room_size: 0.5,
            damping: 0.5,
            mix: 0.2,
        }
    }
}

/// Configuration for the chorus effect.
#[derive(Debug, Clone, Copy)]
pub struct ChorusConfig {
    /// LFO rate in Hz.
    pub rate: f64,
    /// Modulation depth in seconds.
    pub depth: f64,
    /// Dry/wet mix (0.0 to 1.0).
    pub mix: f64,
}

impl Default for ChorusConfig {
    fn default() -> Self {
        Self {
            rate: 1.5,
            depth: 0.002,
            mix: 0.3,
        }
    }
}

/// Configuration for the compressor effect.
#[derive(Debug, Clone, Copy)]
pub struct CompressorConfig {
    /// Threshold in dB.
    pub threshold: f64,
    /// Compression ratio.
    pub ratio: f64,
    /// Attack time in seconds.
    pub attack: f64,
    /// Release time in seconds.
    pub release: f64,
    /// Makeup gain in dB.
    pub makeup_gain: f64,
}

impl Default for CompressorConfig {
    fn default() -> Self {
        Self {
            threshold: -24.0,
            ratio: 4.0,
            attack: 0.003,
            release: 0.25,
            makeup_gain: 0.0,
        }
    }
}

impl Default for MasterEffects {
    fn default() -> Self {
        Self {
            delay: None,
            reverb: None,
            chorus: None,
            compressor: None,
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct StreamEffects {
    chorus: Option<Chorus>,
    delay: Option<Delay>,
    reverb: Option<Reverb>,
    compressor: Option<Compressor>,
    ordered: Vec<OrderedProcessor>,
    stereo: bool,
}

impl StreamEffects {
    fn for_score(score: &EventList, rate: f64, bpm: f64, room: Option<ReverbConfig>) -> Option<Self> {
        let mut effects = Self { chorus: None, delay: None, reverb: None, compressor: None, ordered: Vec::new(), stereo: false };
        let mut delay_mix = 0.0;
        let mut delay_seconds = 0.25;
        let mut delay_feedback = 0.25;
        for event in &score.events {
            let EventKind::SetProperty { target, value } = &event.kind else { continue };
            let Ok(value) = value.parse::<f64>() else { continue };
            match target.as_str() {
                "song.chorusMix" if (0.0..=1.0).contains(&value) && effects.chorus.is_none() && value > 0.0 => {
                    effects.chorus = Some(Chorus::with_params(rate, 0.4, 0.0012, value));
                }
                "song.delayMix" if (0.0..=1.0).contains(&value) => delay_mix = value,
                "song.delayBeats" if (0.03125..=4.0).contains(&value) => {
                    delay_seconds = (value * 60.0 / bpm).min(2.0);
                }
                "song.delayFeedback" if (0.0..=0.85).contains(&value) => delay_feedback = value,
                "song.roomMix" if room.is_none() && (0.0..=1.0).contains(&value)
                    && effects.reverb.is_none() && value > 0.0 => {
                    effects.reverb = Some(Reverb::with_params(rate, 0.5, 0.5, value));
                }
                "song.compressorThreshold" if (-60.0..=0.0).contains(&value) && effects.compressor.is_none() => {
                    let mut compressor = Compressor::new(rate);
                    compressor.threshold = value;
                    effects.compressor = Some(compressor);
                }
                _ => {}
            }
        }
        if delay_mix > 0.0 {
            effects.delay = Some(Delay::with_params(rate, delay_seconds, delay_seconds, delay_feedback, delay_mix));
        }
        if let Some(room) = room {
            effects.reverb = Some(Reverb::with_params(rate, room.room_size, room.damping, room.mix));
        }
        if effects.chorus.is_some() || effects.delay.is_some() || effects.reverb.is_some() || effects.compressor.is_some() {
            Some(effects)
        } else {
            None
        }
    }

    pub(crate) fn for_route(effects: &[Effect], rate: f64) -> Self {
        Self::for_buses(effects, rate, &HashMap::new())
    }

    fn for_buses(effects: &[Effect], rate: f64, buses: &HashMap<&str, usize>) -> Self {
        let ordered = effects.iter().map(|effect| match *effect {
            Effect::Compressor(settings) => OrderedProcessor::Compressor(settings.processor(rate)),
            Effect::Sidechain { ref bus, settings } =>
                OrderedProcessor::Sidechain(settings.processor(rate), buses.get(bus.as_str()).copied()),
            Effect::Delay { seconds, feedback, mix } => OrderedProcessor::Delay(
                Delay::with_params(rate, seconds, seconds, feedback, mix)),
            Effect::Reverb { room_size, damping, mix } => OrderedProcessor::Reverb(
                Reverb::with_params(rate, room_size, damping, mix)),
        }).collect();
        let stereo = effects.iter().any(|effect| matches!(effect, Effect::Compressor(_) | Effect::Sidechain { .. }));
        Self { chorus: None, delay: None, reverb: None, compressor: None, ordered, stereo }
    }

    pub(crate) fn process(&mut self, left: f32, right: f32) -> (f32, f32) {
        self.process_with_keys(left, right, |_| 0.0)
    }

    fn process_with_keys(&mut self, left: f32, right: f32, key: impl Fn(usize) -> f32) -> (f32, f32) {
        let mut frame = (left, right);
        if let Some(chorus) = &mut self.chorus { frame = chorus.process(frame.0, frame.1); }
        if let Some(delay) = &mut self.delay { frame = delay.process(frame.0, frame.1); }
        if let Some(reverb) = &mut self.reverb { frame = reverb.process(frame.0, frame.1); }
        if let Some(compressor) = &mut self.compressor { frame = compressor.process(frame.0, frame.1); }
        for effect in &mut self.ordered {
            frame = match effect {
                OrderedProcessor::Compressor(compressor) => compressor.process(frame.0, frame.1),
                OrderedProcessor::Sidechain(compressor, bus) =>
                    compressor.process_keyed(frame.0, frame.1, bus.map_or(0.0, &key)),
                OrderedProcessor::Delay(delay) => delay.process(frame.0, frame.1),
                OrderedProcessor::Reverb(reverb) => reverb.process(frame.0, frame.1),
            };
        }
        frame
    }

    fn clear(&mut self) {
        if let Some(chorus) = &mut self.chorus { chorus.clear(); }
        if let Some(delay) = &mut self.delay { delay.clear(); }
        if let Some(reverb) = &mut self.reverb { reverb.clear(); }
        if let Some(compressor) = &mut self.compressor { compressor.clear(); }
        for effect in &mut self.ordered {
            match effect {
                OrderedProcessor::Compressor(compressor) | OrderedProcessor::Sidechain(compressor, _) =>
                    compressor.clear(),
                OrderedProcessor::Delay(delay) => delay.clear(),
                OrderedProcessor::Reverb(reverb) => reverb.clear(),
            }
        }
    }

    fn has_tail(&self) -> bool {
        self.reverb.is_some() || self.delay.is_some()
    }
}

/// Stateful mono renderer for a finite event list. Output buffers are provided by the
/// caller so pausing and continuing does not rebuild the voices or allocate an entire song.
pub struct RenderCursor {
    peak_limiter: Option<super::peak_limiter::PeakLimiter>,
    engine: AudioEngine,
    scheduled: Arc<[ScheduledNote]>,
    precursors: Arc<[(Precursor, VoiceRoute)]>,
    phrases: PhraseSchedule,
    tuning_pitch: f64,
    total_samples: usize,
    position: usize,
    next_note: usize,
    voices: Vec<RoutedVoice>,
    monitor_mix: MonitorMix,
    mixer: Mixer,
    effects: Option<StreamEffects>,
    effect_settings: Vec<(String, String)>,
    automation: Option<Automation>,
    ordered_effect_settings: Vec<(u32, Vec<Effect>)>,
    track_effects: Vec<StreamEffects>,
    track_inputs: Vec<[(f64, f64); RenderCursor::BLOCK_SIZE]>,
    signal_inputs: Vec<[(f64, f64); RenderCursor::BLOCK_SIZE]>,
    signal_names: Vec<String>,
    returns: Vec<Option<(usize, f64)>>,
    return_settings: Vec<(String, f64, Vec<Effect>)>,
    live_placements: HashSet<usize>,
    live_values: Vec<(TrackParameter, f64)>,
    checkpoints: VecDeque<RenderCheckpoint>,
    loop_checkpoint: Option<RenderCheckpoint>,
    checkpoint_interval: usize,
}

#[derive(Clone)]
struct RenderCheckpoint {
    peak_limiter: Option<super::peak_limiter::PeakLimiter>,
    position: usize,
    next_note: usize,
    voices: Vec<RoutedVoice>,
    phrases: PhraseSchedule,
    effects: Option<StreamEffects>,
    automation: Option<Automation>,
    track_effects: Vec<StreamEffects>,
}

impl RenderCheckpoint {
    fn output_position(&self) -> usize {
        self.peak_limiter.as_ref().map_or(self.position, |limiter| limiter.output_position())
    }
}

impl RenderCursor {
    const BLOCK_SIZE: usize = 128;
    const MAX_CHECKPOINTS: usize = 32;

    pub fn position(&self) -> usize {
        self.peak_limiter.as_ref().map_or(self.position, |limiter| limiter.output_position())
    }

    pub(crate) fn peak_reduction_db(&self) -> f64 {
        self.peak_limiter.as_ref().map_or(0.0, |limiter| limiter.reduction_db())
    }

    pub fn spc_voice_peaks(&self) -> String {
        use serde_json::json;

        let frames: Vec<_> = self.voices.iter().filter_map(|routed| {
            let ActiveVoice::Chip(chip) = &routed.voice else { return None; };
            if chip.finished() { return None; }
            let peaks = crate::chip::voice_peaks(&chip.buffer.key, chip.cursor, self.engine.sample_rate)?;
            let gain = (chip.velocity * chip.fade * routed.gain).clamp(0.0, 1.0) as f32;
            Some(json!({
                "id": format!("chip-{}-{}", chip.chip_id.unwrap_or_default(), routed.instance),
                "peaks": peaks.map(|value| value * gain),
            }))
        }).take(16).collect();
        serde_json::Value::Array(frames).to_string()
    }

    pub fn remaining(&self) -> usize {
        self.total_samples - self.position()
    }

    /// Render up to the given buffer length and return the number of samples written.
    pub fn render_into(&mut self, output: &mut [f64]) -> usize {
        if self.peak_limiter.is_none() {
            return self.render_channels(output, None);
        }
        let mut right = [0.0; Self::BLOCK_SIZE];
        output.chunks_mut(Self::BLOCK_SIZE).map(|left| {
            let count = self.render_stereo_into(left, &mut right);
            for (left, right) in left[..count].iter_mut().zip(right) {
                *left = 0.5 * (*left + right);
            }
            count
        }).sum()
    }

    pub fn render_stereo_into(&mut self, left: &mut [f64], right: &mut [f64]) -> usize {
        let frames = left.len().min(right.len());
        let Some(limiter) = &self.peak_limiter else {
            return self.render_channels(&mut left[..frames], Some(&mut right[..frames]));
        };
        let frames = frames.min(self.remaining());
        if frames == 0 { return 0; }
        let prefill = limiter.prefill();
        let mut raw_left = [0.0; Self::BLOCK_SIZE];
        let mut raw_right = [0.0; Self::BLOCK_SIZE];
        let mut fed = 0;
        while fed < prefill + frames {
            let count = (prefill + frames - fed).min(Self::BLOCK_SIZE);
            let raw_frames = self.render_channels(&mut raw_left[..count], Some(&mut raw_right[..count]));
            raw_left[raw_frames..count].fill(0.0);
            raw_right[raw_frames..count].fill(0.0);
            let limiter = self.peak_limiter.as_mut().unwrap();
            for (&l, &r) in raw_left[..count].iter().zip(&raw_right[..count]) {
                let (l, r) = limiter.push((l, r));
                if fed >= prefill {
                    left[fed - prefill] = l;
                    right[fed - prefill] = r;
                }
                fed += 1;
            }
        }
        if self.checkpoints.back().map_or(self.position(), |saved| self.position().saturating_sub(saved.output_position()))
            >= self.checkpoint_interval {
            self.store_checkpoint();
        }
        frames
    }

    fn render_channels(&mut self, output: &mut [f64], mut right: Option<&mut [f64]>) -> usize {
        let target = self.position + output.len().min(self.total_samples - self.position);
        let start = self.position;
        while self.position < target {
            self.voices.retain(|voice| !voice.voice.is_finished());
            while let Some(note) = self.scheduled.get(self.next_note) {
                if note.start_sample > self.position {
                    break;
                }
                let gain = self.monitor_mix.gain(note.route) * note.gain;
                if note.instrument.chip.as_ref().is_some_and(|settings| settings.overlap == "retrigger") {
                    if let Some(id) = note.instrument.chip_id {
                        for voice in &mut self.voices {
                            if voice.chip_id() == Some(id) {
                                if let ActiveVoice::Chip(chip) = &mut voice.voice {
                                    chip.stop();
                                }
                            }
                        }
                    }
                }
                if let Some((seconds, group)) = note.instrument.glide.filter(|seconds| *seconds > 0.0)
                    .zip(note.instrument.glide_group)
                {
                    if let Some(index) = self.voices.iter().position(|voice| {
                        self.scheduled[voice.instance].instrument.glide_group == Some(group)
                            && matches!(voice.voice, ActiveVoice::Oscillator(_))
                    }) {
                        let previous = &mut self.voices[index];
                        if self.scheduled[previous.instance].start_sample == note.start_sample {
                            // The first onset at this beat wins on a monophonic instrument.
                            self.next_note += 1;
                            continue;
                        }
                        let overlap = previous.voice.release_sample().min(note.release_sample)
                            .saturating_sub(note.start_sample);
                        if overlap > 0 && previous.route == note.route {
                            if let ActiveVoice::Oscillator(voice) = &mut previous.voice {
                                voice.slide_to(note.frequency, overlap.min((seconds * self.engine.sample_rate) as usize));
                                voice.release_sample = note.release_sample;
                                previous.instance = self.next_note;
                                previous.note_gain = note.gain;
                                previous.target = gain;
                                previous.ramp_frames = Self::BLOCK_SIZE;
                                self.next_note += 1;
                                continue;
                            }
                        }
                        self.voices.remove(index);
                    }
                }
                let voice = if let Some(plan) = &note.vocal {
                    let mut plan = plan.clone();
                    let previous = plan.previous.and_then(|id| self.voices.iter().position(|voice| {
                        matches!(&voice.voice, ActiveVoice::Vocal(vocal) if vocal.id == id)
                    }));
                    if let Some(previous) = previous {
                        let previous_voice = &mut self.voices[previous];
                        if let ActiveVoice::Vocal(vocal) = &mut previous_voice.voice {
                            plan.start_hz = vocal.frequency();
                            if plan.hold {
                                vocal.retarget(&plan, self.next_note, note.velocity);
                                previous_voice.route = note.route;
                                previous_voice.automation = note.automation.clone();
                                previous_voice.note_gain = note.gain;
                                previous_voice.target = gain;
                                previous_voice.ramp_frames = Self::BLOCK_SIZE;
                                self.next_note += 1;
                                continue;
                            }
                        }
                        self.voices.remove(previous);
                    } else {
                        plan.start_hz = plan.target_hz;
                        plan.bend_frames = 0;
                    }
                    (self.voices.len() < self.engine.max_voices).then(|| {
                        ActiveVoice::Vocal(Box::new(VocalVoice::new(&plan, self.next_note, self.engine.sample_rate, note.velocity)))
                    })
                } else if self.voices.len() < self.engine.max_voices {
                    self.engine.start_voice(note)
                } else { None };
                if let Some(voice) = voice {
                    self.voices.push(RoutedVoice {
                        voice, instance: self.next_note, route: note.route, note_gain: note.gain, gain, target: gain, ramp_frames: 0,
                        automation: note.automation.clone(),
                        sample_rate: self.engine.sample_rate,
                        filter: (note.instrument.cutoff.is_some() || note.instrument.resonance.is_some()
                            || note.instrument.cutoff_envelope.is_some()
                            || note.automation.as_ref().is_some_and(|curve| curve.filters()))
                            .then(|| VoiceFilter::new(self.engine.sample_rate, &note.instrument)),
                    });
                }
                self.next_note += 1;
            }

            let next_checkpoint = self.position.saturating_add(
                self.checkpoint_interval - self.position % self.checkpoint_interval,
            );
            let mut end = target
                .min(self.position.saturating_add(Self::BLOCK_SIZE))
                .min(next_checkpoint);
            if let Some(next_write) = self.automation.as_mut().and_then(|state| state.advance(self.position)) {
                end = end.min(next_write);
            }
            if let Some(note) = self.scheduled.get(self.next_note) {
                end = end.min(note.start_sample);
            }
            for voice in &mut self.voices {
                let release = voice.voice.release_sample();
                if release == self.position {
                    voice.voice.note_off();
                    if let Some(filter) = &mut voice.filter {
                        filter.release();
                    }
                } else if release > self.position {
                    end = end.min(release);
                }
            }

            let count = end - self.position;
            self.mixer.clear(count);
            for input in self.track_inputs.iter_mut().chain(&mut self.signal_inputs) {
                input[..count].fill((0.0, 0.0));
            }
            for voice in &mut self.voices {
                let live = if voice.route.placement.is_some_and(|id| self.live_placements.contains(&id)) {
                    self.live_values.as_slice()
                } else {
                    &[]
                };
                let send = voice.route.send.map(|bus| &mut self.signal_inputs[bus]);
                let mut send = send.into_iter().flatten();
                if let Some(bus) = voice.route.effects {
                    let stereo = self.track_effects[bus].stereo;
                    for (index, input) in self.track_inputs[bus][..count].iter_mut().enumerate() {
                        let (left, right) = voice.next_frame(self.position + index, live);
                        if let Some(signal) = send.next() {
                            signal.0 += left;
                            signal.1 += right;
                        }
                        if stereo {
                            input.0 += left;
                            input.1 += right;
                        } else {
                            input.0 += 0.5 * (left + right);
                        }
                    }
                } else {
                    for index in 0..count {
                        let (left, right) = voice.next_frame(self.position + index, live);
                        if let Some(signal) = send.next() {
                            signal.0 += left;
                            signal.1 += right;
                        }
                        self.mixer.add_stereo(index, left, right);
                    }
                }
            }
            let earliest = self.position.saturating_sub((MAX_PRECURSOR_SECONDS * self.engine.sample_rate).ceil() as usize);
            let start_precursor = self.precursors.partition_point(|(cue, _)| cue.start < earliest);
            for &(cue, route) in &self.precursors[start_precursor..] {
                if cue.start >= end { break; }
                let gain = self.monitor_mix.gain(route);
                for frame in self.position.max(cue.start)..end.min(cue.end) {
                    let index = frame - self.position;
                    let sample = cue.sample(frame) * gain;
                    if let Some(bus) = route.send {
                        self.signal_inputs[bus][index].0 += sample;
                        self.signal_inputs[bus][index].1 += sample;
                    }
                    if let Some(bus) = route.effects {
                        let input = &mut self.track_inputs[bus][index];
                        input.0 += sample;
                        if self.track_effects[bus].stereo { input.1 += sample; }
                    } else {
                        self.mixer.add_stereo(index, sample, sample);
                    }
                }
            }
            if !self.phrases.is_empty() {
                for index in 0..count {
                    self.phrases.frame(self.position + index, |route, sample| {
                        let sample = sample * self.monitor_mix.gain(route);
                        if let Some(bus) = route.send {
                            self.signal_inputs[bus][index].0 += sample;
                            self.signal_inputs[bus][index].1 += sample;
                        }
                        if let Some(bus) = route.effects {
                            let input = &mut self.track_inputs[bus][index];
                            input.0 += sample;
                            if self.track_effects[bus].stereo { input.1 += sample; }
                        } else {
                            self.mixer.add_stereo(index, sample, sample);
                        }
                    });
                }
            }
            let range = self.position - start..end - start;
            if self.track_effects.is_empty() {
                if let Some(right) = right.as_deref_mut() {
                    self.mixer.write_stereo(&mut output[range.clone()], &mut right[range.clone()]);
                } else {
                    for (destination, index) in output[range.clone()].iter_mut().zip(0..range.len()) {
                        *destination = self.mixer.master_sample(0.5 * (self.mixer.sum_at(index) + self.mixer.sum_right_at(index)));
                    }
                }
                if self.effects.is_some() || self.automation.is_some() {
                    for index in range {
                        let left_in = output[index];
                        let right_in = right.as_ref().map_or(left_in, |channel| channel[index]);
                        let (left, right_sample) = if let Some(effects) = &mut self.effects {
                            let (left, right) = effects.process(left_in as f32, right_in as f32);
                            (f64::from(left), f64::from(right))
                        } else {
                            (left_in, right_in)
                        };
                        let (left, right_sample) = self.automation.as_mut().map_or((left, right_sample),
                            |state| state.process((left, right_sample)));
                        output[index] = left;
                        if let Some(right) = right.as_deref_mut() {
                            right[index] = right_sample;
                        }
                    }
                }
            } else {
                for (index, destination) in range.enumerate() {
                    let mut left_sum = self.mixer.sum_at(index);
                    let mut right_sum = self.mixer.sum_right_at(index);
                    for (route, effects) in self.track_effects.iter_mut().enumerate() {
                        let (left, right, gain) = if let Some((bus, gain)) = self.returns[route] {
                            let (left, right) = self.signal_inputs[bus][index];
                            if effects.stereo { (left, right, gain) } else {
                                let mono = 0.5 * (left + right);
                                (mono, mono, gain)
                            }
                        } else {
                            let (left, right) = self.track_inputs[route][index];
                            (left, if effects.stereo { right } else { left }, 1.0)
                        };
                        let (wet_left, wet_right) = effects.process_with_keys(left as f32, right as f32, |bus| {
                            let (left, right) = self.signal_inputs[bus][index];
                            left.abs().max(right.abs()) as f32
                        });
                        left_sum += f64::from(wet_left) * gain;
                        right_sum += f64::from(wet_right) * gain;
                    }
                    let mut left_sample = self.mixer.master_sample(left_sum);
                    let mut right_sample = self.mixer.master_sample(right_sum);
                    if let Some(effects) = &mut self.effects {
                        let (wet_left, wet_right) = effects.process(left_sample as f32, right_sample as f32);
                        left_sample = f64::from(wet_left);
                        right_sample = f64::from(wet_right);
                    }
                    if let Some(state) = &mut self.automation {
                        (left_sample, right_sample) = state.process((left_sample, right_sample));
                    }
                    output[destination] = left_sample;
                    if let Some(right) = right.as_deref_mut() {
                        right[destination] = right_sample;
                    }
                }
            }
            self.position = end;
            if self.peak_limiter.is_none() && self.position == next_checkpoint && self.position < self.total_samples {
                self.store_checkpoint();
            }
        }
        self.position - start
    }

    fn store_checkpoint(&mut self) {
        if self
            .checkpoints
            .iter()
            .any(|saved| saved.position == self.position)
        {
            return;
        }
        let limit = (Self::MAX_CHECKPOINTS / (1 + self.track_effects.len())).max(1);
        if self.checkpoints.len() == limit {
            self.checkpoints.pop_front();
        }
        self.checkpoints.push_back(self.checkpoint());
    }

    fn checkpoint(&self) -> RenderCheckpoint {
        RenderCheckpoint {
            peak_limiter: self.peak_limiter.clone(),
            position: self.position,
            next_note: self.next_note,
            voices: self.voices.clone(),
            phrases: self.phrases.clone(),
            effects: self.effects.clone(),
            automation: self.automation.clone(),
            track_effects: self.track_effects.clone(),
        }
    }

    pub fn remember_loop_start(&mut self) {
        if self.loop_checkpoint.as_ref().is_none_or(|saved| saved.output_position() != self.position()) {
            self.loop_checkpoint = Some(self.checkpoint());
        }
    }

    pub(crate) fn edited_score(&self, score: &EventList, origins: &[EditorOrigin],
        placements: &[crate::compiler::EditorPlacement]) -> RenderCursor {
        self.engine.render_scoped_cursor(score, None, origins, placements)
    }

    pub(crate) fn has_preset(&self, name: &str) -> bool {
        self.engine.preset_registry.contains_key(name)
    }

    /// Prepare different monitor settings using the same immutable song schedule.
    pub(crate) fn monitor_variant(&self) -> Self {
        let mut effects = self.effects.clone();
        if let Some(state) = &mut effects { state.clear(); }
        let mut track_effects = self.track_effects.clone();
        for state in &mut track_effects { state.clear(); }
        Self {
            peak_limiter: self.peak_limiter.clone().map(|mut limiter| {
                limiter.reset();
                limiter
            }),
            engine: self.engine.clone(),
            scheduled: self.scheduled.clone(),
            precursors: self.precursors.clone(),
            phrases: self.phrases.reset(),
            tuning_pitch: self.tuning_pitch,
            total_samples: self.total_samples,
            position: 0,
            next_note: 0,
            voices: Vec::with_capacity(self.engine.max_voices),
            monitor_mix: self.monitor_mix.clone(),
            mixer: Mixer::new(),
            effects,
            effect_settings: self.effect_settings.clone(),
            automation: self.automation.clone().map(|mut state| {
                state.reset();
                state
            }),
            ordered_effect_settings: self.ordered_effect_settings.clone(),
            track_effects,
            track_inputs: vec![[(0.0, 0.0); Self::BLOCK_SIZE]; self.track_inputs.len()],
            signal_inputs: vec![[(0.0, 0.0); Self::BLOCK_SIZE]; self.signal_inputs.len()],
            signal_names: self.signal_names.clone(),
            returns: self.returns.clone(),
            return_settings: self.return_settings.clone(),
            live_placements: HashSet::new(),
            live_values: Vec::new(),
            checkpoints: VecDeque::new(),
            loop_checkpoint: None,
            checkpoint_interval: self.checkpoint_interval,
        }
    }

    pub(crate) fn adopt_loop_monitor(&mut self, prepared: &Self) {
        if Arc::ptr_eq(&self.scheduled, &prepared.scheduled) {
            self.apply_monitor_mix(prepared.monitor_mix.clone());
            self.loop_checkpoint = Some(prepared.checkpoint());
        }
    }

    pub(crate) fn reuse_earlier_state(&mut self, previous: &Self, target: usize) {
        let automation_matches = match (&self.automation, &previous.automation) {
            (Some(current), Some(previous)) => current.matches(previous),
            (None, None) => true,
            _ => false,
        };
        if !self.phrases.is_empty() || !previous.phrases.is_empty() || self.peak_limiter.is_some() || previous.peak_limiter.is_some() || self.monitor_mix != previous.monitor_mix || self.tuning_pitch != previous.tuning_pitch
            || self.effect_settings != previous.effect_settings
            || self.ordered_effect_settings != previous.ordered_effect_settings
            || self.return_settings != previous.return_settings
            || self.signal_names != previous.signal_names
            || !automation_matches
        {
            return;
        }
        let same = self.scheduled.iter().zip(previous.scheduled.iter())
            .take_while(|(left, right)| left == right).count();
        let bound = self.scheduled.get(same).into_iter().chain(previous.scheduled.get(same))
            .fold(target.min(self.total_samples), |bound, note| bound.min(note.start_sample));
        let shared_cues = self.precursors.iter().zip(previous.precursors.iter())
            .take_while(|(first, second)| first == second).count();
        let bound = self.precursors.get(shared_cues).into_iter().chain(previous.precursors.get(shared_cues))
            .fold(bound, |bound, (cue, _)| bound.min(cue.start));
        self.loop_checkpoint = previous.loop_checkpoint.as_ref()
            .filter(|saved| saved.position <= bound).cloned();
        if previous.position <= bound {
            self.restore(&previous.checkpoint());
        } else if let Some(saved) = previous.checkpoints.iter().chain(previous.loop_checkpoint.iter())
            .filter(|saved| saved.position <= bound).max_by_key(|saved| saved.position)
        {
            self.restore(saved);
        }
    }

    fn restore(&mut self, saved: &RenderCheckpoint) {
        self.position = saved.position;
        self.peak_limiter.clone_from(&saved.peak_limiter);
        self.next_note = saved.next_note;
        self.voices.clone_from(&saved.voices);
        self.phrases.clone_from(&saved.phrases);
        self.effects.clone_from(&saved.effects);
        self.automation.clone_from(&saved.automation);
        self.track_effects.clone_from(&saved.track_effects);
    }

    pub(crate) fn set_live_parameter(&mut self, placements: &[u32], parameter: TrackParameter, value: f64) {
        if placements.len() != self.live_placements.len()
            || !placements.iter().all(|&id| self.live_placements.contains(&(id as usize))) {
            self.live_placements = placements.iter().map(|&id| id as usize).collect();
            self.live_values.clear();
        }
        if let Some((_, previous)) = self.live_values.iter_mut().find(|(key, _)| *key == parameter) {
            *previous = value;
        } else {
            self.live_values.push((parameter, value));
        }
    }

    pub(crate) fn clear_live_parameters(&mut self) {
        self.live_values.clear();
        self.live_placements.clear();
    }

    pub(crate) fn set_monitor_mix(&mut self, audition: Option<&[u32]>, muted: &[u32], backing: f64) {
        let mix = MonitorMix {
            audition: audition.map(|ids| ids.iter().map(|id| *id as usize).collect()),
            muted: muted.iter().map(|id| *id as usize).collect(),
            backing: if backing.is_finite() { backing.clamp(0.0, 1.0) } else { 0.0 },
        };
        self.apply_monitor_mix(mix);
    }

    fn apply_monitor_mix(&mut self, mix: MonitorMix) {
        if self.monitor_mix == mix { return; }
        for (index, effects) in self.track_effects.iter_mut().enumerate() {
            if self.scheduled.iter().any(|note| note.route.effects == Some(index)
                && self.monitor_mix.gain(note.route) != mix.gain(note.route))
            {
                effects.clear();
            }
        }
        self.monitor_mix = mix;
        self.checkpoints.clear();
        self.loop_checkpoint = None;
        for voice in &mut self.voices {
            voice.target = self.monitor_mix.gain(voice.route) * voice.note_gain;
            voice.ramp_frames = (self.engine.sample_rate * 0.005).ceil() as usize;
        }
    }

    /// Seek from the nearest retained voice and effect state, or replay from zero.
    /// First-time long seeks should run outside the audio callback.
    pub fn seek(&mut self, position: usize) {
        while !self.seek_step(position, 16_384) {}
    }

    /// Prepare at most one work block of a long seek.
    pub fn seek_step(&mut self, position: usize, frames: usize) -> bool {
        let position = position.min(self.total_samples);
        let checkpoint = self
            .checkpoints
            .iter()
            .chain(self.loop_checkpoint.iter())
            .filter(|saved| saved.output_position() <= position)
            .max_by_key(|saved| saved.output_position());
        if let Some(saved) = checkpoint.filter(|saved| {
            self.position() > position || saved.output_position() > self.position()
        }).cloned() {
            self.restore(&saved);
        } else if self.position() > position {
            if let Some(limiter) = &mut self.peak_limiter { limiter.reset(); }
            self.position = 0;
            self.next_note = 0;
            self.voices.clear();
            self.phrases = self.phrases.reset();
            if let Some(effects) = &mut self.effects {
                effects.clear();
            }
            if let Some(state) = &mut self.automation {
                state.reset();
            }
            for effects in &mut self.track_effects { effects.clear(); }
        }

        let mut scratch = [0.0; Self::BLOCK_SIZE];
        let target = position.min(self.position().saturating_add(frames.max(1)));
        while self.position() < target {
            let count = (target - self.position()).min(scratch.len());
            self.render_into(&mut scratch[..count]);
        }
        self.position() == position
    }
}

/// The audio rendering engine.
#[derive(Clone)]
pub struct AudioEngine {
    pub sample_rate: f64,
    pub bpm: f64,
    /// Tuning pitch for A4 in Hz. Default is 440.0.
    pub tuning_pitch: f64,
    max_voices: usize,
    /// Registered presets, keyed by preset name (e.g. "FluidR3_GM/Acoustic Grand Piano").
    preset_registry: HashMap<String, Arc<RegisteredPreset>>,
    chip_registry: HashMap<String, Arc<crate::chip::ChipBuffer>>,
}

impl AudioEngine {
    pub fn new(sample_rate: f64) -> Self {
        AudioEngine {
            sample_rate,
            bpm: 120.0,
            tuning_pitch: 440.0,
            max_voices: 64,
            preset_registry: HashMap::new(),
            chip_registry: HashMap::new(),
        }
    }

    pub fn prepare_chips(&mut self, score: &EventList) -> Result<(), String> {
        for event in &score.events {
            let EventKind::Note { instrument, .. } = &event.kind else { continue };
            let Some(settings) = &instrument.chip else { continue };
            let buffer = crate::chip::prepare_settings(settings, self.sample_rate as u32)?;
            self.chip_registry.insert(buffer.key.clone(), Arc::new(buffer));
        }
        Ok(())
    }

    pub fn register_chip(&mut self, buffer: crate::chip::ChipBuffer) {
        self.chip_registry.insert(buffer.key.clone(), Arc::new(buffer));
    }

    /// Register a loaded sampler preset for use during rendering.
    pub fn register_preset(&mut self, name: String, sampler: Sampler) {
        self.preset_registry
            .insert(name, Arc::new(RegisteredPreset::Sampler(sampler)));
    }

    /// Register a composite instrument preset for use during rendering.
    pub fn register_composite(&mut self, name: String, composite: CompositeInstrument) {
        self.preset_registry
            .insert(name, Arc::new(RegisteredPreset::Composite(composite)));
    }

    pub(crate) fn has_preset(&self, name: &str) -> bool {
        self.preset_registry.contains_key(name)
    }

    /// Render an entire EventList to mono f64 samples.
    pub fn render(&self, event_list: &EventList) -> Vec<f64> {
        let mut cursor = self.render_cursor(event_list);
        let mut output = vec![0.0; cursor.remaining()];
        cursor.render_into(&mut output);
        output
    }

    pub fn render_cursor(&self, event_list: &EventList) -> RenderCursor {
        self.render_cursor_with_reverb(event_list, None)
    }

    pub fn render_cursor_with_reverb(
        &self,
        event_list: &EventList,
        room: Option<ReverbConfig>,
    ) -> RenderCursor {
        self.render_routed_cursor(event_list, room, &[])
    }

    pub(crate) fn register_phrase(&mut self, name: String, mut phrase: super::phrase::Engine) {
        phrase.at_output_rate(self.sample_rate);
        self.preset_registry.insert(name, Arc::new(RegisteredPreset::Phrase(phrase)));
    }

    pub(crate) fn render_routed_cursor(
        &self,
        event_list: &EventList,
        room: Option<ReverbConfig>,
        origins: &[EditorOrigin],
    ) -> RenderCursor {
        self.render_scoped_cursor(event_list, room, origins, &[])
    }

    pub(crate) fn render_scoped_cursor(
        &self,
        event_list: &EventList,
        room: Option<ReverbConfig>,
        origins: &[EditorOrigin],
        placements: &[crate::compiler::EditorPlacement],
    ) -> RenderCursor {
        // Compiled and loaded packages already validate the common clock.
        let timing =
            crate::package::score_timing_with_defaults(event_list, self.bpm, self.tuning_pitch)
                .unwrap_or(crate::package::ScoreTiming {
                    bpm: self.bpm,
                    tuning_hz: self.tuning_pitch,
                });
        let bpm = timing.bpm;
        let tuning_pitch = timing.tuning_hz;

        let cursor_samples = {
            let seconds = event_list.total_beats * 60.0 / bpm;
            (seconds * self.sample_rate) as usize
        };

        let mut track_effects = Vec::new();
        let ordered_effect_settings: Vec<_> = event_list.events.iter().filter_map(|event| match &event.kind {
            EventKind::EffectRoute { id, effects } => Some((*id, effects.clone())),
            _ => None,
        }).collect();
        let signal_names: Vec<_> = event_list.events.iter().filter_map(|event| match &event.kind {
            EventKind::SignalBus { name } => Some(name.clone()),
            _ => None,
        }).collect();
        let signals: HashMap<_, _> = signal_names.iter().enumerate()
            .map(|(index, name)| (name.as_str(), index)).collect();
        let mut ordered_buses = HashMap::new();
        for (id, effects) in &ordered_effect_settings {
            ordered_buses.insert(*id, track_effects.len());
            track_effects.push(StreamEffects::for_buses(effects, self.sample_rate, &signals));
        }
        let mut returns = vec![None; track_effects.len()];
        let return_settings: Vec<_> = event_list.events.iter().filter_map(|event| match &event.kind {
            EventKind::EffectReturn { bus, gain, effects } => Some((bus.clone(), *gain, effects.clone())),
            _ => None,
        }).collect();
        for (bus, gain, effects) in &return_settings {
            if let Some(&index) = signals.get(bus.as_str()) {
                returns.push(Some((index, *gain)));
                track_effects.push(StreamEffects::for_buses(effects, self.sample_rate, &signals));
            }
        }
        let track_inputs = vec![[(0.0, 0.0); RenderCursor::BLOCK_SIZE]; track_effects.len()];
        let signal_inputs = vec![[(0.0, 0.0); RenderCursor::BLOCK_SIZE]; signals.len()];

        let track_automation: HashMap<_, _> = event_list.events.iter().filter_map(|event| {
            let EventKind::TrackAutomation { id, curves } = &event.kind else { return None };
            Some((*id, Arc::new(TrackAutomation::new(event.time, self.sample_rate * 60.0 / bpm, curves.clone()))))
        }).collect();

        // Collect note events with their sample timings
        let mut scheduled: Vec<ScheduledNote> = Vec::new();
        let mut composites = HashMap::new();
        for (index, evt) in event_list.events.iter().enumerate() {
            if let EventKind::Note {
                pitch,
                velocity,
                gate,
                instrument,
                state,
                ..
            } = &evt.kind
            {
                let note_tuning = state.as_ref().map_or(tuning_pitch, |state| state.tuning_pitch);
                if let Some(freq) = note_to_frequency_with_tuning(pitch, note_tuning) {
                    let start = {
                        let s = evt.time * 60.0 / bpm;
                        (s * self.sample_rate) as usize
                    };
                    let gate_seconds = gate * 60.0 / bpm;
                    let release = start + (gate_seconds * self.sample_rate) as usize;
                    scheduled.push(ScheduledNote {
                        start_sample: start,
                        release_sample: release,
                        frequency: freq,
                        tuning_pitch: note_tuning,
                        gain: state.as_ref().map_or(1.0, |state| state.gain),
                        velocity: *velocity / 127.0,
                        instrument: self.resolve_oscillator(instrument),
                        vocal: None,
                        composite: instrument.composite.as_ref().and_then(|graph| {
                            let key = serde_json::to_vec(graph).ok()?;
                            composites.entry(key).or_insert_with(|| self.inline_graph(graph).map(Arc::new)).clone()
                        }),
                        automation: state.as_ref().and_then(|state| state.automation_route)
                            .and_then(|id| track_automation.get(&id)).cloned(),
                        route: VoiceRoute {
                            placement: origins.get(index).and_then(|origin| origin.placement),
                            instrument: origins.get(index).and_then(|origin| origin.instrument),
                            send: state.as_ref().and_then(|note| note.send.as_deref())
                                .and_then(|name| signals.get(name)).copied(),
                            effects: match state {
                                Some(state) => state.effect_route.and_then(|id| ordered_buses.get(&id)).copied(),
                                None => None,
                            },
                        },
                    });
                }
            }
        }

        // Sort by start time
        scheduled.sort_by_key(|n| n.start_sample);
        prepare_vocals(&mut scheduled, self.sample_rate);

        // Compute total output length based on EndMode
        let effects = StreamEffects::for_score(event_list, self.sample_rate, timing.bpm, room);
        let automation = Automation::prepare(event_list, self.sample_rate, bpm, room.is_some());
        let effect_settings = event_list.events.iter().filter_map(|event| {
            let EventKind::SetProperty { target, value } = &event.kind else { return None; };
            target.starts_with("song.").then(|| (target.clone(), value.clone()))
        }).collect();
        let tail_seconds: f64 = if effects.as_ref().is_some_and(StreamEffects::has_tail) { 1.5 } else { 0.5 };
        let chains = ordered_effect_settings.iter().map(|(_, effects)| effects)
            .chain(return_settings.iter().map(|(_, _, effects)| effects));
        let tail_seconds = chains.fold(tail_seconds, |tail, effects| {
            let route_tail: f64 = effects.iter().map(|effect| match *effect {
                Effect::Delay { seconds, feedback, mix } if mix > 0.0 => {
                    let repeats = (0.001_f64.ln() / feedback.ln()).ceil() + 1.0;
                    (seconds * repeats).min(8.0)
                }
                Effect::Reverb { mix, .. } if mix > 0.0 => 1.5,
                _ => 0.0,
            }).sum();
            tail.max(route_tail.min(8.0))
        });
        let effects_tail_samples = (tail_seconds.max(automation.as_ref().map_or(0.0, Automation::tail_seconds))
            * self.sample_rate) as usize;

        let total_samples = match event_list.end_mode {
            EndMode::Gate => {
                // End at the latest gate-off (release_sample)
                let max_gate = scheduled
                    .iter()
                    .map(|n| n.release_sample)
                    .max()
                    .unwrap_or(0);
                cursor_samples.max(max_gate)
            }
            EndMode::Release => {
                // End after all envelopes finish (per-note release time)
                let max_release = scheduled
                    .iter()
                    .map(|n| {
                        n.vocal.as_ref().map_or_else(
                            || n.release_sample + (self.release_seconds(&n.instrument) * self.sample_rate) as usize,
                            |voice| n.start_sample + voice.frames,
                        )
                    })
                    .max()
                    .unwrap_or(0);
                cursor_samples.max(max_release)
            }
            EndMode::Tail => {
                // End after all notes + effect tails finish
                let max_tail = scheduled
                    .iter()
                    .map(|n| {
                        let end = n.vocal.as_ref().map_or_else(
                            || n.release_sample + (self.release_seconds(&n.instrument) * self.sample_rate) as usize,
                            |voice| n.start_sample + voice.frames,
                        );
                        end + effects_tail_samples
                    })
                    .max()
                    .unwrap_or(0);
                cursor_samples.max(max_tail)
            }
        };

        let peak_limiter = event_list.events.iter().find_map(|event| {
            let EventKind::SetProperty { target, value } = &event.kind else { return None; };
            if target != "song.peakCeilingDbtp" { return None; }
            let ceiling = value.parse::<f64>().ok()?;
            Some(super::peak_limiter::PeakLimiter::new(self.sample_rate, ceiling))
        });
        let precursors = self.prepare_precursors(&scheduled);
        let phrases = PhraseSchedule::new(&scheduled, &self.preset_registry, placements,
            60.0 * self.sample_rate / bpm, self.sample_rate);
        RenderCursor {
            peak_limiter,
            phrases,
            engine: self.clone(),
            scheduled: scheduled.into(),
            precursors: precursors.into(),
            tuning_pitch,
            total_samples,
            position: 0,
            next_note: 0,
            voices: Vec::with_capacity(self.max_voices),
            monitor_mix: MonitorMix::default(),
            mixer: Mixer::new(),
            effects,
            effect_settings,
            automation,
            ordered_effect_settings,
            track_effects,
            track_inputs,
            signal_inputs,
            signal_names,
            returns,
            return_settings,
            live_placements: HashSet::new(),
            live_values: Vec::new(),
            checkpoints: VecDeque::new(),
            loop_checkpoint: None,
            checkpoint_interval: ((self.sample_rate * 15.0) as usize).max(1),
        }
    }

    fn resolve_oscillator(&self, instrument: &InstrumentConfig) -> InstrumentConfig {
        let preset = instrument.preset_ref.as_ref().and_then(|name| self.preset_registry.get(name));
        if let Some(RegisteredPreset::Composite(composite)) = preset.map(AsRef::as_ref) {
            if let Some(config) = composite.solo_oscillator() {
                return InstrumentConfig {
                    glide_group: instrument.glide_group,
                    cutoff: instrument.cutoff.or(config.cutoff),
                    resonance: instrument.resonance.or(config.resonance),
                    ..config.clone()
                };
            }
        }
        instrument.clone()
    }

    fn release_seconds(&self, instrument: &crate::compiler::InstrumentConfig) -> f64 {
        if let Some(graph) = &instrument.composite {
            return graph.children.iter().map(|child| self.release_seconds(child)).fold(0.0, f64::max);
        }
        if let Some(settings) = &instrument.chip {
            if settings.release == "gate" {
                return 0.02;
            }
            if let Some(buffer) = self.chip_buffer(settings) {
                return buffer.left.len() as f64 / self.sample_rate;
            }
            return 600.0;
        }
        match instrument.preset_ref.as_ref().and_then(|name| self.preset_registry.get(name)).map(AsRef::as_ref) {
            Some(RegisteredPreset::Sampler(sampler)) => sampler.envelope.as_ref().map_or(0.1, |env| env.release),
            Some(RegisteredPreset::Phrase(phrase)) => phrase.tail_seconds(),
            Some(RegisteredPreset::Composite(composite)) => composite.release_seconds(),
            None => instrument.release.unwrap_or(0.3),
        }
    }

    fn chip_buffer(&self, settings: &crate::chip::ChipSettings) -> Option<Arc<crate::chip::ChipBuffer>> {
        let bytes = crate::chip::file_bytes(&settings.file)?;
        let digest = {
            use sha2::{Digest, Sha256};
            format!("{:x}", Sha256::digest(&bytes))
        };
        self.chip_registry.get(&settings.cache_key(&digest, self.sample_rate as u32)).cloned()
    }

    fn prepare_precursors(&self, scheduled: &[ScheduledNote]) -> Vec<(Precursor, VoiceRoute)> {
        let mut precursors = Vec::new();
        let mut cues = Vec::new();
        for (seed, note) in scheduled.iter().enumerate() {
            if note.velocity == 0.0 || note.gain == 0.0 || note.start_sample == 0 { continue; }
            let horizon = note.instrument.lookahead_seconds.unwrap_or(DEFAULT_HORIZON);
            let notice = Notice {
                key: note_to_midi_from_freq(note.frequency, note.tuning_pitch),
                alias: note.instrument.trigger_alias.as_deref(),
                render_cursor: note.start_sample.saturating_sub((horizon * self.sample_rate) as usize),
                target_frame: note.start_sample,
                sample_rate: self.sample_rate,
                seed: seed as u32,
            };
            let gain = note.velocity * note.gain;
            if let Some(graph) = &note.composite {
                graph.anticipate(notice, gain, &mut cues);
            } else if let Some(RegisteredPreset::Composite(graph)) = note.instrument.preset_ref.as_ref()
                .and_then(|name| self.preset_registry.get(name)).map(AsRef::as_ref) {
                graph.anticipate(notice, gain, &mut cues);
            } else {
                notice.prepare(&note.instrument, gain, &mut cues);
            }
            precursors.extend(cues.drain(..).map(|cue| (cue, note.route)));
        }
        precursors.sort_by_key(|(cue, _)| cue.start);
        // Bound render work for pathological scores with many simultaneous notes.
        let mut ends = std::collections::BinaryHeap::new();
        precursors.retain(|(cue, _)| {
            while ends.peek().is_some_and(|end: &std::cmp::Reverse<usize>| end.0 <= cue.start) {
                ends.pop();
            }
            if ends.len() >= 32 { return false; }
            ends.push(std::cmp::Reverse(cue.end));
            true
        });
        precursors
    }

    pub(crate) fn inline_graph(&self, config: &crate::compiler::InlineComposite) -> Option<CompositeInstrument> {
        use super::composite::CompositeChild;
        let children = config.children.iter().map(|child| {
            if let Some(graph) = &child.composite {
                return self.inline_graph(graph).map(|graph| CompositeChild::Composite(Box::new(graph)));
            }
            if let Some(name) = &child.preset_ref {
                return match self.preset_registry.get(name)?.as_ref() {
                    RegisteredPreset::Sampler(sampler) => Some(CompositeChild::Sampler(sampler.clone())),
                    RegisteredPreset::Composite(composite) => Some(CompositeChild::Composite(Box::new(composite.clone()))),
                    RegisteredPreset::Phrase(_) => None,
                };
            }
            Some(CompositeChild::Oscillator(child.clone()))
        }).collect::<Option<Vec<_>>>()?;
        CompositeInstrument::new_routed(children, config.routes.clone()).ok()
    }

    fn start_voice(&self, note: &ScheduledNote) -> Option<ActiveVoice> {
        if note.instrument.waveform == "silence" { return None; }
        if let Some(settings) = &note.instrument.chip {
            let buffer = self.chip_buffer(settings)?;
            return Some(ActiveVoice::Chip(ChipVoice::start(
                buffer,
                note.frequency,
                note.velocity,
                settings.release == "gate",
                note.release_sample,
                note.instrument.chip_id,
            )));
        }
        if let Some(composite) = &note.composite {
            let midi = note_to_midi_from_freq(note.frequency, note.tuning_pitch);
            let voices = composite.trigger_spelled_note(midi, note.instrument.trigger_alias.as_deref(),
                note.velocity, note.tuning_pitch, self.sample_rate);
            return (!voices.is_empty()).then_some(ActiveVoice::Composite(voices, note.release_sample));
        }
        if note.instrument.composite.is_some() { return None; }
        if let Some(preset) = note
            .instrument
            .preset_ref
            .as_ref()
            .and_then(|name| self.preset_registry.get(name))
        {
            let midi_note = note_to_midi_from_freq(note.frequency, note.tuning_pitch);
            return match preset.as_ref() {
                RegisteredPreset::Sampler(sampler) => sampler.start_voice(
                    midi_note, note.velocity, note.tuning_pitch, self.sample_rate
                ).map(|mut voice| {
                    voice.release_sample = note.release_sample;
                    ActiveVoice::Sampler(voice)
                }),
                RegisteredPreset::Phrase(_) => None,
                RegisteredPreset::Composite(composite) => {
                    let voices = composite.trigger_spelled_note(
                        midi_note, note.instrument.trigger_alias.as_deref(),
                        note.velocity, note.tuning_pitch, self.sample_rate,
                    );
                    (!voices.is_empty()).then_some(ActiveVoice::Composite(voices, note.release_sample))
                }
            };
        }
        // A loaded preset with no matching zone is intentionally silent.
        // Preserve the oscillator fallback when the preset itself is missing.
        let mut voice = Voice::with_config(self.sample_rate, &note.instrument);
        voice.release_sample = note.release_sample;
        voice.note_on(note.frequency, note.velocity);
        Some(ActiveVoice::Oscillator(voice))
    }

    /// Render to stereo f32 samples with optional master effects.
    ///
    /// Returns (left_channel, right_channel) as separate vectors.
    /// Effects are applied in order: Chorus -> Delay -> Reverb -> Compressor
    pub fn render_stereo(&self, event_list: &EventList, effects: Option<&MasterEffects>) -> (Vec<f32>, Vec<f32>) {
        let mut cursor = self.render_cursor(event_list);
        let mut left = Vec::with_capacity(cursor.remaining());
        let mut right = Vec::with_capacity(cursor.remaining());
        let mut block_l = [0.0; 1024];
        let mut block_r = [0.0; 1024];
        while cursor.remaining() > 0 {
            let count = cursor.render_stereo_into(&mut block_l, &mut block_r);
            left.extend(block_l[..count].iter().map(|sample| *sample as f32));
            right.extend(block_r[..count].iter().map(|sample| *sample as f32));
        }

        // Apply effects if configured
        if let Some(fx) = effects {
            // 1. Chorus (thickening before space effects)
            if let Some(chorus_cfg) = &fx.chorus {
                let mut chorus = Chorus::with_params(
                    self.sample_rate,
                    chorus_cfg.rate,
                    chorus_cfg.depth,
                    chorus_cfg.mix,
                );
                chorus.process_block(&mut left, &mut right);
            }

            // 2. Delay
            if let Some(delay_cfg) = &fx.delay {
                let mut delay = Delay::with_params(
                    self.sample_rate,
                    2.0, // max 2 seconds delay
                    delay_cfg.time,
                    delay_cfg.feedback,
                    delay_cfg.mix,
                );
                delay.process_block(&mut left, &mut right);
            }

            // 3. Reverb
            if let Some(reverb_cfg) = &fx.reverb {
                let mut reverb = Reverb::with_params(
                    self.sample_rate,
                    reverb_cfg.room_size,
                    reverb_cfg.damping,
                    reverb_cfg.mix,
                );
                reverb.process_block(&mut left, &mut right);
            }

            // 4. Compressor (last in chain for level control)
            if let Some(comp_cfg) = &fx.compressor {
                let mut compressor = Compressor::with_params(
                    self.sample_rate,
                    comp_cfg.threshold,
                    comp_cfg.ratio,
                    comp_cfg.attack,
                    comp_cfg.release,
                );
                compressor.makeup_gain = comp_cfg.makeup_gain;
                compressor.process_block(&mut left, &mut right);
            }
        }

        (left, right)
    }

    /// Render to interleaved stereo i16 PCM (for WAV export).
    pub fn render_pcm_i16(&self, event_list: &EventList) -> Vec<i16> {
        self.render_pcm_i16_from_channels(self.render_stereo(event_list, None))
    }

    /// Render to interleaved stereo i16 PCM with effects (for WAV export).
    pub fn render_pcm_i16_with_effects(&self, event_list: &EventList, effects: &MasterEffects) -> Vec<i16> {
        self.render_pcm_i16_from_channels(self.render_stereo(event_list, Some(effects)))
    }

    fn render_pcm_i16_from_channels(&self, (left, right): (Vec<f32>, Vec<f32>)) -> Vec<i16> {
        let mut stereo = Vec::with_capacity(left.len() * 2);
        for i in 0..left.len() {
            let l = (left[i] as f64 * 32767.0).round().clamp(-32768.0, 32767.0) as i16;
            let r = (right[i] as f64 * 32767.0).round().clamp(-32768.0, 32767.0) as i16;
            stereo.push(l);
            stereo.push(r);
        }
        stereo
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compiler::{EndMode, Event, EventKind, EventList, InstrumentConfig};

    #[test]
    fn oscillator_glides_within_one_call_and_seeks_through_the_glide() {
        let score = crate::package::SongPackage::compile(r#"
            const lead = Oscillator({ type: "saw", glide: 0.18 });
            phrase() 0.25;
            phrase() 2;
            track phrase() {
                track.instrument = lead;
                A3@0.8 0.5
                E4@0.6 1
            }
        "#).unwrap();
        let mut cursor = AudioEngine::new(8_000.0).render_cursor(score.score());
        let mut sample = vec![0.0; 2_201];
        cursor.render_channels(&mut sample, None);
        // Two independent calls, each with one active voice. A3 still sounds
        // in the second call, while the first has already retargeted to E4.
        assert_eq!(cursor.voices.len(), 2);
        let voice = |index: usize| match &cursor.voices[index].voice {
            ActiveVoice::Oscillator(voice) => voice.oscillator.frequency,
            _ => unreachable!(),
        };
        assert!(voice(0) > 220.0 && voice(0) < 330.0);
        assert_eq!(voice(1), 220.0);
        let checkpoint = cursor.checkpoint();
        let mut expected = [0.0; 700];
        cursor.render_channels(&mut expected, None);
        cursor.restore(&checkpoint);
        let mut resumed = [0.0; 700];
        cursor.render_channels(&mut resumed, None);
        assert_eq!(expected, resumed);
    }

    #[test]
    fn glide_leads_limit_same_beat_and_releasing_voices_without_limiting_pads() {
        let score = crate::package::SongPackage::compile(r#"
            const sound = Oscillator({type: "saw", glide: 0.1, release: 0.5});
            hit();
            track hit() {
                track.instrument = sound;
                A3@0.2 C4@0.8 0.5
                E4@0.5 1
            }
        "#).unwrap();
        let mut cursor = AudioEngine::new(8_000.0).render_cursor(score.score());
        cursor.render_channels(&mut [0.0; 1], None);
        assert_eq!(cursor.voices.len(), 1, "The first same-beat onset wins");
        cursor.render_channels(&mut [0.0; 2_000], None);
        assert_eq!(cursor.voices.len(), 1, "A fresh onset replaces the old release");
        assert_eq!(cursor.voices[0].instance, 2);

        let score = crate::package::SongPackage::compile(r#"
            const pad = Oscillator({type: "sine", release: 0.03, modWheelCutoff: 24, lowpass: 900});
            chord();
            track chord() {
                track.instrument = pad;
                A3@0.2 C4@0.8 1
            }
        "#).unwrap();
        let mut cursor = AudioEngine::new(8_000.0).render_cursor(score.score());
        cursor.render_channels(&mut [0.0; 1], None);
        assert_eq!(cursor.voices.len(), 2);
        cursor.render_channels(&mut [0.0; 1_600], None);
        assert_eq!(cursor.voices.len(), 1);
        assert_eq!(cursor.voices[0].instance, 1, "The pad's longer note keeps sounding");
    }

    #[test]
    fn named_sidechain_tracks_key_hits_and_solo_silences_the_key() {
        let source = r#"
            const kick = Oscillator({type: "sine", gain: 0.65, attack: 0.004, release: 0.04});
            const bass = Oscillator({type: "sine", gain: 0.35, attack: 0.004});
            const duck = Compressor({sidechain: "kick", threshold: -30, ratio: 8, attack: 0.004, release: 0.08});
            pulse(); low();
            track pulse() {
                track.instrument = kick;
                track.send = "kick";
                A6@0.6 1
            }
            track low() {
                track.instrument = bass;
                track.effects = [duck];
                A2@2 2
            }
        "#;
        let engine = AudioEngine::new(8_000.0);
        let package = crate::package::SongPackage::compile(source).unwrap();
        let package = crate::package::SongPackage::from_bytes(&package.to_bytes().unwrap()).unwrap();
        let ducked = engine.render(package.score());
        let moved = crate::package::SongPackage::compile(&source.replace("A6@0.6", "0.7 A6@0.6")).unwrap();
        let moved = engine.render(moved.score());
        let solo = crate::package::SongPackage::compile(&format!("song.solo = [bass];\n{source}")).unwrap();
        let dry = engine.render(solo.score());
        let bass_energy = |samples: &[f64]| samples[640..1440].iter().zip(640..1440)
            .map(|(sample, index)| sample * (std::f64::consts::TAU * 110.0 * index as f64 / 8_000.0).sin())
            .sum::<f64>().abs();
        assert!(bass_energy(&ducked) < bass_energy(&dry) * 0.45);
        assert!((bass_energy(&moved) - bass_energy(&dry)).abs() < 0.01);
        let mut resumed = engine.render_cursor(package.score());
        resumed.seek(720);
        let mut frames = [0.0; 256];
        resumed.render_channels(&mut frames, None);
        assert_eq!(frames.as_slice(), &ducked[720..976]);
        let unknown = source.replace("track.send = \"kick\"", "track.send = \"other\"");
        assert!(crate::package::SongPackage::compile(&unknown).is_err());
    }

    #[test]
    fn parallel_return_produces_a_shared_delay_tail_after_the_dry_voices_end() {
        let package = crate::package::SongPackage::compile(r#"
            const key = Oscillator({type: "sine", gain: 0.3, release: 0.01});
            song.return = { bus: "echo", gain: 0.4, effects: [Delay({ beats: 1, mix: 1 })] };
            ping(); answer();
            track ping() { track.instrument = key; track.send = "echo"; A3@0.2 1 }
            track answer() { track.instrument = key; track.send = "echo"; E4@0.2 1 }
        "#).unwrap();
        let output = AudioEngine::new(8_000.0).render(package.score());
        assert!(output[1600..3600].iter().all(|sample| sample.abs() < 1e-6));
        assert!(output[4000..4700].iter().any(|sample| sample.abs() > 0.03));
    }

    fn make_simple_song() -> EventList {
        EventList {
            events: vec![
                Event {
                    time: 0.0,
                    track_name: None,
                    kind: EventKind::SetProperty {
                        target: "song.beatsPerMinute".to_string(),
                        value: "120".to_string(),
                    },
                },
                Event {
                    time: 0.0,
                    track_name: None,
                    kind: EventKind::Note {
                        pitch: "C4".to_string(),
                        velocity: 100.0,
                        gate: 1.0,
                        instrument: InstrumentConfig::default(),
                        source_start: 0,
                        source_end: 0,
                        state: None,
                    },
                },
                Event {
                    time: 1.0,
                    track_name: None,
                    kind: EventKind::Note {
                        pitch: "E4".to_string(),
                        velocity: 80.0,
                        gate: 1.0,
                        instrument: InstrumentConfig::default(),
                        source_start: 0,
                        source_end: 0,
                        state: None,
                    },
                },
            ],
            total_beats: 2.0,
            end_mode: EndMode::Gate,
        }
    }

    #[test]
    fn short_note_started_and_released_inside_a_block_is_audible() {
        let mut song = make_simple_song();
        song.events.truncate(2);
        song.events[1].time = 150.0 / 4_000.0;
        let EventKind::Note { gate, .. } = &mut song.events[1].kind else {
            unreachable!();
        };
        *gate = 64.0 / 4_000.0;
        song.total_beats = 256.0 / 4_000.0;
        let samples = AudioEngine::new(8_000.0).render(&song);
        assert!(samples[..150].iter().all(|sample| *sample == 0.0));
        assert!(samples[150..214].iter().any(|sample| sample.abs() > 0.01));
    }

    #[test]
    fn resumed_and_seeked_windows_match_continuous_playback() {
        let mut song = make_simple_song();
        // The second voice joins while the first voice is still sustained.
        song.events[2].time = 0.53;
        song.end_mode = EndMode::Release;
        let engine = AudioEngine::new(8_000.0);
        let uninterrupted = engine.render(&song);
        let mut cursor = engine.render_cursor(&song);
        let mut first = vec![0.0; 2_913];
        assert_eq!(cursor.render_into(&mut first), first.len());
        assert_eq!(first, uninterrupted[..2_913]);

        let mut window = [0.0; 217];
        assert_eq!(cursor.render_into(&mut window), window.len());
        assert_eq!(window, uninterrupted[2_913..3_130]);

        for position in [4_171, 2_403, 5_903, 0] {
            cursor.seek(position);
            assert_eq!(cursor.position(), position);
            assert_eq!(cursor.render_into(&mut window), window.len());
            assert_eq!(window, uninterrupted[position..position + window.len()]);
        }

        cursor.seek(usize::MAX);
        assert_eq!(cursor.position(), uninterrupted.len());
        assert_eq!(cursor.render_into(&mut window), 0);
    }

    #[test]
    fn choir_vowels_are_independent_and_survive_seeking() {
        use crate::dsp::sampler::{LoadedZone, SampleBuffer, Sampler};

        let source = r#"
const choir = Choir({ah: 'Choir/Ah', ooh: 'Choir/Ooh', oo: 'Choir/Ooh'});
song.endMode = 'gate';
part()
track part() {
    track.instrument = choir;
    "AH"^A4*100@2 1
    "Oo"^A4*60@2 1
    A4@1 1
}
"#;
        let program = crate::parse(source).unwrap();
        let compiled = crate::compiler::compile_for_editor(&program).unwrap();
        let notes = compiled.score.events.iter().zip(&compiled.origins).filter_map(|(event, origin)| {
            let EventKind::Note { instrument, velocity, .. } = &event.kind else { return None };
            Some((instrument.preset_ref.as_deref().unwrap(), origin.choir_vowel.as_deref(), *velocity))
        }).collect::<Vec<_>>();
        assert_eq!(notes, [("Choir/Ah", Some("AH"), 100.0), ("Choir/Ooh", Some("Oo"), 60.0), ("Choir/Ah", None, 100.0)]);
        assert_eq!(crate::package::preset_names(&compiled.score), ["Choir/Ah", "Choir/Ooh"]);

        let rate = 8_000;
        let mut engine = AudioEngine::new(f64::from(rate));
        for (preset, value) in [("Choir/Ah", 0.25), ("Choir/Ooh", -0.25)] {
            let zone = LoadedZone {
                key_range_low: 0, key_range_high: 127, root_note: 69,
                fine_tune_cents: 0.0, fixed_pitch: false, sample_rate: rate,
                loop_start: Some(200), loop_end: Some(600),
                buffer: SampleBuffer::new(vec![value; 800], rate),
            };
            engine.register_preset(preset.into(), Sampler::new(vec![zone], false));
        }
        let uninterrupted = engine.render(&compiled.score);
        let before_second_note = uninterrupted[2_000];
        let overlap = uninterrupted[6_000];
        assert!(before_second_note > overlap && overlap > 0.0);
        let mut cursor = engine.render_cursor(&compiled.score);
        cursor.seek(6_000);
        let mut window = [0.0; 256];
        assert_eq!(cursor.render_into(&mut window), window.len());
        assert_eq!(window, uninterrupted[6_000..6_256]);
    }

    #[test]
    fn choir_cues_report_unknown_vowels_and_missing_pitch() {
        for (cue, expected) in [("\"Hm\"^A4@1 1", "Choose ah, ooh"), ("\"Ah\"@1 1", "needs ^pitch")] {
            let source = format!("const choir = Choir({{ah: 'Bank/Ah', ooh: 'Bank/Ooh'}});\npart()\ntrack part() {{ track.instrument = choir; {cue} }}");
            let program = crate::parse(&source).unwrap();
            let error = crate::compiler::compile(&program).unwrap_err();
            assert!(error.contains(expected), "{error}");
        }
    }

    #[test]
    fn note_to_freq_a4() {
        let f = note_to_frequency("A4").unwrap();
        assert!((f - 440.0).abs() < 0.01, "A4 should be 440Hz, got {f}");
    }

    #[test]
    fn note_to_freq_c4() {
        let f = note_to_frequency("C4").unwrap();
        assert!(
            (f - 261.63).abs() < 0.1,
            "C4 should be ~261.63Hz, got {f}"
        );
    }

    #[test]
    fn note_to_freq_accidentals() {
        let sharp = note_to_frequency("F#4").unwrap();
        let flat = note_to_frequency("Gb4").unwrap();
        assert!(
            (sharp - flat).abs() < 0.01,
            "F#4 and Gb4 should be the same frequency"
        );
    }

    // ── Tuning tests (T-1 through T-6 from test plan) ──

    #[test]
    fn tuning_default_a4_440() {
        // T-1: Default tuning, A4 = 440 Hz
        let f = note_to_frequency_with_tuning("A4", 440.0).unwrap();
        assert!((f - 440.0).abs() < 0.01, "A4@440 should be 440Hz, got {f}");
    }

    #[test]
    fn tuning_432_a4() {
        // T-2: tuningPitch = 432, A4 = 432 Hz
        let f = note_to_frequency_with_tuning("A4", 432.0).unwrap();
        assert!((f - 432.0).abs() < 0.01, "A4@432 should be 432Hz, got {f}");
    }

    #[test]
    fn tuning_432_c4() {
        // T-3: tuningPitch = 432, C4 (MIDI 60) ≈ 256.87 Hz
        let f = note_to_frequency_with_tuning("C4", 432.0).unwrap();
        let expected = 432.0 * (2.0_f64).powf((60.0 - 69.0) / 12.0);
        assert!(
            (f - expected).abs() < 0.01,
            "C4@432 should be ~{expected:.2}Hz, got {f}"
        );
    }

    #[test]
    fn tuning_440_all_midi_notes() {
        // T-4: All 128 MIDI notes match standard 12-TET table at 440Hz
        let note_names = [
            "C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B",
        ];
        for midi in 0..128 {
            let octave = (midi / 12) - 1;
            let note_idx = midi % 12;
            let name = format!("{}{}", note_names[note_idx as usize], octave);
            if let Some(f) = note_to_frequency_with_tuning(&name, 440.0) {
                let expected = 440.0 * (2.0_f64).powf((midi as f64 - 69.0) / 12.0);
                assert!(
                    (f - expected).abs() < 0.001,
                    "MIDI {midi} ({name}) should be {expected:.3}Hz, got {f:.3}"
                );
            }
        }
    }

    #[test]
    fn note_to_midi_basic() {
        assert_eq!(note_to_midi("A4"), Some(69));
        assert_eq!(note_to_midi("C4"), Some(60));
        assert_eq!(note_to_midi("C0"), Some(12));
        assert_eq!(note_to_midi("C-1"), Some(0));
    }

    #[test]
    fn midi_to_frequency_basic() {
        assert!((midi_to_frequency(69, 440.0) - 440.0).abs() < 0.001);
        assert!((midi_to_frequency(69, 432.0) - 432.0).abs() < 0.001);
        assert!((midi_to_frequency(60, 440.0) - 261.626).abs() < 0.01);
    }

    #[test]
    fn render_with_tuning_pitch() {
        // T-5/T-6: Engine respects track.tuningPitch from events
        let engine = AudioEngine::new(44100.0);
        let song = EventList {
            events: vec![
                Event {
                    time: 0.0,
                    track_name: None,
                    kind: EventKind::SetProperty {
                        target: "song.beatsPerMinute".to_string(),
                        value: "120".to_string(),
                    },
                },
                Event {
                    time: 0.0,
                    track_name: None,
                    kind: EventKind::SetProperty {
                        target: "song.tuningPitch".to_string(),
                        value: "432".to_string(),
                    },
                },
                Event {
                    time: 0.0,
                    track_name: None,
                    kind: EventKind::Note {
                        pitch: "A4".to_string(),
                        velocity: 100.0,
                        gate: 1.0,
                        instrument: InstrumentConfig::default(),
                        source_start: 0,
                        source_end: 0,
                        state: None,
                    },
                },
            ],
            total_beats: 1.0,
            end_mode: EndMode::Gate,
        };
        let audio = engine.render(&song);
        // Should produce non-silent output (the tuning change is applied)
        let max = audio.iter().fold(0.0_f64, |m, &s| m.max(s.abs()));
        assert!(max > 0.01, "Tuned audio should be non-silent, max={max}");
        // Audio length should be correct: 1 beat at 120 BPM = 0.5s = 22050 samples
        assert_eq!(audio.len(), 22050);
    }

    #[test]
    fn render_produces_output() {
        let engine = AudioEngine::new(44100.0);
        let song = make_simple_song();
        let audio = engine.render(&song);

        // EndMode::Gate: last note gate ends at beat 2.0 = 1s = 44100 samples
        assert_eq!(audio.len(), 44100);

        // Should have non-zero output
        let max = audio.iter().fold(0.0_f64, |m, &s| m.max(s.abs()));
        assert!(max > 0.01, "Rendered audio should be non-silent, max={max}");
    }

    #[test]
    fn render_output_bounded() {
        let engine = AudioEngine::new(44100.0);
        let song = make_simple_song();
        let audio = engine.render(&song);

        for (i, &s) in audio.iter().enumerate() {
            assert!(
                s.abs() <= 1.0,
                "Output should be bounded to [-1, 1], sample {i} = {s}"
            );
        }
    }

    #[test]
    fn render_pcm_i16_stereo() {
        let engine = AudioEngine::new(44100.0);
        let song = make_simple_song();
        let pcm = engine.render_pcm_i16(&song);

        // Stereo: 2 channels * 44100 samples = 88200
        assert_eq!(pcm.len(), 88200);
    }

    #[test]
    fn empty_song_renders_silent() {
        let engine = AudioEngine::new(44100.0);
        let song = EventList {
            events: vec![],
            total_beats: 1.0,
            end_mode: EndMode::Gate,
        };
        let audio = engine.render(&song);

        // 1 beat at 120 BPM = 0.5s = 22050 samples
        assert_eq!(audio.len(), 22050);
        assert!(audio.iter().all(|&s| s == 0.0));
    }

    #[test]
    fn end_mode_gate_vs_tail() {
        let engine = AudioEngine::new(44100.0);

        let gate_song = EventList {
            events: vec![Event {
                time: 0.0,
                    track_name: None,
                kind: EventKind::Note {
                    pitch: "A4".to_string(),
                    velocity: 100.0,
                    gate: 1.0,
                    instrument: InstrumentConfig::default(),
                    source_start: 0,
                    source_end: 0,
                    state: None,
                },
            }],
            total_beats: 1.0,
            end_mode: EndMode::Gate,
        };

        let tail_song = EventList {
            events: vec![Event {
                time: 0.0,
                    track_name: None,
                kind: EventKind::Note {
                    pitch: "A4".to_string(),
                    velocity: 100.0,
                    gate: 1.0,
                    instrument: InstrumentConfig::default(),
                    source_start: 0,
                    source_end: 0,
                    state: None,
                },
            }],
            total_beats: 1.0,
            end_mode: EndMode::Tail,
        };

        let gate_audio = engine.render(&gate_song);
        let tail_audio = engine.render(&tail_song);

        // Tail mode should produce a longer output (includes release + effects tail)
        assert!(
            tail_audio.len() > gate_audio.len(),
            "Tail ({}) should be longer than Gate ({})",
            tail_audio.len(),
            gate_audio.len()
        );
    }

    #[test]
    fn notes_actually_stop_after_gate() {
        let engine = AudioEngine::new(44100.0);
        // Short note: gate = 0.1 beats at 120 BPM = 0.05s = 2205 samples
        // Default envelope release = 0.3s = 13230 samples
        // So after ~15435 samples + margin, output should be silent
        let song = EventList {
            events: vec![
                Event {
                    time: 0.0,
                    track_name: None,
                    kind: EventKind::SetProperty {
                        target: "song.beatsPerMinute".to_string(),
                        value: "120".to_string(),
                    },
                },
                Event {
                    time: 0.0,
                    track_name: None,
                    kind: EventKind::Note {
                        pitch: "A4".to_string(),
                        velocity: 100.0,
                        gate: 0.1,
                        instrument: InstrumentConfig::default(),
                        source_start: 0,
                        source_end: 0,
                        state: None,
                    },
                },
            ],
            total_beats: 2.0,
            end_mode: EndMode::Tail,
        };

        let audio = engine.render(&song);
        // Check samples well past the gate+release are silent
        // gate=0.05s + release=0.3s = 0.35s ≈ 15435 samples, check at 20000+
        let check_start = 20000;
        let tail_max = audio[check_start..]
            .iter()
            .fold(0.0_f64, |m, &s| m.max(s.abs()));
        assert!(
            tail_max < 0.001,
            "Audio should be silent after note gate + release, max={tail_max}"
        );
    }

    #[test]
    fn render_with_sampler_preset() {
        // Verify the engine uses SamplerVoice when a preset is registered
        use crate::dsp::sampler::{LoadedZone, SampleBuffer, Sampler};

        let sample_rate = 44100;
        let mut engine = AudioEngine::new(sample_rate as f64);

        // Create a simple sine wave sample at A4 (MIDI 69)
        let freq = 440.0;
        let num_samples = sample_rate; // 1 second
        let data: Vec<f64> = (0..num_samples)
            .map(|i| {
                let t = i as f64 / sample_rate as f64;
                (2.0 * std::f64::consts::PI * freq * t).sin()
            })
            .collect();
        let buffer = SampleBuffer::new(data, sample_rate as u32);

        let zone = LoadedZone {
            key_range_low: 0,
            key_range_high: 127,
            root_note: 69, // A4
            fine_tune_cents: 0.0, fixed_pitch: false,
            sample_rate: sample_rate as u32,
            loop_start: None,
            loop_end: None,
            buffer,
        };

        let sampler = Sampler::new(vec![zone], false);
        engine.register_preset("TestPreset/Piano".to_string(), sampler);

        let song = EventList {
            events: vec![
                Event {
                    time: 0.0,
                    track_name: None,
                    kind: EventKind::SetProperty {
                        target: "song.beatsPerMinute".to_string(),
                        value: "120".to_string(),
                    },
                },
                Event {
                    time: 0.0,
                    track_name: None,
                    kind: EventKind::Note {
                        pitch: "A4".to_string(),
                        velocity: 100.0,
                        gate: 1.0,
                        instrument: InstrumentConfig {
                            preset_ref: Some("TestPreset/Piano".to_string()),
                            ..Default::default()
                        },
                        source_start: 0,
                        source_end: 0,
                        state: None,
                    },
                },
            ],
            total_beats: 1.0,
            end_mode: EndMode::Gate,
        };

        let audio = engine.render(&song);
        // Should have non-zero output — sampler voice is playing the sine sample
        let max = audio.iter().fold(0.0_f64, |m, &s| m.max(s.abs()));
        assert!(
            max > 0.01,
            "Sampler-rendered audio should be non-silent, max={max}"
        );
    }

    #[test]
    fn render_sampler_fallback_on_missing_preset() {
        // When preset_ref is set but not registered, should fall back to oscillator
        let engine = AudioEngine::new(44100.0);
        let song = EventList {
            events: vec![Event {
                time: 0.0,
                    track_name: None,
                kind: EventKind::Note {
                    pitch: "C4".to_string(),
                    velocity: 100.0,
                    gate: 1.0,
                    instrument: InstrumentConfig {
                        preset_ref: Some("Missing/Preset".to_string()),
                        ..Default::default()
                    },
                    source_start: 0,
                    source_end: 0,
                    state: None,
                },
            }],
            total_beats: 1.0,
            end_mode: EndMode::Gate,
        };

        let audio = engine.render(&song);
        // Should still produce sound (oscillator fallback)
        let max = audio.iter().fold(0.0_f64, |m, &s| m.max(s.abs()));
        assert!(
            max > 0.01,
            "Fallback oscillator should produce sound, max={max}"
        );
    }

    #[test]
    fn render_with_composite_layer_preset() {
        // Verify the engine uses CompositeVoice for layer mode presets
        use crate::dsp::composite::{CompositeChild, CompositeInstrument};
        use crate::dsp::sampler::{LoadedZone, SampleBuffer, Sampler};

        let sample_rate = 44100;
        let mut engine = AudioEngine::new(sample_rate as f64);

        // Create two samplers with sine wave samples
        let make_sampler = || {
            let freq = 440.0;
            let num_samples = sample_rate;
            let data: Vec<f64> = (0..num_samples)
                .map(|i| {
                    let t = i as f64 / sample_rate as f64;
                    (2.0 * std::f64::consts::PI * freq * t).sin()
                })
                .collect();
            let buffer = SampleBuffer::new(data, sample_rate as u32);
            let zone = LoadedZone {
                key_range_low: 0,
                key_range_high: 127,
                root_note: 69,
                fine_tune_cents: 0.0, fixed_pitch: false,
                sample_rate: sample_rate as u32,
                loop_start: None,
                loop_end: None,
                buffer,
            };
            Sampler::new(vec![zone], false)
        };

        let composite = CompositeInstrument::new_layer(
            vec![
                CompositeChild::Sampler(make_sampler()),
                CompositeChild::Sampler(make_sampler()),
            ],
            Some(vec![0.7, 0.3]),
        );
        engine.register_composite("TestComposite/Layered".to_string(), composite);

        let song = EventList {
            events: vec![Event {
                time: 0.0,
                track_name: None,
                kind: EventKind::Note {
                    pitch: "A4".to_string(),
                    velocity: 100.0,
                    gate: 0.5,
                    instrument: InstrumentConfig {
                        preset_ref: Some("TestComposite/Layered".to_string()),
                        ..Default::default()
                    },
                    source_start: 0,
                    source_end: 0,
                    state: None,
                },
            }],
            total_beats: 1.0,
            end_mode: EndMode::Gate,
        };

        let audio = engine.render(&song);
        let max = audio.iter().fold(0.0_f64, |m, &s| m.max(s.abs()));
        assert!(
            max > 0.01,
            "Composite layered preset should produce sound, max={max}"
        );
    }

    #[test]
    fn render_with_composite_oscillator_layer() {
        // Verify composite can layer oscillators
        use crate::dsp::composite::{CompositeChild, CompositeInstrument};

        let sample_rate = 44100;
        let mut engine = AudioEngine::new(sample_rate as f64);

        // Create a composite with two oscillators
        let osc1 = InstrumentConfig {
            waveform: "sine".to_string(),
            mixer: Some(0.5),
            ..Default::default()
        };
        let osc2 = InstrumentConfig {
            waveform: "triangle".to_string(),
            mixer: Some(0.5),
            ..Default::default()
        };

        let composite = CompositeInstrument::new_layer(
            vec![
                CompositeChild::Oscillator(osc1),
                CompositeChild::Oscillator(osc2),
            ],
            None,
        );
        engine.register_composite("TestComposite/OscLayer".to_string(), composite);

        let song = EventList {
            events: vec![Event {
                time: 0.0,
                track_name: None,
                kind: EventKind::Note {
                    pitch: "C4".to_string(),
                    velocity: 100.0,
                    gate: 0.5,
                    instrument: InstrumentConfig {
                        preset_ref: Some("TestComposite/OscLayer".to_string()),
                        ..Default::default()
                    },
                    source_start: 0,
                    source_end: 0,
                    state: None,
                },
            }],
            total_beats: 1.0,
            end_mode: EndMode::Gate,
        };

        let audio = engine.render(&song);
        let max = audio.iter().fold(0.0_f64, |m, &s| m.max(s.abs()));
        assert!(
            max > 0.01,
            "Composite oscillator layer should produce sound, max={max}"
        );
    }

    #[test]
    fn render_with_composite_split_mode() {
        // Verify composite split mode routes notes to correct children
        use crate::dsp::composite::{CompositeChild, CompositeInstrument};
        use crate::dsp::sampler::{LoadedZone, SampleBuffer, Sampler};

        let sample_rate = 44100;
        let mut engine = AudioEngine::new(sample_rate as f64);

        // Low zone: MIDI 0-60, High zone: MIDI 61-127
        let make_sampler_for_range = |low: u8, high: u8, root: u8| {
            let freq = 440.0;
            let num_samples = sample_rate / 2;
            let data: Vec<f64> = (0..num_samples)
                .map(|i| {
                    let t = i as f64 / sample_rate as f64;
                    (2.0 * std::f64::consts::PI * freq * t).sin()
                })
                .collect();
            let buffer = SampleBuffer::new(data, sample_rate as u32);
            let zone = LoadedZone {
                key_range_low: low,
                key_range_high: high,
                root_note: root,
                fine_tune_cents: 0.0, fixed_pitch: false,
                sample_rate: sample_rate as u32,
                loop_start: None,
                loop_end: None,
                buffer,
            };
            Sampler::new(vec![zone], false)
        };

        let composite = CompositeInstrument::new_split(
            vec![
                CompositeChild::Sampler(make_sampler_for_range(0, 60, 48)),
                CompositeChild::Sampler(make_sampler_for_range(61, 127, 72)),
            ],
            None,
        );
        engine.register_composite("TestComposite/Split".to_string(), composite);

        // Play a low note (C4 = MIDI 60)
        let song = EventList {
            events: vec![Event {
                time: 0.0,
                track_name: None,
                kind: EventKind::Note {
                    pitch: "C4".to_string(),
                    velocity: 100.0,
                    gate: 0.5,
                    instrument: InstrumentConfig {
                        preset_ref: Some("TestComposite/Split".to_string()),
                        ..Default::default()
                    },
                    source_start: 0,
                    source_end: 0,
                    state: None,
                },
            }],
            total_beats: 1.0,
            end_mode: EndMode::Gate,
        };

        let audio = engine.render(&song);
        let max = audio.iter().fold(0.0_f64, |m, &s| m.max(s.abs()));
        assert!(
            max > 0.01,
            "Composite split mode should produce sound for C4, max={max}"
        );
    }

    #[test]
    fn mastered_stereo_keeps_the_same_frames_on_seek_and_loop() {
        let song = crate::package::SongPackage::compile(
            r#"
            song.masterGainDb = 24;
            song.peakCeilingDbtp = -1;
            const voice = Oscillator({type: 'square', gain: 0.7});
            const steady = Compressor({threshold: -18, ratio: 2, knee: 6});
            phrase(); phrase();
            track phrase() {
                track.instrument = voice;
                track.effects = [steady];
                A4 1; E5 1;
            }
            "#,
        ).unwrap();
        for rate in [44_100.0, 48_000.0] {
            let engine = AudioEngine::new(rate);
            let mut cursor = engine.render_cursor(song.score());
            let count = cursor.remaining();
            let mut left = vec![0.0; count];
            let mut right = vec![0.0; count];
            for (left, right) in left.chunks_mut(373).zip(right.chunks_mut(373)) {
                let previous = cursor.position();
                assert_eq!(cursor.render_stereo_into(left, right), left.len());
                assert_eq!(cursor.position(), previous + left.len());
            }
            assert_eq!(cursor.remaining(), 0);
            assert!(cursor.peak_reduction_db() > 0.0);
            assert!(left.iter().all(|value| value.abs() <= 10.0_f64.powf(-1.0 / 20.0)));
            let loop_at = 13_897;
            cursor.seek(loop_at);
            cursor.remember_loop_start();
            for _ in 0..2 {
                cursor.seek(loop_at);
                let mut l = [0.0; 413];
                let mut r = [0.0; 413];
                assert_eq!(cursor.render_stereo_into(&mut l, &mut r), 413);
                assert_eq!(l, left[loop_at..loop_at + l.len()]);
                assert_eq!(r, right[loop_at..loop_at + r.len()]);
            }
        }
    }

    #[test]
    fn render_stereo_without_effects() {
        let engine = AudioEngine::new(44100.0);
        let song = make_simple_song();

        let (left, right) = engine.render_stereo(&song, None);

        assert!(!left.is_empty());
        assert_eq!(left.len(), right.len());

        // Without effects, left and right should be identical (mono-to-stereo)
        for i in 0..left.len() {
            assert!((left[i] - right[i]).abs() < 1e-6);
        }
    }

    #[test]
    fn render_stereo_with_delay() {
        let engine = AudioEngine::new(44100.0);
        let song = make_simple_song();

        let effects = MasterEffects {
            delay: Some(DelayConfig {
                time: 0.1,
                feedback: 0.3,
                mix: 0.5,
            }),
            reverb: None,
            chorus: None,
            compressor: None,
        };

        let (left, right) = engine.render_stereo(&song, Some(&effects));

        assert!(!left.is_empty());
        assert_eq!(left.len(), right.len());

        // Should still produce audio
        let max_l = left.iter().fold(0.0_f32, |m, &s| m.max(s.abs()));
        assert!(max_l > 0.001, "Should produce audio with delay");
    }

    #[test]
    fn render_stereo_with_reverb() {
        let engine = AudioEngine::new(44100.0);
        let song = make_simple_song();

        let effects = MasterEffects {
            delay: None,
            reverb: Some(ReverbConfig {
                room_size: 0.5,
                damping: 0.5,
                mix: 0.3,
            }),
            chorus: None,
            compressor: None,
        };

        let (left, right) = engine.render_stereo(&song, Some(&effects));

        assert!(!left.is_empty());
        assert_eq!(left.len(), right.len());

        // Should produce audio
        let max_l = left.iter().fold(0.0_f32, |m, &s| m.max(s.abs()));
        assert!(max_l > 0.001, "Should produce audio with reverb");
    }

    #[test]
    fn render_pcm_i16_with_effects() {
        let engine = AudioEngine::new(44100.0);
        let song = make_simple_song();

        let effects = MasterEffects {
            delay: Some(DelayConfig::default()),
            reverb: Some(ReverbConfig::default()),
            chorus: None,
            compressor: None,
        };

        let pcm = engine.render_pcm_i16_with_effects(&song, &effects);

        // Should be interleaved stereo (twice as many samples)
        let mono = engine.render(&song);
        assert_eq!(pcm.len(), mono.len() * 2);

        // Should produce non-zero audio
        let max = pcm.iter().fold(0_i16, |m, &s| m.max(s.abs()));
        assert!(max > 100, "Should produce significant audio");
    }

    #[test]
    fn render_stereo_with_chorus() {
        let engine = AudioEngine::new(44100.0);
        let song = make_simple_song();

        let effects = MasterEffects {
            delay: None,
            reverb: None,
            chorus: Some(ChorusConfig {
                rate: 2.0,
                depth: 0.003,
                mix: 0.5,
            }),
            compressor: None,
        };

        let (left, right) = engine.render_stereo(&song, Some(&effects));

        assert!(!left.is_empty());
        assert_eq!(left.len(), right.len());

        // Should produce audio
        let max_l = left.iter().fold(0.0_f32, |m, &s| m.max(s.abs()));
        assert!(max_l > 0.001, "Should produce audio with chorus");

        // Chorus creates stereo spread, so L and R may differ
        // (after the initial delay fills)
    }

    #[test]
    fn render_stereo_with_compressor() {
        let engine = AudioEngine::new(44100.0);
        let song = make_simple_song();

        let effects = MasterEffects {
            delay: None,
            reverb: None,
            chorus: None,
            compressor: Some(CompressorConfig {
                threshold: -20.0,
                ratio: 4.0,
                attack: 0.001,
                release: 0.1,
                makeup_gain: 0.0,
            }),
        };

        let (left, right) = engine.render_stereo(&song, Some(&effects));

        assert!(!left.is_empty());
        assert_eq!(left.len(), right.len());

        // Should produce audio
        let max_l = left.iter().fold(0.0_f32, |m, &s| m.max(s.abs()));
        assert!(max_l > 0.001, "Should produce audio with compressor");
    }

    #[test]
    fn render_stereo_full_effects_chain() {
        let engine = AudioEngine::new(44100.0);
        let song = make_simple_song();

        // All effects enabled
        let effects = MasterEffects {
            chorus: Some(ChorusConfig::default()),
            delay: Some(DelayConfig::default()),
            reverb: Some(ReverbConfig::default()),
            compressor: Some(CompressorConfig::default()),
        };

        let (left, right) = engine.render_stereo(&song, Some(&effects));

        assert!(!left.is_empty());
        assert_eq!(left.len(), right.len());

        // Should produce audio
        let max_l = left.iter().fold(0.0_f32, |m, &s| m.max(s.abs()));
        assert!(max_l > 0.001, "Full effects chain should produce audio");
    }
}
