//! Mixer — Sums multiple voice outputs with master gain.

/// A simple summing mixer that accumulates audio from multiple sources.
#[derive(Debug, Clone)]
pub struct Mixer {
    pub master_gain: f64,
    buffer: Vec<f64>,
    right: Vec<f64>,
}

impl Mixer {
    pub fn new() -> Self {
        Mixer {
            master_gain: 0.6,  // Headroom for overlapping voices; output clamped to ±1
            buffer: Vec::new(),
            right: Vec::new(),
        }
    }

    /// Prepare a buffer of `num_samples` filled with zeros.
    pub fn clear(&mut self, num_samples: usize) {
        self.buffer.clear();
        self.buffer.resize(num_samples, 0.0);
        self.right.clear();
        self.right.resize(num_samples, 0.0);
    }

    /// Add a sample at the given index.
    pub fn add(&mut self, index: usize, sample: f64) {
        self.add_stereo(index, sample, sample);
    }

    pub(crate) fn add_stereo(&mut self, index: usize, left: f64, right: f64) {
        if index < self.buffer.len() {
            self.buffer[index] += left;
            self.right[index] += right;
        }
    }

    /// Get the mixed output buffer, with master gain and hard clamp to ±1.
    /// Avoids tanh soft-clip distortion; clamp only engages on overflow.
    pub fn output(&self) -> Vec<f64> {
        self.buffer
            .iter()
            .map(|&s| (s * self.master_gain).clamp(-1.0, 1.0))
            .collect()
    }

    /// Copy the processed mix to a caller-owned buffer.
    pub(crate) fn write_output(&self, output: &mut [f64]) {
        for (destination, sample) in output.iter_mut().zip(&self.buffer) {
            *destination = soft_clip(sample * self.master_gain);
        }
    }

    pub(crate) fn sum_at(&self, index: usize) -> f64 {
        self.buffer[index]
    }

    pub(crate) fn sum_right_at(&self, index: usize) -> f64 {
        self.right[index]
    }

    pub(crate) fn write_stereo(&self, left: &mut [f64], right: &mut [f64]) {
        for index in 0..left.len().min(self.buffer.len()) {
            left[index] = soft_clip(self.buffer[index] * self.master_gain);
            right[index] = soft_clip(self.right[index] * self.master_gain);
        }
    }

    pub(crate) fn master_sample(&self, sum: f64) -> f64 {
        soft_clip(sum * self.master_gain)
    }

    /// Access the raw buffer length.
    pub fn len(&self) -> usize {
        self.buffer.len()
    }

    /// Is the buffer empty?
    pub fn is_empty(&self) -> bool {
        self.buffer.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_buffer() {
        let mut m = Mixer::new();
        m.clear(128);
        let out = m.output();
        assert_eq!(out.len(), 128);
        assert!(out.iter().all(|&s| s == 0.0));
    }

    #[test]
    fn accumulates_samples() {
        let mut m = Mixer::new();
        m.master_gain = 1.0;
        m.clear(4);
        m.add(0, 0.5);
        m.add(0, 0.3);
        m.add(1, 1.0);
        let out = m.output();
        assert!((out[0] - 0.8f64.clamp(-1.0, 1.0)).abs() < 1e-10);
        assert!((out[1] - 1.0f64.clamp(-1.0, 1.0)).abs() < 1e-10);
        assert!((out[2] - 0.0).abs() < 1e-10);
    }

    #[test]
    fn soft_clip_prevents_overflow() {
        let mut m = Mixer::new();
        m.master_gain = 1.0;
        m.clear(1);
        m.add(0, 100.0);
        let out = m.output();
        assert!(
            out[0].abs() <= 1.0,
            "Clamp should keep output <= 1.0, got {}",
            out[0]
        );
    }
}
