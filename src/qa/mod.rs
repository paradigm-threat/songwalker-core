//! Score and signal quality checks shared by native clients and the editor.
mod audio;
mod score;
pub use audio::{AudioScanner, Encoding, analyze_wav};
pub use ebur128::Channel as LoudnessChannel;
pub use score::analyze_score;

use serde::{Deserialize, Serialize};

pub const VERSION: u32 = 1;
pub(crate) const MAX_FINDINGS: usize = 500;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    HarmonyRule,
    TuningMismatch,
    AudibleClash,
    CloseScorePitches,
    Clipping,
    TruePeakOver,
    Dropout,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    Warning,
    ListenHere,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Finding {
    pub kind: Kind,
    pub level: Level,
    pub start_seconds: f64,
    pub end_seconds: f64,
    pub channel: Option<usize>,
    pub note: Option<ScoreNote>,
    pub detail: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct ScoreNote {
    pub beat: f64,
    pub pitch: String,
    pub track: Option<String>,
    pub source_start: usize,
    pub source_end: usize,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct HarmonyRule {
    pub start_beat: f64,
    pub end_beat: f64,
    /// Allowed pitch classes. C = 0, C-sharp = 1, …, B = 11.
    pub pitch_classes: Vec<u8>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct Coverage {
    pub analyzed_seconds: f64,
    pub spectrum_windows: u64,
    pub inconclusive_windows: u64,
    pub pitch_comparisons: u64,
    pub truncated: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Report {
    pub version: u32,
    pub findings: Vec<Finding>,
    pub coverage: Coverage,
    pub sample_peak_dbfs: Option<f64>,
    pub true_peak_dbtp: Option<f64>,
    pub integrated_lufs: Option<f64>,
    pub score_notes: Option<usize>,
    pub harmony_rules: Option<usize>,
}

impl Default for Report {
    fn default() -> Self {
        Self {
            version: VERSION,
            findings: Vec::new(),
            coverage: Coverage::default(),
            sample_peak_dbfs: None,
            true_peak_dbtp: None,
            integrated_lufs: None,
            score_notes: None,
            harmony_rules: None,
        }
    }
}

impl Report {
    pub(crate) fn record(&mut self, finding: Finding) {
        if self.findings.len() < MAX_FINDINGS {
            self.findings.push(finding);
        } else {
            self.coverage.truncated = true;
            if finding.level == Level::Warning
                && let Some(index) = self
                    .findings
                    .iter()
                    .rposition(|existing| existing.level == Level::ListenHere)
            {
                self.findings[index] = finding;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::f32::consts::TAU;

    use crate::{compiler::compile_strict, parse};

    use super::*;

    const RATE: u32 = 48_000;

    fn sine(frame: usize, hz: f32) -> f32 {
        (frame as f32 * TAU * hz / RATE as f32).sin()
    }

    fn measure<F: Fn(usize) -> f32>(
        signal: F,
        score: Option<&crate::compiler::EventList>,
    ) -> Report {
        let mut scanner = AudioScanner::new(RATE, 1, Encoding::Pcm, score).unwrap();
        let samples = (0..RATE as usize * 2).map(signal).collect::<Vec<_>>();
        for packet in samples.chunks(913) {
            scanner.add(packet).unwrap();
        }
        scanner.finish().unwrap()
    }

    #[test]
    fn clipping_and_true_peak_have_independent_evidence() {
        let report = measure(|n| (1.5 * sine(n, 440.0)).clamp(-1.0, 1.0), None);
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.kind == Kind::Clipping && f.channel == Some(1))
        );
        assert!(report.integrated_lufs.unwrap().is_finite());
        let report = measure(|n| [0.89, 0.89, -0.89, -0.89][n % 4], None);
        assert!(report.true_peak_dbtp.unwrap() > 0.0);
        assert!(report.findings.iter().any(|f| f.kind == Kind::TruePeakOver));
        assert!(!report.findings.iter().any(|f| f.kind == Kind::Clipping));
    }

    #[test]
    fn dissonance_is_a_review_marker_and_harmonics_are_not() {
        let clash = measure(|n| 0.18 * sine(n, 440.0) + 0.18 * sine(n, 466.16), None);
        assert!(
            clash
                .findings
                .iter()
                .any(|f| f.kind == Kind::AudibleClash && f.level == Level::ListenHere)
        );
        assert!(clash.findings.iter().all(|f| f.level != Level::Warning));
        let consonance = measure(|n| 0.18 * sine(n, 440.0) + 0.18 * sine(n, 660.0), None);
        assert!(
            !consonance
                .findings
                .iter()
                .any(|f| f.kind == Kind::AudibleClash)
        );
        let dense = measure(
            |n| {
                [220.0, 330.0, 440.0, 466.16, 587.3, 784.0, 913.0, 1400.0]
                    .into_iter()
                    .map(|hz| 0.03 * sine(n, hz))
                    .sum()
            },
            None,
        );
        assert!(dense.findings.is_empty());
        assert!(dense.coverage.inconclusive_windows > 0);
    }

    #[test]
    fn notation_marks_close_pitches_as_optional_review() {
        let source = "song.instrument = Oscillator({type:'sine'}); A4@2 A#4@2 2";
        let score = compile_strict(&parse(source).unwrap()).unwrap();
        let report = analyze_score(&score, &[]).unwrap();
        assert_eq!(report.findings.len(), 1);
        let finding = &report.findings[0];
        assert_eq!(finding.kind, Kind::CloseScorePitches);
        assert_eq!(finding.level, Level::ListenHere);
        assert!(
            finding
                .note
                .as_ref()
                .is_some_and(|note| note.pitch == "A#4")
        );
        assert!(finding.detail.contains("A4"));
    }

    #[test]
    fn tuning_mismatch_uses_executed_track_tuning_and_source_timing() {
        let source = "const pad = Oscillator({type:'sine'});\nsong.beatsPerMinute = 90;\n1\nvoice() 6;\ntrack voice() { track.instrument = pad; track.tuningPitch = 432; A4@4 4 }";
        let score = compile_strict(&parse(source).unwrap()).unwrap();
        let reference = measure(
            |n| {
                if n < 32_000 {
                    0.0
                } else {
                    sine(n, 432.0) * 0.2
                }
            },
            Some(&score),
        );
        assert!(reference.coverage.pitch_comparisons > 0);
        assert!(
            !reference
                .findings
                .iter()
                .any(|f| f.kind == Kind::TuningMismatch)
        );
        let wrong = measure(
            |n| {
                if n < 32_000 {
                    0.0
                } else {
                    sine(n, 440.0) * 0.2
                }
            },
            Some(&score),
        );
        let mismatch = wrong
            .findings
            .iter()
            .find(|f| f.kind == Kind::TuningMismatch)
            .unwrap();
        assert!(mismatch.start_seconds >= 2.0 / 3.0);
        let note = mismatch.note.as_ref().unwrap();
        assert_eq!(note.track.as_deref(), Some("voice"));
        assert!(source[note.source_start..note.source_end].contains("A4"));
        let notation = analyze_score(
            &score,
            &[HarmonyRule {
                start_beat: 0.0,
                end_beat: 5.0,
                pitch_classes: vec![0],
            }],
        )
        .unwrap();
        assert_eq!(notation.findings.len(), 1);
        assert_eq!(notation.findings[0].kind, Kind::HarmonyRule);
        assert!((notation.findings[0].start_seconds - 2.0 / 3.0).abs() < 0.001);
    }

    #[test]
    fn sustained_pitch_bend_changes_expected_pitch() {
        use crate::compiler::{Event, EventKind, TrackCurve, TrackParameter};

        let mut score =
            compile_strict(&parse("song.instrument = Oscillator({type:'sine'}); A4@4 4").unwrap())
                .unwrap();
        let note = score
            .events
            .iter_mut()
            .find_map(|event| match &mut event.kind {
                EventKind::Note { state, .. } => state.as_mut(),
                _ => None,
            })
            .unwrap();
        note.automation_route = Some(0);
        score.events.insert(
            0,
            Event {
                time: 0.0,
                kind: EventKind::TrackAutomation {
                    id: 0,
                    curves: vec![TrackCurve {
                        parameter: TrackParameter::PitchBend,
                        points: vec![[0.0, 1.0]],
                    }],
                },
                track_name: None,
            },
        );
        let bent = measure(|n| sine(n, 466.16) * 0.2, Some(&score));
        assert!(bent.coverage.pitch_comparisons > 0);
        assert!(!bent.findings.iter().any(|f| f.kind == Kind::TuningMismatch));
    }

    #[test]
    fn candidate_dropout_requires_audio_on_both_sides() {
        let range = 24_000..36_000;
        let report = measure(|n| if range.contains(&n) { 0.0 } else { 0.2 }, None);
        assert!(
            report.findings.iter().any(|f| f.kind == Kind::Dropout
                && f.start_seconds == 0.5
                && f.end_seconds == 0.75)
        );
        let tail = measure(|n| if n < range.start { 0.2 } else { 0.0 }, None);
        assert!(!tail.findings.iter().any(|f| f.kind == Kind::Dropout));
    }
}
