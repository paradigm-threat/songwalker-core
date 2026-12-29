use songwalker_core::{
    compiler::{EventKind, NoteState},
    dsp::engine::AudioEngine,
    package::SongPackage,
    realtime::RealtimeSession,
};

const RATE: f64 = 8_000.0;

fn source(body: &str) -> String {
    body.to_owned()
}

fn render_in_blocks(
    cursor: &mut songwalker_core::dsp::engine::RenderCursor,
    block: usize,
) -> Vec<f64> {
    let mut output = vec![0.0; cursor.remaining()];
    for chunk in output.chunks_mut(block) {
        assert_eq!(cursor.render_into(chunk), chunk.len());
    }
    output
}

#[test]
fn child_tempo_tuning_and_instrument_are_scoped_and_the_wait_uses_caller_time() {
    let song = source(
        r#"
        song.beatsPerMinute = 120
        song.tuningPitch = 440
        const parent = Oscillator({type: "sine"})
        const alternate = Oscillator({type: "triangle"})
        main()
        track main() {
            track.instrument = parent
            slow() 2
            G4@1
        }
        track slow() {
            track.beatsPerMinute = 60
            track.tuningPitch = 432
            track.instrument = alternate
            A4@1
            2
            A4@1
        }
    "#,
    );
    let package = SongPackage::compile(&song).unwrap();
    let notes: Vec<_> = package
        .score()
        .events
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::Note {
                pitch,
                gate,
                instrument,
                state: Some(state),
                ..
            } => Some((
                event.time,
                pitch.as_str(),
                *gate,
                instrument.waveform.as_str(),
                state.tuning_pitch,
            )),
            _ => None,
        })
        .collect();
    assert_eq!(
        notes,
        [
            (0.0, "A4", 2.0, "triangle", 432.0),
            (2.0, "G4", 1.0, "sine", 440.0),
            (4.0, "A4", 2.0, "triangle", 432.0),
        ]
    );
}

#[test]
fn shared_reads_observe_timed_writes_and_use_launch_order_at_equal_times() {
    let song = source(
        r#"
        song.targetHz = 440
        writeEarly(); read(); writeLate();
        track writeEarly() { 0.1; 0.2; song.targetHz = 432 }
        track read() {
            track.tuningPitch = song.targetHz
            A4@1
            0.3
            track.tuningPitch = song.targetHz
            A4@1
            0.2
            track.tuningPitch = song.targetHz
            A4@1
        }
        track writeLate() { 0.3; song.targetHz = 443 }
    "#,
    );
    let package = SongPackage::compile(&song).unwrap();
    let trace: Vec<_> = package
        .score()
        .events
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::SongWrite { property, value } if property == "song.targetHz" => {
                Some((event.time, "write", *value))
            }
            EventKind::Note {
                state: Some(state), ..
            } => Some((event.time, "note", state.tuning_pitch)),
            _ => None,
        })
        .collect();
    assert_eq!(
        trace,
        [
            (0.0, "write", 440.0),
            (0.0, "note", 440.0),
            (0.3, "write", 432.0),
            (0.3, "note", 432.0),
            (0.3, "write", 443.0),
            (0.5, "note", 443.0),
        ]
    );
}

const EFFECTS: &str = r#"
    song.beatsPerMinute = 120
    const tone = Oscillator({type: "sine", gain: 0.05, attack: 0.01, release: 0.2})
    const echo = Delay({beats: 0.25, feedback: 0.25, mix: 0.4})
    const room = Reverb({mix: 0.2})
    texture() 0.5; texture()
    track texture() {
        track.instrument = tone
        A4@3
        1
        track.effects = [echo]
        track.effects.push(room)
        C5@3
        1
        track.effects = []
        E5@1
    }
"#;

#[test]
fn effect_routes_are_captured_at_note_on_and_owned_by_one_call() {
    let package = SongPackage::compile(&source(EFFECTS)).unwrap();
    let routes: Vec<_> = package
        .score()
        .events
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::Note {
                pitch,
                state: Some(NoteState { effect_route, .. }),
                ..
            } => Some((event.time, pitch.as_str(), *effect_route)),
            _ => None,
        })
        .collect();
    assert_eq!(
        routes,
        [
            (0.0, "A4", None),
            (0.5, "A4", None),
            (1.0, "C5", Some(0)),
            (1.5, "C5", Some(1)),
            (2.0, "E5", None),
            (2.5, "E5", None),
        ]
    );
}

#[test]
fn wet_notes_and_master_writes_match_across_blocks_seek_and_realtime() {
    let song = source(&format!(
        "changeMix(); {EFFECTS} track changeMix() {{ 2.5; song.gain = 0.4 }}"
    ));
    let bytes = SongPackage::compile(&song).unwrap().to_bytes().unwrap();
    let package = SongPackage::from_bytes(&bytes).unwrap();
    let engine = AudioEngine::new(RATE);
    let expected = render_in_blocks(&mut engine.render_cursor(package.score()), 137);
    assert_eq!(
        render_in_blocks(&mut engine.render_cursor(package.score()), 4096),
        expected
    );

    let mut session = RealtimeSession::new(engine.clone(), &song).unwrap();
    session.seek(9001);
    let mut buffer = [0.0; 431];
    session.process_block(&mut buffer);
    assert_eq!(buffer, expected[9001..9432]);
    session.seek(4003);
    session.process_block(&mut buffer);
    assert_eq!(buffer, expected[4003..4434]);

    let no_write = SongPackage::compile(&source(EFFECTS)).unwrap();
    let dry_mix = render_in_blocks(&mut engine.render_cursor(no_write.score()), 137);
    let change_at = 10_000;
    assert_eq!(expected[..change_at], dry_mix[..change_at]);
    assert!(
        dry_mix[change_at..change_at + 200]
            .iter()
            .any(|value| value.abs() > 1e-5)
    );
    for (index, (actual, original)) in expected[change_at..change_at + 200]
        .iter()
        .zip(&dry_mix[change_at..change_at + 200])
        .enumerate()
    {
        assert_eq!(*actual, original * 0.4, "frame {}", change_at + index);
    }
}

#[test]
fn appending_cannot_route_the_ongoing_dry_waveform_through_an_effect() {
    let song = |mix| {
        source(&format!(
            r#"
        const tone = Oscillator({{type: "sine", gain: 0.05, attack: 0.01, release: 0.2}})
        const echo = Delay({{beats: 0.25, feedback: 0, mix: {mix}}})
        phrase()
        track phrase() {{
            track.instrument = tone
            A4@4
            1
            track.effects.push(echo)
            1
            E5@1
        }}
    "#
        ))
    };
    let engine = AudioEngine::new(RATE);
    let render = |mix| {
        let package = SongPackage::compile(&song(mix)).unwrap();
        render_in_blocks(&mut engine.render_cursor(package.score()), 53)
    };
    let with_echo = render(1.0);
    let without_echo = render(0.0);
    assert_eq!(with_echo[..8000], without_echo[..8000]);
    assert_ne!(with_echo[8000..9000], without_echo[8000..9000]);
}
