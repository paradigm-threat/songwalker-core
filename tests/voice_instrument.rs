use songwalker_core::{compiler::EventKind, dsp::engine::AudioEngine, package::SongPackage};

const RATE: usize = 24_000;
const PHRASE: &str = r#"
const singer = Voice({ preset: "soft", overlap: "hold" });
song.beatsPerMinute = 120;
song.endMode = "release";
verse();
track verse() {
    track.instrument = singer;
    "Take a breath." 3
    "Hel-"^G4@2 1
    "lo"^A4@2 2
}
"#;

fn render(source: &str) -> Vec<f64> {
    let score = SongPackage::compile(source).unwrap();
    AudioEngine::new(RATE as f64).render(score.score())
}

#[test]
fn quotes_compile_with_independent_tracks_and_versioned_wire_format() {
    let source = PHRASE.replace("verse();", "verse() 1; verse();");
    let package = SongPackage::compile(&source).unwrap();
    let json: serde_json::Value = serde_json::from_slice(&package.to_bytes().unwrap()).unwrap();
    assert_eq!(json["format"], "songwalker/score-v2");
    let cues: Vec<_> = package
        .score()
        .events
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::Note {
                instrument, pitch, ..
            } => instrument.voice_cue.as_ref().map(|cue| (cue, pitch)),
            _ => None,
        })
        .collect();
    assert_eq!(cues.len(), 6);
    assert_ne!(cues[0].0.call, cues[1].0.call);
    assert!(!cues[0].0.pitched);
    assert_eq!(
        cues.iter()
            .filter(|(cue, pitch)| cue.pitched && pitch.as_str() == "A4")
            .count(),
        2
    );
    assert!(SongPackage::compile("track bad() { \"hello\" } bad();").is_err());
    assert!(SongPackage::compile(&PHRASE.replace("soft", "unknown")).is_err());
}

#[test]
fn spoken_release_can_extend_past_gate_and_pitched_notes_follow_reference() {
    let text = r#"const v = Voice({ release: "natural" }); song.endMode = "release";
        test(); track test() { track.instrument = v; "This is a sailing ship."@0.25 0.25 }"#;
    let natural = render(text);
    let gated = render(&text.replace("natural", "gate"));
    assert!(natural.len() > gated.len() * 3);
    assert!(natural[gated.len()..].iter().any(|x| x.abs() > 0.01));
    assert_eq!(gated.len(), RATE / 8);
    for tuning in [432, 440] {
        let audio = render(&format!(
            r#"const v = Voice({{preset: "bright"}});
            song.tuningPitch = {tuning}; song.endMode = "release";
            play(); track play() {{ track.instrument = v; "ah"^A4@2 2 }}"#
        ));
        let signal = &audio[6000..18000];
        let level = |hz: f64| {
            let mut real = 0.0;
            let mut imaginary = 0.0;
            for (i, x) in signal.iter().enumerate() {
                let w = std::f64::consts::TAU * i as f64 / signal.len() as f64;
                let phase = w * hz * signal.len() as f64 / RATE as f64;
                real += x * (1.0 - w.cos()) * phase.cos();
                imaginary += x * (1.0 - w.cos()) * phase.sin();
            }
            real.hypot(imaginary)
        };
        let target = level(f64::from(tuning));
        assert!(target > 15.0 && target > level(f64::from(tuning) + 6.0) * 3.0);
    }
}

#[test]
fn seeking_across_held_and_retrigger_transitions_matches_continuous_audio() {
    for mode in ["hold", "retrigger", "polyphonic"] {
        let package = SongPackage::compile(&PHRASE.replace("hold", mode)).unwrap();
        let wire = SongPackage::from_bytes(&package.to_bytes().unwrap()).unwrap();
        let engine = AudioEngine::new(RATE as f64);
        let continuous = engine.render(package.score());
        assert!(continuous.iter().any(|x| x.abs() > 0.02));
        for start in [301, RATE * 2, RATE * 2 + 536, RATE * 2 + 6020] {
            let mut stream = engine.render_cursor(wire.score());
            stream.seek(start);
            let mut pcm = [0.0; 1024];
            assert_eq!(stream.render_into(&mut pcm), pcm.len());
            assert_eq!(
                pcm[..],
                continuous[start..start + pcm.len()],
                "{mode} at {start}"
            );
        }
    }
    assert_ne!(render(PHRASE), render(&PHRASE.replace("hold", "retrigger")));
    assert_ne!(
        render(PHRASE),
        render(&PHRASE.replace("hold", "polyphonic"))
    );
}

#[test]
fn overlap_bending_does_not_cross_calls_or_instrument_bindings() {
    let two_calls = r#"
        const voice = Voice({ overlap: "hold" });
        phrase(G4) 1; phrase(A4);
        track phrase(pitch) {
            track.instrument = voice;
            "Ah"^pitch@3 3
        }
    "#;
    let two_instruments = r#"
        const first = Voice({ overlap: "hold" });
        const second = Voice({ overlap: "hold" });
        phrase();
        track phrase() {
            track.instrument = first;
            "Ah"^G4@3 1
            track.instrument = second;
            "Oh"^A4@3 3
        }
    "#;
    for source in [two_calls, two_instruments] {
        assert_eq!(
            render(source),
            render(&source.replace("hold", "polyphonic"))
        );
    }

    let onset = RATE * 2;
    let held = render(PHRASE);
    let retrigger = render(&PHRASE.replace("hold", "retrigger"));
    // The new attack starts from zero only when retriggering is enabled.
    assert_eq!(retrigger[onset], 0.0);
    assert!((0..20).any(|i| held[onset + i].abs() > retrigger[onset + i].abs()));
}
