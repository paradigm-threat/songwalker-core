//! Versioned playback packages for finite SongWalker scores.

use serde::{Deserialize, Serialize};
use std::io::Read;

use crate::{
    ast::{Statement, TrackStatement},
    compiler::{self, EventKind, EventList},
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
    score: EventList,
}

impl SongPackage {
    /// Compile a self-contained score. Runtime control flow needs a separate playback plan.
    pub fn compile(source: &str) -> Result<Self, String> {
        let program = crate::parse(source).map_err(|error| error.to_string())?;
        for statement in &program.statements {
            if let Statement::TrackDef { body, .. } = statement {
                if body
                    .iter()
                    .any(|statement| matches!(statement, TrackStatement::ForLoop { .. }))
                {
                    return Err("Track loops need a runtime playback plan".into());
                }
            }
        }
        let score = compiler::compile_strict(&program)?;
        let package = Self {
            format: FORMAT.into(),
            presets: preset_names(&score),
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
        let mut bpm = 120.0;
        let mut end_beat = self.score.total_beats;
        let mut longest_release: f64 = 0.3;
        if !end_beat.is_finite() || end_beat < 0.0 {
            return Err("Invalid score length".into());
        }
        let mut previous = 0.0;
        for event in &self.score.events {
            if !event.time.is_finite() || event.time < previous {
                return Err("Score events must be ordered by nonnegative beat position".into());
            }
            previous = event.time;
            match &event.kind {
                EventKind::SetProperty { target, value } if target == "track.beatsPerMinute" => {
                    bpm = positive_number(value, "tempo")?;
                }
                EventKind::SetProperty { target, value } if target == "track.tuningPitch" => {
                    positive_number(value, "tuning pitch")?;
                }
                EventKind::Note {
                    pitch,
                    velocity,
                    gate,
                    instrument,
                    ..
                } => {
                    if !note_to_midi(pitch).is_some_and(|note| (0..=127).contains(&note))
                        || !(0.0..=127.0).contains(velocity)
                        || !gate.is_finite()
                        || *gate < 0.0
                    {
                        return Err("Invalid packaged note".into());
                    }
                    end_beat = end_beat.max(event.time + gate);
                    if let Some(release) = instrument.release {
                        if !release.is_finite() || release < 0.0 {
                            return Err("Invalid packaged note release".into());
                        }
                        longest_release = longest_release.max(release);
                    }
                }
                _ => {}
            }
        }
        if end_beat * 60.0 / bpm + longest_release + 0.5 > MAX_DURATION_SECONDS {
            return Err("Finite song package exceeds the render duration limit".into());
        }
        if self.presets != preset_names(&self.score) {
            return Err("Preset manifest does not match the score".into());
        }
        Ok(())
    }
}

fn positive_number(value: &str, name: &str) -> Result<f64, String> {
    value
        .parse::<f64>()
        .ok()
        .filter(|number| number.is_finite() && *number > 0.0)
        .ok_or_else(|| format!("Invalid score {name}"))
}

fn preset_names(score: &EventList) -> Vec<String> {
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
