use songwalker_core::{
    ast::Statement, dsp::engine::AudioEngine, package::SongPackage, parse,
    realtime::RealtimeSession,
};

const SAMPLE_RATE: f64 = 8_000.0;
const SCORE: &str = r#"
track.beatsPerMinute = 120
const tone = Oscillator({type: 'sine', attack: 2, release: 4})
voice(tone)
track voice(inst) {
    track.instrument = inst
    0.25
    A4*8@1 1
    C5*8@0.5 1
}
"#;

fn engine() -> AudioEngine {
    AudioEngine::new(SAMPLE_RATE)
}

#[test]
fn pre_activation_wait_then_render_and_seek_match_the_finite_score() {
    let source = format!("when state.mode == 'start' -> playSong('default')\n{SCORE}");
    let mut session = RealtimeSession::new(engine(), &source).unwrap();
    let mut buffer = [1.0; 137];
    for _ in 0..100 {
        session.set_state(r#"{"mode":"waiting"}"#).unwrap();
        session.process_block(&mut buffer);
        assert_eq!(buffer, [0.0; 137]);
    }
    assert_eq!(session.position(), 0);
    assert_eq!(session.active_song(), None);
    assert!(!session.is_finished());

    session.set_state(r#"{"mode":"start"}"#).unwrap();
    assert_eq!(session.active_song(), Some("default"));
    let package = SongPackage::compile(SCORE).unwrap();
    let mut reference = engine().render(package.score());
    assert!(reference[..1_000].iter().all(|sample| *sample == 0.0));
    assert!(reference[1_000..].iter().any(|sample| sample.abs() > 1e-4));

    session.seek(1357);
    session.process_block(&mut buffer);
    assert_eq!(buffer, reference[1357..1494]);
    session.seek(0);

    let frames = session.output_length();
    assert_eq!(frames, reference.len());
    let mut rendered = Vec::new();
    while !session.is_finished() {
        session.set_state(r#"{"mode":"start"}"#).unwrap();
        session.process_block(&mut buffer);
        rendered.extend_from_slice(&buffer);
        assert_eq!(session.position(), rendered.len().min(frames));
    }
    reference.resize(rendered.len(), 0.0);
    assert_eq!(rendered, reference);

    session.set_state(r#"{"mode":"start"}"#).unwrap();
    session.process_block(&mut buffer);
    assert_eq!(buffer, [0.0; 137]);
    assert_eq!(session.position(), frames);
    assert!(session.play_song("default"));
    assert_eq!(session.position(), 0);
}

#[test]
fn state_types_membership_and_continue_preserve_rule_order() {
    let source = r#"
when state.hold == true -> continue
when state.pick == -1 -> playSong(1)
when state.pick in [state.alias, "1",] -> playSong(state.dest)
"#;
    let mut session = RealtimeSession::new(engine(), source).unwrap();
    for id in ["1", "other", "fallback"] {
        session.load_song(id, SCORE).unwrap();
    }

    session
        .set_state(r#"{"pick":"-1","dest":"other"}"#)
        .unwrap();
    assert_eq!(session.active_song(), None);
    session.set_state(r#"{"pick":-1}"#).unwrap();
    assert_eq!(session.active_song(), Some("1"));

    let mut frames = [0.0; 25];
    session.process_block(&mut frames);
    session
        .set_state(r#"{"hold":true,"pick":"1","dest":"other","fallback":"fallback"}"#)
        .unwrap();
    assert!(!session.play_song_if_changed("fallback"));
    assert_eq!(session.active_song(), Some("1"));
    assert_eq!(session.position(), 25);

    session
        .set_state(r#"{"pick":1,"alias":"1","dest":"other"}"#)
        .unwrap();
    assert_eq!(session.active_song(), Some("1"));
    session
        .set_state(r#"{"hold":"true","pick":1,"alias":1,"dest":"other"}"#)
        .unwrap();
    assert_eq!(session.active_song(), Some("other"));
    assert_eq!(session.position(), 0);
    session.set_state(r#"{"pick":"1","dest":null}"#).unwrap();
    assert_eq!(session.active_song(), Some("other"));
}

#[test]
fn previous_values_follow_all_valid_snapshots_and_require_two_observations() {
    let source = r#"
when state.mode == "hold" -> continue
when state.pick != prev(state.pick) -> playSong(state.pick)
"#;
    let mut session = RealtimeSession::new(engine(), source).unwrap();
    session.load_song("first", SCORE).unwrap();
    session.load_song("second", SCORE).unwrap();
    session.set_state(r#"{"pick":"first"}"#).unwrap();
    assert_eq!(session.active_song(), None);
    session
        .set_state(r#"{"mode":"hold","pick":"second"}"#)
        .unwrap();
    session.set_state(r#"{"pick":"second"}"#).unwrap();
    assert_eq!(session.active_song(), None);
    session.set_state(r#"{"pick":"first"}"#).unwrap();
    assert_eq!(session.active_song(), Some("first"));
    assert!(session.set_state(r#"{"pick":[]}"#).is_err());
    assert!(session.set_state(&" ".repeat(65_537)).is_err());
    session.set_state(r#"{"pick":"second"}"#).unwrap();
    assert_eq!(session.active_song(), Some("second"));
    session.set_state("{}").unwrap();
    session.set_state(r#"{"pick":"first"}"#).unwrap();
    assert_eq!(session.active_song(), Some("second"));
}

#[test]
fn unknown_song_does_not_interrupt_and_can_be_loaded_later() {
    let mut session = RealtimeSession::new(
        engine(),
        r#"
when state.pick == state.pick -> playSong(state.pick)
"#,
    )
    .unwrap();
    session.load_song("seed", SCORE).unwrap();
    assert!(session.play_song("seed"));
    session.process_block(&mut [0.0; 15]);
    session.set_state(r#"{"pick":"pending"}"#).unwrap();
    assert_eq!(session.active_song(), Some("seed"));
    assert_eq!(session.position(), 15);
    assert!(!session.play_song("unknown"));
    session.load_song("pending", SCORE).unwrap();
    session.set_state(r#"{"pick":"pending"}"#).unwrap();
    assert_eq!(session.active_song(), Some("pending"));
    assert_eq!(session.position(), 0);

    assert!(session.play_song("seed"));
    session
        .set_state(r#"{"pick":"pending","unrelated":1}"#)
        .unwrap();
    assert_eq!(session.active_song(), Some("seed"));
    session.set_state("{}").unwrap();
    session.set_state(r#"{"pick":"pending"}"#).unwrap();
    assert_eq!(session.active_song(), Some("pending"));
}

#[test]
fn fallback_respects_current_song_and_plain_source_autoplays() {
    let mut session = RealtimeSession::new(engine(), SCORE).unwrap();
    assert_eq!(session.active_song(), Some("default"));
    session.load_song("3", SCORE).unwrap();
    session.set_state(r#"{"song_id":3}"#).unwrap();
    assert!(session.play_song_if_changed("song_id"));
    session.process_block(&mut [0.0; 15]);
    session.set_state(r#"{"song_id":3}"#).unwrap();
    assert!(!session.play_song_if_changed("song_id"));
    assert_eq!(session.position(), 15);
}

#[test]
fn callbacks_have_source_spans_and_require_the_realtime_entry_point() {
    let rule = r#"when state.ready == "on" -> playSong("default")"#;
    let source = format!("// UTF-8 ♭\n{rule};\n{SCORE}");
    let program = parse(&source).unwrap();
    let callback = &program.statements[1];
    assert!(matches!(callback, Statement::When { .. }));
    let (start, end) = callback.span();
    assert_eq!(&source[start..end], rule);
    assert!(
        SongPackage::compile(&source)
            .unwrap_err()
            .contains("realtime session")
    );
    assert!(SongPackage::compile("when(); track when() { A4 }").is_ok());
    for invalid in [
        "when state.pick != prev(state.other) -> continue",
        "when state.pick == loadSong('any') -> continue",
        "when state.pick == 1 -> playSong(",
        "when state.pick == 1 -> unsupported()",
        "when state.pick in [1, 2 -> continue",
        "track voice() { when state.pick == 1 -> continue }",
    ] {
        assert!(parse(invalid).is_err(), "accepted {invalid}");
    }
}
