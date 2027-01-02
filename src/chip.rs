//! Chip-song instruments: exact SPC/NSF renders, mute, samples, and optional enhancements.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::dsp::tuner::detect_pitch;

const HARD_STOP_MS: u32 = 600_000;
const FADE_MS: u32 = 8_000;
const LONG_MS: u32 = 240_000;
const STEP_MS: u32 = 16;
const MIN_LOOP_MS: u32 = 1_000;
const CONFIRM_STEPS: usize = 16;
const SILENCE_END_MS: u32 = 3_000;
const MAX_CHIP_FRAMES: usize = 600 * 96_000;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChipEnhance {
    #[serde(default)]
    pub snes_filter: bool,
    #[serde(default)]
    pub stereo_separation: f64,
    #[serde(default)]
    pub echo: bool,
    #[serde(default)]
    pub pan: Vec<f64>,
    #[serde(default)]
    pub stereoize: f64,
    #[serde(default)]
    pub highpass: f64,
    #[serde(default)]
    pub lowpass: f64,
    #[serde(default)]
    pub dc_block: bool,
    #[serde(default)]
    pub declick: bool,
    #[serde(default)]
    pub noise_reduction: f64,
    #[serde(default)]
    pub normalize: bool,
}

impl Default for ChipEnhance {
    fn default() -> Self {
        Self {
            snes_filter: false,
            stereo_separation: 0.0,
            echo: true,
            pan: Vec::new(),
            stereoize: 0.0,
            highpass: 0.0,
            lowpass: 0.0,
            dc_block: false,
            declick: false,
            noise_reduction: 0.0,
            normalize: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChipSettings {
    pub file: String,
    #[serde(default = "song_mode")]
    pub mode: String,
    #[serde(default = "first_track")]
    pub track: u32,
    #[serde(default)]
    pub mute: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample: Option<String>,
    #[serde(default = "polyphonic")]
    pub overlap: String,
    #[serde(default = "natural")]
    pub release: String,
    #[serde(default)]
    pub enhance: ChipEnhance,
}

fn song_mode() -> String { "song".into() }
fn first_track() -> u32 { 1 }
fn polyphonic() -> String { "polyphonic".into() }
fn natural() -> String { "natural".into() }

impl ChipSettings {
    pub fn validate(&self) -> Result<(), String> {
        if self.file.is_empty() || self.file.len() > 512 {
            return Err("Chip file path is required".into());
        }
        if !matches!(self.mode.as_str(), "song" | "sample") {
            return Err("Chip mode must be song or sample".into());
        }
        if self.track == 0 || self.track > 256 {
            return Err("Chip track must be 1 to 256".into());
        }
        if !matches!(self.overlap.as_str(), "polyphonic" | "retrigger") {
            return Err("Chip overlap must be polyphonic or retrigger".into());
        }
        if !matches!(self.release.as_str(), "natural" | "gate") {
            return Err("Chip release must be natural or gate".into());
        }
        if self.mode == "sample" && self.sample.as_deref().unwrap_or("").is_empty() {
            return Err("Chip sample mode needs a sample name".into());
        }
        let enhance = &self.enhance;
        if !(0.0..=2.0).contains(&enhance.stereo_separation)
            || !(0.0..=1.0).contains(&enhance.stereoize)
            || !(0.0..=1.0).contains(&enhance.noise_reduction)
            || enhance.pan.iter().any(|pan| !(-1.0..=1.0).contains(pan))
        {
            return Err("Chip enhancement values are out of range".into());
        }
        Ok(())
    }

    pub fn cache_key(&self, digest: &str, sample_rate: u32) -> String {
        let mut hasher = Sha256::new();
        hasher.update(digest.as_bytes());
        hasher.update(sample_rate.to_le_bytes());
        hasher.update(serde_json::to_vec(self).unwrap_or_default());
        format!("{:x}", hasher.finalize())
    }
}

#[derive(Clone, Debug)]
pub struct ChipBuffer {
    pub key: String,
    pub left: Arc<[f32]>,
    pub right: Arc<[f32]>,
    pub root_hz: f64,
    pub pitched: bool,
    pub loop_start: Option<usize>,
}

#[derive(Clone, Debug, Serialize)]
pub struct ChipInspection {
    pub voices: Vec<String>,
    pub samples: Vec<String>,
}

struct ChipBank {
    files: HashMap<String, Vec<u8>>,
    buffers: HashMap<String, ChipBuffer>,
    voice_peaks: HashMap<String, Arc<[f32]>>,
}

fn bank() -> &'static Mutex<ChipBank> {
    static BANK: OnceLock<Mutex<ChipBank>> = OnceLock::new();
    BANK.get_or_init(|| Mutex::new(ChipBank { files: HashMap::new(), buffers: HashMap::new(), voice_peaks: HashMap::new() }))
}

pub fn provide_file(name: &str, bytes: Vec<u8>) {
    if let Ok(mut bank) = bank().lock() {
        bank.files.insert(name.to_string(), bytes);
    }
}

pub fn file_bytes(name: &str) -> Option<Vec<u8>> {
    bank().lock().ok()?.files.get(name).cloned()
}

pub fn register_buffer(buffer: ChipBuffer) {
    if let Ok(mut bank) = bank().lock() {
        bank.buffers.insert(buffer.key.clone(), buffer);
    }
}

pub fn register_voice_peaks(key: &str, peaks: &[f32]) {
    if peaks.len() < 8 || peaks.len() % 8 != 0 || peaks.len() > 8 * (600 * 50 + 4) {
        return;
    }
    if let Ok(mut bank) = bank().lock() {
        // Only attach data to a prepared file and limit the auxiliary cache.
        if !bank.buffers.contains_key(key) {
            return;
        }
        if bank.voice_peaks.len() >= 64 && !bank.voice_peaks.contains_key(key) {
            bank.voice_peaks.clear();
        }
        bank.voice_peaks.insert(key.to_string(), peaks.to_vec().into());
    }
}

pub fn voice_peaks(key: &str, position: f64, sample_rate: f64) -> Option<[f32; 8]> {
    let bank = bank().lock().ok()?;
    let values = bank.voice_peaks.get(key)?;
    let window = ((position * 50.0 / sample_rate) as usize).min(values.len() / 8 - 1);
    values.get(window * 8..window * 8 + 8)?.try_into().ok()
}

pub fn buffer_for(settings: &ChipSettings, sample_rate: u32) -> Result<ChipBuffer, String> {
    let bytes = file_bytes(&settings.file).ok_or_else(|| format!("Chip file '{}' is not prepared", settings.file))?;
    let digest = format!("{:x}", Sha256::digest(&bytes));
    let key = settings.cache_key(&digest, sample_rate);
    if let Ok(bank) = bank().lock() {
        if let Some(hit) = bank.buffers.get(&key) {
            return Ok(hit.clone());
        }
    }
    if let Some(hit) = disk_load(&key) {
        register_buffer(hit.clone());
        return Ok(hit);
    }
    let rendered = render(settings, &bytes, sample_rate)?;
    register_buffer(rendered.clone());
    disk_store(&rendered);
    Ok(rendered)
}

/// Number of songs in a chip file.
pub fn track_count(bytes: &[u8]) -> Result<u32, String> {
    native::track_count(bytes)
}

/// Planned playback length for one chip track, in seconds.
pub fn song_seconds(bytes: &[u8], track: u32) -> Result<f64, String> {
    native::song_seconds(bytes, track)
}

/// Render each voice alone so a converter can follow onsets, pitch, and level.
pub fn render_isolated_voices(
    bytes: &[u8],
    track: u32,
    seconds: f64,
    sample_rate: u32,
) -> Result<Vec<(String, Vec<f32>)>, String> {
    native::render_isolated_voices(bytes, track, seconds, sample_rate)
}

pub fn inspect(bytes: &[u8]) -> Result<ChipInspection, String> {
    inspect_prepared(bytes)
}

pub fn inspect_prepared(bytes: &[u8]) -> Result<ChipInspection, String> {
    let voices = match voice_names(bytes) {
        Ok(voices) => voices,
        Err(_) if cfg!(target_arch = "wasm32") => {
            if bytes.starts_with(b"SNES-SPC700") {
                (1..=8).map(|index| format!("DSP {index}")).collect()
            } else {
                ["Square 1", "Square 2", "Triangle", "Noise", "DMC"]
                    .into_iter()
                    .map(str::to_string)
                    .collect()
            }
        }
        Err(error) => return Err(error),
    };
    let mut samples = Vec::new();
    if bytes.starts_with(b"SNES-SPC700") {
        samples.extend(spc_sample_names(bytes)?);
    } else {
        samples.extend(voices.iter().cloned());
    }
    Ok(ChipInspection { voices, samples })
}

pub fn render(settings: &ChipSettings, bytes: &[u8], sample_rate: u32) -> Result<ChipBuffer, String> {
    settings.validate()?;
    let digest = format!("{:x}", Sha256::digest(bytes));
    let key = settings.cache_key(&digest, sample_rate);
    if settings.mode == "sample" {
        return render_sample(settings, bytes, sample_rate, key);
    }
    let (mut left, mut right) = render_song(bytes, settings, sample_rate)?;
    apply_enhancements(&mut left, &mut right, sample_rate, &settings.enhance);
    if left.len() > MAX_CHIP_FRAMES {
        return Err("Chip render exceeds the prepared frame limit".into());
    }
    Ok(ChipBuffer {
        key,
        left: left.into(),
        right: right.into(),
        root_hz: 440.0,
        pitched: false,
        loop_start: None,
    })
}

fn render_sample(settings: &ChipSettings, bytes: &[u8], sample_rate: u32, key: String) -> Result<ChipBuffer, String> {
    let sample = settings.sample.clone().unwrap_or_default();
    if let Some(srcn) = sample.strip_prefix("srcn:") {
        let srcn: u8 = srcn.parse().map_err(|_| "SPC sample must be srcn:NN")?;
        let extracted = extract_spc_sample(bytes, srcn)?;
        let mut mono: Vec<f32> = extracted.pcm.iter().map(|sample| f32::from(*sample) / 32768.0).collect();
        resample_to(&mut mono, 32_000, sample_rate);
        let pcm: Vec<f64> = mono.iter().map(|sample| f64::from(*sample)).collect();
        let estimate = detect_pitch(&pcm, sample_rate, None, None);
        let root = if estimate.frequency > 20.0 { estimate.frequency } else { 261.63 };
        let loop_start = extracted.loop_start.map(|start| {
            ((start as u64) * u64::from(sample_rate) / 32_000) as usize
        });
        return Ok(ChipBuffer {
            key,
            left: mono.clone().into(),
            right: mono.into(),
            root_hz: root,
            pitched: true,
            loop_start,
        });
    }
    let mut solo = settings.clone();
    solo.mode = "song".into();
    solo.mute = voice_names(bytes)?
        .into_iter()
        .filter(|name| name != &sample)
        .collect();
    let (left, right) = render_song_limited(bytes, &solo, sample_rate, 1_500)?;
    let mut mono: Vec<f32> = left.iter().zip(&right).map(|(l, r)| 0.5 * (l + r)).collect();
    let noise = sample.eq_ignore_ascii_case("Noise");
        let root = if noise {
            440.0
        } else {
            let pcm: Vec<f64> = mono.iter().map(|sample| f64::from(*sample)).collect();
            let estimate = detect_pitch(&pcm, sample_rate, None, None);
            if estimate.frequency > 20.0 { estimate.frequency } else { 440.0 }
        };
    if mono.len() > sample_rate as usize {
        mono.truncate(sample_rate as usize);
    }
    Ok(ChipBuffer {
        key,
        left: mono.clone().into(),
        right: mono.into(),
        root_hz: root,
        pitched: !noise,
        loop_start: Some(0),
    })
}

struct SpcSample {
    pcm: Vec<i16>,
    loop_start: Option<usize>,
}

fn spc_sample_names(bytes: &[u8]) -> Result<Vec<String>, String> {
    Ok(extract_spc_samples(bytes)?.into_iter().map(|(srcn, _)| format!("srcn:{srcn:02}")).collect())
}

fn extract_spc_sample(bytes: &[u8], srcn: u8) -> Result<SpcSample, String> {
    extract_spc_samples(bytes)?
        .into_iter()
        .find(|(index, _)| *index == srcn)
        .map(|(_, sample)| sample)
        .ok_or_else(|| format!("SPC sample srcn:{srcn:02} was not found"))
}

fn extract_spc_samples(bytes: &[u8]) -> Result<Vec<(u8, SpcSample)>, String> {
    if bytes.len() < 0x10180 || !bytes.starts_with(b"SNES-SPC700 Sound File Data v0.30") {
        return Err("File is not an SPC snapshot".into());
    }
    let ram = &bytes[0x100..0x10100];
    let dsp = &bytes[0x10100..0x10180];
    let dir = (dsp[0x5d] as usize) << 8;
    let mut samples = Vec::new();
    for srcn in 0..=255u8 {
        let entry = dir + srcn as usize * 4;
        if entry + 4 > ram.len() {
            break;
        }
        let start = u16::from_le_bytes([ram[entry], ram[entry + 1]]);
        let loop_addr = u16::from_le_bytes([ram[entry + 2], ram[entry + 3]]);
        if start == 0 || start >= 0xffc0 {
            continue;
        }
        let Some((brr, loops)) = read_brr(ram, start) else { continue };
        let loop_offset = loops.then_some(loop_addr.wrapping_sub(start) as usize);
        let Some((pcm, loop_start)) = decode_brr(&brr, loop_offset) else { continue };
        if pcm.len() < 128 {
            continue;
        }
        samples.push((srcn, SpcSample { pcm, loop_start }));
    }
    Ok(samples)
}

fn read_brr(ram: &[u8], start: u16) -> Option<(Vec<u8>, bool)> {
    let mut data = Vec::new();
    let mut offset = start as usize;
    let mut loops = false;
    loop {
        if offset + 9 > ram.len() || data.len() > 0x10000 {
            return None;
        }
        let block = &ram[offset..offset + 9];
        data.extend_from_slice(block);
        loops |= block[0] & 0x02 != 0;
        offset = (offset + 9) & 0xffff;
        if block[0] & 0x01 != 0 {
            break;
        }
        if offset == start as usize {
            return None;
        }
    }
    Some((data, loops))
}

fn decode_brr(data: &[u8], loop_offset: Option<usize>) -> Option<(Vec<i16>, Option<usize>)> {
    if data.len() < 9 {
        return None;
    }
    let mut pcm = Vec::new();
    let mut prev1 = 0i32;
    let mut prev2 = 0i32;
    let mut offset = 0usize;
    while offset + 9 <= data.len() {
        let header = data[offset];
        let shift = header >> 4;
        let filter = (header >> 2) & 0x03;
        let end = header & 0x01 != 0;
        for index in 0..8 {
            let byte = data[offset + 1 + index];
            for nibble in [byte >> 4, byte & 0x0f] {
                let mut sample = nibble as i32;
                if sample >= 8 { sample -= 16; }
                sample = if shift <= 12 { (sample << shift) >> 1 } else { (sample >> 3) << 12 };
                sample = match filter {
                    1 => sample + ((prev1 * 15) >> 5),
                    2 => sample + ((prev1 * 61) >> 6) - ((prev2 * 15) >> 5),
                    3 => sample + ((prev1 * 115) >> 7) - ((prev2 * 13) >> 4),
                    _ => sample,
                };
                sample = sample.clamp(-32768, 32767);
                prev2 = prev1;
                prev1 = sample;
                pcm.push(sample as i16);
            }
        }
        offset += 9;
        if end { break; }
    }
    if pcm.is_empty() { return None; }
    let loop_start = loop_offset.and_then(|start| (start % 9 == 0).then_some((start / 9) * 16));
    Some((pcm, loop_start))
}

fn resample_to(samples: &mut Vec<f32>, from: u32, to: u32) {
    if from == to || samples.is_empty() { return; }
    let out_len = ((samples.len() as u64) * u64::from(to) / u64::from(from)).max(1) as usize;
    let mut out = vec![0.0; out_len];
    for (index, slot) in out.iter_mut().enumerate() {
        let src = index as f64 * f64::from(from) / f64::from(to);
        let left = src.floor() as usize;
        let frac = (src - left as f64) as f32;
        let a = samples[left.min(samples.len() - 1)];
        let b = samples[(left + 1).min(samples.len() - 1)];
        *slot = a + (b - a) * frac;
    }
    *samples = out;
}

#[cfg(not(target_arch = "wasm32"))]
fn disk_path(key: &str) -> Option<std::path::PathBuf> {
    let root = std::env::var_os("XDG_CACHE_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| std::path::PathBuf::from(home).join(".cache")))?;
    Some(root.join("songwalker").join("chip").join(format!("{key}.swc")))
}

#[cfg(not(target_arch = "wasm32"))]
fn disk_store(buffer: &ChipBuffer) {
    let Some(path) = disk_path(&buffer.key) else { return };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"SWC1");
    bytes.extend_from_slice(&(buffer.key.len() as u32).to_le_bytes());
    bytes.extend_from_slice(buffer.key.as_bytes());
    bytes.extend_from_slice(&buffer.root_hz.to_le_bytes());
    bytes.push(u8::from(buffer.pitched));
    bytes.extend_from_slice(&(buffer.loop_start.unwrap_or(u32::MAX as usize) as u32).to_le_bytes());
    bytes.extend_from_slice(&(buffer.left.len() as u32).to_le_bytes());
    for sample in buffer.left.iter().chain(buffer.right.iter()) {
        bytes.extend_from_slice(&sample.to_le_bytes());
    }
    let _ = std::fs::write(path, bytes);
}

#[cfg(target_arch = "wasm32")]
fn disk_store(_buffer: &ChipBuffer) {}

#[cfg(not(target_arch = "wasm32"))]
fn disk_load(key: &str) -> Option<ChipBuffer> {
    let bytes = std::fs::read(disk_path(key)?).ok()?;
    if bytes.len() < 4 || &bytes[..4] != b"SWC1" { return None; }
    let mut offset = 4;
    let read_u32 = |bytes: &[u8], offset: &mut usize| -> Option<u32> {
        let value = u32::from_le_bytes(bytes.get(*offset..*offset + 4)?.try_into().ok()?);
        *offset += 4;
        Some(value)
    };
    let key_len = read_u32(&bytes, &mut offset)? as usize;
    let stored_key = std::str::from_utf8(bytes.get(offset..offset + key_len)?).ok()?.to_string();
    offset += key_len;
    if stored_key != key { return None; }
    let root_hz = f64::from_le_bytes(bytes.get(offset..offset + 8)?.try_into().ok()?);
    offset += 8;
    let pitched = *bytes.get(offset)? != 0;
    offset += 1;
    let loop_raw = read_u32(&bytes, &mut offset)?;
    let frames = read_u32(&bytes, &mut offset)? as usize;
    if frames == 0 || frames > MAX_CHIP_FRAMES { return None; }
    let mut left = Vec::with_capacity(frames);
    let mut right = Vec::with_capacity(frames);
    for _ in 0..frames {
        left.push(f32::from_le_bytes(bytes.get(offset..offset + 4)?.try_into().ok()?));
        offset += 4;
    }
    for _ in 0..frames {
        right.push(f32::from_le_bytes(bytes.get(offset..offset + 4)?.try_into().ok()?));
        offset += 4;
    }
    Some(ChipBuffer {
        key: stored_key,
        left: left.into(),
        right: right.into(),
        root_hz,
        pitched,
        loop_start: (loop_raw != u32::MAX).then_some(loop_raw as usize),
    })
}

#[cfg(target_arch = "wasm32")]
fn disk_load(_key: &str) -> Option<ChipBuffer> { None }

fn apply_enhancements(left: &mut [f32], right: &mut [f32], sample_rate: u32, enhance: &ChipEnhance) {
    if enhance.stereo_separation > 0.0 {
        let amount = enhance.stereo_separation as f32;
        for (l, r) in left.iter_mut().zip(right.iter_mut()) {
            let mid = 0.5 * (*l + *r);
            let side = 0.5 * (*l - *r) * amount;
            *l = mid + side;
            *r = mid - side;
        }
    }
    if enhance.stereoize > 0.0 {
        let delay = ((sample_rate as f32) * 0.012 * enhance.stereoize as f32).round() as usize;
        if delay > 0 && delay < right.len() {
            for index in (delay..right.len()).rev() {
                right[index] = right[index] * (1.0 - 0.35 * enhance.stereoize as f32)
                    + left[index - delay] * (0.35 * enhance.stereoize as f32);
            }
        }
    }
    if enhance.dc_block {
        dc_block(left);
        dc_block(right);
    }
    if enhance.highpass > 0.0 {
        highpass(left, sample_rate, enhance.highpass as f32);
        highpass(right, sample_rate, enhance.highpass as f32);
    }
    if enhance.lowpass > 0.0 {
        lowpass(left, sample_rate, enhance.lowpass as f32);
        lowpass(right, sample_rate, enhance.lowpass as f32);
    }
    if enhance.declick {
        let fade = (sample_rate / 200).max(1) as usize;
        for index in 0..fade.min(left.len()) {
            let gain = index as f32 / fade as f32;
            left[index] *= gain;
            right[index] *= gain;
        }
    }
    if enhance.noise_reduction > 0.0 {
        denoise(left, enhance.noise_reduction as f32);
        denoise(right, enhance.noise_reduction as f32);
    }
    if enhance.normalize {
        let peak = left.iter().chain(right.iter()).fold(0.0f32, |peak, sample| peak.max(sample.abs()));
        if peak > 0.0 {
            let gain = 0.89 / peak;
            for sample in left.iter_mut().chain(right.iter_mut()) {
                *sample *= gain;
            }
        }
    }
}

fn dc_block(samples: &mut [f32]) {
    let mut prev_x = 0.0;
    let mut prev_y = 0.0;
    for sample in samples {
        let x = *sample;
        let y = x - prev_x + 0.995 * prev_y;
        prev_x = x;
        prev_y = y;
        *sample = y;
    }
}

fn highpass(samples: &mut [f32], sample_rate: u32, cutoff: f32) {
    let rc = 1.0 / (2.0 * std::f32::consts::PI * cutoff.max(1.0));
    let dt = 1.0 / sample_rate as f32;
    let alpha = rc / (rc + dt);
    let mut prev_x = 0.0;
    let mut prev_y = 0.0;
    for sample in samples {
        let x = *sample;
        let y = alpha * (prev_y + x - prev_x);
        prev_x = x;
        prev_y = y;
        *sample = y;
    }
}

fn lowpass(samples: &mut [f32], sample_rate: u32, cutoff: f32) {
    let rc = 1.0 / (2.0 * std::f32::consts::PI * cutoff.max(1.0));
    let dt = 1.0 / sample_rate as f32;
    let alpha = dt / (rc + dt);
    let mut prev = 0.0;
    for sample in samples {
        prev += alpha * (*sample - prev);
        *sample = prev;
    }
}

fn denoise(samples: &mut [f32], strength: f32) {
    if samples.len() < 2048 { return; }
    let window = 1024;
    let mut quiet_energy = f32::MAX;
    for start in (0..samples.len() - window).step_by(window) {
        let energy = samples[start..start + window].iter().map(|s| s * s).sum::<f32>();
        if energy < quiet_energy {
            quiet_energy = energy;
        }
    }
    let floor = (quiet_energy / window as f32).sqrt() * (0.4 + strength);
    for sample in samples {
        if sample.abs() < floor {
            *sample *= 1.0 - strength;
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use super::*;
    use std::ffi::CStr;
    use std::os::raw::{c_char, c_int, c_long, c_void};

    enum MusicEmu {}

    #[repr(C)]
    struct GmeInfo {
        length: c_int,
        intro_length: c_int,
        loop_length: c_int,
        play_length: c_int,
        i: [c_int; 12],
        system: *const c_char,
        game: *const c_char,
        song: *const c_char,
        author: *const c_char,
        copyright: *const c_char,
        comment: *const c_char,
        dumper: *const c_char,
        s: [*const c_char; 9],
    }

    unsafe extern "C" {
        fn gme_open_data(data: *const c_void, size: c_long, out: *mut *mut MusicEmu, sample_rate: c_int) -> *const c_char;
        fn gme_track_count(emu: *const MusicEmu) -> c_int;
        fn gme_start_track(emu: *mut MusicEmu, index: c_int) -> *const c_char;
        fn gme_play(emu: *mut MusicEmu, count: c_int, out: *mut i16) -> *const c_char;
        fn gme_delete(emu: *mut MusicEmu);
        fn gme_track_info(emu: *const MusicEmu, out: *mut *mut GmeInfo, track: c_int) -> *const c_char;
        fn gme_free_info(info: *mut GmeInfo);
        fn gme_set_autoload_playback_limit(emu: *mut MusicEmu, enabled: c_int);
        fn gme_ignore_silence(emu: *mut MusicEmu, ignore: c_int);
        fn gme_track_ended(emu: *const MusicEmu) -> c_int;
        fn gme_state_hash(emu: *const MusicEmu) -> u64;
        fn gme_voice_count(emu: *const MusicEmu) -> c_int;
        fn gme_voice_name(emu: *const MusicEmu, index: c_int) -> *const c_char;
        fn gme_mute_voices(emu: *mut MusicEmu, mask: c_int);
        fn gme_enable_accuracy(emu: *mut MusicEmu, enabled: c_int);
        fn gme_mute_voice(emu: *mut MusicEmu, index: c_int, mute: c_int);
    }

    #[cfg(test)]
    #[test]
    fn spc_voice_telemetry_preserves_pcm_and_isolates_muted_voices() {
        unsafe extern "C" {
            fn gme_set_spc_voice_peaks(emu: *mut MusicEmu, frames: *mut f32, capacity: u32) -> c_int;
            fn gme_spc_voice_peak_frames(emu: *const MusicEmu) -> u32;
        }
        let mut spc = vec![0; 0x10200];
        spc[..35].copy_from_slice(b"SNES-SPC700 Sound File Data v0.30\x1A\x1A");
        spc[0x25..0x27].copy_from_slice(&0x0200_u16.to_le_bytes());
        spc[0x300..0x302].copy_from_slice(&[0x2f, 0xfe]);
        spc[0x500..0x509].copy_from_slice(&[0xc3, 0x03, 0x56, 0x76, 0x53, 0x0d, 0xba, 0x9a, 0xbd]);
        spc[0x400..0x404].copy_from_slice(&[0x00, 0x04, 0x00, 0x04]);
        let dsp = &mut spc[0x10100..0x10180];
        for voice in [0, 16] {
            dsp[voice + usize::from(voice != 0)] = 96;
            dsp[voice + 3] = 2;
            dsp[voice + 7] = 0x7f;
        }
        for addr in [0x0c, 0x1c] { dsp[addr] = 96; }
        dsp[0x4c] = 3;
        dsp[0x5d] = 3;
        dsp[0x6c] = 0x20;

        fn play(spc: &[u8], mute: c_int, peaks: Option<&mut [f32]>) -> Vec<i16> {
            let mut emu = std::ptr::null_mut();
            let mut audio = vec![0; 64_000];
            unsafe {
                assert!(gme_open_data(spc.as_ptr().cast(), spc.len() as c_long, &mut emu, 32_000).is_null());
                let emu = Emu(emu);
                gme_ignore_silence(emu.0, 1);
                assert!(gme_start_track(emu.0, 0).is_null());
                gme_mute_voices(emu.0, mute);
                let recording = peaks.is_some();
                if let Some(peaks) = peaks {
                    assert_eq!(gme_set_spc_voice_peaks(emu.0, peaks.as_mut_ptr(), (peaks.len() / 8) as u32), 1);
                }
                assert!(gme_play(emu.0, audio.len() as c_int, audio.as_mut_ptr()).is_null());
                let count = gme_spc_voice_peak_frames(emu.0);
                assert!(if recording { (49..=50).contains(&count) } else { count == 0 });
            }
            audio
        }
        let mut peaks = [0.0; 8 * 50];
        assert_eq!(play(&spc, 0, None), play(&spc, 0, Some(&mut peaks)));
        assert!(peaks.chunks_exact(8).any(|frame| frame[0] > 0.01 && frame[1] > 0.01));
        assert!(peaks.chunks_exact(8).all(|frame| frame[2..].iter().all(|level| *level == 0.0)));
        play(&spc, 0b10, Some(&mut peaks));
        assert!(peaks.chunks_exact(8).any(|frame| frame[0] > 0.01));
        assert!(peaks.chunks_exact(8).all(|frame| frame[1] == 0.0));
        play(&spc, 0xff, Some(&mut peaks));
        assert!(peaks.iter().all(|level| *level == 0.0));
    }

    struct Emu(*mut MusicEmu);
    impl Drop for Emu {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { gme_delete(self.0) };
            }
        }
    }

    fn err_text(err: *const c_char) -> Option<String> {
        if err.is_null() { None } else { Some(unsafe { CStr::from_ptr(err) }.to_string_lossy().into_owned()) }
    }

    fn open(bytes: &[u8], sample_rate: u32) -> Result<Emu, String> {
        let mut raw = std::ptr::null_mut();
        let err = unsafe { gme_open_data(bytes.as_ptr() as *const c_void, bytes.len() as c_long, &mut raw, sample_rate as c_int) };
        if let Some(msg) = err_text(err) { return Err(msg); }
        if raw.is_null() { return Err("could not open chip file".into()); }
        unsafe {
            gme_set_autoload_playback_limit(raw, 0);
            gme_ignore_silence(raw, 1);
        }
        Ok(Emu(raw))
    }

    pub fn track_count(bytes: &[u8]) -> Result<u32, String> {
        let emu = open(bytes, 44_100)?;
        Ok(unsafe { gme_track_count(emu.0) }.max(0) as u32)
    }

    pub fn song_seconds(bytes: &[u8], track: u32) -> Result<f64, String> {
        let track = track.saturating_sub(1) as i32;
        let emu = open(bytes, 44_100)?;
        let count = unsafe { gme_track_count(emu.0) };
        if track < 0 || track >= count {
            return Err("Chip track is out of range".into());
        }
        let (duration_ms, _, _) = plan_ms(&emu, track, 44_100)?;
        Ok(f64::from(duration_ms.max(1)) / 1000.0)
    }

    pub fn render_isolated_voices(
        bytes: &[u8],
        track: u32,
        seconds: f64,
        sample_rate: u32,
    ) -> Result<Vec<(String, Vec<f32>)>, String> {
        let names = voice_names(bytes)?;
        let limit_ms = (seconds.max(0.05) * 1000.0).round().clamp(1.0, 600_000.0) as u32;
        let mut voices = Vec::with_capacity(names.len());
        for (index, name) in names.iter().enumerate() {
            let mute = names
                .iter()
                .enumerate()
                .filter(|(other, _)| *other != index)
                .map(|(_, label)| label.clone())
                .collect::<Vec<_>>();
            let settings = ChipSettings {
                file: "voice".into(),
                mode: "song".into(),
                track,
                mute,
                sample: None,
                overlap: "polyphonic".into(),
                release: "natural".into(),
                enhance: ChipEnhance {
                    echo: false,
                    ..ChipEnhance::default()
                },
            };
            let (left, right) = render_song_limited(bytes, &settings, sample_rate, limit_ms)?;
            let mono = left
                .iter()
                .zip(right.iter())
                .map(|(l, r)| (l + r) * 0.5)
                .collect();
            voices.push((name.clone(), mono));
        }
        Ok(voices)
    }

    pub fn voice_names(bytes: &[u8]) -> Result<Vec<String>, String> {
        let emu = open(bytes, 44_100)?;
        let count = unsafe { gme_voice_count(emu.0) }.max(0);
        let mut names = Vec::new();
        for index in 0..count {
            let name = unsafe { gme_voice_name(emu.0, index) };
            names.push(if name.is_null() { format!("Voice {}", index + 1) } else { unsafe { CStr::from_ptr(name) }.to_string_lossy().into_owned() });
        }
        Ok(names)
    }

    fn mute_mask(emu: &Emu, mute: &[String]) -> i32 {
        let count = unsafe { gme_voice_count(emu.0) }.max(0);
        let mut mask = 0i32;
        for index in 0..count {
            let name = unsafe { gme_voice_name(emu.0, index) };
            let label = if name.is_null() { String::new() } else { unsafe { CStr::from_ptr(name) }.to_string_lossy().into_owned() };
            if mute.iter().any(|item| item == &label) {
                mask |= 1 << index;
            }
        }
        mask
    }

    fn plan_ms(emu: &Emu, track: i32, sample_rate: u32) -> Result<(u32, u32, u32), String> {
        let mut info = std::ptr::null_mut();
        if let Some(msg) = err_text(unsafe { gme_track_info(emu.0, &mut info, track) }) {
            return Err(msg);
        }
        let (length, intro, loop_length) = unsafe {
            let got = &*info;
            let values = (got.length, got.intro_length, got.loop_length);
            gme_free_info(info);
            values
        };
        if loop_length > 0 {
            let intro_ms = intro.max(0) as u32;
            let loop_ms = loop_length as u32;
            return Ok(plan_play(intro_ms, loop_ms));
        }
        unsafe { gme_start_track(emu.0, track) };
        let tagged = length.max(0) as u32;
        let (intro_ms, loop_ms, ended) = detect_loop(emu, tagged, sample_rate);
        if loop_ms > 0 {
            Ok(plan_play(intro_ms, loop_ms))
        } else if let Some(end) = ended {
            Ok((end, end, 0))
        } else if length > 0 {
            let end = (length as u32).min(HARD_STOP_MS);
            Ok((end, end, 0))
        } else {
            Ok((HARD_STOP_MS, HARD_STOP_MS.saturating_sub(FADE_MS), FADE_MS))
        }
    }

    fn plan_play(intro_ms: u32, loop_ms: u32) -> (u32, u32, u32) {
        let pass = intro_ms.saturating_add(loop_ms);
        if pass >= LONG_MS {
            return (pass, pass, 0);
        }
        let preferred_end = intro_ms.saturating_add(loop_ms.saturating_mul(2));
        let mut fade = FADE_MS;
        if preferred_end.saturating_sub(fade) < pass {
            fade = preferred_end.saturating_sub(pass);
        }
        if fade == 0 { fade = 1; }
        let fade_start = preferred_end.saturating_sub(fade).max(pass);
        let duration = fade_start.saturating_add(fade).min(intro_ms.saturating_add(loop_ms.saturating_mul(3)).saturating_sub(1)).max(pass);
        (duration, fade_start.min(duration), duration.saturating_sub(fade_start))
    }

    fn detect_loop(emu: &Emu, tagged_ms: u32, sample_rate: u32) -> (u32, u32, Option<u32>) {
        let step_frames = (sample_rate * STEP_MS / 1000) as usize;
        let mut buf = vec![0i16; step_frames * 2];
        let mut hashes = Vec::new();
        let mut heard = false;
        let mut silent_ms = 0u32;
        let mut elapsed = 0u32;
        let scan_cap = if tagged_ms > 0 { tagged_ms.saturating_add(15_000).min(HARD_STOP_MS) } else { HARD_STOP_MS };
        while elapsed < scan_cap {
            if unsafe { gme_track_ended(emu.0) } != 0 {
                return (0, 0, Some(elapsed.max(1)));
            }
            if err_text(unsafe { gme_play(emu.0, buf.len() as c_int, buf.as_mut_ptr()) }).is_some() {
                return (0, 0, Some(elapsed.max(1)));
            }
            let loud = buf.iter().any(|sample| sample.unsigned_abs() > 180);
            if loud {
                heard = true;
                silent_ms = 0;
            } else if heard {
                silent_ms = silent_ms.saturating_add(STEP_MS);
                if silent_ms >= SILENCE_END_MS {
                    return (0, 0, Some(elapsed.saturating_sub(silent_ms).saturating_add(STEP_MS).max(1)));
                }
            }
            hashes.push(unsafe { gme_state_hash(emu.0) });
            elapsed = elapsed.saturating_add(STEP_MS);
            if hashes.len() > CONFIRM_STEPS * 2 && heard {
                let min_period = (MIN_LOOP_MS / STEP_MS) as usize;
                let latest = hashes.len() - 1;
                for period in min_period..=(latest / 2) {
                    let mut matched = true;
                    for k in 0..CONFIRM_STEPS {
                        if hashes[latest - k] != hashes[latest - k - period] {
                            matched = false;
                            break;
                        }
                    }
                    if matched {
                        let loop_ms = period as u32 * STEP_MS;
                        let intro_ms = (latest + 1 - CONFIRM_STEPS - period) as u32 * STEP_MS;
                        if tagged_ms >= 30_000 && intro_ms.saturating_add(loop_ms).saturating_mul(3) < tagged_ms {
                            continue;
                        }
                        return (intro_ms, loop_ms, None);
                    }
                }
            }
        }
        (0, 0, None)
    }

    pub fn render_song(bytes: &[u8], settings: &ChipSettings, sample_rate: u32) -> Result<(Vec<f32>, Vec<f32>), String> {
        render_song_limited(bytes, settings, sample_rate, 0)
    }

    pub fn render_song_limited(bytes: &[u8], settings: &ChipSettings, sample_rate: u32, limit_ms: u32) -> Result<(Vec<f32>, Vec<f32>), String> {
        let track = settings.track.saturating_sub(1) as i32;
        let scan = open(bytes, sample_rate)?;
        let count = unsafe { gme_track_count(scan.0) };
        if track < 0 || track >= count {
            return Err("Chip track is out of range".into());
        }
        let (mut duration_ms, fade_start_ms, fade_ms) = plan_ms(&scan, track, sample_rate)?;
        drop(scan);
        if limit_ms > 0 {
            duration_ms = duration_ms.min(limit_ms);
        }
        let source = prepare_bytes(bytes, settings);
        if settings.enhance.pan.is_empty() {
            return play_mix(&source, settings, sample_rate, track, duration_ms, fade_start_ms, fade_ms, limit_ms, None);
        }
        let names = voice_names(&source)?;
        let mut left = Vec::new();
        let mut right = Vec::new();
        for (index, name) in names.iter().enumerate() {
            if settings.mute.iter().any(|muted| muted == name) {
                continue;
            }
            let (stem_left, stem_right) = play_mix(
                &source, settings, sample_rate, track, duration_ms, fade_start_ms, fade_ms, limit_ms, Some(index),
            )?;
            let pan = settings.enhance.pan.get(index).copied().unwrap_or(0.0).clamp(-1.0, 1.0) as f32;
            let left_gain = ((1.0 - pan) * 0.5).sqrt();
            let right_gain = ((1.0 + pan) * 0.5).sqrt();
            if left.is_empty() {
                left.resize(stem_left.len(), 0.0);
                right.resize(stem_right.len(), 0.0);
            }
            for frame in 0..left.len().min(stem_left.len()) {
                let mono = 0.5 * (stem_left[frame] + stem_right[frame]);
                left[frame] += mono * left_gain;
                right[frame] += mono * right_gain;
            }
        }
        if left.is_empty() {
            return play_mix(&source, settings, sample_rate, track, duration_ms, fade_start_ms, fade_ms, limit_ms, None);
        }
        Ok((left, right))
    }

    fn prepare_bytes(bytes: &[u8], settings: &ChipSettings) -> Vec<u8> {
        let mut source = bytes.to_vec();
        if !settings.enhance.echo && source.len() >= 0x10180 && source.starts_with(b"SNES-SPC700") {
            source[0x10100 + 0x2c] = 0;
            source[0x10100 + 0x3c] = 0;
            source[0x10100 + 0x0d] = 0;
            source[0x10100 + 0x4d] = 0;
            source[0x10100 + 0x6c] |= 0x20;
        }
        source
    }

    fn play_mix(
        bytes: &[u8],
        settings: &ChipSettings,
        sample_rate: u32,
        track: i32,
        duration_ms: u32,
        fade_start_ms: u32,
        fade_ms: u32,
        limit_ms: u32,
        solo: Option<usize>,
    ) -> Result<(Vec<f32>, Vec<f32>), String> {
        let emu = open(bytes, sample_rate)?;
        unsafe {
            gme_enable_accuracy(emu.0, i32::from(settings.enhance.snes_filter));
            let err = gme_start_track(emu.0, track);
            if let Some(msg) = err_text(err) { return Err(msg); }
            if let Some(keep) = solo {
                let count = gme_voice_count(emu.0).max(0);
                for index in 0..count {
                    gme_mute_voice(emu.0, index, i32::from(index as usize != keep));
                }
            } else {
                gme_mute_voices(emu.0, mute_mask(&emu, &settings.mute));
            }
        }
        let frames = ((u64::from(duration_ms) * u64::from(sample_rate)) / 1000).max(1) as usize;
        let mut pcm = vec![0i16; frames * 2];
        if let Some(msg) = err_text(unsafe { gme_play(emu.0, pcm.len() as c_int, pcm.as_mut_ptr()) }) {
            return Err(msg);
        }
        let mut left = Vec::with_capacity(frames);
        let mut right = Vec::with_capacity(frames);
        for frame in 0..frames {
            let ms = (frame as u64 * 1000 / u64::from(sample_rate)) as u32;
            let mut gain = 1.0f32;
            if fade_ms > 0 && ms >= fade_start_ms && limit_ms == 0 {
                gain = 1.0 - ((ms - fade_start_ms) as f32 / fade_ms as f32).clamp(0.0, 1.0);
            }
            left.push(f32::from(pcm[frame * 2]) / 32768.0 * gain);
            right.push(f32::from(pcm[frame * 2 + 1]) / 32768.0 * gain);
        }
        Ok((left, right))
    }
}

#[cfg(target_arch = "wasm32")]
mod native {
    use super::*;
    pub fn track_count(_bytes: &[u8]) -> Result<u32, String> {
        Err("Chip track count is prepared by the browser renderer".into())
    }
    pub fn song_seconds(_bytes: &[u8], _track: u32) -> Result<f64, String> {
        Err("Chip song length is prepared by the browser renderer".into())
    }
    pub fn render_isolated_voices(
        _bytes: &[u8],
        _track: u32,
        _seconds: f64,
        _sample_rate: u32,
    ) -> Result<Vec<(String, Vec<f32>)>, String> {
        Err("Chip voices are rendered by the browser chip module".into())
    }
    pub fn voice_names(_bytes: &[u8]) -> Result<Vec<String>, String> {
        Err("Chip voice names are prepared by the browser renderer".into())
    }
    pub fn render_song(_bytes: &[u8], _settings: &ChipSettings, _sample_rate: u32) -> Result<(Vec<f32>, Vec<f32>), String> {
        Err("Chip songs are rendered by the browser chip module".into())
    }
    pub fn render_song_limited(bytes: &[u8], settings: &ChipSettings, sample_rate: u32, _limit_ms: u32) -> Result<(Vec<f32>, Vec<f32>), String> {
        render_song(bytes, settings, sample_rate)
    }
}

use native::{render_song, render_song_limited, voice_names};

pub fn prepare_settings(settings: &ChipSettings, sample_rate: u32) -> Result<ChipBuffer, String> {
    buffer_for(settings, sample_rate)
}
