use songwalker_core::archive::{Archive, Builder, PUBLISH_LIMIT, Storage};

const TRACK: &str = "track motif() { track.instrument = \"sine\"; A4 1 C5 1 }";
const ENTRY: &str = "include(\"./part.sw\");\nmotif();\n";

fn archive_builder() -> Builder {
    let mut builder = Builder::new("song.sw".to_owned());
    builder
        .append("song.sw".into(), ENTRY.as_bytes(), None, None)
        .unwrap();
    builder
        .append("part.sw".into(), TRACK.as_bytes(), None, None)
        .unwrap();
    builder
}

#[test]
fn archives_round_trip_source_and_includes_without_a_serialized_score() {
    let bytes = archive_builder().finish().unwrap();
    assert_eq!(bytes, archive_builder().finish().unwrap());
    let archive = Archive::open(bytes).unwrap();
    assert_eq!(archive.source("song.sw").unwrap(), ENTRY);
    assert_eq!(archive.source("part.sw").unwrap(), TRACK);
    assert_eq!(archive.manifest().files.len(), 2);
    let expanded = archive.playback_source(None).unwrap();
    let from_archive = songwalker_core::package::SongPackage::compile(&expanded).unwrap();
    let from_text =
        songwalker_core::package::SongPackage::compile(&format!("{TRACK}\nmotif();")).unwrap();
    let engine = songwalker_core::dsp::engine::AudioEngine::new(22_050.0);
    assert_eq!(
        engine.render(from_archive.score()),
        engine.render(from_text.score())
    );
}

#[test]
fn builder_links_large_assets_but_keeps_small_assets_in_the_archive() {
    let mut builder = archive_builder();
    let mut state = 19u32;
    let large: Vec<_> = (0..PUBLISH_LIMIT)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state as u8
        })
        .collect();
    builder
        .append(
            "large.wav".into(),
            &large,
            Some("large.wav".into()),
            Some("https://music.example.com/large.wav".into()),
        )
        .unwrap();
    builder
        .append(
            "small.wav".into(),
            b"small-pcm",
            Some("./small.wav".into()),
            None,
        )
        .unwrap();
    let bytes = builder.finish().unwrap();
    assert!(bytes.len() < PUBLISH_LIMIT);
    let archive = Archive::open(bytes).unwrap();
    let linked = &archive.manifest().files[0];
    assert!(matches!(linked.storage, Storage::External { .. }));
    assert_eq!(linked.size, large.len());
    assert_eq!(archive.file("small.wav").unwrap(), b"small-pcm");
    assert!(archive.file("large.wav").is_err());
}

#[test]
fn rejects_missing_includes_incompatible_version_and_damaged_assets() {
    let mut builder = Builder::new("song.sw".into());
    builder
        .append("song.sw".into(), ENTRY.as_bytes(), None, None)
        .unwrap();
    assert!(builder.finish().is_err());

    let mut bytes = archive_builder().finish().unwrap();
    bytes[3] = 2;
    assert!(Archive::open(bytes).is_err());

    let mut bytes = archive_builder().finish().unwrap();
    let end = bytes.len() - 2;
    bytes[end] ^= 0xff;
    let archive = Archive::open(bytes).unwrap();
    assert!(archive.source("song.sw").is_err());
}
