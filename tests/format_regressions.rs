use songwalker_core::compiler::EventKind;
use songwalker_core::dsp::engine::{AudioEngine, ReverbConfig};
use songwalker_core::package::{SongPackage, score_timing};

fn compile(source: &str) -> SongPackage {
    SongPackage::compile(source).unwrap()
}

#[test]
fn chord_gain_constants_and_documented_spellings_survive_packaging() {
    let score = compile(
        r#"
const swell = 4;
const pad = Oscillator({type: 'sine', gain: 0, attack: swell, detune: -2});
voice(pad);
track voice(inst) {
    track.instrument = inst;
    [F#4*5@1/8, B♭4]*4@1 /4
    C-1@1 /8
}
"#,
    );
    let notes: Vec<_> = score
        .score()
        .events
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::Note {
                pitch,
                velocity,
                gate,
                instrument,
                ..
            } => Some((pitch.as_str(), *velocity, *gate, instrument)),
            _ => None,
        })
        .collect();
    assert_eq!(notes.len(), 3);
    assert_eq!((notes[0].0, notes[0].1, notes[0].2), ("F#4", 5.0, 0.125));
    assert_eq!((notes[1].0, notes[1].1, notes[1].2), ("Bb4", 4.0, 1.0));
    assert_eq!((notes[2].0, notes[2].2), ("C-1", 1.0));
    assert_eq!(score.score().total_beats, 0.375);
    assert_eq!(notes[0].3.attack, Some(4.0));
    assert_eq!(notes[0].3.detune, Some(-2.0));
    assert!(
        AudioEngine::new(8_000.0)
            .render(score.score())
            .iter()
            .all(|&sample| sample == 0.0)
    );
}

#[test]
fn finite_loops_and_track_gates_run_consistently() {
    let song =
        compile("voice*63.5@1(); track voice() { for (let i = 0; i < 3; i++) { C4*20@2 1 } }");
    let notes: Vec<_> = song
        .score()
        .events
        .iter()
        .filter_map(|event| match event.kind {
            EventKind::Note { velocity, gate, .. } => Some((event.time, velocity, gate)),
            _ => None,
        })
        .collect();
    assert_eq!(notes, [(0.0, 10.0, 1.0)]);
    let song = compile("voice(); track voice() { for (let i = 0; i < 0; i++) { C4 } }");
    assert!(song.score().events.iter().all(|event| !matches!(event.kind, EventKind::Note { .. })));
    let song = compile("voice(); track voice() { for (let i = 0; i < 3; i++) { C4 1 } }");
    assert_eq!(song.score().events.iter().filter(|event| matches!(event.kind, EventKind::Note { .. })).count(), 3);
}

#[test]
fn source_and_package_reject_unusable_scores() {
    for source in [
        "unknown();",
        "voice(); track voice() { voice() }",
        "voice(); track voice() { C4@1/0 1 }",
        "voice(); track voice() { C4*128 }",
        "voice(); track voice() { C44 }",
        "voice(); track voice() { for (let i = 0; i < 10001; i++) { C4 } }",
        "const pad = Oscillator({sustain: 1.01});",
        "song.beatsPerMinute = 5;",
        "voice() 1; song.tuningPitch = 4320; track voice() { C4 }",
    ] {
        assert!(SongPackage::compile(source).is_err(), "accepted {source}");
    }
    let score = compile(
        "song.tuningPitch = 432; song.beatsPerMinute = 40; voice(); track voice() { A4 }",
    );
    let clock = score_timing(score.score()).unwrap();
    assert_eq!((clock.tuning_hz, clock.seconds_at(2.0)), (432.0, 3.0));
    let mut data = serde_json::to_value(score).unwrap();
    for e in data["score"]["events"].as_array_mut().unwrap() {
        if let Some(note) = e["kind"].get_mut("Note") {
            note["instrument"]["gain"] = 2.into();
            note["instrument"]["sustain"] = 2.into();
        }
    }
    assert!(SongPackage::from_bytes(&serde_json::to_vec(&data).unwrap()).is_err());
}

#[test]
fn seek_restores_sustained_oscillators_and_stereo_reverb() {
    let source = compile(
        "song.beatsPerMinute = 60; const p = Oscillator({type: 'sine', attack: 2, release: 8}); voice(p); track voice(i) { track.instrument = i; A3*8@20 32 }",
    );
    let engine = AudioEngine::new(8_000.0);
    let room = ReverbConfig {
        room_size: 0.4,
        damping: 0.75,
        mix: 0.07,
    };
    let mut cursor = engine.render_cursor_with_reverb(source.score(), Some(room));
    let frames = cursor.remaining();
    let mut left = vec![0.0; frames];
    let mut right = vec![0.0; frames];
    assert_eq!(cursor.render_stereo_into(&mut left, &mut right), frames);
    assert_ne!(left, right);
    for frame in [120_013, 177_024, 80_000, 200_028] {
        let mut l = [0.0; 256];
        let mut r = [0.0; 256];
        cursor.seek(frame);
        assert_eq!(cursor.render_stereo_into(&mut l, &mut r), 256);
        assert_eq!(l, left[frame..frame + 256]);
        assert_eq!(r, right[frame..frame + 256]);
    }
}
