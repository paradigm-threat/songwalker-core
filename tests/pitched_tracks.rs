use songwalker_core::{compiler::EventKind, dsp::engine::AudioEngine, package::SongPackage};

fn notes(body: &str) -> Vec<(f64, String, f64, f64)> {
    let source = format!("song.timing = \"explicit\"; {body}");
    SongPackage::compile(&source)
        .unwrap()
        .score()
        .events
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::Note { pitch, gate, velocity, .. } =>
                Some((event.time, pitch.clone(), *gate, *velocity)),
            _ => None,
        })
        .collect()
}

#[test]
fn call_default_argument_variable_and_suffix_share_pitch_and_wait_rules() {
    let score = notes(r#"
        const nextRoot = F4
        phrase() 2; phrase(C4) 2; phrase(nextRoot) 2; phrase()^C4 2
        phrase(F4)^C4 2; phrase() 2
        track phrase(target = track.root) {
            track.transpose = target
            A4*80@0.5 1
            E5*85@0.25 1
        }
    "#);
    let expected = ["A4", "E5", "C4", "G4", "F4", "C5", "C4", "G4", "C4", "G4", "A4", "E5"];
    assert_eq!(score.len(), expected.len());
    for (index, (beat, pitch, gate, velocity)) in score.iter().enumerate() {
        let (expected_gate, expected_velocity) = if index % 2 == 0 { (0.5, 80.0) } else { (0.25, 85.0) };
        assert_eq!((*beat, pitch.as_str(), *gate, *velocity),
            (index as f64, expected[index], expected_gate, expected_velocity));
    }
}

#[test]
fn notes_chords_and_nested_calls_use_distinct_pitch_scopes() {
    let score = notes(r#"
        const base = C4
        parent()^F4 4; child() 4; child()^base;
        track parent() {
            track.root = C4
            A4*72@0.5^base 1
            [E4 C5]*79@0.25^G4 1
            child()
        }
        track child(target = track.root) {
            track.root = F4
            track.transpose = target
            F4@0.5 1 C5@0.5 1
        }
    "#);
    assert_eq!(score.iter().map(|(beat,pitch,_,_)| (*beat,pitch.as_str())).collect::<Vec<_>>(), [
        (0.0, "F4"), (1.0, "C5"), (1.0, "G#5"), (2.0, "A#4"),
        (3.0, "F5"), (4.0, "F4"), (5.0, "C5"), (8.0, "C4"), (9.0, "G4"),
    ]);
    assert_eq!((score[0].2, score[0].3, score[1].2, score[1].3), (0.5, 72.0, 0.25, 79.0));
}

#[test]
fn pitched_calls_keep_kit_aliases_and_reject_unknown_or_out_of_range_pitches() {
    assert_eq!(notes(r#"
        const kit = Oscillator({type: "triangle"})
        kit.noteNames = { kick: "C2" }
        hit()^E5;
        track hit() { track.instrument = kit; kick@0.5 1 }
    "#)[0].1, "C2");
    for source in [
        "riff()^missing; track riff() { A4 }",
        "riff()^G9; track riff() { E5 }",
        "riff(); track riff() { A4^F10 }",
        "riff(); track riff() { A4; track.root = C4 }",
    ] {
        assert!(SongPackage::compile(source).is_err(), "{source}");
    }
}

fn render(source: &str, rate: f64) -> (Vec<f32>, Vec<f32>) {
    let compiled = SongPackage::compile(source).unwrap();
    let package = SongPackage::from_bytes(&compiled.to_bytes().unwrap()).unwrap();
    AudioEngine::new(rate).render_stereo(package.score(), None)
}

#[test]
fn track_delay_repeats_only_its_track_even_with_a_shared_instrument() {
    let source = r#"
        song.timing = "explicit";
        track.beatsPerMinute = 120
        const voice = Oscillator({type: "sine", attack: 0.001, release: 0.004})
        wet() 4; dry() 2
        track wet() {
            track.delayMix = 1
            track.delayBeats = 1
            track.delayFeedback = 0.25
            track.instrument = voice
            A4@0.04 1
        }
        track dry() { track.instrument = voice; A4@0.04 1 }
    "#;
    let rate = 8_000.0;
    let (left, _) = render(source, rate);
    let peak = |first: usize, end: usize| left[first..end].iter().copied().map(f32::abs).fold(0.0, f32::max);
    assert_eq!(peak(0, 4000), 0.0);
    assert!(peak(4000, 4200) > 0.01);
    assert!(peak(8000, 8200) < peak(4000, 4200) * 0.3);
    assert!(peak(16000, 16200) > 0.01);
    let wet_only = source.replace("wet() 4; dry() 2", "wet() 6");
    let (wet_only, _) = render(&wet_only, rate);
    assert_eq!(&left[20000..20200], &wet_only[20000..20200], "dry track must not produce its own echo");
}

#[test]
fn track_room_and_delay_preserve_stereo_state_on_seek_and_loop() {
    let source = r#"
        track.beatsPerMinute = 120
        phrase() 2; phrase()^C4 2
        track phrase() {
            track.delayMix = 0.19
            track.delayBeats = 0.5
            track.roomMix = 0.2
            A4@0.25 1
        }
    "#;
    let rate = 8_000.0;
    let (left, right) = render(source, rate);
    assert!(left.iter().zip(&right).any(|(l, r)| (l - r).abs() > 0.0001));
    let package = SongPackage::compile(source).unwrap();
    let engine = AudioEngine::new(rate);
    let mut stream = engine.render_cursor(package.score());
    for position in [2050, 8500, 2050] {
        stream.seek(position);
        stream.remember_loop_start();
        let mut l = [0.0; 256];
        let mut r = [0.0; 256];
        assert_eq!(stream.render_stereo_into(&mut l, &mut r), 256);
        for ((l, r), (expected_l, expected_r)) in l.iter().zip(&r)
            .zip(left[position..].iter().zip(&right[position..])) {
            assert_eq!((*l as f32, *r as f32), (*expected_l, *expected_r));
        }
    }
    assert!(SongPackage::compile("phrase(); track phrase() { track.roomMix = 2; A4 }").is_err());
}
