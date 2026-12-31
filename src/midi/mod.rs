//! MIDI 1.0 file interchange. Imported scripts use a 120 BPM reference clock
//! for audible time. The conductor map in the source records musical ticks
//! for export, including notes that cross tempo boundaries.
use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    fmt::Write,
};

use midly::{
    Format, Header, MetaMessage, MidiMessage, PitchBend, Smf, Timing, TrackEvent, TrackEventKind,
    num::{u4, u7, u15, u24, u28},
};
use serde::{Deserialize, Serialize};

use crate::{
    compiler::{EventKind, EventList, compile_strict},
    dsp::engine::note_to_midi,
    package::score_timing,
    parse,
};

pub const MAX_MIDI_BYTES: usize = 4 * 1024 * 1024;
const MAX_SOURCE_BYTES: usize = 256 * 1024;
const MAX_TRACKS: usize = 128;
const MAX_EVENTS: usize = 50_000;
const DEFAULT_TEMPO: u32 = 500_000;
const META_PREFIX: &str = "// songwalker-midi-v1 ";
const DEFAULT_PPQ: u16 = 960;

#[derive(Debug, Serialize)]
pub struct Import {
    pub source: String,
    pub notes: usize,
    pub tempo_changes: usize,
    pub warnings: Vec<String>,
}

#[derive(Debug)]
pub struct Export {
    pub bytes: Vec<u8>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct HeaderData {
    ppq: u16,
    tracks: Vec<TrackData>,
    lanes: Vec<Lane>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct TrackData {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    events: Vec<(u64, Stored)>,
    #[serde(default, skip_serializing_if = "is_zero")]
    end_tick: u64,
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
struct Lane {
    track: usize,
    channel: u8,
}

impl Lane {
    fn name(self) -> String {
        format!("midi_t{}_c{}", self.track + 1, self.channel + 1)
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Stored {
    Tempo(u32),
    Meter(u8, u8, u8, u8),
    Key(i8, bool),
    Program(u8, u8),
    Control(u8, u8, u8),
    Bend(u8, u16),
    Pressure(u8, u8),
    PolyPressure(u8, u8, u8),
}

#[derive(Debug)]
struct ClockPoint {
    tick: u64,
    elapsed: f64,
    micros: u32,
}

struct Clock {
    ppq: u16,
    points: Vec<ClockPoint>,
}

impl Clock {
    fn new(header: &HeaderData) -> Result<Self, String> {
        if !(1..=0x7fff).contains(&header.ppq) {
            return Err("MIDI requires a positive tick division".into());
        }
        let mut tempos = BTreeMap::from([(0, DEFAULT_TEMPO)]);
        for (tick, event) in header.tracks.iter().flat_map(|track| &track.events) {
            if let Stored::Tempo(micros) = event {
                if !(1..=0xff_ffff).contains(micros) {
                    return Err("Invalid MIDI tempo".into());
                }
                tempos.insert(*tick, *micros);
            }
        }
        let mut points = Vec::with_capacity(tempos.len());
        let mut previous = ClockPoint {
            tick: 0,
            elapsed: 0.0,
            micros: DEFAULT_TEMPO,
        };
        for (tick, micros) in tempos {
            let elapsed = previous.elapsed
                + (tick - previous.tick) as f64 * f64::from(previous.micros)
                    / f64::from(header.ppq)
                    / 1_000_000.0;
            previous = ClockPoint {
                tick,
                elapsed,
                micros,
            };
            points.push(ClockPoint {
                tick,
                elapsed,
                micros,
            });
        }
        Ok(Self {
            ppq: header.ppq,
            points,
        })
    }

    fn seconds(&self, tick: u64) -> f64 {
        let point = &self.points[self.points.partition_point(|p| p.tick <= tick) - 1];
        point.elapsed
            + (tick - point.tick) as f64 * f64::from(point.micros)
                / f64::from(self.ppq)
                / 1_000_000.0
    }

    fn ticks(&self, seconds: f64) -> Result<u64, String> {
        if !seconds.is_finite() || seconds < 0.0 {
            return Err("MIDI export requires finite nonnegative note times".into());
        }
        let point = &self.points[self.points.partition_point(|p| p.elapsed <= seconds) - 1];
        let relative = ((seconds - point.elapsed) * f64::from(self.ppq) * 1_000_000.0
            / f64::from(point.micros))
        .round();
        if relative >= u64::MAX as f64 {
            return Err("MIDI export timing is too long".into());
        }
        point
            .tick
            .checked_add(relative as u64)
            .ok_or_else(|| "MIDI export timing is too long".into())
    }
}

#[derive(Clone, Copy, Debug)]
struct Note {
    start: u64,
    end: u64,
    key: u8,
    velocity: u8,
}

type NotesByLane = BTreeMap<(usize, u8), Vec<Note>>;

pub fn import(bytes: &[u8]) -> Result<Import, String> {
    if bytes.len() > MAX_MIDI_BYTES {
        return Err("MIDI files are limited to 4 MiB".into());
    }
    if !bytes.starts_with(b"MThd") {
        return Err("Expected a Standard MIDI File with an MThd header".into());
    }
    let smf = Smf::parse(bytes).map_err(|err| format!("Invalid MIDI file: {err}"))?;
    if smf.header.format == Format::Sequential {
        return Err("MIDI Type 2 has independent sequences. Export each sequence as a Type 0 or Type 1 file.".into());
    }
    let Timing::Metrical(ppq) = smf.header.timing else {
        return Err("SMPTE timing is unsupported. Export with ticks per quarter note.".into());
    };
    if smf.header.format == Format::SingleTrack && smf.tracks.len() != 1 {
        return Err("MIDI Type 0 requires one track.".into());
    }
    if smf.tracks.is_empty()
        || smf.tracks.len() > MAX_TRACKS
        || smf.tracks.iter().map(Vec::len).sum::<usize>() > MAX_EVENTS
    {
        return Err("MIDI requires 1–128 tracks and at most 50,000 events".into());
    }

    let mut notes = NotesByLane::new();
    let mut header = HeaderData {
        ppq: ppq.as_int(),
        tracks: Vec::new(),
        lanes: Vec::new(),
    };
    let mut skipped = 0;
    let mut unmatched = 0;
    for (track_index, track) in smf.tracks.iter().enumerate() {
        let mut metadata = TrackData::default();
        let mut active: HashMap<(u8, u8), VecDeque<(u64, u8)>> = HashMap::new();
        let mut tick = 0_u64;
        for event in track {
            tick += u64::from(event.delta.as_int());
            match event.kind {
                TrackEventKind::Midi { channel, message } => {
                    let channel = channel.as_int();
                    let stored = match message {
                        MidiMessage::NoteOn { key, vel } if vel.as_int() > 0 => {
                            active
                                .entry((channel, key.as_int()))
                                .or_default()
                                .push_back((tick, vel.as_int()));
                            None
                        }
                        MidiMessage::NoteOn { key, .. } | MidiMessage::NoteOff { key, .. } => {
                            let key = key.as_int();
                            if let Some((start, velocity)) = active
                                .get_mut(&(channel, key))
                                .and_then(VecDeque::pop_front)
                            {
                                notes.entry((track_index, channel)).or_default().push(Note {
                                    start,
                                    end: tick,
                                    key,
                                    velocity,
                                });
                            } else {
                                unmatched += 1;
                            }
                            None
                        }
                        MidiMessage::ProgramChange { program } => {
                            Some(Stored::Program(channel, program.as_int()))
                        }
                        MidiMessage::Controller { controller, value } => Some(Stored::Control(
                            channel,
                            controller.as_int(),
                            value.as_int(),
                        )),
                        MidiMessage::PitchBend { bend } => {
                            Some(Stored::Bend(channel, bend.0.as_int()))
                        }
                        MidiMessage::ChannelAftertouch { vel } => {
                            Some(Stored::Pressure(channel, vel.as_int()))
                        }
                        MidiMessage::Aftertouch { key, vel } => {
                            Some(Stored::PolyPressure(channel, key.as_int(), vel.as_int()))
                        }
                    };
                    if let Some(stored) = stored {
                        metadata.events.push((tick, stored));
                    }
                }
                TrackEventKind::Meta(MetaMessage::Tempo(micros)) => {
                    metadata.events.push((tick, Stored::Tempo(micros.as_int())))
                }
                TrackEventKind::Meta(MetaMessage::TimeSignature(n, d, clocks, subdivision)) => {
                    metadata
                        .events
                        .push((tick, Stored::Meter(n, d, clocks, subdivision)))
                }
                TrackEventKind::Meta(MetaMessage::KeySignature(key, minor)) => {
                    metadata.events.push((tick, Stored::Key(key, minor)))
                }
                TrackEventKind::Meta(MetaMessage::TrackName(name)) => {
                    metadata.name = Some(String::from_utf8_lossy(name).into_owned());
                }
                TrackEventKind::Meta(MetaMessage::EndOfTrack) => {}
                _ => skipped += 1,
            }
        }
        unmatched += active.values().map(VecDeque::len).sum::<usize>();
        metadata.end_tick = tick;
        header.tracks.push(metadata);
    }
    if unmatched != 0 {
        return Err(format!(
            "This MIDI file has {unmatched} unmatched note starts or ends. Repair the notes before importing."
        ));
    }
    if notes.is_empty() {
        return Err("The MIDI file contains no complete notes".into());
    }

    header.lanes.extend(
        notes
            .keys()
            .map(|&(track, channel)| Lane { track, channel }),
    );
    let clock = Clock::new(&header)?;
    let mut source = String::from(
        "// Imported MIDI. The editor uses a 120 BPM reference grid for audible timing.\n",
    );
    source.push_str(
        "// The original conductor and channel data below are used when exporting MIDI.\n",
    );
    writeln!(
        source,
        "{META_PREFIX}{}\nsong.beatsPerMinute = 120;",
        serde_json::to_string(&header).map_err(|e| e.to_string())?
    )
    .unwrap();
    for lane in &header.lanes {
        writeln!(source, "{}();", lane.name()).unwrap();
    }
    let finish = header
        .tracks
        .iter()
        .map(|track| track.end_tick)
        .max()
        .unwrap_or(0);
    if finish > 0 {
        writeln!(source, "{:.12};", clock.seconds(finish) * 2.0).unwrap();
    }

    let mut count = 0;
    for ((track, channel), mut lane) in notes {
        lane.sort_by_key(|note| (note.start, note.key, note.end));
        let name = Lane { track, channel }.name();
        if let Some(label) = &header.tracks[track].name {
            let label: String = label
                .chars()
                .filter(|ch| !ch.is_control())
                .take(80)
                .collect();
            writeln!(source, "\n// {label}").unwrap();
        }
        writeln!(source, "\ntrack {name}() {{").unwrap();
        let instrument = if channel == 9 {
            "Oscillator({type:'triangle', attack:0.002, decay:0.06, sustain:0.0, release:0.04, gain:0.12})"
        } else {
            "Oscillator({type:'sine', attack:0.005, release:0.04, gain:0.16})"
        };
        writeln!(source, "    track.instrument = {instrument};").unwrap();
        let mut last = 0;
        for note in lane {
            let at = clock.seconds(note.start);
            if note.start != last {
                writeln!(source, "    {:.12};", (at - clock.seconds(last)) * 2.0).unwrap();
            }
            let gate = (clock.seconds(note.end) - at) * 2.0;
            writeln!(
                source,
                "    {}*{}@{gate:.12};",
                pitch_name(note.key),
                note.velocity
            )
            .unwrap();
            last = note.start;
            count += 1;
            if source.len() > MAX_SOURCE_BYTES {
                return Err("This MIDI file exceeds the 256 KiB editable source limit. Import a shorter selection.".into());
            }
        }
        source.push_str("}\n");
    }

    let program = parse(&source).map_err(|err| err.to_string())?;
    compile_strict(&program)?;
    let mut warnings = vec!["Songwalker playback uses basic synths. MIDI program, controller and bend messages are retained for export.".into()];
    if skipped > 0 {
        warnings.push(format!(
            "{skipped} events outside the supported MIDI import set were omitted."
        ));
    }
    if clock.points.len() > 1 {
        warnings.push("Original tempo changes are retained for MIDI export. The editor ruler uses a 120 BPM reference grid.".into());
    }
    let tempo_changes = header
        .tracks
        .iter()
        .flat_map(|track| &track.events)
        .filter(|(_, event)| matches!(event, Stored::Tempo(_)))
        .count();
    Ok(Import {
        source,
        notes: count,
        tempo_changes,
        warnings,
    })
}

fn pitch_name(key: u8) -> String {
    const NAMES: [&str; 12] = [
        "C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B",
    ];
    format!(
        "{}{}",
        NAMES[usize::from(key % 12)],
        i16::from(key / 12) - 1
    )
}

pub fn export(source: &str) -> Result<Export, String> {
    let program = parse(source).map_err(|err| err.to_string())?;
    if program
        .statements
        .iter()
        .any(|statement| matches!(statement, crate::ast::Statement::When { .. }))
    {
        return Err("State-driven songs need a finite performance before MIDI export.".into());
    }
    let score = compile_strict(&program)?;
    export_score(source, &score)
}

pub(crate) fn export_score(source: &str, score: &EventList) -> Result<Export, String> {
    let timing = score_timing(score)?;
    let mut conductors = source
        .lines()
        .filter_map(|line| line.strip_prefix(META_PREFIX));
    let conductor = conductors.next();
    if conductors.next().is_some() {
        return Err(
            "The song contains several MIDI conductor maps. Keep one map before exporting.".into(),
        );
    }
    let header = match conductor {
        Some(text) => serde_json::from_str::<HeaderData>(text)
            .map_err(|err| format!("Invalid MIDI export metadata: {err}"))?,
        None => HeaderData {
            ppq: DEFAULT_PPQ,
            tracks: vec![TrackData {
                name: Some("Conductor".into()),
                events: vec![(0, Stored::Tempo((60_000_000.0 / timing.bpm).round() as u32))],
                end_tick: 0,
            }],
            lanes: Vec::new(),
        },
    };
    if header.tracks.is_empty()
        || header.tracks.len() > MAX_TRACKS
        || header.lanes.len() > MAX_TRACKS * 16
        || header.tracks.iter().map(|t| t.events.len()).sum::<usize>() > MAX_EVENTS
    {
        return Err("MIDI export metadata exceeds the track or event limit".into());
    }
    if header.tracks.iter().any(|track| {
        track
            .events
            .iter()
            .any(|(tick, _)| *tick > u64::from(u32::MAX))
    }) {
        return Err("MIDI event time is outside the supported range".into());
    }
    let clock = Clock::new(&header)?;
    let mut channels = [false; 16];
    channels[9] = true;
    let mut lanes = HashMap::<String, Lane>::new();
    for &lane in &header.lanes {
        if lane.track >= header.tracks.len() || lane.channel >= 16 {
            return Err("MIDI export metadata contains an invalid track or channel".into());
        }
        channels[lane.channel as usize] = true;
        lanes.insert(lane.name(), lane);
    }
    let mut output = Vec::with_capacity(header.tracks.len());
    for track in &header.tracks {
        let mut events = Vec::new();
        if let Some(name) = &track.name {
            events.push((
                0,
                0,
                TrackEventKind::Meta(MetaMessage::TrackName(name.as_bytes())),
            ));
        }
        for &(tick, event) in &track.events {
            if let Some(channel) = event.channel() {
                if channel >= 16 {
                    return Err("Invalid MIDI channel in the export metadata".into());
                }
                channels[channel as usize] = true;
            }
            events.push((tick, 1, event.encode()?));
        }
        output.push(events);
    }

    let mut note_count = 0;
    let mut warnings = Vec::new();
    let mut last_end_by_key = HashMap::<(usize, u8, u8), u64>::new();
    let mut ambiguous_overlap = false;
    let mut native_effects = false;
    let mut used_tuning = false;
    for event in &score.events {
        let EventKind::Note {
            pitch,
            velocity,
            gate,
            state,
            instrument,
            ..
        } = &event.kind
        else {
            if matches!(
                event.kind,
                EventKind::TrackAutomation { .. } | EventKind::EffectRoute { .. }
            ) {
                native_effects = true;
            }
            continue;
        };
        let Some(key) = note_to_midi(pitch)
            .and_then(|n| u8::try_from(n).ok())
            .filter(|&n| n < 128)
        else {
            // Unpitched spoken cues have no MIDI note.
            native_effects = true;
            continue;
        };
        if *velocity <= 0.0 {
            continue;
        }
        if (state.as_ref().map_or(timing.tuning_hz, |n| n.tuning_pitch) - 440.0).abs() > 0.001 {
            used_tuning = true;
        }
        native_effects |= instrument.voice.is_some() || instrument.chip.is_some();
        let name = event.track_name.as_deref().unwrap_or("Song");
        let lane = if let Some(lane) = lanes.get(name) {
            *lane
        } else {
            let channel = channels
                .iter()
                .position(|used| !used)
                .ok_or("This score needs more MIDI channels. Export a smaller selection.")?;
            if output.len() >= MAX_TRACKS {
                return Err("MIDI export supports up to 128 tracks".into());
            }
            channels[channel] = true;
            let lane = Lane {
                track: output.len(),
                channel: channel as u8,
            };
            output.push(vec![(
                0,
                0,
                TrackEventKind::Meta(MetaMessage::TrackName(name.as_bytes())),
            )]);
            lanes.insert(name.to_owned(), lane);
            lane
        };
        let start = clock.ticks(timing.seconds_at(event.time))?;
        let end = clock.ticks(timing.seconds_at(event.time + gate))?;
        let binding = (lane.track, lane.channel, key);
        if last_end_by_key
            .get(&binding)
            .is_some_and(|&prior| prior > start)
        {
            ambiguous_overlap = true;
        }
        last_end_by_key
            .entry(binding)
            .and_modify(|e| *e = (*e).max(end))
            .or_insert(end);
        let channel = u4::new(lane.channel);
        let key = u7::new(key);
        let velocity = u7::new(velocity.round().clamp(1.0, 127.0) as u8);
        output[lane.track].push((
            start,
            3,
            TrackEventKind::Midi {
                channel,
                message: MidiMessage::NoteOn { key, vel: velocity },
            },
        ));
        output[lane.track].push((
            end,
            if end == start { 4 } else { 2 },
            TrackEventKind::Midi {
                channel,
                message: MidiMessage::NoteOff {
                    key,
                    vel: u7::new(0),
                },
            },
        ));
        note_count += 1;
    }
    if note_count == 0 {
        return Err("There are no pitched notes to export to MIDI.".into());
    }
    if ambiguous_overlap {
        warnings.push("Some overlapping notes share a MIDI pitch and channel. Other players may pair their note ends differently.".into());
    }
    if native_effects {
        warnings.push("Songwalker voice, chip, effects and authored automation settings require the Songwalker source or a WAV render.".into());
    }
    if used_tuning {
        warnings.push(
            "MIDI exports note numbers. Use a WAV render to preserve the authored tuning.".into(),
        );
    }
    let tracks = output
        .into_iter()
        .enumerate()
        .map(|(index, events)| {
            let end_tick = header.tracks.get(index).map_or(0, |track| track.end_tick);
            encode_track(events, end_tick)
        })
        .collect::<Result<_, _>>()?;
    let smf = Smf {
        header: Header::new(Format::Parallel, Timing::Metrical(u15::new(header.ppq))),
        tracks,
    };
    let mut bytes = Vec::new();
    smf.write_std(&mut bytes)
        .map_err(|err| format!("MIDI export failed: {err}"))?;
    Ok(Export { bytes, warnings })
}

fn encode_track(
    mut events: Vec<(u64, u8, TrackEventKind<'_>)>,
    end_tick: u64,
) -> Result<Vec<TrackEvent<'_>>, String> {
    events.sort_by_key(|(tick, priority, _)| (*tick, *priority));
    let mut track = Vec::with_capacity(events.len() + 1);
    let mut last = 0;
    for (tick, _, kind) in events {
        let delta = tick - last;
        if delta > 0x0fff_ffff {
            return Err("A MIDI event gap exceeds the file format limit".into());
        }
        track.push(TrackEvent {
            delta: u28::new(delta as u32),
            kind,
        });
        last = tick;
    }
    let tail = end_tick.saturating_sub(last);
    if tail > 0x0fff_ffff {
        return Err("The MIDI track end exceeds the file format limit".into());
    }
    track.push(TrackEvent {
        delta: u28::new(tail as u32),
        kind: TrackEventKind::Meta(MetaMessage::EndOfTrack),
    });
    Ok(track)
}

impl Stored {
    fn channel(self) -> Option<u8> {
        match self {
            Self::Program(c, _)
            | Self::Control(c, _, _)
            | Self::Bend(c, _)
            | Self::Pressure(c, _)
            | Self::PolyPressure(c, _, _) => Some(c),
            _ => None,
        }
    }

    fn encode(self) -> Result<TrackEventKind<'static>, String> {
        let byte = |value: u8| {
            if value < 128 {
                Ok(u7::new(value))
            } else {
                Err("Invalid MIDI data byte")
            }
        };
        let midi = |channel, message| TrackEventKind::Midi {
            channel: u4::new(channel),
            message,
        };
        Ok(match self {
            Self::Tempo(us) => TrackEventKind::Meta(MetaMessage::Tempo(u24::new(us))),
            Self::Meter(n, d, c, s) => TrackEventKind::Meta(MetaMessage::TimeSignature(n, d, c, s)),
            Self::Key(key, minor) => TrackEventKind::Meta(MetaMessage::KeySignature(key, minor)),
            Self::Program(c, value) => midi(
                c,
                MidiMessage::ProgramChange {
                    program: byte(value)?,
                },
            ),
            Self::Control(c, ctl, val) => midi(
                c,
                MidiMessage::Controller {
                    controller: byte(ctl)?,
                    value: byte(val)?,
                },
            ),
            Self::Bend(c, value) => midi(
                c,
                MidiMessage::PitchBend {
                    bend: PitchBend(
                        midly::num::u14::try_from(value).ok_or("Invalid MIDI pitch bend")?,
                    ),
                },
            ),
            Self::Pressure(c, value) => {
                midi(c, MidiMessage::ChannelAftertouch { vel: byte(value)? })
            }
            Self::PolyPressure(c, key, value) => midi(
                c,
                MidiMessage::Aftertouch {
                    key: byte(key)?,
                    vel: byte(value)?,
                },
            ),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(
        format: Format,
        timing: Timing,
        tracks: Vec<Vec<(u64, u8, TrackEventKind<'static>)>>,
    ) -> Vec<u8> {
        let tracks = tracks
            .into_iter()
            .map(|events| encode_track(events, 0))
            .collect::<Result<_, _>>()
            .unwrap();
        let mut bytes = Vec::new();
        Smf {
            header: Header::new(format, timing),
            tracks,
        }
        .write_std(&mut bytes)
        .unwrap();
        bytes
    }

    fn attack(channel: u8, key: u8, velocity: u8) -> TrackEventKind<'static> {
        TrackEventKind::Midi {
            channel: u4::new(channel),
            message: MidiMessage::NoteOn {
                key: u7::new(key),
                vel: u7::new(velocity),
            },
        }
    }

    fn timeline(bytes: &[u8]) -> Vec<Vec<(u64, TrackEventKind<'_>)>> {
        Smf::parse(bytes)
            .unwrap()
            .tracks
            .iter()
            .map(|events| {
                let mut tick = 0;
                events
                    .iter()
                    .map(|event| {
                        tick += u64::from(event.delta.as_int());
                        (tick, event.kind)
                    })
                    .collect()
            })
            .collect()
    }

    #[test]
    fn round_trip_edited_multitrack_tempo_and_channel_data() {
        let conductor = vec![
            (0, 0, Stored::Tempo(500_000).encode().unwrap()),
            (480, 0, Stored::Tempo(1_000_000).encode().unwrap()),
            (480, 0, Stored::Meter(3, 2, 24, 8).encode().unwrap()),
        ];
        let channel = vec![
            (0, 0, TrackEventKind::Meta(MetaMessage::TrackName(b"Lead"))),
            (0, 0, Stored::Program(2, 81).encode().unwrap()),
            (240, 0, attack(2, 69, 90)),
            (360, 0, Stored::Control(2, 64, 127).encode().unwrap()),
            (550, 0, Stored::Bend(2, 9500).encode().unwrap()),
            (720, 0, attack(2, 69, 0)),
            (840, 0, Stored::Control(2, 64, 0).encode().unwrap()),
        ];
        let backing = vec![
            (120, 0, attack(4, 60, 75)),
            (960, 0, attack(4, 60, 0)),
            (
                1440,
                0,
                TrackEventKind::Meta(MetaMessage::Marker(b"Trailing silence")),
            ),
        ];

        let input = fixture(
            Format::Parallel,
            Timing::Metrical(u15::new(480)),
            vec![conductor, channel, backing],
        );
        let imported = import(&input).unwrap();
        assert_eq!(imported.notes, 2);
        assert_eq!(imported.tempo_changes, 2);
        assert!(imported.source.contains("A4*90@1.500000000000"));
        let edited = imported.source.replace("A4*90", "A#4*90");
        let output = export(&edited).unwrap();
        let events = timeline(&output.bytes);
        assert_eq!(events[0], timeline(&input)[0]);
        assert_eq!(events[2][0], (120, attack(4, 60, 75)));
        assert_eq!(events[2].last().unwrap().0, 1440);
        assert!(events[1].contains(&(240, attack(2, 70, 90))));
        assert!(events[1].contains(&(550, Stored::Bend(2, 9500).encode().unwrap())));
        assert!(events[1].contains(&(840, Stored::Control(2, 64, 0).encode().unwrap())));
        assert!(events[1].contains(&(
            720,
            TrackEventKind::Midi {
                channel: u4::new(2),
                message: MidiMessage::NoteOff {
                    key: u7::new(70),
                    vel: u7::new(0)
                }
            }
        )));
        assert_eq!(import(&output.bytes).unwrap().notes, 2);
    }

    #[test]
    fn type_zero_keeps_each_channel_and_extreme_pitches() {
        let input = fixture(
            Format::SingleTrack,
            Timing::Metrical(u15::new(96)),
            vec![vec![
                (0, 0, attack(0, 0, 95)),
                (0, 0, attack(9, 127, 99)),
                (96, 0, attack(0, 0, 0)),
                (96, 0, attack(9, 127, 0)),
            ]],
        );
        let source = import(&input).unwrap().source;
        assert!(source.contains("C-1*95"));
        assert!(source.contains("G9*99"));
        let output = export(&source).unwrap().bytes;
        let events = timeline(&output);
        assert!(events[0].contains(&(0, attack(0, 0, 95))));
        assert!(events[0].contains(&(0, attack(9, 127, 99))));
    }

    #[test]
    fn rejects_unsupported_timing_and_damaged_note_pairs() {
        let sequential = fixture(
            Format::Sequential,
            Timing::Metrical(u15::new(480)),
            vec![vec![]],
        );
        assert!(import(&sequential).unwrap_err().contains("Type 2"));
        let realtime = fixture(
            Format::SingleTrack,
            Timing::Timecode(midly::Fps::Fps25, 40),
            vec![vec![]],
        );
        assert!(import(&realtime).unwrap_err().contains("SMPTE"));
        let incomplete = fixture(
            Format::SingleTrack,
            Timing::Metrical(u15::new(480)),
            vec![vec![(0, 0, attack(0, 60, 90))]],
        );
        assert!(import(&incomplete).unwrap_err().contains("unmatched"));
        assert!(import(b"MThd").is_err());
    }

    #[test]
    fn native_song_export_uses_the_authored_tempo_and_tunings_warn() {
        let exported = export("song.beatsPerMinute = 90; song.tuningPitch = 432; song.instrument = Oscillator({type:'sine'}); C4*88@1 1").unwrap();
        let events = timeline(&exported.bytes);
        assert_eq!(events[0][1], (0, Stored::Tempo(666_667).encode().unwrap()));
        assert!(events[1].contains(&(0, attack(0, 60, 88))));
        assert_eq!(events[1][2].0, 960);
        assert!(
            exported
                .warnings
                .iter()
                .any(|warning| warning.contains("tuning"))
        );
    }
}
