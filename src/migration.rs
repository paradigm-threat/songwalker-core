//! Convert the former explicit rest spelling without changing a song's timing.

use crate::{
    archive::{Archive, Builder, Storage},
    ast::{Statement, TrackStatement},
};
use wasm_bindgen::prelude::*;

/// Return a copy of the song with explicit rests converted to standalone durations.
pub fn migrate_source(source: &str) -> Result<String, String> {
    let program = crate::parse_dialect(source, true).map_err(|error| error.to_string())?;
    let mut spans = Vec::new();
    for statement in &program.statements {
        if let Statement::TrackDef { body, .. } = statement {
            collect_rests(source, body, &mut spans);
        }
    }

    let mut output = String::with_capacity(source.len());
    let mut cursor = 0;
    for (start, end) in spans {
        // A duration beside a note belongs to that note unless a statement boundary separates them.
        let leading = &source[cursor..start];
        let previous = source[..start].trim_end_matches([' ', '\t']);
        if previous.ends_with(|c| !matches!(c, '\r' | '\n' | ';' | '{')) {
            output.push_str(leading.trim_end_matches([' ', '\t']));
            output.push_str("; ");
        } else {
            output.push_str(leading);
        }
        let duration = source[start + "rest".len()..end].trim();
        if duration.is_empty() {
            output.push('.');
        } else {
            if duration.starts_with('/') {
                output.push('1');
            }
            output.push_str(duration);
        }
        cursor = end;
    }
    output.push_str(&source[cursor..]);
    crate::parse_dialect(&output, false).map_err(|error| error.to_string())?;
    Ok(output)
}

fn collect_rests(source: &str, body: &[TrackStatement], spans: &mut Vec<(usize, usize)>) {
    for statement in body {
        match statement {
            TrackStatement::Rest {
                span_start,
                span_end,
                ..
            } if source[*span_start..*span_end].starts_with("rest") => {
                spans.push((*span_start, *span_end));
            }
            TrackStatement::ForLoop { body, .. } => collect_rests(source, body, spans),
            _ => {}
        }
    }
}

/// Preserve the former duration-relative step as an explicit wait.
pub fn convert_timing(source: &str) -> Result<String, String> {
    let source = migrate_source(source)?;
    let program = crate::parse(&source).map_err(|error| error.to_string())?;
    program.validate_timing()?;
    if program.explicit_timing() {
        return Ok(source);
    }
    let mut ends = Vec::new();
    for statement in &program.statements {
        if let Statement::TrackDef { body, .. } = statement {
            collect_implicit_steps(body, &mut ends);
        }
    }
    let mut output = String::from("song.timing = \"explicit\";\n");
    let mut cursor = 0;
    for end in ends {
        output.push_str(&source[cursor..end]);
        output.push_str(" .");
        cursor = end;
    }
    output.push_str(&source[cursor..]);
    crate::parse(&output).map_err(|error| error.to_string())?;
    Ok(output)
}

fn collect_implicit_steps(body: &[TrackStatement], ends: &mut Vec<usize>) {
    for statement in body {
        match statement {
            TrackStatement::NoteEvent { step_duration: None, span_end, .. }
            | TrackStatement::Chord { step_duration: None, span_end, .. } => ends.push(*span_end),
            TrackStatement::ForLoop { body, .. } => collect_implicit_steps(body, ends),
            _ => {}
        }
    }
}

#[wasm_bindgen]
pub fn convert_song_timing(source: &str) -> Result<String, JsValue> {
    convert_timing(source).map_err(|error| JsValue::from_str(&error))
}

#[wasm_bindgen]
pub fn convert_archive_timing(bytes: Vec<u8>) -> Result<Vec<u8>, JsValue> {
    let converted = rewrite_archive(bytes, convert_timing).map_err(|error| JsValue::from_str(&error))?;
    let archive = Archive::open(converted.clone()).map_err(|error| JsValue::from_str(&error))?;
    let source = archive.playback_source(None).map_err(|error| JsValue::from_str(&error))?;
    crate::package::SongPackage::compile(&source).map_err(|error| JsValue::from_str(&error))?;
    Ok(converted)
}

/// Convert every Songwalker source in an archive and preserve its embedded assets and links.
pub fn migrate_archive(bytes: Vec<u8>) -> Result<Vec<u8>, String> {
    rewrite_archive(bytes, migrate_source)
}

fn rewrite_archive(bytes: Vec<u8>, convert: fn(&str) -> Result<String, String>) -> Result<Vec<u8>, String> {
    let archive = Archive::open(bytes)?;
    let mut builder = Builder::new(archive.manifest().entry.clone());
    for file in &archive.manifest().files {
        match &file.storage {
            Storage::Embedded { .. } => {
                let bytes = if file.reference.is_none() && file.path.ends_with(".sw") {
                    let source = archive.source(&file.path)?;
                    convert(&source)
                        .map_err(|error| format!("{}: {error}", file.path))?
                        .into_bytes()
                } else {
                    archive.file(&file.path)?
                };
                builder.append(file.path.clone(), &bytes, file.reference.clone(), None)?;
            }
            Storage::External { url } => {
                let reference = file
                    .reference
                    .clone()
                    .ok_or("Linked asset needs a reference")?;
                builder.link(
                    file.path.clone(),
                    reference,
                    url.clone(),
                    file.sha256.clone(),
                    file.size,
                );
            }
        }
    }
    builder.finish()
}

#[wasm_bindgen]
pub fn migrate_song_source(source: &str) -> Result<String, JsValue> {
    migrate_source(source).map_err(|error| JsValue::from_str(&error))
}

#[wasm_bindgen]
pub fn migrate_song_archive(bytes: Vec<u8>) -> Result<Vec<u8>, JsValue> {
    migrate_archive(bytes).map_err(|error| JsValue::from_str(&error))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compiler::compile_for_editor;

    #[test]
    fn migration_preserves_timing_and_non_rest_text() {
        let legacy = r#"
tone();
track tone() {
    track.instrument = Oscillator({ type: "triangle" });
    rest /4 // leading
    C4 rest 0.5 D4@0.75 1.25
    [C4, E4] /2 rest . F4
    echo() rest /4
    for (let i = 0; i < 2; i++) {
        rest 1/4; E4@0.25 1
    }
    rest
    // rest is allowed as a word in comments
}
track echo() { A4 1 }
"#;
        let current = migrate_source(legacy).unwrap();
        assert!(current.contains("    1/4 // leading"));
        assert!(current.contains("C4; 0.5 D4@0.75 1.25"));
        assert!(current.contains("[C4, E4] /2; . F4"));
        assert!(current.contains("echo(); 1/4"));
        assert!(current.contains("1/4; E4@0.25 1"));
        assert!(current.contains("    .\n    // rest"));
        assert_eq!(migrate_source(&current).unwrap(), current);
        let before = compile_for_editor(&crate::parse_dialect(legacy, true).unwrap()).unwrap();
        assert!(crate::parse(legacy).is_err());
        let after = compile_for_editor(&crate::parse(&current).unwrap()).unwrap();
        assert_eq!(before.score.total_beats, after.score.total_beats);
        fn note_timing(score: &crate::compiler::EventList) -> Vec<(&str, f64, f64)> {
            score.events.iter().filter_map(|event| {
                match &event.kind {
                    crate::compiler::EventKind::Note { pitch, gate, .. } =>
                        Some((pitch.as_str(), event.time, *gate)),
                    _ => None,
                }
            }).collect()
        }
        assert_eq!(note_timing(&before.score), note_timing(&after.score));
        let engine = crate::dsp::engine::AudioEngine::new(8_000.0);
        assert_eq!(engine.render(&before.score), engine.render(&after.score));
    }

    #[test]
    fn converter_leaves_the_current_rest_identifier_alone() {
        let source = r#"const label = "rest 99";"#;
        assert_eq!(migrate_source(source).unwrap(), source);
        let source = "rest();\ntrack rest() { track.instrument = \"sine\"; A4 1 }";
        assert_eq!(migrate_source(source).unwrap(), source);
        let source = "score();\ntrack score() { rest() 2 }\ntrack rest() { track.instrument = \"sine\"; A4 1 }";
        assert_eq!(migrate_source(source).unwrap(), source);
        assert!(crate::package::SongPackage::compile(source).is_ok());
    }

    #[test]
    fn migration_keeps_archive_files_and_pins() {
        let mut builder = Builder::new("song.sw".into());
        builder
            .append("song.sw".into(), b"include(\"parts/intro.sw\");\nt();", None, None)
            .unwrap();
        builder
            .append("parts/intro.sw".into(), b"include(\"part.sw\");", None, None)
            .unwrap();
        builder
            .append(
                "parts/part.sw".into(),
                b"track t() { track.instrument = \"sine\"; rest 1; A4 1 }",
                None,
                None,
            )
            .unwrap();
        builder
            .append(
                "samples/hat.wav".into(),
                b"original sample bytes",
                Some("./samples/hat.wav".into()),
                None,
            )
            .unwrap();
        builder.link(
            "samples/linked.wav".into(),
            "./samples/linked.wav".into(),
            "https://music.example.org/linked.wav".into(),
            "12".repeat(32),
            78,
        );
        let bytes = builder.finish_legacy_fixture().unwrap();
        let migrated = Archive::open(migrate_archive(bytes).unwrap()).unwrap();
        assert!(!migrated.source("parts/part.sw").unwrap().contains("rest"));
        assert!(migrated.playback_source(None).unwrap().contains("1; A4"));
        assert_eq!(
            migrated.file("samples/hat.wav").unwrap(),
            b"original sample bytes"
        );
        let link = migrated
            .manifest()
            .files
            .iter()
            .find(|file| file.path == "samples/linked.wav")
            .unwrap();
        assert_eq!(link.sha256, "12".repeat(32));
        assert_eq!(link.size, 78);
        assert_eq!(link.reference.as_deref(), Some("./samples/linked.wav"));
        assert!(
            matches!(&link.storage, Storage::External { url } if url == "https://music.example.org/linked.wav")
        );
    }
}
