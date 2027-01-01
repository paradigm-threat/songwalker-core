//! Songwalker source and asset archives.

use crate::ast::{Expr, Statement};
use flate2::{Compression, GzBuilder, bufread::GzDecoder};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashMap};
use std::io::{Cursor, Read, Seek, SeekFrom, Write};
use std::ops::Range;
use url::Url;
use wasm_bindgen::prelude::*;

const MAGIC: &[u8; 4] = b"SWA\x01";
const HEADER_BYTES: usize = MAGIC.len() + 4;
pub const PUBLISH_LIMIT: usize = 5_000_000;
const MAX_MANIFEST_BYTES: usize = 256 * 1024;
const MAX_EXPANDED_BYTES: usize = 32 * 1024 * 1024;
const MAX_FILES: usize = 512;
const MAX_SOURCE_BYTES: usize = 256 * 1024;
const MAX_INCLUDE_DEPTH: usize = 24;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub entry: String,
    pub files: Vec<FileEntry>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FileEntry {
    pub path: String,
    pub sha256: String,
    pub size: usize,
    pub storage: Storage,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Storage {
    Embedded { packed_bytes: usize },
    External { url: String },
}

pub struct Archive {
    manifest: Manifest,
    bytes: Vec<u8>,
    ranges: HashMap<String, Range<usize>>,
    files: HashMap<String, usize>,
}

type Layout = (Manifest, HashMap<String, Range<usize>>, HashMap<String, usize>);

fn read_layout(mut reader: impl Read, length: usize) -> Result<Layout, String> {
    let mut header = [0; HEADER_BYTES];
    if length >= PUBLISH_LIMIT || length < HEADER_BYTES
        || reader.read_exact(&mut header).is_err() || !Archive::is_archive(&header)
    {
        return Err("Invalid Songwalker archive header or download size".into());
    }
    let manifest_len = u32::from_le_bytes(
        header[MAGIC.len()..].try_into().expect("fixed-size archive length")
    ) as usize;
    if manifest_len > MAX_MANIFEST_BYTES || manifest_len > length - HEADER_BYTES {
        return Err("Invalid Songwalker archive manifest length".into());
    }
    let mut data = vec![0; manifest_len];
    reader.read_exact(&mut data).map_err(|error| error.to_string())?;
    let manifest: Manifest = serde_json::from_slice(&data)
        .map_err(|error| format!("Invalid Songwalker archive manifest: {error}"))?;
    if manifest.files.len() > MAX_FILES {
        return Err("Songwalker archive has too many files".into());
    }
    let manifest_end = HEADER_BYTES + manifest_len;
    let mut offset = manifest_end;
    let mut expanded = 0;
    let mut files = HashMap::new();
    let mut ranges = HashMap::new();
    let mut references = BTreeSet::new();
    for (index, file) in manifest.files.iter().enumerate() {
        if !valid_path(&file.path)
            || files.insert(file.path.clone(), index).is_some()
            || file.sha256.len() != 64
            || !file.sha256.bytes().all(|byte| byte.is_ascii_hexdigit())
            || file.size > MAX_EXPANDED_BYTES
        {
            return Err(format!("Invalid or duplicate archive file '{}'", file.path));
        }
        if let Some(reference) = &file.reference
            && (!valid_reference(reference) || !references.insert(reference.as_str()))
        {
            return Err(format!(
                "Invalid or duplicate asset reference '{reference}'"
            ));
        }
        match &file.storage {
            Storage::Embedded { packed_bytes } => {
                expanded += file.size;
                if expanded > MAX_EXPANDED_BYTES
                    || *packed_bytes == 0
                    || *packed_bytes > length - offset
                {
                    return Err(
                        "Songwalker archive exceeds its expanded size or has a truncated entry"
                            .into(),
                    );
                }
                let end = offset + packed_bytes;
                ranges.insert(file.path.clone(), offset..end);
                offset = end;
            }
            Storage::External { url } => {
                if !valid_https(url) || file.reference.is_none() {
                    return Err(format!("Invalid external archive asset '{}'", file.path));
                }
            }
        }
    }
    if offset != length
        || !manifest.entry.ends_with(".sw")
        || !ranges.contains_key(&manifest.entry)
        || files
            .get(&manifest.entry)
            .is_some_and(|index| manifest.files[*index].reference.is_some())
    {
        return Err("Songwalker archive has trailing bytes or no embedded entry source".into());
    }
    Ok((manifest, ranges, files))
}

fn decode_file(file: &FileEntry, packed: &[u8]) -> Result<Vec<u8>, String> {
    let path = &file.path;
    let mut decoder = GzDecoder::new(packed);
    let mut output = Vec::new();
    decoder
        .by_ref()
        .take(file.size as u64 + 1)
        .read_to_end(&mut output)
        .map_err(|error| format!("Could not decompress '{path}': {error}"))?;
    if output.len() != file.size
        || !decoder.into_inner().is_empty()
        || hash(&output) != file.sha256.to_ascii_lowercase()
    {
        return Err(format!(
            "Archive file '{path}' failed its size or digest check"
        ));
    }
    Ok(output)
}

pub fn read_entry_source(mut reader: impl Read + Seek) -> Result<String, String> {
    let length = reader.seek(SeekFrom::End(0)).map_err(|error| error.to_string())?;
    let length = usize::try_from(length).map_err(|_| "Archive size is not representable")?;
    reader.seek(SeekFrom::Start(0)).map_err(|error| error.to_string())?;
    let (manifest, ranges, files) = read_layout(&mut reader, length)?;
    let file = &manifest.files[files[&manifest.entry]];
    if file.size > MAX_SOURCE_BYTES {
        return Err("Archive entry source is too large".into());
    }
    let range = &ranges[&manifest.entry];
    reader.seek(SeekFrom::Start(range.start as u64)).map_err(|error| error.to_string())?;
    let mut packed = vec![0; range.len()];
    reader.read_exact(&mut packed).map_err(|error| error.to_string())?;
    String::from_utf8(decode_file(file, &packed)?)
        .map_err(|_| "Expected UTF-8 archive entry source".into())
}

impl Archive {
    pub fn is_archive(bytes: &[u8]) -> bool {
        bytes.starts_with(MAGIC)
    }

    pub fn open(bytes: Vec<u8>) -> Result<Self, String> {
        let length = bytes.len();
        let (manifest, ranges, files) = read_layout(Cursor::new(&bytes), length)?;
        Ok(Self { manifest, bytes, ranges, files })
    }

    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    pub fn file(&self, path: &str) -> Result<Vec<u8>, String> {
        let range = self
            .ranges
            .get(path)
            .ok_or_else(|| format!("Archive file '{path}' is not embedded"))?;
        let file = &self.manifest.files[self.files[path]];
        decode_file(file, &self.bytes[range.clone()])
    }

    pub fn source(&self, path: &str) -> Result<String, String> {
        let entry = self
            .files
            .get(path)
            .map(|index| &self.manifest.files[*index]);
        if !entry.is_some_and(|file| file.reference.is_none() && file.size <= MAX_SOURCE_BYTES)
            || !path.ends_with(".sw")
        {
            return Err(format!("Invalid Songwalker source file '{path}'"));
        }
        String::from_utf8(self.file(path)?)
            .map_err(|_| format!("Expected UTF-8 source in '{path}'"))
    }

    /// Format embedded sources and keep the packed assets, references, and external links.
    pub fn format_sources(&self, style: crate::formatter::Style) -> Result<Vec<u8>, String> {
        let mut builder = Builder::new(self.manifest.entry.clone());
        let mut changed = false;
        for entry in &self.manifest.files {
            if entry.reference.is_none() && entry.path.ends_with(".sw") {
                let before = self.source(&entry.path)?;
                let after = crate::formatter::format_fragment(&before, style)
                    .map_err(|error| format!("{}: {error}", entry.path))?;
                if before != after {
                    builder.append(entry.path.clone(), after.as_bytes(), None, None)?;
                    changed = true;
                    continue;
                }
            }
            let packed = self.ranges.get(&entry.path)
                .map_or_else(Vec::new, |range| self.bytes[range.clone()].to_vec());
            builder.files.push((entry.clone(), packed, None));
        }
        let before = self.playback_source(None)?;
        if !changed {
            crate::formatter::playback_signature(&before)?;
            return Ok(self.bytes.clone());
        }
        let reopened = builder.encode()?;
        let after = reopened.playback_source(None)?;
        crate::formatter::verify_equivalent(&before, &after)?;
        Ok(reopened.bytes)
    }

    /// Expand local top-level includes in declaration order without changing the archived source.
    pub fn playback_source(&self, entry_source: Option<&str>) -> Result<String, String> {
        let mut chain = Vec::new();
        let mut output = String::new();
        self.expand(&self.manifest.entry, entry_source, &mut chain, &mut output)?;
        Ok(output)
    }

    fn expand(
        &self,
        path: &str,
        override_source: Option<&str>,
        chain: &mut Vec<String>,
        output: &mut String,
    ) -> Result<(), String> {
        if chain.len() == MAX_INCLUDE_DEPTH || chain.iter().any(|part| part == path) {
            return Err(format!(
                "Recursive or deeply nested Songwalker include '{path}'"
            ));
        }
        let source = match override_source {
            Some(source) => source.to_owned(),
            None => self.source(path)?,
        };
        chain.push(path.to_owned());
        let program = crate::parse(&source).map_err(|error| format!("{path}: {error}"))?;
        let mut cursor = 0;
        for statement in &program.statements {
            let Statement::TrackCall {
                name,
                args,
                velocity,
                play_duration,
                step,
                ..
            } = statement
            else {
                continue;
            };
            if name != "include" {
                continue;
            }
            let [Expr::StringLit(child)] = args.as_slice() else {
                return Err("include expects one quoted local Songwalker source path".into());
            };
            let child = child.strip_prefix("./").unwrap_or(child);
            if !valid_path(child) || velocity.is_some() || play_duration.is_some() || step.is_some()
            {
                return Err(format!("Invalid local Songwalker include '{child}'"));
            }
            let (start, end) = statement.span();
            append_source(output, &source[cursor..start])?;
            append_source(output, "\n")?;
            let resolved = match path.rsplit_once('/') {
                Some((directory, _)) => format!("{directory}/{child}"),
                None => child.to_owned(),
            };
            self.expand(&resolved, None, chain, output)?;
            append_source(output, "\n")?;
            cursor = after_statement(&source, end);
        }
        append_source(output, &source[cursor..])?;
        chain.pop();
        Ok(())
    }
}

fn after_statement(source: &str, end: usize) -> usize {
    let trailing = source[end..].trim_start_matches([' ', '\t']);
    if trailing.starts_with(';') { source.len() - trailing.len() + 1 } else { end }
}

fn append_source(output: &mut String, fragment: &str) -> Result<(), String> {
    if fragment.len() > MAX_SOURCE_BYTES - output.len() {
        return Err("Expanded Songwalker source exceeds 256 KiB".into());
    }
    output.push_str(fragment);
    Ok(())
}

pub struct Builder {
    entry: String,
    files: Vec<(FileEntry, Vec<u8>, Option<String>)>,
}

impl Builder {
    pub fn new(entry: String) -> Self {
        Self {
            entry,
            files: Vec::new(),
        }
    }

    pub fn append(
        &mut self,
        path: String,
        data: &[u8],
        reference: Option<String>,
        external_url: Option<String>,
    ) -> Result<(), String> {
        if self.files.len() == MAX_FILES
            || !valid_path(&path)
            || self.files.iter().any(|(file, _, _)| file.path == path)
            || data.len() > MAX_EXPANDED_BYTES
            || reference
                .as_deref()
                .is_some_and(|value| !valid_reference(value))
            || external_url
                .as_deref()
                .is_some_and(|value| !valid_https(value) || reference.is_none())
        {
            return Err(format!("Invalid archive asset '{path}'"));
        }
        let mut writer = GzBuilder::new()
            .mtime(0)
            .write(Vec::new(), Compression::default());
        writer.write_all(data).map_err(|error| error.to_string())?;
        let compressed = writer.finish().map_err(|error| error.to_string())?;
        let entry = FileEntry {
            path,
            sha256: hash(data),
            size: data.len(),
            storage: Storage::Embedded {
                packed_bytes: compressed.len(),
            },
            reference,
        };
        self.files.push((entry, compressed, external_url));
        Ok(())
    }

    pub fn link(
        &mut self,
        path: String,
        reference: String,
        url: String,
        sha256: String,
        size: usize,
    ) {
        self.files.push((
            FileEntry {
                path,
                sha256,
                size,
                storage: Storage::External { url },
                reference: Some(reference),
            },
            Vec::new(),
            None,
        ));
    }

    /// Embed as much as will fit, moving the largest compressed assets to their pinned links first.
    pub fn finish(self) -> Result<Vec<u8>, String> {
        let archive = self.encode()?;
        let source = archive.playback_source(None)?;
        let program = crate::parse(&source).map_err(|error| error.to_string())?;
        crate::compiler::compile_for_editor(&program)?;
        Ok(archive.bytes)
    }

    fn encode(mut self) -> Result<Archive, String> {
        self.files.sort_by(|a, b| a.0.path.cmp(&b.0.path));
        let mut manifest = Manifest {
            entry: self.entry,
            files: self.files.iter().map(|(file, _, _)| file.clone()).collect(),
        };
        let mut candidates: Vec<_> = self
            .files
            .iter()
            .enumerate()
            .filter_map(|(index, (_, packed, link))| {
                link.as_ref().map(|link| (index, packed.len(), link))
            })
            .collect();
        candidates.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        let mut candidates = candidates.into_iter();
        let serialized = loop {
            let encoded = serde_json::to_vec(&manifest).map_err(|error| error.to_string())?;
            if encoded.len() > MAX_MANIFEST_BYTES {
                return Err("Songwalker archive manifest exceeds its size limit".into());
            }
            let mut bytes = HEADER_BYTES + encoded.len();
            let mut expanded = 0;
            for file in &manifest.files {
                if let Storage::Embedded { packed_bytes } = file.storage {
                    bytes += packed_bytes;
                    expanded += file.size;
                }
            }
            if bytes < PUBLISH_LIMIT && expanded <= MAX_EXPANDED_BYTES {
                break encoded;
            }
            let (index, _, link) = candidates.next().ok_or(
                "Songwalker archive exceeds the size limit; provide links for larger assets",
            )?;
            manifest.files[index].storage = Storage::External {
                url: link.to_owned(),
            };
        };
        let mut bytes = MAGIC.to_vec();
        bytes.extend((serialized.len() as u32).to_le_bytes());
        bytes.extend(serialized);
        for (entry, (_, packed, _)) in manifest.files.iter().zip(self.files) {
            if matches!(entry.storage, Storage::Embedded { .. }) {
                bytes.extend(packed);
            }
        }
        Archive::open(bytes)
    }
}

fn valid_path(path: &str) -> bool {
    path.len() <= 240
        && path.split('/').all(|part| {
            !part.is_empty()
                && part != "."
                && part != ".."
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
        })
}

fn valid_reference(reference: &str) -> bool {
    let path = reference.strip_prefix("./").unwrap_or(reference);
    valid_https(reference) || valid_path(path.strip_prefix('/').unwrap_or(path))
}

fn valid_https(value: &str) -> bool {
    value.len() <= 2048
        && Url::parse(value).is_ok_and(|url| {
            url.scheme() == "https"
                && url.has_host()
                && url.username().is_empty()
                && url.password().is_none()
                && url.fragment().is_none()
        })
}

fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

#[wasm_bindgen]
pub struct SongArchive(Archive);

#[wasm_bindgen]
impl SongArchive {
    #[wasm_bindgen(constructor)]
    pub fn new(bytes: Vec<u8>) -> Result<SongArchive, JsValue> {
        Archive::open(bytes)
            .map(Self)
            .map_err(|err| JsValue::from_str(&err))
    }

    pub fn manifest_json(&self) -> String {
        serde_json::to_string(self.0.manifest()).expect("archive manifest is serializable")
    }

    pub fn file(&self, path: &str) -> Result<Vec<u8>, JsValue> {
        self.0.file(path).map_err(|err| JsValue::from_str(&err))
    }

    pub fn source(&self, path: &str) -> Result<String, JsValue> {
        self.0.source(path).map_err(|err| JsValue::from_str(&err))
    }

    pub fn playback_source(&self, entry_source: Option<String>) -> Result<String, JsValue> {
        self.0
            .playback_source(entry_source.as_deref())
            .map_err(|err| JsValue::from_str(&err))
    }
}

#[wasm_bindgen]
pub struct SongArchiveBuilder(Option<Builder>);

#[wasm_bindgen]
impl SongArchiveBuilder {
    #[wasm_bindgen(constructor)]
    pub fn new(entry: String) -> Self {
        Self(Some(Builder::new(entry)))
    }

    pub fn append(
        &mut self,
        path: String,
        data: &[u8],
        reference: Option<String>,
        url: Option<String>,
    ) -> Result<(), JsValue> {
        self.0
            .as_mut()
            .ok_or_else(|| JsValue::from_str("Archive builder is closed"))?
            .append(path, data, reference, url)
            .map_err(|err| JsValue::from_str(&err))
    }

    pub fn link(
        &mut self,
        path: String,
        reference: String,
        url: String,
        sha256: String,
        size: usize,
    ) -> Result<(), JsValue> {
        self.0
            .as_mut()
            .ok_or_else(|| JsValue::from_str("Archive builder is closed"))?
            .link(path, reference, url, sha256, size);
        Ok(())
    }

    pub fn finish(&mut self) -> Result<Vec<u8>, JsValue> {
        self.0
            .take()
            .ok_or_else(|| JsValue::from_str("Archive builder is closed"))?
            .finish()
            .map_err(|err| JsValue::from_str(&err))
    }
}
