//! Deterministic formant synthesis. The renderer consumes prepared phone segments.
use std::{
    f64::consts::{PI, TAU},
    sync::Arc,
};

use super::{
    english::{Phone, pronounce},
    oscillator::{Oscillator, Waveform},
};
use crate::vocal::{VocalPreset, VocalRelease, VocalSettings};

#[derive(Clone, Copy, Debug, PartialEq)]
struct Resonance {
    feed: f64,
    a1: f64,
    a2: f64,
}

impl Resonance {
    fn new(hz: f64, band: f64, rate: f64) -> Self {
        let radius = (-PI * band / rate).exp();
        let angle = TAU * hz.min(rate * 0.43) / rate;
        Self {
            // A band-pass with zeros at DC and Nyquist. Normalize the peak so
            // a lower first formant does not drown out the second and third.
            feed: (1.0 - radius * radius) * 0.5,
            a1: 2.0 * radius * angle.cos(),
            a2: -radius * radius,
        }
    }

    fn approach(self, next: Self, fraction: f64) -> Self {
        Self {
            feed: self.feed + (next.feed - self.feed) * fraction,
            a1: self.a1 + (next.a1 - self.a1) * fraction,
            a2: self.a2 + (next.a2 - self.a2) * fraction,
        }
    }

    fn voice(self, input: f64, state: &mut [f64; 2]) -> f64 {
        // Normalize the all-pole stage at DC. In series, the stages shape a
        // single glottal source into the vocal tract's spectral envelope.
        let output = (1.0 - self.a1 - self.a2) * input + self.a1 * state[0] + self.a2 * state[1];
        state[1] = state[0];
        state[0] = output;
        output
    }

    fn noise(self, input: f64, state: &mut [f64; 2]) -> f64 {
        let input = self.feed * input;
        let output = input + state[0];
        state[0] = self.a1 * output + state[1];
        state[1] = self.a2 * output - input;
        output
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Segment {
    end: usize,
    filters: [Resonance; 3],
    voiced: f64,
    noise: f64,
    burst: bool,
    transition_frames: usize,
    pitch_start: f64,
    pitch_step: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct PreparedVoice {
    segments: Arc<[Segment]>,
    pub frames: usize,
    pub gain: f64,
    pub wave: Waveform,
    pub start_hz: f64,
    pub target_hz: f64,
    pub bend_frames: usize,
    pub previous: Option<usize>,
    pub hold: bool,
}

impl PreparedVoice {
    pub fn new(text: &str, config: VocalSettings, hz: Option<f64>, gate: usize, rate: f64) -> Self {
        let pronounced = pronounce(text);
        Self::from_phones(text, &pronounced, config, hz, gate, rate)
    }

    pub(super) fn from_phones(
        text: &str,
        phones: &[Phone],
        config: VocalSettings,
        hz: Option<f64>,
        gate: usize,
        rate: f64,
    ) -> Self {
        let (speech_hz, scale, voice_gain, waveform) = match config.preset {
            VocalPreset::Soft => (128.0, 0.96, 0.80, Waveform::Sawtooth),
            VocalPreset::Bright => (153.0, 1.05, 0.86, Waveform::Sawtooth),
            VocalPreset::Robot => (123.0, 1.13, 0.74, Waveform::Square),
        };
        let pitch = hz.unwrap_or(speech_hz).min(rate * 0.4);
        let gate_seconds = gate as f64 / rate;
        let scale = scale * config.formant_scale;
        let pitched = hz.is_some();
        let core_end = if pitched && config.release == VocalRelease::Natural {
            phones
                .iter()
                .rposition(|phone| phone.vowel)
                .map_or(phones.len(), |at| at + 1)
        } else {
            phones.len()
        };
        let vowel_seconds: f64 = phones[..core_end]
            .iter()
            .filter(|p| p.vowel && !p.vowel_glide)
            .map(|p| p.seconds)
            .sum();
        let spoken_seconds: f64 = phones[..core_end].iter().map(|p| p.seconds).sum();
        let consonants = spoken_seconds - vowel_seconds;
        let voiced_length = if pitched {
            gate_seconds
        } else if config.release == VocalRelease::Gate {
            spoken_seconds.min(gate_seconds)
        } else {
            spoken_seconds
        };
        let strict_scale = voiced_length / spoken_seconds.max(0.001);
        let question = text.trim_end().ends_with('?');
        let flat = config.preset == VocalPreset::Robot;
        let utterance_length = phones.len().max(1) as f64;
        let contour = |at: usize| {
            if pitched || flat {
                return pitch;
            }
            let progress = at as f64 / utterance_length;
            let shape = if question {
                0.93 + 0.23 * progress * progress
            } else {
                1.13 - 0.27 * progress
            };
            let emphasis = phones.get(at).is_some_and(|phone| phone.stressed);
            pitch * shape * if emphasis { 1.15 } else { 0.98 }
        };
        let mut segments = Vec::with_capacity(phones.len());
        let mut elapsed = 0.0;
        let mut end = 0;
        if gate > 0 {
            for (i, phone) in phones.iter().enumerate() {
                let seconds = if i >= core_end {
                    phone.seconds
                } else if pitched && vowel_seconds > 0.0 && voiced_length > consonants + 0.025 {
                    if phone.vowel && !phone.vowel_glide {
                        phone.seconds * (voiced_length - consonants) / vowel_seconds
                    } else {
                        phone.seconds
                    }
                } else {
                    phone.seconds * strict_scale
                };
                elapsed += seconds;
                let next = if pitched && i + 1 == core_end {
                    gate
                } else {
                    (elapsed * rate).round() as usize
                };
                if next <= end {
                    continue;
                }
                let bands = if phone.vowel {
                    [110.0, 150.0, 230.0]
                } else {
                    [210.0, 620.0, 920.0]
                };
                let filters = std::array::from_fn(|j| {
                    Resonance::new(phone.formants[j] * scale, bands[j], rate)
                });
                let start = contour(i);
                let finish = contour(i + 1);
                segments.push(Segment {
                    end: next,
                    filters,
                    voiced: phone.voiced
                        * voice_gain
                        * if !pitched && phone.vowel && !phone.stressed {
                            0.85
                        } else {
                            1.0
                        },
                    noise: phone.noise * config.breath,
                    burst: phone.burst,
                    transition_frames: ((rate * if phone.vowel_glide { 0.038 } else { 0.012 })
                        as usize)
                        .min(next - end)
                        .max(1),
                    pitch_start: start,
                    pitch_step: (finish - start) / (next - end) as f64,
                });
                end = next;
            }
        }
        Self {
            segments: segments.into(),
            frames: end,
            gain: config.gain,
            wave: waveform,
            start_hz: pitch,
            target_hz: pitch,
            bend_frames: 0,
            previous: None,
            hold: false,
        }
    }
}

#[derive(Clone)]
pub(super) struct VocalVoice {
    plan: PreparedVoice,
    osc: Oscillator,
    noise_state: u32,
    voiced_history: [[f64; 2]; 3],
    noise_history: [[f64; 2]; 2],
    filters: [Resonance; 3],
    filter_start: [Resonance; 3],
    previous_voiced: f64,
    previous_noise: f64,
    voiced_level: f64,
    frication: f64,
    position: usize,
    age: usize,
    segment: usize,
    segment_start: usize,
    ramp: usize,
    current_hz: f64,
    glide: f64,
    gain: f64,
    velocity: f64,
    pub id: usize,
}

impl VocalVoice {
    pub fn new(plan: &PreparedVoice, id: usize, rate: f64, velocity: f64) -> Self {
        let filters = plan
            .segments
            .first()
            .map_or([Resonance::new(500.0, 100.0, rate); 3], |s| s.filters);
        let mut voice = Self {
            plan: plan.clone(),
            osc: Oscillator::new(plan.wave, rate),
            noise_state: 0x5699_1b7d ^ (id as u32).wrapping_mul(0x9e37_79b9),
            voiced_history: [[0.0; 2]; 3],
            noise_history: [[0.0; 2]; 2],
            filters,
            filter_start: filters,
            previous_voiced: 0.0,
            previous_noise: 0.0,
            voiced_level: 0.0,
            frication: 0.0,
            position: 0,
            age: 0,
            segment: 0,
            segment_start: 0,
            ramp: (rate * 0.005).max(1.0) as usize,
            current_hz: plan.start_hz,
            glide: 1.0,
            gain: plan.gain * velocity,
            velocity,
            id,
        };
        voice.retarget(plan, id, velocity);
        voice
    }

    pub fn retarget(&mut self, plan: &PreparedVoice, id: usize, velocity: f64) {
        self.plan = plan.clone();
        self.id = id;
        self.position = 0;
        self.filter_start = self.filters;
        self.segment = 0;
        self.segment_start = 0;
        self.current_hz = plan.start_hz;
        self.glide = if plan.bend_frames > 0 {
            (plan.target_hz / plan.start_hz).powf(1.0 / plan.bend_frames as f64)
        } else {
            1.0
        };
        self.velocity = velocity;
        if self.age == 0 {
            self.gain = plan.gain * velocity;
        }
    }

    pub fn frequency(&self) -> f64 {
        self.current_hz
    }

    pub fn finished(&self) -> bool {
        self.position >= self.plan.frames
    }

    pub fn next(&mut self) -> f64 {
        if self.finished() {
            return 0.0;
        }
        let mut segment = &self.plan.segments[self.segment];
        if self.position >= segment.end {
            self.segment_start = segment.end;
            self.filter_start = self.filters;
            self.segment += 1;
            segment = &self.plan.segments[self.segment];
        }
        let local = self.position - self.segment_start;
        self.current_hz = if self.position < self.plan.bend_frames {
            if self.position == 0 {
                self.plan.start_hz
            } else {
                self.current_hz * self.glide
            }
        } else {
            segment.pitch_start + local as f64 * segment.pitch_step
        };
        self.osc.frequency = self.current_hz;
        let progress = (local as f64 + 1.0) / segment.transition_frames as f64;
        let blend = progress.min(1.0);
        let oscillator = self.osc.next_sample();
        self.noise_state ^= self.noise_state << 13;
        self.noise_state ^= self.noise_state >> 17;
        self.noise_state ^= self.noise_state << 5;
        let random = f64::from(self.noise_state) / f64::from(u32::MAX) * 2.0 - 1.0;
        // Frication benefits from high frequencies. Do not run its direct path
        // through the low formants that carry the vowels.
        let noise = random - self.previous_noise * 0.92;
        self.previous_noise = random;
        let burst = if segment.burst {
            0.36 + 0.94 * (-3.5 * progress).exp()
        } else {
            1.0
        };
        let noise_drive = segment.noise * burst;
        let smoothing = 1.0 / self.ramp as f64;
        self.voiced_level += (segment.voiced - self.voiced_level) * smoothing;
        self.frication += (noise_drive - self.frication) * smoothing;
        let voiced = oscillator * self.voiced_level;
        // Tilt the pulse spectrum while keeping a little of the fundamental.
        let mut vowel = voiced - 0.52 * self.previous_voiced;
        self.previous_voiced = voiced;
        let mut consonant = 0.12 * noise * self.frication;
        for (i, target) in segment.filters.iter().enumerate() {
            let filter = self.filter_start[i].approach(*target, blend);
            self.filters[i] = filter;
            vowel = filter.voice(vowel, &mut self.voiced_history[i]);
            if i != 0 {
                consonant +=
                    filter.noise(noise * self.frication, &mut self.noise_history[i - 1]) * 0.68;
            }
        }
        let sample = 0.78 * vowel + 0.060 * voiced + consonant;
        self.gain += (self.plan.gain * self.velocity - self.gain) / self.ramp as f64;
        let envelope = self
            .age
            .min(self.plan.frames - self.position)
            .min(self.ramp) as f64
            / self.ramp as f64;
        self.position += 1;
        self.age = self.age.saturating_add(1);
        sample.clamp(-1.0, 1.0) * envelope * self.gain * 0.48
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_sung_vowels_keep_a_short_glide_before_the_consonant_tail() {
        let rate = 44_100.0;
        let settings = VocalSettings::default();
        let gate = rate as usize;
        let plan = PreparedVoice::new("time", settings, Some(220.0), gate, rate);
        let glide = plan.segments.len() - 2;
        let glide_frames = plan.segments[glide].end - plan.segments[glide - 1].end;
        assert_eq!(plan.segments[glide].end, gate);
        assert!((2_800..2_900).contains(&glide_frames));
        assert!(plan.frames > gate);
        let mut voice = VocalVoice::new(&plan, 0, rate, 1.0);
        assert!(
            (0..plan.frames)
                .filter_map(|frame| {
                    let sample = voice.next();
                    (frame >= gate).then_some(sample.abs())
                })
                .any(|sample| sample > 0.005)
        );

        let gated = VocalSettings {
            release: VocalRelease::Gate,
            ..settings
        };
        assert_eq!(
            PreparedVoice::new("time", gated, Some(220.0), gate, rate).frames,
            gate
        );
    }

    #[test]
    fn vowel_and_consonant_synthesis_stays_finite_at_supported_rates() {
        for rate in [32_000.0, 44_100.0, 48_000.0] {
            let plan = PreparedVoice::new(
                "See you next time.",
                VocalSettings::default(),
                None,
                (rate * 2.0) as usize,
                rate,
            );
            let mut voice = VocalVoice::new(&plan, 0, rate, 1.0);
            let peak = (0..plan.frames)
                .map(|_| {
                    let sample = voice.next();
                    assert!(sample.is_finite());
                    sample.abs()
                })
                .fold(0.0, f64::max);
            assert!(
                peak > 0.02 && peak <= 0.34,
                "sample rate {rate}, peak {peak}"
            );
            assert!(voice.finished());
        }
    }
}
