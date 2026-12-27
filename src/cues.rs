//! Musical cue metadata for playback clients. Times come from the validated score clock.

use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;

use crate::{
    compiler::EventKind,
    dsp::engine::note_to_midi,
    package::{SongPackage, score_timing},
};

#[derive(Debug, Clone, Serialize)]
pub struct Timeline {
    pub version: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub beat_ms: Option<u32>,
    pub cues: Vec<Cue>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Cue {
    pub starts_at_ms: u64,
    pub chord_root: Option<u8>,
    pub held_tone: bool,
    pub phrase: u32,
}

pub fn timeline(
    package: &SongPackage,
    chord_track: &str,
    held_track: Option<&str>,
) -> Result<Timeline, String> {
    let score = package.score();
    let timing = score_timing(score)?;
    let milliseconds = |beat| (timing.seconds_at(beat) * 1000.0).round() as u64;
    let mut chords = BTreeMap::new();
    let mut held = BTreeMap::<u64, i32>::new();
    let mut found_held_track = false;
    for event in &score.events {
        let EventKind::Note {
            pitch,
            velocity,
            gate,
            ..
        } = &event.kind
        else {
            continue;
        };
        if *velocity <= 0.0 || *gate <= 0.0 {
            continue;
        }
        let Some(track) = event.track_name.as_deref() else {
            continue;
        };
        let start = milliseconds(event.time);
        if track == chord_track {
            let pitch = note_to_midi(pitch)
                .ok_or("Invalid cue pitch")?
                .rem_euclid(12) as u8;
            if chords
                .insert(start, pitch)
                .is_some_and(|existing| existing != pitch)
            {
                return Err(format!(
                    "Multiple chord roots at {start} ms in '{chord_track}'"
                ));
            }
        }
        if Some(track) == held_track {
            found_held_track = true;
            let end = milliseconds(event.time + gate);
            if end > start {
                *held.entry(start).or_default() += 1;
                *held.entry(end).or_default() -= 1;
            }
        }
    }
    if chords.is_empty() || (held_track.is_some() && !found_held_track) {
        return Err("Missing notes in the selected Songwalker cue tracks".into());
    }
    let boundaries: BTreeSet<_> = chords.keys().chain(held.keys()).copied().collect();
    if boundaries.len() > 128 {
        return Err("The Music cue timeline supports at most 128 boundaries".into());
    }
    let mut phrase = 0;
    let mut root = None;
    let mut sounding = 0;
    let cues = boundaries
        .into_iter()
        .map(|starts_at_ms| {
            if let Some(pitch) = chords.get(&starts_at_ms) {
                root = Some(*pitch);
                phrase += 1;
            }
            sounding += held.get(&starts_at_ms).copied().unwrap_or_default();
            Cue {
                starts_at_ms,
                chord_root: root,
                held_tone: sounding > 0,
                phrase,
            }
        })
        .collect();
    let beat = milliseconds(1.0) as u32;
    Ok(Timeline {
        version: 1,
        beat_ms: (250..=10_000).contains(&beat).then_some(beat),
        cues,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cue_boundaries_share_the_audio_clock() {
        let package = SongPackage::compile("track.beatsPerMinute = 40; floor(); held(); track floor() { D3 2\n F3 2 } track held() { A3@3 4 }").unwrap();
        let timeline = timeline(&package, "floor", Some("held")).unwrap();
        assert_eq!(timeline.beat_ms, Some(1500));
        assert_eq!(timeline.cues[1].starts_at_ms, 3000);
        assert_eq!(timeline.cues[1].chord_root, Some(5));
        assert!(timeline.cues[1].held_tone);
        assert_eq!(timeline.cues[2].starts_at_ms, 4500);
        assert!(!timeline.cues[2].held_tone);
    }
}
