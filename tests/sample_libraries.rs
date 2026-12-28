use songwalker_core::package::SongPackage;

const DIGEST: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

#[test]
fn compiled_score_retains_pinned_libraries_and_reads_older_scores() {
    let source = format!(
        r#"
        library("Choir", "https://primary.test/index.json", "{DIGEST}", "https://mirror.test/index.json");
        const lead = loadPreset("Choir/Soft Voices");
        track.beatsPerMinute = 72;
        track.tuningPitch = 432;
        song.roomMix = 0.2;
        melody(lead);
        track melody(inst) {{ track.instrument = inst; A4@2 2 }}
    "#
    );
    let pkg = SongPackage::compile(&source).unwrap();
    let roundtrip = SongPackage::from_bytes(&pkg.to_bytes().unwrap()).unwrap();
    assert_eq!(roundtrip.required_presets(), &["Choir/Soft Voices"]);
    assert_eq!(roundtrip.libraries(), pkg.libraries());
    assert_eq!(roundtrip.libraries()[0].sha256, DIGEST);
    assert_eq!(
        roundtrip.libraries()[0].mirrors,
        &["https://mirror.test/index.json"]
    );

    let legacy =
        SongPackage::compile("melody(); track melody() { track.instrument = 'sine'; A4 1 }")
            .unwrap();
    let bytes = legacy.to_bytes().unwrap();
    assert!(!String::from_utf8_lossy(&bytes).contains("\"libraries\""));
    assert!(
        SongPackage::from_bytes(&bytes)
            .unwrap()
            .libraries()
            .is_empty()
    );
}

#[test]
fn malformed_or_ambiguous_library_declarations_are_rejected() {
    let valid = format!(r#"library("Choir", "./samples/index.json", "{DIGEST}");"#);
    for bad in [
        format!("{valid}\n{valid}"),
        format!(r#"library("Choir", "file:///tmp/index.json", "{DIGEST}");"#),
        format!(r#"library("Choir", "//other.test/index.json", "{DIGEST}");"#),
        r#"library("Choir", "./samples/index.json", "bad-digest");"#.into(),
    ] {
        assert!(SongPackage::compile(&bad).is_err(), "{bad}");
    }
}
