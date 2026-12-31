use std::sync::Arc;

const RATE: usize = 22_050;

#[derive(Clone, Copy, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum AutoTune {
    #[default]
    Legacy,
    Off,
    HalfStep,
    QuarterStep,
}

#[derive(Clone, Copy, Debug, Deserialize)]
pub(crate) struct PitchFrame {
    pub at: f64,
    pub hz: f32,
    #[serde(default, rename = "referenceHz")]
    pub reference_hz: Option<f32>,
}
use serde::Deserialize;

const MAX_VOICES: usize = 6;
const GRAIN: usize = 640;
const HOP: usize = GRAIN / 2;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Config {
    pub polyphony: usize,
    pub slide_ms: f32,
    #[serde(default)]
    pub overlap_slide: bool,
    #[serde(default)]
    pub follow_source_clock: bool,
    pub restart_on_note: bool,
    pub loop_source: bool,
    #[serde(default)]
    pub auto_tune: AutoTune,
    #[serde(default)]
    pub pitch_offset_cents: f32,
    #[serde(default)]
    pub retune_ms: Option<f32>,
    #[serde(default)]
    pub unpitched_root: Option<u8>,
    pub correction: f32,
    pub expression: f32,
    pub tuning: f32,
    pub unvoiced_gain: f32,
    pub speed: f32,
    pub attack_ms: f32,
    pub release_ms: f32,
    pub velocity_response: f32,
}

#[derive(Clone, Copy, Debug, Default)]
struct Grain {
    anchor: f64,
    age: usize,
    offset: f64,
}

#[derive(Clone, Debug)]
struct Voice {
    pitch: u8,
    current_hz: f32,
    source_octaves: Option<f32>,
    velocity: f32,
    gain: f32,
    released: bool,
    clock: usize,
    slide_ms: Option<f32>,
    grains: [Grain; 2],
}

impl Voice {
    fn new(pitch: u8, hz: f32, velocity: f32) -> Self {
        Self {
            pitch,
            current_hz: hz,
            source_octaves: None,
            velocity,
            gain: 0.0,
            released: false,
            clock: 0,
            slide_ms: None,
            grains: [Grain {
                age: GRAIN,
                ..Grain::default()
            }; 2],
        }
    }

    fn sample(
        &mut self,
        samples: &[f32],
        position: f64,
        ratio: f32,
        source_step: f64,
        source_hz: f32,
        looping: bool,
    ) -> f32 {
        let rate = f64::from(ratio);
        if self.clock % HOP == 0 {
            let index = (self.clock / HOP) % 2;
            let previous = self.grains[1 - index];
            let nominal = position + HOP as f64 * (source_step - rate);
            let alignment = if previous.age < GRAIN && source_hz > 0.0 {
                align_phase(
                    samples,
                    nominal,
                    previous.anchor + HOP as f64 + previous.offset,
                    rate,
                    f64::from(source_hz),
                    looping,
                )
            } else {
                0.0
            };
            self.grains[index] = Grain {
                anchor: position,
                age: 0,
                offset: alignment + HOP as f64 * (source_step - 1.0 - rate),
            };
        }
        self.clock += 1;
        // Crossfade overlapping reads at the transposed speed. The anchors advance
        // at the source transport speed, independent of the transposition.
        self.grains
            .iter_mut()
            .filter(|grain| grain.age < GRAIN)
            .map(|grain| {
                let taper = if grain.age < HOP {
                    grain.age
                } else {
                    GRAIN - grain.age
                };
                let value = read(samples, grain.anchor + HOP as f64 + grain.offset, looping);
                grain.offset += f64::from(ratio);
                grain.age += 1;
                value * taper as f32 / HOP as f32
            })
            .sum()
    }
}

fn align_phase(
    samples: &[f32],
    nominal: f64,
    previous: f64,
    rate: f64,
    hz: f64,
    looping: bool,
) -> f64 {
    // Search at most half a source period on either side of the grain.
    // A phase match avoids much of the cancellation from overlapping voiced grains.
    let hop = (RATE as f64 / hz / 24.0).clamp(0.2, 12.0);
    let reference: [f32; 8] =
        std::array::from_fn(|i| read(samples, previous + rate * i as f64 * 3.0, looping));
    let mut best = (f32::INFINITY, 0.0);
    for phase in -12..=12 {
        let shift = phase as f64 * hop;
        let error = reference
            .iter()
            .enumerate()
            .map(|(i, value)| {
                let sample = read(samples, nominal + shift + rate * i as f64 * 3.0, looping);
                (value - sample).powi(2)
            })
            .sum::<f32>()
            + (phase as f32).abs() * 0.00001;
        if error < best.0 {
            best = (error, shift);
        }
    }
    best.1
}

fn read(samples: &[f32], index: f64, looping: bool) -> f32 {
    let index = if looping {
        index.rem_euclid(samples.len() as f64)
    } else {
        index
    };
    if !(0.0..samples.len() as f64).contains(&index) {
        return 0.0;
    }
    let start = index as usize;
    let end = if looping {
        (start + 1) % samples.len()
    } else {
        (start + 1).min(samples.len() - 1)
    };
    let fraction = (index - start as f64) as f32;
    samples[start] + (samples[end] - samples[start]) * fraction
}

impl Config {
    fn target_frequency(&self, pitch: u8) -> f32 {
        let offset = match self.auto_tune {
            AutoTune::QuarterStep => (self.pitch_offset_cents / 50.0).round() * 50.0,
            AutoTune::HalfStep => (self.pitch_offset_cents / 100.0).round() * 100.0,
            AutoTune::Legacy | AutoTune::Off => 0.0,
        };
        self.tuning * 2.0_f32.powf((f32::from(pitch) - 69.0 + offset / 100.0) / 12.0)
    }

    fn pitch_ratio(&self, voice: &mut Voice, source: f32, reference: f32, retune: f32) -> f32 {
        let octaves = match self.auto_tune {
            AutoTune::Off => 0.0,
            AutoTune::HalfStep | AutoTune::QuarterStep => {
                let measured = source.log2();
                if self.retune_ms.is_some() {
                    let intended = measured - self.expression * (source / reference).log2();
                    let previous = voice.source_octaves.get_or_insert(intended);
                    *previous += (intended - *previous) * retune;
                    (voice.current_hz.log2() - *previous) * self.correction
                } else {
                    voice.current_hz.log2() - measured
                }
            }
            AutoTune::Legacy => {
                ((voice.current_hz / source).log2() + self.expression * (source / reference).log2())
                    * self.correction
            }
        };
        octaves.clamp(-1.5, 1.5).exp2()
    }
}

#[derive(Clone, Debug)]
pub struct Engine {
    samples: Arc<[f32]>,
    contour: Arc<[PitchFrame]>,
    reference: Arc<[f32]>,
    config: Config,
    position: f64,
    output_rate: f64,
    held: Vec<(u8, f32)>,
    voices: Vec<Voice>,
}

impl Engine {
    pub(crate) fn new(
        samples: Vec<f32>,
        contour: Vec<PitchFrame>,
        config: Config,
    ) -> Result<Self, String> {
        let valid = (1..=MAX_VOICES).contains(&config.polyphony)
            && (0.0..=500.0).contains(&config.slide_ms)
            && (0.0..=200.0).contains(&config.attack_ms)
            && (0.0..=300.0).contains(&config.release_ms)
            && (0.5..=2.0).contains(&config.speed)
            && (380.0..=480.0).contains(&config.tuning)
            && (-100.0..=100.0).contains(&config.pitch_offset_cents)
            && config.retune_ms.is_none_or(|ms| (0.0..=300.0).contains(&ms))
            && config.unpitched_root.is_none_or(|root| root <= 127)
            && [
                config.correction,
                config.expression,
                config.unvoiced_gain,
                config.velocity_response,
            ]
            .iter()
            .all(|value| (0.0..=1.0).contains(value));
        if !valid
            || contour.is_empty()
            || contour
                .iter()
                .any(|point| !point.at.is_finite() || !point.hz.is_finite() || point.hz < 0.0
                    || point.reference_hz.is_some_and(|hz| !hz.is_finite() || hz <= 0.0))
            || contour.windows(2).any(|pair| pair[0].at >= pair[1].at)
        {
            return Err("Phrase settings or pitch data are invalid.".into());
        }
        // A local pitch center provides a reference for retaining small pitch movements.
        let reference: Arc<[f32]> = contour
            .iter()
            .enumerate()
            .map(|(index, point)| {
                if let Some(reference) = point.reference_hz { return reference; }
                let neighborhood =
                    &contour[index.saturating_sub(5)..(index + 6).min(contour.len())];
                let (sum, count) = neighborhood
                    .iter()
                    .filter(|other| {
                        point.hz > 0.0
                            && other.hz > 0.0
                            && (other.hz / point.hz).log2().abs() <= 1.0 / 12.0
                    })
                    .fold((0.0, 0), |(sum, count), other| {
                        (sum + other.hz.ln(), count + 1)
                    });
                if count == 0 {
                    0.0
                } else {
                    (sum / count as f32).exp()
                }
            })
            .collect();
        Ok(Self {
            samples: samples.into(),
            contour: contour.into(),
            reference,
            config,
            position: 0.0,
            output_rate: RATE as f64,
            held: Vec::with_capacity(128),
            voices: Vec::with_capacity(MAX_VOICES * 2),
        })
    }

    pub(crate) fn note_on(&mut self, pitch: u8, velocity: f32) {
        if pitch > 127 || !velocity.is_finite() {
            return;
        }
        let velocity = velocity.clamp(0.0, 1.0);
        if velocity == 0.0 {
            self.note_off(pitch);
            return;
        }
        self.held.retain(|&(key, _)| key != pitch);
        self.held.push((pitch, velocity));
        if self.config.restart_on_note {
            self.position = 0.0;
            self.voices.clear();
        }
        self.reconcile();
    }

    pub(crate) fn slide_from_overlap(&mut self, frames: Option<usize>) {
        let ms = if self.config.overlap_slide {
            frames.map_or(self.config.slide_ms, |frames| (frames as f64 / self.output_rate * 1000.0) as f32)
        } else {
            self.config.slide_ms
        };
        self.slide_next(ms);
    }

    pub(crate) fn slide_next(&mut self, milliseconds: f32) {
        if self.config.polyphony == 1 && self.config.slide_ms > 0.0 {
            if let Some(voice) = self.voices.first_mut() {
                voice.slide_ms = Some(milliseconds.clamp(0.0, 500.0));
            }
        }
    }

    pub(crate) fn note_off(&mut self, pitch: u8) {
        self.held.retain(|&(key, _)| key != pitch);
        self.reconcile();
    }

    fn reconcile(&mut self) {
        let wanted = &self.held[self.held.len().saturating_sub(self.config.polyphony)..];
        if self.config.polyphony == 1 {
            if let (Some(voice), Some(&(pitch, velocity))) =
                (self.voices.first_mut(), wanted.last())
            {
                voice.pitch = pitch;
                voice.velocity = velocity;
                voice.released = false;
                return;
            }
        }
        for voice in &mut self.voices {
            voice.released = !wanted.iter().any(|&(pitch, _)| pitch == voice.pitch);
        }
        for &(pitch, velocity) in wanted {
            if let Some(voice) = self.voices.iter_mut().find(|voice| voice.pitch == pitch) {
                voice.velocity = velocity;
            } else {
                if self.voices.len() == MAX_VOICES * 2 {
                    if let Some(old) = self.voices.iter().position(|voice| voice.released) {
                        self.voices.remove(old);
                    }
                }
                self.voices.push(Voice::new(
                    pitch,
                    self.config.target_frequency(pitch),
                    velocity,
                ));
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn reset(&mut self) {
        self.position = 0.0;
        self.held.clear();
        self.voices.clear();
    }

    pub(crate) fn at_output_rate(&mut self, rate: f64) {
        self.output_rate = rate;
    }

    pub(crate) fn fork(&self) -> Self {
        let mut child = self.clone();
        child.held.clear();
        for voice in &mut child.voices {
            voice.gain = 0.0;
            voice.released = true;
            voice.clock = 0;
            voice.grains.iter_mut().for_each(|grain| grain.age = GRAIN);
        }
        child
    }

    pub(crate) fn align_source_clock(&mut self, seconds: f64) {
        if self.config.follow_source_clock {
            self.set_source_time(seconds * f64::from(self.config.speed));
        }
    }

    pub(crate) fn sounding(&self) -> bool {
        !self.held.is_empty() || self.voices.iter().any(|voice| voice.gain > 0.0)
    }

    #[cfg(test)]
    pub(crate) fn source_position(&self) -> f64 { self.position }

    pub(crate) fn tail_seconds(&self) -> f64 {
        f64::from(self.config.release_ms) / 1000.0
    }

    pub(crate) fn set_source_time(&mut self, seconds: f64) {
        let position = (seconds * RATE as f64).clamp(0.0, self.samples.len() as f64);
        if !position.is_finite() || (self.position - position).abs() < 2.0 { return; }
        self.position = position;
        for voice in &mut self.voices {
            voice.clock = 0;
            voice.grains.iter_mut().for_each(|grain| grain.age = GRAIN);
        }
    }

    pub(crate) fn render(&mut self, output: &mut [f32]) {
        let slide = if self.config.slide_ms == 0.0 {
            1.0
        } else {
            1.0 - (-3_000.0 / (self.config.slide_ms * self.output_rate as f32)).exp()
        };
        let retune = self.config.retune_ms.filter(|ms| *ms > 0.0)
            .map_or(1.0, |ms| 1.0 - (-3_000.0 / (ms * self.output_rate as f32)).exp());
        let attack = 1.0 / (self.config.attack_ms * self.output_rate as f32 / 1000.0).max(1.0);
        let release = 1.0 / (self.config.release_ms * self.output_rate as f32 / 1000.0).max(1.0);
        let source_step = RATE as f64 / self.output_rate * f64::from(self.config.speed);
        for value in output {
            let mut mixed = 0.0;
            if self.voices.is_empty() || self.position >= self.samples.len() as f64 {
                *value = 0.0;
                continue;
            }
            let at = self.position / RATE as f64;
            let frame = self
                .contour
                .partition_point(|point| point.at <= at)
                .saturating_sub(1);
            let hz = self.contour[frame].hz;
            let reference = self.reference[frame];
            let normalization = (self.voices.len() as f32).sqrt().recip();
            for voice in &mut self.voices {
                let target = self.config.target_frequency(voice.pitch);
                let coefficient = voice.slide_ms.map_or(slide, |time| {
                    if time == 0.0 {
                        1.0
                    } else {
                        1.0 - (-3_000.0 / (time * self.output_rate as f32)).exp()
                    }
                });
                voice.current_hz += (target - voice.current_hz) * coefficient;
                let mut unvoiced = 1.0;
                let ratio = if let Some(root) = self.config.unpitched_root {
                    // Raw fallback: the original recording is mapped to one explicit key.
                    voice.source_octaves = None;
                    (voice.current_hz / self.config.target_frequency(root)).clamp(0.354, 2.828)
                } else if hz > 0.0 && reference > 0.0 {
                    self.config.pitch_ratio(voice, hz, reference, retune)
                } else {
                    voice.source_octaves = None;
                    unvoiced = self.config.unvoiced_gain;
                    1.0
                };
                voice.gain = if voice.released {
                    (voice.gain - release).max(0.0)
                } else {
                    (voice.gain + attack).min(1.0)
                };
                let velocity = 1.0 + (voice.velocity - 1.0) * self.config.velocity_response;
                mixed += voice.sample(
                    &self.samples,
                    self.position,
                    ratio * RATE as f32 / self.output_rate as f32,
                    source_step,
                    hz,
                    self.config.loop_source,
                ) * voice.gain
                    * velocity
                    * unvoiced;
            }
            *value = (mixed * normalization).clamp(-1.0, 1.0);
            self.voices
                .retain(|voice| !voice.released || voice.gain > 0.0);
            if !self.held.is_empty() {
                self.position += source_step;
                if self.config.loop_source && self.position >= self.samples.len() as f64 {
                    self.position = self.position.rem_euclid(self.samples.len() as f64);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn engine(polyphony: usize, restart_on_note: bool) -> Engine {
        Engine::new(
            (0..RATE)
                .map(|i| (i as f32 * 440.0 * std::f32::consts::TAU / RATE as f32).sin())
                .collect(),
            vec![PitchFrame { at: 0.0, hz: 440.0, reference_hz: None }],
            Config {
                polyphony,
                slide_ms: 25.0,
                overlap_slide: false,
                follow_source_clock: false,
                restart_on_note,
                loop_source: false,
                auto_tune: AutoTune::Legacy,
                pitch_offset_cents: 0.0,
                retune_ms: None,
                unpitched_root: None,
                correction: 1.0,
                expression: 1.0,
                tuning: 440.0,
                unvoiced_gain: 1.0,
                speed: 1.0,
                attack_ms: 4.0,
                release_ms: 10.0,
                velocity_response: 0.0,
            },
        )
        .unwrap()
    }

    #[test]
    fn auto_tune_corrects_the_measured_source_to_the_triggered_note() {
        let source_hz = 449.0;
        for (mode, offset, expected) in [
            (AutoTune::Off, 0.0, source_hz),
            (AutoTune::HalfStep, 0.0, 440.0),
            (AutoTune::QuarterStep, 50.0, 440.0 * 2.0_f32.powf(1.0 / 24.0)),
        ] {
            let mut config = engine(1, false).config;
            config.auto_tune = mode;
            config.pitch_offset_cents = offset;
            let source = (0..RATE).map(|i|
                (i as f32 * source_hz * std::f32::consts::TAU / RATE as f32).sin()
            ).collect();
            let mut phrase = Engine::new(source,
                vec![PitchFrame { at: 0.0, hz: source_hz, reference_hz: None }], config).unwrap();
            phrase.note_on(69, 1.0);
            let mut audio = vec![0.0; RATE / 2];
            phrase.render(&mut audio);
            let measured = measure_pitch(&audio[RATE / 10..]);
            assert!((measured - expected).abs() < 4.0, "{mode:?}: got {measured} Hz, expected {expected} Hz");
        }
    }

    #[test]
    fn natural_correction_keeps_some_vibrato_and_bends() {
        let mut phrase = engine(1, false);
        phrase.config.auto_tune = AutoTune::HalfStep;
        phrase.config.retune_ms = Some(65.0);
        phrase.config.correction = 0.85;
        phrase.config.expression = 0.75;
        let reference = 452.0;
        let lower = 447.0;
        let upper = 457.0;
        let correction_pitch = |source| {
            let mut voice = Voice::new(69, 440.0, 1.0);
            source * phrase.config.pitch_ratio(&mut voice, source, reference, 1.0)
        };
        let low = correction_pitch(lower);
        let high = correction_pitch(upper);
        assert!(low < 440.0 && high > 440.0);
        assert!(high - low < upper - lower);
        assert!((correction_pitch(reference) - 440.0).abs() < 3.0);
    }

    fn measure_pitch(samples: &[f32]) -> f32 {
        let mut crossings = samples.windows(2).enumerate().filter_map(|(i, w)|
            (w[0] <= 0.0 && w[1] > 0.0).then_some(i as f32 - w[0] / (w[1] - w[0]))
        );
        let first = crossings.next().expect("audible output");
        let (count, last) = crossings.fold((0, first), |(count, _), at| (count + 1, at));
        RATE as f32 * count as f32 / (last - first)
    }

    #[test]
    fn shares_source_position_and_pauses_only_with_no_notes() {
        let mut engine = engine(2, false);
        let mut block = [0.0; 512];
        engine.note_on(69, 1.0);
        engine.render(&mut block);
        assert!(block.iter().any(|x| x.abs() > 0.1));
        engine.note_on(76, 1.0);
        assert_eq!(engine.position, 512.0);
        engine.render(&mut block);
        assert_eq!(engine.position, 1024.0);
        engine.note_off(76);
        engine.render(&mut block);
        engine.note_off(69);
        engine.render(&mut block);
        assert_eq!(engine.position, 1536.0);
        engine.note_on(72, 1.0);
        engine.render(&mut block);
        assert_eq!(engine.position, 2048.0);
    }

    #[test]
    fn octave_transposition_does_not_double_source_speed() {
        let mut engine = engine(1, false);
        engine.note_on(81, 1.0);
        let mut samples = [0.0; 8192];
        engine.render(&mut samples);
        assert_eq!(engine.position, samples.len() as f64);
        let energy = |hz: f32| {
            let (re, im) =
                samples[1024..]
                    .iter()
                    .enumerate()
                    .fold((0.0, 0.0), |(re, im), (i, sample)| {
                        let angle = std::f32::consts::TAU * hz * i as f32 / RATE as f32;
                        (re + sample * angle.cos(), im + sample * angle.sin())
                    });
            re * re + im * im
        };
        assert!(energy(880.0) > energy(440.0) * 10.0);
    }

    #[test]
    fn last_note_takes_over_and_optional_restart_rewinds() {
        let mut engine = engine(1, false);
        engine.note_on(69, 1.0);
        engine.render(&mut [0.0; 128]);
        engine.note_on(76, 1.0);
        assert_eq!(engine.voices.len(), 1);
        assert_eq!(engine.voices[0].pitch, 76);
        assert_eq!(engine.voices[0].current_hz, 440.0);
        assert_eq!(engine.position, 128.0);
        engine.config.restart_on_note = true;
        engine.note_on(78, 1.0);
        assert_eq!(engine.position, 0.0);
    }
}
