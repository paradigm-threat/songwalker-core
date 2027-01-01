//! Source formatting that preserves original lexemes and validates playback.

use crate::ast::{DurationExpr, Statement, TrackStatement};
use crate::compiler::{EventKind, compile_for_editor};
use crate::lexer::Lexer;
use crate::token::{Span, Spanned, Token};
use serde_json::{Value, json};
use std::str::FromStr;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Style {
    #[default]
    Inline,
    Expanded,
}

impl FromStr for Style {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "inline" => Ok(Self::Inline),
            "expanded" => Ok(Self::Expanded),
            _ => Err(format!(
                "Unknown format style '{value}'. Choose inline or expanded."
            )),
        }
    }
}

/// Format a complete playable project and reject any change to its compiled playback.
pub fn format(source: &str, style: Style) -> Result<String, String> {
    let result = format_fragment(source, style)?;
    if result != source {
        verify_equivalent(source, &result)?;
    }
    Ok(result)
}

/// A location-independent comparison of cursor, track placements, and all playback events.
pub fn playback_signature(source: &str) -> Result<Value, String> {
    let program = crate::parse(source).map_err(|error| error.to_string())?;
    let mut compiled = compile_for_editor(&program)?;
    for event in &mut compiled.score.events {
        if let EventKind::Note {
            source_start,
            source_end,
            ..
        } = &mut event.kind
        {
            *source_start = 0;
            *source_end = 0;
        }
    }
    let tracks: Vec<_> = compiled
        .placements
        .iter()
        .map(|track| {
            (
                &track.track,
                track.beat,
                track.end_beat,
                track.parent,
                track.generated,
            )
        })
        .collect();
    Ok(json!({
        "score": compiled.score,
        "cursor": compiled.cursor_beat,
        "tracks": tracks,
        "libraries": compiled.libraries,
        "kit_bindings": compiled.kit_bindings,
    }))
}

pub fn verify_equivalent(before: &str, after: &str) -> Result<(), String> {
    if playback_signature(before)? != playback_signature(after)? {
        return Err("Formatting changed the compiled events or track timing".into());
    }
    Ok(())
}

// An archive include may reference a declaration from another file. The archive
// validates the assembled project after all embedded source files are formatted.
pub(crate) fn format_fragment(source: &str, style: Style) -> Result<String, String> {
    let program = crate::parse(source).map_err(|error| error.to_string())?;
    let tokens = Lexer::new(source)
        .tokenize()
        .map_err(|error| error.to_string())?;
    let mut formatter = Formatter {
        source,
        tokens: &tokens,
        style,
        edits: Vec::new(),
    };
    let mut previous = None;
    for statement in &program.statements {
        match statement {
            Statement::Root(timeline) => previous = formatter.timeline(timeline, previous),
            Statement::TrackDef { body, .. } => {
                formatter.body(body);
                previous = None;
            }
            _ => previous = None,
        }
    }
    let mut result = source.to_owned();
    formatter.edits.sort_by_key(|(span, _)| span.start);
    for (span, replacement) in formatter.edits.into_iter().rev() {
        result.replace_range(span.start..span.end, &replacement);
    }
    crate::parse(&result).map_err(|error| error.to_string())?;
    Ok(result)
}

struct Formatter<'a> {
    source: &'a str,
    tokens: &'a [Spanned],
    style: Style,
    edits: Vec<(Span, String)>,
}

impl Formatter<'_> {
    fn replace(&mut self, start: usize, end: usize, replacement: &str) {
        if &self.source[start..end] != replacement {
            self.edits.push((Span { start, end }, replacement.into()));
        }
    }

    fn body(&mut self, body: &[TrackStatement]) {
        let mut previous = None;
        for statement in body {
            previous = self.timeline(statement, previous);
        }
    }

    fn timeline(
        &mut self,
        statement: &TrackStatement,
        previous: Option<(usize, bool)>,
    ) -> Option<(usize, bool)> {
        let (start, end) = statement.span();
        let step = match statement {
            TrackStatement::NoteEvent { step_duration, .. }
            | TrackStatement::SpokenOrSung { step_duration, .. }
            | TrackStatement::Chord { step_duration, .. } => step_duration,
            TrackStatement::Rest { duration, .. } => {
                if let (Style::Inline, Some((left, dot_gate))) = (self.style, previous) {
                    let gap = &self.source[left..start];
                    if !(dot_gate && matches!(duration, DurationExpr::Dots(_)))
                        && gap.chars().all(|ch| ch.is_ascii_whitespace() || ch == ';')
                    {
                        self.replace(left, start, " ");
                    }
                }
                return None;
            }
            TrackStatement::ForLoop { body, .. } => {
                self.body(body);
                return None;
            }
            _ => return None,
        };
        let first = self
            .tokens
            .partition_point(|token| token.span.start < start);
        let last = self.tokens.partition_point(|token| token.span.start < end);
        let tokens = &self.tokens[first..last];
        if self.style == Style::Inline {
            for window in tokens.windows(2) {
                let [at, number] = window else { continue };
                if at.token == Token::At
                    && matches!(number.token, Token::Number(n) if n > 0.0)
                    && self.source[number.span.start..number.span.end].starts_with("0.")
                    && !self.source[number.span.end..].starts_with('/')
                {
                    self.replace(number.span.start, number.span.start + 1, "");
                }
            }
        }
        if let Some(step) = step {
            let count = match step {
                DurationExpr::Beats(_) => 1,
                DurationExpr::Inverse(_) => 2,
                DurationExpr::Fraction(_, _) => 3,
                DurationExpr::Dots(count) => *count,
            };
            let boundary = tokens.len() - count;
            let wait = tokens[boundary].span.start;
            let note_end = tokens[boundary - 1].span.end;
            match self.style {
                Style::Inline => self.replace(note_end, wait, " "),
                Style::Expanded => {
                    let line = self.source[..start].rsplit('\n').next().unwrap_or_default();
                    let indent = line.trim_start_matches([' ', '\t']);
                    let spaces = &line[..line.len() - indent.len()];
                    self.replace(note_end, wait, &format!("\n{spaces}"));
                }
            }
            None
        } else {
            let ends_with_dot_gate =
                matches!(tokens.last().map(|token| &token.token), Some(Token::Dot));
            Some((end, ends_with_dot_gate))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::archive::{Archive, Builder};

    #[test]
    fn inline_waits_and_precise_gates_are_idempotent() {
        let source = "song.noteLength = 0.75;\nE4@0.64000\n. G4@. 1\nA4\n..\nB4 C5 0.5\n";
        let formatted = format(source, Style::Inline).unwrap();
        assert!(formatted.contains("E4@.64000 . G4@. 1"));
        assert!(formatted.contains("A4 .."));
        assert_eq!(formatted, format(&formatted, Style::Inline).unwrap());
        let signature = playback_signature(&formatted).unwrap();
        let events: Vec<_> = signature["score"]["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|event| event["kind"].get("Note").is_some())
            .map(|event| {
                (
                    event["time"].as_f64().unwrap(),
                    event["kind"]["Note"]["gate"].as_f64().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            events,
            [
                (0.0, 0.64),
                (0.75, 0.75),
                (1.75, 0.75),
                (3.25, 0.75),
                (3.25, 0.75)
            ]
        );
    }

    #[test]
    fn preserves_comment_boundaries_dot_gate_and_explicit_steps() {
        let source = "// café ♫\nE4@.\n.\nF4 /2\n1/4\nG4 // keep this comment\n..";
        let eof = Lexer::new(source).tokenize().unwrap().pop().unwrap().span;
        assert_eq!(eof.start, source.len());
        let inline = format(source, Style::Inline).unwrap();
        assert_eq!(inline, source);
        let expanded = format(source, Style::Expanded).unwrap();
        assert!(expanded.contains("F4\n/2\n1/4"));
        assert_eq!(expanded, format(&expanded, Style::Expanded).unwrap());
        let tokens = Lexer::new("@.64 @. . .. song.beatsPerMinute")
            .tokenize()
            .unwrap();
        assert!(matches!(tokens[1].token, Token::Number(0.64)));
        for index in [3, 4, 5, 6, 8] {
            assert_eq!(tokens[index].token, Token::Dot);
        }
    }

    #[test]
    fn formats_chords_and_preserves_archive_assets_and_includes() {
        let mut builder = Builder::new("main.sw".into());
        builder
            .append(
                "main.sw".into(),
                b"include(\"parts.sw\");\npart() 4;",
                None,
                None,
            )
            .unwrap();
        builder
            .append(
                "parts.sw".into(),
                b"track part() { [E4@0.64000, G4]\n. }",
                None,
                None,
            )
            .unwrap();
        let sample = b"synthetic fixture asset";
        builder
            .append(
                "samples/fixture.wav".into(),
                sample,
                Some("./samples/fixture.wav".into()),
                None,
            )
            .unwrap();
        builder.link(
            "samples/external.wav".into(),
            "./samples/external.wav".into(),
            "https://example.test/fixture.wav".into(),
            "a".repeat(64),
            128,
        );
        let original = Archive::open(builder.finish().unwrap()).unwrap();
        let bytes = original.format_sources(Style::Inline).unwrap();
        let reopened = Archive::open(bytes.clone()).unwrap();
        assert_eq!(reopened.file("samples/fixture.wav").unwrap(), sample);
        assert_eq!(
            serde_json::to_value(&original.manifest().files[3]).unwrap(),
            serde_json::to_value(&reopened.manifest().files[3]).unwrap()
        );
        assert!(
            reopened
                .source("parts.sw")
                .unwrap()
                .contains("[E4@.64000, G4] .")
        );
        assert_eq!(bytes, reopened.format_sources(Style::Inline).unwrap());
    }
}
