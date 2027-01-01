//! Composite instrument node — combines multiple sound sources.
//!
//! Supports three modes:
//! - **Layer**: All children play simultaneously, mixed together
//! - **Split**: Route notes to children by MIDI key range
//! - **Chain**: Audio passes through children in series (for effects)

use std::sync::Arc;

use super::engine::StreamEffects;
use super::sampler::{Sampler, SamplerVoice};
use super::voice::Voice;
use crate::compiler::{Effect, InstrumentConfig};

/// Mode of combination for composite children.
#[derive(Debug, Clone, PartialEq)]
pub enum CompositeMode {
    /// All children play simultaneously.
    Layer,
    /// Route notes by MIDI key range.
    Split,
    /// Audio passes through in series (effects chain).
    Chain,
}

/// One child route. Named routes consume only written aliases. A pitched route
/// consumes literal pitches and raw MIDI keys within its inclusive range.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NoteRoute {
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub low: u8,
    #[serde(default = "highest_key")]
    pub high: u8,
    #[serde(default = "unity")]
    pub gain: f64,
}

fn highest_key() -> u8 { 127 }
fn unity() -> f64 { 1.0 }

impl Default for NoteRoute {
    fn default() -> Self { Self { aliases: Vec::new(), low: 0, high: 127, gain: 1.0 } }
}

impl NoteRoute {
    pub(crate) fn valid(&self) -> bool {
        self.low <= self.high && self.high <= 127 && (0.0..=1.0).contains(&self.gain)
            && self.aliases.len() <= 128
            && self.aliases.iter().all(|name| !name.is_empty() && name.len() <= 48
                && name.as_bytes()[0].is_ascii_lowercase()
                && name.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_'))
    }

    fn matches(&self, key: u8, alias: Option<&str>) -> bool {
        match alias {
            Some(alias) => self.aliases.iter().any(|name| name == alias),
            None => self.aliases.is_empty() && (self.low..=self.high).contains(&key),
        }
    }
}

/// A loaded composite instrument.
#[derive(Debug, Clone)]
pub struct CompositeInstrument {
    pub mode: CompositeMode,
    pub children: Vec<CompositeChild>,
    /// Per-child mix levels (for Layer mode). Length should match children.
    pub mix_levels: Option<Vec<f64>>,
    /// Split points (MIDI note boundaries) for Split mode.
    pub split_points: Option<Vec<u8>>,
    chain_effects: Vec<Effect>,
    routes: Option<Vec<NoteRoute>>,
}

/// A child node in a composite instrument (resolved to a concrete type).
#[derive(Debug, Clone)]
pub enum CompositeChild {
    /// A sampler with zones.
    Sampler(Sampler),
    /// An oscillator with configuration.
    Oscillator(InstrumentConfig),
    AddressedOscillator(InstrumentConfig, Arc<str>),
    /// A nested composite.
    Composite(Box<CompositeInstrument>),
}

impl CompositeChild {
    fn anticipate(&self, notice: super::anticipation::Notice<'_>, gain: f64, output: &mut Vec<super::anticipation::Precursor>) {
        match self {
            Self::Oscillator(config) | Self::AddressedOscillator(config, _) => notice.prepare(config, gain, output),
            Self::Composite(graph) => graph.anticipate(notice, gain, output),
            Self::Sampler(_) => {}
        }
    }
}

impl CompositeInstrument {
    pub fn new_layer(children: Vec<CompositeChild>, mix_levels: Option<Vec<f64>>) -> Self {
        CompositeInstrument {
            mode: CompositeMode::Layer,
            children,
            mix_levels,
            split_points: None,
            chain_effects: Vec::new(),
            routes: None,
        }
    }

    pub fn new_split(children: Vec<CompositeChild>, split_points: Option<Vec<u8>>) -> Self {
        CompositeInstrument {
            mode: CompositeMode::Split,
            children,
            mix_levels: None,
            split_points,
            chain_effects: Vec::new(),
            routes: None,
        }
    }

    pub(crate) fn new_chain(source: CompositeChild, effects: Vec<Effect>) -> Self {
        Self {
            mode: CompositeMode::Chain,
            children: vec![source],
            mix_levels: None,
            split_points: None,
            chain_effects: effects,
            routes: None,
        }
    }

    pub fn new_routed(children: Vec<CompositeChild>, routes: Vec<NoteRoute>) -> Result<Self, String> {
        if !(1..=8).contains(&children.len()) || routes.len() != children.len()
            || routes.iter().any(|route| !route.valid()) {
            return Err("A routed composite needs 1 to 8 valid child routes".into());
        }
        Ok(Self { routes: Some(routes), ..Self::new_layer(children, None) })
    }

    pub(crate) fn anticipate(&self, note: super::anticipation::Notice<'_>, gain: f64, output: &mut Vec<super::anticipation::Precursor>) {
        if let Some(routes) = &self.routes {
            for (child, route) in self.children.iter().zip(routes) {
                if route.matches(note.key, note.alias) && route.gain > 0.0 {
                    child.anticipate(note, gain * route.gain, output);
                }
            }
            return;
        }
        match self.mode {
            CompositeMode::Layer => {
                for (index, child) in self.children.iter().enumerate() {
                    let level = self.mix_levels.as_ref().and_then(|levels| levels.get(index)).copied().unwrap_or(1.0);
                    child.anticipate(note, gain * level, output);
                }
            }
            CompositeMode::Split => {
                let child = if let Some(points) = &self.split_points {
                    let index = points.partition_point(|point| *point <= note.key);
                    self.children.get(index.min(self.children.len().saturating_sub(1)))
                } else {
                    self.children.iter().find(|child| match child {
                        CompositeChild::Sampler(sampler) => sampler.find_zone(note.key).is_some(),
                        _ => true,
                    })
                };
                if let Some(child) = child { child.anticipate(note, gain, output); }
            }
            CompositeMode::Chain => {
                if let Some(child) = self.children.first() { child.anticipate(note, gain, output); }
            }
        }
    }

    fn tail_seconds(&self) -> f64 {
        self.chain_effects
            .iter()
            .map(|effect| match *effect {
                Effect::Delay {
                    seconds,
                    feedback,
                    mix,
                } if mix > 0.0 => seconds * ((0.001_f64.ln() / feedback.ln()).ceil() + 1.0),
                Effect::Reverb { mix, .. } if mix > 0.0 => 1.5,
                _ => 0.0,
            })
            .sum::<f64>()
            .min(8.0)
    }

    pub(crate) fn solo_oscillator(&self) -> Option<&InstrumentConfig> {
        match self.children.as_slice() {
            [CompositeChild::Oscillator(config) | CompositeChild::AddressedOscillator(config, _)]
                if matches!(self.mode, CompositeMode::Layer) && self.mix_levels.is_none() && self.routes.is_none() =>
            {
                Some(config)
            }
            _ => None,
        }
    }

    pub fn release_seconds(&self) -> f64 {
        self.children
            .iter()
            .map(|child| match child {
                CompositeChild::Oscillator(config)
                | CompositeChild::AddressedOscillator(config, _) => config.release.unwrap_or(0.3),
                CompositeChild::Sampler(sampler) => {
                    sampler.envelope.as_ref().map_or(0.1, |env| env.release)
                }
                CompositeChild::Composite(composite) => composite.release_seconds(),
            })
            .fold(0.0, f64::max)
            + self.tail_seconds()
    }

    pub fn trigger_note(
        &self,
        midi_note: u8,
        velocity: f64,
        tuning_pitch: f64,
        engine_sample_rate: f64,
    ) -> Vec<CompositeVoice> {
        self.trigger_spelled_note(midi_note, None, velocity, tuning_pitch, engine_sample_rate)
    }

    pub(crate) fn trigger_spelled_note(
        &self,
        midi_note: u8,
        alias: Option<&str>,
        velocity: f64,
        tuning_pitch: f64,
        engine_sample_rate: f64,
    ) -> Vec<CompositeVoice> {
        if let Some(routes) = &self.routes {
            return self.children.iter().zip(routes)
                .filter(|(_, route)| route.gain > 0.0 && route.matches(midi_note, alias))
                .flat_map(|(child, route)| trigger_child(
                    child, midi_note, alias, velocity * route.gain, tuning_pitch, engine_sample_rate,
                ))
                .collect();
        }
        match self.mode {
            CompositeMode::Layer => {
                // All children play simultaneously
                let mut voices = Vec::new();
                for (i, child) in self.children.iter().enumerate() {
                    let mix = self
                        .mix_levels
                        .as_ref()
                        .and_then(|levels| levels.get(i).copied())
                        .unwrap_or(1.0);

                    let child_voices = trigger_child(
                        child,
                        midi_note,
                        alias,
                        velocity * mix,
                        tuning_pitch,
                        engine_sample_rate,
                    );
                    voices.extend(child_voices);
                }
                voices
            }
            CompositeMode::Split => {
                // Route to the child covering this note's range
                if let Some(split_pts) = &self.split_points {
                    // Find which child covers this MIDI note
                    let mut child_idx = 0;
                    for (i, &pt) in split_pts.iter().enumerate() {
                        if midi_note >= pt {
                            child_idx = i + 1;
                        }
                    }
                    child_idx = child_idx.min(self.children.len().saturating_sub(1));

                    if let Some(child) = self.children.get(child_idx) {
                        trigger_child(child, midi_note, alias, velocity, tuning_pitch, engine_sample_rate)
                    } else {
                        Vec::new()
                    }
                } else {
                    // No explicit split points — try each child and use the one
                    // that has a zone for this note
                    for child in &self.children {
                        let voices = trigger_child(
                            child,
                            midi_note,
                            alias,
                            velocity,
                            tuning_pitch,
                            engine_sample_rate,
                        );
                        if !voices.is_empty() {
                            return voices;
                        }
                    }
                    Vec::new()
                }
            }
            CompositeMode::Chain => {
                let Some(source) = self.children.first() else {
                    return Vec::new();
                };
                let voices = trigger_child(
                    source,
                    midi_note,
                    alias,
                    velocity,
                    tuning_pitch,
                    engine_sample_rate,
                );
                if self.chain_effects.is_empty() || voices.is_empty() {
                    return voices;
                }
                vec![CompositeVoice::Chain(ChainedVoice {
                    voices,
                    effects: Box::new(StreamEffects::for_route(
                        &self.chain_effects,
                        engine_sample_rate,
                    )),
                    tail: (self.tail_seconds() * engine_sample_rate).ceil() as usize,
                })]
            }
        }
    }
}

/// Convert MIDI note to frequency using the tuning pitch.
fn midi_to_freq(midi_note: u8, tuning_pitch: f64) -> f64 {
    tuning_pitch * (2.0_f64).powf((midi_note as f64 - 69.0) / 12.0)
}

fn trigger_child(
    child: &CompositeChild,
    midi_note: u8,
    alias: Option<&str>,
    velocity: f64,
    tuning_pitch: f64,
    engine_sample_rate: f64,
) -> Vec<CompositeVoice> {
    match child {
        CompositeChild::Sampler(sampler) => sampler
            .start_voice(midi_note, velocity, tuning_pitch, engine_sample_rate)
            .map(CompositeVoice::Sampler)
            .into_iter()
            .collect(),
        CompositeChild::Oscillator(config) | CompositeChild::AddressedOscillator(config, _) => {
            let mut voice = Voice::with_config(engine_sample_rate, config);
            if let CompositeChild::AddressedOscillator(_, id) = child {
                voice.address_rack_node(id.clone());
            }
            let freq = midi_to_freq(midi_note, tuning_pitch);
            voice.note_on(freq, velocity);
            vec![CompositeVoice::Oscillator(voice)]
        }
        CompositeChild::Composite(composite) => {
            composite.trigger_spelled_note(midi_note, alias, velocity, tuning_pitch, engine_sample_rate)
        }
    }
}

/// A voice from a composite instrument (wraps the underlying voice type).
#[derive(Debug, Clone)]
pub enum CompositeVoice {
    Sampler(SamplerVoice),
    Oscillator(Voice),
    Chain(ChainedVoice),
}

#[derive(Debug, Clone)]
pub struct ChainedVoice {
    voices: Vec<CompositeVoice>,
    effects: Box<StreamEffects>,
    tail: usize,
}

impl CompositeVoice {
    pub fn next_sample(&mut self) -> f64 {
        self.next_sample_bent(0.0)
    }

    pub(crate) fn next_sample_bent(&mut self, semitones: f64) -> f64 {
        match self {
            CompositeVoice::Sampler(v) => v.next_sample_bent((semitones / 12.0).exp2()),
            CompositeVoice::Oscillator(v) => v.next_sample_bent(semitones * 100.0),
            CompositeVoice::Chain(ChainedVoice {
                voices,
                effects,
                tail,
            }) => {
                let dry = if voices.iter().all(Self::is_finished) {
                    if *tail == 0 {
                        return 0.0;
                    }
                    *tail -= 1;
                    0.0
                } else {
                    let sum: f64 = voices
                        .iter_mut()
                        .map(|voice| voice.next_sample_bent(semitones))
                        .sum();
                    (sum / voices.len() as f64) as f32
                };
                let (left, right) = effects.process(dry, dry);
                f64::from((left + right) * 0.5)
            }
        }
    }

    pub(crate) fn set_rack_parameter(&mut self, node: &str, parameter: &str, value: f64) {
        match self {
            Self::Oscillator(voice) => voice.set_rack_parameter(node, parameter, value),
            Self::Chain(chain) => {
                for voice in &mut chain.voices {
                    voice.set_rack_parameter(node, parameter, value);
                }
            }
            Self::Sampler(_) => {}
        }
    }

    pub fn note_off(&mut self) {
        match self {
            CompositeVoice::Sampler(v) => v.note_off(),
            CompositeVoice::Oscillator(v) => v.note_off(),
            CompositeVoice::Chain(ChainedVoice { voices, .. }) => {
                voices.iter_mut().for_each(Self::note_off)
            }
        }
    }

    pub fn is_finished(&self) -> bool {
        match self {
            CompositeVoice::Sampler(v) => v.is_finished(),
            CompositeVoice::Oscillator(v) => v.is_finished(),
            CompositeVoice::Chain(ChainedVoice { voices, tail, .. }) => {
                *tail == 0 && voices.iter().all(Self::is_finished)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::sampler::{LoadedZone, SampleBuffer};
    use super::*;

    fn make_sine_buffer(freq: f64, duration: f64, sample_rate: u32) -> SampleBuffer {
        let num_samples = (sample_rate as f64 * duration) as usize;
        let data: Vec<f64> = (0..num_samples)
            .map(|i| {
                let t = i as f64 / sample_rate as f64;
                (2.0 * std::f64::consts::PI * freq * t).sin()
            })
            .collect();
        SampleBuffer::new(data, sample_rate)
    }

    fn make_zone(low: u8, high: u8, root: u8) -> LoadedZone {
        LoadedZone {
            key_range_low: low,
            key_range_high: high,
            root_note: root,
            fine_tune_cents: 0.0,
            fixed_pitch: false,
            sample_rate: 44100,
            loop_start: None,
            loop_end: None,
            buffer: make_sine_buffer(440.0, 0.5, 44100),
        }
    }

    #[test]
    fn layer_mode_multiple_voices() {
        let sampler1 = Sampler::new(vec![make_zone(0, 127, 60)], false);
        let sampler2 = Sampler::new(vec![make_zone(0, 127, 60)], false);

        let composite = CompositeInstrument::new_layer(
            vec![
                CompositeChild::Sampler(sampler1),
                CompositeChild::Sampler(sampler2),
            ],
            Some(vec![0.7, 0.3]),
        );

        let voices = composite.trigger_note(60, 1.0, 440.0, 44100.0);
        assert_eq!(voices.len(), 2, "Layer mode should produce 2 voices");
    }

    #[test]
    fn split_mode_routes_to_correct_child() {
        let low_sampler = Sampler::new(vec![make_zone(0, 60, 48)], false);
        let high_sampler = Sampler::new(vec![make_zone(61, 127, 72)], false);

        let composite = CompositeInstrument::new_split(
            vec![
                CompositeChild::Sampler(low_sampler),
                CompositeChild::Sampler(high_sampler),
            ],
            None,
        );

        // C4 (60) should find the low sampler
        let voices_low = composite.trigger_note(60, 1.0, 440.0, 44100.0);
        assert_eq!(voices_low.len(), 1, "Split should find zone for note 60");

        // C5 (72) should find the high sampler
        let voices_high = composite.trigger_note(72, 1.0, 440.0, 44100.0);
        assert_eq!(voices_high.len(), 1, "Split should find zone for note 72");
    }

    #[test]
    fn split_mode_with_explicit_points() {
        let child1 = Sampler::new(vec![make_zone(0, 127, 48)], false);
        let child2 = Sampler::new(vec![make_zone(0, 127, 72)], false);

        let composite = CompositeInstrument::new_split(
            vec![
                CompositeChild::Sampler(child1),
                CompositeChild::Sampler(child2),
            ],
            Some(vec![60]), // Split at MIDI 60
        );

        // Note 50 should go to child 0
        let v1 = composite.trigger_note(50, 1.0, 440.0, 44100.0);
        assert_eq!(v1.len(), 1);

        // Note 72 should go to child 1
        let v2 = composite.trigger_note(72, 1.0, 440.0, 44100.0);
        assert_eq!(v2.len(), 1);
    }

    #[test]
    fn composite_voices_produce_sound() {
        let sampler = Sampler::new(vec![make_zone(0, 127, 69)], false);
        let composite =
            CompositeInstrument::new_layer(vec![CompositeChild::Sampler(sampler)], None);

        let mut voices = composite.trigger_note(69, 1.0, 440.0, 44100.0);
        assert_eq!(voices.len(), 1);

        let mut max = 0.0_f64;
        for _ in 0..4410 {
            let s = voices[0].next_sample();
            max = max.max(s.abs());
        }

        assert!(max > 0.1, "Composite voice should produce sound, max={max}");
    }

    #[test]
    fn effect_chain_renders_a_delayed_sample_after_the_dry_voice_finishes() {
        let sample = LoadedZone {
            buffer: make_sine_buffer(440.0, 0.025, 44100),
            ..make_zone(0, 127, 69)
        };
        let sampler = Sampler::new(vec![sample], true);
        let chain = CompositeInstrument::new_chain(
            CompositeChild::Sampler(sampler),
            vec![Effect::Delay {
                seconds: 0.1,
                feedback: 0.0,
                mix: 1.0,
            }],
        );
        let mut voice = chain.trigger_note(69, 1., 440., 44100.).remove(0);
        let output: Vec<_> = (0..6000).map(|_| voice.next_sample()).collect();
        assert!(output[..4000].iter().all(|sample| sample.abs() < 1e-6));
        assert!(output[4410..5510].iter().any(|sample| sample.abs() > 0.05));
        assert!(voice.is_finished());
    }

    #[test]
    fn rack_gain_reaches_only_the_addressed_oscillator_through_a_chain() {
        let patch = InstrumentConfig {
            waveform: "sine".into(),
            mixer: Some(0.4),
            ..InstrumentConfig::default()
        };
        let lead = CompositeInstrument::new_chain(
            CompositeChild::AddressedOscillator(patch.clone(), "lead".into()),
            vec![Effect::Delay {
                seconds: 0.05,
                feedback: 0.0,
                mix: 0.15,
            }],
        );
        let preset = CompositeInstrument::new_layer(
            vec![
                CompositeChild::Composite(Box::new(lead)),
                CompositeChild::AddressedOscillator(patch, "bass".into()),
            ],
            None,
        );
        let mut voices = preset.trigger_note(60, 1.0, 440.0, 44100.0);
        let mut unchanged = voices.clone();
        for voice in &mut voices {
            voice.set_rack_parameter("lead", "mixer", 0.0);
        }
        let (mut muted_peak, mut reference_peak) = (0.0_f64, 0.0_f64);
        for frame in 0..8192 {
            let muted = voices[0].next_sample();
            let reference = unchanged[0].next_sample();
            assert_eq!(voices[1].next_sample(), unchanged[1].next_sample());
            if frame > 6000 {
                muted_peak = muted_peak.max(muted.abs());
                reference_peak = reference_peak.max(reference.abs());
            }
        }
        assert!(reference_peak > 0.005);
        assert!(muted_peak < reference_peak * 0.001);
    }

    #[test]
    fn nested_composite() {
        let sampler = Sampler::new(vec![make_zone(0, 127, 60)], false);
        let inner = CompositeInstrument::new_layer(vec![CompositeChild::Sampler(sampler)], None);
        let outer =
            CompositeInstrument::new_layer(vec![CompositeChild::Composite(Box::new(inner))], None);

        let voices = outer.trigger_note(60, 1.0, 440.0, 44100.0);
        assert_eq!(voices.len(), 1, "Nested composite should produce 1 voice");
    }

    #[test]
    fn layer_mix_levels() {
        let sampler1 = Sampler::new(vec![make_zone(0, 127, 69)], false);
        let sampler2 = Sampler::new(vec![make_zone(0, 127, 69)], false);

        // Full volume vs half volume
        let composite = CompositeInstrument::new_layer(
            vec![
                CompositeChild::Sampler(sampler1),
                CompositeChild::Sampler(sampler2),
            ],
            Some(vec![1.0, 0.5]),
        );

        let mut voices = composite.trigger_note(69, 1.0, 440.0, 44100.0);

        // Skip attack transient
        for _ in 0..500 {
            for v in voices.iter_mut() {
                v.next_sample();
            }
        }

        let s1 = voices[0].next_sample().abs();
        let s2 = voices[1].next_sample().abs();

        // s2 should be about half of s1 (due to mix_levels applied via velocity)
        if s1 > 0.01 {
            let ratio = s2 / s1;
            assert!(
                (ratio - 0.5).abs() < 0.2,
                "Mix level 0.5 should produce ~50% amplitude, ratio={ratio}"
            );
        }
    }

    #[test]
    fn voice_note_off_and_finish() {
        let sampler = Sampler::new(vec![make_zone(0, 127, 69)], false);
        let composite =
            CompositeInstrument::new_layer(vec![CompositeChild::Sampler(sampler)], None);

        let mut voices = composite.trigger_note(69, 1.0, 440.0, 44100.0);
        assert!(!voices[0].is_finished());

        // Play a bit, then release
        for _ in 0..100 {
            voices[0].next_sample();
        }
        voices[0].note_off();

        // Should eventually finish
        let mut finished = false;
        for _ in 0..100000 {
            voices[0].next_sample();
            if voices[0].is_finished() {
                finished = true;
                break;
            }
        }
        assert!(finished, "Voice should finish after note_off");
    }
}

#[cfg(test)]
mod spelling_tests {
    use super::*;
    use crate::{compiler::EventKind, package::SongPackage, dsp::engine::AudioEngine};

    #[test]
    fn trackless_spelling_routes_identical_midi_keys_to_independent_children() {
        let code = "const split = Composite([{ instrument: Oscillator({type: 'sine', mixer: 0.1}), aliases: ['kick'] }, { instrument: Oscillator({type: 'triangle', mixer: 0.1}), low: C1, high: C3 }])\nsplit.noteNames = {kick: 'C2'}\nsong.instrument = split\nkick C2 1";
        let package = SongPackage::compile(code).unwrap();
        let encoded = package.to_bytes().unwrap();
        let reopened = SongPackage::from_bytes(&encoded).unwrap();
        let events: Vec<_> = reopened.score().events.iter().filter_map(|event| {
            if let EventKind::Note { pitch, instrument, .. } = &event.kind {
                assert!(event.track_name.is_none());
                Some((pitch.as_str(), instrument.trigger_alias.as_deref()))
            } else { None }
        }).collect();
        assert_eq!(events, [("C2", Some("kick")), ("C2", None)]);
        let engine = AudioEngine::new(8_000.0);
        let all = engine.render(package.score());
        let kick = SongPackage::compile(&code.replace("kick C2 1", "kick 1")).unwrap();
        let bass = SongPackage::compile(&code.replace("kick C2 1", "C2 1")).unwrap();
        let kick = engine.render(kick.score());
        let bass = engine.render(bass.score());
        assert_ne!(kick, bass);
        assert_eq!(engine.render(reopened.score()), all);
        assert_ne!(all, kick);
        assert_ne!(all, bass);
        let config = reopened.score().events.iter().find_map(|event| match &event.kind {
            EventKind::Note { instrument, .. } => instrument.composite.as_ref(),
            _ => None,
        }).unwrap();
        let graph = engine.inline_graph(config).unwrap();
        let kick = graph.trigger_spelled_note(36, Some("kick"), 1.0, 440.0, 8_000.0);
        let bass = graph.trigger_note(36, 1.0, 440.0, 8_000.0);
        assert_eq!((kick.len(), bass.len()), (1, 1));
        assert!(graph.trigger_spelled_note(36, Some("hat"), 1.0, 440.0, 8_000.0).is_empty());
    }
}
