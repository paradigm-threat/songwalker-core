use songwalker_core::dsp::composite::{CompositeChild, CompositeInstrument};
use songwalker_core::dsp::engine::AudioEngine;
use songwalker_core::dsp::sampler::{LoadedZone, SampleBuffer, Sampler};
use songwalker_core::package::SongPackage;

const SAMPLE_RATE: u32 = 16_000;
const SAMPLED_HZ: f64 = 218.6;
const PRESET: &str = "Regression/Recorded Tone";

fn sample(low: u8, high: u8, cents: f64) -> Sampler {
    let data = (0..SAMPLE_RATE * 3)
        .map(|frame| {
            (std::f64::consts::TAU * SAMPLED_HZ * f64::from(frame) / f64::from(SAMPLE_RATE)).sin()
                * 0.18
        })
        .collect();
    Sampler::new(
        vec![LoadedZone {
            key_range_low: low,
            key_range_high: high,
            root_note: 57,
            fine_tune_cents: cents,
            fixed_pitch: false,
            sample_rate: SAMPLE_RATE,
            loop_start: None,
            loop_end: None,
            buffer: SampleBuffer::new(data, SAMPLE_RATE),
        }],
        false,
    )
}

fn render(engine: &AudioEngine, source: &str) -> Vec<f64> {
    let package = SongPackage::compile(source).unwrap();
    engine.render(package.score())
}

fn ref_pitch(midi: i32, tuning: f64) -> f64 {
    tuning * 2.0_f64.powf((f64::from(midi) - 69.0) / 12.0)
}

fn band_level(signal: &[f64], hz: f64) -> f64 {
    let radians_per_frame = std::f64::consts::TAU * hz / f64::from(SAMPLE_RATE);
    let mut in_phase = 0.0;
    let mut quadrature = 0.0;
    for (i, value) in signal.iter().enumerate() {
        let window = 0.5 - 0.5 * (std::f64::consts::TAU * i as f64 / signal.len() as f64).cos();
        let angle = radians_per_frame * i as f64;
        in_phase += value * window * angle.cos();
        quadrature += value * window * angle.sin();
    }
    in_phase.hypot(quadrature)
}

#[test]
fn a_loaded_sampler_gap_is_silent_and_a_missing_preset_still_falls_back() {
    let mut engine = AudioEngine::new(f64::from(SAMPLE_RATE));
    let single_key = sample(57, 57, 0.0);
    engine.register_preset(PRESET.into(), single_key.clone());
    engine.register_composite(
        "Regression/Split".into(),
        CompositeInstrument::new_split(vec![CompositeChild::Sampler(single_key)], Some(vec![])),
    );
    for name in [PRESET, "Regression/Split"] {
        let source = format!(
            "const tone = loadPreset({name:?}); part(); track part() {{ track.instrument = tone; B3@1 1 }}"
        );
        assert!(
            render(&engine, &source).iter().all(|&frame| frame == 0.0),
            "{name}"
        );
    }
    for (name, note) in [(PRESET, "A3"), ("Regression/Absent", "B3")] {
        let source = format!(
            "const tone = loadPreset({name:?}); part(); track part() {{ track.instrument = tone; {note}@1 1 }}"
        );
        assert!(
            render(&engine, &source)
                .iter()
                .any(|frame| frame.abs() > 0.01),
            "{name}"
        );
    }
}

#[test]
fn recorded_and_synthesized_notes_share_the_same_chord_tuning() {
    let mut engine = AudioEngine::new(f64::from(SAMPLE_RATE));
    let cents = 1200.0 * (SAMPLED_HZ / 220.0).log2();
    engine.register_preset(PRESET.into(), sample(0, 127, cents));

    for tuning in [440.0, 432.0] {
        let source = format!(
            r#"
            song.beatsPerMinute = 60;
            song.tuningPitch = {tuning};
            const air = loadPreset({PRESET:?});
            const sine = Oscillator({{type: "sine", gain: 0.25}});
            root();
            upper();
            track root() {{ track.instrument = air; A3*80@3 3 }}
            track upper() {{ track.instrument = sine; [C#4 E4]*80@3 3 }}
        "#
        );
        let frames = render(&engine, &source);
        let stable = &frames[8000..40000];
        for midi in [57, 61, 64] {
            let hz = ref_pitch(midi, tuning);
            let target = band_level(stable, hz);
            assert!(target > 50.0, "{tuning} Hz reference, MIDI {midi}");
            for shifted in [-10.0_f64, 10.0] {
                let offset_hz = hz * 2.0_f64.powf(shifted / 1200.0);
                assert!(
                    band_level(stable, offset_hz) < target * 0.25,
                    "{tuning} Hz reference, MIDI {midi}"
                );
            }
        }
    }
}
