use std::{collections::{BTreeMap, BTreeSet, HashMap, HashSet}, rc::Rc};

pub(crate) const MAX_SCORE_EVENTS: usize = 100_000;
const MAX_TRACK_DEPTH: usize = 32;
const MAX_EXPANSION_STEPS: usize = 200_000;
const MAX_LOOP_ITERATIONS: usize = 10_000;
pub(crate) const MAX_EFFECT_ROUTES: usize = 64;
pub(crate) const MAX_EFFECTS_PER_ROUTE: usize = 8;
pub(crate) const MAX_ROUTE_BUFFER_SECONDS: f64 = 64.0;
use serde::{Deserialize, Serialize};

use crate::{ast::*, dsp::engine::note_to_midi, vocal::{
    VocalCue, VocalOverlap, VocalPreset, VocalRelease, VocalSettings,
}};

mod scheduled;

// ── Song End Mode ───────────────────────────────────────────

/// Controls how the engine determines the total output length.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum EndMode {
    /// Hard cut when the last note's gate ends (note-off).
    Gate,
    /// Wait for all envelope releases to finish.
    Release,
    /// Wait for all notes and effects to finish (default).
    Tail,
}

impl Default for EndMode {
    fn default() -> Self {
        EndMode::Tail
    }
}

// ── Instrument Configuration ────────────────────────────────

/// Built-in instrument configuration resolved at compile time.
///
/// Tracks are independent units — they receive instruments through parameters
/// or inherit the parent track's instrument. The song context is passed
/// implicitly, so `const` values at song level are accessible.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InstrumentConfig {
    /// Basic waveform or a bounded additive sine oscillator.
    pub waveform: String,
    /// Gains of the fundamental and consecutive harmonics.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub partials: Option<Vec<f64>>,
    /// Gain multiplier per harmonic step above the fundamental.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub brightness: Option<f64>,
    /// Low-pass cutoff in Hz.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lowpass: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cutoff: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resonance: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cutoff_envelope: Option<FilterEnvelope>,
    /// Per-note pitch envelope with a signed depth in cents.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pitch_envelope: Option<ModulationEnvelope>,
    /// Monophonic legato glide in seconds. A score also limits this to the overlap.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub glide: Option<f64>,
    /// Add this many cutoff steps when MIDI CC1 is fully raised (24 steps per octave).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mod_wheel_cutoff: Option<f64>,
    /// A quiet oscillator pair offset above and below the main oscillator in cents.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unison_detune: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub glide_group: Option<[usize; 2]>,
    /// High-pass cutoff in Hz.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub highpass: Option<f64>,
    /// Shared modulation oscillator rate in Hz.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tremolo_rate: Option<f64>,
    /// Tremolo amount, zero to one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tremolo_depth: Option<f64>,
    /// Peak pitch deviation in cents.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vibrato_depth: Option<f64>,
    /// Peak low-pass cutoff deviation in octaves.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filter_motion: Option<f64>,
    /// ADSR envelope attack time in seconds (None = use engine default).
    pub attack: Option<f64>,
    /// ADSR envelope decay time in seconds.
    pub decay: Option<f64>,
    /// ADSR envelope sustain level [0, 1].
    pub sustain: Option<f64>,
    /// ADSR envelope release time in seconds.
    pub release: Option<f64>,
    /// Detune in cents.
    pub detune: Option<f64>,
    /// Mix level [0, 1].
    pub mixer: Option<f64>,
    /// Preset reference name (from `loadPreset("name")`).
    /// Used for compile-time extraction and runtime preloading.
    pub preset_ref: Option<String>,
    /// Source-only map from a quoted choir cue to an ordinary sampler preset.
    #[serde(skip)]
    pub choir_vowels: Option<BTreeMap<String, String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice: Option<VocalSettings>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice_id: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice_cue: Option<VocalCue>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chip: Option<crate::chip::ChipSettings>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chip_id: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub composite: Option<InlineComposite>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger_alias: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub precursor_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub precursor_gain: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lookahead_seconds: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InlineComposite {
    pub routes: Vec<crate::dsp::composite::NoteRoute>,
    pub children: Vec<InstrumentConfig>,
}

impl InstrumentConfig {
    pub(crate) fn preset_dependencies(&self, names: &mut Vec<String>) {
        if let Some(name) = &self.preset_ref { names.push(name.clone()); }
        if let Some(composite) = &self.composite {
            for child in &composite.children { child.preset_dependencies(names); }
        }
    }

    fn for_trigger(&self, alias: Option<&str>, lookahead: Option<f64>) -> Self {
        let mut instrument = self.clone();
        instrument.lookahead_seconds = lookahead;
        if self.composite.is_some() || self.preset_ref.is_some() {
            instrument.trigger_alias = alias.map(str::to_owned);
        }
        instrument
    }
}

impl InstrumentConfig {
    pub(crate) fn wheel_cutoff_amount(&self) -> f64 {
        self.mod_wheel_cutoff.unwrap_or(if self.cutoff.is_some() || self.lowpass.is_some() {
            24.0
        } else {
            0.0
        })
    }
}

impl Default for InstrumentConfig {
    fn default() -> Self {
        InstrumentConfig {
            waveform: "triangle".to_string(),
            partials: None,
            brightness: None,
            lowpass: None,
            cutoff: None,
            resonance: None,
            cutoff_envelope: None,
            pitch_envelope: None,
            glide: None,
            mod_wheel_cutoff: None,
            unison_detune: None,
            glide_group: None,
            highpass: None,
            tremolo_rate: None,
            tremolo_depth: None,
            vibrato_depth: None,
            filter_motion: None,
            attack: None,
            decay: None,
            sustain: None,
            release: None,
            detune: None,
            mixer: None,
            preset_ref: None,
            choir_vowels: None,
            voice: None,
            voice_id: None,
            voice_cue: None,
            chip: None,
            chip_id: None,
            composite: None,
            trigger_alias: None,
            precursor_ms: None,
            precursor_gain: None,
            lookahead_seconds: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ModulationEnvelope {
    pub attack: f64,
    pub decay: f64,
    pub sustain: f64,
    pub release: f64,
    pub depth: f64,
}

pub type FilterEnvelope = ModulationEnvelope;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TrackParameter {
    Volume,
    Expression,
    PitchBend,
    Cutoff,
    Resonance,
}

impl TrackParameter {
    pub(crate) fn parse(name: &str) -> Option<Self> {
        match name {
            "volume" => Some(Self::Volume),
            "expression" => Some(Self::Expression),
            "pitchBend" => Some(Self::PitchBend),
            "cutoff" => Some(Self::Cutoff),
            "resonance" => Some(Self::Resonance),
            _ => None,
        }
    }

    pub(crate) fn accepts(self, value: f64) -> bool {
        match self {
            Self::Volume | Self::Expression => (0.0..=1.0).contains(&value),
            Self::PitchBend => (-96.0..=96.0).contains(&value),
            Self::Cutoff | Self::Resonance => (0.0..=127.0).contains(&value),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrackCurve {
    pub parameter: TrackParameter,
    /// Offsets in song beats, relative to the assignment.
    pub points: Vec<[f64; 2]>,
}

impl TrackCurve {
    pub(crate) const MAX_POINTS: usize = 8192;

    pub(crate) fn value_at(&self, beat: f64) -> Option<f64> {
        let next = self.points.partition_point(|point| point[0] <= beat);
        match next {
            0 => None,
            index if index == self.points.len() => Some(self.points[index - 1][1]),
            index => {
                let [start, first] = self.points[index - 1];
                let [end, last] = self.points[index];
                Some(first + (last - first) * (beat - start) / (end - start))
            }
        }
    }

    pub(crate) fn valid(&self) -> bool {
        (1..=Self::MAX_POINTS).contains(&self.points.len())
            && self.points.iter().all(|[beat, value]| {
                beat.is_finite() && *beat >= 0.0 && self.parameter.accepts(*value)
            })
            && self.points.windows(2).all(|pair| pair[0][0] < pair[1][0])
    }
}

// ── Event List (Compiler Output) ────────────────────────────

/// The compiled output: a flat list of timed events.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EventList {
    /// All events sorted by time.
    pub events: Vec<Event>,
    /// Total duration of the song in beats (cursor position at end).
    pub total_beats: f64,
    /// How the engine should determine the end of the audio.
    pub end_mode: EndMode,
}

/// A single scheduled event.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Event {
    /// When this event fires, in beats from the start.
    pub time: f64,
    pub kind: EventKind,
    /// Track that produced this event (None = top-level).
    pub track_name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum EventKind {
    /// Play a note.
    Note {
        pitch: String,
        velocity: f64,
        /// Audible gate time in beats (how long the note sounds).
        gate: f64,
        /// Instrument configuration for this note.
        instrument: InstrumentConfig,
        /// Source byte offset (for editor highlighting).
        source_start: usize,
        /// Source byte end offset.
        source_end: usize,
        /// A resolved musical configuration for a note from an isolated call.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        state: Option<NoteState>,
    },
    /// Start a sub-track.
    TrackStart {
        track_name: String,
        velocity: Option<f64>,
        play_duration: Option<f64>,
        args: Vec<String>,
    },
    /// Set a property.
    SetProperty { target: String, value: String },
    /// An ordered effect route owned by one call. Notes reference it by ID.
    EffectRoute { id: u32, effects: Vec<Effect> },
    SignalBus { name: String },
    EffectReturn { bus: String, gain: f64, effects: Vec<Effect> },
    TrackAutomation { id: usize, curves: Vec<TrackCurve> },
    /// A shared value changes at this event's playback position.
    SongWrite { property: String, value: f64 },
    /// Preset reference (for compile-time extraction / preloading).
    PresetRef { name: String },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NoteState {
    pub tuning_pitch: f64,
    pub beats_per_minute: f64,
    pub gain: f64,
    pub effect_route: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub automation_route: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub send: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Effect {
    Compressor(crate::dsp::compressor::CompressorSettings),
    Sidechain { bus: String, settings: crate::dsp::compressor::CompressorSettings },
    Delay { seconds: f64, feedback: f64, mix: f64 },
    Reverb { room_size: f64, damping: f64, mix: f64 },
}

impl Effect {
    pub(crate) fn buffer_seconds(&self) -> f64 {
        match self {
            Self::Delay { seconds, .. } => *seconds,
            Self::Reverb { .. } => 0.5,
            Self::Compressor(_) | Self::Sidechain { .. } => 0.0,
        }
    }
}

// ── Cursor Context ──────────────────────────────────────────

/// State snapshot at a given cursor position in the source.
/// Used by the editor to determine what instrument/BPM/etc. is active
/// at the cursor, enabling features like piano keyboard preview.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CursorContext {
    /// The instrument configuration active at the cursor.
    pub instrument: InstrumentConfig,
    /// The track the cursor is inside (None = top-level).
    pub track_name: Option<String>,
    /// Default note length in beats at the cursor.
    pub note_length: f64,
    /// Beats per minute at the cursor.
    pub bpm: f64,
    /// Tuning reference pitch (A4) in Hz at the cursor.
    pub tuning_pitch: f64,
    /// Beat position at the cursor.
    pub cursor_beat: f64,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub(crate) struct EditorOrigin {
    pub(crate) placement: Option<usize>,
    pub(crate) instrument: Option<usize>,
    pub(crate) chord_member: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) member_span: Option<[usize; 2]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) alias: Option<String>,
    pub(crate) step: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) written_pitch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) pitch_shift: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) track_shift: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) pitch_target: Option<String>,
    pub(crate) generated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub choir_vowel: Option<String>,
}

#[derive(Debug, Serialize)]
pub(crate) struct EditorInstrument {
    key: String,
    name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    config: Option<InstrumentConfig>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    muted: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    soloed: bool,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    hits: BTreeMap<String, DrumHit>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct DrumHit {
    pub(crate) note: String,
    pub(crate) midi: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) voice_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct KitBinding {
    pub(crate) preset: String,
    pub(crate) voice_id: String,
    pub(crate) midi: u8,
}

#[derive(Clone, Default)]
struct ResolvedInstrument {
    config: InstrumentConfig,
    origin: Option<usize>,
    binding: Option<String>,
    muted: bool,
}

#[derive(Debug, Serialize)]
pub(crate) struct EditorPlacement {
    pub(crate) track: String,
    pub(crate) source_start: usize,
    source_end: usize,
    pub(crate) beat: f64,
    pub(crate) end_beat: f64,
    pub(crate) parent: Option<usize>,
    pub(crate) generated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pitch_shift: Option<i32>,
}

struct LocatedEvent {
    event: Event,
    origin: EditorOrigin,
}

#[derive(Debug, Serialize)]
pub(crate) struct SourceTiming {
    pub span_start: usize,
    pub span_end: usize,
    pub placement: Option<usize>,
    pub beat: f64,
    pub end: f64,
    pub tempo: f64,
    pub tuning: f64,
    pub instrument: Option<usize>,
    pub generated: bool,
}

pub(crate) struct EditorScore {
    pub libraries: Vec<crate::libraries::SampleLibrary>,
    pub score: EventList,
    pub cursor_beat: f64,
    pub source_timing: Vec<SourceTiming>,
    pub origins: Vec<EditorOrigin>,
    pub placements: Vec<EditorPlacement>,
    pub instruments: Vec<EditorInstrument>,
    pub kit_bindings: Vec<KitBinding>,
}

// ── Compiler ────────────────────────────────────────────────

/// Compile context: tracks state during compilation.
struct CompileCtx {
    /// Default note length in beats (e.g., 1/4 = 0.25).
    default_note_length: f64,
    drum_maps: HashMap<String, BTreeMap<String, DrumHit>>,
    kit_bindings: BTreeSet<KitBinding>,
    /// Song end mode.
    end_mode: EndMode,
    /// Current instrument configuration (default = Triangle).
    current_instrument: ResolvedInstrument,
    /// Current cursor position in beats.
    cursor: f64,
    /// Maximum cursor position reached by any track (for total_beats).
    /// Track calls are async (parallel) — they don't advance the caller's
    /// cursor. This field captures the furthest beat any track reached.
    max_cursor: f64,
    /// Name of the track currently being compiled (None = top-level).
    current_track_name: Option<String>,
    /// Collected events.
    events: Vec<LocatedEvent>,
    placements: Option<Vec<EditorPlacement>>,
    source_timing: Vec<SourceTiming>,
    active_placement: Option<usize>,
    loop_depth: usize,
    /// Track definitions available for lookup.
    /// Song-level const bindings: `const name = Oscillator({...})`.
    consts: HashMap<String, ResolvedInstrument>,
    numbers: HashMap<String, f64>,
    pitches: HashMap<String, i32>,
    param_pitches: Rc<HashMap<String, i32>>,
    pitch: PitchScope,
    expansion_steps: usize,
    /// Active parameter bindings during track body compilation.
    param_bindings: Rc<HashMap<String, ResolvedInstrument>>,
    instrument_ids: HashMap<String, usize>,
    instrument_sites: HashMap<String, String>,
    instrument_counts: HashMap<String, usize>,
    instruments: Vec<EditorInstrument>,
    solo: HashSet<String>,
    song_values: HashMap<String, f64>,
    song_instrument: Option<ResolvedInstrument>,
    track_values: Rc<HashMap<String, f64>>,
    track_tempo: f64,
    track_tuning: f64,
    track_gain: f64,
}

#[derive(Clone, Copy)]
struct PitchScope {
    root: i32,
    inherited: i32,
    local: i32,
    forced: Option<i32>,
}

impl Default for PitchScope {
    fn default() -> Self {
        Self { root: 69, inherited: 0, local: 0, forced: None }
    }
}

impl PitchScope {
    fn offset(self) -> i32 {
        self.inherited + self.forced.unwrap_or(self.local)
    }
}

impl CompileCtx {
    fn new() -> Self {
        CompileCtx {
            default_note_length: 1.0, // default: 1 beat
            drum_maps: HashMap::new(),
            kit_bindings: BTreeSet::new(),
            end_mode: EndMode::Tail,
            current_instrument: ResolvedInstrument::default(),
            cursor: 0.0,
            max_cursor: 0.0,
            current_track_name: None,
            events: Vec::new(),
            placements: None,
            source_timing: Vec::new(),
            active_placement: None,
            loop_depth: 0,
            consts: HashMap::new(),
            numbers: HashMap::new(),
            pitches: HashMap::new(),
            param_pitches: Rc::default(),
            pitch: PitchScope::default(),
            expansion_steps: 0,
            param_bindings: Rc::default(),
            instrument_ids: HashMap::new(),
            instrument_sites: HashMap::new(),
            instrument_counts: HashMap::new(),
            instruments: Vec::new(),
            solo: HashSet::new(),
            song_values: HashMap::new(),
            song_instrument: None,
            track_values: Rc::default(),
            track_tempo: 120.0,
            track_tuning: 440.0,
            track_gain: 1.0,
        }
    }

    fn audible(&self, instrument: &ResolvedInstrument) -> bool {
        !instrument.muted && (self.solo.is_empty()
            || instrument.binding.as_ref().is_some_and(|name| self.solo.contains(name)))
    }

    fn emit(&mut self, mut kind: EventKind) -> Result<(), String> {
        if let EventKind::Note { instrument, .. } = &mut kind {
            instrument.choir_vowels = None;
            if !self.audible(&self.current_instrument) {
                // Keep voice text and timing available to inspection without preparing sound.
                *instrument = InstrumentConfig {
                    waveform: "silence".into(),
                    release: instrument.release,
                    voice: instrument.voice,
                    voice_id: instrument.voice_id,
                    voice_cue: instrument.voice_cue.take(),
                    ..InstrumentConfig::default()
                };
            }
        }
        if self.events.len() >= MAX_SCORE_EVENTS {
            return Err("Songwalker event count exceeds the finite score budget".into());
        }
        if !self.cursor.is_finite() || self.cursor < 0.0 {
            return Err("Invalid beat position".into());
        }
        self.events.push(LocatedEvent {
            event: Event {
                time: self.cursor,
                kind,
                track_name: self.current_track_name.clone(),
            },
            origin: EditorOrigin {
                placement: self.active_placement,
                instrument: self.current_instrument.origin,
                generated: self.loop_depth > 0,
                ..EditorOrigin::default()
            },
        });
        Ok(())
    }

    fn step(&mut self) -> Result<(), String> {
        self.expansion_steps += 1;
        if self.expansion_steps > MAX_EXPANSION_STEPS {
            return Err("Songwalker compile expansion exceeds the finite score budget".into());
        }
        Ok(())
    }

    fn resolve_duration(&self, dur: &Option<DurationExpr>) -> f64 {
        match dur {
            Some(d) => duration_to_beats(d, self.default_note_length),
            None => self.default_note_length,
        }
    }

    fn resolve_step(&self, step: &Option<DurationExpr>) -> f64 {
        step.as_ref().map_or(0.0, |step| duration_to_beats(step, self.default_note_length))
    }

    fn resolve_note(&self, token: &str, offset: usize) -> Result<(String, Option<String>), String> {
        if crate::dsp::engine::note_to_midi(token).is_some() {
            return Ok((token.into(), None));
        }
        let hit = self.current_instrument.binding.as_ref()
            .and_then(|name| self.drum_maps.get(name))
            .and_then(|map| map.get(token))
            .ok_or_else(|| format!("Unknown hit '{token}' on the current instrument at byte {offset}"))?;
        Ok((hit.note.clone(), Some(token.into())))
    }

    fn note_transpose(&self, written: &str, alias: Option<&str>, target: &Option<Expr>) -> Result<i32, String> {
        let Some(target) = target else { return Ok(0) };
        if alias.is_some() {
            return Err("Named drum hits cannot use ^pitch".into());
        }
        let written = note_to_midi(written).ok_or_else(|| format!("Invalid pitch '{written}'"))?;
        Ok(require_pitch(self, target)? - checked_pitch(written)?)
    }
}

impl EditorOrigin {
    fn set_pitch(&mut self, written: String, shift: i32, track_shift: i32, target: &Option<Expr>) {
        if shift != 0 || target.is_some() {
            self.written_pitch = Some(written);
            self.pitch_shift = Some(shift);
        }
        self.track_shift = (track_shift != 0).then_some(track_shift);
        self.pitch_target = target.as_ref().map(expr_to_string);
    }
}

/// Convert a DurationExpr to a beat count.
fn duration_to_beats(dur: &DurationExpr, default: f64) -> f64 {
    match dur {
        DurationExpr::Beats(n) => *n,
        DurationExpr::Inverse(n) => 1.0 / n,
        DurationExpr::Fraction(n, m) => n / m,
        DurationExpr::Dots(count) => default * (*count as f64),
    }
}

fn expr_to_string(expr: &Expr) -> String {
    match expr {
        Expr::Identifier(s) => s.clone(),
        Expr::StringLit(s) => s.clone(),
        Expr::Number(n) => format!("{n}"),
        Expr::RegexLit(s) => s.clone(),
        Expr::FunctionCall { function, .. } => format!("{function}(...)"),
        _ => format!("{expr:?}"),
    }
}

// ── Public API ──────────────────────────────────────────────

/// Compile a parsed program into one validated, finite event list.
pub fn compile(program: &Program) -> Result<EventList, String> {
    compile_internal(program, false, false).map(|output| output.score)
}

pub(crate) fn compile_for_package(program: &Program) -> Result<EditorScore, String> {
    compile_internal(program, false, false)
}

pub(crate) fn compile_for_editor(program: &Program) -> Result<EditorScore, String> {
    compile_internal(program, true, false)
}

pub(crate) fn compile_without_instrument_solo(program: &Program) -> Result<EditorScore, String> {
    compile_internal(program, true, true)
}

fn solo_bindings(program: &Program) -> Result<HashSet<String>, String> {
    let mut declarations = program.statements.iter().filter_map(|statement| match statement {
        Statement::Assignment { target, value, .. } if target == "song.solo" => Some(value),
        _ => None,
    });
    let Some(value) = declarations.next() else { return Ok(HashSet::new()); };
    if declarations.next().is_some() { return Err("Use one song.solo declaration".into()); }
    let Expr::Array(names) = value else { return Err("song.solo expects a list of instrument names".into()); };
    let aliases: HashMap<_, _> = program.statements.iter().filter_map(|statement| match statement {
        Statement::ConstDecl { name, value: Expr::Identifier(other), .. } => Some((name, other)),
        _ => None,
    }).collect();
    let mut selected = HashSet::new();
    for item in names {
        let Expr::Identifier(mut name) = item.clone() else {
            return Err("song.solo expects instrument names".into());
        };
        let mut seen = HashSet::new();
        while let Some(other) = aliases.get(&name) {
            if !seen.insert(name) { return Err("Cyclic instrument alias in song.solo".into()); }
            name = (*other).clone();
        }
        selected.insert(name);
    }
    Ok(selected)
}

fn compile_internal(program: &Program, editor: bool, ignore_instrument_solo: bool) -> Result<EditorScore, String> {
    let libraries = crate::libraries::declarations(program)?;
    let mut ctx = CompileCtx::new();
    let solo = solo_bindings(program)?;
    if !ignore_instrument_solo {
        ctx.solo = solo.clone();
    }
    ctx.placements = editor.then(Vec::new);
    if editor {
        ctx.current_instrument.origin = Some(0);
        ctx.instruments.push(EditorInstrument { key: "default".into(), name: "Default instrument".into(), config: None, muted: false, soloed: false, hits: BTreeMap::new() });
    }
    let mut definitions = HashSet::new();

    // First pass: collect track definitions.
    for stmt in &program.statements {
        if let Statement::TrackDef {
            name, params, ..
        } = stmt
        {
            if !definitions.insert(name) {
                return Err(format!("Duplicate track '{name}'"));
            }
            if params.iter().collect::<HashSet<_>>().len() != params.len() {
                return Err(format!("Duplicate parameter in track '{name}'"));
            }
        }
    }

    scheduled::compile(&mut ctx, program)?;
    if let Some(name) = solo.iter().find(|name| !ctx.consts.contains_key(*name)) {
        return Err(format!("Unknown instrument '{name}' in song.solo"));
    }
    ctx.events.sort_by(|a, b| a.event.time.total_cmp(&b.event.time));
    let mut events = Vec::with_capacity(ctx.events.len());
    let mut origins = Vec::new();
    for located in ctx.events {
        events.push(located.event);
        if editor {
            origins.push(located.origin);
        }
    }
    let score = EventList {
        total_beats: ctx.cursor.max(ctx.max_cursor),
        events,
        end_mode: ctx.end_mode,
    };
    crate::package::validate_score(&score)?;
    Ok(EditorScore { score, libraries, cursor_beat: ctx.cursor, source_timing: ctx.source_timing, origins, placements: ctx.placements.unwrap_or_default(), instruments: ctx.instruments, kit_bindings: ctx.kit_bindings.into_iter().collect() })
}

/// Compatibility entry point for the editor. Editor and playback validate identically.
pub fn compile_strict(program: &Program) -> Result<EventList, String> {
    compile(program)
}

fn compile_statement(ctx: &mut CompileCtx, stmt: &Statement) -> Result<(), String> {
    ctx.step()?;
    match stmt {
        Statement::TrackDef { .. } => {
            // Already collected in first pass; skip.
            Ok(())
        }
        Statement::TrackCall { name, .. } if name == "library" => Ok(()),
        Statement::TrackCall { .. } | Statement::Root(_) => Err("Musical statement outside the scheduler".into()),
        Statement::ConstDecl { name, value, .. } => {
            if ctx.consts.contains_key(name) || ctx.numbers.contains_key(name) || ctx.pitches.contains_key(name) {
                return Err(format!("Duplicate constant '{name}'"));
            }
            if let Some(number) = numeric_value(ctx, value) {
                if !number.is_finite() {
                    return Err(format!("Constant '{name}' must be finite"));
                }
                ctx.numbers.insert(name.clone(), number);
                return Ok(());
            }
            if let Some(pitch) = pitch_value(ctx, value) {
                ctx.pitches.insert(name.clone(), checked_pitch(pitch)?);
                return Ok(());
            }
            let instrument = bind_instrument(ctx, value, || (format!("const:{name}"), Some(name.clone())))?;
            if instrument.binding.as_deref() == Some(name.as_str()) {
                if let Some(id) = instrument.origin {
                    ctx.instruments[id as usize].config = Some(instrument.config.clone());
                }
            }
            // Emit a PresetRef event if this references an external preset.
            if let Some(preset_name) = instrument.config.preset_ref.as_ref().filter(|_| ctx.audible(&instrument)) {
                ctx.emit(EventKind::PresetRef {
                    name: preset_name.clone(),
                })?;
            }
            ctx.consts.insert(name.clone(), instrument);
            Ok(())
        }
        Statement::Assignment { target, value, span_start, .. } => compile_assignment(ctx, target, value, *span_start),
        Statement::When { .. } => Err("State callbacks require a Songwalker realtime session".into()),
        Statement::Comment(_) => Ok(()),
    }
}

fn numeric_value(ctx: &CompileCtx, expr: &Expr) -> Option<f64> {
    match expr {
        Expr::Number(value) => Some(*value),
        Expr::DurationLit(duration) => Some(duration_to_beats(duration, ctx.default_note_length)),
        Expr::Identifier(name) => ctx.numbers.get(name).copied(),
        Expr::PropertyAccess { object, property } if object == "song" => ctx.song_values.get(property).copied(),
        Expr::PropertyAccess { object, property } if object == "track" => match property.as_str() {
            "track.beatsPerMinute" => Some(ctx.track_tempo),
            "track.tuningPitch" => Some(ctx.track_tuning),
            "track.noteLength" => Some(ctx.default_note_length),
            "track.gain" => Some(ctx.track_gain),
            _ => ctx.track_values.get(property).copied(),
        },
        _ => None,
    }
}

fn pitch_value(ctx: &CompileCtx, expr: &Expr) -> Option<i32> {
    match expr {
        Expr::Identifier(name) if !ctx.param_bindings.contains_key(name) => {
            ctx.param_pitches.get(name).copied()
                .or_else(|| ctx.pitches.get(name).copied())
                .or_else(|| if ctx.consts.contains_key(name) { None } else { note_to_midi(name) })
        }
        Expr::PropertyAccess { property, .. } if property == "track.root" => Some(ctx.pitch.root),
        Expr::PropertyAccess { .. } => numeric_value(ctx, expr)
            .filter(|pitch| pitch.fract() == 0.0 && (0.0..=127.0).contains(pitch))
            .map(|pitch| pitch as i32),
        _ => None,
    }
}

fn checked_pitch(pitch: i32) -> Result<i32, String> {
    if (0..=127).contains(&pitch) {
        Ok(pitch)
    } else {
        Err(format!("Pitch {pitch} falls outside MIDI note range 0..127"))
    }
}

fn require_pitch(ctx: &CompileCtx, expr: &Expr) -> Result<i32, String> {
    checked_pitch(pitch_value(ctx, expr).ok_or_else(|| format!("Expected a pitch, found {}", expr_to_string(expr)))?)
}

fn pitch_for_call_default(ctx: &CompileCtx, expr: &Expr, root: i32) -> Result<i32, String> {
    match expr {
        Expr::PropertyAccess { property, .. } if property == "track.root" => Ok(root),
        _ => require_pitch(ctx, expr),
    }
}

fn midi_pitch(pitch: i32) -> String {
    const NAMES: [&str; 12] = ["C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B"];
    format!("{}{}", NAMES[(pitch % 12) as usize], pitch / 12 - 1)
}

fn sounding_pitch(written: &str, shift: i32) -> Result<String, String> {
    let midi = checked_pitch(note_to_midi(written).ok_or_else(|| format!("Invalid pitch '{written}'"))?)?;
    if shift == 0 { Ok(written.into()) } else { Ok(midi_pitch(checked_pitch(midi + shift)?)) }
}

fn oscillator(ctx: &CompileCtx, argument: Option<&Expr>) -> Result<InstrumentConfig, String> {
    let mut config = InstrumentConfig::default();
    let Some(argument) = argument else {
        return Ok(config);
    };
    let Expr::ObjectLit(properties) = argument else {
        return Err("Oscillator expects a configuration object".into());
    };
    let mut keys = HashSet::new();
    for (key, value) in properties {
        let canonical = if key == "gain" { "mixer" } else { key.as_str() };
        if !keys.insert(canonical) {
            return Err(format!("Duplicate oscillator property '{key}'"));
        }
        if key == "type" {
            let Expr::StringLit(waveform) = value else {
                return Err("Oscillator type must be a waveform name".into());
            };
            config.waveform.clone_from(waveform);
            continue;
        }
        if matches!(canonical, "cutoffEnvelope" | "pitchEnvelope") {
            let Expr::ObjectLit(fields) = value else {
                return Err(format!("{canonical} needs an object with attack, decay, sustain, release, and depth"));
            };
            let mut envelope = ModulationEnvelope { attack: 0.01, decay: 0.1, sustain: 0.7, release: 0.3, depth: 1.0 };
            if canonical == "pitchEnvelope" {
                envelope = ModulationEnvelope { attack: 0.0, decay: 0.1, sustain: 0.0, release: 0.05, depth: 0.0 };
            }
            let mut seen = HashSet::new();
            for (key, expr) in fields {
                if !seen.insert(key) {
                    return Err(format!("Duplicate {canonical} property '{key}'"));
                }
                let value = numeric_value(ctx, expr).ok_or_else(|| format!("{canonical}.{key} needs a number"))?;
                match key.as_str() {
                    "attack" => envelope.attack = value,
                    "decay" => envelope.decay = value,
                    "sustain" => envelope.sustain = value,
                    "release" => envelope.release = value,
                    "depth" => envelope.depth = value,
                    _ => return Err(format!("Unknown {canonical} property '{key}'")),
                }
            }
            match canonical {
                "pitchEnvelope" => config.pitch_envelope = Some(envelope),
                _ => config.cutoff_envelope = Some(envelope),
            }
            continue;
        }
        if canonical == "partials" {
            let Expr::Array(partials) = value else {
                return Err("Additive partials require an array of gains".into());
            };
            if !(1..=crate::package::MAX_ADDITIVE_PARTIALS).contains(&partials.len()) {
                return Err("Additive needs 1 to 16 partial gains".into());
            }
            config.partials = Some(partials.iter().map(|partial| {
                numeric_value(ctx, partial).ok_or("Additive partial gains must be numbers or numeric constants")
            }).collect::<Result<Vec<_>, _>>()?);
            continue;
        }
        let value = numeric_value(ctx, value)
            .ok_or_else(|| format!("Oscillator '{key}' needs a number or numeric constant"))?;
        match canonical {
            "attack" => config.attack = Some(value),
            "decay" => config.decay = Some(value),
            "sustain" => config.sustain = Some(value),
            "release" => config.release = Some(value),
            "detune" => config.detune = Some(value),
            "mixer" => config.mixer = Some(value),
            "lowpass" => config.lowpass = Some(value),
            "cutoff" => config.cutoff = Some(value),
            "resonance" => config.resonance = Some(value),
            "glide" => config.glide = Some(value),
            "modWheelCutoff" => config.mod_wheel_cutoff = Some(value),
            "unisonDetune" => config.unison_detune = Some(value),
            "highpass" => config.highpass = Some(value),
            "tremoloRate" => config.tremolo_rate = Some(value),
            "tremoloDepth" => config.tremolo_depth = Some(value),
            "vibratoDepth" => config.vibrato_depth = Some(value),
            "filterMotion" => config.filter_motion = Some(value),
            "brightness" => config.brightness = Some(value),
            "precursorMs" => config.precursor_ms = Some(value),
            "precursorGain" => config.precursor_gain = Some(value),
            _ => return Err(format!("Unknown oscillator property '{key}'")),
        }
    }
    crate::package::validate_instrument(&config)?;
    Ok(config)
}

fn bind_instrument(
    ctx: &mut CompileCtx,
    expr: &Expr,
    identification: impl FnOnce() -> (String, Option<String>),
) -> Result<ResolvedInstrument, String> {
    if let Expr::Identifier(name) = expr {
        return ctx.param_bindings.get(name).or_else(|| ctx.consts.get(name))
            .cloned().ok_or_else(|| format!("Unknown instrument '{name}'"));
    }
    if matches!(expr, Expr::PropertyAccess { property, .. } if property == "song.instrument") {
        return ctx.song_instrument.clone().ok_or_else(|| "No song instrument has been set".into());
    }
    let (expr, muted) = match expr {
        Expr::FunctionCall { function, args } if function == "Muted" => {
            let [definition] = args.as_slice() else {
                return Err("Muted expects one instrument definition".into());
            };
            (definition, true)
        }
        _ => (expr, false),
    };
    let mut config = evaluate_instrument_expr(ctx, expr)?;
    let (mut key, binding) = identification();
    let soloed = binding.as_ref().is_some_and(|name| ctx.solo.contains(name));
    let origin = (ctx.placements.is_some() || config.voice.is_some()
        || config.chip.is_some() || config.glide.is_some() || config.preset_ref.is_some()).then(|| {
        let name = binding.clone();
        if name.is_none() {
            let scope = ctx.current_track_name.as_deref().unwrap_or("$song");
            key = ctx.instrument_sites.entry(key).or_insert_with(|| {
                let count = ctx.instrument_counts.entry(scope.to_owned()).or_default();
                let stable = format!("inline:{scope}:{count}");
                *count += 1;
                stable
            }).clone();
        }
        *ctx.instrument_ids.entry(key.clone()).or_insert_with(|| {
            let id = ctx.instruments.len();
            let name = name.or_else(|| config.preset_ref.clone()).unwrap_or_else(|| config.waveform.clone());
            ctx.instruments.push(EditorInstrument { key, name, config: None, muted, soloed, hits: BTreeMap::new() });
            id
        })
    });
    if config.voice.is_some() { config.voice_id = origin; }
    if config.chip.is_some() { config.chip_id = origin; }
    Ok(ResolvedInstrument { config, origin, binding, muted })
}

fn voice_settings(ctx: &CompileCtx, argument: Option<&Expr>) -> Result<VocalSettings, String> {
    let mut voice = VocalSettings::default();
    let Some(argument) = argument else { return Ok(voice) };
    let Expr::ObjectLit(fields) = argument else { return Err("Voice expects a configuration object".into()) };
    let mut names = HashSet::new();
    for (field, value) in fields {
        if !names.insert(field) { return Err(format!("Duplicate Voice property '{field}'")); }
        let quoted = if let Expr::StringLit(value) = value { value.as_str() } else { "" };
        match field.as_str() {
            "preset" => voice.preset = match quoted {
                "soft" => VocalPreset::Soft,
                "bright" => VocalPreset::Bright,
                "robot" => VocalPreset::Robot,
                _ => return Err("Voice preset must be soft, bright, or robot".into()),
            },
            "overlap" => voice.overlap = match quoted {
                "polyphonic" => VocalOverlap::Polyphonic,
                "hold" => VocalOverlap::Hold,
                "retrigger" => VocalOverlap::Retrigger,
                _ => return Err("Voice overlap must be polyphonic, hold, or retrigger".into()),
            },
            "release" => voice.release = match quoted {
                "natural" => VocalRelease::Natural,
                "gate" => VocalRelease::Gate,
                _ => return Err("Voice release must be natural or gate".into()),
            },
            "gain" | "formantScale" | "breath" => {
                let number = numeric_value(ctx, value).ok_or_else(|| format!("Voice '{field}' needs a number"))?;
                match field.as_str() {
                    "gain" => voice.gain = number,
                    "formantScale" => voice.formant_scale = number,
                    _ => voice.breath = number,
                }
            }
            _ => return Err(format!("Unknown Voice property '{field}'")),
        }
    }
    voice.validate()?;
    Ok(voice)
}

fn chip_settings(ctx: &CompileCtx, argument: &Expr) -> Result<crate::chip::ChipSettings, String> {
    let Expr::ObjectLit(fields) = argument else { return Err("Chip expects a configuration object".into()) };
    let mut settings = crate::chip::ChipSettings {
        file: String::new(),
        mode: "song".into(),
        track: 1,
        mute: Vec::new(),
        sample: None,
        overlap: "polyphonic".into(),
        release: "natural".into(),
        enhance: crate::chip::ChipEnhance::default(),
    };
    let mut names = HashSet::new();
    for (field, value) in fields {
        if !names.insert(field) { return Err(format!("Duplicate Chip property '{field}'")); }
        match field.as_str() {
            "file" => {
                let Expr::StringLit(file) = value else { return Err("Chip file must be a quoted path".into()) };
                settings.file = file.clone();
            }
            "mode" | "sample" | "overlap" | "release" => {
                let Expr::StringLit(text) = value else { return Err(format!("Chip '{field}' must be quoted")) };
                match field.as_str() {
                    "mode" => settings.mode = text.clone(),
                    "sample" => settings.sample = Some(text.clone()),
                    "overlap" => settings.overlap = text.clone(),
                    _ => settings.release = text.clone(),
                }
            }
            "track" => {
                let number = numeric_value(ctx, value).ok_or("Chip track needs a number")?;
                if number.fract() != 0.0 { return Err("Chip track must be a whole number".into()); }
                settings.track = number as u32;
            }
            "mute" => {
                let Expr::Array(items) = value else { return Err("Chip mute must be a list of voice names".into()) };
                for item in items {
                    let Expr::StringLit(name) = item else { return Err("Chip mute names must be quoted".into()) };
                    settings.mute.push(name.clone());
                }
            }
            "snesFilter" | "echo" | "dcBlock" | "declick" | "normalize" => {
                let on = match value {
                    Expr::Identifier(flag) if flag == "true" => true,
                    Expr::Identifier(flag) if flag == "false" => false,
                    Expr::Number(flag) if *flag == 0.0 || *flag == 1.0 => *flag == 1.0,
                    _ => return Err(format!("Chip '{field}' must be true or false")),
                };
                match field.as_str() {
                    "snesFilter" => settings.enhance.snes_filter = on,
                    "echo" => settings.enhance.echo = on,
                    "dcBlock" => settings.enhance.dc_block = on,
                    "declick" => settings.enhance.declick = on,
                    _ => settings.enhance.normalize = on,
                }
            }
            "stereoSeparation" | "stereoize" | "highpass" | "lowpass" | "noiseReduction" => {
                let number = numeric_value(ctx, value).ok_or_else(|| format!("Chip '{field}' needs a number"))?;
                match field.as_str() {
                    "stereoSeparation" => settings.enhance.stereo_separation = number,
                    "stereoize" => settings.enhance.stereoize = number,
                    "highpass" => settings.enhance.highpass = number,
                    "lowpass" => settings.enhance.lowpass = number,
                    _ => settings.enhance.noise_reduction = number,
                }
            }
            "pan" => {
                let Expr::Array(items) = value else { return Err("Chip pan must be a list of numbers".into()) };
                for item in items {
                    settings.enhance.pan.push(numeric_value(ctx, item).ok_or("Chip pan values must be numbers")?);
                }
            }
            _ => return Err(format!("Unknown Chip property '{field}'")),
        }
    }
    settings.validate()?;
    Ok(settings)
}

fn choir_instrument(argument: &Expr) -> Result<InstrumentConfig, String> {
    let Expr::ObjectLit(entries) = argument else {
        return Err("Choir expects an object that maps vowels to quoted preset names".into());
    };
    if !(1..=32).contains(&entries.len()) {
        return Err("Choir needs 1 to 32 vowel names or aliases".into());
    }

    let mut vowels = BTreeMap::new();
    for (name, value) in entries {
        if !(1..=24).contains(&name.len()) || !name.bytes().all(|c| c.is_ascii_alphabetic()) {
            return Err(format!("Choir vowel '{name}' must use 1 to 24 letters"));
        }
        let Expr::StringLit(preset) = value else {
            return Err(format!("Choir vowel '{name}' needs a quoted Library/Preset name"));
        };
        if preset.len() > 256 || !preset.split_once('/').is_some_and(|(library, name)| {
            !library.trim().is_empty() && !name.trim().is_empty() && preset.trim() == preset
        }) || preset.chars().any(char::is_control) {
            return Err(format!("Choir vowel '{name}' needs a valid Library/Preset name"));
        }
        if vowels.insert(name.to_ascii_lowercase(), preset.clone()).is_some() {
            return Err(format!("Duplicate Choir vowel '{name}'"));
        }
    }
    let default = vowels.get("ah").ok_or("Choir needs an ah preset for unlabelled notes")?;
    Ok(InstrumentConfig {
        preset_ref: Some(default.clone()),
        choir_vowels: Some(vowels),
        ..Default::default()
    })
}

fn composite_instrument(ctx: &CompileCtx, argument: &Expr) -> Result<InstrumentConfig, String> {
    use crate::dsp::composite::NoteRoute;
    let Expr::Array(entries) = argument else {
        return Err("Composite expects an array of child routes".into());
    };
    if !(1..=8).contains(&entries.len()) {
        return Err("Composite needs 1 to 8 child routes".into());
    }
    let mut graph = InlineComposite { routes: Vec::new(), children: Vec::new() };
    for entry in entries {
        let Expr::ObjectLit(fields) = entry else { return Err("Composite child route needs an object".into()); };
        let mut route = NoteRoute::default();
        let mut child = None;
        let mut seen = HashSet::new();
        let mut has_range = false;
        for (name, value) in fields {
            if !seen.insert(name) { return Err(format!("Duplicate composite route field '{name}'")); }
            match name.as_str() {
                "instrument" => {
                    child = Some(match value {
                        Expr::Identifier(name) => ctx.param_bindings.get(name).or_else(|| ctx.consts.get(name))
                            .filter(|instrument| !instrument.muted)
                            .map(|instrument| instrument.config.clone())
                            .ok_or_else(|| format!("Unknown or muted composite child '{name}'"))?,
                        _ => evaluate_instrument_expr(ctx, value)?,
                    });
                }
                "low" | "high" => {
                    let pitch = require_pitch(ctx, value)? as u8;
                    if name == "low" { route.low = pitch; } else { route.high = pitch; }
                    has_range = true;
                }
                "gain" => route.gain = numeric_value(ctx, value).ok_or("Composite route gain needs a number")?,
                "aliases" => {
                    let Expr::Array(names) = value else { return Err("Route aliases need an array of strings".into()); };
                    for name in names {
                        let Expr::StringLit(name) = name else { return Err("Route aliases need quoted names".into()); };
                        route.aliases.push(name.clone());
                    }
                    if route.aliases.is_empty() { return Err("A named route needs at least one alias".into()); }
                }
                _ => return Err(format!("Unknown composite route field '{name}'")),
            }
        }
        if has_range && !route.aliases.is_empty() {
            return Err("Set a pitched range or named aliases on each child route".into());
        }
        graph.routes.push(route);
        graph.children.push(child.ok_or("Composite route needs an instrument")?);
    }
    let config = InstrumentConfig { composite: Some(graph), ..Default::default() };
    crate::package::validate_instrument(&config)?;
    Ok(config)
}

fn evaluate_instrument_expr(ctx: &CompileCtx, expr: &Expr) -> Result<InstrumentConfig, String> {
    match expr {
        Expr::FunctionCall { function, args } if function == "Oscillator" && args.len() <= 1 => {
            oscillator(ctx, args.first())
        }
        Expr::FunctionCall { function, args } if function == "Composite" && args.len() == 1 => {
            composite_instrument(ctx, &args[0])
        }
        Expr::FunctionCall { function, args } if function == "Choir" && args.len() == 1 => {
            choir_instrument(&args[0])
        }
        Expr::FunctionCall { function, args } if function == "Voice" && args.len() <= 1 => {
            Ok(InstrumentConfig {
                voice: Some(voice_settings(ctx, args.first())?),
                ..Default::default()
            })
        }
        Expr::FunctionCall { function, args } if function == "Chip" && args.len() == 1 => {
            Ok(InstrumentConfig {
                chip: Some(chip_settings(ctx, &args[0])?),
                waveform: "chip".into(),
                ..Default::default()
            })
        }
        Expr::FunctionCall { function, args } if function == "loadPreset" => {
            let Some(Expr::StringLit(name)) = args.first() else {
                return Err("loadPreset expects a quoted preset name".into());
            };
            if name == "Oscillator" && args.len() <= 2 {
                return oscillator(ctx, args.get(1));
            }
            if args.len() != 1 {
                return Err("An external preset takes its configuration from its manifest".into());
            }
            Ok(InstrumentConfig {
                preset_ref: Some(name.clone()),
                ..Default::default()
            })
        }
        Expr::StringLit(waveform) => {
            let config = InstrumentConfig {
                waveform: waveform.clone(),
                ..Default::default()
            };
            crate::package::validate_instrument(&config)?;
            Ok(config)
        }
        Expr::FunctionCall { function, .. } => {
            Err(format!("Unknown instrument preset '{function}'"))
        }
        _ => Err(format!("Expected a supported instrument, found {expr:?}")),
    }
}

fn set_drum_map(ctx: &mut CompileCtx, instrument: &str, value: &Expr) -> Result<(), String> {
    let binding = ctx.consts.get(instrument)
        .ok_or_else(|| format!("Declare instrument '{instrument}' before its note map"))?;
    let name = binding.binding.as_ref().ok_or("A note map needs a named instrument")?;
    let Expr::ObjectLit(entries) = value else {
        return Err("An instrument note map needs an object of aliases".into());
    };
    if entries.len() > 128 || ctx.drum_maps.contains_key(name) {
        return Err(format!("Instrument '{instrument}' needs one note map with at most 128 aliases"));
    }
    let mut map = BTreeMap::new();
    let mut voice_keys = HashMap::new();
    for (alias, descriptor) in entries {
        let identifier = alias.starts_with(|c: char| c.is_ascii_lowercase())
            && alias.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_');
        if !identifier || alias.len() > 48 || matches!(alias.as_str(), "track" | "const" | "for" | "rest" | "when")
            || crate::dsp::engine::note_to_midi(alias).is_some() || map.contains_key(alias) {
            return Err(format!("Invalid or duplicate hit alias '{alias}'"));
        }
        let (note, voice_id) = match descriptor {
            Expr::StringLit(note) => (note, None),
            Expr::ObjectLit(fields) => {
                let [(_, _), (_, _)] = fields.as_slice() else {
                    return Err(format!("Hit '{alias}' needs exactly voiceId and note"));
                };
                let field = |name| fields.iter().find_map(|(key, value)| match value {
                    Expr::StringLit(value) if key == name => Some(value),
                    _ => None,
                });
                (field("note").ok_or_else(|| format!("Hit '{alias}' needs a quoted note"))?,
                    Some(field("voiceId").ok_or_else(|| format!("Hit '{alias}' needs a quoted voiceId"))?.clone()))
            }
            _ => return Err(format!("Hit '{alias}' needs a pitch or a voiceId and pitch")),
        };
        let midi = crate::dsp::engine::note_to_midi(note).and_then(|n| u8::try_from(n).ok())
            .filter(|n| *n <= 127).ok_or_else(|| format!("Invalid MIDI pitch '{note}' for hit '{alias}'"))?;
        if let Some(voice_id) = &voice_id {
            if voice_id.is_empty() || voice_id.len() > 96 ||
                !voice_id.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-')) {
                return Err(format!("Invalid voiceId '{voice_id}' for hit '{alias}'"));
            }
            if voice_keys.insert(voice_id.clone(), midi).is_some_and(|previous| previous != midi) {
                return Err(format!("Voice '{voice_id}' must use one MIDI trigger"));
            }
            let preset = binding.config.preset_ref.as_ref()
                .ok_or_else(|| format!("Voice '{voice_id}' requires a kit preset"))?;
            if ctx.audible(&binding) {
                ctx.kit_bindings.insert(KitBinding { preset: preset.clone(), voice_id: voice_id.clone(), midi });
            }
        }
        map.insert(alias.clone(), DrumHit { note: note.clone(), midi, voice_id });
    }
    if let Some(index) = binding.origin {
        ctx.instruments[index].hits = map.clone();
    }
    ctx.drum_maps.insert(name.clone(), map);
    Ok(())
}

/// Handle an assignment statement (works for both top-level and track body).
fn compile_assignment(ctx: &mut CompileCtx, target: &str, value: &Expr, start: usize) -> Result<(), String> {
    match target {
        target if ctx.current_track_name.is_none() && target.ends_with(".noteNames") => {
            return set_drum_map(ctx, target.strip_suffix(".noteNames").unwrap(), value);
        }
        "track.noteLength" => {
            ctx.default_note_length = match value {
                Expr::DurationLit(duration) => duration_to_beats(duration, ctx.default_note_length),
                _ => {
                    numeric_value(ctx, value).ok_or_else(|| format!("{target} needs a duration"))?
                }
            };
            valid_duration(ctx.default_note_length)?;
        }
        "song.endMode" => {
            ctx.end_mode = match expr_to_string(value).as_str() {
                "gate" => EndMode::Gate,
                "release" => EndMode::Release,
                "tail" => EndMode::Tail,
                _ => return Err("song.endMode expects 'gate', 'release', or 'tail'".into()),
            };
        }
        "track.instrument" => {
            ctx.current_instrument = bind_instrument(ctx, value, || (format!("assignment:{start}"), None))?;
            ctx.emit(EventKind::SetProperty {
                target: target.into(),
                value: expr_to_string(value),
            })?;
        }
        _ => return Err(format!("Unsupported Songwalker property '{target}'")),
    }
    Ok(())
}

fn valid_duration(value: f64) -> Result<(), String> {
    if value.is_finite() && value >= 0.0 {
        Ok(())
    } else {
        Err("Duration must be finite and nonnegative".into())
    }
}

fn loop_range(init: &str, condition: &str, update: &str) -> Result<std::ops::Range<usize>, String> {
    let init: Vec<_> = init.split_whitespace().collect();
    let condition: Vec<_> = condition.split_whitespace().collect();
    let update: Vec<_> = update.split_whitespace().collect();
    let ["let", counter, "=", start] = init.as_slice() else {
        return Err(
            "Finite loops need literal integer bounds, as in for (let i = 0; i < 3; i++)".into(),
        );
    };
    let [condition_counter, "<", end] = condition.as_slice() else {
        return Err("Finite loop conditions must use a strict upper bound".into());
    };
    if condition_counter != counter || update.as_slice() != [*counter, "++"] {
        return Err("Finite loop counters must match and increment by one".into());
    }
    let start: usize = start.parse().map_err(|_| "Invalid finite loop start")?;
    let end: usize = end.parse().map_err(|_| "Invalid finite loop bound")?;
    if end.saturating_sub(start) > MAX_LOOP_ITERATIONS {
        return Err("Finite loop exceeds the iteration budget".into());
    }
    Ok(start..end)
}

fn compile_track_statement(ctx: &mut CompileCtx, stmt: &TrackStatement) -> Result<(), String> {
    ctx.step()?;
    match stmt {
        TrackStatement::SpokenOrSung { text, pitch, velocity, audible_duration, step_duration, span_start, span_end } => {
            let mut instrument = ctx.current_instrument.config.clone();
            let choir_vowel = if let Some(vowels) = instrument.choir_vowels.take() {
                if pitch.is_none() {
                    return Err(format!("Choir cue '{text}' at byte {span_start} needs ^pitch"));
                }
                let key = text.trim().to_ascii_lowercase();
                instrument.preset_ref = Some(vowels.get(&key).cloned().ok_or_else(|| {
                    let choices = vowels.keys().cloned().collect::<Vec<_>>().join(", ");
                    format!("Unknown Choir vowel '{text}' at byte {span_start}. Choose {choices}")
                })?);
                Some(text.trim().to_owned())
            } else {
                if instrument.voice.is_none() {
                    return Err(format!("Quoted voice text at byte {span_start} needs a Voice or Choir instrument"));
                }
                let cue = VocalCue { text: text.clone(), pitched: pitch.is_some(), call: 0 };
                cue.validate()?;
                instrument.voice_cue = Some(cue);
                None
            };
            let written = pitch.as_ref().map(|expr| require_pitch(ctx, expr)).transpose()?;
            let rendered = if let Some(note) = written {
                midi_pitch(checked_pitch(note + ctx.pitch.offset())?)
            } else { "A3".into() };
            let gate = ctx.resolve_duration(audible_duration);
            let step = ctx.resolve_step(step_duration);
            valid_duration(gate)?;
            valid_duration(step)?;
            ctx.emit(EventKind::Note {
                pitch: rendered, velocity: velocity.unwrap_or(100.0), gate, instrument,
                source_start: *span_start, source_end: *span_end, state: None,
            })?;
            if let Some(event) = ctx.events.last_mut() {
                event.origin.step = Some(step);
                event.origin.choir_vowel = choir_vowel;
            }
            ctx.cursor += step;
            Ok(())
        }
        TrackStatement::NoteEvent {
            pitch,
            velocity,
            audible_duration,
            step_duration,
            transpose,
            span_start,
            span_end,
        } => {
            if ctx.current_instrument.config.voice.is_some() {
                return Err("A Voice note needs quoted text followed by ^pitch".into());
            }
            let vel = velocity.unwrap_or(100.0);
            let audible = ctx.resolve_duration(audible_duration);
            let step = ctx.resolve_step(step_duration);
            let (written, alias) = ctx.resolve_note(pitch, *span_start)?;
            let local = ctx.note_transpose(&written, alias.as_deref(), transpose)?;
            let track_shift = if alias.is_some() { 0 } else { ctx.pitch.offset() };
            let shift = track_shift + local;
            let pitch = sounding_pitch(&written, shift)?;
            valid_duration(audible)?;
            valid_duration(step)?;

            ctx.emit(EventKind::Note {
                pitch,
                velocity: vel,
                gate: audible,
                instrument: ctx.current_instrument.config.for_trigger(alias.as_deref(), ctx.track_values.get("track.lookaheadSeconds").copied()),
                source_start: *span_start,
                source_end: *span_end,
                state: None,
            })?;
            if let Some(event) = ctx.events.last_mut() {
                event.origin.step = Some(step);
                event.origin.alias = alias;
                event.origin.set_pitch(written, shift, track_shift, transpose);
            }
            ctx.cursor += step;
            Ok(())
        }
        TrackStatement::Chord {
            notes,
            velocity,
            audible_duration,
            step_duration,
            transpose,
            span_start,
            span_end,
        } => {
            if ctx.current_instrument.config.voice.is_some() {
                return Err("Use simultaneous quoted syllables to make a Voice chord".into());
            }
            let chord_audible = audible_duration
                .as_ref()
                .map(|d| duration_to_beats(d, ctx.default_note_length));

            let local = match transpose {
                Some(_) => {
                    let first = notes.first().ok_or("A transposed chord must contain a note")?;
                    let (written, alias) = ctx.resolve_note(&first.pitch, first.span_start)?;
                    ctx.note_transpose(&written, alias.as_deref(), transpose)?
                }
                None => 0,
            };
            for (member, note) in notes.iter().enumerate() {
                let note_dur = note
                    .audible_duration
                    .as_ref()
                    .map(|d| duration_to_beats(d, ctx.default_note_length))
                    .or(chord_audible)
                    .unwrap_or(ctx.default_note_length);

                valid_duration(note_dur)?;
                let (written, alias) = ctx.resolve_note(&note.pitch, note.span_start)?;
                if alias.is_some() && transpose.is_some() {
                    return Err("A chord with a named drum hit cannot use ^pitch".into());
                }
                let track_shift = if alias.is_some() { 0 } else { ctx.pitch.offset() };
                let shift = track_shift + local;
                let pitch = sounding_pitch(&written, shift)?;
                ctx.emit(EventKind::Note {
                    pitch,
                    velocity: note.velocity.or(*velocity).unwrap_or(100.0),
                    gate: note_dur,
                    instrument: ctx.current_instrument.config.for_trigger(alias.as_deref(), ctx.track_values.get("track.lookaheadSeconds").copied()),
                    source_start: *span_start,
                    source_end: *span_end,
                    state: None,
                })?;
                let origin = &mut ctx.events.last_mut().unwrap().origin;
                origin.chord_member = Some(member);
                origin.member_span = Some([note.span_start, note.span_end]);
                origin.alias = alias;
                origin.set_pitch(written, shift, track_shift, transpose);
            }

            let step = ctx.resolve_step(step_duration);
            valid_duration(step)?;
            ctx.cursor += step;
            Ok(())
        }
        TrackStatement::Rest { duration, .. } => {
            let duration = duration_to_beats(duration, ctx.default_note_length);
            valid_duration(duration)?;
            ctx.cursor += duration;
            Ok(())
        }
        TrackStatement::Assignment { .. } | TrackStatement::TrackCall { .. } | TrackStatement::ForLoop { .. } => {
            Err("Non-leaf statement outside the scheduler".into())
        }
        TrackStatement::Comment(_) => Ok(()),
    }
}

/// Extract all preset references from a compiled event list.
/// Used for compile-time preloading of preset assets before playback.
pub fn extract_preset_refs(event_list: &EventList) -> Vec<String> {
    let mut refs = Vec::new();
    for event in &event_list.events {
        if let EventKind::PresetRef { name } = &event.kind {
            if !refs.contains(name) {
                refs.push(name.clone());
            }
        }
    }
    refs
}

// ── Cursor Context Query ────────────────────────────────────

/// Determine the compilation state at a given byte offset in the source.
///
/// Parses the source, then walks the AST in order, compiling statements whose
/// `span_start <= cursor_byte_offset`. When the cursor falls inside a track
/// definition body, descends into that body and stops at the right statement.
///
/// Returns the accumulated instrument, BPM, tuning, beat position, etc.
pub fn cursor_context(source: &str, cursor_byte_offset: usize) -> Result<CursorContext, String> {
    let program = crate::parse(source).map_err(|e| e.to_string())?;
    scheduled::cursor_context(&program, cursor_byte_offset)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse;

    #[test]
    fn editor_keeps_resolved_settings_for_unused_instruments() {
        let program = parse("const amount = 62; const unused = Oscillator({type: 'triangle', cutoff: amount}); riff(); track riff() { C4 1 }").unwrap();
        let editor = compile_for_editor(&program).unwrap();
        let instrument = editor.instruments.iter().find(|row| row.key == "const:unused").unwrap();
        let config = instrument.config.as_ref().unwrap();
        assert_eq!(config.waveform, "triangle");
        assert_eq!(config.cutoff, Some(62.0));
    }

    #[test]
    fn test_compile_simple_track() {
        let program = parse(
            r#"
track riff() {
    C3 /2
    D3 /4
    E3 /4
}
riff();
"#,
        )
        .unwrap();

        let events = compile(&program).unwrap();
        assert_eq!(events.total_beats, 1.0); // 0.5 + 0.25 + 0.25

        let notes: Vec<_> = events
            .events
            .iter()
            .filter_map(|e| match &e.kind {
                EventKind::Note { pitch, .. } => Some((e.time, pitch.as_str())),
                _ => None,
            })
            .collect();

        assert_eq!(notes.len(), 3);
        assert_eq!(notes[0], (0.0, "C3"));
        assert_eq!(notes[1], (0.5, "D3"));
        assert_eq!(notes[2], (0.75, "E3"));
    }

    #[test]
    fn test_compile_track_with_rest() {
        let program = parse(
            r#"
track t() {
    C3 /4
    4
    D3 /4
}
t();
"#,
        )
        .unwrap();

        let events = compile(&program).unwrap();
        // 0.25 (C3) + 4.0 (rest) + 0.25 (D3) = 4.5
        assert_eq!(events.total_beats, 4.5);

        let notes: Vec<_> = events
            .events
            .iter()
            .filter_map(|e| match &e.kind {
                EventKind::Note { pitch, .. } => Some((e.time, pitch.as_str())),
                _ => None,
            })
            .collect();

        assert_eq!(notes[0], (0.0, "C3"));
        assert_eq!(notes[1], (4.25, "D3"));
    }

    #[test]
    fn test_song_length_ends_at_last_rest() {
        // Per plan: song ends after the last rest ends, not when last note finishes.
        let program = parse(
            r#"
track t() {
    C3 /4
    D3 /4
}
t();
"#,
        )
        .unwrap();

        let events = compile(&program).unwrap();
        // Two notes, each stepping 0.25 beats.
        // Cursor ends at 0.5, even though the last note (D3) plays for default duration.
        assert_eq!(events.total_beats, 0.5);
    }

    #[test]
    fn test_compile_chord() {
        let program = parse(
            r#"
track t() {
    [C3, E3, G3]@1 /2
}
t();
"#,
        )
        .unwrap();

        let events = compile(&program).unwrap();

        let notes: Vec<_> = events
            .events
            .iter()
            .filter_map(|e| match &e.kind {
                EventKind::Note { pitch, gate, .. } => Some((e.time, pitch.as_str(), *gate)),
                _ => None,
            })
            .collect();

        // All three notes fire at time 0, each with audible gate 1 beat.
        assert_eq!(notes.len(), 3);
        for (time, _, g) in &notes {
            assert_eq!(*time, 0.0);
            assert_eq!(*g, 1.0);
        }
        // Step duration /2 = 0.5 beats.
        assert_eq!(events.total_beats, 0.5);
    }

    #[test]
    fn test_compile_velocity() {
        let program = parse(
            r#"
track t() {
    C3*80 /4
}
t();
"#,
        )
        .unwrap();

        let events = compile(&program).unwrap();
        match &events.events[0].kind {
            EventKind::Note { velocity, .. } => assert_eq!(*velocity, 80.0),
            other => panic!("Expected Note, got {other:?}"),
        }
    }

    #[test]
    fn test_compile_track_call_with_step() {
        let program = parse(
            r#"
track a() {
    C3 /4
}
a() 8;
a();
"#,
        )
        .unwrap();

        let events = compile(&program).unwrap();

        let notes: Vec<_> = events
            .events
            .iter()
            .filter_map(|e| match &e.kind {
                EventKind::Note { pitch, .. } => Some((e.time, pitch.as_str())),
                _ => None,
            })
            .collect();

        // First call: C3 at 0.0, then step 8 beats.
        // Second call: C3 at 8.0.
        assert_eq!(notes[0], (0.0, "C3"));
        assert_eq!(notes[1], (8.0, "C3"));
    }

    #[test]
    fn test_compile_default_duration_override() {
        let program = parse(
            r#"
track t() {
    track.noteLength = 1/4;
    C3 .
    D3 .
}
t();
"#,
        )
        .unwrap();

        let events = compile(&program).unwrap();
        // Each dot advances by the current note length.
        assert_eq!(events.total_beats, 0.5);

        let notes: Vec<_> = events
            .events
            .iter()
            .filter_map(|e| match &e.kind {
                EventKind::Note { pitch, .. } => Some((e.time, pitch.as_str())),
                _ => None,
            })
            .collect();

        assert_eq!(notes[0], (0.0, "C3"));
        assert_eq!(notes[1], (0.25, "D3"));
    }

    #[test]
    fn test_default_instrument_on_notes() {
        // Notes without explicit instrument get the default Triangle config.
        let program = parse(
            r#"
track riff() {
    C3 /4
}
riff();
"#,
        )
        .unwrap();

        let events = compile(&program).unwrap();
        let note = events.events.iter().find(|e| matches!(&e.kind, EventKind::Note { .. })).unwrap();
        if let EventKind::Note { instrument, .. } = &note.kind {
            assert_eq!(instrument.waveform, "triangle");
        }
    }

    #[test]
    fn test_const_oscillator_instrument() {
        let program = parse(
            r#"
const synth = Oscillator({type: 'square'});
track riff() {
    track.instrument = synth;
    C3 /4
}
riff();
"#,
        )
        .unwrap();

        let events = compile(&program).unwrap();
        let note = events.events.iter().find(|e| matches!(&e.kind, EventKind::Note { .. })).unwrap();
        if let EventKind::Note { instrument, .. } = &note.kind {
            assert_eq!(instrument.waveform, "square");
        }
    }

    #[test]
    fn test_track_param_instrument() {
        // Instrument passed as track parameter — track independence.
        let program = parse(
            r#"
const synth = Oscillator({type: 'sawtooth', attack: 0.05});
melody(synth);

track melody(inst) {
    track.instrument = inst;
    C4 /4
    E4 /4
}
"#,
        )
        .unwrap();

        let events = compile(&program).unwrap();
        let notes: Vec<_> = events.events.iter().filter(|e| matches!(&e.kind, EventKind::Note { .. })).collect();
        assert_eq!(notes.len(), 2);
        for note in &notes {
            if let EventKind::Note { instrument, .. } = &note.kind {
                assert_eq!(instrument.waveform, "sawtooth");
                assert_eq!(instrument.attack, Some(0.05));
            }
        }
    }

    #[test]
    fn test_track_scope_isolation() {
        // Tracks inherit parent state but don't leak changes back.
        // With async tracks, both start at beat 0 (parallel).
        let program = parse(
            r#"
const sq = Oscillator({type: 'square'});
const tri = Oscillator({type: 'triangle'});

bass(sq);
melody(tri);

track bass(inst) {
    track.instrument = inst;
    C2 /4
}

track melody(inst) {
    track.instrument = inst;
    C4 /4
}
"#,
        )
        .unwrap();

        let events = compile(&program).unwrap();
        let notes: Vec<_> = events.events.iter().filter_map(|e| match &e.kind {
            EventKind::Note { pitch, instrument, .. } => Some((e.time, pitch.as_str(), instrument.waveform.as_str())),
            _ => None,
        }).collect();

        // Both tracks start at beat 0 (async/parallel).
        assert!(notes.iter().any(|(t, p, w)| *t == 0.0 && *p == "C2" && *w == "square"));
        assert!(notes.iter().any(|(t, p, w)| *t == 0.0 && *p == "C4" && *w == "triangle"));
    }

    #[test]
    fn test_events_carry_track_name() {
        // Events produced inside a track body should carry that track's name.
        // Top-level events have track_name = None.
        let program = parse(
            r#"
song.beatsPerMinute = 120;

track melody() {
    C4 /4
}

track bass() {
    C2 /4
}

melody();
bass();
"#,
        )
        .unwrap();

        let events = compile(&program).unwrap();

        // Top-level SetProperty (BPM) should have no track name.
        let bpm_event = events.events.iter().find(|e| matches!(&e.kind, EventKind::SetProperty { target, .. } if target == "song.beatsPerMinute")).unwrap();
        assert_eq!(bpm_event.track_name, None);

        // Notes inside "melody" should carry track_name = Some("melody").
        let melody_note = events.events.iter().find(|e| matches!(&e.kind, EventKind::Note { pitch, .. } if pitch == "C4")).unwrap();
        assert_eq!(melody_note.track_name, Some("melody".to_string()));

        // Notes inside "bass" should carry track_name = Some("bass").
        let bass_note = events.events.iter().find(|e| matches!(&e.kind, EventKind::Note { pitch, .. } if pitch == "C2")).unwrap();
        assert_eq!(bass_note.track_name, Some("bass".to_string()));
    }

    #[test]
    fn test_string_shorthand_instrument() {
        let program = parse(
            r#"
track riff() {
    track.instrument = 'square';
    C3 /4
}
riff();
"#,
        )
        .unwrap();

        let events = compile(&program).unwrap();
        let note = events.events.iter().find(|e| matches!(&e.kind, EventKind::Note { .. })).unwrap();
        if let EventKind::Note { instrument, .. } = &note.kind {
            assert_eq!(instrument.waveform, "square");
        }
    }

    #[test]
    fn test_inline_instrument_in_track() {
        let program = parse(
            r#"
track riff() {
    track.instrument = Oscillator({type: 'sine', release: 0.5});
    C3 /4
}
riff();
"#,
        )
        .unwrap();

        let events = compile(&program).unwrap();
        let note = events.events.iter().find(|e| matches!(&e.kind, EventKind::Note { .. })).unwrap();
        if let EventKind::Note { instrument, .. } = &note.kind {
            assert_eq!(instrument.waveform, "sine");
            assert_eq!(instrument.release, Some(0.5));
        }
    }

    #[test]
    fn test_instrument_inherits_from_parent() {
        // Track inherits parent's instrument when not overridden.
        let program = parse(
            r#"
song.instrument = Oscillator({type: 'sawtooth'});
riff();

track riff() {
    C3 /4
}
"#,
        )
        .unwrap();

        let events = compile(&program).unwrap();
        let note = events.events.iter().find(|e| matches!(&e.kind, EventKind::Note { .. })).unwrap();
        if let EventKind::Note { instrument, .. } = &note.kind {
            assert_eq!(instrument.waveform, "sawtooth");
        }
    }

    // ── loadPreset tests ────────────────────────────────────

    #[test]
    fn test_load_preset_sets_preset_ref() {
        // loadPreset("name") should set preset_ref on the instrument config.
        let program = parse(
            r#"
const piano = loadPreset("FluidR3_GM/Acoustic Grand Piano");
track riff() {
    track.instrument = piano;
    C3 /4
}
riff();
"#,
        )
        .unwrap();

        let events = compile(&program).unwrap();
        let note = events.events.iter().find(|e| matches!(&e.kind, EventKind::Note { .. })).unwrap();
        if let EventKind::Note { instrument, .. } = &note.kind {
            assert_eq!(
                instrument.preset_ref,
                Some("FluidR3_GM/Acoustic Grand Piano".to_string())
            );
        } else {
            panic!("Expected Note event");
        }
    }

    #[test]
    fn test_load_preset_emits_preset_ref_event() {
        // A const decl with loadPreset should emit a PresetRef event for preloading.
        let program = parse(
            r#"
const piano = loadPreset("FluidR3_GM/Acoustic Grand Piano");
track riff() {
    track.instrument = piano;
    C3 /4
}
riff();
"#,
        )
        .unwrap();

        let events = compile(&program).unwrap();
        let preset_refs: Vec<_> = events
            .events
            .iter()
            .filter_map(|e| match &e.kind {
                EventKind::PresetRef { name } => Some(name.as_str()),
                _ => None,
            })
            .collect();

        assert_eq!(preset_refs, vec!["FluidR3_GM/Acoustic Grand Piano"]);
    }

    #[test]
    fn test_extract_preset_refs() {
        // extract_preset_refs should collect unique preset references.
        let program = parse(
            r#"
const piano = loadPreset("FluidR3_GM/Acoustic Grand Piano");
const guitar = loadPreset("FluidR3_GM/Nylon Guitar");
track riff() {
    track.instrument = piano;
    C3 /4
}
riff();
"#,
        )
        .unwrap();

        let event_list = compile(&program).unwrap();
        let refs = extract_preset_refs(&event_list);
        assert_eq!(refs.len(), 2);
        assert!(refs.contains(&"FluidR3_GM/Acoustic Grand Piano".to_string()));
        assert!(refs.contains(&"FluidR3_GM/Nylon Guitar".to_string()));
    }

    #[test]
    fn test_extract_preset_refs_deduplicates() {
        // Same preset referenced twice should appear only once.
        let program = parse(
            r#"
const a = loadPreset("FluidR3_GM/Piano");
const b = loadPreset("FluidR3_GM/Piano");
track riff() {
    track.instrument = a;
    C3 /4
}
riff();
"#,
        )
        .unwrap();

        let event_list = compile(&program).unwrap();
        let refs = extract_preset_refs(&event_list);
        assert_eq!(refs.len(), 1);
        assert_eq!(refs[0], "FluidR3_GM/Piano");
    }

    #[test]
    fn test_load_preset_default_waveform() {
        // loadPreset for an external preset should still use default waveform.
        let program = parse(
            r#"
const p = loadPreset("SomeLibrary/SomeInstrument");
track riff() {
    track.instrument = p;
    C3 /4
}
riff();
"#,
        )
        .unwrap();

        let events = compile(&program).unwrap();
        let note = events.events.iter().find(|e| matches!(&e.kind, EventKind::Note { .. })).unwrap();
        if let EventKind::Note { instrument, .. } = &note.kind {
            // External presets keep default waveform; runtime replaces it.
            assert_eq!(instrument.waveform, "triangle");
            assert_eq!(
                instrument.preset_ref,
                Some("SomeLibrary/SomeInstrument".to_string())
            );
        }
    }

    #[test]
    fn test_load_preset_oscillator_special_case() {
        // loadPreset("Oscillator", {type: 'square'}) should configure waveform.
        let program = parse(
            r#"
const osc = loadPreset("Oscillator", {type: 'square', attack: 0.1});
track riff() {
    track.instrument = osc;
    C3 /4
}
riff();
"#,
        )
        .unwrap();

        let events = compile(&program).unwrap();
        let note = events
            .events
            .iter()
            .find(|e| matches!(&e.kind, EventKind::Note { .. }))
            .unwrap();
        if let EventKind::Note { instrument, .. } = &note.kind {
            assert_eq!(instrument.waveform, "square");
            assert_eq!(instrument.attack, Some(0.1));
            assert_eq!(instrument.preset_ref, None);
        }
    }

    #[test]
    fn test_unknown_instrument_function_errors() {
        // An unknown function name (not Oscillator or loadPreset) should error.
        let program = parse(
            r#"
const x = unknownFunc("foo");
track riff() {
    track.instrument = x;
    C3 /4
}
riff();
"#,
        )
        .unwrap();

        let result = compile(&program);
        assert!(result.is_err());
        assert!(result
            .unwrap_err()
            .contains("Unknown instrument preset 'unknownFunc'"));
    }

    #[test]
    fn test_load_preset_no_args() {
        // A missing preset name must not silently become a default oscillator.
        let program = parse(
            r#"
const p = loadPreset();
track riff() {
    track.instrument = p;
    C3 /4
}
riff();
"#,
        )
        .unwrap();

        assert!(
            compile(&program)
                .unwrap_err()
                .contains("quoted preset name")
        );
    }

    #[test]
    fn test_load_preset_passed_as_track_param() {
        // loadPreset value passed as a track parameter should propagate correctly.
        let program = parse(
            r#"
const piano = loadPreset("FluidR3_GM/Acoustic Grand Piano");
melody(piano);

track melody(inst) {
    track.instrument = inst;
    C4 /4
    E4 /4
}
"#,
        )
        .unwrap();

        let events = compile(&program).unwrap();
        let notes: Vec<_> = events
            .events
            .iter()
            .filter(|e| matches!(&e.kind, EventKind::Note { .. }))
            .collect();
        assert_eq!(notes.len(), 2);
        for note in &notes {
            if let EventKind::Note { instrument, .. } = &note.kind {
                assert_eq!(
                    instrument.preset_ref,
                    Some("FluidR3_GM/Acoustic Grand Piano".to_string())
                );
            }
        }
    }

    #[test]
    fn test_extract_preset_refs_empty_when_no_presets() {
        // Songs without loadPreset should return empty refs.
        let program = parse(
            r#"
const synth = Oscillator({type: 'square'});
track riff() {
    track.instrument = synth;
    C3 /4
}
riff();
"#,
        )
        .unwrap();

        let event_list = compile(&program).unwrap();
        let refs = extract_preset_refs(&event_list);
        assert!(refs.is_empty());
    }

    // ── Async track execution tests ─────────────────────────

    #[test]
    fn test_parallel_tracks_overlap() {
        // Two consecutive track calls without explicit step should start at
        // the same beat (async/parallel), not sequential.
        let program = parse(
            r#"
track melody() {
    C4 /4
    D4 /4
    E4 /4
}

track bass() {
    C2 /2
    D2 /2
}

melody();
bass();
"#,
        )
        .unwrap();

        let events = compile(&program).unwrap();
        let notes: Vec<_> = events
            .events
            .iter()
            .filter_map(|e| match &e.kind {
                EventKind::Note { pitch, .. } => Some((e.time, pitch.as_str())),
                _ => None,
            })
            .collect();

        // melody: C4@0, D4@0.25, E4@0.5
        // bass:   C2@0, D2@0.5    (parallel, NOT at 0.75/1.25)
        assert!(notes.iter().any(|(t, p)| *t == 0.0 && *p == "C4"));
        assert!(notes.iter().any(|(t, p)| *t == 0.25 && *p == "D4"));
        assert!(notes.iter().any(|(t, p)| *t == 0.5 && *p == "E4"));
        assert!(notes.iter().any(|(t, p)| *t == 0.0 && *p == "C2"));
        assert!(notes.iter().any(|(t, p)| *t == 0.5 && *p == "D2"));

        // total_beats = max of both tracks = 1.0 (bass: 0.5 + 0.5)
        assert_eq!(events.total_beats, 1.0);
    }

    #[test]
    fn test_parallel_tracks_with_stagger() {
        // Explicit step on first track call creates a stagger.
        // melody() 4; bass();  → melody at beat 0, bass at beat 4
        let program = parse(
            r#"
track melody() {
    C4 /4
}

track bass() {
    C2 /4
}

melody() 4;
bass();
"#,
        )
        .unwrap();

        let events = compile(&program).unwrap();
        let notes: Vec<_> = events
            .events
            .iter()
            .filter_map(|e| match &e.kind {
                EventKind::Note { pitch, .. } => Some((e.time, pitch.as_str())),
                _ => None,
            })
            .collect();

        assert!(notes.iter().any(|(t, p)| *t == 0.0 && *p == "C4"));
        assert!(notes.iter().any(|(t, p)| *t == 4.0 && *p == "C2"));
    }

    #[test]
    fn test_total_beats_reflects_longest_track() {
        // total_beats should be the max extent of all parallel tracks.
        let program = parse(
            r#"
track short() {
    C4 /4
}

track long() {
    C2 1
    D2 1
    E2 1
    F2 1
}

short();
long();
"#,
        )
        .unwrap();

        let events = compile(&program).unwrap();
        // short: 0.25 beats. long: 4 beats.
        // total_beats = max(0, 4.0) = 4.0  (cursor restored to 0, max_cursor = 4)
        assert_eq!(events.total_beats, 4.0);
    }

    // ── cursor_context tests ────────────────────────────────

    #[test]
    fn test_cursor_context_top_level_defaults() {
        let source = r#"
track riff() {
    C3 /4
}
riff();
"#;
        // Cursor at the very start — should get defaults.
        let ctx = cursor_context(source, 0).unwrap();
        assert_eq!(ctx.bpm, 120.0);
        assert_eq!(ctx.tuning_pitch, 440.0);
        assert_eq!(ctx.note_length, 1.0);
        assert!(ctx.track_name.is_none());
    }

    #[test]
    fn test_cursor_context_after_bpm_assignment() {
        let source = "song.beatsPerMinute = 140;\ntrack riff() { C3 /4 }\nriff();";
        // Cursor past the BPM assignment — should see 140 BPM.
        let ctx = cursor_context(source, 30).unwrap();
        assert_eq!(ctx.bpm, 140.0);
    }

    #[test]
    fn test_cursor_context_inside_track_def() {
        let source = r#"const lead = Oscillator({type: "square"});
track melody() {
    track.instrument = lead;
    C4 /4
    D4 /4
}
melody();
"#;
        // Find byte offset inside the track body, after instrument assignment.
        // "C4 /4" is well past "track.instrument = lead;" inside the body.
        let c4_offset = source.find("C4 /4").unwrap();
        let ctx = cursor_context(source, c4_offset).unwrap();
        assert_eq!(ctx.track_name.as_deref(), Some("melody"));
        assert_eq!(ctx.instrument.waveform, "square");
    }

    #[test]
    fn test_cursor_context_after_tuning_change() {
        let source = "song.tuningPitch = 432;\ntrack riff() { C3 /4 }\nriff();";
        let ctx = cursor_context(source, 30).unwrap();
        assert_eq!(ctx.tuning_pitch, 432.0);
    }

    #[test]
    fn test_cursor_context_note_length_change() {
        let source = r#"track riff() {
    track.noteLength = 1/8;
    C3
}
riff();
"#;
        // Cursor after the noteLength assignment inside the track body.
        let c3_offset = source.find("C3").unwrap();
        let ctx = cursor_context(source, c3_offset).unwrap();
        assert_eq!(ctx.note_length, 0.125); // 1/8
    }
}
