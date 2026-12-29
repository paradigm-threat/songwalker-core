use crate::compiler::{FilterEnvelope, InstrumentConfig, TrackCurve, TrackParameter};

use super::envelope::Envelope;
use super::filter::{BiquadFilter, FilterType};

#[derive(Debug, Clone, Copy)]
pub(crate) struct TrackValues {
    pub volume: f64,
    pub expression: f64,
    pub bend: f64,
    pub cutoff: Option<f64>,
    pub resonance: Option<f64>,
}

impl Default for TrackValues {
    fn default() -> Self {
        Self { volume: 1.0, expression: 1.0, bend: 0.0, cutoff: None, resonance: None }
    }
}

impl TrackValues {
    pub fn set(&mut self, parameter: TrackParameter, value: f64) {
        match parameter {
            TrackParameter::Volume => self.volume = value,
            TrackParameter::Expression => self.expression = value,
            TrackParameter::PitchBend => self.bend = value,
            TrackParameter::Cutoff => self.cutoff = Some(value),
            TrackParameter::Resonance => self.resonance = Some(value),
        }
    }

    pub fn gain(self) -> f64 {
        self.volume * self.expression
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct TrackAutomation {
    start: f64,
    frames_per_beat: f64,
    curves: Vec<TrackCurve>,
}

impl TrackAutomation {
    pub fn new(start: f64, frames_per_beat: f64, curves: Vec<TrackCurve>) -> Self {
        Self { start, frames_per_beat, curves }
    }

    pub fn at(&self, frame: usize) -> TrackValues {
        let beat = frame as f64 / self.frames_per_beat - self.start;
        let mut values = TrackValues::default();
        for curve in &self.curves {
            let next = curve.points.partition_point(|point| point[0] <= beat);
            let value = match next {
                0 => continue,
                index if index == curve.points.len() => curve.points[index - 1][1],
                index => {
                    let [start, first] = curve.points[index - 1];
                    let [end, last] = curve.points[index];
                    first + (last - first) * (beat - start) / (end - start)
                }
            };
            values.set(curve.parameter, value);
        }
        values
    }

    pub fn filters(&self) -> bool {
        self.curves.iter().any(|curve| {
            matches!(curve.parameter, TrackParameter::Cutoff | TrackParameter::Resonance)
        })
    }
}

#[derive(Clone)]
pub(crate) struct VoiceFilter {
    cutoff: Option<f64>,
    resonance: Option<f64>,
    envelope: Option<(Envelope, f64)>,
    left: BiquadFilter,
    right: BiquadFilter,
    smoothed: Option<(f64, f64)>,
    sample_rate: f64,
    smoothing: f64,
    refresh: u8,
}

impl VoiceFilter {
    pub fn new(rate: f64, instrument: &InstrumentConfig) -> Self {
        let envelope = instrument.cutoff_envelope.map(|FilterEnvelope {
            attack, decay, sustain, release, depth,
        }| {
            let mut envelope = Envelope::new(rate);
            envelope.attack = attack;
            envelope.decay = decay;
            envelope.sustain = sustain;
            envelope.release = release;
            envelope.gate_on();
            (envelope, depth)
        });
        Self {
            cutoff: instrument.cutoff,
            resonance: instrument.resonance,
            envelope,
            left: BiquadFilter::new(FilterType::Lowpass, rate),
            right: BiquadFilter::new(FilterType::Lowpass, rate),
            smoothed: None,
            sample_rate: rate,
            smoothing: 1.0 - (-1.0 / (0.005 * rate)).exp(),
            refresh: 0,
        }
    }

    pub fn release(&mut self) {
        if let Some((envelope, _)) = &mut self.envelope {
            envelope.gate_off();
        }
    }

    pub fn apply(&mut self, frame: (f64, f64), values: TrackValues) -> (f64, f64) {
        let base = values.cutoff.or(self.cutoff);
        let resonance = values.resonance.or(self.resonance);
        if base.is_none() && resonance.is_none() && self.envelope.is_none() {
            return frame;
        }
        let modulation = self.envelope.as_mut().map_or(0.0, |(envelope, depth)| {
            envelope.next_sample() * *depth
        });
        let cutoff = base.unwrap_or(127.0) * (1.0 + modulation);
        let resonance = resonance.unwrap_or(0.0);
        let (mut c, mut r) = self.smoothed.unwrap_or((cutoff, resonance));
        c += (cutoff - c) * self.smoothing;
        r += (resonance - r) * self.smoothing;
        self.smoothed = Some((c, r));
        if self.refresh == 0 {
            let hz = (110.0 * (0.25 + c / 24.0).exp2()).min(self.sample_rate * 0.45);
            let q = (std::f64::consts::FRAC_1_SQRT_2 * (r * 0.009_375 * 10_f64.ln()).exp()).min(8.0);
            for filter in [&mut self.left, &mut self.right] {
                filter.set_frequency(hz);
                filter.set_q(q);
            }
        }
        self.refresh = (self.refresh + 1) & 15;
        (self.left.process(frame.0), self.right.process(frame.1))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn curves_interpolate_with_independent_volume_and_expression() {
        let automation = TrackAutomation::new(2.0, 100.0, vec![
            TrackCurve { parameter: TrackParameter::Volume, points: vec![[0.0, 0.5]] },
            TrackCurve { parameter: TrackParameter::Expression, points: vec![[0.0, 0.0], [1.0, 1.0]] },
        ]);
        assert_eq!(automation.at(199).gain(), 1.0);
        assert_eq!(automation.at(250).gain(), 0.25);
        assert_eq!(automation.at(400).gain(), 0.5);
    }
}
