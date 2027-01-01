//! Phrase placement and movement over SongWalker's compiled timeline.
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

use serde::{Deserialize, Serialize};

use crate::SongDocument;
use crate::ast::Statement;
use crate::compiler::{Event, EventKind};

const POSITION_EPSILON: f64 = 0.00002;
const VALIDATION_ERROR: &str = "That edit would change other calls or scheduled settings. Adjust the position or edit the call in Code.";

#[derive(Debug, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    Place { phrase: String, beat: f64 },
    Move { placement: usize, beat: f64 },
}

#[derive(Debug, Serialize)]
pub struct Phrase {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Serialize)]
pub struct Placement {
    pub id: usize,
    pub name: String,
    pub beat: f64,
    pub end_beat: f64,
    pub parent: Option<usize>,
    pub editable: bool,
}

#[derive(Debug, Serialize)]
pub struct Timeline {
    pub end_beat: f64,
    pub phrases: Vec<Phrase>,
    pub placements: Vec<Placement>,
}

/// Offsets use UTF-16 so the same patch can be applied in a web code editor.
#[derive(Debug, Serialize)]
pub struct Edit {
    pub start: usize,
    pub end: usize,
    pub text: String,
}

#[derive(Debug, Serialize)]
pub struct Change {
    pub source: String,
    pub edits: Vec<Edit>,
    pub placement: usize,
    pub phrase: String,
    pub beat: f64,
    pub timeline: Timeline,
}

struct Call<'a> {
    id: usize,
    range: Range<usize>,
    text: &'a str,
}

struct Arrangement<'a> {
    song: &'a SongDocument,
    groups: Vec<Vec<Call<'a>>>,
    waits: BTreeSet<&'a str>,
}

fn rounded(beat: f64) -> f64 {
    (beat * 1_000_000.0).round() / 1_000_000.0
}

fn near(a: f64, b: f64) -> bool {
    (a - b).abs() < POSITION_EPSILON
}

fn wait_name(name: &str) -> bool {
    name == "arrange_wait"
        || name.strip_prefix("arrange_wait_").is_some_and(|suffix| {
            !suffix.is_empty() && suffix.bytes().all(|byte| byte.is_ascii_digit())
        })
}

impl<'a> Arrangement<'a> {
    fn new(song: &'a SongDocument) -> Result<Self, String> {
        let roots: BTreeMap<_, _> = song
            .output
            .placements
            .iter()
            .enumerate()
            .filter(|(_, placement)| placement.parent.is_none() && !placement.generated)
            .map(|(id, placement)| (placement.source_start, id))
            .collect();
        let mut groups: Vec<Vec<Call<'a>>> = Vec::new();
        let mut adjacent = false;
        let mut waits = BTreeSet::new();
        for statement in &song.program.statements {
            if let Statement::TrackDef {
                name, params, body, ..
            } = statement
            {
                if wait_name(name) && params.is_empty() && body.is_empty() {
                    waits.insert(name.as_str());
                }
            }
            match statement {
                Statement::TrackCall {
                    span_start,
                    span_end,
                    transpose_end,
                    ..
                } if roots.contains_key(span_start) => {
                    let range = *span_start..*span_end;
                    let raw = song
                        .source
                        .get(range.clone())
                        .ok_or("The phrase call has changed.")?;
                    // The placement may move its call and transposition, but its
                    // old wait belongs to the timeline slot, not to the phrase.
                    let end = transpose_end
                        .and_then(|end| end.checked_sub(*span_start))
                        .or_else(|| raw.rfind(')').map(|end| end + 1))
                        .ok_or("The phrase call has changed.")?;
                    let text = raw.get(..end).ok_or("The phrase call has changed.")?;
                    if !adjacent {
                        groups.push(Vec::new());
                    }
                    groups.last_mut().unwrap().push(Call {
                        id: roots[span_start],
                        range,
                        text,
                    });
                    adjacent = true;
                }
                Statement::Comment(_) => {}
                _ => adjacent = false,
            }
        }
        Ok(Self {
            song,
            groups,
            waits,
        })
    }

    fn phrases(&self) -> BTreeMap<String, String> {
        let mut phrases: BTreeMap<String, String> = self
            .groups
            .iter()
            .flatten()
            .filter_map(|call| {
                let name = &self.song.output.placements[call.id].track;
                (!self.waits.contains(name.as_str())).then(|| (call.text.to_owned(), name.clone()))
            })
            .collect();
        let placed: BTreeSet<_> = phrases.values().cloned().collect();
        for statement in &self.song.program.statements {
            if let Statement::TrackDef {
                name,
                params,
                defaults,
                ..
            } = statement
            {
                if !placed.contains(name)
                    && !self.waits.contains(name.as_str())
                    && params
                        .iter()
                        .all(|param| defaults.iter().any(|(name, _)| name == param))
                {
                    phrases.insert(format!("{name}()"), name.clone());
                }
            }
        }
        phrases
    }

    fn roots(&self) -> impl Iterator<Item = (usize, &crate::compiler::EditorPlacement)> {
        self.song
            .output
            .placements
            .iter()
            .enumerate()
            .filter(|(_, item)| item.parent.is_none() && !self.waits.contains(item.track.as_str()))
    }

    fn timeline(&self) -> Timeline {
        let editable: BTreeSet<_> = self.groups.iter().flatten().map(|call| call.id).collect();
        let mut phrases: Vec<_> = self
            .phrases()
            .into_iter()
            .map(|(id, name)| Phrase { id, name })
            .collect();
        phrases.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.id.cmp(&b.id)));
        let placements = self
            .song
            .output
            .placements
            .iter()
            .enumerate()
            .filter(|(_, clip)| !self.waits.contains(clip.track.as_str()))
            .map(|(id, clip)| Placement {
                id,
                name: clip.track.clone(),
                beat: clip.beat,
                end_beat: clip.end_beat,
                parent: clip.parent,
                editable: editable.contains(&id),
            })
            .collect();
        Timeline {
            end_beat: self.song.output.score.total_beats,
            phrases,
            placements,
        }
    }

    fn edit(&self, request: Request) -> Result<Change, String> {
        let (moved, phrase, text, beat, group_index) = match request {
            Request::Move { placement, beat } => {
                let (index, clip) = self
                    .groups
                    .iter()
                    .enumerate()
                    .find_map(|(index, group)| {
                        group
                            .iter()
                            .find(|clip| clip.id == placement)
                            .map(|clip| (index, clip))
                    })
                    .ok_or("Select a directly editable phrase on the main timeline.")?;
                let name = &self.song.output.placements[clip.id].track;
                if self.waits.contains(name.as_str()) {
                    return Err("Select a directly editable phrase on the main timeline.".into());
                }
                (
                    Some(placement),
                    name.clone(),
                    clip.text.to_owned(),
                    rounded(beat),
                    Some(index),
                )
            }
            Request::Place { phrase, beat } => {
                let phrases = self.phrases();
                let name = phrases
                    .get(&phrase)
                    .ok_or("Choose an existing phrase.")?
                    .clone();
                let index = self
                    .groups
                    .iter()
                    .rposition(|group| self.song.output.placements[group[0].id].beat <= beat)
                    .or_else(|| (!self.groups.is_empty()).then_some(0));
                (None, name, phrase, rounded(beat), index)
            }
        };
        if !beat.is_finite() || beat < 0.0 {
            return Err("Choose a position at or after beat 1.".into());
        }
        if let Some(placement) =
            moved.filter(|&id| near(self.song.output.placements[id].beat, beat))
        {
            return Ok(Change {
                source: self.song.source.clone(),
                edits: Vec::new(),
                placement,
                phrase,
                beat,
                timeline: self.timeline(),
            });
        }

        let group = group_index
            .map(|index| self.groups[index].as_slice())
            .unwrap_or_default();
        let mut clips: Vec<_> = group
            .iter()
            .filter_map(|call| {
                let clip = &self.song.output.placements[call.id];
                (Some(call.id) != moved && !self.waits.contains(clip.track.as_str()))
                    .then_some((clip.beat, call.id, call.text))
            })
            .collect();
        clips.push((beat, usize::MAX, &text));
        clips.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

        let begin = group.first().map_or(self.song.output.cursor_beat, |call| {
            self.song.output.placements[call.id].beat
        });
        let last = group.last().map(|call| call.range.end);
        let trailing_global = last.is_some_and(|last| self.song.program.statements.iter().any(|statement| {
            matches!(statement, Statement::Assignment { span_start, .. } | Statement::ConstDecl { span_start, .. } if *span_start > last)
        }));
        let bound = group_index
            .and_then(|index| self.groups.get(index + 1))
            .map(|next| self.song.output.placements[next[0].id].beat)
            .or_else(|| trailing_global.then_some(self.song.output.cursor_beat));
        if beat < begin - POSITION_EPSILON || bound.is_some_and(|end| beat > end + POSITION_EPSILON)
        {
            return Err("That position crosses a separate scheduling block. Move this call in Code to place it there.".into());
        }

        let events = &self.song.output.score.events;
        let baseline = events
            .iter()
            .find_map(|event| match &event.kind {
                EventKind::SetProperty { target, value } if target == "song.beatsPerMinute" => {
                    value.parse().ok()
                }
                _ => None,
            })
            .unwrap_or(120.0);
        let wait_between = |start: f64, end: f64| {
            let bpm = events
                .iter()
                .rev()
                .find_map(|event| match &event.kind {
                    EventKind::SongWrite { property, value }
                        if property == "song.beatsPerMinute" && event.time <= start =>
                    {
                        Some(*value)
                    }
                    _ => None,
                })
                .unwrap_or(baseline);
            let step = rounded((end - start).max(0.0) * bpm / baseline);
            if step == 0.0 {
                String::new()
            } else {
                format!(" {step}")
            }
        };

        let end =
            bound.unwrap_or_else(|| self.song.output.cursor_beat.max(clips.last().unwrap().0));
        let mut lines: Vec<_> = clips
            .iter()
            .enumerate()
            .map(|(index, (start, _, call))| {
                format!(
                    "{call}{}",
                    wait_between(*start, clips.get(index + 1).map_or(end, |next| next.0))
                )
            })
            .collect();
        let prefix = wait_between(begin, clips[0].0);
        // The edited call is sorted after calls already at its beat. Track its
        // new source slot through compilation, even for identical overlapping calls.
        let slot = clips.iter().position(|clip| clip.1 == usize::MAX).unwrap()
            + usize::from(!prefix.is_empty());
        let mut helper = String::new();
        if !prefix.is_empty() {
            let existing = self.waits.first().map(|name| (*name).to_owned());
            let wait = existing.unwrap_or_else(|| {
                let names: BTreeSet<_> = self
                    .song
                    .program
                    .statements
                    .iter()
                    .filter_map(|statement| match statement {
                        Statement::TrackDef { name, .. } => Some(name.as_str()),
                        _ => None,
                    })
                    .collect();
                let mut wait = "arrange_wait".to_owned();
                for index in 2.. {
                    if !names.contains(wait.as_str()) {
                        break;
                    }
                    wait = format!("arrange_wait_{index}");
                }
                helper = format!("\ntrack {wait}() {{}}\n");
                wait
            });
            lines.insert(0, format!("{wait}(){prefix}"));
        }

        let mut patches = Vec::new();
        let end = self.song.source.len();
        if group.is_empty() {
            patches.push((end..end, format!("\n{};\n", lines.join(";\n"))));
        } else {
            for (index, call) in group.iter().enumerate() {
                let mut range = call.range.clone();
                let text = if index == group.len() - 1 {
                    lines.get(index..).unwrap_or_default().join(";\n")
                } else {
                    lines.get(index).cloned().unwrap_or_default()
                };
                if text.is_empty() {
                    let tail = &self.song.source[range.end..];
                    let trimmed = tail.trim_start_matches([' ', '\t']);
                    if trimmed.starts_with(';') {
                        range.end += tail.len() - trimmed.len() + 1;
                    }
                }
                patches.push((range, text));
            }
        }
        if !helper.is_empty() {
            if let Some((_, text)) = patches.last_mut().filter(|(range, _)| range.end == end) {
                text.push_str(&helper);
            } else {
                patches.push((end..end, helper));
            }
        }
        let (source, edits) = apply(&self.song.source, patches)?;
        let revised = SongDocument::compile(&source)?;
        let after = Arrangement::new(&revised)?;
        let placement = after
            .groups
            .get(group_index.unwrap_or_default())
            .and_then(|group| group.get(slot))
            .ok_or(VALIDATION_ERROR)?
            .id;
        self.validate(&after, moved, placement, &phrase, beat)?;
        Ok(Change {
            source,
            edits,
            placement,
            phrase,
            beat,
            timeline: after.timeline(),
        })
    }
}

fn apply(
    source: &str,
    patches: Vec<(Range<usize>, String)>,
) -> Result<(String, Vec<Edit>), String> {
    let mut result = String::with_capacity(source.len());
    let mut edits = Vec::with_capacity(patches.len());
    let mut cursor = 0;
    let mut units = 0;
    for (range, text) in patches {
        let unchanged = source
            .get(cursor..range.start)
            .ok_or("The phrase call has changed.")?;
        let previous = source
            .get(range.clone())
            .ok_or("The phrase call has changed.")?;
        result.push_str(unchanged);
        result.push_str(&text);
        let start = units + unchanged.encode_utf16().count();
        units = start + previous.encode_utf16().count();
        edits.push(Edit {
            start,
            end: units,
            text,
        });
        cursor = range.end;
    }
    result.push_str(&source[cursor..]);
    Ok((result, edits))
}

fn family(song: &SongDocument, root: Option<usize>) -> BTreeSet<usize> {
    let mut result = BTreeSet::new();
    for (id, clip) in song.output.placements.iter().enumerate() {
        if Some(id) == root || clip.parent.is_some_and(|parent| result.contains(&parent)) {
            result.insert(id);
        }
    }
    result
}

#[derive(PartialEq)]
struct Scheduled<'a> {
    event: Event,
    effects: Option<&'a [crate::compiler::Effect]>,
    automation: Option<(f64, &'a [crate::compiler::TrackCurve])>,
}

fn schedule(song: &SongDocument, root: Option<usize>, section: bool) -> Vec<Scheduled<'_>> {
    let family = family(song, root);
    let origin = root
        .filter(|_| section)
        .map_or(0.0, |id| song.output.placements[id].beat);
    let events = &song.output.score.events;
    let effects: BTreeMap<_, _> = events
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::EffectRoute { id, effects } => Some((*id, effects.as_slice())),
            _ => None,
        })
        .collect();
    let automation: BTreeMap<_, _> = events
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::TrackAutomation { id, curves } => {
                Some((*id, (rounded(event.time - origin), curves.as_slice())))
            }
            _ => None,
        })
        .collect();

    events
        .iter()
        .zip(&song.output.origins)
        .filter_map(|(event, owner)| {
            let local = owner.placement.is_some_and(|id| family.contains(&id));
            // Global writes must stay put even when they come from the selected phrase.
            if section != local && (section || !matches!(event.kind, EventKind::SongWrite { .. })) {
                return None;
            }
            let mut event = event.clone();
            event.time = rounded(event.time - origin);
            let mut routed = None;
            let mut automated = None;
            match &mut event.kind {
                EventKind::Note {
                    source_start,
                    source_end,
                    gate,
                    instrument,
                    state,
                    ..
                } => {
                    *source_start = 0;
                    *source_end = 0;
                    *gate = rounded(*gate);
                    instrument.voice_id = None;
                    instrument.chip_id = None;
                    if let Some(state) = state {
                        routed = state
                            .effect_route
                            .take()
                            .and_then(|id| effects.get(&id).copied());
                        automated = state
                            .automation_route
                            .take()
                            .and_then(|id| automation.get(&id).copied());
                    }
                }
                EventKind::SongWrite { .. }
                | EventKind::SetProperty { .. }
                | EventKind::EffectReturn { .. }
                | EventKind::SignalBus { .. } => {}
                _ => return None,
            }
            Some(Scheduled {
                event,
                effects: routed,
                automation: automated,
            })
        })
        .collect()
}

fn relative_clips(song: &SongDocument, root: usize) -> Vec<(&str, f64, f64)> {
    let origin = song.output.placements[root].beat;
    family(song, Some(root))
        .into_iter()
        .map(|id| {
            let item = &song.output.placements[id];
            (
                item.track.as_str(),
                rounded(item.beat - origin),
                rounded(item.end_beat - origin),
            )
        })
        .collect()
}

impl Arrangement<'_> {
    fn validate(
        &self,
        after: &Arrangement<'_>,
        moved: Option<usize>,
        placement: usize,
        phrase: &str,
        beat: f64,
    ) -> Result<(), String> {
        if !after
            .roots()
            .any(|(id, clip)| id == placement && clip.track == phrase && near(clip.beat, beat))
        {
            return Err(VALIDATION_ERROR.into());
        }
        let others: Vec<_> = self
            .roots()
            .filter(|(id, _)| Some(*id) != moved)
            .map(|(_, item)| item)
            .collect();
        let remaining: Vec<_> = after
            .roots()
            .filter(|(id, _)| *id != placement)
            .map(|(_, item)| item)
            .collect();
        if others.len() != remaining.len()
            || others.iter().zip(remaining).any(|(a, b)| {
                a.track != b.track || !near(a.beat, b.beat) || !near(a.end_beat, b.end_beat)
            })
            || schedule(self.song, moved, false) != schedule(after.song, Some(placement), false)
        {
            return Err(VALIDATION_ERROR.into());
        }
        if let Some(before) = moved {
            if schedule(self.song, moved, true) != schedule(after.song, Some(placement), true)
                || relative_clips(self.song, before) != relative_clips(after.song, placement)
            {
                return Err(VALIDATION_ERROR.into());
            }
        }
        Ok(())
    }
}

/// Read positions with the same compiler that drives playback.
pub fn inspect(source: &str) -> Result<Timeline, String> {
    let song = SongDocument::compile(source)?;
    inspect_document(&song)
}

/// Apply and validate one arrangement edit against the original source.
pub fn edit(source: &str, request: Request) -> Result<Change, String> {
    let song = SongDocument::compile(source)?;
    edit_document(&song, request)
}

pub(crate) fn inspect_document(song: &SongDocument) -> Result<Timeline, String> {
    Ok(Arrangement::new(song)?.timeline())
}

pub(crate) fn edit_document(song: &SongDocument, request: Request) -> Result<Change, String> {
    Arrangement::new(song)?.edit(request)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SONG: &str = "// 🎼 Keep this comment\nsection() 4;\n// Keep this comment too\nending() 4;\n\
        track section() { motif(); }\ntrack motif() { C4@1 4 }\ntrack ending() { E4@1 4 }\n";

    fn apply_browser_edits(source: &str, edits: &[Edit]) -> String {
        let mut text: Vec<_> = source.encode_utf16().collect();
        for edit in edits.iter().rev() {
            text.splice(edit.start..edit.end, edit.text.encode_utf16());
        }
        String::from_utf16(&text).unwrap()
    }

    #[test]
    fn moves_a_whole_section_and_preserves_utf16_edits_and_sibling_timing() {
        let change = edit(
            SONG,
            Request::Move {
                placement: 0,
                beat: 2.5,
            },
        )
        .unwrap();
        assert_eq!(apply_browser_edits(SONG, &change.edits), change.source);
        assert!(change.source.contains("// 🎼 Keep this comment"));
        assert!(change.source.contains("// Keep this comment too"));
        let view = inspect(&change.source).unwrap();
        let section = view
            .placements
            .iter()
            .find(|clip| clip.id == change.placement)
            .unwrap();
        assert_eq!((section.name.as_str(), section.beat), ("section", 2.5));
        assert!(view.placements.iter().any(|clip| clip.name == "motif"
            && clip.parent == Some(section.id)
            && clip.beat == 2.5));
        assert!(
            view.placements
                .iter()
                .any(|clip| clip.name == "ending" && clip.beat == 4.0)
        );
        assert!(!view.phrases.iter().any(|item| item.name == "arrange_wait"));
    }

    #[test]
    fn places_an_existing_phrase_and_rejects_unknown_phrases_and_nested_moves() {
        let placed = edit(
            SONG,
            Request::Place {
                phrase: "motif()".into(),
                beat: 3.0,
            },
        )
        .unwrap();
        let view = inspect(&placed.source).unwrap();
        assert!(
            view.placements
                .iter()
                .any(|clip| clip.name == "motif" && clip.parent.is_none() && clip.beat == 3.0)
        );
        assert!(
            edit(
                SONG,
                Request::Place {
                    phrase: "unknown()".into(),
                    beat: 3.0
                }
            )
            .is_err()
        );
        let nested = inspect(SONG)
            .unwrap()
            .placements
            .into_iter()
            .find(|clip| clip.parent.is_some())
            .unwrap();
        assert!(!nested.editable);
        assert!(
            edit(
                SONG,
                Request::Move {
                    placement: nested.id,
                    beat: 3.0
                }
            )
            .is_err()
        );
    }

    #[test]
    fn identifies_the_new_call_when_an_identical_phrase_is_already_at_that_beat() {
        let source = "verse(); track verse() { C4 4 }";
        let edit = edit(
            source,
            Request::Place {
                phrase: "verse()".into(),
                beat: 0.0,
            },
        )
        .unwrap();
        assert_eq!(edit.placement, 1);
        assert_eq!(edit.timeline.placements.len(), 2);
        assert!(
            edit.timeline
                .placements
                .iter()
                .all(|clip| clip.name == "verse" && clip.beat == 0.0)
        );
    }

    #[test]
    fn blocks_moves_that_cross_a_global_write_or_change_the_sound_of_other_calls() {
        let song = "lead() 4; song.beatsPerMinute = 90; pad() 4; track lead() { C4 4 } track pad() { A3 4 }";
        assert!(
            edit(
                song,
                Request::Move {
                    placement: 0,
                    beat: 5.0
                }
            )
            .unwrap_err()
            .contains("scheduling block")
        );
        let song = "verse() 4; ending() 4; track verse() { song.beatsPerMinute = 100; C4 2 } track ending() { E4 2 }";
        assert!(
            edit(
                song,
                Request::Move {
                    placement: 0,
                    beat: 1.0
                }
            )
            .is_err()
        );
    }
}
