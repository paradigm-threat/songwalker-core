//! Score-only preparation ahead of a fixed note onset.

use crate::compiler::InstrumentConfig;

pub(crate) const DEFAULT_HORIZON: f64 = 1.0;
pub(crate) const MAX_PRECURSOR_SECONDS: f64 = 0.1;

#[derive(Clone, Copy)]
pub(crate) struct Notice<'a> {
    pub key: u8,
    pub alias: Option<&'a str>,
    /// Earliest frame available when the rolling render horizon reaches the note.
    pub render_cursor: usize,
    pub target_frame: usize,
    pub sample_rate: f64,
    pub seed: u32,
}

impl Notice<'_> {
    pub fn available_frames(self) -> usize { self.target_frame.saturating_sub(self.render_cursor) }

    pub fn prepare(self, config: &InstrumentConfig, gain: f64, output: &mut Vec<Precursor>) {
        let frames = config.precursor_ms.unwrap_or(0.0) * self.sample_rate / 1000.0;
        let frames = (frames as usize).min(self.available_frames());
        let gain = gain * config.precursor_gain.unwrap_or(0.04);
        if frames < 3 || gain <= 0.0 { return; }
        output.push(Precursor {
            start: self.target_frame - frames, end: self.target_frame,
            gain, seed: self.seed.wrapping_add(output.len() as u32),
        });
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) struct Precursor {
    pub start: usize,
    pub end: usize,
    gain: f64,
    seed: u32,
}

impl Precursor {
    pub fn sample(self, frame: usize) -> f64 {
        let phase = (frame - self.start) as f64 / (self.end - self.start - 1) as f64;
        let value = (frame as u32).wrapping_add(self.seed.wrapping_mul(0x9e37_79b9));
        let value = (value ^ (value >> 16)).wrapping_mul(0x7feb_352d);
        let value = (value ^ (value >> 15)).wrapping_mul(0x846c_a68b);
        let noise = f64::from(value ^ (value >> 16)) / f64::from(u32::MAX) * 2.0 - 1.0;
        noise * (4.0 * phase * (1.0 - phase)) * self.gain
    }
}

#[cfg(test)]
mod tests {
    use crate::{dsp::engine::AudioEngine, package::SongPackage};

    #[test]
    fn preparation_precedes_fixed_onset_and_survives_seek_and_chunk_changes() {
        let song = |enabled: bool| SongPackage::compile(&format!(
            "const lead = Oscillator({{ type: \"sine\", attack: 0.01, precursorMs: {} }})\n\
             song.instrument = lead\nsong.endMode = 'gate'\n.25\nC4@.5 .75",
            if enabled { 50 } else { 0 }
        )).unwrap();
        let engine = AudioEngine::new(8_000.0);
        let plain = engine.render(song(false).score());
        let prepared = song(true);
        let complete = engine.render(prepared.score());
        let onset = 1000;
        assert_eq!(&complete[onset..], &plain[onset..]);
        assert!(complete[600..onset].iter().any(|sample| *sample != 0.0));
        assert!(complete[..600].iter().all(|sample| *sample == 0.0));
        let mut cursor = engine.render_cursor(prepared.score());
        for start in [637, onset, 900] {
            cursor.seek(start);
            let mut samples = [0.0; 127];
            cursor.render_into(&mut samples);
            assert_eq!(&samples, &complete[start..start + samples.len()]);
        }
        let disabled = SongPackage::compile(
            "song.beatsPerMinute = 120\npart() 1\ntrack part() {\ntrack.lookaheadSeconds = 0\ntrack.instrument = Oscillator({ precursorMs: 50 })\n.25\nC4@.5 .75\n}",
        ).unwrap();
        assert!(engine.render(disabled.score())[..onset].iter().all(|sample| *sample == 0.0));
    }
}
