pub mod archive;
pub mod arrangement;
pub mod ast;
pub mod chip;
pub mod compiler;
pub mod cues;
pub mod dsp;
mod editor_move;
pub mod error;
pub mod formatter;
pub mod instrument_editor;
pub mod lexer;
pub mod libraries;
pub mod metadata;
pub mod midi;
pub mod package;
pub mod parser;
pub mod preset;
pub mod preset_rack;
pub mod qa;
pub mod vocal;
pub mod realtime;
pub mod token;

use crate::error::SongWalkerError;
use crate::lexer::Lexer;
use crate::parser::Parser;
use wasm_bindgen::prelude::*;

/// The crate version, read from Cargo.toml at compile time.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

const MAX_BROWSER_RENDER_FRAMES: usize = 20_000_000;
const MAX_BROWSER_PRESET_BYTES: usize = 64 * 1024 * 1024;

fn validate_sample_rate(rate: u32) -> Result<(), JsValue> {
    if (8_000..=96_000).contains(&rate) {
        Ok(())
    } else {
        Err(JsValue::from_str(
            "Songwalker sample rate must be between 8000 and 96000 Hz",
        ))
    }
}

fn browser_export_frames(cursor: &dsp::engine::RenderCursor) -> Result<(), JsValue> {
    if cursor.remaining() <= MAX_BROWSER_RENDER_FRAMES {
        Ok(())
    } else {
        Err(JsValue::from_str(
            "Song exceeds the browser export buffer. Use the streaming player or CLI.",
        ))
    }
}

/// WASM-exposed: return the songwalker-core version string.
#[wasm_bindgen]
pub fn core_version() -> String {
    VERSION.to_string()
}

/// Parse a `.sw` source string into a `Program` AST.
pub fn parse(input: &str) -> Result<ast::Program, SongWalkerError> {
    if input.len() > 256 * 1024 {
        return Err(SongWalkerError::Limit("Songwalker source exceeds 256 KiB"));
    }
    let tokens = Lexer::new(input).tokenize()?;
    let mut depth = 0usize;
    for token in &tokens {
        match token.token {
            token::Token::LBrace | token::Token::LBracket | token::Token::LParen => {
                depth += 1;
                if depth > 32 {
                    return Err(SongWalkerError::Limit(
                        "Songwalker syntax nesting exceeds 32 levels",
                    ));
                }
            }
            token::Token::RBrace | token::Token::RBracket | token::Token::RParen => {
                depth = depth.saturating_sub(1);
            }
            _ => {}
        }
    }
    let mut parser = Parser::new(tokens);
    Ok(parser.parse_program()?)
}

/// WASM-exposed: decode WAV bytes to a preset object for registration.
/// Returns { name, zones: [{ keyRangeLow, keyRangeHigh, rootNote, sampleRate, samples }] }.
/// Root note defaults to 60 (C4).
#[cfg(feature = "wav")]
#[wasm_bindgen]
pub fn decode_wav(bytes: &[u8], name: &str, root_note: Option<u8>) -> Result<JsValue, JsValue> {
    let buffer = dsp::wav::decode_wav(bytes).map_err(|e| JsValue::from_str(&e))?;
    let zone = dsp::wav::wav_to_zone(buffer.clone(), root_note.unwrap_or(60));
    let samples_f32: Vec<f32> = zone.buffer.data.iter().map(|&s| s as f32).collect();
    let preset = serde_json::json!({
        "name": name,
        "zones": [{
            "keyRangeLow": zone.key_range_low,
            "keyRangeHigh": zone.key_range_high,
            "rootNote": zone.root_note,
            "fineTuneCents": zone.fine_tune_cents,
            "sampleRate": zone.sample_rate,
            "loopStart": zone.loop_start,
            "loopEnd": zone.loop_end,
            "samples": samples_f32
        }],
        "isDrumKit": false
    });
    serde_wasm_bindgen::to_value(&preset).map_err(|e| JsValue::from_str(&format!("{e}")))
}

/// WASM-exposed: compile `.sw` source into a JSON event list (strict/editor mode).
/// Errors if a note plays before track.instrument is set.
#[wasm_bindgen]
pub fn compile_song(source: &str) -> Result<JsValue, JsValue> {
    let program = parse(source).map_err(|e| JsValue::from_str(&format!("{e}")))?;
    let event_list =
        compiler::compile_strict(&program).map_err(|e| JsValue::from_str(&e))?;
    serde_wasm_bindgen::to_value(&event_list).map_err(|e| JsValue::from_str(&format!("{e}")))
}

/// The editor projection and playback stream share the same compiled source revision.
#[wasm_bindgen]
pub struct SongDocument {
    source: String,
    program: ast::Program,
    output: compiler::EditorScore,
    presets: Vec<String>,
}

#[derive(serde::Serialize)]
struct Inspection<'a> {
    program: &'a ast::Program,
    score: &'a compiler::EventList,
    cursor_beat: f64,
    source_timing: &'a [compiler::SourceTiming],
    origins: &'a [compiler::EditorOrigin],
    placements: &'a [compiler::EditorPlacement],
    instruments: &'a [compiler::EditorInstrument],
    required_presets: &'a [String],
    libraries: &'a [libraries::SampleLibrary],
    kit_bindings: &'a [compiler::KitBinding],
}

impl SongDocument {
    fn compile(source: &str) -> Result<Self, String> {
        let program = parse(source).map_err(|error| error.to_string())?;
        let output = compiler::compile_for_editor(&program)?;
        let presets = package::preset_names(&output.score);
        Ok(Self { source: source.to_owned(), program, output, presets })
    }

    fn projection(&self) -> Inspection<'_> {
        Inspection {
            program: &self.program,
            score: &self.output.score,
            cursor_beat: self.output.cursor_beat,
            source_timing: &self.output.source_timing,
            origins: &self.output.origins,
            placements: &self.output.placements,
            instruments: &self.output.instruments,
            required_presets: &self.presets,
            libraries: &self.output.libraries,
            kit_bindings: &self.output.kit_bindings,
        }
    }
}

/// Project inspection for native editors using the same compiler as the web workspace.
pub fn native_song_inspection(source: &str) -> Result<String, String> {
    let document = SongDocument::compile(source)?;
    serde_json::to_string(&document.projection()).map_err(|error| error.to_string())
}

/// Apply the shared editor's note movement rules and return UTF-16 source edits.
pub fn native_song_move(source: &str, event: usize, delta: f64, midi: i32) -> Result<String, String> {
    if !delta.is_finite() { return Err("Invalid note movement".into()); }
    let document = SongDocument::compile(source)?;
    editor_move::NoteMove::prepare(source, &document.program, &document.output, event)?
        .patch_json(delta, midi)
}

#[wasm_bindgen]
impl SongDocument {
    #[wasm_bindgen(constructor)]
    pub fn new(source: &str) -> Result<SongDocument, JsValue> {
        Self::compile(source).map_err(|error| JsValue::from_str(&error))
    }

    /// Format source using the same implementation as the CLI.
    pub fn format_source(source: &str, style: &str, project: Option<Vec<u8>>) -> Result<String, JsValue> {
        let format = || -> Result<String, String> {
            let style = style.parse()?;
            let Some(project) = project else {
                return formatter::format(source, style);
            };
            let archive = archive::Archive::open(project)?;
            let formatted = formatter::format_fragment(source, style)?;
            formatter::verify_equivalent(&archive.playback_source(Some(source))?,
                &archive.playback_source(Some(&formatted))?)?;
            Ok(formatted)
        };
        format().map_err(|error| JsValue::from_str(&error))
    }

    /// Inspect the arrangement using the compiled document used for playback.
    pub fn arrangement(&self) -> Result<JsValue, JsValue> {
        let timeline = arrangement::inspect_document(self).map_err(|error| JsValue::from_str(&error))?;
        serde_wasm_bindgen::to_value(&timeline).map_err(|error| JsValue::from_str(&error.to_string()))
    }

    /// Move or place an existing phrase and return validated source and UTF-16 edits.
    pub fn edit_arrangement(&self, request: JsValue) -> Result<JsValue, JsValue> {
        let request = serde_wasm_bindgen::from_value(request).map_err(|error| JsValue::from_str(&error.to_string()))?;
        let change = arrangement::edit_document(self, request).map_err(|error| JsValue::from_str(&error))?;
        serde_wasm_bindgen::to_value(&change).map_err(|error| JsValue::from_str(&error.to_string()))
    }

    /// Prepare the same source for a track audition that bypasses song.solo.
    pub fn without_instrument_solo(&self) -> Result<SongDocument, JsValue> {
        let output = compiler::compile_without_instrument_solo(&self.program)
            .map_err(|error| JsValue::from_str(&error))?;
        let presets = package::preset_names(&output.score);
        Ok(Self { source: self.source.clone(), program: self.program.clone(), output, presets })
    }

    pub fn inspection(&self) -> Result<JsValue, JsValue> {
        serde::Serialize::serialize(&self.projection(), &serde_wasm_bindgen::Serializer::new().serialize_maps_as_objects(true))
            .map_err(|error| JsValue::from_str(&error.to_string()))
    }

    pub fn note_move(&self, event_index: usize) -> Result<editor_move::NoteMove, JsValue> {
        editor_move::NoteMove::prepare(&self.source, &self.program, &self.output, event_index).map_err(JsValue::from_str)
    }

    pub fn package_bytes(&self) -> Result<Vec<u8>, JsValue> {
        package::SongPackage::from_compiled(
            self.output.score.clone(), self.output.libraries.clone(), self.output.kit_bindings.clone(),
        )
            .and_then(|package| package.to_bytes())
            .map_err(|error| JsValue::from_str(&error))
    }

    /// Render the mix with candidate normalization settings, retaining authored effects and assets.
    pub fn mastering_stream(&self, sample_rate: u32, presets_json: &str, gain: f64, ceiling: Option<f64>) -> Result<SongStream, JsValue> {
        use compiler::{Event, EventKind};
        let mut score = self.output.score.clone();
        let mut origins = Vec::new();
        let mut original = self.output.origins.iter();
        score.events.retain(|event| {
            let origin = original.next().cloned().unwrap_or_default();
            let keep = !matches!(&event.kind, EventKind::SetProperty { target, .. }
                if target == "song.masterGainDb" || target == "song.peakCeilingDbtp");
            if keep { origins.push(origin); }
            keep
        });
        for (target, value) in [("song.masterGainDb", Some(gain)), ("song.peakCeilingDbtp", ceiling)] {
            if let Some(value) = value {
                score.events.insert(0, Event { time: 0.0, track_name: None,
                    kind: EventKind::SetProperty { target: target.into(), value: value.to_string() } });
                origins.insert(0, compiler::EditorOrigin::default());
            }
        }
        SongStream::from_scoped_score(&score, &self.presets, sample_rate, presets_json, &origins, &self.output.placements)
    }

    pub fn quality_score(&self, rules_json: &str) -> Result<String, JsValue> {
        let rules: Vec<qa::HarmonyRule> = serde_json::from_str(rules_json)
            .map_err(|error| JsValue::from_str(&error.to_string()))?;
        let report = qa::analyze_score(&self.output.score, &rules)
            .map_err(|error| JsValue::from_str(&error))?;
        serde_json::to_string(&report).map_err(|error| JsValue::from_str(&error.to_string()))
    }

    pub fn quality_export(&self, bytes: &[u8], seconds: u32) -> Result<String, JsValue> {
        let report = qa::analyze_wav(std::io::Cursor::new(bytes), Some(&self.output.score), Some(seconds.clamp(1, 90)))
            .map_err(|error| JsValue::from_str(&error))?;
        serde_json::to_string(&report).map_err(|error| JsValue::from_str(&error.to_string()))
    }

    /// Analyze the full authored mix with the same cursor used for playback.
    pub fn quality_render(&self, sample_rate: u32, presets_json: &str, seconds: u32) -> Result<String, JsValue> {
        let mut stream = self.stream(sample_rate, presets_json)?;
        let frames = stream.frames.min(sample_rate as usize * seconds.clamp(1, 90) as usize);
        let mut scanner = qa::AudioScanner::new(sample_rate, 2, qa::Encoding::Pcm, Some(&self.output.score))
            .map_err(|error| JsValue::from_str(&error))?;
        while stream.position() < frames {
            let samples = stream.next_stereo((frames - stream.position()).min(4096));
            if samples.is_empty() { break; }
            scanner.add(&samples).map_err(|error| JsValue::from_str(&error))?;
        }
        let mut report = scanner.finish().map_err(|error| JsValue::from_str(&error))?;
        report.coverage.truncated |= frames < stream.frames;
        serde_json::to_string(&report).map_err(|error| JsValue::from_str(&error.to_string()))
    }
    pub fn stream(&self, sample_rate: u32, presets_json: &str) -> Result<SongStream, JsValue> {
        SongStream::from_scoped_score(&self.output.score, &self.presets, sample_rate, presets_json,
            &self.output.origins, &self.output.placements)
    }

    /// End the schedule at the call boundary and let the same renderer finish its tails.
    pub fn stream_with_tail(&self, sample_rate: u32, presets_json: &str, end_beat: f64) -> Result<SongStream, JsValue> {
        use compiler::{EndMode, EventKind, EventList};
        if !end_beat.is_finite() || end_beat <= 0.0 {
            return Err(JsValue::from_str("Choose a track call with a playable range."));
        }
        let count = self.output.score.events.partition_point(|event| event.time < end_beat);
        let mut score = EventList {
            total_beats: end_beat,
            end_mode: EndMode::Tail,
            events: self.output.score.events[..count].to_vec(),
        };
        for event in &mut score.events {
            if let EventKind::Note { gate, .. } = &mut event.kind {
                *gate = gate.min(end_beat - event.time);
            }
        }
        let presets = package::preset_names(&score);
        SongStream::from_scoped_score(&score, &presets, sample_rate, presets_json,
            &self.output.origins[..count], &self.output.placements)
    }
}

/// Standard MIDI File conversion uses the same Rust compiler as playback.
#[wasm_bindgen]
pub fn import_midi_file(bytes: &[u8]) -> Result<String, JsValue> {
    let imported = midi::import(bytes).map_err(|error| JsValue::from_str(&error))?;
    serde_json::to_string(&imported).map_err(|error| JsValue::from_str(&error.to_string()))
}

#[wasm_bindgen]
pub struct ExportedMidi(midi::Export);

#[wasm_bindgen]
impl ExportedMidi {
    pub fn bytes(&self) -> Vec<u8> {
        self.0.bytes.clone()
    }

    pub fn warnings(&self) -> Vec<String> {
        self.0.warnings.clone()
    }
}

#[wasm_bindgen]
pub fn export_midi_file(source: &str) -> Result<ExportedMidi, JsValue> {
    midi::export(source).map(ExportedMidi).map_err(|error| JsValue::from_str(&error))
}

/// Measure local PCM WAV data at its encoded sample rate.
#[wasm_bindgen]
pub fn quality_wav(bytes: &[u8], seconds: u32) -> Result<String, JsValue> {
    let report = qa::analyze_wav(std::io::Cursor::new(bytes), None, Some(seconds.clamp(1, 90)))
        .map_err(|error| JsValue::from_str(&error))?;
    serde_json::to_string(&report).map_err(|error| JsValue::from_str(&error.to_string()))
}

/// Return the validated score and its editable source locations.
#[wasm_bindgen]
pub fn inspect_song(source: &str) -> Result<JsValue, JsValue> {
    SongDocument::new(source)?.inspection()
}

/// A reader with this feature uses the single explicit timing grammar.
#[wasm_bindgen]
pub fn supports_single_timing_model() -> bool {
    true
}

/// Whether this engine understands quoted voice cues and score-v2 packages.
#[wasm_bindgen]
pub fn supports_vocal_instrument() -> bool {
    true
}

/// Whether this engine can prepare Chip instruments from cached SPC or NSF renders.
#[wasm_bindgen]
pub fn supports_chip_instrument() -> bool {
    true
}

/// Hold chip-file bytes so the next stream can read a prepared render.
#[wasm_bindgen]
pub fn chip_provide_file(name: &str, bytes: &[u8]) {
    chip::provide_file(name, bytes.to_vec());
}

/// Register a browser-rendered stereo chip buffer under its cache key.
#[wasm_bindgen]
pub fn chip_register_pcm(
    key: &str,
    left: &[f32],
    right: &[f32],
    root_hz: f64,
    pitched: bool,
    loop_start: i32,
) -> Result<(), JsValue> {
    if left.is_empty() || left.len() != right.len() || left.len() > 600 * 96_000 {
        return Err(JsValue::from_str("Chip PCM must be matching stereo frames within the prepare limit"));
    }
    chip::register_buffer(chip::ChipBuffer {
        key: key.to_string(),
        left: left.to_vec().into(),
        right: right.to_vec().into(),
        root_hz,
        pitched,
        loop_start: (loop_start >= 0).then_some(loop_start as usize),
    });
    Ok(())
}

/// Attach a decoder's 50 Hz SPC voice peaks to its prepared stereo render.
#[wasm_bindgen]
pub fn chip_register_spc_peaks(key: &str, peaks: &[f32]) {
    chip::register_voice_peaks(key, peaks);
}

/// Cache key for one chip render after the file digest is known.
#[wasm_bindgen]
pub fn chip_cache_key(settings_json: &str, digest: &str, sample_rate: u32) -> Result<String, JsValue> {
    let settings: chip::ChipSettings = serde_json::from_str(settings_json)
        .map_err(|error| JsValue::from_str(&error.to_string()))?;
    settings.validate().map_err(|error| JsValue::from_str(&error))?;
    Ok(settings.cache_key(digest, sample_rate))
}

/// Prepare a chip render that the core can build without the browser GME module.
#[wasm_bindgen]
pub fn chip_prepare(settings_json: &str, sample_rate: u32) -> Result<String, JsValue> {
    let settings: chip::ChipSettings = serde_json::from_str(settings_json)
        .map_err(|error| JsValue::from_str(&error.to_string()))?;
    let buffer = chip::prepare_settings(&settings, sample_rate).map_err(|error| JsValue::from_str(&error))?;
    Ok(buffer.key)
}

/// Voice and sample names from an SPC or NSF snapshot.
#[wasm_bindgen]
pub fn chip_inspect(bytes: &[u8]) -> Result<JsValue, JsValue> {
    let inspection = chip::inspect_prepared(bytes).map_err(|error| JsValue::from_str(&error))?;
    serde_wasm_bindgen::to_value(&inspection).map_err(|error| JsValue::from_str(&error.to_string()))
}

/// Read dependencies from a validated score package without running its source.
#[wasm_bindgen]
pub fn inspect_song_package(bytes: &[u8]) -> Result<JsValue, JsValue> {
    let package = package::SongPackage::from_bytes(bytes).map_err(|error| JsValue::from_str(&error))?;
    #[derive(serde::Serialize)]
    struct Dependencies<'a> {
        required_presets: &'a [String],
        libraries: &'a [libraries::SampleLibrary],
        kit_bindings: &'a [compiler::KitBinding],
    }
    serde_wasm_bindgen::to_value(&Dependencies {
        required_presets: package.required_presets(),
        libraries: package.libraries(),
        kit_bindings: package.kit_bindings(),
    }).map_err(|error| JsValue::from_str(&error.to_string()))
}

/// Render a finite buffered WAV export for callers that explicitly request it.
#[wasm_bindgen]
pub fn render_song_wav(source: &str, sample_rate: u32) -> Result<Vec<u8>, JsValue> {
    render_song_wav_with_presets(source, sample_rate, "[]")
}

#[wasm_bindgen]
pub fn render_song_samples(source: &str, sample_rate: u32) -> Result<Vec<f32>, JsValue> {
    render_song_samples_with_presets(source, sample_rate, "[]")
}

/// Return measured Hz, MIDI root, recorded cents offset, and confidence.
#[wasm_bindgen]
pub fn analyze_sample_pitch(samples: &[f32], sample_rate: u32) -> Vec<f64> {
    dsp::tuner::analyze_sample(samples, sample_rate).map_or_else(Vec::new, |pitch|
        vec![pitch.frequency, f64::from(pitch.midi_note), pitch.fine_tune_cents, pitch.confidence]
    )
}

/// A loaded preset zone transferred from JS → WASM.
#[derive(serde::Deserialize, Clone)]
struct WasmLoadedZone {
    #[serde(rename = "keyRangeLow")]
    key_range_low: u8,
    #[serde(rename = "keyRangeHigh")]
    key_range_high: u8,
    #[serde(rename = "rootNote")]
    root_note: u8,
    #[serde(rename = "fineTuneCents")]
    fine_tune_cents: f64,
    #[serde(default, rename = "fixedPitch")]
    fixed_pitch: bool,
    #[serde(rename = "sampleRate")]
    sample_rate: u32,
    #[serde(rename = "loopStart")]
    loop_start: Option<u64>,
    #[serde(rename = "loopEnd")]
    loop_end: Option<u64>,
    #[serde(default, rename = "velocityRange")]
    velocity_range: Option<preset::VelocityRange>,
    /// Mono f32 PCM samples, decoded on the JS side.
    samples: Vec<f32>,
}

/// A child node in a composite preset.
#[derive(serde::Deserialize, Clone)]
#[serde(tag = "type", rename_all = "lowercase")]
enum WasmLoadedChild {
    Sampler {
        zones: Vec<WasmLoadedZone>,
        #[serde(default, rename = "isDrumKit")]
        is_drum_kit: bool,
        #[serde(default)]
        envelope: Option<preset::ADSRConfig>,
    },
    Composite {
        mode: String,
        children: Vec<WasmLoadedChild>,
        #[serde(default, rename = "mixLevels")]
        mix_levels: Option<Vec<f64>>,
        #[serde(default, rename = "splitPoints")]
        split_points: Option<Vec<u8>>,
        #[serde(default, rename = "chainEffects")]
        chain_effects: Option<Vec<compiler::Effect>>,
        #[serde(default)]
        routes: Option<Vec<dsp::composite::NoteRoute>>,
    },
    Oscillator {
        #[serde(flatten)]
        config: compiler::InstrumentConfig,
        #[serde(default, rename = "nodeId")]
        node_id: Option<String>,
    },
}

/// A loaded preset transferred from JS → WASM.
/// Can be a simple sampler or a composite with multiple children.
#[derive(serde::Deserialize)]
struct WasmLoadedPreset {
    /// The preset name as it appears in loadPreset("name").
    name: String,
    /// Preset type: "sampler" or "composite"
    #[serde(default, rename = "presetType")]
    preset_type: Option<String>,
    /// Whether this is a drum kit (percussion mode) — for simple samplers.
    #[serde(default, rename = "isDrumKit")]
    is_drum_kit: bool,
    /// Loaded sample zones with PCM data — for simple samplers.
    #[serde(default)]
    zones: Vec<WasmLoadedZone>,
    /// Composite mode: "layer", "split", or "chain"
    #[serde(default)]
    mode: Option<String>,
    /// Children for composite presets.
    #[serde(default)]
    children: Vec<WasmLoadedChild>,
    /// Mix levels for layer mode.
    #[serde(default, rename = "mixLevels")]
    mix_levels: Option<Vec<f64>>,
    #[serde(default, rename = "splitPoints")]
    split_points: Option<Vec<u8>>,
    #[serde(default, rename = "chainEffects")]
    chain_effects: Option<Vec<compiler::Effect>>,
    #[serde(default)]
    audition_effects: Vec<compiler::Effect>,
    #[serde(default)]
    routes: Option<Vec<dsp::composite::NoteRoute>>,
    #[serde(default)]
    phrase: Option<WasmLoadedPhrase>,
}

#[derive(serde::Deserialize)]
struct WasmLoadedPhrase {
    contour: Vec<dsp::phrase::PitchFrame>,
    config: dsp::phrase::Config,
}

/// Build a sampler from zones.
fn build_sampler_from_zones(zones: &[WasmLoadedZone], is_drum_kit: bool) -> Result<dsp::sampler::Sampler, String> {
    let loaded_zones = zones.iter().map(|z| {
        let buffer = dsp::sampler::SampleBuffer::from_f32(&z.samples, z.sample_rate);
        dsp::sampler::LoadedZone {
            key_range_low: z.key_range_low,
            key_range_high: z.key_range_high,
            root_note: z.root_note,
            fine_tune_cents: z.fine_tune_cents,
            fixed_pitch: z.fixed_pitch,
            sample_rate: z.sample_rate,
            loop_start: z.loop_start,
            loop_end: z.loop_end,
            buffer,
        }
    }).collect();
    let mut sampler = dsp::sampler::Sampler::new(loaded_zones, is_drum_kit);
    sampler.set_velocity_ranges(zones.iter().map(|zone| zone.velocity_range).collect())?;
    Ok(sampler)
}

/// Build a composite child from the WASM data.
fn build_composite_child(child: &WasmLoadedChild) -> Result<dsp::composite::CompositeChild, String> {
    Ok(match child {
        WasmLoadedChild::Sampler { zones, is_drum_kit, envelope } => {
            let mut sampler = build_sampler_from_zones(zones, *is_drum_kit)?;
            sampler.envelope = envelope.clone();
            dsp::composite::CompositeChild::Sampler(sampler)
        }
        WasmLoadedChild::Composite { mode, children, mix_levels, split_points, chain_effects, routes } => {
            dsp::composite::CompositeChild::Composite(Box::new(build_composite(
                mode, children, mix_levels.clone(), split_points.clone(), chain_effects.as_deref(), routes.as_deref(),
            )?))
        }
        WasmLoadedChild::Oscillator { config, node_id } => {
            package::validate_instrument(config)?;
            if let Some(id) = node_id {
                if !preset_rack::valid_node_id(id) { return Err("Invalid preset device ID".into()); }
                dsp::composite::CompositeChild::AddressedOscillator(config.clone(), id.as_str().into())
            } else {
                dsp::composite::CompositeChild::Oscillator(config.clone())
            }
        }
    })
}

fn build_composite(
    mode: &str,
    children: &[WasmLoadedChild],
    mix_levels: Option<Vec<f64>>,
    split_points: Option<Vec<u8>>,
    chain_effects: Option<&[compiler::Effect]>,
    routes: Option<&[dsp::composite::NoteRoute]>,
) -> Result<dsp::composite::CompositeInstrument, String> {
    let mut children = children.iter().map(build_composite_child).collect::<Result<Vec<_>, _>>()?;
    if mode == "routed" {
        return dsp::composite::CompositeInstrument::new_routed(children, routes.ok_or("Missing composite routes")?.to_vec());
    }
    if routes.is_some() { return Err("Note routes require routed composite mode".into()); }
    if let Some(effects) = chain_effects {
        if mode != "chain" || children.len() != 1 || !package::valid_effect_list(effects)
            || effects.iter().any(|effect| matches!(effect, compiler::Effect::Sidechain { .. })) {
            return Err("Invalid preset effect chain".into());
        }
        return Ok(dsp::composite::CompositeInstrument::new_chain(children.remove(0), effects.to_vec()));
    }
    Ok(match mode {
        "split" => dsp::composite::CompositeInstrument::new_split(children, split_points),
        // Existing packages use the legacy layer behavior for chain presets.
        "chain" => dsp::composite::CompositeInstrument::new_layer(children, None),
        _ => dsp::composite::CompositeInstrument::new_layer(children, mix_levels),
    })
}

/// Build a preset (sampler or composite) from the WASM-transferred data.
fn build_preset(preset: &WasmLoadedPreset) -> Result<dsp::engine::RegisteredPreset, String> {
    if let Some(phrase) = &preset.phrase {
        let [zone] = preset.zones.as_slice() else { return Err("Phrase requires one source zone".into()); };
        if zone.sample_rate != 22_050 || zone.samples.is_empty() || zone.samples.len() > 30 * 22_050
            || zone.samples.iter().any(|sample| !sample.is_finite())
            || phrase.contour.len() > 4096 {
            return Err("Phrase needs finite mono PCM at 22.05 kHz for up to 30 seconds".into());
        }
        return dsp::phrase::Engine::new(zone.samples.clone(), phrase.contour.clone(), phrase.config.clone())
            .map(dsp::engine::RegisteredPreset::Phrase);
    }
    Ok(if preset.preset_type.as_deref() == Some("composite") || !preset.children.is_empty() {
        dsp::engine::RegisteredPreset::Composite(build_composite(
            preset.mode.as_deref().unwrap_or("layer"),
            &preset.children,
            preset.mix_levels.clone(),
            preset.split_points.clone(),
            preset.chain_effects.as_deref(),
            preset.routes.as_deref(),
        )?)
    } else {
        dsp::engine::RegisteredPreset::Sampler(build_sampler_from_zones(&preset.zones, preset.is_drum_kit)?)
    })
}

fn registered_engine(
    sample_rate: u32,
    presets_json: &str,
    required: &[String],
) -> Result<dsp::engine::AudioEngine, JsValue> {
    validate_sample_rate(sample_rate)?;
    if presets_json.len() > MAX_BROWSER_PRESET_BYTES {
        return Err(JsValue::from_str(
            "Decoded preset data exceeds the browser memory budget",
        ));
    }
    let presets: Vec<WasmLoadedPreset> = serde_json::from_str(presets_json)
        .map_err(|err| JsValue::from_str(&format!("Invalid loaded preset data: {err}")))?;
    if presets.len() > 128 {
        return Err(JsValue::from_str("Too many browser presets"));
    }
    let mut engine = dsp::engine::AudioEngine::new(f64::from(sample_rate));
    let mut loaded = std::collections::HashSet::new();
    for preset in presets {
        if !loaded.insert(preset.name.clone()) {
            return Err(JsValue::from_str("Duplicate loaded preset"));
        }
        match build_preset(&preset).map_err(|error| JsValue::from_str(&error))? {
            dsp::engine::RegisteredPreset::Sampler(sampler) => {
                engine.register_preset(preset.name, sampler)
            }
            dsp::engine::RegisteredPreset::Composite(composite) => {
                engine.register_composite(preset.name, composite)
            }
            dsp::engine::RegisteredPreset::Phrase(phrase) => engine.register_phrase(preset.name, phrase),
        }
    }
    if let Some(missing) = required.iter().find(|name| !loaded.contains(*name)) {
        return Err(JsValue::from_str(&format!(
            "Preset '{missing}' is not loaded"
        )));
    }
    Ok(engine)
}

/// Sample-clock transport for the live player. Only bounded stereo blocks cross the WASM boundary.
#[wasm_bindgen]
pub struct SongStream {
    cursor: dsp::engine::RenderCursor,
    bpm: f64,
    tuning_hz: f64,
    frames: usize,
    display: std::sync::Arc<[metadata::DisplayPoint]>,
}

#[wasm_bindgen]
impl SongStream {
    #[wasm_bindgen(constructor)]
    pub fn new(source: &str, sample_rate: u32, presets_json: &str) -> Result<SongStream, JsValue> {
        SongDocument::new(source)?.stream(sample_rate, presets_json)
    }

    /// Replay a compiled score without evaluating its source on the receiver.
    pub fn from_package(bytes: &[u8], sample_rate: u32, presets_json: &str) -> Result<SongStream, JsValue> {
        let package = package::SongPackage::from_bytes(bytes).map_err(|error| JsValue::from_str(&error))?;
        let presets: Vec<WasmLoadedPreset> = serde_json::from_str(presets_json)
            .map_err(|error| JsValue::from_str(&error.to_string()))?;
        if presets.iter().any(|preset| preset.phrase.is_some()) {
            return Err(JsValue::from_str("Phrase playback requires the Songwalker source and its track-call placements"));
        }
        Self::from_score(package.score(), package.required_presets(), sample_rate, presets_json, &[])
    }

    #[wasm_bindgen(getter)]
    pub fn bpm(&self) -> f64 {
        self.bpm
    }

    #[wasm_bindgen(getter)]
    pub fn tuning_hz(&self) -> f64 {
        self.tuning_hz
    }

    #[wasm_bindgen(getter)]
    pub fn frames(&self) -> usize {
        self.frames
    }

    #[wasm_bindgen(getter)]
    pub fn position(&self) -> usize {
        self.cursor.position()
    }

    pub fn display_timeline(&self) -> Result<String, JsValue> {
        serde_json::to_string(self.display.as_ref()).map_err(|error| JsValue::from_str(&error.to_string()))
    }

    /// Optional source-instance readings for the current render cursor.
    pub fn spc_voice_peaks(&self) -> String {
        self.cursor.spc_voice_peaks()
    }

    pub fn seek(&mut self, frame: usize) {
        self.cursor.seek(frame);
    }

    pub fn seek_step(&mut self, frame: usize, budget: usize) -> bool {
        self.cursor.seek_step(frame, budget.min(16_384))
    }

    pub fn remember_loop_start(&mut self) {
        self.cursor.remember_loop_start();
    }

    pub fn set_monitor_mix(&mut self, audition: bool, placements: &[u32], muted: &[u32], backing: f64) {
        self.cursor.set_monitor_mix(audition.then_some(placements), muted, backing);
    }

    pub fn set_live_parameter(&mut self, placements: &[u32], name: &str, value: f64) {
        if let Some(parameter) = compiler::TrackParameter::parse(name).filter(|parameter| parameter.accepts(value)) {
            self.cursor.set_live_parameter(placements, parameter, value);
        }
    }

    pub fn clear_live_parameters(&mut self) {
        self.cursor.clear_live_parameters();
    }

    /// Compile a revised schedule against the same prepared instrument assets.
    pub fn edited_document(&self, document: &SongDocument) -> Result<SongStream, JsValue> {
        if document.presets.iter().any(|name| !self.cursor.has_preset(name)) {
            return Err(JsValue::from_str("Prepare the edited song's instruments before playback"));
        }
        let timing = package::score_timing(&document.output.score).map_err(|error| JsValue::from_str(&error))?;
        let cursor = self.cursor.edited_score(&document.output.score, &document.output.origins, &document.output.placements);
        let frames = cursor.remaining();
        let display = metadata::timeline(&document.output.score).map_err(|error| JsValue::from_str(&error))?.into();
        Ok(Self { cursor, bpm: timing.bpm, tuning_hz: timing.tuning_hz, frames, display })
    }

    /// Call between cursors prepared from the same instrument assets.
    pub fn reuse_earlier_state(&mut self, previous: &SongStream, frame: usize) {
        self.cursor.reuse_earlier_state(&previous.cursor, frame);
    }

    /// Prepare a checkpoint for a new loop mix without interrupting queued playback.
    pub fn monitor_variant(&self) -> SongStream {
        Self { cursor: self.cursor.monitor_variant(), bpm: self.bpm, tuning_hz: self.tuning_hz, frames: self.frames, display: self.display.clone() }
    }

    pub fn adopt_loop_monitor(&mut self, prepared: &SongStream) {
        self.cursor.adopt_loop_monitor(&prepared.cursor);
    }

    pub fn next_mono(&mut self, frames: usize) -> Vec<f32> {
        let count = frames.min(4096).min(self.frames.saturating_sub(self.cursor.position()));
        let mut mono = [0.0; 4096];
        self.cursor.render_into(&mut mono[..count]);
        mono[..count].iter().map(|sample| *sample as f32).collect()
    }

    pub fn peak_reduction_db(&self) -> f64 {
        self.cursor.peak_reduction_db()
    }

    pub fn next_stereo(&mut self, frames: usize) -> Vec<f32> {
        let count = frames.min(4096).min(self.cursor.remaining());
        let mut left = [0.0; 4096];
        let mut right = [0.0; 4096];
        self.cursor
            .render_stereo_into(&mut left[..count], &mut right[..count]);
        left[..count]
            .iter()
            .zip(&right[..count])
            .flat_map(|(left, right)| [*left as f32, *right as f32])
            .collect()
    }
}

impl SongStream {
    fn from_score(
        score: &compiler::EventList,
        required_presets: &[String],
        sample_rate: u32,
        presets_json: &str,
        origins: &[compiler::EditorOrigin],
    ) -> Result<Self, JsValue> {
        Self::from_scoped_score(score, required_presets, sample_rate, presets_json, origins, &[])
    }

    fn from_scoped_score(
        score: &compiler::EventList,
        required_presets: &[String],
        sample_rate: u32,
        presets_json: &str,
        origins: &[compiler::EditorOrigin],
        placements: &[compiler::EditorPlacement],
    ) -> Result<Self, JsValue> {
        let mut engine = registered_engine(sample_rate, presets_json, required_presets)?;
        engine.prepare_chips(score).map_err(|error| JsValue::from_str(&error))?;
        let timing = package::score_timing(score).map_err(|err| JsValue::from_str(&err))?;
        let cursor = engine.render_scoped_cursor(score, None, origins, placements);
        let frames = cursor.remaining();
        let display = metadata::timeline(score).map_err(|error| JsValue::from_str(&error))?.into();
        Ok(Self { cursor, bpm: timing.bpm, tuning_hz: timing.tuning_hz, frames, display })
    }
}

#[wasm_bindgen]
pub fn render_song_samples_with_presets(
    source: &str,
    sample_rate: u32,
    presets_json: &str,
) -> Result<Vec<f32>, JsValue> {
    let mut stream = SongDocument::new(source)?.stream(sample_rate, presets_json)?;
    browser_export_frames(&stream.cursor)?;
    let mut samples = vec![0.0; stream.frames];
    stream.cursor.render_into(&mut samples);
    Ok(samples.into_iter().map(|value| value as f32).collect())
}

#[wasm_bindgen]
pub fn render_song_wav_with_presets(
    source: &str,
    sample_rate: u32,
    presets_json: &str,
) -> Result<Vec<u8>, JsValue> {
    let mut stream = SongDocument::new(source)?.stream(sample_rate, presets_json)?;
    browser_export_frames(&stream.cursor)?;
    let mut pcm = Vec::with_capacity(stream.frames * 2);
    while stream.position() < stream.frames {
        pcm.extend(stream.next_stereo(4096).into_iter().map(|value|
            (f64::from(value).clamp(-1.0, 1.0) * f64::from(i16::MAX)) as i16));
    }
    Ok(dsp::renderer::encode_wav_public(&pcm, sample_rate, 2))
}

/// WASM-exposed: query the compilation state at a given cursor byte offset.
///
/// Returns a JSON object with the active instrument, BPM, tuning, note length,
/// track name, and beat position at the cursor. Used by the editor to determine
/// which instrument to preview when a piano key is pressed.
#[wasm_bindgen]
pub fn get_instrument_at_cursor(
    source: &str,
    cursor_byte_offset: usize,
) -> Result<JsValue, JsValue> {
    let ctx = compiler::cursor_context(source, cursor_byte_offset)
        .map_err(|e| JsValue::from_str(&e))?;
    serde_wasm_bindgen::to_value(&ctx).map_err(|e| JsValue::from_str(&format!("{e}")))
}

/// WASM-exposed: render a single note to mono f32 PCM samples.
///
/// Used by the piano keyboard to preview notes with the instrument active
/// at the cursor. Constructs a minimal EventList, renders through the
/// AudioEngine with `EndMode::Release`, and caps at 4 seconds.
///
/// * `pitch` — note name (e.g. "C4", "A3")
/// * `velocity` — note velocity 0–127
/// * `gate_beats` — audible note duration in beats
/// * `bpm` — tempo for beat→seconds conversion
/// * `tuning_pitch` — A4 reference frequency (e.g. 440.0)
/// * `sample_rate` — output sample rate
/// * `instrument_json` — `InstrumentConfig` serialized as JSON
/// * `presets_json` — optional JSON array of loaded preset data (pass "[]" if none)
#[wasm_bindgen]
pub fn render_single_note(
    pitch: &str,
    velocity: f64,
    gate_beats: f64,
    bpm: f64,
    tuning_pitch: f64,
    sample_rate: u32,
    instrument_json: &str,
    presets_json: &str,
) -> Result<Vec<f32>, JsValue> {
    let mut stream = render_note_stream(pitch, velocity, gate_beats, bpm, tuning_pitch, sample_rate, instrument_json, presets_json)?;
    let mut output = vec![0.0; stream.frames];
    stream.cursor.render_into(&mut output);
    Ok(output.into_iter().map(|sample| sample as f32).collect())
}

/// Prepare a meter-aware preview of one note using the ordinary preview renderer.
#[wasm_bindgen]
pub fn render_note_stream(
    pitch: &str,
    velocity: f64,
    gate_beats: f64,
    bpm: f64,
    tuning_pitch: f64,
    sample_rate: u32,
    instrument_json: &str,
    presets_json: &str,
) -> Result<SongStream, JsValue> {
    let instrument: compiler::InstrumentConfig = serde_json::from_str(instrument_json)
        .map_err(|e| JsValue::from_str(&format!("Invalid instrument JSON: {e}")))?;

    // Build a minimal EventList with one note.
    let event_list = compiler::EventList {
        events: vec![
            // Set BPM
            compiler::Event {
                time: 0.0,
                kind: compiler::EventKind::SetProperty {
                    target: "song.beatsPerMinute".to_string(),
                    value: format!("{bpm}"),
                },
                track_name: None,
            },
            // Set tuning
            compiler::Event {
                time: 0.0,
                kind: compiler::EventKind::SetProperty {
                    target: "song.tuningPitch".to_string(),
                    value: format!("{tuning_pitch}"),
                },
                track_name: None,
            },
            // The note
            compiler::Event {
                time: 0.0,
                kind: compiler::EventKind::Note {
                    pitch: pitch.to_string(),
                    velocity,
                    gate: gate_beats,
                    instrument,
                    source_start: 0,
                    source_end: 0,
                    state: None,
                },
                track_name: None,
            },
        ],
        total_beats: gate_beats,
        end_mode: compiler::EndMode::Release,
        when_rules: vec![],
    };

    package::validate_score(&event_list).map_err(|err| JsValue::from_str(&err))?;
    let mut engine = registered_engine(sample_rate, presets_json, &[])?;
    engine.prepare_chips(&event_list).map_err(|error| JsValue::from_str(&error))?;

    let cursor = engine.render_cursor(&event_list);
    let frames = cursor.remaining().min(4 * sample_rate as usize);
    Ok(SongStream { cursor, bpm, tuning_hz: tuning_pitch, frames, display: Default::default() })
}

/// One held MIDI note, including all of its prepared preset layers.
#[wasm_bindgen]
pub struct MidiVoice {
    voices: Vec<dsp::composite::CompositeVoice>,
    filter: dsp::track_automation::VoiceFilter,
    values: dsp::track_automation::TrackValues,
    cutoff: Option<f64>,
    mod_depth: f64,
    mod_wheel: f64,
    glide: usize,
    rate: f64,
    effects: Option<dsp::engine::StreamEffects>,
    tail: usize,
    released: bool,
}

/// Loaded once per instrument selection. Individual notes share its sample buffers.
#[wasm_bindgen]
pub struct MidiPreset(dsp::engine::RegisteredPreset, Vec<compiler::Effect>);

#[wasm_bindgen]
impl MidiPreset {
    #[wasm_bindgen(constructor)]
    pub fn new(name: &str, presets: &str) -> Result<MidiPreset, JsValue> {
        let presets: Vec<WasmLoadedPreset> = serde_json::from_str(presets)
            .map_err(|error| JsValue::from_str(&error.to_string()))?;
        let preset = presets.iter().find(|preset| preset.name == name)
            .ok_or_else(|| JsValue::from_str("The MIDI preview preset was not prepared"))?;
        if !package::valid_effect_list(&preset.audition_effects)
            || preset.audition_effects.iter().any(|effect| matches!(effect, compiler::Effect::Sidechain { .. }))
        {
            return Err(JsValue::from_str("Invalid audition effects"));
        }
        build_preset(preset).map(|sound| MidiPreset(sound, preset.audition_effects.clone()))
            .map_err(|error| JsValue::from_str(&error))
    }

    pub fn phrase(&self, rate: u32) -> Result<Option<MidiPhrase>, JsValue> {
        validate_sample_rate(rate)?;
        Ok(match &self.0 {
            dsp::engine::RegisteredPreset::Phrase(engine) => {
                let mut engine = engine.fork();
                engine.at_output_rate(f64::from(rate));
                Some(MidiPhrase(engine))
            }
            _ => None,
        })
    }

    pub fn start(&self, pitch: &str, velocity: f64, tuning_hz: f64, rate: u32,
                 instrument: &str) -> Result<MidiVoice, JsValue> {
        validate_sample_rate(rate)?;
        let config = MidiVoice::config(instrument)?;
        let key = dsp::engine::note_to_midi(pitch).and_then(|note| u8::try_from(note).ok())
            .filter(|&note| note < 128)
            .ok_or_else(|| JsValue::from_str("Invalid MIDI preview pitch"))?;
        MidiVoice::frequency(pitch, tuning_hz)?;
        let velocity = (velocity / 127.0).clamp(0.0, 1.0);
        let rate = f64::from(rate);
        let voices = match &self.0 {
            dsp::engine::RegisteredPreset::Sampler(sampler) =>
                sampler.start_voice(key, velocity, tuning_hz, rate)
                    .map(dsp::composite::CompositeVoice::Sampler).into_iter().collect(),
            dsp::engine::RegisteredPreset::Composite(preset) =>
                preset.trigger_note(key, velocity, tuning_hz, rate),
            dsp::engine::RegisteredPreset::Phrase(_) =>
                return Err(JsValue::from_str("Phrase presets use the shared Phrase audition transport")),
        };
        let config = match &self.0 {
            dsp::engine::RegisteredPreset::Composite(preset) => preset.solo_oscillator().unwrap_or(&config),
            _ => &config,
        };
        let mut voice = MidiVoice::with_voices(voices, config, rate);
        if !self.1.is_empty() {
            voice.effects = Some(dsp::engine::StreamEffects::for_route(&self.1, rate));
        }
        Ok(voice)
    }
}

#[wasm_bindgen]
pub struct MidiPhrase(dsp::phrase::Engine);

#[wasm_bindgen]
impl MidiPhrase {
    pub fn note_on(&mut self, key: u8, velocity: f32) {
        if key < 128 && velocity.is_finite() {
            self.0.note_on(key, (velocity / 127.0).clamp(0.0, 1.0));
        }
    }

    pub fn note_off(&mut self, key: u8) {
        self.0.note_off(key);
    }

    #[wasm_bindgen(getter)]
    pub fn sounding(&self) -> bool {
        self.0.sounding()
    }

    pub fn render(&mut self, frames: usize) -> Vec<f32> {
        let mut output = vec![0.0; frames.min(4096)];
        self.0.render(&mut output);
        output
    }
}

impl MidiVoice {
    fn config(instrument: &str) -> Result<compiler::InstrumentConfig, JsValue> {
        let config = serde_json::from_str(instrument)
            .map_err(|error| JsValue::from_str(&error.to_string()))?;
        package::validate_instrument(&config).map_err(|error| JsValue::from_str(&error))?;
        Ok(config)
    }

    fn frequency(pitch: &str, tuning_hz: f64) -> Result<f64, JsValue> {
        dsp::engine::note_to_frequency_with_tuning(pitch, tuning_hz)
            .filter(|frequency| frequency.is_finite() && *frequency > 0.0)
            .ok_or_else(|| JsValue::from_str("Invalid MIDI preview pitch"))
    }

    fn with_voices(voices: Vec<dsp::composite::CompositeVoice>, config: &compiler::InstrumentConfig,
                   rate: f64) -> Self {
        Self {
            voices,
            filter: dsp::track_automation::VoiceFilter::new(rate, config),
            values: Default::default(),
            cutoff: config.cutoff,
            mod_depth: config.cutoff.map_or(0.0, |_| config.wheel_cutoff_amount()),
            mod_wheel: 0.0,
            glide: (config.glide.unwrap_or(0.0) * rate) as usize,
            rate,
            effects: None,
            tail: 0,
            released: false,
        }
    }
}

#[wasm_bindgen]
impl MidiVoice {
    #[wasm_bindgen(constructor)]
    pub fn new(pitch: &str, velocity: f64, tuning_hz: f64, rate: u32, instrument: &str) -> Result<MidiVoice, JsValue> {
        validate_sample_rate(rate)?;
        let config = Self::config(instrument)?;
        let frequency = Self::frequency(pitch, tuning_hz)?;
        let rate = f64::from(rate);
        if let Some(graph) = &config.composite {
            let key = dsp::engine::note_to_midi(pitch).and_then(|note| u8::try_from(note).ok())
                .filter(|key| *key < 128).ok_or_else(|| JsValue::from_str("Invalid composite audition key"))?;
            let graph = dsp::engine::AudioEngine::new(rate).inline_graph(graph)
                .ok_or_else(|| JsValue::from_str("Prepare the composite's referenced presets before audition"))?;
            let voices = graph.trigger_note(key, (velocity / 127.0).clamp(0.0, 1.0), tuning_hz, rate);
            return Ok(Self::with_voices(voices, &config, rate));
        }
        let mut voice = dsp::voice::Voice::with_config(rate, &config);
        voice.note_on(frequency, (velocity / 127.0).clamp(0.0, 1.0));
        Ok(Self::with_voices(vec![dsp::composite::CompositeVoice::Oscillator(voice)], &config, rate))
    }

    pub fn glide_to(&mut self, pitch: &str, tuning_hz: f64) -> Result<bool, JsValue> {
        if self.released || self.glide == 0 { return Ok(false); }
        let [dsp::composite::CompositeVoice::Oscillator(voice)] = self.voices.as_mut_slice() else {
            return Ok(false);
        };
        voice.slide_to(Self::frequency(pitch, tuning_hz)?, self.glide);
        Ok(true)
    }

    /// Reuse the single synth voice and keep delay/reverb running across a new attack.
    pub fn restart_mono_note(&mut self, pitch: &str, velocity: f64, tuning_hz: f64) -> Result<bool, JsValue> {
        if self.glide == 0 { return Ok(false); }
        let [dsp::composite::CompositeVoice::Oscillator(voice)] = self.voices.as_mut_slice() else {
            return Ok(false);
        };
        voice.note_on(Self::frequency(pitch, tuning_hz)?, (velocity / 127.0).clamp(0.0, 1.0));
        self.filter.restart();
        self.released = false;
        self.tail = 0;
        Ok(true)
    }

    pub fn release(&mut self) {
        self.released = true;
        for voice in &mut self.voices {
            voice.note_off();
        }
        self.filter.release();
        if self.effects.is_some() {
            self.tail = (self.rate * 3.0) as usize;
        }
    }

    pub fn set_parameter(&mut self, name: &str, value: f64) {
        if name == "modWheel" && (0.0..=1.0).contains(&value) {
            self.mod_wheel = value;
            for voice in &mut self.voices {
                if let dsp::composite::CompositeVoice::Oscillator(oscillator) = voice {
                    oscillator.set_mod_wheel(value);
                }
            }
        }
        if let Some(parameter) = compiler::TrackParameter::parse(name).filter(|parameter| parameter.accepts(value)) {
            self.values.set(parameter, value);
        }
    }

    pub fn set_rack_parameter(&mut self, node: &str, parameter: &str, value: f64) {
        for voice in &mut self.voices {
            voice.set_rack_parameter(node, parameter, value);
        }
    }

    pub fn clear_parameter(&mut self, name: &str) {
        match name {
            "modWheel" => self.set_parameter(name, 0.0),
            "cutoff" => self.values.cutoff = None,
            "resonance" => self.values.resonance = None,
            _ => {}
        }
    }

    pub fn render(&mut self, frames: usize) -> Vec<f32> {
        let mut values = self.values;
        if self.mod_depth > 0.0 {
            values.cutoff = Some((values.cutoff.or(self.cutoff).unwrap_or(127.0)
                + self.mod_wheel * self.mod_depth).min(127.0));
        }
        (0..frames.min(4096)).map(|_| {
            let dry = self.voices.iter_mut().map(|voice| voice.next_sample_bent(values.bend)).sum();
            let signal = (self.filter.apply((dry, dry), values).0 * values.gain()) as f32;
            if let Some(effects) = &mut self.effects {
                if self.voices.iter().all(dsp::composite::CompositeVoice::is_finished) {
                    self.tail = self.tail.saturating_sub(1);
                }
                let (left, right) = effects.process(signal, signal);
                0.5 * (left + right)
            } else { signal }
        }).collect()
    }

    #[wasm_bindgen(getter)]
    pub fn finished(&self) -> bool {
        self.tail == 0 && self.voices.iter().all(dsp::composite::CompositeVoice::is_finished)
    }
}

// ── Real-Time / GameWalker Integration ────────────────────────

use std::collections::HashMap;

/// Real-time rendering session. Supports single or multiple songs; call `playSong` to switch.
/// State is passed via `set_state` before each block for state-driven song switching.
#[wasm_bindgen]
pub struct RealtimeSession {
    engine: dsp::engine::AudioEngine,
    songs: HashMap<String, compiler::EventList>,
    active_ctx: Option<dsp::engine::RealtimeContext>,
    active_song_id: Option<String>,
    state: dsp::engine::StateSnapshot,
    /// Last value seen for playSongIfChanged (avoids restart on same song).
    prev_state_value: Option<String>,
    /// When rules from .sw (evaluated before each block).
    when_rules: Vec<compiler::WhenRule>,
    /// Previous state values per key (for StateKeyNePrev).
    prev_state_per_key: HashMap<String, String>,
}

#[wasm_bindgen]
impl RealtimeSession {
    /// Create a session. Pass non-empty `source` to load an initial song (id "default").
    /// Pass empty `source` for multi-song: use `loadSong` then `playSong`.
    #[wasm_bindgen(constructor)]
    pub fn new(source: &str, sample_rate: u32, presets_json: &str) -> Result<RealtimeSession, JsValue> {
        let mut engine = dsp::engine::AudioEngine::new(sample_rate as f64);
        if !presets_json.is_empty() && presets_json != "[]" {
            let presets: Vec<WasmLoadedPreset> = serde_json::from_str(presets_json)
                .map_err(|e| JsValue::from_str(&format!("Invalid presets JSON: {e}")))?;
            for preset in &presets {
                let registered = build_preset(preset);
                match registered {
                    dsp::engine::RegisteredPreset::Sampler(s) =>
                        engine.register_preset(preset.name.clone(), s),
                    dsp::engine::RegisteredPreset::Composite(c) =>
                        engine.register_composite(preset.name.clone(), c),
                }
            }
        }

        let mut songs = HashMap::new();
        let mut active_ctx = None;
        let mut active_song_id = None;
        let mut when_rules = Vec::new();

        if !source.is_empty() {
            let program = parse(source).map_err(|e| JsValue::from_str(&format!("{e}")))?;
            let event_list = compiler::compile(&program).map_err(|e| JsValue::from_str(&e))?;
            when_rules.extend(event_list.when_rules.clone());
            let ctx = engine.create_realtime_context(&event_list);
            songs.insert("default".to_string(), event_list);
            active_ctx = Some(ctx);
            active_song_id = Some("default".to_string());
        }

        Ok(RealtimeSession {
            engine,
            songs,
            active_ctx,
            active_song_id,
            state: dsp::engine::StateSnapshot::default(),
            prev_state_value: None,
            when_rules,
            prev_state_per_key: HashMap::new(),
        })
    }

    /// Load a song from `.sw` source. Id is used by `playSong`. Presets already registered in constructor.
    #[wasm_bindgen(js_name = loadSong)]
    pub fn load_song(&mut self, id: &str, source: &str) -> Result<(), JsValue> {
        let program = parse(source).map_err(|e| JsValue::from_str(&format!("{e}")))?;
        let event_list = compiler::compile(&program).map_err(|e| JsValue::from_str(&e))?;
        self.when_rules.extend(event_list.when_rules.clone());
        self.songs.insert(id.to_string(), event_list);
        Ok(())
    }

    /// Switch to playing song `id`. Resets to start. No-op if id not loaded.
    #[wasm_bindgen(js_name = playSong)]
    pub fn play_song(&mut self, id: &str) -> Result<(), JsValue> {
        if let Some(event_list) = self.songs.get(id) {
            let ctx = self.engine.create_realtime_context(event_list);
            self.active_ctx = Some(ctx);
            self.active_song_id = Some(id.to_string());
            self.prev_state_value = Some(id.to_string());
        }
        Ok(())
    }

    /// If state[key] changed, switch to song id = state[key] (as string). No restart on same value.
    /// Call after setState, before processBlock. Id must be loaded via loadSong.
    #[wasm_bindgen(js_name = playSongIfChanged)]
    pub fn play_song_if_changed(&mut self, state_key: &str) -> Result<(), JsValue> {
        let current = self
            .state
            .get_number(state_key)
            .map(|n| n.to_string())
            .or_else(|| self.state.get_string(state_key).map(|s| s.to_string()));
        if let Some(ref id) = current {
            if self.prev_state_value.as_deref() != Some(id.as_str()) {
                self.play_song(id)?;
            }
        }
        Ok(())
    }

    /// Set external state before the next process_block. JSON: `{"song_id": 3, "level": "world"}`.
    #[wasm_bindgen(js_name = setState)]
    pub fn set_state(&mut self, state_json: &str) -> Result<(), JsValue> {
        self.state = dsp::engine::StateSnapshot::from_json(state_json)
            .map_err(|e| JsValue::from_str(&format!("Invalid state JSON: {e}")))?;
        Ok(())
    }

    /// Render one block of mono f32 samples. Returns silence if no song active.
    #[wasm_bindgen(js_name = processBlock)]
    pub fn process_block(&mut self, block_size: usize) -> Vec<f32> {
        // Evaluate when rules before rendering (song-driven switching).
        self.evaluate_when_rules();

        if let Some(ref mut ctx) = self.active_ctx {
            let block = self.engine.process_block(ctx, block_size, Some(&self.state));
            block.iter().map(|&s| s as f32).collect()
        } else {
            vec![0.0_f32; block_size]
        }
    }

    fn evaluate_when_rules(&mut self) {
        use compiler::WhenAction;
        let rules = self.when_rules.clone();
        for rule in rules {
            if self.when_condition_matches(&rule.condition) {
                match &rule.action {
                    WhenAction::Continue => {}
                    WhenAction::PlaySong(v) => {
                        if let Some(id) = self.resolve_when_value(v) {
                            let _ = self.play_song(&id);
                        }
                    }
                }
                return; // First match wins.
            }
        }
    }

    fn when_condition_matches(&mut self, c: &compiler::WhenCondition) -> bool {
        match c {
            compiler::WhenCondition::StateKeyEq { key, value } => {
                let current = self.state_value_to_string(key);
                let expected = self.resolve_when_value(value);
                match (current, expected) {
                    (Some(cur), Some(exp)) => cur == exp,
                    _ => false,
                }
            }
            compiler::WhenCondition::StateKeyNePrev { key } => {
                let current = self.state_value_to_string(key);
                let prev = self.prev_state_per_key.get(key).map(String::as_str);
                let changed = match (&current, prev) {
                    (Some(cur), Some(p)) => cur != p,
                    (Some(_), None) => true,
                    (None, _) => false,
                };
                if let Some(ref cur) = current {
                    self.prev_state_per_key.insert(key.clone(), cur.clone());
                }
                changed
            }
            compiler::WhenCondition::StateKeyIn { key, values } => {
                let current = self.state_value_to_string(key);
                if let Some(ref cur) = current {
                    for v in values {
                        if let Some(s) = self.resolve_when_value(v) {
                            if cur == &s {
                                return true;
                            }
                        }
                    }
                }
                false
            }
        }
    }

    fn state_value_to_string(&self, key: &str) -> Option<String> {
        self.state
            .get_number(key)
            .map(|n| n.to_string())
            .or_else(|| self.state.get_string(key).map(|s| s.to_string()))
    }

    fn resolve_when_value(&self, v: &compiler::WhenValue) -> Option<String> {
        match v {
            compiler::WhenValue::Number(n) => Some(n.to_string()),
            compiler::WhenValue::String(s) => Some(s.clone()),
            compiler::WhenValue::StateKey(key) => self.state_value_to_string(key),
        }
    }

    /// True if active song has reached the end (or no song active).
    #[wasm_bindgen(js_name = isFinished)]
    pub fn is_finished(&self) -> bool {
        self.active_ctx
            .as_ref()
            .map(|c| c.is_finished())
            .unwrap_or(true)
    }

    /// Output length of active song in samples, or 0 if none.
    #[wasm_bindgen(js_name = outputLength)]
    pub fn output_length(&self) -> usize {
        self.active_ctx
            .as_ref()
            .map(|c| c.output_length())
            .unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_render_single_note_produces_audio() {
        // Build the same minimal EventList that render_single_note does,
        // but call the engine directly (no WASM).
        let instrument = compiler::InstrumentConfig::default(); // triangle
        let event_list = compiler::EventList {
            events: vec![
                compiler::Event {
                    time: 0.0,
                    kind: compiler::EventKind::SetProperty {
                        target: "song.beatsPerMinute".to_string(),
                        value: "120".to_string(),
                    },
                    track_name: None,
                },
                compiler::Event {
                    time: 0.0,
                    kind: compiler::EventKind::Note {
                        pitch: "A4".to_string(),
                        velocity: 100.0,
                        gate: 1.0,
                        instrument,
                        source_start: 0,
                        source_end: 0,
                        state: None,
                    },
                    track_name: None,
                },
            ],
            total_beats: 1.0,
            end_mode: compiler::EndMode::Release,
            when_rules: vec![],
        };

        let engine = dsp::engine::AudioEngine::new(44100.0);
        let samples = engine.render(&event_list);

        // Should produce non-silent output.
        assert!(!samples.is_empty());
        assert!(samples.iter().any(|&s| s.abs() > 0.001));

        // Should be capped reasonably (1 beat at 120 BPM = 0.5s + release).
        let max_samples = (4.0 * 44100.0) as usize;
        assert!(samples.len() <= max_samples);
    }
}


#[wasm_bindgen]
pub fn inspect_song_metadata(bytes: &[u8]) -> Result<String, JsValue> {
    let inspection = metadata::inspect_file(std::io::Cursor::new(bytes))
        .map_err(|e| JsValue::from_str(&e))?;
    serde_json::to_string(&inspection).map_err(|e| JsValue::from_str(&e.to_string()))
}

#[wasm_bindgen]
pub fn package_display_timeline(bytes: &[u8]) -> Result<String, JsValue> {
    let package = package::SongPackage::from_bytes(bytes).map_err(|e| JsValue::from_str(&e))?;
    let timeline = metadata::timeline(package.score()).map_err(|e| JsValue::from_str(&e))?;
    serde_json::to_string(&timeline).map_err(|e| JsValue::from_str(&e.to_string()))
}
