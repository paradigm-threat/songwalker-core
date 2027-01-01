//! Stable catalog metadata and playback display updates from the score clock.

use std::io::{Read, Seek, SeekFrom};

use serde::{Deserialize, Serialize};

use crate::{
    ast::{Expr, Statement},
    compiler::{EventKind, EventList},
    lexer::Lexer,
    token::Token,
};

const HEADER_LIMIT: usize = 16 * 1024;
const TEXT_LIMIT: usize = 1024;
const TITLE_LIMIT: usize = 256;
const TAG_LIMIT: usize = 48;
const TAG_COUNT: usize = 24;

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Catalog {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artist: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
}

#[derive(Debug, Default, Serialize)]
pub struct Inspection {
    pub catalog: Option<Catalog>,
    pub diagnostics: Vec<String>,
}

/// The leading declaration is optional. Stop reading tokens at its closing brace
/// so score syntax, includes, and instruments cannot affect catalog inspection.
pub fn inspect_source(source: &str) -> Inspection {
    match leading_catalog(source) {
        Ok(catalog) => Inspection { catalog, diagnostics: Vec::new() },
        Err(error) => Inspection { catalog: None, diagnostics: vec![error] },
    }
}

pub fn inspect_file(mut file: impl Read + Seek) -> Result<Inspection, String> {
    let mut magic = [0; 4];
    let mut read = 0;
    while read < magic.len() {
        let count = file.read(&mut magic[read..]).map_err(|error| error.to_string())?;
        if count == 0 { break; }
        read += count;
    }
    file.seek(SeekFrom::Start(0)).map_err(|error| error.to_string())?;
    if crate::archive::Archive::is_archive(&magic[..read]) {
        return Ok(inspect_source(&crate::archive::read_entry_source(file)?));
    }
    let mut header = Vec::new();
    file.take((HEADER_LIMIT + 4) as u64).read_to_end(&mut header)
        .map_err(|error| error.to_string())?;
    let header = match std::str::from_utf8(&header) {
        Ok(text) => text,
        Err(error) if error.error_len().is_none() && header.len() >= HEADER_LIMIT => {
            std::str::from_utf8(&header[..error.valid_up_to()]).map_err(|error| error.to_string())?
        }
        Err(error) => return Err(format!("Invalid UTF-8 source: {error}")),
    };
    Ok(inspect_source(header))
}

fn leading_catalog(source: &str) -> Result<Option<Catalog>, String> {
    let mut limit = source.len().min(HEADER_LIMIT);
    while !source.is_char_boundary(limit) { limit -= 1; }
    let source = &source[..limit];
    let mut lexer = Lexer::new(source.strip_prefix('\u{feff}').unwrap_or(source));
    let mut significant = || loop {
        let token = lexer.next_token().map_err(|error| error.to_string())?;
        if !matches!(token.token, Token::Comment(_) | Token::Newline) { break Ok::<_, String>(token); }
    };
    let first = significant()?;
    if first.token != Token::Ident("song".into())
        || significant()?.token != Token::Dot
        || significant()?.token != Token::Ident("catalog".into())
    {
        return Ok(None);
    }
    if significant()?.token != Token::Eq || significant()?.token != Token::LBrace {
        return Err("song.catalog needs a literal object".into());
    }
    let mut brackets = 0;
    let end = loop {
        let next = significant()?;
        match next.token {
            Token::RBrace if brackets == 0 => break next.span.end,
            Token::LBracket if brackets == 0 => brackets = 1,
            Token::RBracket if brackets == 1 => brackets = 0,
            Token::Colon | Token::Comma | Token::StringLit(_) | Token::Ident(_) => {}
            _ => return Err("Invalid or incomplete leading song.catalog literal".into()),
        }
    };
    let without_bom = source.strip_prefix('\u{feff}').unwrap_or(source);
    let program = crate::parse(&without_bom[first.span.start..end])
        .map_err(|error| error.to_string())?;
    let [Statement::Assignment { target, value, .. }] = program.statements.as_slice() else {
        return Err("Expected one song.catalog declaration".into());
    };
    if target != "song.catalog" { return Err("Expected song.catalog".into()); }
    catalog(value).map(Some)
}

pub(crate) fn catalog(value: &Expr) -> Result<Catalog, String> {
    let Expr::ObjectLit(fields) = value else { return Err("song.catalog needs a literal object".into()); };
    let mut result = Catalog::default();
    let mut seen = std::collections::HashSet::new();
    for (key, value) in fields {
        if !seen.insert(key) { return Err(format!("Duplicate catalog field '{key}'")); }
        match key.as_str() {
            "title" => result.title = Some(text(value, TITLE_LIMIT)?),
            "artist" => result.artist = Some(text(value, TITLE_LIMIT)?),
            "description" => result.description = Some(text(value, TEXT_LIMIT)?),
            "tags" => {
                let Expr::Array(tags) = value else { return Err("Catalog tags need an array of strings".into()); };
                if tags.len() > TAG_COUNT { return Err("Too many catalog tags".into()); }
                for tag in tags {
                    let tag = text(tag, TAG_LIMIT)?;
                    if tag.trim().is_empty() { return Err("Catalog tags cannot be blank".into()); }
                    if !result.tags.contains(&tag) { result.tags.push(tag); }
                }
            }
            _ => return Err(format!("Unknown catalog field '{key}'")),
        }
    }
    Ok(result)
}

fn text(value: &Expr, limit: usize) -> Result<String, String> {
    let Expr::StringLit(value) = value else { return Err("Metadata fields need literal strings".into()); };
    validate_text(value, limit)?;
    Ok(value.clone())
}

fn validate_text(value: &str, limit: usize) -> Result<(), String> {
    if value.len() > limit || value.chars().any(|c| c.is_control() && c != '\n') {
        return Err(format!("Metadata text exceeds {limit} bytes or contains a control character"));
    }
    Ok(())
}

pub(crate) fn display_assignment(target: &str, value: &Expr) -> Result<String, String> {
    text(value, display_limit(target).ok_or("Unknown display field")?)
}

fn display_limit(target: &str) -> Option<usize> {
    match target {
        "song.title" | "song.artist" => Some(TITLE_LIMIT),
        "song.description" => Some(TEXT_LIMIT),
        _ => None,
    }
}

pub(crate) fn is_property(target: &str) -> bool {
    target == "song.catalog" || display_limit(target).is_some()
}

pub(crate) fn validate_property(target: &str, value: &str) -> Option<Result<(), String>> {
    if target == "song.catalog" {
        return Some(serde_json::from_str::<Catalog>(value).map_err(|error| error.to_string()).and_then(|catalog| {
            if catalog.tags.len() > TAG_COUNT { return Err("Too many catalog tags".into()); }
            for (field, limit) in [
                (catalog.title.as_deref(), TITLE_LIMIT),
                (catalog.artist.as_deref(), TITLE_LIMIT),
                (catalog.description.as_deref(), TEXT_LIMIT),
            ] {
                if let Some(field) = field { validate_text(field, limit)?; }
            }
            for tag in catalog.tags { validate_text(&tag, TAG_LIMIT)?; }
            Ok(())
        }));
    }
    display_limit(target).map(|limit| validate_text(value, limit))
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Display {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub description: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DisplayPoint {
    pub seconds: f64,
    pub display: Display,
}

pub fn timeline(score: &EventList) -> Result<Vec<DisplayPoint>, String> {
    let timing = crate::package::score_timing(score)?;
    let mut result: Vec<DisplayPoint> = Vec::new();
    let mut display = Display::default();
    for event in &score.events {
        let EventKind::SetProperty { target, value } = &event.kind else { continue; };
        match target.as_str() {
            "song.catalog" => {
                let catalog: Catalog = serde_json::from_str(value).map_err(|error| error.to_string())?;
                if display.title.is_none() { display.title = catalog.title; }
                if display.artist.is_none() { display.artist = catalog.artist; }
                if display.description.is_none() { display.description = catalog.description; }
            }
            "song.title" => display.title = Some(value.clone()),
            "song.artist" => display.artist = Some(value.clone()),
            "song.description" => display.description = Some(value.clone()),
            _ => continue,
        }
        let seconds = timing.seconds_at(event.time);
        if let Some(last) = result.last_mut().filter(|last| last.seconds == seconds) {
            last.display = display.clone();
        } else {
            result.push(DisplayPoint { seconds, display: display.clone() });
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::package::SongPackage;

    #[test]
    fn indexes_header_without_running_the_score() {
        let inspected = inspect_source("// An original piece.\nsong.catalog = { title: \"Élan\", tags: [\"synth\"] }\n???");
        assert_eq!(inspected.catalog.unwrap().title.as_deref(), Some("Élan"));
        assert!(inspected.diagnostics.is_empty());
        assert!(inspect_source("song.catalog = { title: loadPreset(\"bad\") }").catalog.is_none());
        assert!(inspect_source("track x() {}\nsong.catalog = {}").catalog.is_none());
        assert!(!inspect_source("song.catalog = { tags: [[\"bad\"]] }").diagnostics.is_empty());
    }

    #[test]
    fn indexes_seekable_entry_and_applies_display_at_score_times() {
        let source = "song.catalog = { title: \"Original\", artist: \"Writer\" }\nsong.beatsPerMinute = 120\nC4 2\nsong.title = \"Finale\"\nE4 1";
        let mut builder = crate::archive::Builder::new("score.sw".into());
        builder.append("score.sw".into(), source.as_bytes(), None, None).unwrap();
        builder.append("untouched.dat".into(), &[147; 16384], None, None).unwrap();
        let mut bytes = builder.finish().unwrap();
        *bytes.last_mut().unwrap() ^= 1; // Corrupt an unrelated embedded payload.
        let found = inspect_file(std::io::Cursor::new(bytes)).unwrap();
        assert_eq!(found.catalog, inspect_source(source).catalog);
        let package = SongPackage::compile(source).unwrap();
        let points = timeline(package.score()).unwrap();
        assert_eq!(points[0].display.title.as_deref(), Some("Original"));
        assert_eq!(points[1].seconds, 1.0);
        assert_eq!(points[1].display.title.as_deref(), Some("Finale"));
        assert_eq!(points[1].display.artist.as_deref(), Some("Writer"));
        let plain = SongPackage::compile("song.beatsPerMinute = 120\nC4 2\nE4 1").unwrap();
        let engine = crate::dsp::engine::AudioEngine::new(8_000.0);
        assert_eq!(engine.render(package.score()), engine.render(plain.score()));
    }
}
