//! Versioned playback packages for finite SongWalker scores.

use serde::{Deserialize, Serialize};
use std::{collections::HashSet, io::Read};

use crate::{
    compiler::{self, EventKind, EventList, InstrumentConfig, MAX_SCORE_EVENTS},
    dsp::engine::note_to_midi,
};

pub const FORMAT: &str = "songwalker/score-v1";
const FORMAT_WITH_VOICE: &str = "songwalker/score-v2";
const FORMAT_WITH_METADATA: &str = "songwalker/score-v4";
const FORMAT_WITH_ROUTING: &str = "songwalker/score-v3";

fn format_for(score: &EventList) -> &'static str {
    if score.events.iter().any(|event| match &event.kind {
        EventKind::Note { instrument, .. } => instrument.composite.is_some()
            || instrument.precursor_ms.is_some() || instrument.lookahead_seconds.is_some(),
        EventKind::SetProperty { target, .. } => crate::metadata::is_property(target),
        _ => false,
    }) {
        return FORMAT_WITH_METADATA;
    }
    if score.events.iter().any(|event| matches!(event.kind,
        EventKind::SignalBus { .. } | EventKind::EffectReturn { .. })) {
        return FORMAT_WITH_ROUTING;
    }
    if score.events.iter().any(|event| matches!(&event.kind,
        EventKind::Note { instrument, .. } if instrument.voice_cue.is_some() || instrument.chip.is_some())) {
        FORMAT_WITH_VOICE
    } else {
        FORMAT
    }
}
const MAX_PACKAGE_BYTES: usize = 8 * 1024 * 1024;
const MAX_DURATION_SECONDS: f64 = 60.0 * 60.0;

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SongPackage {
    format: String,
    presets: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    libraries: Vec<crate::libraries::SampleLibrary>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    kit_bindings: Vec<crate::compiler::KitBinding>,
    score: EventList,
}

impl SongPackage {
    /// Compile a self-contained score. Runtime control flow needs a separate playback plan.
    pub fn compile(source: &str) -> Result<Self, String> {
        let program = crate::parse(source).map_err(|error| error.to_string())?;
        let compiled = compiler::compile_for_package(&program)?;
        Self::from_compiled(compiled.score, compiled.libraries, compiled.kit_bindings)
    }

    pub(crate) fn from_compiled(
        score: EventList,
        libraries: Vec<crate::libraries::SampleLibrary>,
        kit_bindings: Vec<crate::compiler::KitBinding>,
    ) -> Result<Self, String> {
        let package = Self {
            format: format_for(&score).into(),
            presets: preset_names(&score),
            libraries,
            kit_bindings,
            score,
        };
        package.validate()?;
        Ok(package)
    }

    pub fn read(reader: impl Read) -> Result<Self, String> {
        let mut bytes = Vec::new();
        reader
            .take(MAX_PACKAGE_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|error| error.to_string())?;
        Self::from_bytes(&bytes)
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() > MAX_PACKAGE_BYTES {
            return Err("Song package exceeds the size limit".into());
        }
        let package: Self = serde_json::from_slice(bytes).map_err(|error| error.to_string())?;
        package.validate()?;
        Ok(package)
    }

    pub fn to_bytes(&self) -> Result<Vec<u8>, String> {
        let encoded = serde_json::to_vec(self).map_err(|error| error.to_string())?;
        if encoded.len() > MAX_PACKAGE_BYTES {
            return Err("Song package exceeds the size limit".into());
        }
        Ok(encoded)
    }

    pub fn score(&self) -> &EventList {
        &self.score
    }

    pub fn libraries(&self) -> &[crate::libraries::SampleLibrary] {
        &self.libraries
    }

    pub(crate) fn kit_bindings(&self) -> &[crate::compiler::KitBinding] {
        &self.kit_bindings
    }

    pub fn required_presets(&self) -> &[String] {
        &self.presets
    }

    fn validate(&self) -> Result<(), String> {
        if self.format != format_for(&self.score) {
            return Err(format!(
                "Unsupported Songwalker package format: {}",
                self.format
            ));
        }
        crate::libraries::validate(&self.libraries)?;
        validate_score(&self.score)?;
        if self.presets != preset_names(&self.score) {
            return Err("Preset manifest does not match the score".into());
        }
        if self.kit_bindings.iter().any(|binding| binding.midi > 127
            || binding.voice_id.is_empty() || binding.voice_id.len() > 96 || !self.presets.contains(&binding.preset)) {
            return Err("Invalid kit voice binding in the score package".into());
        }
        Ok(())
    }
}

/// The clock shared by finite synthesis, the editor playhead, and cue export.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct ScoreTiming {
    pub bpm: f64,
    pub tuning_hz: f64,
}

impl ScoreTiming {
    pub fn seconds_at(self, beat: f64) -> f64 {
        beat * 60.0 / self.bpm
    }
}

pub(crate) fn mastering_bounds(property: &str) -> Option<(f64, f64)> {
    Some(match property {
        "song.masterThreshold" => (-60.0, 0.0),
        "song.masterRatio" => (1.0, 20.0),
        "song.masterKnee" => (0.0, 24.0),
        "song.masterAttack" => (0.0001, 1.0),
        "song.masterRelease" => (0.001, 5.0),
        "song.masterMakeup" => (-24.0, 24.0),
        "song.masterGainDb" => (-36.0, 24.0),
        "song.peakCeilingDbtp" => (-12.0, -0.1),
        _ => return None,
    })
}

pub fn score_timing(score: &EventList) -> Result<ScoreTiming, String> {
    score_timing_with_defaults(score, 120.0, 440.0)
}

pub(crate) fn score_timing_with_defaults(
    score: &EventList,
    default_bpm: f64,
    default_tuning: f64,
) -> Result<ScoreTiming, String> {
    let mut bpm = None;
    let mut tuning = None;
    let mut room_mix = None;
    let mut delay_mix = None;
    let mut delay_beats = None;
    let mut delay_feedback = None;
    let mut chorus_mix = None;
    let mut compressor_threshold = None;
    let mut mastering = std::collections::HashMap::new();
    for event in &score.events {
        let EventKind::SetProperty { target, value } = &event.kind else {
            continue;
        };
        if let Some((low, high)) = mastering_bounds(target) {
            let number = value.parse::<f64>().ok()
                .filter(|number| (low..=high).contains(number))
                .ok_or_else(|| format!("{target} must be in {low}..={high}"))?;
            if event.time != 0.0 || mastering.insert(target, number).is_some_and(|previous| previous != number) {
                return Err(format!("A finite score needs one {target} value at beat zero"));
            }
            continue;
        }
        let (slot, low, high) = match target.as_str() {
            "song.beatsPerMinute" => (&mut bpm, 6.0, 600.0),
            "song.tuningPitch" => (&mut tuning, 100.0, 1_000.0),
            "song.roomMix" => (&mut room_mix, 0.0, 1.0),
            "song.delayMix" => (&mut delay_mix, 0.0, 1.0),
            "song.delayBeats" => (&mut delay_beats, 0.03125, 4.0),
            "song.delayFeedback" => (&mut delay_feedback, 0.0, 0.85),
            "song.chorusMix" => (&mut chorus_mix, 0.0, 1.0),
            "song.compressorThreshold" => (&mut compressor_threshold, -60.0, 0.0),
            _ => continue,
        };
        let number = value
            .parse::<f64>()
            .ok()
            .filter(|n| (low..=high).contains(n))
            .ok_or_else(|| format!("{target} must be in {low}..={high}"))?;
        if event.time != 0.0 || slot.is_some_and(|previous| previous != number) {
            return Err(format!(
                "A finite score needs one {target} value at beat zero"
            ));
        }
        *slot = Some(number);
    }
    let bpm = bpm.unwrap_or(default_bpm);
    if delay_beats.is_some_and(|beats| beats * 60.0 / bpm > 2.0) {
        return Err("Song delay must be at most two seconds at the selected tempo".into());
    }
    Ok(ScoreTiming {
        bpm,
        tuning_hz: tuning.unwrap_or(default_tuning),
    })
}

pub(crate) fn valid_bus_name(name: &str) -> bool {
    (1..=32).contains(&name.len())
        && name.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

pub(crate) fn valid_effect_list(effects: &[compiler::Effect]) -> bool {
    effects.len() <= compiler::MAX_EFFECTS_PER_ROUTE && effects.iter().all(|effect| match *effect {
        compiler::Effect::Compressor(settings) => settings.valid(),
        compiler::Effect::Sidechain { ref bus, settings } => valid_bus_name(bus) && settings.valid(),
        compiler::Effect::Delay { seconds, feedback, mix } =>
            (0.001..=2.0).contains(&seconds) && (0.0..=0.85).contains(&feedback) && (0.0..=1.0).contains(&mix),
        compiler::Effect::Reverb { room_size, damping, mix } =>
            [room_size, damping, mix].iter().all(|value| (0.0..=1.0).contains(value)),
    })
}

pub(crate) const MAX_ADDITIVE_PARTIALS: usize = 16;

pub fn validate_instrument(instrument: &InstrumentConfig) -> Result<(), String> {
    validate_instrument_tree(instrument, 0, &mut 0)
}

fn validate_instrument_tree(instrument: &InstrumentConfig, depth: usize, nodes: &mut usize) -> Result<(), String> {
    *nodes += 1;
    if depth > 4 || *nodes > 24 {
        return Err("Composite instrument nesting or node budget exceeded".into());
    }
    if let Some(composite) = &instrument.composite {
        if instrument.preset_ref.is_some() || instrument.voice.is_some() || instrument.chip.is_some()
            || !(1..=8).contains(&composite.children.len())
            || composite.routes.len() != composite.children.len()
            || composite.routes.iter().any(|route| !route.valid()) {
            return Err("Invalid inline composite instrument".into());
        }
        for child in &composite.children {
            if child.voice.is_some() || child.chip.is_some() || child.glide.is_some() {
                return Err("Composite children require an oscillator, sampler or composite preset".into());
            }
            validate_instrument_tree(child, depth + 1, nodes)?;
        }
    }
    if instrument.trigger_alias.as_ref().is_some_and(|alias| {
        alias.is_empty() || alias.len() > 48
            || !alias.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
    }) {
        return Err("Invalid named trigger".into());
    }

    if instrument.precursor_ms.is_some_and(|n| !(0.0..=100.0).contains(&n))
        || instrument.precursor_gain.is_some_and(|n| !(0.0..=0.25).contains(&n))
        || instrument.lookahead_seconds.is_some_and(|n| !(0.0..=5.0).contains(&n)) {
        return Err("Invalid instrument anticipation or track lookahead".into());
    }
    if let Some(settings) = instrument.voice {
        settings.validate()?;
        if instrument.preset_ref.is_some() { return Err("Voice cannot use a sampler preset".into()); }
        if let Some(cue) = &instrument.voice_cue {
            cue.validate()?;
            if instrument.voice_id.is_none() { return Err("Voice cue has no instrument identity".into()); }
        }
    } else if instrument.voice_cue.is_some() || instrument.voice_id.is_some() {
        return Err("Voice cue needs a Voice instrument".into());
    }
    if let Some(settings) = &instrument.chip {
        settings.validate()?;
        if instrument.preset_ref.is_some() || instrument.voice.is_some() {
            return Err("Chip cannot use a sampler preset or Voice".into());
        }
        return Ok(());
    } else if instrument.chip_id.is_some() {
        return Err("Chip identity needs a Chip instrument".into());
    }
    if !matches!(
        instrument.waveform.as_str(),
        "sine" | "triangle" | "square" | "saw" | "sawtooth" | "additive" | "silence"
    ) {
        return Err(format!("Unknown waveform '{}'", instrument.waveform));
    }
    if instrument.waveform == "additive" {
        if !instrument.partials.as_ref().is_some_and(|gains| {
            (1..=MAX_ADDITIVE_PARTIALS).contains(&gains.len())
                && gains.iter().all(|gain| (0.0..=1.0).contains(gain))
        }) {
            return Err("Additive needs 1 to 16 partial gains between 0 and 1".into());
        }
    } else if instrument.partials.is_some() || instrument.brightness.is_some() {
        return Err("Partials and brightness require an additive oscillator".into());
    }
    for (name, envelope, max_depth) in [
        ("cutoff", instrument.cutoff_envelope, 1.0),
        ("pitch", instrument.pitch_envelope, 4800.0),
    ] {
        if envelope.is_some_and(|env| {
            [env.attack, env.decay, env.release].iter().any(|n| !(0.0..=120.0).contains(n))
                || !(0.0..=1.0).contains(&env.sustain)
                || !(-max_depth..=max_depth).contains(&env.depth)
        }) {
            return Err(format!("Invalid {name} envelope settings"));
        }
    }
    for (name, value, low, high) in [
        ("cutoff", instrument.cutoff, 0.0, 127.0),
        ("resonance", instrument.resonance, 0.0, 127.0),
        ("glide", instrument.glide, 0.0, 2.0),
        ("modWheelCutoff", instrument.mod_wheel_cutoff, 0.0, 127.0),
        ("unisonDetune", instrument.unison_detune, 0.0, 50.0),
        ("attack", instrument.attack, 0.0, 120.0),
        ("decay", instrument.decay, 0.0, 120.0),
        ("release", instrument.release, 0.0, 120.0),
        ("sustain", instrument.sustain, 0.0, 1.0),
        ("gain", instrument.mixer, 0.0, 1.0),
        ("detune", instrument.detune, -1200.0, 1200.0),
        ("brightness", instrument.brightness, 0.0, 1.0),
        ("lowpass", instrument.lowpass, 20.0, 20_000.0),
        ("highpass", instrument.highpass, 20.0, 20_000.0),
        ("tremoloRate", instrument.tremolo_rate, 0.01, 20.0),
        ("tremoloDepth", instrument.tremolo_depth, 0.0, 1.0),
        ("vibratoDepth", instrument.vibrato_depth, 0.0, 100.0),
        ("filterMotion", instrument.filter_motion, 0.0, 2.0),
    ] {
        if value.is_some_and(|value| !(low..=high).contains(&value)) {
            return Err(format!("Oscillator {name} must be in {low}..={high}"));
        }
    }
    if instrument.filter_motion.is_some_and(|depth| depth > 0.0) && instrument.lowpass.is_none() {
        return Err("Oscillator filterMotion requires a lowpass cutoff".into());
    }
    Ok(())
}

pub(crate) fn song_value_bounds(property: &str) -> Option<(f64, f64)> {
    match property {
        "song.beatsPerMinute" => Some((6.0, 600.0)),
        "song.tuningPitch" => Some((100.0, 1000.0)),
        "song.gain" | "song.roomMix" | "song.delayMix" | "song.chorusMix" => Some((0.0, 1.0)),
        "song.delayBeats" => Some((0.03125, 4.0)),
        "song.delayFeedback" => Some((0.0, 0.85)),
        "song.compressorThreshold" => Some((-60.0, 0.0)),
        _ => None,
    }
}

pub(crate) fn validate_score(score: &EventList) -> Result<(), String> {
    if score.events.len() > MAX_SCORE_EVENTS {
        return Err("Songwalker event count exceeds the finite score budget".into());
    }
    let timing = score_timing(score)?;
    let mut end_beat = score.total_beats;
    if !end_beat.is_finite() || end_beat < 0.0 {
        return Err("Invalid score length".into());
    }
    let mut previous = 0.0;
    let mut last_release = 0.0f64;
    let mut vocal_text = 0;
    let mut routes = HashSet::new();
    let buses: HashSet<_> = score.events.iter().filter_map(|event| match &event.kind {
        EventKind::SignalBus { name } => Some(name.as_str()),
        _ => None,
    }).collect();
    if buses.len() > 32 || buses.iter().any(|name| !valid_bus_name(name)) {
        return Err("Invalid signal bus or too many buses".into());
    }
    let mut declared_buses = HashSet::new();
    let mut returns = 0;
    let check_chain = |effects: &[compiler::Effect]| {
        !effects.is_empty() && valid_effect_list(effects) && effects.iter().all(|effect| match effect {
            compiler::Effect::Sidechain { bus, .. } => buses.contains(bus.as_str()),
            _ => true,
        })
    };
    let mut automation_routes = HashSet::new();
    let mut automation_points = 0;
    let mut route_buffer_seconds = 0.0;
    let mut song_bpm = timing.bpm;
    let mut song_delay_beats = None;
    for event in &score.events {
        if !event.time.is_finite() || event.time < previous {
            return Err("Score events must be ordered by nonnegative beat position".into());
        }
        previous = event.time;
        end_beat = end_beat.max(event.time);
        match &event.kind {
            EventKind::Note {
                pitch,
                velocity,
                gate,
                instrument,
                state,
                ..
            } => {
                if !note_to_midi(pitch).is_some_and(|note| (0..=127).contains(&note)) {
                    return Err(format!("Invalid note pitch '{pitch}'"));
                }
                if !(0.0..=127.0).contains(velocity) || !gate.is_finite() || *gate < 0.0 {
                    return Err("Invalid note velocity or gate".into());
                }
                validate_instrument(instrument)?;
                if state.as_ref().is_some_and(|state| !(100.0..=1000.0).contains(&state.tuning_pitch)
                    || !(6.0..=600.0).contains(&state.beats_per_minute) || !(0.0..=1.0).contains(&state.gain)
                    || state.effect_route.is_some_and(|id| !routes.contains(&id))
                    || state.send.as_ref().is_some_and(|name| !buses.contains(name.as_str()))
                    || state.automation_route.is_some_and(|id| !automation_routes.contains(&id)))
                {
                    return Err("Invalid isolated note state or effect route".into());
                }
                let mut release =
                    timing.seconds_at(event.time + gate) + instrument.release.unwrap_or(0.3);
                if let Some(cue) = &instrument.voice_cue {
                    vocal_text += cue.text.len();
                    if vocal_text > crate::vocal::MAX_SCORE_TEXT {
                        return Err("Song exceeds the voice text budget".into());
                    }
                    if !cue.pitched {
                        release = release.max(timing.seconds_at(event.time) + 0.35 * cue.text.len() as f64);
                    }
                } else if instrument.voice.is_some() {
                    return Err("A Voice note needs quoted text".into());
                }
                last_release = last_release.max(release);
            }
            EventKind::TrackStart { track_name, .. } => {
                return Err(format!("Unresolved track '{track_name}' in finite score"));
            }
            EventKind::EffectRoute { id, effects } => {
                route_buffer_seconds += effects.iter().map(compiler::Effect::buffer_seconds).sum::<f64>();
                if !routes.insert(*id) || routes.len() > compiler::MAX_EFFECT_ROUTES
                    || route_buffer_seconds > compiler::MAX_ROUTE_BUFFER_SECONDS
                    || !check_chain(effects)
                {
                    return Err("Invalid ordered effect route or unknown sidechain bus".into());
                }
            }
            EventKind::SignalBus { name } => {
                if !declared_buses.insert(name) { return Err(format!("Duplicate signal bus '{name}'")); }
            }
            EventKind::EffectReturn { bus, gain, effects } => {
                returns += 1;
                route_buffer_seconds += effects.iter().map(compiler::Effect::buffer_seconds).sum::<f64>();
                if event.time != 0.0 || !buses.contains(bus.as_str()) || !check_chain(effects)
                    || !(0.0..=1.0).contains(gain) || returns > 16
                    || route_buffer_seconds > compiler::MAX_ROUTE_BUFFER_SECONDS {
                    return Err("Invalid effect return or unknown input bus".into());
                }
            }
            EventKind::TrackAutomation { id, curves } => {
                let mut parameters = HashSet::new();
                automation_points += curves.iter().map(|curve| curve.points.len()).sum::<usize>();
                if !automation_routes.insert(*id) || curves.is_empty() || curves.len() > 5
                    || automation_points > 131_072
                    || curves.iter().any(|curve| !parameters.insert(curve.parameter) || !curve.valid())
                {
                    return Err("Invalid track automation or exceeded point budget".into());
                }
            }
            EventKind::SongWrite { property, value } => {
                if !property.starts_with("song.") || !value.is_finite() || mastering_bounds(property).is_some()
                    || song_value_bounds(property).is_some_and(|(min, max)| !(min..=max).contains(value))
                {
                    return Err("Invalid scheduled song property".into());
                }
                match property.as_str() {
                    "song.beatsPerMinute" => song_bpm = *value,
                    "song.delayBeats" => song_delay_beats = Some(*value),
                    _ => {}
                }
                if song_delay_beats.is_some_and(|beats| beats * 60.0 / song_bpm > 2.0) {
                    return Err("Song delay must be at most two seconds at the selected tempo".into());
                }
            }
            EventKind::SetProperty { target, value }
                if crate::metadata::is_property(target) =>
            {
                crate::metadata::validate_property(target, value).unwrap()?;
            }
            EventKind::SetProperty { target, .. }
                if mastering_bounds(target).is_none() && !matches!(
                    target.as_str(),
                    "song.beatsPerMinute" | "song.tuningPitch" | "track.instrument" | "song.roomMix"
                        | "song.delayMix" | "song.delayBeats" | "song.delayFeedback" | "song.chorusMix" | "song.compressorThreshold"
                ) =>
            {
                return Err(format!("Unsupported property '{target}' in finite score"));
            }
            _ => {}
        }
    }
    if timing.seconds_at(end_beat).max(last_release) + 0.5 > MAX_DURATION_SECONDS {
        return Err("Finite song package exceeds the render duration limit".into());
    }
    Ok(())
}

pub(crate) fn preset_names(score: &EventList) -> Vec<String> {
    let mut names = compiler::extract_preset_refs(score);
    for event in &score.events {
        if let EventKind::Note { instrument, .. } = &event.kind {
            instrument.preset_dependencies(&mut names);
        }
    }
    names.sort();
    names.dedup();
    names
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::engine::AudioEngine;

    const SCORE: &str = r#"
const tone = Oscillator({type: 'sine'});
playTone(tone);
track playTone(instrument) {
    track.instrument = instrument;
    A4
}
"#;

    #[test]
    fn package_round_trip_plays_without_source() {
        let package = SongPackage::compile(SCORE).unwrap();
        let bytes = package.to_bytes().unwrap();
        let loaded = SongPackage::from_bytes(&bytes).unwrap();
        let engine = AudioEngine::new(8_000.0);
        let direct = compiler::compile_strict(&crate::parse(SCORE).unwrap()).unwrap();
        let rendered = engine.render(loaded.score());
        assert_eq!(rendered, engine.render(&direct));
        assert!(rendered.iter().any(|value| value.abs() > 0.01));
        assert!(loaded.required_presets().is_empty());
    }

    #[test]
    fn source_solo_skips_other_assets_and_keeps_call_timing() {
        let source = r#"
            const audible = Oscillator({type:"sine"});
            const alias = audible;
            const pad = loadPreset("Library/Missing");
            const ghost = Muted(loadPreset("Library/Disabled"));
            song.solo = [alias, ghost];
            tune(audible); backing(); mutedPart();
            track tune(sound) { track.instrument = sound; A3@1 1 }
            track backing() { track.instrument = pad; C4@3 3; song.gain = 0.5; }
            track mutedPart() { track.instrument = ghost; E4@1 1 }
        "#;
        let package = SongPackage::compile(source).unwrap();
        assert!(package.required_presets().is_empty());
        assert_eq!(package.score().total_beats, 3.0);
        assert!(package.score().events.iter().any(|event| event.time == 3.0
            && matches!(event.kind, EventKind::SongWrite { .. })));
        let notes: Vec<_> = package.score().events.iter().filter_map(|event| match &event.kind {
            EventKind::Note { instrument, .. } => Some(instrument.waveform.as_str()),
            _ => None,
        }).collect();
        assert_eq!(notes, ["sine", "silence", "silence"]);
        let cleared = SongPackage::compile(&source.replace("[alias, ghost]", "[]")).unwrap();
        assert_eq!(cleared.required_presets(), ["Library/Missing"]);
    }

    #[test]
    fn muted_binding_keeps_timing_and_skips_audio_assets() {
        let source = r#"
const hidden = Muted(loadPreset("Library/Missing"));
const alias = hidden;
const chip = Muted(Chip({file: "missing.spc"}));
play(alias);
play(chip);
track play(inst) {
    track.instrument = inst;
    A4@1 2
}
"#;
        let package = SongPackage::compile(source).unwrap();
        assert!(package.required_presets().is_empty());
        assert_eq!(package.score().total_beats, 2.0);
        let mut engine = AudioEngine::new(8_000.0);
        engine.prepare_chips(package.score()).unwrap();
        let audio = engine.render(package.score());
        assert!(!audio.is_empty() && audio.iter().all(|sample| *sample == 0.0));

        let shared = "const audible = loadPreset(\"Library/Missing\");\nplay(audible);\n";
        let shared = SongPackage::compile(&format!("{shared}{source}")).unwrap();
        assert_eq!(shared.required_presets(), &["Library/Missing"]);
    }

    #[test]
    fn rejects_unrecognized_format_and_missing_preset_manifest() {
        let package = SongPackage::compile(SCORE).unwrap();
        let mut json = serde_json::to_value(package).unwrap();
        json["format"] = "songwalker/future".into();
        assert!(SongPackage::from_bytes(&serde_json::to_vec(&json).unwrap()).is_err());

        json["format"] = FORMAT.into();
        json["presets"] = serde_json::json!(["unexpected"]);
        assert!(SongPackage::from_bytes(&serde_json::to_vec(&json).unwrap()).is_err());
    }

    #[test]
    fn rejects_invalid_note_without_panicking() {
        let package = SongPackage::compile(SCORE).unwrap();
        let mut json = serde_json::to_value(package).unwrap();
        let events = json["score"]["events"].as_array_mut().unwrap();
        let note = events
            .iter_mut()
            .find_map(|event| event["kind"].get_mut("Note"))
            .unwrap();
        note["pitch"] = "A2147483647".into();
        assert!(SongPackage::from_bytes(&serde_json::to_vec(&json).unwrap()).is_err());
    }
}
