use std::{
    io::{Read, Seek},
    sync::Arc,
};

use ebur128::{EbuR128, Mode};
use realfft::{RealFftPlanner, RealToComplex, num_complex::Complex32};

use super::{Finding, Kind, Level, Report, score::Timeline};
use crate::compiler::EventList;

const BLOCK: usize = 2048;
const FLOOR: f32 = 0.0001;

#[derive(Clone, Copy, Debug)]
pub enum Encoding {
    Pcm,
    Lossy,
}

fn db(amplitude: f64) -> Option<f64> {
    (amplitude > 0.0)
        .then(|| 20.0 * amplitude.log10())
        .filter(|v| v.is_finite())
}

#[derive(Default)]
struct Channel {
    previous: f32,
    run: usize,
    clipping: Option<(u64, u64)>,
    over: Option<(u64, u64, f64)>,
}

struct Spectrum {
    fft: Arc<dyn RealToComplex<f32>>,
    buffer: Vec<f32>,
    scratch: Vec<Complex32>,
    spectrum: Vec<Complex32>,
    window: Vec<f32>,
    stereo: Vec<f32>,
    frames: usize,
}

impl Spectrum {
    fn new(rate: u32, channels: usize) -> Self {
        let frames = ((rate as usize * 3 / 8).next_power_of_two() / 2).clamp(2048, 32768);
        let fft = RealFftPlanner::<f32>::new().plan_fft_forward(frames);
        let window = (0..frames)
            .map(|i| {
                let phase = i as f32 / (frames - 1) as f32 * std::f32::consts::TAU;
                (1.0 - phase.cos()) * 0.5
            })
            .collect();
        Self {
            buffer: fft.make_input_vec(),
            scratch: fft.make_scratch_vec(),
            spectrum: fft.make_output_vec(),
            fft,
            window,
            stereo: Vec::with_capacity(frames * channels),
            frames,
        }
    }

    fn peaks(
        &mut self,
        rate: u32,
        channels: usize,
    ) -> Option<(usize, f64, f64, Option<(f64, f64)>)> {
        let mut energies = [0.0_f64; 8];
        for frame in self.stereo.chunks_exact(channels) {
            for (channel, value) in frame.iter().enumerate() {
                energies[channel] += (*value as f64).powi(2);
            }
        }
        let channel = (0..channels).max_by(|&a, &b| energies[a].total_cmp(&energies[b]))?;
        if energies[channel] < self.frames as f64 * 0.003_f64.powi(2) {
            return None;
        }
        for ((input, weight), frame) in self
            .buffer
            .iter_mut()
            .zip(&self.window)
            .zip(self.stereo.chunks_exact(channels))
        {
            *input = frame[channel] * weight;
        }
        self.fft
            .process_with_scratch(&mut self.buffer, &mut self.spectrum, &mut self.scratch)
            .ok()?;
        let bin_width = rate as f64 / self.frames as f64;
        let begin = (90.0 / bin_width).ceil() as usize;
        let end = ((1800.0 / bin_width) as usize).min(self.spectrum.len() - 2);
        let energy = |index: usize| self.spectrum[index].norm_sqr();
        let total = self
            .spectrum
            .iter()
            .map(|value| value.norm_sqr() as f64)
            .sum::<f64>();
        let peak =
            |index: usize| energy(index) >= energy(index - 1) && energy(index) > energy(index + 1);
        let first = (begin..=end)
            .filter(|&i| peak(i))
            .max_by(|&a, &b| energy(a).total_cmp(&energy(b)))?;
        let strongest_other = (begin..=end)
            .filter(|&i| i.abs_diff(first) >= 4 && peak(i))
            .max_by(|&a, &b| energy(a).total_cmp(&energy(b)));
        let refined = |index: usize| {
            let [a, b, c] =
                [index - 1, index, index + 1].map(|i| energy(i).max(f32::MIN_POSITIVE).ln() as f64);
            let offset = (0.5 * (a - c) / (a - 2.0 * b + c)).clamp(-0.5, 0.5);
            let share = (index - 1..=index + 1)
                .map(|i| energy(i) as f64)
                .sum::<f64>()
                / total;
            ((index as f64 + offset) * bin_width, share)
        };
        let (frequency, share) = refined(first);
        Some((channel, frequency, share, strongest_other.map(refined)))
    }
}

struct PitchRun {
    finding: Finding,
    windows: usize,
    first_hz: f64,
    second: f64,
}

pub struct AudioScanner {
    rate: u32,
    channels: usize,
    encoding: Encoding,
    meter: EbuR128,
    frames: u64,
    staging: Vec<f32>,
    channel: Vec<Channel>,
    spectrum: Spectrum,
    score: Option<Timeline>,
    pitch_run: Option<PitchRun>,
    last_sound: Option<u64>,
    quiet_start: Option<u64>,
    report: Report,
}

impl AudioScanner {
    pub fn new(
        rate: u32,
        channels: usize,
        encoding: Encoding,
        score: Option<&EventList>,
    ) -> Result<Self, String> {
        if !(8_000..=192_000).contains(&rate) || !(1..=8).contains(&channels) {
            return Err("QA supports 1–8 channels and sample rates from 8 to 192 kHz".into());
        }
        Ok(Self {
            rate,
            channels,
            encoding,
            meter: EbuR128::new(channels as u32, rate, Mode::I | Mode::TRUE_PEAK)
                .map_err(|e| format!("Loudness meter: {e}"))?,
            frames: 0,
            staging: Vec::with_capacity(BLOCK * channels),
            channel: (0..channels).map(|_| Channel::default()).collect(),
            spectrum: Spectrum::new(rate, channels),
            score: score.map(Timeline::build).transpose()?,
            pitch_run: None,
            last_sound: None,
            quiet_start: None,
            report: Report::default(),
        })
    }

    pub fn set_channel_map(&mut self, channels: &[ebur128::Channel]) -> Result<(), String> {
        self.meter
            .set_channel_map(channels)
            .map_err(|e| e.to_string())
    }

    pub fn add(&mut self, mut samples: &[f32]) -> Result<(), String> {
        if !samples.len().is_multiple_of(self.channels) || samples.iter().any(|s| !s.is_finite()) {
            return Err("Audio contains non-finite samples or an incomplete frame".into());
        }
        let size = BLOCK * self.channels;
        while !samples.is_empty() {
            if self.staging.is_empty() && samples.len() >= size {
                let (block, rest) = samples.split_at(size);
                self.block(block)?;
                samples = rest;
                continue;
            }
            let (part, rest) = samples.split_at(samples.len().min(size - self.staging.len()));
            self.staging.extend_from_slice(part);
            samples = rest;
            if self.staging.len() == size {
                self.flush_staging()?;
            }
        }
        Ok(())
    }

    fn flush_staging(&mut self) -> Result<(), String> {
        let mut block = std::mem::take(&mut self.staging);
        self.block(&block)?;
        block.clear();
        self.staging = block;
        Ok(())
    }

    fn block(&mut self, samples: &[f32]) -> Result<(), String> {
        let start = self.frames;
        let end = start + (samples.len() / self.channels) as u64;
        self.meter
            .add_frames_f32(samples)
            .map_err(|e| e.to_string())?;
        for (index, frame) in samples.chunks_exact(self.channels).enumerate() {
            let pos = start + index as u64;
            let mut max = 0.0_f32;
            for (channel, &value) in self.channel.iter_mut().zip(frame) {
                let amplitude = value.abs();
                max = max.max(amplitude);
                channel.run = if amplitude >= 0.999 && (channel.previous - value).abs() < 0.000002 {
                    channel.run + 1
                } else if amplitude >= 0.999 {
                    1
                } else {
                    0
                };
                channel.previous = value;
                if channel.run == 3 {
                    match &mut channel.clipping {
                        Some((_, clip_end)) => *clip_end = pos + 1,
                        None => channel.clipping = Some((pos - 2, pos + 1)),
                    }
                } else if channel.run > 3
                    && let Some((_, clip_end)) = &mut channel.clipping
                {
                    *clip_end = pos + 1;
                }
            }
            if max < FLOOR {
                if self
                    .last_sound
                    .is_some_and(|frame| pos - frame < u64::from(self.rate) / 60)
                {
                    self.quiet_start.get_or_insert(pos);
                }
            } else {
                if let Some(quiet) = self.quiet_start.take()
                    && (u64::from(self.rate) / 10..=u64::from(self.rate) * 3 / 2)
                        .contains(&(pos - quiet))
                    && max >= 0.025
                {
                    self.report.record(Finding {
                        kind: Kind::Dropout,
                        level: Level::ListenHere,
                        start_seconds: quiet as f64 / self.rate as f64,
                        end_seconds: pos as f64 / self.rate as f64,
                        channel: None,
                        note: None,
                        detail: "Near-silence followed by an abrupt return of signal.".into(),
                    });
                }
                if max >= 0.025 {
                    self.last_sound = Some(pos);
                }
            }

            self.spectrum.stereo.extend_from_slice(frame);
            if self.spectrum.stereo.len() == self.spectrum.frames * self.channels {
                self.spectral_window(pos + 1);
                let hop = self.spectrum.frames * self.channels / 2;
                self.spectrum.stereo.copy_within(hop.., 0);
                self.spectrum.stereo.truncate(hop);
            }
        }
        self.frames = end;
        self.flush_peaks(start, end, false)?;
        Ok(())
    }

    fn flush_peaks(&mut self, start: u64, end: u64, done: bool) -> Result<(), String> {
        for (index, channel) in self.channel.iter_mut().enumerate() {
            if !done {
                let peak = self
                    .meter
                    .prev_true_peak(index as u32)
                    .map_err(|e| e.to_string())?;
                if peak > 1.0001 {
                    match &mut channel.over {
                        Some((_, last, max)) => {
                            *last = end;
                            *max = max.max(peak);
                        }
                        None => channel.over = Some((start, end, peak)),
                    }
                }
            }
            let separated = |last| done || end - last >= u64::from(self.rate) / 8;
            if channel.clipping.is_some_and(|(_, last)| separated(last))
                && let Some((first, last)) = channel.clipping.take()
            {
                let (level, detail) = match self.encoding {
                    Encoding::Pcm => (
                        Level::Warning,
                        "Repeated near-full-scale samples form flat tops.",
                    ),
                    Encoding::Lossy => (
                        Level::ListenHere,
                        "Near-full-scale flat tops in the decoded audio. Listen for distortion.",
                    ),
                };
                self.report.record(Finding {
                    kind: Kind::Clipping,
                    level,
                    detail: detail.into(),
                    start_seconds: first as f64 / self.rate as f64,
                    end_seconds: last as f64 / self.rate as f64,
                    channel: Some(index + 1),
                    note: None,
                });
            }
            if channel.over.is_some_and(|(_, last, _)| separated(last))
                && let Some((first, last, peak)) = channel.over.take()
            {
                self.report.record(Finding {
                    kind: Kind::TruePeakOver,
                    level: Level::Warning,
                    detail: format!(
                        "True peak reaches {:+.2} dBTP.",
                        db(peak).unwrap_or_default()
                    ),
                    start_seconds: first as f64 / self.rate as f64,
                    end_seconds: last as f64 / self.rate as f64,
                    channel: Some(index + 1),
                    note: None,
                });
            }
        }
        Ok(())
    }

    fn spectral_window(&mut self, end_frame: u64) {
        let end = end_frame as f64 / self.rate as f64;
        let start = end - self.spectrum.frames as f64 / self.rate as f64;
        self.report.coverage.spectrum_windows += 1;
        let mut conclusive = false;
        let mut candidate = None;
        if let Some((channel, hz, share, second)) = self.spectrum.peaks(self.rate, self.channels) {
            let expected = self
                .score
                .as_ref()
                .and_then(|timeline| timeline.expected(start, end));
            if let Some((expected_hz, note)) = expected
                && share >= 0.80
                && (90.0..=1800.0).contains(&expected_hz)
            {
                let cents = 1200.0 * (hz / expected_hz).log2();
                if cents.abs() <= 150.0 {
                    conclusive = true;
                    self.report.coverage.pitch_comparisons += 1;
                    if cents.abs() >= 22.0 {
                        candidate = Some((
                            hz,
                            expected_hz,
                            Kind::TuningMismatch,
                            Level::Warning,
                            Some(note.clone()),
                            format!(
                                "Measured {hz:.2} Hz against {expected_hz:.2} Hz ({cents:+.0} cents)."
                            ),
                        ));
                    }
                }
            }
            if candidate.is_none()
                && let Some((other_hz, other_share)) = second
            {
                let cents = (1200.0 * (hz / other_hz).log2()).abs();
                if (35.0..=120.0).contains(&cents)
                    && other_share >= 0.23
                    && share + other_share >= 0.82
                {
                    conclusive = true;
                    let low = hz.min(other_hz);
                    let high = hz.max(other_hz);
                    candidate = Some((
                        low,
                        high,
                        Kind::AudibleClash,
                        Level::ListenHere,
                        None,
                        format!(
                            "Two sustained tones near {low:.1} and {high:.1} Hz ({cents:.0} cents apart)."
                        ),
                    ));
                }
            }
            if let Some((first_hz, second, kind, level, note, detail)) = candidate {
                self.pitch_candidate(
                    first_hz,
                    second,
                    Finding {
                        kind,
                        level,
                        note,
                        detail,
                        start_seconds: start,
                        end_seconds: end,
                        channel: Some(channel + 1),
                    },
                );
                return;
            }
        }
        if !conclusive {
            self.report.coverage.inconclusive_windows += 1;
        }
        self.flush_pitch();
    }

    fn pitch_candidate(&mut self, first_hz: f64, second: f64, finding: Finding) {
        if let Some(active) = &mut self.pitch_run
            && active.finding.kind == finding.kind
            && active.finding.note == finding.note
            && (first_hz / active.first_hz).log2().abs() < 0.009
            && (second / active.second).log2().abs() < 0.009
        {
            active.windows += 1;
            active.finding.end_seconds = finding.end_seconds;
            return;
        }
        self.flush_pitch();
        self.pitch_run = Some(PitchRun {
            finding,
            windows: 1,
            first_hz,
            second,
        });
    }

    fn flush_pitch(&mut self) {
        if let Some(run) = self.pitch_run.take()
            && run.windows >= 3
        {
            self.report.record(run.finding);
        }
    }

    pub fn finish(mut self) -> Result<Report, String> {
        if !self.staging.is_empty() {
            self.flush_staging()?;
        }
        if self.frames == 0 {
            return Err("Audio contains no complete frames".into());
        }
        self.flush_pitch();
        self.flush_peaks(self.frames, self.frames, true)?;
        let mut sample_peak = 0.0_f64;
        let mut true_peak = 0.0_f64;
        for channel in 0..self.channels as u32 {
            sample_peak =
                sample_peak.max(self.meter.sample_peak(channel).map_err(|e| e.to_string())?);
            true_peak = true_peak.max(self.meter.true_peak(channel).map_err(|e| e.to_string())?);
        }
        self.report.sample_peak_dbfs = db(sample_peak);
        self.report.true_peak_dbtp = db(true_peak);
        self.report.integrated_lufs = self.meter.loudness_global().ok().filter(|v| v.is_finite());
        self.report.coverage.analyzed_seconds = self.frames as f64 / self.rate as f64;
        self.report
            .findings
            .sort_by(|a, b| a.start_seconds.total_cmp(&b.start_seconds));
        Ok(self.report)
    }
}

pub fn analyze_wav<R: Read + Seek>(
    input: R,
    score: Option<&EventList>,
    limit_seconds: Option<u32>,
) -> Result<Report, String> {
    let mut wav = hound::WavReader::new(input).map_err(|e| e.to_string())?;
    let spec = wav.spec();
    let mut scanner =
        AudioScanner::new(spec.sample_rate, spec.channels.into(), Encoding::Pcm, score)?;
    let max_frames = limit_seconds.map_or(u64::MAX, |s| u64::from(s) * u64::from(spec.sample_rate));
    let sample_count = max_frames.min(u64::from(wav.duration())) * u64::from(spec.channels);
    let truncated = u64::from(wav.duration()) > max_frames;
    let mut buffer = Vec::with_capacity(BLOCK * spec.channels as usize);
    let samples: Box<dyn Iterator<Item = Result<f32, hound::Error>>> = match spec.sample_format {
        hound::SampleFormat::Float => Box::new(wav.samples::<f32>()),
        hound::SampleFormat::Int => {
            let scale = 2_f32.powi(i32::from(spec.bits_per_sample) - 1);
            Box::new(
                wav.samples::<i32>()
                    .map(move |s| s.map(|s| s as f32 / scale)),
            )
        }
    };
    for sample in samples.take(sample_count as usize) {
        buffer.push(sample.map_err(|e| e.to_string())?);
        if buffer.len() == buffer.capacity() {
            scanner.add(&buffer)?;
            buffer.clear();
        }
    }
    scanner.add(&buffer)?;
    let mut report = scanner.finish()?;
    report.coverage.truncated |= truncated;
    Ok(report)
}
