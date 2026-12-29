use songwalker_core::{
    chip::{self, ChipSettings},
    compiler::EventKind,
    dsp::engine::AudioEngine,
    package::SongPackage,
};

const RATE: u32 = 24_000;

fn fixture(name: &str) -> Option<Vec<u8>> {
    let path = format!("/tmp/{name}");
    std::fs::read(path).ok()
}

fn song(file: &str, extra: &str) -> String {
    format!(
        r#"const chip = Chip({{ file: "{file}"{extra} }});
song.beatsPerMinute = 120;
song.endMode = "gate";
play();
track play() {{
    track.instrument = chip;
    C4@0.05 0.05
}}"#
    )
}

fn render_chip(source: &str) -> (Vec<f32>, Vec<f32>) {
    let package = SongPackage::compile(source).unwrap();
    let mut engine = AudioEngine::new(f64::from(RATE));
    engine.prepare_chips(package.score()).unwrap();
    engine.render_stereo(package.score(), None)
}

#[test]
fn chip_syntax_compiles_to_score_v2_and_rejects_bad_mode() {
    let source = song("theme.spc", r#", mute: ["DSP 1"], overlap: "retrigger""#);
    let package = SongPackage::compile(&source).unwrap();
    let json: serde_json::Value = serde_json::from_slice(&package.to_bytes().unwrap()).unwrap();
    assert_eq!(json["format"], "songwalker/score-v2");
    let chip = package.score().events.iter().find_map(|event| match &event.kind {
        EventKind::Note { instrument, .. } => instrument.chip.as_ref(),
        _ => None,
    }).unwrap();
    assert_eq!(chip.file, "theme.spc");
    assert_eq!(chip.mute, ["DSP 1"]);
    assert!(SongPackage::compile(&song("theme.spc", r#", mode: "loop""#)).is_err());
}

#[test]
fn muted_spc_render_is_audible_and_retrigger_starts_at_frame_zero() {
    let Some(bytes) = fixture("nintendo-logo.spc") else { return };
    chip::provide_file("nintendo-logo.spc", bytes.clone());
    let inspection = chip::inspect(&bytes).unwrap();
    assert!(inspection.voices.iter().any(|name| name == "DSP 1"));
    let peak = |pcm: &[f32]| pcm.iter().fold(0.0f32, |max, sample| max.max(sample.abs()));
    let open_settings = ChipSettings {
        file: "nintendo-logo.spc".into(),
        mode: "song".into(),
        track: 1,
        mute: vec![],
        sample: None,
        overlap: "retrigger".into(),
        release: "gate".into(),
        enhance: Default::default(),
    };
    let open = chip::prepare_settings(&open_settings, RATE).unwrap();
    assert!(peak(&open.left) > 0.001);
    let voice = inspection.voices.iter().find(|name| {
        let isolated = chip::prepare_settings(&ChipSettings {
            mute: inspection.voices.iter().filter(|other| other != name).cloned().collect(),
            ..open_settings.clone()
        }, RATE).unwrap();
        peak(&isolated.left) > 0.001
    }).cloned().expect("nintendo logo uses at least one DSP voice");
    let muted = chip::prepare_settings(&ChipSettings { mute: vec![voice], ..open_settings.clone() }, RATE).unwrap();
    assert_ne!(muted.left, open.left);
    let again = chip::prepare_settings(&open_settings, RATE).unwrap();
    assert_eq!(open.key, again.key);
    let enhanced = chip::prepare_settings(
        &ChipSettings {
            enhance: chip::ChipEnhance { normalize: true, ..open_settings.enhance.clone() },
            ..open_settings.clone()
        },
        RATE,
    ).unwrap();
    assert_ne!(open.key, enhanced.key);

    let source = r#"const chip = Chip({ file: "nintendo-logo.spc", overlap: "retrigger", release: "gate" });
song.beatsPerMinute = 120;
song.endMode = "gate";
play();
track play() {
    track.instrument = chip;
    C4@0.25 0.25
    C4@0.25 0.25
}"#;
    let (left, right) = render_chip(source);
    assert!(left.iter().chain(&right).any(|sample| sample.abs() > 0.001));
    let note = (f64::from(RATE) * 0.125) as usize;
    let first = &left[0..note.min(left.len())];
    let second = &left[note..left.len().min(note * 2)];
    let peak = |pcm: &[f32]| pcm.iter().fold(0.0f32, |max, sample| max.max(sample.abs()));
    assert!(peak(first) > 0.001 && peak(second) > 0.001);
    let compared = first.len().min(second.len());
    let drift = first[..compared].iter().zip(&second[..compared]).map(|(a, b)| (a - b).abs()).sum::<f32>() / compared as f32;
    assert!(drift < 0.05, "retrigger should replay the cached render from frame 0, drift {drift}");
}

#[test]
fn nsf_mute_and_sample_mode_follow_the_requested_voice() {
    let Some(bytes) = fixture("mother.nsf") else { return };
    chip::provide_file("mother.nsf", bytes.clone());
    let inspection = chip::inspect(&bytes).unwrap();
    assert!(inspection.voices.iter().any(|name| name == "Square 1"));
    let drums = ChipSettings {
        file: "mother.nsf".into(),
        mode: "song".into(),
        track: 1,
        mute: inspection.voices.iter().filter(|name| *name != "Noise" && *name != "DMC").cloned().collect(),
        sample: None,
        overlap: "polyphonic".into(),
        release: "natural".into(),
        enhance: Default::default(),
    };
    let muted = chip::prepare_settings(&drums, RATE).unwrap();
    assert!(!muted.left.is_empty());
    let pulse = chip::prepare_settings(&ChipSettings {
        mode: "sample".into(),
        sample: Some("Square 1".into()),
        mute: vec![],
        ..drums
    }, RATE).unwrap();
    assert!(pulse.pitched);
    assert!(pulse.root_hz > 20.0);
}

#[test]
fn spc_sample_mode_extracts_brr_at_a_detected_pitch() {
    let Some(bytes) = fixture("nintendo-logo.spc") else { return };
    chip::provide_file("nintendo-logo.spc", bytes.clone());
    let inspection = chip::inspect(&bytes).unwrap();
    let sample = inspection.samples.iter().find(|name| name.starts_with("srcn:")).cloned();
    let Some(sample) = sample else { return };
    let buffer = chip::prepare_settings(&ChipSettings {
        file: "nintendo-logo.spc".into(),
        mode: "sample".into(),
        track: 1,
        mute: vec![],
        sample: Some(sample),
        overlap: "polyphonic".into(),
        release: "natural".into(),
        enhance: Default::default(),
    }, RATE).unwrap();
    assert!(buffer.pitched);
    assert!(!buffer.left.is_empty());
}
