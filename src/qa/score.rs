use std::{collections::HashMap, sync::Arc};

use crate::{
    compiler::{EventKind, EventList, TrackCurve, TrackParameter},
    dsp::engine::{midi_to_frequency, note_to_midi},
    package::score_timing,
};

use super::{Finding, HarmonyRule, Kind, Level, Report, ScoreNote};

struct Note {
    start: f64,
    end: f64,
    settle: f64,
    release: f64,
    verified_oscillator: bool,
    base_hz: f64,
    automation_start: f64,
    bend: Option<Arc<TrackCurve>>,
    source: ScoreNote,
}

pub(super) struct Timeline {
    notes: Vec<Note>,
    earlier_end: Vec<f64>,
    seconds_per_beat: f64,
}

impl Timeline {
    pub fn build(score: &EventList) -> Result<Self, String> {
        let timing = score_timing(score)?;
        let automation: HashMap<_, _> = score
            .events
            .iter()
            .filter_map(|event| match &event.kind {
                EventKind::TrackAutomation { id, curves } => {
                    let bend = curves
                        .iter()
                        .find(|c| c.parameter == TrackParameter::PitchBend)?
                        .clone();
                    Some((*id, (event.time, Arc::new(bend))))
                }
                _ => None,
            })
            .collect();

        let mut notes: Vec<_> = score
            .events
            .iter()
            .filter_map(|event| {
                let EventKind::Note {
                    pitch,
                    gate,
                    instrument,
                    source_start,
                    source_end,
                    state,
                    ..
                } = &event.kind
                else {
                    return None;
                };
                let midi = note_to_midi(pitch)?;
                let tuning = state
                    .as_ref()
                    .map_or(timing.tuning_hz, |state| state.tuning_pitch);
                let (automation_start, bend) = state
                    .as_ref()
                    .and_then(|state| state.automation_route)
                    .and_then(|route| automation.get(&route).cloned())
                    .unzip();
                let start = timing.seconds_at(event.time);
                let end = start + timing.seconds_at(*gate);
                Some(Note {
                    start,
                    end,
                    settle: instrument.attack.unwrap_or(0.02).max(0.03),
                    release: instrument.release.unwrap_or(0.3).max(0.05),
                    // A preset may play pitched samples, percussion, or a layered voice.
                    // Its expected fundamental requires instrument-specific evidence.
                    verified_oscillator: matches!(
                        instrument.waveform.as_str(),
                        "sine" | "triangle"
                    ) && instrument.preset_ref.is_none()
                        && instrument.chip.is_none()
                        && instrument.voice.is_none()
                        && instrument.vibrato_depth.unwrap_or(0.0) == 0.0
                        && state
                            .as_ref()
                            .is_none_or(|state| state.effect_route.is_none()),
                    base_hz: midi_to_frequency(midi, tuning)
                        * (instrument.detune.unwrap_or(0.0) / 1200.0).exp2(),
                    automation_start: automation_start.unwrap_or(0.0),
                    bend,
                    source: ScoreNote {
                        beat: event.time,
                        pitch: pitch.clone(),
                        track: event.track_name.clone(),
                        source_start: *source_start,
                        source_end: *source_end,
                    },
                })
            })
            .collect();
        notes.sort_by(|a, b| a.start.total_cmp(&b.start));
        let earlier_end = notes
            .iter()
            .scan(0.0_f64, |end, note| {
                *end = end.max(note.end + note.release);
                Some(*end)
            })
            .collect();
        Ok(Self {
            notes,
            earlier_end,
            seconds_per_beat: timing.seconds_at(1.0),
        })
    }

    /// Only report long, unmodulated pairs whose score predicts an isolated
    /// close interval. Audibility and musical intent require listening.
    fn close_pairs(&self, report: &mut Report) {
        let mut previous_pairs = std::collections::HashSet::new();
        for (index, current) in self.notes.iter().enumerate() {
            if !current.verified_oscillator || current.bend.is_some() {
                continue;
            }
            let start = current.start + current.settle;
            let end = start + 0.25;
            if end > current.end {
                continue;
            }
            let first = self
                .earlier_end
                .partition_point(|&previous_end| previous_end <= start);
            if first >= index {
                continue;
            }
            let mut overlaps = self.notes[first..index]
                .iter()
                .filter(|note| note.end + note.release > start);
            let Some(other) = overlaps.next() else {
                continue;
            };
            if overlaps.next().is_some()
                || !other.verified_oscillator
                || other.bend.is_some()
                || start < other.start + other.settle
                || end > other.end
            {
                continue;
            }
            let mut end = current.end.min(other.end);
            if let Some(next) = self.notes.get(index + 1) {
                end = end.min(next.start);
            }
            if end - start < 0.25 {
                continue;
            }
            let cents = (1200.0 * (current.base_hz / other.base_hz).log2()).abs();
            if !(35.0..=120.0).contains(&cents) {
                continue;
            }
            let pair = (other.source.source_start, current.source.source_start);
            if !previous_pairs.insert(pair) {
                continue;
            }
            report.record(Finding {
                kind: Kind::CloseScorePitches,
                level: Level::ListenHere,
                start_seconds: start,
                end_seconds: end,
                channel: None,
                note: Some(current.source.clone()),
                detail: format!(
                    "The score overlaps {} and {} at {cents:.0} cents apart.",
                    other.source.pitch, current.source.pitch
                ),
            });
        }
    }

    pub fn expected(&self, start: f64, end: f64) -> Option<(f64, &ScoreNote)> {
        let first = self
            .earlier_end
            .partition_point(|&earlier| earlier <= start);
        let last = self.notes.partition_point(|note| note.start < end);
        let mut active = self
            .notes
            .get(first..last)?
            .iter()
            .filter(|note| note.end + note.release > start);
        let note = active.next()?;
        if active.next().is_some()
            || !note.verified_oscillator
            || start < note.start + note.settle
            || end > note.end
        {
            return None;
        }
        let at = |s: f64| {
            let beat = s / self.seconds_per_beat - note.automation_start;
            let bend = note
                .bend
                .as_ref()
                .and_then(|curve| curve.value_at(beat))
                .unwrap_or(0.0);
            note.base_hz * (bend / 12.0).exp2()
        };
        let mid = at((start + end) * 0.5);
        let first_hz = at(start);
        let last_hz = at(end);
        let moves_inside = note.bend.as_ref().is_some_and(|curve| {
            curve.points.iter().any(|[beat, semitones]| {
                let s = (beat + note.automation_start) * self.seconds_per_beat;
                s > start
                    && s < end
                    && (note.base_hz * (semitones / 12.0).exp2() / mid)
                        .log2()
                        .abs()
                        > 0.0025
            })
        });
        if moves_inside
            || (first_hz / mid).log2().abs() > 0.0025
            || (last_hz / mid).log2().abs() > 0.0025
        {
            return None;
        }
        Some((mid, &note.source))
    }
}

pub fn analyze_score(score: &EventList, rules: &[HarmonyRule]) -> Result<Report, String> {
    if rules.len() > 128
        || rules.iter().any(|rule| {
            !rule.start_beat.is_finite()
                || !rule.end_beat.is_finite()
                || rule.start_beat < 0.0
                || rule.end_beat <= rule.start_beat
                || rule.pitch_classes.is_empty()
                || rule.pitch_classes.iter().any(|&pitch| pitch >= 12)
        })
    {
        return Err(
            "Provide up to 128 valid beat ranges with allowed pitch classes from 0 through 11"
                .into(),
        );
    }

    let timeline = Timeline::build(score)?;
    let mut report = Report {
        score_notes: Some(timeline.notes.len()),
        harmony_rules: Some(rules.len()),
        ..Report::default()
    };
    let mut seen = std::collections::HashSet::new();
    for note in &timeline.notes {
        let Some(midi) = note_to_midi(&note.source.pitch) else {
            continue;
        };
        let pitch_class = midi.rem_euclid(12) as u8;
        for (index, rule) in rules.iter().enumerate() {
            let start = note.start.max(rule.start_beat * timeline.seconds_per_beat);
            let end = note.end.min(rule.end_beat * timeline.seconds_per_beat);
            if start < end
                && !rule.pitch_classes.contains(&pitch_class)
                && seen.insert((index, note.source.source_start, pitch_class))
            {
                report.record(Finding {
                    kind: Kind::HarmonyRule,
                    level: Level::Warning,
                    start_seconds: start,
                    end_seconds: end,
                    channel: None,
                    detail: format!(
                        "{} falls outside the allowed pitches for beats {}–{}.",
                        note.source.pitch, rule.start_beat, rule.end_beat
                    ),
                    note: Some(note.source.clone()),
                });
            }
        }
    }
    timeline.close_pairs(&mut report);
    report
        .findings
        .sort_by(|a, b| a.start_seconds.total_cmp(&b.start_seconds));
    Ok(report)
}
