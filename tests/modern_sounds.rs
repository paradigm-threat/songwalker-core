use std::f64::consts::TAU;

use songwalker_core::{dsp::engine::AudioEngine, package::SongPackage};

const A4: f64 = 432.0;

fn score(properties: &str, song_fx: &str) -> SongPackage {
    SongPackage::compile(&format!(
        "song.timing = \"explicit\"; track.tuningPitch = {A4}; track.beatsPerMinute = 90;
        {song_fx}
        const tone = Oscillator({{ gain: 0.35, attack: 0.005, sustain: 0.9, release: 0.12, {properties} }});
        phrase(); track phrase() {{ track.instrument = tone; A4*85@1.5 2 }}"
    )).unwrap()
}

fn partial_level(samples: &[f64], frequency: f64, rate: f64) -> f64 {
    let (real, imaginary) = samples.iter().enumerate().fold((0.0, 0.0), |(re, im), (index, sample)| {
        let (sin, cos) = (TAU * index as f64 * frequency / rate).sin_cos();
        (re + sample * cos, im + sample * sin)
    });
    real.hypot(imaginary) * 2.0 / samples.len() as f64
}

#[test]
fn additive_respects_partials_tuning_and_output_headroom_at_both_rates() {
    for rate in [44_100.0, 48_000.0] {
        let engine = AudioEngine::new(rate);
        let package = score("type: 'additive', partials: [1, 0, 0.5], brightness: 0.8", "");
        let samples = engine.render(package.score());
        let level = |frequency| partial_level(&samples[(rate / 4.0) as usize..(rate / 2.0) as usize], frequency, rate);
        assert!(samples.iter().all(|x| x.is_finite() && x.abs() <= 0.35));
        assert!(level(A4) > 0.05);
        assert!(level(A4 * 2.0) < level(A4) * 0.01);
        assert!((level(A4 * 3.0) / level(A4) - 0.32).abs() < 0.02);
        assert!(level(440.0) < level(A4) * 0.02);
    }
}

#[test]
fn additive_filters_modulation_and_effect_tails_survive_package_seek() {
    for rate in [44_100.0, 48_000.0] {
        let source = score(
            "type: 'additive', partials: [1, 0.3, 0.2], highpass: 85, lowpass: 950, tremoloRate: 1.2, tremoloDepth: 0.2, vibratoDepth: 28, filterMotion: 0.8",
            "song.chorusMix = 0.1; song.delayMix = 0.2; song.delayBeats = 0.5; song.delayFeedback = 0.33; song.roomMix = 0.1;",
        );
        let decoded = SongPackage::from_bytes(&source.to_bytes().unwrap()).unwrap();
        let engine = AudioEngine::new(rate);
        let mut streamed = engine.render_cursor(source.score());
        let count = streamed.remaining();
        let mut left = vec![0.0; count];
        let mut right = vec![0.0; count];
        for (l, r) in left.chunks_mut(313).zip(right.chunks_mut(313)) {
            assert_eq!(streamed.render_stereo_into(l, r), l.len());
        }
        let mut resumed = engine.render_cursor(decoded.score());
        for seconds in [0.75, 1.08, 1.5, 0.42] {
            let frame = (seconds * rate) as usize;
            while !resumed.seek_step(frame, 4096) {}
            let mut l = [0.0; 193];
            let mut r = [0.0; 193];
            assert_eq!(resumed.render_stereo_into(&mut l, &mut r), 193);
            assert_eq!(&l, &left[frame..frame + l.len()]);
            assert_eq!(&r, &right[frame..frame + r.len()]);
        }
        assert!(left[(rate * 1.2) as usize..].iter().any(|x| x.abs() > 0.0001));
    }
}

#[test]
fn filters_attenuate_harmonics_and_delay_follows_song_tempo() {
    let engine = AudioEngine::new(48_000.0);
    let dry = engine.render(score("type: 'additive', partials: [1, 0, 0.5]", "").score());
    let filtered = engine.render(score("type: 'additive', partials: [1, 0, 0.5], lowpass: 600", "").score());
    let harmonic = |samples: &[f64]| partial_level(&samples[12000..24000], A4 * 3.0, 48_000.0);
    assert!(harmonic(&filtered) < harmonic(&dry) * 0.25);

    let pulse = SongPackage::compile("track.beatsPerMinute = 90; song.delayMix = 1; song.delayBeats = 0.5;
        song.delayFeedback = 0; const short = Oscillator({attack: 0.001, release: 0.005});
        pulse(); track pulse() { track.instrument = short; A4@0.025 2 }").unwrap();
    let output = engine.render(pulse.score());
    assert!(output[..16_000].iter().all(|sample| *sample == 0.0));
    assert!(output[16_000..16_500].iter().any(|sample| sample.abs() > 0.007));
}

#[test]
fn malformed_partial_and_effect_values_are_rejected() {
    for config in [
        "type: 'additive'", "type: 'additive', partials: []", "type: 'additive', partials: [-0.1]",
        "type: 'additive', partials: [1], brightness: 1.01", "type: 'sine', partials: [1]",
        "type: 'sine', lowpass: 0", "type: 'triangle', tremoloDepth: 1.1", "vibratoDepth: 101",
        "filterMotion: 1", "lowpass: 900, filterMotion: 2.1",
    ] {
        assert!(SongPackage::compile(&format!("const instrument = Oscillator({{{config}}});")).is_err(), "{config}");
    }
    assert!(SongPackage::compile("track.beatsPerMinute = 6; song.delayBeats = 2;").is_err());
}

#[test]
fn vibrato_changes_pitch_and_filter_motion_changes_cutoff_without_clipping() {
    let rate = 48_000.0;
    let engine = AudioEngine::new(rate);
    let vibrato = engine.render(score("type: 'sine', tremoloRate: 1.0, vibratoDepth: 80", "").score());
    let crossings = |start, end| {
        vibrato[start..end].windows(2).filter(|pair| pair[0] <= 0.0 && pair[1] > 0.0).count()
    };
    assert!(crossings(9_600, 14_400) > crossings(33_600, 38_400) + 1);

    let sweep = engine.render(score(
        "type: 'additive', partials: [0, 0, 1], lowpass: 800, tremoloRate: 1.0, filterMotion: 1.5",
        "",
    ).score());
    let open = partial_level(&sweep[9_600..14_400], A4 * 3.0, rate);
    let closed = partial_level(&sweep[33_600..38_400], A4 * 3.0, rate);
    assert!(open > closed * 3.0);
    assert!(vibrato.iter().chain(&sweep).all(|sample| sample.is_finite() && sample.abs() <= 0.35));
}
