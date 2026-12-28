use songwalker_core::{archive::{Archive, Builder}, compiler::{compile, EventKind}, migration::convert_timing, parse};

fn notes(source: &str) -> Result<Vec<(String, f64, f64, f64)>, String> {
    Ok(compile(&parse(source).map_err(|error| error.to_string())?)?.events.into_iter()
        .filter_map(|event| match event.kind {
            EventKind::Note { pitch, velocity, gate, .. } => Some((pitch, event.time, velocity, gate)),
            _ => None,
        }).collect())
}

#[test]
fn explicit_notes_and_whitespace_chords_leave_a_wait_to_the_author() {
    let source = r#"
song.timing = "explicit";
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
    assert_eq!(notes(source).unwrap(), [
        ("C4".into(), 0., 100., 1.), ("E4".into(), 0., 100., 0.5),
        ("G4".into(), 0., 100., 0.2), ("C5".into(), 1., 80., 1.),
        ("E5".into(), 1., 68., 0.25), ("G5".into(), 1., 80., 1.), ("Bb5".into(), 1., 100., 1.),
    ]);
}

#[test]
fn conversion_preserves_implicit_steps_relative_to_the_call_context() {
    let legacy = r#"
verse();
track verse() {
    track.noteLength = 1/2;
    [C4, E4, G4]
    track.noteLength = 1/4;
    for (let i = 0; i < 2; i++) {
        D4 F4@0.8
    }
}
"#;
    let converted = convert_timing(legacy).unwrap();
    assert_eq!(notes(&converted), notes(legacy));
    assert!(converted.contains("D4 . F4@0.8 ."));
    assert_eq!(convert_timing(&converted).unwrap(), converted);
}

#[test]
fn kit_alias_names_are_scoped_and_can_preserve_existing_trigger_keys() {
    let source = r#"
song.timing = "explicit";
const first = Oscillator();
first.noteNames = { k: "C2", h: "F#2" };
const second = Oscillator();
second.noteNames = { k: "D2" };
drums(first) 1;
drums(second);
track drums(kit) { track.instrument = kit; k*87@0.5; }
"#;
    assert_eq!(notes(source).unwrap(), [("C2".into(), 0., 87., 0.5), ("D2".into(), 1., 87., 0.5)]);
    assert!(notes(&source.replace("k*87", "missing*87")).unwrap_err().contains("Unknown hit 'missing'"));
    assert!(notes(&source.replace("k: \"D2\"", "k: \"D2\", k: \"C3\"")).unwrap_err().contains("duplicate"));
}

#[test]
fn archives_enforce_one_timing_mode_and_keep_the_entry_header() {
    let explicit: &[u8] = b"song.timing = \"explicit\";\n";
    let mut valid = Builder::new("song.sw".into());
    valid.append("song.sw".into(), &[explicit, b"include(\"part.sw\");\nhit();"].concat(), None, None).unwrap();
    valid.append("part.sw".into(), &[explicit, b"track hit() { C4 E4 }"].concat(), None, None).unwrap();
    let source = Archive::open(valid.finish().unwrap()).unwrap().playback_source(None).unwrap();
    assert_eq!(source.matches("song.timing").count(), 1);
    assert_eq!(notes(&source).unwrap()[1].1, 0.);
    let mut mixed = Builder::new("song.sw".into());
    mixed.append("song.sw".into(), &[explicit, b"include(\"part.sw\");\nhit();"].concat(), None, None).unwrap();
    mixed.append("part.sw".into(), b"track hit() { C4 E4 }", None, None).unwrap();
    let error = mixed.finish().unwrap_err();
    assert!(error.contains("same timing format"));
}
