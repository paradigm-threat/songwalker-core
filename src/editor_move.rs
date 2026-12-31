//! Build and reuse source patches for one visual note movement.

use serde::Serialize;
use wasm_bindgen::prelude::*;

use crate::{
    ast::{DurationExpr, Program, Statement, TrackStatement},
    compiler::{EditorOrigin, EditorScore, Event, EventKind},
    dsp::engine::note_to_midi,
    parser::Parser,
};

#[derive(Clone, Copy)]
struct SourceRange {
    start: usize,
    end: usize,
}

impl SourceRange {
    fn from_bytes(source: &str, start: usize, end: usize) -> Self {
        let utf16_start = source[..start].encode_utf16().count();
        Self {
            start: utf16_start,
            end: utf16_start + source[start..end].encode_utf16().count(),
        }
    }

    fn replace(self, text: String) -> Edit {
        Edit {
            start: self.start,
            end: self.end,
            text,
        }
    }
}

#[derive(Serialize)]
struct Edit {
    start: usize,
    end: usize,
    text: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct MovePreview {
    pitch: String,
    beat: f64,
    delta: f64,
    source_offset: usize,
    edits: Vec<Edit>,
}

struct Timing {
    range: SourceRange,
    step: f64,
    velocity: String,
    gate: f64,
}

struct Previous {
    range: SourceRange,
    step: f64,
    text: String,
    joins_current: bool,
}

struct ExplicitMove {
    range: SourceRange,
    before: f64,
    after: f64,
    neighbors: Vec<String>,
    suffix: String,
}

impl ExplicitMove {
    fn prepare(source: &str, program: &Program, selected: &SourceNote<'_>, pitch: (usize, usize)) -> Option<Self> {
        fn find(body: &[TrackStatement], byte: usize) -> Option<(&[TrackStatement], usize)> {
            for (index, statement) in body.iter().enumerate() {
                match statement {
                    TrackStatement::NoteEvent { span_start, .. } if *span_start == byte => return Some((body, index)),
                    TrackStatement::ForLoop { body, .. } => {
                        if let Some(result) = find(body, byte) { return Some(result); }
                    }
                    _ => {}
                }
            }
            None
        }
        fn advances(step: &Option<DurationExpr>) -> bool {
            step.as_ref().is_some_and(|step| *step != DurationExpr::Beats(0.0))
        }
        fn simultaneous(statement: &TrackStatement) -> bool {
            matches!(statement,
                TrackStatement::NoteEvent { step_duration, .. } | TrackStatement::Chord { step_duration, .. }
                    if !advances(step_duration))
        }
        fn wait(statement: &TrackStatement) -> Option<f64> {
            match statement {
                TrackStatement::Rest { duration, .. } => absolute_duration(duration.clone()).filter(|wait| *wait > 0.0),
                _ => None,
            }
        }
        let (body, index) = program.statements.iter().find_map(|statement| match statement {
            Statement::TrackDef { body, .. } => find(body, selected.start),
            _ => None,
        })?;
        if !simultaneous(body.get(index)?) {
            return None;
        }
        let mut first = index;
        let mut last = index;
        while first > 0 && simultaneous(&body[first - 1]) { first -= 1; }
        while last + 1 < body.len() && simultaneous(&body[last + 1]) { last += 1; }
        let mut start = body[first].span().0;
        let mut end = body[last].span().1;
        let before = first.checked_sub(1).and_then(|i| wait(&body[i]).map(|beats| (i, beats)));
        let after = body.get(last + 1).and_then(wait);
        if let Some((i, _)) = before { start = body[i].span().0; }
        if after.is_some() { end = body[last + 1].span().1; }
        if before.is_none() && after.is_none() { return None; }
        let neighbors = (first..=last).filter(|i| *i != index).map(|i| {
            let (start, end) = body[i].span();
            source[start..end].to_owned()
        }).collect();
        Some(Self {
            range: SourceRange::from_bytes(source, start, end),
            before: before.map_or(0.0, |(_, beats)| beats),
            after: after.unwrap_or(0.0),
            neighbors,
            suffix: source[pitch.1..selected.end].to_owned(),
        })
    }

    fn patch(&self, delta: f64, pitch: &str) -> (Edit, usize) {
        fn wait(lines: &mut Vec<String>, beats: f64) {
            if beats > 0.0000005 { lines.push(beat_text(beats)); }
        }
        let mut lines = Vec::new();
        let note = pitch.to_owned() + &self.suffix;
        let note_line;
        if delta < 0.0 {
            wait(&mut lines, self.before + delta);
            note_line = lines.len();
            lines.push(note);
            wait(&mut lines, -delta);
            lines.extend(self.neighbors.iter().cloned());
            wait(&mut lines, self.after);
        } else {
            wait(&mut lines, self.before);
            lines.extend(self.neighbors.iter().cloned());
            wait(&mut lines, delta);
            note_line = lines.len();
            lines.push(note);
            wait(&mut lines, self.after - delta);
        }
        let offset = self.range.start + lines[..note_line].iter().map(|line| line.encode_utf16().count() + 5).sum::<usize>();
        (self.range.replace(lines.join("\n    ")), offset)
    }
}

/// The validated document calculates source ranges once. A drag then asks for small patches only.
#[wasm_bindgen]
pub struct NoteMove {
    pitch: String,
    midi: i32,
    pitch_shift: i32,
    pitch_targeted: bool,
    beat: f64,
    pitch_range: SourceRange,
    timing: Option<Timing>,
    explicit: Option<ExplicitMove>,
    previous: Option<Previous>,
}

#[wasm_bindgen]
impl NoteMove {
    pub fn snapped_delta(&self, raw_delta: f64) -> f64 {
        let (earliest, latest) = self.bounds();
        let desired = raw_delta.clamp(earliest, latest);
        let grid = ((desired * 4.0).round() * 0.25).clamp(earliest, latest);
        [grid, earliest, latest]
            .into_iter()
            .min_by(|a, b| (a - desired).abs().total_cmp(&(b - desired).abs()))
            .unwrap_or(0.0)
    }

    pub fn preview(&self, raw_delta: f64, midi: i32) -> Result<JsValue, JsValue> {
        self.patch(raw_delta, midi, true)
            .and_then(|preview| {
                serde_wasm_bindgen::to_value(&preview).map_err(|_| "Could not encode move")
            })
            .map_err(JsValue::from_str)
    }

    pub fn exact(&self, delta: f64, midi: i32) -> Result<JsValue, JsValue> {
        self.patch(delta, midi, false)
            .and_then(|preview| {
                serde_wasm_bindgen::to_value(&preview).map_err(|_| "Could not encode move")
            })
            .map_err(JsValue::from_str)
    }
}

impl NoteMove {
    pub(crate) fn prepare(
        source: &str,
        program: &Program,
        output: &EditorScore,
        index: usize,
    ) -> Result<Self, &'static str> {
        let selected = output
            .score
            .events
            .get(index)
            .zip(output.origins.get(index))
            .and_then(|(event, origin)| SourceNote::read(event, origin.clone()))
            .ok_or("Select a note to move.")?;
        if selected.origin.generated {
            return Err("Make an editable copy of these generated notes first.");
        }
        let pitch_bytes = selected.pitch_bytes(source)?;
        let pitch_range = SourceRange::from_bytes(source, pitch_bytes.0, pitch_bytes.1);
        let literal = source[pitch_bytes.0..pitch_bytes.1].to_owned();
        let midi = note_to_midi(selected.pitch).ok_or("The note pitch is invalid.")?;

        // A shared source line can only keep identical phrase timing if all its placements agree.
        let notes = || {
            output
                .score
                .events
                .iter()
                .zip(&output.origins)
                .filter_map(|(event, origin)| SourceNote::read(event, origin.clone()))
        };
        let shared_timing = !notes().any(|note| {
            note.start == selected.start
                && (note.origin.step != selected.origin.step || note.gate != selected.gate)
        });
        // The base-beat grid does not describe waits inside a changing local
        // tempo. Keep pitch moves available and leave those waits in Code.
        let has_local_clock = crate::package::score_timing(&output.score).is_ok_and(|timing|
            output.score.events.iter().any(|event| matches!(&event.kind,
                EventKind::Note { state: Some(state), .. } if timing.bpm != state.beats_per_minute)));
        let same_onset = || notes().any(|note| note.start != selected.start &&
            note.time == selected.time && note.origin.placement == selected.origin.placement);
        let explicit = if !has_local_clock && shared_timing && selected.origin.chord_member.is_none() {
            ExplicitMove::prepare(source, program, &selected, pitch_bytes)
        } else {
            None
        };
        let timing = if !has_local_clock && shared_timing && !same_onset() { selected.timing(source)? } else { None };
        let previous = if timing.is_some() {
            let candidate = notes()
                .filter(|note| {
                    note.origin.placement == selected.origin.placement
                        && note.end <= selected.start
                        && note.time < selected.time
                })
                .max_by_key(|note| note.end);
            match candidate {
                Some(note)
                    if !notes().any(|other| {
                        other.start == note.start
                            && (other.origin.step != note.origin.step || other.gate != note.gate)
                    }) =>
                {
                    note.before(source, &selected)
                }
                None => preceding_rest(source, selected.start),
                _ => None,
            }
        } else {
            None
        };

        Ok(Self {
            pitch: literal,
            midi,
            pitch_shift: selected.origin.pitch_shift.unwrap_or(0),
            pitch_targeted: selected.origin.pitch_target.is_some() && selected.origin.chord_member.unwrap_or(0) == 0,
            beat: selected.time,
            pitch_range,
            timing,
            explicit,
            previous,
        })
    }

    fn bounds(&self) -> (f64, f64) {
        if let Some(explicit) = &self.explicit {
            return (-explicit.before, explicit.after);
        }
        (
            self.previous
                .as_ref()
                .map_or(0.0, |previous| -previous.step),
            self.timing.as_ref().map_or(0.0, |timing| timing.step),
        )
    }

    pub(crate) fn patch_json(&self, delta: f64, midi: i32) -> Result<String, String> {
        let preview = self.patch(delta, midi, true)?;
        serde_json::to_string(&preview).map_err(|error| error.to_string())
    }

    fn patch(&self, delta: f64, midi: i32, snap: bool) -> Result<MovePreview, &'static str> {
        if !delta.is_finite() || !(0..=127).contains(&midi) {
            return Err("Choose a valid pitch and beat.");
        }
        let (earliest, latest) = self.bounds();
        let delta = if snap {
            self.snapped_delta(delta)
        } else {
            if delta < earliest - 1e-8 || delta > latest + 1e-8 {
                return Err("Move within the available space in this phrase.");
            }
            delta.clamp(earliest, latest)
        };
        let pitch = if midi == self.midi {
            self.pitch.clone()
        } else {
            if self.pitch_targeted {
                return Err("Edit the ^pitch target in Code to change this pitch.");
            }
            let written = midi - self.pitch_shift;
            if !(0..=127).contains(&written) {
                return Err("The resulting written note must be between C-1 and G9.");
            }
            pitch_name(written)
        };
        let preview_pitch = if midi == self.midi && self.pitch_shift == 0 {
            pitch.clone()
        } else {
            pitch_name(midi)
        };
        let mut edits = Vec::with_capacity(2);
        let mut source_offset = self.pitch_range.start;
        if delta == 0.0 {
            if midi != self.midi {
                edits.push(self.pitch_range.replace(pitch.clone()));
            }
        } else if let Some(explicit) = &self.explicit {
            let edit = explicit.patch(delta, &pitch);
            edits.push(edit.0);
            source_offset = edit.1;
        } else if let Some(timing) = &self.timing {
            let note = format!(
                "{pitch}{}@{} {}",
                timing.velocity,
                beat_text(timing.gate),
                beat_text(timing.step - delta)
            );
            if delta > 0.0 {
                let rest = format!("\n    {}\n    ", beat_text(delta));
                source_offset = timing.range.start + rest.len();
                edits.push(timing.range.replace(rest + &note));
            } else if let Some(previous) = &self.previous {
                let separator = if previous.joins_current { "\n    " } else { "" };
                let adjusted = format!(
                    "{}{}{}",
                    previous.text,
                    beat_text(previous.step + delta),
                    separator
                );
                source_offset = timing.range.start - (previous.range.end - previous.range.start)
                    + adjusted.encode_utf16().count();
                edits.push(previous.range.replace(adjusted));
                edits.push(timing.range.replace(note));
            }
        }
        Ok(MovePreview {
            pitch: preview_pitch,
            beat: self.beat + delta,
            delta,
            source_offset,
            edits,
        })
    }
}

struct SourceNote<'a> {
    start: usize,
    end: usize,
    time: f64,
    gate: f64,
    pitch: &'a str,
    origin: EditorOrigin,
}

impl<'a> SourceNote<'a> {
    fn read(event: &'a Event, origin: EditorOrigin) -> Option<Self> {
        let EventKind::Note {
            source_start,
            source_end,
            gate,
            pitch,
            ..
        } = &event.kind
        else {
            return None;
        };
        Some(Self {
            start: *source_start,
            end: *source_end,
            time: event.time,
            gate: *gate,
            pitch,
            origin,
        })
    }

    fn pitch_bytes(&self, source: &str) -> Result<(usize, usize), &'static str> {
        let [start, end] = self.origin.member_span.unwrap_or([self.start, self.end]);
        let fragment = source.get(start..end).ok_or("The source range changed.")?;
        if let Some(alias) = &self.origin.alias {
            if fragment.starts_with(alias) {
                return Ok((start, start + alias.len()));
            }
            return Err("The hit alias changed.");
        }
        let length = fragment.find(|c: char| !matches!(c, 'A'..='G' | 'a'..='g' | '0'..='9' | '#' | '♯' | '♭' | '+' | '-'))
            .unwrap_or(fragment.len());
        let mut spelling = fragment[..length].chars();
        let mut normalized = spelling
            .next()
            .ok_or("The note pitch changed.")?
            .to_ascii_uppercase()
            .to_string();
        for character in spelling {
            normalized.push(match character {
                '♯' => '#',
                '♭' => 'b',
                other => other,
            });
        }
        if note_to_midi(&normalized) != note_to_midi(self.origin.written_pitch.as_deref().unwrap_or(self.pitch)) {
            return Err("The note pitch changed.");
        }
        Ok((start, start + length))
    }

    fn timing(&self, source: &str) -> Result<Option<Timing>, &'static str> {
        let Some(step) = self
            .origin
            .step
            .filter(|_| self.origin.chord_member.is_none() && !self.origin.generated && self.origin.pitch_target.is_none())
        else {
            return Ok(None);
        };
        let (start, end) = self.pitch_bytes(source)?;
        let raw = &source[end..self.end];
        let raw_velocity = raw
            .trim_start()
            .strip_prefix('*')
            .map(str::trim_start)
            .unwrap_or("");
        let digits = raw_velocity.trim_end_matches(|c: char| c.is_whitespace());
        let length = digits
            .find(|c: char| !c.is_ascii_digit() && c != '.')
            .unwrap_or(digits.len());
        let velocity = if length != 0 {
            format!("*{}", &digits[..length])
        } else {
            String::new()
        };
        Ok(Some(Timing {
            range: SourceRange::from_bytes(source, start, self.end),
            step,
            velocity,
            gate: self.gate,
        }))
    }

    fn before(&self, source: &str, current: &Self) -> Option<Previous> {
        let timing = self.timing(source).ok()??;
        let gap = source[self.end..current.start].trim_matches(|c: char| c == ';' || c.is_whitespace());
        // The rest that a later move introduced is part of the space before the current note.
        // Coalesce it into the previous step when moving earlier again.
        let rest = if gap.is_empty() {
            0.0
        } else {
            let duration = match Parser::standalone_duration(gap)? {
                DurationExpr::Dots(_) => current.time - self.time - timing.step,
                duration => absolute_duration(duration)?,
            };
            if !duration.is_finite() || duration < 0.0 {
                return None;
            }
            duration
        };
        let end = if rest == 0.0 { self.end } else { current.start };
        let (pitch_start, pitch_end) = self.pitch_bytes(source).ok()?;
        let text = format!(
            "{}{}@{} ",
            &source[pitch_start..pitch_end],
            timing.velocity,
            beat_text(timing.gate)
        );
        Some(Previous {
            range: SourceRange::from_bytes(source, pitch_start, end),
            step: timing.step + rest,
            text,
            joins_current: rest > 0.0,
        })
    }
}

fn preceding_rest(source: &str, current: usize) -> Option<Previous> {
    let prefix = source.get(..current)?.trim_end_matches(|c: char| c == ';' || c.is_whitespace());
    let line = prefix.rsplit(['\n', ';', '{']).next()?.trim_start();
    let step = absolute_duration(Parser::standalone_duration(line)?)?;
    if !step.is_finite() || step <= 0.0 {
        return None;
    }
    let end = prefix.len();
    Some(Previous {
        range: SourceRange::from_bytes(source, end - line.len(), end),
        step,
        text: String::new(),
        joins_current: false,
    })
}

fn absolute_duration(duration: DurationExpr) -> Option<f64> {
    match duration {
        DurationExpr::Beats(beats) => Some(beats),
        DurationExpr::Fraction(numerator, denominator) => Some(numerator / denominator),
        DurationExpr::Inverse(denominator) => Some(1.0 / denominator),
        DurationExpr::Dots(_) => None,
    }
}

fn pitch_name(midi: i32) -> String {
    const PITCHES: [&str; 12] = [
        "C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B",
    ];
    format!("{}{}", PITCHES[(midi % 12) as usize], midi / 12 - 1)
}

fn beat_text(value: f64) -> String {
    ((value * 1_000_000.0).round() / 1_000_000.0).to_string()
}
