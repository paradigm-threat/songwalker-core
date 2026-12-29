//! Sample-aligned automation of the song mix. Processors are prepared before playback.

use std::sync::Arc;

use super::{chorus::Chorus, compressor::Compressor, delay::Delay, reverb::Reverb};
use crate::compiler::{EventKind, EventList};

#[derive(Clone, Copy, PartialEq)]
enum Change {
    Gain(f64),
    Chorus(f64),
    DelayMix(f64),
    DelayTime(f64),
    DelayFeedback(f64),
    Reverb(f64),
    Compression(f64),
}

#[derive(Clone, Copy, PartialEq)]
struct TimedChange {
    frame: usize,
    change: Change,
}

#[derive(Clone)]
pub(super) struct Automation {
    changes: Arc<[TimedChange]>,
    next: usize,
    gain: f64,
    chorus: Option<Chorus>,
    delay: Option<Delay>,
    room: Option<Reverb>,
    compressor: Option<Compressor>,
    compression_enabled: bool,
}

impl Automation {
    pub(super) fn prepare(
        score: &EventList,
        rate: f64,
        reference_bpm: f64,
        host_room: bool,
    ) -> Option<Self> {
        let mut changes = Vec::new();
        let mut bpm = reference_bpm;
        let mut delay_beats = None;
        for event in &score.events {
            let EventKind::SongWrite { property, value } = &event.kind else {
                continue;
            };
            let change = match property.as_str() {
                "song.gain" => Change::Gain(*value),
                "song.chorusMix" => Change::Chorus(*value),
                "song.delayMix" => Change::DelayMix(*value),
                "song.delayBeats" => {
                    delay_beats = Some(*value);
                    Change::DelayTime((value * 60.0 / bpm).clamp(0.001, 2.0))
                }
                "song.delayFeedback" => Change::DelayFeedback(*value),
                "song.roomMix" if !host_room => Change::Reverb(*value),
                "song.compressorThreshold" => Change::Compression(*value),
                "song.beatsPerMinute" => {
                    bpm = *value;
                    let Some(beats) = delay_beats else { continue };
                    Change::DelayTime((beats * 60.0 / bpm).clamp(0.001, 2.0))
                }
                _ => continue,
            };
            changes.push(TimedChange {
                frame: (event.time * 60.0 / reference_bpm * rate) as usize,
                change,
            });
        }
        if changes.is_empty() {
            return None;
        }
        Some(Self {
            next: 0,
            gain: 1.0,
            chorus: changes
                .iter()
                .any(|entry| matches!(entry.change, Change::Chorus(_)))
                .then(|| Chorus::with_params(rate, 0.4, 0.0012, 0.0)),
            delay: changes
                .iter()
                .any(|entry| {
                    matches!(
                        entry.change,
                        Change::DelayMix(_) | Change::DelayTime(_) | Change::DelayFeedback(_)
                    )
                })
                .then(|| Delay::with_params(rate, 2.0, 0.25, 0.25, 0.0)),
            room: changes
                .iter()
                .any(|entry| matches!(entry.change, Change::Reverb(_)))
                .then(|| Reverb::with_params(rate, 0.5, 0.5, 0.0)),
            compressor: changes
                .iter()
                .any(|entry| matches!(entry.change, Change::Compression(_)))
                .then(|| Compressor::new(rate)),
            compression_enabled: false,
            changes: changes.into(),
        })
    }

    pub(super) fn matches(&self, other: &Self) -> bool {
        self.changes == other.changes
    }

    pub(super) fn tail_seconds(&self) -> f64 {
        if self
            .changes
            .iter()
            .any(|entry| matches!(entry.change, Change::DelayMix(value) if value > 0.0))
        {
            8.0
        } else if self
            .changes
            .iter()
            .any(|entry| matches!(entry.change, Change::Reverb(value) if value > 0.0))
        {
            1.5
        } else {
            0.0
        }
    }

    pub(super) fn advance(&mut self, frame: usize) -> Option<usize> {
        while let Some(entry) = self.changes.get(self.next) {
            if entry.frame > frame {
                return Some(entry.frame);
            }
            match entry.change {
                Change::Gain(value) => self.gain = value,
                Change::Chorus(value) => self.chorus.as_mut().unwrap().mix = value,
                Change::DelayMix(value) => self.delay.as_mut().unwrap().mix = value,
                Change::DelayTime(value) => self.delay.as_mut().unwrap().delay_time = value,
                Change::DelayFeedback(value) => self.delay.as_mut().unwrap().feedback = value,
                Change::Reverb(value) => self.room.as_mut().unwrap().mix = value,
                Change::Compression(value) => {
                    self.compression_enabled = true;
                    self.compressor.as_mut().unwrap().threshold = value;
                }
            }
            self.next += 1;
        }
        None
    }

    pub(super) fn process(&mut self, mut frame: (f64, f64)) -> (f64, f64) {
        if let Some(chorus) = self.chorus.as_mut().filter(|chorus| chorus.mix > 0.0) {
            let (left, right) = chorus.process(frame.0 as f32, frame.1 as f32);
            frame = (left.into(), right.into());
        }
        if let Some(delay) = self.delay.as_mut().filter(|delay| delay.mix > 0.0) {
            let (left, right) = delay.process(frame.0 as f32, frame.1 as f32);
            frame = (left.into(), right.into());
        }
        if let Some(room) = self.room.as_mut().filter(|room| room.mix > 0.0) {
            let (left, right) = room.process(frame.0 as f32, frame.1 as f32);
            frame = (left.into(), right.into());
        }
        if let Some(compressor) = self
            .compressor
            .as_mut()
            .filter(|_| self.compression_enabled)
        {
            let (left, right) = compressor.process(frame.0 as f32, frame.1 as f32);
            frame = (left.into(), right.into());
        }
        (frame.0 * self.gain, frame.1 * self.gain)
    }

    pub(super) fn reset(&mut self) {
        self.next = 0;
        self.gain = 1.0;
        self.compression_enabled = false;
        if let Some(chorus) = &mut self.chorus {
            chorus.clear();
            chorus.mix = 0.0;
        }
        if let Some(delay) = &mut self.delay {
            delay.clear();
            delay.delay_time = 0.25;
            delay.feedback = 0.25;
            delay.mix = 0.0;
        }
        if let Some(room) = &mut self.room {
            room.clear();
            room.mix = 0.0;
        }
        if let Some(compressor) = &mut self.compressor {
            compressor.clear();
        }
    }
}
