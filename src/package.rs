//! Versioned playback packages for finite SongWalker scores.

use serde::{Deserialize, Serialize};
use std::{collections::HashSet, io::Read};

use crate::{
    compiler::{self, EventKind, EventList, InstrumentConfig, MAX_SCORE_EVENTS},
    dsp::engine::note_to_midi,
};

pub const FORMAT: &str = "songwalker/score-v1";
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
            format: FORMAT.into(),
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
        if self.format != FORMAT {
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
    for event in &score.events {
        let EventKind::SetProperty { target, value } = &event.kind else {
            continue;
        };
        let (slot, low, high) = match target.as_str() {
            "track.beatsPerMinute" => (&mut bpm, 6.0, 600.0),
            "track.tuningPitch" => (&mut tuning, 100.0, 1_000.0),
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

pub(crate) const MAX_ADDITIVE_PARTIALS: usize = 16;

pub(crate) fn validate_instrument(instrument: &InstrumentConfig) -> Result<(), String> {
    if !matches!(
        instrument.waveform.as_str(),
        "sine" | "triangle" | "square" | "saw" | "sawtooth" | "additive"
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
    for (name, value, low, high) in [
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
    let mut effect_tracks = HashSet::new();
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
                ..
            } => {
                if !note_to_midi(pitch).is_some_and(|note| (0..=127).contains(&note)) {
                    return Err(format!("Invalid note pitch '{pitch}'"));
                }
                if !(0.0..=127.0).contains(velocity) || !gate.is_finite() || *gate < 0.0 {
                    return Err("Invalid note velocity or gate".into());
                }
                validate_instrument(instrument)?;
                let release =
                    timing.seconds_at(event.time + gate) + instrument.release.unwrap_or(0.3);
                last_release = last_release.max(release);
            }
            EventKind::TrackEffects(effects) => {
                let track = event.track_name.as_deref().filter(|name| !name.is_empty())
                    .ok_or("Track effects require a track name")?;
                if event.time != 0.0 || !effect_tracks.insert(track) {
                    return Err(format!("Track '{track}' needs one set of effect settings at beat zero"));
                }
                if effect_tracks.len() > compiler::MAX_EFFECT_TRACKS {
                    return Err(format!("At most {} tracks may have effects", compiler::MAX_EFFECT_TRACKS));
                }
                for (name, value, low, high) in [
                    ("delayMix", effects.delay_mix, 0.0, 1.0),
                    ("delayBeats", effects.delay_beats, 0.03125, 4.0),
                    ("delayFeedback", effects.delay_feedback, 0.0, 0.85),
                    ("roomMix", effects.room_mix, 0.0, 1.0),
                ] {
                    if value.is_some_and(|value| !(low..=high).contains(&value)) {
                        return Err(format!("track.{name} must be in {low}..={high}"));
                    }
                }
                if effects.delay_beats.is_some_and(|beats| timing.seconds_at(beats) > 2.0) {
                    return Err(format!("Delay for track '{track}' must be at most two seconds at the selected tempo"));
                }
            }
            EventKind::TrackStart { track_name, .. } => {
                return Err(format!("Unresolved track '{track_name}' in finite score"));
            }
            EventKind::SetProperty { target, .. }
                if !matches!(
                    target.as_str(),
                    "track.beatsPerMinute" | "track.tuningPitch" | "track.instrument" | "song.roomMix"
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
    names.extend(score.events.iter().filter_map(|event| match &event.kind {
        EventKind::Note { instrument, .. } => instrument.preset_ref.clone(),
        _ => None,
    }));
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
