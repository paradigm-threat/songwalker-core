use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

pub(crate) const MAX_SCORE_EVENTS: usize = 100_000;
const MAX_TRACK_DEPTH: usize = 32;
const MAX_EXPANSION_STEPS: usize = 200_000;
const MAX_LOOP_ITERATIONS: usize = 10_000;
pub(crate) const MAX_EFFECT_TRACKS: usize = 8;
use serde::{Deserialize, Serialize};

use crate::{ast::*, dsp::engine::note_to_midi};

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
}

impl Default for InstrumentConfig {
    fn default() -> Self {
        InstrumentConfig {
            waveform: "triangle".to_string(),
            partials: None,
            brightness: None,
            lowpass: None,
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
        }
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
    /// A track's shared effect settings for every invocation of its definition.
    TrackEffects(TrackEffects),
    /// Preset reference (for compile-time extraction / preloading).
    PresetRef { name: String },
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrackEffects {
    pub delay_mix: Option<f64>,
    pub delay_beats: Option<f64>,
    pub delay_feedback: Option<f64>,
    pub room_mix: Option<f64>,
}

impl TrackEffects {
    fn assign(&mut self, property: &str, value: f64) -> Result<(), String> {
        let field = match property {
            "track.delayMix" => &mut self.delay_mix,
            "track.delayBeats" => &mut self.delay_beats,
            "track.delayFeedback" => &mut self.delay_feedback,
            "track.roomMix" => &mut self.room_mix,
            _ => unreachable!("only track effect properties reach this method"),
        };
        if field.is_some_and(|previous| previous != value) {
            return Err(format!("{property} must have one value per track definition"));
        }
        *field = Some(value);
        Ok(())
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
}

#[derive(Debug, Serialize)]
pub(crate) struct EditorInstrument {
    key: String,
    name: String,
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
}

#[derive(Debug, Serialize)]
pub(crate) struct EditorPlacement {
    track: String,
    source_start: usize,
    source_end: usize,
    beat: f64,
    end_beat: f64,
    parent: Option<usize>,
    generated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pitch_shift: Option<i32>,
}

struct LocatedEvent {
    event: Event,
    origin: EditorOrigin,
}

pub(crate) struct EditorScore {
    pub libraries: Vec<crate::libraries::SampleLibrary>,
    pub score: EventList,
    pub cursor_beat: f64,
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
    explicit_timing: bool,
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
    active_placement: Option<usize>,
    loop_depth: usize,
    /// Track definitions available for lookup.
    track_defs: Vec<TrackDef>,
    /// Song-level const bindings: `const name = Oscillator({...})`.
    consts: HashMap<String, ResolvedInstrument>,
    numbers: HashMap<String, f64>,
    pitches: HashMap<String, i32>,
    param_pitches: HashMap<String, i32>,
    pitch: PitchScope,
    track_effects: BTreeMap<String, TrackEffects>,
    track_stack: Vec<String>,
    expansion_steps: usize,
    /// Active parameter bindings during track body compilation.
    param_bindings: HashMap<String, ResolvedInstrument>,
    instrument_ids: HashMap<String, usize>,
    instrument_sites: HashMap<String, String>,
    instrument_counts: HashMap<String, usize>,
    instruments: Vec<EditorInstrument>,
}

struct TrackDef {
    name: String,
    params: Vec<String>,
    defaults: Vec<(String, Expr)>,
    body: Vec<TrackStatement>,
}

#[derive(Clone, Copy)]
struct PitchScope {
    root: i32,
    root_span: Option<usize>,
    transpose_span: Option<usize>,
    inherited: i32,
    local: i32,
    forced: Option<i32>,
}

impl Default for PitchScope {
    fn default() -> Self {
        Self { root: 69, root_span: None, transpose_span: None, inherited: 0, local: 0, forced: None }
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
            explicit_timing: false,
            drum_maps: HashMap::new(),
            kit_bindings: BTreeSet::new(),
            end_mode: EndMode::Tail,
            current_instrument: ResolvedInstrument::default(),
            cursor: 0.0,
            max_cursor: 0.0,
            current_track_name: None,
            events: Vec::new(),
            placements: None,
            active_placement: None,
            loop_depth: 0,
            track_defs: Vec::new(),
            consts: HashMap::new(),
            numbers: HashMap::new(),
            pitches: HashMap::new(),
            param_pitches: HashMap::new(),
            pitch: PitchScope::default(),
            track_effects: BTreeMap::new(),
            track_stack: Vec::new(),
            expansion_steps: 0,
            param_bindings: HashMap::new(),
            instrument_ids: HashMap::new(),
            instrument_sites: HashMap::new(),
            instrument_counts: HashMap::new(),
            instruments: Vec::new(),
        }
    }

    fn emit(&mut self, kind: EventKind) -> Result<(), String> {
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
        if self.explicit_timing && step.is_none() { 0.0 } else { self.resolve_duration(step) }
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
    compile_internal(program, false).map(|output| output.score)
}

pub(crate) fn compile_for_package(program: &Program) -> Result<EditorScore, String> {
    compile_internal(program, false)
}

pub(crate) fn compile_for_editor(program: &Program) -> Result<EditorScore, String> {
    compile_internal(program, true)
}

fn compile_internal(program: &Program, editor: bool) -> Result<EditorScore, String> {
    program.validate_timing()?;
    let libraries = crate::libraries::declarations(program)?;
    let mut ctx = CompileCtx::new();
    ctx.explicit_timing = program.explicit_timing();
    ctx.placements = editor.then(Vec::new);
    if editor {
        ctx.current_instrument.origin = Some(0);
        ctx.instruments.push(EditorInstrument { key: "default".into(), name: "Default instrument".into(), hits: BTreeMap::new() });
    }
    let mut definitions = HashSet::new();

    // First pass: collect track definitions.
    for stmt in &program.statements {
        if let Statement::TrackDef {
            name, params, defaults, body, ..
        } = stmt
        {
            if !definitions.insert(name) {
                return Err(format!("Duplicate track '{name}'"));
            }
            if params.iter().collect::<HashSet<_>>().len() != params.len() {
                return Err(format!("Duplicate parameter in track '{name}'"));
            }
            ctx.track_defs.push(TrackDef {
                name: name.clone(),
                params: params.clone(),
                defaults: defaults.clone(),
                body: body.clone(),
            });
        }
    }

    // Second pass: compile top-level statements.
    for stmt in &program.statements {
        compile_statement(&mut ctx, stmt)?;
    }

    ctx.events.extend(std::mem::take(&mut ctx.track_effects).into_iter().map(|(track, effects)| LocatedEvent {
        event: Event { time: 0.0, kind: EventKind::TrackEffects(effects), track_name: Some(track) },
        origin: EditorOrigin::default(),
    }));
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
    Ok(EditorScore { score, libraries, cursor_beat: ctx.cursor, origins, placements: ctx.placements.unwrap_or_default(), instruments: ctx.instruments, kit_bindings: ctx.kit_bindings.into_iter().collect() })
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
        Statement::TrackCall {
            name,
            velocity,
            play_duration,
            args,
            transpose,
            step,
            span_start,
            span_end,
            ..
        } => inline_track_call(ctx, name, velocity, play_duration, args, transpose, step, [*span_start, *span_end]),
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
            // Emit a PresetRef event if this references an external preset.
            if let Some(ref preset_name) = instrument.config.preset_ref {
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
        Expr::Identifier(name) => ctx.numbers.get(name).copied(),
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

fn track_pitch_scope(ctx: &CompileCtx, body: &[TrackStatement]) -> Result<PitchScope, String> {
    let mut scope = PitchScope { inherited: ctx.pitch.offset(), ..PitchScope::default() };
    let mut in_header = true;
    for statement in body {
        match statement {
            TrackStatement::Assignment { target, value, span_start, .. } if target == "track.root" => {
                if !in_header || scope.root_span.is_some() {
                    return Err("Set track.root once before the track's notes or calls".into());
                }
                let pitch = match value {
                    Expr::Identifier(name) => ctx.pitches.get(name).copied().or_else(|| note_to_midi(name)),
                    _ => None,
                }.ok_or_else(|| "track.root needs a written pitch or pitch constant".to_string())?;
                scope.root = checked_pitch(pitch)?;
                scope.root_span = Some(*span_start);
            }
            TrackStatement::Assignment { target, span_start, .. } if target == "track.transpose" => {
                if !in_header || scope.transpose_span.is_some() {
                    return Err("Set track.transpose once before the track's notes or calls".into());
                }
                scope.transpose_span = Some(*span_start);
            }
            TrackStatement::Assignment { .. } | TrackStatement::Comment(_) => {}
            _ => in_header = false,
        }
    }
    Ok(scope)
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
            "highpass" => config.highpass = Some(value),
            "tremoloRate" => config.tremolo_rate = Some(value),
            "tremoloDepth" => config.tremolo_depth = Some(value),
            "vibratoDepth" => config.vibrato_depth = Some(value),
            "filterMotion" => config.filter_motion = Some(value),
            "brightness" => config.brightness = Some(value),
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
    let config = evaluate_instrument_expr(ctx, expr)?;
    let (mut key, binding) = identification();
    let origin = ctx.placements.is_some().then(|| {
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
            ctx.instruments.push(EditorInstrument { key, name, hits: BTreeMap::new() });
            id
        })
    });
    Ok(ResolvedInstrument { config, origin, binding })
}

fn evaluate_instrument_expr(ctx: &CompileCtx, expr: &Expr) -> Result<InstrumentConfig, String> {
    match expr {
        Expr::FunctionCall { function, args } if function == "Oscillator" && args.len() <= 1 => {
            oscillator(ctx, args.first())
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
            ctx.kit_bindings.insert(KitBinding { preset: preset.clone(), voice_id: voice_id.clone(), midi });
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
        "song.timing" if ctx.explicit_timing && ctx.current_track_name.is_none() => {},
        target if ctx.explicit_timing && ctx.current_track_name.is_none() && target.ends_with(".noteNames") => {
            return set_drum_map(ctx, target.strip_suffix(".noteNames").unwrap(), value);
        }
        "track.beatsPerMinute" | "track.tuningPitch" | "track.a4Frequency"
        | "song.roomMix" | "song.delayMix" | "song.delayBeats" | "song.delayFeedback" | "song.chorusMix" | "song.compressorThreshold" => {
            let value =
                numeric_value(ctx, value).ok_or_else(|| format!("{target} needs a number"))?;
            let target = if target == "track.a4Frequency" {
                "track.tuningPitch"
            } else {
                target
            };
            ctx.emit(EventKind::SetProperty {
                target: target.into(),
                value: value.to_string(),
            })?;
        }
        "track.delayMix" | "track.delayBeats" | "track.delayFeedback" | "track.roomMix" => {
            let track = ctx.current_track_name.as_ref().ok_or_else(|| format!("{target} must be inside a track"))?;
            let value = numeric_value(ctx, value).ok_or_else(|| format!("{target} needs a number"))?;
            ctx.track_effects.entry(track.clone()).or_default().assign(target, value)?;
        }
        "track.root" if ctx.pitch.root_span == Some(start) => {}
        "track.root" => return Err("Set track.root once at the start of a track".into()),
        "track.transpose" if ctx.pitch.transpose_span == Some(start) => {
            ctx.pitch.local = require_pitch(ctx, value)? - ctx.pitch.root;
        }
        "track.transpose" => return Err("Set track.transpose once at the start of a track".into()),
        "track.noteLength" | "track.duration" => {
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

/// Inline a track call: resolve args → params, save/restore scope, compile body.
fn inline_track_call(
    ctx: &mut CompileCtx,
    name: &str,
    velocity: &Option<f64>,
    play_duration: &Option<DurationExpr>,
    args: &[Expr],
    transpose: &Option<Expr>,
    step: &Option<DurationExpr>,
    source: [usize; 2],
) -> Result<(), String> {
    ctx.step()?;
    if ctx.track_stack.len() >= MAX_TRACK_DEPTH || ctx.track_stack.iter().any(|track| track == name)
    {
        return Err(format!(
            "Track nesting or recursion exceeds the budget at '{name}'"
        ));
    }
    let (params, defaults, body) = ctx
        .track_defs
        .iter()
        .find(|track| track.name == name)
        .map(|track| (track.params.clone(), track.defaults.clone(), track.body.clone()))
        .ok_or_else(|| format!("Unknown track '{name}'"))?;
    if args.len() > params.len() {
        return Err(format!(
            "Track '{name}' expects {} arguments, found {}",
            params.len(),
            args.len()
        ));
    }

    let cursor = ctx.cursor;
    let note_length = ctx.default_note_length;
    let instrument = ctx.current_instrument.clone();
    let bindings = ctx.param_bindings.clone();
    let pitches = ctx.param_pitches.clone();
    let pitch = ctx.pitch;
    let mut scope = track_pitch_scope(ctx, &body)?;
    scope.forced = transpose.as_ref().map(|target| require_pitch(ctx, target).map(|target| target - scope.root)).transpose()?;
    let track_name = ctx.current_track_name.replace(name.to_string());
    let mut params_for_call = bindings.clone();
    let mut pitches_for_call = pitches.clone();
    for (index, param) in params.iter().enumerate() {
        if let Some(arg) = args.get(index) {
            if let Some(pitch) = pitch_value(ctx, arg) {
                params_for_call.remove(param);
                pitches_for_call.insert(param.clone(), checked_pitch(pitch)?);
            } else {
                pitches_for_call.remove(param);
                let instrument = bind_instrument(ctx, arg, || (format!("argument:{}:{index}", source[0]), None))?;
                params_for_call.insert(param.clone(), instrument);
            }
        } else {
            let (_, default) = defaults.iter().find(|(name, _)| name == param)
                .ok_or_else(|| format!("Track '{name}' is missing argument '{param}'"))?;
            params_for_call.remove(param);
            pitches_for_call.insert(param.clone(), pitch_for_call_default(ctx, default, scope.root)?);
        }
    }
    ctx.param_bindings = params_for_call;
    ctx.param_pitches = pitches_for_call;
    ctx.pitch = scope;
    let gate = play_duration
        .as_ref()
        .map(|duration| duration_to_beats(duration, note_length));
    let step = step
        .as_ref()
        .map(|duration| duration_to_beats(duration, note_length));
    if let Some(gate) = gate {
        valid_duration(gate)?;
    }
    if let Some(step) = step {
        valid_duration(step)?;
    }

    let parent = ctx.active_placement;
    let placement = ctx.placements.as_mut().map(|placements| {
        let id = placements.len();
        placements.push(EditorPlacement {
            track: name.into(),
            source_start: source[0],
            source_end: source[1],
            beat: cursor,
            end_beat: cursor,
            parent,
            generated: ctx.loop_depth > 0,
            pitch_shift: None,
        });
        id
    });
    ctx.active_placement = placement.or(parent);
    let first_event = ctx.events.len();
    let previous_extent = ctx.max_cursor;
    ctx.track_stack.push(name.into());
    compile_track_body(ctx, &body)?;
    ctx.track_stack.pop();

    if let Some(gate) = gate {
        let end = cursor + gate;
        let bounded: Vec<_> = ctx
            .events
            .drain(first_event..)
            .filter_map(|mut event| {
                if event.event.time >= end {
                    return None;
                }
                if let EventKind::Note { gate, .. } = &mut event.event.kind {
                    *gate = gate.min(end - event.event.time);
                }
                Some(event)
            })
            .collect();
        ctx.events.extend(bounded);
        ctx.cursor = end;
        ctx.max_cursor = previous_extent.max(end);
    }
    if let Some(velocity) = velocity {
        if !(0.0..=127.0).contains(velocity) {
            return Err("Track velocity must be in 0..127".into());
        }
        for event in &mut ctx.events[first_event..] {
            if let EventKind::Note {
                velocity: note_velocity,
                ..
            } = &mut event.event.kind
            {
                *note_velocity *= velocity / 127.0;
            }
        }
    }
    if let (Some(placements), Some(id)) = (&mut ctx.placements, placement) {
        let mut end = ctx.events[first_event..].iter().fold(ctx.cursor, |end, located| {
            let event = &located.event;
            let gate = match &event.kind {
                EventKind::Note { gate, .. } => *gate,
                _ => 0.0,
            };
            end.max(event.time + gate)
        });
        for child in &mut placements[id + 1..] {
            if let Some(gate) = gate {
                child.end_beat = child.end_beat.min(cursor + gate).max(child.beat);
            } else {
                end = end.max(child.end_beat);
            }
        }
        placements[id].end_beat = end;
        placements[id].pitch_shift = (ctx.pitch.offset() != 0).then_some(ctx.pitch.offset());
    }
    ctx.active_placement = parent;
    ctx.max_cursor = ctx.max_cursor.max(ctx.cursor);
    ctx.cursor = cursor + step.unwrap_or_default();
    ctx.default_note_length = note_length;
    ctx.current_instrument = instrument;
    ctx.param_bindings = bindings;
    ctx.param_pitches = pitches;
    ctx.pitch = pitch;
    ctx.current_track_name = track_name;
    Ok(())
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

fn compile_track_body(ctx: &mut CompileCtx, body: &[TrackStatement]) -> Result<(), String> {
    for stmt in body {
        compile_track_statement(ctx, stmt)?;
    }
    Ok(())
}

fn compile_track_statement(ctx: &mut CompileCtx, stmt: &TrackStatement) -> Result<(), String> {
    ctx.step()?;
    match stmt {
        TrackStatement::NoteEvent {
            pitch,
            velocity,
            audible_duration,
            step_duration,
            transpose,
            span_start,
            span_end,
        } => {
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
                instrument: ctx.current_instrument.config.clone(),
                source_start: *span_start,
                source_end: *span_end,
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
                    instrument: ctx.current_instrument.config.clone(),
                    source_start: *span_start,
                    source_end: *span_end,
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
        TrackStatement::Assignment { target, value, span_start, .. } => compile_assignment(ctx, target, value, *span_start),
        TrackStatement::ForLoop {
            init,
            condition,
            update,
            body,
            ..
        } => {
            ctx.loop_depth += 1;
            for _ in loop_range(init, condition, update)? {
                ctx.step()?;
                compile_track_body(ctx, body)?;
            }
            ctx.loop_depth -= 1;
            Ok(())
        }
        TrackStatement::TrackCall {
            name,
            velocity,
            play_duration,
            args,
            transpose,
            step,
            span_start,
            span_end,
            ..
        } => inline_track_call(ctx, name, velocity, play_duration, args, transpose, step, [*span_start, *span_end]),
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
    let mut ctx = CompileCtx::new();
    let mut bpm: f64 = 120.0;
    let mut tuning: f64 = 440.0;

    // First pass: collect track definitions.
    for stmt in &program.statements {
        if let Statement::TrackDef {
            name, params, defaults, body, ..
        } = stmt
        {
            ctx.track_defs.push(TrackDef {
                name: name.clone(),
                params: params.clone(),
                defaults: defaults.clone(),
                body: body.clone(),
            });
        }
    }

    // Second pass: walk statements up to the cursor.
    for stmt in &program.statements {
        let (ss, se) = stmt.span();

        // Past the cursor — stop.
        if ss > cursor_byte_offset {
            break;
        }

        // Cursor is inside a track definition — descend into body.
        if let Statement::TrackDef { body, name, defaults, .. } = stmt {
            if cursor_byte_offset <= se {
                ctx.current_track_name = Some(name.clone());
                ctx.pitch = track_pitch_scope(&ctx, body)?;
                for (param, default) in defaults {
                    let pitch = pitch_for_call_default(&ctx, default, ctx.pitch.root)?;
                    ctx.param_pitches.insert(param.clone(), pitch);
                }
                cursor_walk_track_body(&mut ctx, body, cursor_byte_offset)?;
                extract_bpm_tuning(&ctx.events, &mut bpm, &mut tuning);
                return Ok(build_cursor_context(&ctx, bpm, tuning));
            }
        }

        // Compile the statement normally.
        compile_statement(&mut ctx, stmt)?;
        extract_bpm_tuning(&ctx.events, &mut bpm, &mut tuning);
    }

    Ok(build_cursor_context(&ctx, bpm, tuning))
}

/// Walk a track body up to the cursor byte offset, compiling each statement.
fn cursor_walk_track_body(
    ctx: &mut CompileCtx,
    body: &[TrackStatement],
    cursor_byte_offset: usize,
) -> Result<(), String> {
    for stmt in body {
        let (ss, _se) = stmt.span();
        if ss > cursor_byte_offset {
            break;
        }
        compile_track_statement(ctx, stmt)?;
    }
    Ok(())
}

/// Scan emitted events for the latest BPM and tuning property changes.
fn extract_bpm_tuning(events: &[LocatedEvent], bpm: &mut f64, tuning: &mut f64) {
    for event in events {
        if let EventKind::SetProperty { target, value } = &event.event.kind {
            match target.as_str() {
                "track.beatsPerMinute" => {
                    if let Ok(v) = value.parse::<f64>() {
                        *bpm = v;
                    }
                }
                "track.tuningPitch" => {
                    if let Ok(v) = value.parse::<f64>() {
                        *tuning = v;
                    }
                }
                _ => {}
            }
        }
    }
}

/// Build a CursorContext from the current compile state.
fn build_cursor_context(ctx: &CompileCtx, bpm: f64, tuning: f64) -> CursorContext {
    CursorContext {
        instrument: ctx.current_instrument.config.clone(),
        track_name: ctx.current_track_name.clone(),
        note_length: ctx.default_note_length,
        bpm,
        tuning_pitch: tuning,
        cursor_beat: ctx.cursor,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse;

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
    track.duration = 1/4;
    C3
    D3
}
t();
"#,
        )
        .unwrap();

        let events = compile(&program).unwrap();
        // Each note uses default step = 0.25 beats.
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
track.beatsPerMinute = 120;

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
        let bpm_event = events.events.iter().find(|e| matches!(&e.kind, EventKind::SetProperty { target, .. } if target == "track.beatsPerMinute")).unwrap();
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
track.instrument = Oscillator({type: 'sawtooth'});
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
        let source = "track.beatsPerMinute = 140;\ntrack riff() { C3 /4 }\nriff();";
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
        let source = "track.tuningPitch = 432;\ntrack riff() { C3 /4 }\nriff();";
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
