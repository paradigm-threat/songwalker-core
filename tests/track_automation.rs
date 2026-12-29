use songwalker_core::{compiler::EventKind, dsp::engine::AudioEngine, package::SongPackage};

fn score(source: &str) -> SongPackage {
    SongPackage::compile(source).unwrap()
}

#[test]
fn curves_stay_with_their_track_call_and_survive_a_package_round_trip() {
    let source = r#"
        song.beatsPerMinute = 120;
        dry() 2;
        quiet() 2;
        dry() 2;
        track dry() { A4@1 1 }
        track quiet() {
            track.automation = { volume: [[0, 0.5]], expression: [[0, 0]] };
            dry() 1;
        }
    "#;
    let package = score(source);
    let activations: Vec<_> = package.score().events.iter().filter_map(|event| {
        match &event.kind {
            EventKind::Note { state: Some(state), .. } => Some((event.time, state.automation_route)),
            _ => None,
        }
    }).collect();
    assert_eq!(activations.len(), 3);
    assert!(activations[0].1.is_none() && activations[1].1.is_some() && activations[2].1.is_none());

    let engine = AudioEngine::new(12_000.0);
    let pcm = engine.render(package.score());
    assert!(pcm[300..3_000].iter().any(|sample| sample.abs() > 0.001));
    assert!(pcm[12_300..15_000].iter().all(|sample| sample.abs() < 1e-9));
    assert!(pcm[24_300..27_000].iter().any(|sample| sample.abs() > 0.001));
    let data = package.to_bytes().unwrap();
    let restored = SongPackage::from_bytes(&data).unwrap();
    assert_eq!(engine.render(restored.score()), pcm);
}

#[test]
fn held_bend_changes_frequency_and_seek_matches_continuous_rendering() {
    let package = score(r#"
        song.beatsPerMinute = 60;
        melody() 4;
        track melody() {
            track.automation = { pitchBend: [[0, 0], [1, 0], [1.1, 12]] };
            A4@3 4
        }
    "#);
    let engine = AudioEngine::new(12_000.0);
    let pcm = engine.render(package.score());
    let rises = |audio: &[f64]| audio.windows(2).filter(|samples| samples[0] <= 0.0 && samples[1] > 0.0).count();
    assert!((105..=115).contains(&rises(&pcm[3_000..6_000])));
    assert!((215..=225).contains(&rises(&pcm[18_000..21_000])));
    let mut cursor = engine.render_cursor(package.score());
    cursor.seek(18_000);
    let mut window = [0.0; 256];
    assert_eq!(cursor.render_into(&mut window), window.len());
    assert_eq!(&window, &pcm[18_000..18_256]);
}

#[test]
fn malformed_curves_are_rejected_before_rendering() {
    for bad in ["volume: [[1, 1], [0, 0]]", "cutoff: [[0, 300]]", "unknown: [[0, 1]]"] {
        let source = format!("verse(); track verse() {{ track.automation = {{ {bad} }}; C4 1 }}");
        assert!(SongPackage::compile(&source).is_err());
    }
}
