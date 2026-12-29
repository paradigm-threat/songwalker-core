//! Stereo-linked lookahead limiter. The detector estimates inter-sample peaks
//! with a four-phase windowed-sinc interpolator.
use std::collections::VecDeque;
use std::f64::consts::PI;

const TAPS: usize = 24;

#[derive(Clone)]
pub(super) struct PeakLimiter {
    phases: [[f64; TAPS]; 3],
    history: [(f64, f64); 2 * TAPS],
    delay: Vec<(f64, f64)>,
    maxima: VecDeque<(usize, f64)>,
    frame: usize,
    gain: f64,
    lowest_gain: f64,
    release: f64,
    ceiling: f64,
}

impl PeakLimiter {
    pub(super) fn new(rate: f64, ceiling_dbtp: f64) -> Self {
        let phases = [0.25, 0.5, 0.75].map(|fraction| {
            let mut weights = std::array::from_fn(|tap| {
                let offset = tap as f64 - (TAPS / 2 - 1) as f64 - fraction;
                let window = 0.5 + 0.5 * (PI * offset / (TAPS / 2) as f64).cos();
                (PI * offset).sin() / (PI * offset) * window
            });
            let sum: f64 = weights.iter().sum();
            weights.iter_mut().for_each(|value| *value /= sum);
            weights
        });
        let delay = ((rate * 0.005).round() as usize).max(TAPS);
        Self {
            phases,
            history: [(0.0, 0.0); 2 * TAPS],
            delay: vec![(0.0, 0.0); delay],
            maxima: VecDeque::with_capacity(delay + 2),
            frame: 0,
            gain: 1.0,
            lowest_gain: 1.0,
            release: (-1.0 / (rate * 0.075)).exp(),
            // Allow for interpolation and small changes in the gain envelope.
            ceiling: 10.0_f64.powf((ceiling_dbtp - 0.2) / 20.0),
        }
    }

    pub(super) fn latency(&self) -> usize {
        self.delay.len()
    }

    pub(super) fn reduction_db(&self) -> f64 {
        -20.0 * self.lowest_gain.log10()
    }

    pub(super) fn reset(&mut self) {
        self.history.fill((0.0, 0.0));
        self.delay.fill((0.0, 0.0));
        self.maxima.clear();
        self.frame = 0;
        self.gain = 1.0;
        self.lowest_gain = 1.0;
    }

    pub(super) fn prefill(&self) -> usize {
        self.latency().saturating_sub(self.frame)
    }

    pub(super) fn output_position(&self) -> usize {
        self.frame.saturating_sub(self.latency())
    }

    fn detect(&mut self, input: (f64, f64)) -> f64 {
        let slot = self.frame % TAPS;
        self.history[slot] = input;
        self.history[slot + TAPS] = input;
        let start = (slot + 1) % TAPS;
        let mut peak = input.0.abs().max(input.1.abs());
        for weights in &self.phases {
            let (left, right) = weights.iter().zip(&self.history[start..start + TAPS]).fold(
                (0.0, 0.0),
                |(left, right), (weight, sample)| {
                    (left + weight * sample.0, right + weight * sample.1)
                },
            );
            peak = peak.max(left.abs()).max(right.abs());
        }
        peak
    }

    pub(super) fn push(&mut self, frame: (f64, f64)) -> (f64, f64) {
        let peak = self.detect(frame);
        let earliest = self.frame.saturating_sub(self.latency());
        while self
            .maxima
            .front()
            .is_some_and(|(index, _)| *index < earliest)
        {
            self.maxima.pop_front();
        }
        while self
            .maxima
            .back()
            .is_some_and(|(_, maximum)| *maximum <= peak)
        {
            self.maxima.pop_back();
        }
        self.maxima.push_back((self.frame, peak));
        let limit = self.ceiling / self.maxima[0].1;
        self.gain = limit.min(1.0 - self.release * (1.0 - self.gain));
        self.lowest_gain = self.lowest_gain.min(self.gain);
        let slot = self.frame % self.latency();
        let (left, right) = std::mem::replace(&mut self.delay[slot], frame);
        self.frame += 1;
        (left * self.gain, right * self.gain)
    }
}
