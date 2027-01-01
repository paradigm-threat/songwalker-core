//! Voice — A single note instance combining oscillator + envelope.

use std::sync::Arc;

use crate::compiler::InstrumentConfig;

use super::envelope::Envelope;
use super::filter::{BiquadFilter, FilterType};
use super::oscillator::{Oscillator, Waveform};

/// A single voice: one oscillator shaped by an ADSR envelope.
#[derive(Debug, Clone)]
pub struct Voice {
    pub oscillator: Oscillator,
    unison: Option<Box<[Oscillator; 2]>>,
    pub envelope: Envelope,
    /// Velocity gain [0, 1].
    pub velocity: f64,
    gain: f64,
    rack_gain: Option<(f64, f64)>,
    rack_node: Option<Arc<str>>,
    filters: Vec<BiquadFilter>,
    modulation: Option<Modulation>,
    pitch_envelope: Option<(Envelope, f64)>,
    glide: Option<(f64, f64, usize)>,
    /// Sample offset when this voice should be released (gate off).
    pub release_sample: usize,
    /// Whether this voice has been released and envelope is done.
    finished: bool,
}

#[derive(Debug, Clone)]
struct Modulation {
    lfo: Option<Oscillator>,
    tremolo_depth: f64,
    vibrato_depth: f64,
    filter: Option<FilterModulation>,
}

#[derive(Debug, Clone)]
struct FilterModulation {
    cutoff: f64,
    depth: f64,
    max_cutoff: f64,
    wheel_depth: f64,
    wheel_target: f64,
    wheel_octaves: f64,
    wheel_smoothing: f64,
    until_update: u8,
}

/// Parse a waveform string to a Waveform enum value.
fn parse_waveform(s: &str) -> Waveform {
    match s {
        "sine" => Waveform::Sine,
        "square" => Waveform::Square,
        "sawtooth" | "saw" => Waveform::Sawtooth,
        "triangle" => Waveform::Triangle,
        "additive" => Waveform::Additive,
        _ => Waveform::Triangle,
    }
}

impl Voice {
    pub fn new(sample_rate: f64) -> Self {
        Voice {
            oscillator: Oscillator::new(Waveform::Triangle, sample_rate),
            unison: None,
            envelope: Envelope::new(sample_rate),
            velocity: 1.0,
            gain: 1.0,
            rack_gain: None,
            rack_node: None,
            filters: Vec::new(),
            modulation: None,
            pitch_envelope: None,
            glide: None,
            release_sample: usize::MAX,
            finished: false,
        }
    }

    /// Create a voice configured from an InstrumentConfig.
    pub fn with_config(sample_rate: f64, config: &InstrumentConfig) -> Self {
        let waveform = parse_waveform(&config.waveform);
        let mut osc = Oscillator::new(waveform, sample_rate);
        if waveform == Waveform::Additive {
            osc.set_partials(config.partials.as_deref().unwrap_or_default(), config.brightness.unwrap_or(1.0));
        }
        if let Some(detune) = config.detune {
            osc.detune = detune;
        }

        let mut env = Envelope::new(sample_rate);
        if let Some(a) = config.attack {
            env.attack = a;
        }
        if let Some(d) = config.decay {
            env.decay = d;
        }
        if let Some(s) = config.sustain {
            env.sustain = s;
        }
        if let Some(r) = config.release {
            env.release = r;
        }

        let filters = [(FilterType::Highpass, config.highpass), (FilterType::Lowpass, config.lowpass)]
            .into_iter()
            .filter_map(|(kind, cutoff)| {
                let mut filter = BiquadFilter::new(kind, sample_rate);
                filter.set_frequency(cutoff?.min(sample_rate * 0.45));
                Some(filter)
            })
            .collect();
        let tremolo_depth = config.tremolo_depth.unwrap_or(0.0).clamp(0.0, 1.0);
        let vibrato_depth = config.vibrato_depth.unwrap_or(0.0).clamp(0.0, 100.0);
        let filter_depth = config.filter_motion.unwrap_or(0.0).clamp(0.0, 2.0);
        let wheel_depth = if config.cutoff.is_some() { 0.0 } else { config.wheel_cutoff_amount() / 24.0 };
        let filter = config.lowpass.filter(|_| filter_depth > 0.0 || wheel_depth > 0.0).map(|cutoff| FilterModulation {
            cutoff,
            depth: filter_depth,
            max_cutoff: sample_rate * 0.45,
            wheel_depth,
            wheel_target: 0.0,
            wheel_octaves: 0.0,
            wheel_smoothing: 1.0 - (-32.0 / (0.008 * sample_rate)).exp(),
            until_update: 0,
        });
        let lfo = (tremolo_depth > 0.0 || vibrato_depth > 0.0 || filter_depth > 0.0).then(|| {
            let mut oscillator = Oscillator::new(Waveform::Sine, sample_rate);
            oscillator.frequency = config.tremolo_rate.unwrap_or(1.0);
            oscillator
        });
        let modulation = (lfo.is_some() || filter.is_some())
            .then_some(Modulation { lfo, tremolo_depth, vibrato_depth, filter });

        let unison = config.unison_detune.filter(|spread| *spread > 0.0).map(|spread| {
            Box::new([-spread, spread].map(|offset| {
                let mut oscillator = osc.clone();
                oscillator.detune += offset;
                oscillator
            }))
        });

        Voice {
            oscillator: osc,
            unison,
            envelope: env,
            velocity: 1.0,
            gain: config.mixer.unwrap_or(1.0).clamp(0.0, 1.0),
            rack_gain: None,
            rack_node: None,
            filters,
            modulation,
            pitch_envelope: config.pitch_envelope.filter(|env| env.depth != 0.0)
                .map(|env| Envelope::from_modulation(sample_rate, env)),
            glide: None,
            release_sample: usize::MAX,
            finished: false,
        }
    }

    /// Start playing a note.
    pub fn note_on(&mut self, frequency: f64, velocity: f64) {
        self.oscillator.frequency = frequency;
        self.glide = None;
        self.oscillator.reset();
        if let Some(oscillators) = &mut self.unison {
            for oscillator in oscillators.iter_mut() {
                oscillator.reset();
            }
        }
        for filter in &mut self.filters {
            filter.reset();
        }
        if let Some(modulation) = &mut self.modulation {
            if let Some(lfo) = &mut modulation.lfo { lfo.reset(); }
            if let Some(filter) = &mut modulation.filter {
                filter.until_update = 0;
            }
        }
        self.velocity = velocity;
        self.finished = false;
        self.envelope.gate_on();
        if let Some((envelope, _)) = &mut self.pitch_envelope {
            envelope.restart();
        }
    }

    pub(crate) fn address_rack_node(&mut self, node: Arc<str>) {
        self.rack_node = Some(node);
    }

    pub(crate) fn set_rack_parameter(&mut self, node: &str, parameter: &str, value: f64) {
        if self.rack_node.as_deref() != Some(node) {
            return;
        }
        match parameter {
            "mixer" if (0.0..=1.0).contains(&value) => {
                let smoothing = 1.0 - (-1.0 / (0.005 * self.oscillator.sample_rate())).exp();
                self.rack_gain = Some((value, smoothing));
            }
            "lowpass" if (20.0..=20_000.0).contains(&value) => {
                let cutoff = value.min(self.oscillator.sample_rate() * 0.45);
                if let Some(filter) = self.modulation.as_mut().and_then(|value| value.filter.as_mut()) {
                    filter.cutoff = cutoff;
                    filter.until_update = 0;
                } else if let Some(filter) = self.filters.iter_mut()
                    .find(|filter| filter.filter_type == FilterType::Lowpass)
                {
                    filter.set_frequency(cutoff);
                }
            }
            _ => {}
        }
    }

    pub(crate) fn set_mod_wheel(&mut self, amount: f64) {
        if let Some(filter) = self.modulation.as_mut().and_then(|modulation| modulation.filter.as_mut()) {
            filter.wheel_target = amount * filter.wheel_depth;
        }
    }

    /// Change pitch in equal steps in log-frequency, preserving phase and envelope.
    pub(crate) fn slide_to(&mut self, frequency: f64, frames: usize) {
        let ratio = (frequency / self.oscillator.frequency).powf(1.0 / frames.max(1) as f64);
        self.glide = Some((frequency, ratio, frames.max(1)));
    }

    /// Release the note.
    pub fn note_off(&mut self) {
        self.envelope.gate_off();
        if let Some((envelope, _)) = &mut self.pitch_envelope {
            envelope.gate_off();
        }
    }

    /// Generate the next sample.
    pub fn next_sample(&mut self) -> f64 {
        self.next_sample_bent(0.0)
    }

    pub(crate) fn next_sample_bent(&mut self, cents: f64) -> f64 {
        if self.finished {
            return 0.0;
        }

        if let Some((target, ratio, remaining)) = self.glide {
            if remaining == 1 {
                self.oscillator.frequency = target;
                self.glide = None;
            } else {
                self.oscillator.frequency *= ratio;
                self.glide = Some((target, ratio, remaining - 1));
            }
        }
        let cents = cents + self.pitch_envelope.as_mut()
            .map_or(0.0, |(envelope, depth)| envelope.next_sample() * *depth);
        let (cents, level) = if let Some(modulation) = &mut self.modulation {
            let phase = modulation.lfo.as_mut().map_or(0.0, Oscillator::next_sample);
            if let (Some(sweep), Some(lowpass)) = (&mut modulation.filter, self.filters.last_mut()) {
                // The low-pass is last in the chain. Rate-limit coefficient updates
                // and keep the update phase in the voice's seek/checkpoint state.
                if sweep.until_update == 0 {
                    sweep.wheel_octaves += (sweep.wheel_target - sweep.wheel_octaves) * sweep.wheel_smoothing;
                    let cutoff = (sweep.cutoff * (phase * sweep.depth + sweep.wheel_octaves).exp2())
                        .clamp(20.0, sweep.max_cutoff.max(20.0));
                    lowpass.set_frequency(cutoff);
                    sweep.until_update = 31;
                } else {
                    sweep.until_update -= 1;
                }
            }
            (cents + phase * modulation.vibrato_depth, 1.0 - modulation.tremolo_depth * (1.0 - phase) * 0.5)
        } else {
            (cents, 1.0)
        };
        let mut osc = if cents == 0.0 { self.oscillator.next_sample() } else {
            self.oscillator.next_sample_with_vibrato(cents)
        };
        if let Some(oscillators) = &mut self.unison {
            // Keep most of the signal on the tuned centre oscillator.
            osc *= 0.66;
            for oscillator in oscillators.iter_mut() {
                oscillator.frequency = self.oscillator.frequency;
                osc += 0.17 * oscillator.next_sample_with_vibrato(cents);
            }
        }
        let env = self.envelope.next_sample();

        if self.envelope.is_finished() {
            self.finished = true;
        }

        let filtered = self.filters.iter_mut().fold(osc, |value, filter| filter.process(value));
        if let Some((target, smoothing)) = self.rack_gain {
            self.gain += (target - self.gain) * smoothing;
            if (target - self.gain).abs() < 1e-6 {
                self.gain = target;
                self.rack_gain = None;
            }
        }
        filtered * level * env * self.velocity * self.gain
    }

    /// Is this voice done (envelope finished)?
    pub fn is_finished(&self) -> bool {
        self.finished
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pitch_drop_reaches_the_played_note_and_restarts_consistently() {
        let song = r#"
            const kick = Oscillator({
                type: "sine", attack: 0, decay: 0, sustain: 1,
                pitchEnvelope: { attack: 0, decay: 0.1, sustain: 0, release: 0.02, depth: 2400 }
            });
            hit();
            track hit() {
                track.instrument = kick;
                A1@1 1
            }
        "#;
        let package = crate::package::SongPackage::compile(song).unwrap();
        assert!(crate::package::SongPackage::compile(&song.replace("2400", "4900")).is_err());
        let instrument = package.score().events.iter().find_map(|event| match &event.kind {
            crate::compiler::EventKind::Note { instrument, .. } => Some(instrument),
            _ => None,
        }).unwrap();
        let mut voice = Voice::with_config(8_000.0, instrument);
        voice.note_on(50.0, 1.0);
        let onset: Vec<_> = (0..160).map(|_| voice.next_sample()).collect();
        for _ in 0..800 { voice.next_sample(); }
        let body: Vec<_> = (0..800).map(|_| voice.next_sample()).collect();
        let crossings = |samples: &[f64]| samples.windows(2).filter(|w| w[0] <= 0.0 && w[1] > 0.0).count();
        assert!(crossings(&onset) >= 3, "The attack should start well above 50 Hz");
        assert_eq!(crossings(&body), 5, "The body should settle at the played note");
        voice.note_on(50.0, 1.0);
        assert_eq!(onset, (0..160).map(|_| voice.next_sample()).collect::<Vec<_>>());
    }

    #[test]
    fn voice_produces_sound() {
        let mut v = Voice::new(44100.0);
        v.note_on(440.0, 0.8);

        let mut has_nonzero = false;
        for _ in 0..4410 {
            let s = v.next_sample();
            if s.abs() > 0.001 {
                has_nonzero = true;
            }
        }
        assert!(has_nonzero, "Voice should produce non-zero output");
    }

    #[test]
    fn voice_silent_after_release() {
        let mut v = Voice::new(44100.0);
        v.envelope.attack = 0.001;
        v.envelope.decay = 0.001;
        v.envelope.sustain = 0.5;
        v.envelope.release = 0.01;

        v.note_on(440.0, 1.0);

        // Let it play for a bit
        for _ in 0..500 {
            v.next_sample();
        }

        v.note_off();

        // Run through release
        for _ in 0..2000 {
            v.next_sample();
        }

        assert!(v.is_finished(), "Voice should be finished after release");
        let s = v.next_sample();
        assert!(s.abs() < 0.001, "Voice should be silent, got {s}");
    }

    #[test]
    fn voice_output_range() {
        let mut v = Voice::new(44100.0);
        v.note_on(880.0, 1.0);

        for _ in 0..44100 {
            let s = v.next_sample();
            assert!(
                s.abs() <= 1.01,
                "Voice output should be within [-1, 1], got {s}"
            );
        }
    }
}
