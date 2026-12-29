//! Shared field contract for built-in instrument editors (native and WASM).
use serde::Serialize;
use serde_json::{Map, Value, json};
use wasm_bindgen::prelude::*;

#[derive(Serialize)]
struct Field {
    id: &'static str,
    label: &'static str,
    control: &'static str,
    default: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    min: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max: Option<f64>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    choices: Vec<(&'static str, &'static str)>,
}

impl Field {
    fn new(id: &'static str, label: &'static str, control: &'static str, default: Value) -> Self {
        Self {
            id,
            label,
            control,
            default,
            min: None,
            max: None,
            choices: Vec::new(),
        }
    }

    fn number(id: &'static str, label: &'static str, default: f64, min: f64, max: f64) -> Self {
        Self {
            min: Some(min),
            max: Some(max),
            ..Self::new(id, label, "number", json!(default))
        }
    }

    fn select(
        id: &'static str,
        label: &'static str,
        choices: &[(&'static str, &'static str)],
    ) -> Self {
        Self {
            choices: choices.to_vec(),
            ..Self::new(id, label, "select", json!(choices[0].0))
        }
    }
}

fn fields(template: &str) -> Result<Vec<Field>, String> {
    let n = Field::number;
    let s = Field::select;
    let f = Field::new;
    let bounds = match template {
        "oscillator" => vec![
            s(
                "type",
                "Waveform",
                &[
                    ("triangle", "Triangle"),
                    ("sine", "Sine"),
                    ("square", "Square"),
                    ("sawtooth", "Sawtooth"),
                    ("additive", "Additive"),
                ],
            ),
            n("mixer", "Gain", 1.0, 0.0, 1.0),
            n("attack", "Attack (s)", 0.01, 0.0, 120.0),
            n("decay", "Decay (s)", 0.1, 0.0, 120.0),
            n("sustain", "Sustain", 0.7, 0.0, 1.0),
            n("release", "Release (s)", 0.3, 0.0, 120.0),
            n("detune", "Detune (cents)", 0.0, -1200.0, 1200.0),
            n("cutoff", "Tracker cutoff", 127.0, 0.0, 127.0),
            n("resonance", "Filter resonance", 0.0, 0.0, 127.0),
            n("lowpass", "Low-pass cutoff (Hz)", 20000.0, 20.0, 20000.0),
            n("highpass", "High-pass cutoff (Hz)", 20.0, 20.0, 20000.0),
            n("tremoloRate", "Tremolo rate (Hz)", 1.0, 0.01, 20.0),
            n("tremoloDepth", "Tremolo amount", 0.0, 0.0, 1.0),
            n("brightness", "Harmonic brightness", 1.0, 0.0, 1.0),
            f("partials", "Partial gains", "numbers", json!([])),
        ],
        "voice" => vec![
            s(
                "preset",
                "Starter voice",
                &[
                    ("soft", "Soft"),
                    ("bright", "Bright"),
                    ("robot", "Retro robot"),
                ],
            ),
            s(
                "overlap",
                "Overlap",
                &[
                    ("polyphonic", "Polyphonic"),
                    ("hold", "Bend held voice"),
                    ("retrigger", "Retrigger and bend"),
                ],
            ),
            s(
                "release",
                "Word ending",
                &[
                    ("natural", "Natural release"),
                    ("gate", "Fit inside the gate"),
                ],
            ),
            n("gain", "Voice gain", 0.7, 0.0, 1.0),
            n("formant_scale", "Formant scale", 1.0, 0.75, 1.35),
            n("breath", "Breath", 1.0, 0.0, 2.0),
        ],
        "chip" => vec![
            f("file", "Chip file", "text", json!("")),
            s(
                "mode",
                "Render mode",
                &[("song", "Song"), ("sample", "Sample")],
            ),
            Field {
                control: "integer",
                ..n("track", "Subsong", 1.0, 1.0, 256.0)
            },
            f("sample", "Sample", "asset", json!("")),
            f("mute", "Muted voices", "tags", json!([])),
            s(
                "overlap",
                "Overlap",
                &[("polyphonic", "Polyphonic"), ("retrigger", "Retrigger")],
            ),
            s(
                "release",
                "End of note",
                &[
                    ("natural", "Let playback finish"),
                    ("gate", "Stop at note end"),
                ],
            ),
        ],
        "kit" => vec![f("aliases", "Hit aliases", "aliases", json!({}))],
        "sampler" => vec![
            Field {
                control: "integer",
                ..n("low", "First MIDI note", 0.0, 0.0, 127.0)
            },
            Field {
                control: "integer",
                ..n("high", "Last MIDI note", 127.0, 0.0, 127.0)
            },
            Field {
                control: "integer",
                ..n("root", "Root MIDI note", 60.0, 0.0, 127.0)
            },
            n("cents", "Recorded offset (cents)", 0.0, -1200.0, 1200.0),
            f(
                "fixedPitch",
                "Keep original sample pitch",
                "checkbox",
                json!(false),
            ),
        ],
        _ => return Err("Unknown built-in instrument editor.".into()),
    };
    Ok(bounds)
}

pub fn editor_schema(template: &str) -> Result<Value, String> {
    let actions: &[&str] = match template {
        "chip" => &["inspect-chip"],
        "kit" => &["map-kit-samples"],
        "sampler" => &["import-sample", "copy-sampler"],
        _ => &[],
    };
    Ok(
        json!({ "version": 1, "template": template, "fields": fields(template)?, "actions": actions }),
    )
}

fn valid_aliases(value: &Value) -> bool {
    let Some(aliases) = value.as_object() else {
        return false;
    };
    aliases.len() <= 128
        && aliases.iter().all(|(alias, hit)| {
            !alias.is_empty()
                && alias.len() <= 64
                && alias.as_bytes()[0].is_ascii_alphabetic()
                && alias
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
                && hit
                    .get("note")
                    .and_then(Value::as_str)
                    .and_then(crate::dsp::engine::note_to_midi)
                    .is_some_and(|midi| (0..=127).contains(&midi))
                && hit
                    .get("voice_id")
                    .is_none_or(|voice| voice.as_str().is_some_and(|id| id.len() <= 128))
        })
}

pub fn validate_editor_values(template: &str, values: &Map<String, Value>) -> Result<(), String> {
    let fields = fields(template)?;
    for (id, value) in values {
        let field = fields
            .iter()
            .find(|field| field.id == id)
            .ok_or_else(|| format!("Unknown editor field {id}."))?;
        let valid = match field.control {
            "number" | "integer" => value.as_f64().is_some_and(|n| {
                (field.min.unwrap()..=field.max.unwrap()).contains(&n)
                    && (field.control == "number" || n.fract() == 0.0)
            }),
            "select" => value
                .as_str()
                .is_some_and(|v| field.choices.iter().any(|(choice, _)| *choice == v)),
            "text" | "asset" => value
                .as_str()
                .is_some_and(|v| v.len() <= 2048 && !v.chars().any(char::is_control)),
            "tags" => value.as_array().is_some_and(|items| {
                items.len() <= 128
                    && items
                        .iter()
                        .all(|v| v.as_str().is_some_and(|name| name.len() <= 128))
            }),
            "numbers" => value.as_array().is_some_and(|items| {
                (1..=16).contains(&items.len())
                    && items
                        .iter()
                        .all(|v| v.as_f64().is_some_and(|n| (0.0..=1.0).contains(&n)))
            }),
            "aliases" => valid_aliases(value),
            "checkbox" => value.is_boolean(),
            _ => false,
        };
        if !valid {
            return Err(format!("Check {}.", field.label));
        }
    }
    if template == "sampler" {
        if let (Some(low), Some(high)) = (
            values.get("low").and_then(Value::as_f64),
            values.get("high").and_then(Value::as_f64),
        ) {
            if low > high {
                return Err("First MIDI note must be at or below the last MIDI note.".into());
            }
        }
    }
    Ok(())
}

#[wasm_bindgen]
pub fn instrument_editor_schema(template: &str) -> Result<String, JsValue> {
    editor_schema(template)
        .map(|schema| schema.to_string())
        .map_err(|error| JsValue::from_str(&error))
}

#[wasm_bindgen]
pub fn validate_instrument_editor(template: &str, values: &str) -> Result<(), JsValue> {
    let values: Map<String, Value> =
        serde_json::from_str(values).map_err(|_| JsValue::from_str("Invalid instrument draft."))?;
    validate_editor_values(template, &values).map_err(|error| JsValue::from_str(&error))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_editor_contract_is_versioned_and_rejects_invalid_fields() {
        for template in ["oscillator", "voice", "chip", "kit", "sampler"] {
            let schema = editor_schema(template).unwrap();
            assert_eq!(schema["version"], 1);
            assert_eq!(schema["template"], template);
            assert!(!schema["fields"].as_array().unwrap().is_empty());
            let invalid = json!({"execute": "anything"});
            assert!(validate_editor_values(template, invalid.as_object().unwrap()).is_err());
        }
        for (template, draft) in [
            ("oscillator", json!({"mixer":2})),
            ("voice", json!({"preset":"unknown"})),
            ("chip", json!({"track":1.5})),
            ("kit", json!({"aliases":{"kick":{"note":"bogus"}}})),
            ("sampler", json!({"low":80,"high":50})),
        ] {
            assert!(validate_editor_values(template, draft.as_object().unwrap()).is_err());
        }
    }
}
