use songwalker_core::{
    archive::{Archive, Builder},
    compiler::{EventKind, compile},
    parse,
};

fn notes(source: &str) -> Result<Vec<(String, f64, f64, f64)>, String> {
    Ok(compile(&parse(source).map_err(|error| error.to_string())?)?
        .events
        .into_iter()
        .filter_map(|event| match event.kind {
            EventKind::Note {
                pitch,
                velocity,
                gate,
                ..
            } => Some((pitch, event.time, velocity, gate)),
            _ => None,
        })
        .collect())
}

#[test]
fn notes_and_whitespace_chords_leave_a_wait_to_the_author() {
    let source = r#"
outer();
track outer() { hit(); }
track hit() {
    C4@1 E4@0.5
    G4@0.2
    1
    [C5 E5*68@0.25 G5] *80@1
    Bb5
}
"#;
    assert_eq!(
        notes(source).unwrap(),
        [
            ("C4".into(), 0., 100., 1.),
            ("E4".into(), 0., 100., 0.5),
            ("G4".into(), 0., 100., 0.2),
            ("C5".into(), 1., 80., 1.),
            ("E5".into(), 1., 68., 0.25),
            ("G5".into(), 1., 80., 1.),
            ("Bb5".into(), 1., 100., 1.),
        ]
    );
}

#[test]
fn retired_dialect_and_effect_spellings_fail_with_actionable_errors() {
    for (source, expected) in [
        (r#"song.timing = "explicit";"#, "explicit waits"),
        (r#"song.trackState = "isolated";"#, "isolated track state"),
        ("track.beatsPerMinute = 80;", "Use song.*"),
        (
            "part(); track part() { track.delayMix = 0.5; C4 }",
            "standalone effects",
        ),
        ("part(); track part() { rest 1; C4 }", "Unknown hit 'rest'"),
    ] {
        assert!(notes(source).unwrap_err().contains(expected), "{source}");
    }
}

#[test]
fn kit_alias_names_are_scoped_and_can_preserve_trigger_keys() {
    let source = r#"
const first = Oscillator();
first.noteNames = { k: "C2", h: "F#2" };
const second = Oscillator();
second.noteNames = { k: "D2" };
drums(first) 1;
drums(second);
track drums(kit) { track.instrument = kit; k*87@0.5; }
"#;
    assert_eq!(
        notes(source).unwrap(),
        [("C2".into(), 0., 87., 0.5), ("D2".into(), 1., 87., 0.5)]
    );
    assert!(
        notes(&source.replace("k*87", "missing*87"))
            .unwrap_err()
            .contains("Unknown hit 'missing'")
    );
    assert!(
        notes(&source.replace("k: \"D2\"", "k: \"D2\", k: \"C3\""))
            .unwrap_err()
            .contains("duplicate")
    );
}

#[test]
fn archives_use_the_same_grammar_in_every_source_file() {
    let mut builder = Builder::new("song.sw".into());
    builder
        .append(
            "song.sw".into(),
            b"include(\"part.sw\");\nhit();",
            None,
            None,
        )
        .unwrap();
    builder
        .append("part.sw".into(), b"track hit() { C4 E4 }", None, None)
        .unwrap();
    let source = Archive::open(builder.finish().unwrap())
        .unwrap()
        .playback_source(None)
        .unwrap();
    assert_eq!(notes(&source).unwrap()[1].1, 0.);
}

#[test]
fn song_root_notes_and_dotted_waits_share_the_track_clock() {
    let source = r#"
C4*60@0.5.
[D4@0.25 F4@0.75] 2;
C4*80();
G4@1;
track C4() { A4@1; }
"#;
    assert_eq!(
        notes(source).unwrap(),
        [
            ("C4".into(), 0., 60., 0.5),
            ("D4".into(), 1., 100., 0.25),
            ("F4".into(), 1., 100., 0.75),
            ("G4".into(), 3., 100., 1.),
            ("A4".into(), 3., 100. * (80. / 127.), 1.),
        ]
    );
}
