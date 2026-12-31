use super::{RegisteredPreset, ScheduledNote, VoiceRoute};
use crate::compiler::EditorPlacement;
use crate::dsp::phrase::Engine;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Key {
    placement: Option<usize>,
    binding: Option<usize>,
    preset: usize,
}

#[derive(Clone, Copy, Debug)]
enum Action {
    Enter,
    Stop(u8),
    Start {
        pitch: u8,
        velocity: f32,
        release: usize,
        route: VoiceRoute,
        gain: f64,
    },
}

#[derive(Clone, Copy, Debug)]
struct Event {
    frame: usize,
    lane: usize,
    action: Action,
}

#[derive(Debug)]
struct LaneSpec {
    parent: Option<usize>,
    preset: usize,
}

#[derive(Debug, Default)]
struct Plan {
    events: Vec<Event>,
    lanes: Vec<LaneSpec>,
    presets: Vec<Arc<RegisteredPreset>>,
    sample_rate: f64,
}

#[derive(Clone, Debug)]
struct Lane {
    engine: Engine,
    started_at: usize,
    notes: Vec<(u8, usize)>,
    route: VoiceRoute,
    gain: f64,
}

#[derive(Clone, Debug, Default)]
pub(super) struct PhraseSchedule {
    plan: Arc<Plan>,
    next: usize,
    lanes: Vec<Option<Lane>>,
    active: Vec<usize>,
}

fn lane_for(
    key: Key,
    placements: &[EditorPlacement],
    ids: &mut HashMap<Key, usize>,
    plan: &mut Plan,
    samples_per_beat: f64,
) -> usize {
    if let Some(index) = ids.get(&key) {
        return *index;
    }
    let place = key.placement.and_then(|id| placements.get(id));
    let parent = place.map(|place| {
        lane_for(
            Key { placement: place.parent, ..key },
            placements,
            ids,
            plan,
            samples_per_beat,
        )
    });
    let index = plan.lanes.len();
    ids.insert(key, index);
    plan.lanes.push(LaneSpec { parent, preset: key.preset });
    plan.events.push(Event {
        frame: place.map_or(0, |place| (place.beat * samples_per_beat) as usize),
        lane: index,
        action: Action::Enter,
    });
    index
}

impl PhraseSchedule {
    pub(super) fn new(
        notes: &[ScheduledNote],
        registry: &HashMap<String, Arc<RegisteredPreset>>,
        placements: &[EditorPlacement],
        samples_per_beat: f64,
        sample_rate: f64,
    ) -> Self {
        let mut plan = Plan { sample_rate, ..Default::default() };
        let mut ids = HashMap::new();
        let mut preset_ids = HashMap::new();
        let mut used = HashSet::new();
        for note in notes {
            let Some(name) = note.instrument.preset_ref.as_deref() else { continue };
            let Some(preset) = registry.get(name) else { continue };
            if note.instrument.waveform == "silence" || !matches!(preset.as_ref(), RegisteredPreset::Phrase(_)) {
                continue;
            }
            let preset_id = *preset_ids.entry(name.to_owned()).or_insert_with(|| {
                plan.presets.push(preset.clone());
                plan.presets.len() - 1
            });
            let pitch = super::note_to_midi_from_freq(note.frequency, note.tuning_pitch);
            let key = Key {
                placement: note.route.placement,
                binding: note.route.instrument,
                preset: preset_id,
            };
            let lane = lane_for(key, placements, &mut ids, &mut plan, samples_per_beat);
            let release = note.release_sample.max(note.start_sample.saturating_add(1));
            plan.events.push(Event {
                frame: note.start_sample,
                lane,
                action: Action::Start { pitch, velocity: note.velocity as f32, release, route: note.route, gain: note.gain },
            });
            if used.insert((lane, release, pitch)) {
                plan.events.push(Event { frame: release, lane, action: Action::Stop(pitch) });
            }
        }
        plan.events.sort_by_key(|event| {
            let order = match event.action { Action::Enter => 0, Action::Stop(_) => 1, Action::Start { .. } => 2 };
            (event.frame, order, event.lane)
        });
        let lanes = vec![None; plan.lanes.len()];
        Self { plan: Arc::new(plan), lanes, next: 0, active: Vec::new() }
    }

    pub(super) fn reset(&self) -> Self {
        Self { plan: self.plan.clone(), lanes: vec![None; self.lanes.len()], next: 0, active: Vec::new() }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.plan.events.is_empty()
    }

    pub(super) fn frame(&mut self, at: usize, mut mix: impl FnMut(VoiceRoute, f64)) {
        while let Some(event) = self.plan.events.get(self.next).filter(|event| event.frame <= at).copied() {
            self.next += 1;
            match event.action {
                Action::Enter => {
                    let spec = &self.plan.lanes[event.lane];
                    let engine = spec.parent.and_then(|parent| self.lanes[parent].as_ref())
                        .map(|parent| parent.engine.fork())
                        .unwrap_or_else(|| {
                            let RegisteredPreset::Phrase(source) = self.plan.presets[spec.preset].as_ref() else { unreachable!() };
                            source.clone()
                        });
                    self.lanes[event.lane] = Some(Lane { engine, started_at: event.frame, notes: Vec::new(), route: VoiceRoute::default(), gain: 0.0 });
                }
                Action::Stop(pitch) => {
                    let Some(lane) = self.lanes[event.lane].as_mut() else { continue };
                    lane.notes.retain(|&(key, release)| key != pitch || release > at);
                    if !lane.notes.iter().any(|&(key, _)| key == pitch) {
                        lane.engine.note_off(pitch);
                    }
                }
                Action::Start { pitch, velocity, release, route, gain } => {
                    let Some(lane) = self.lanes[event.lane].as_mut() else { continue };
                    if !self.active.contains(&event.lane) { self.active.push(event.lane); }
                    lane.engine.align_source_clock((event.frame - lane.started_at) as f64 / self.plan.sample_rate);
                    lane.engine.slide_from_overlap(lane.notes.last().map(|&(_, end)| end.saturating_sub(at)));
                    lane.notes.push((pitch, release));
                    lane.engine.note_on(pitch, velocity);
                    lane.route = route;
                    lane.gain = gain;
                }
            }
        }
        self.active.retain(|&index| {
            let Some(lane) = self.lanes[index].as_mut() else { return false };
            if !lane.engine.sounding() { return false; }
            let mut sample = [0.0];
            lane.engine.render(&mut sample);
            mix(lane.route, f64::from(sample[0]) * lane.gain);
            true
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::phrase::{Config, PitchFrame};

    #[test]
    fn authored_calls_share_a_binding_but_have_distinct_placements() {
        let program = crate::parse(r#"
            const sample = loadPreset("local/phrase");
            song.instrument = sample;
            A4@1
            phrase();
            phrase();
            track phrase() { A4@1 }
        "#).unwrap();
        let editor = crate::compiler::compile_for_editor(&program).unwrap();
        let notes = editor.score.events.iter().zip(&editor.origins)
            .filter_map(|(event, origin)| matches!(event.kind, crate::compiler::EventKind::Note { .. }).then_some(origin))
            .collect::<Vec<_>>();
        assert_eq!(notes.len(), 3);
        assert!(notes.iter().all(|note| note.instrument.is_some() && note.instrument == notes[0].instrument));
        assert_eq!(notes[0].placement, None);
        assert!(notes[1].placement.is_some() && notes[2].placement.is_some());
        assert_ne!(notes[1].placement, notes[2].placement);
    }

    #[test]
    fn repeated_parallel_calls_copy_root_position_and_advance_independently() {
        let mut source = Engine::new(vec![0.3; 22_050], vec![PitchFrame { at: 0.0, hz: 440.0, reference_hz: None }], Config {
            polyphony: 1, slide_ms: 25.0, overlap_slide: false, follow_source_clock: false, restart_on_note: false, loop_source: false,
            auto_tune: Default::default(), pitch_offset_cents: 0.0, retune_ms: None, unpitched_root: None,
            correction: 1.0, expression: 1.0, tuning: 440.0, unvoiced_gain: 1.0, speed: 1.0,
            attack_ms: 0.0, release_ms: 0.0, velocity_response: 0.0,
        }).unwrap();
        source.at_output_rate(22_050.0);
        let note = |frame, lane| Event {
            frame, lane,
            action: Action::Start {
                pitch: 69, velocity: 1.0, release: 512, route: VoiceRoute::default(), gain: 1.0,
            },
        };
        let enter = |frame, lane| Event { frame, lane, action: Action::Enter };
        let plan = Plan {
            events: vec![enter(0, 0), note(0, 0), enter(128, 1), enter(128, 2), note(128, 1),
                note(192, 2), enter(256, 3), note(256, 3)],
            lanes: vec![LaneSpec { parent: None, preset: 0 }, LaneSpec { parent: Some(0), preset: 0 },
                LaneSpec { parent: Some(0), preset: 0 }, LaneSpec { parent: Some(0), preset: 0 }],
            presets: vec![Arc::new(RegisteredPreset::Phrase(source))],
            sample_rate: 22_050.0,
        };
        let mut schedule = PhraseSchedule { plan: Arc::new(plan), lanes: vec![None; 4], ..Default::default() };
        for frame in 0..=256 {
            schedule.frame(frame, |_, _| {});
        }
        let positions = |schedule: &PhraseSchedule| {
            schedule.lanes.iter().map(|lane| lane.as_ref().unwrap().engine.source_position()).collect::<Vec<_>>()
        };
        assert_eq!(positions(&schedule), vec![257.0, 257.0, 193.0, 257.0]);
        let mut replay = schedule.reset();
        for frame in 0..=256 {
            replay.frame(frame, |_, _| {});
        }
        assert_eq!(positions(&schedule), positions(&replay));
    }
}
