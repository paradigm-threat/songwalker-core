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
    gain: f64,
    a1: f64,
    a2: f64,
}

impl Resonance {
    fn new(hz: f64, band: f64, rate: f64) -> Self {
        let radius = (-PI * band / rate).exp();
        let angle = TAU * hz.min(rate * 0.43) / rate;
        Self {
            gain: 1.0 - radius,
            a1: 2.0 * radius * angle.cos(),
            a2: -radius * radius,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Segment {
    end: usize,
    filters: [Resonance; 3],
    voiced: f64,
    noise: f64,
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
            VocalPreset::Soft => (146.0, 0.93, 0.66, Waveform::Sawtooth),
            VocalPreset::Bright => (174.0, 1.08, 0.81, Waveform::Sawtooth),
            VocalPreset::Robot => (123.0, 1.13, 0.74, Waveform::Square),
        };
        let pitch = hz.unwrap_or(speech_hz).min(rate * 0.4);
        let gate_seconds = gate as f64 / rate;
        let scale = scale * config.formant_scale;
        let pitched = hz.is_some();
        let core_end = if pitched && config.release == VocalRelease::Natural {
            phones
                .iter()
                .rposition(|phone| phone.vowel || phone.voiced > 0.5)
                .map_or(phones.len(), |at| at + 1)
        } else {
            phones.len()
        };
        let vowel_seconds: f64 = phones[..core_end]
            .iter()
            .filter(|p| p.vowel)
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
            pitch * shape
        };
        let mut segments = Vec::with_capacity(phones.len());
        let mut elapsed = 0.0;
        let mut end = 0;
        if gate > 0 {
            for (i, phone) in phones.iter().enumerate() {
                let seconds = if i >= core_end {
                    phone.seconds
                } else if pitched && vowel_seconds > 0.0 && voiced_length > consonants + 0.025 {
                    if phone.vowel {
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
                    [100.0, 130.0, 180.0]
                } else {
                    [170.0, 480.0, 620.0]
                };
                let filters = std::array::from_fn(|j| {
                    Resonance::new(phone.formants[j] * scale, bands[j], rate)
                });
                let start = contour(i);
                let finish = contour(i + 1);
                segments.push(Segment {
                    end: next,
                    filters,
                    voiced: phone.voiced * voice_gain,
                    noise: phone.noise * config.breath,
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
    history: [[f64; 2]; 3],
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
        let mut voice = Self {
            plan: plan.clone(),
            osc: Oscillator::new(plan.wave, rate),
            noise_state: 0x5699_1b7d ^ (id as u32).wrapping_mul(0x9e37_79b9),
            history: [[0.0; 2]; 3],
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
        let voiced = self.osc.next_sample() * segment.voiced;
        self.noise_state ^= self.noise_state << 13;
        self.noise_state ^= self.noise_state >> 17;
        self.noise_state ^= self.noise_state << 5;
        let noise = (f64::from(self.noise_state) / f64::from(u32::MAX) * 2.0 - 1.0) * segment.noise;
        let input = voiced + noise;
        let mut sample = 0.30 * voiced + 0.24 * noise;
        for (i, (filter, state)) in segment.filters.iter().zip(&mut self.history).enumerate() {
            let output = filter.gain * input + filter.a1 * state[0] + filter.a2 * state[1];
            state[1] = state[0];
            state[0] = output;
            sample += output * [0.5, 0.34, 0.18][i];
        }
        self.gain += (self.plan.gain * self.velocity - self.gain) / self.ramp as f64;
        let envelope = self
            .age
            .min(self.plan.frames - self.position)
            .min(self.ramp) as f64
            / self.ramp as f64;
        self.position += 1;
        self.age = self.age.saturating_add(1);
        sample.clamp(-1.0, 1.0) * envelope * self.gain * 0.4
    }
}
