//! Serialized voice settings shared by the compiler, packaged scores, and renderer.
use serde::{Deserialize, Serialize};

pub(crate) const MAX_CUE_BYTES: usize = 256;
pub(crate) const MAX_SCORE_TEXT: usize = 128 * 1024;

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VocalPreset {
    #[default]
    Soft,
    Bright,
    Robot,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VocalOverlap {
    #[default]
    Polyphonic,
    Hold,
    Retrigger,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VocalRelease {
    #[default]
    Natural,
    Gate,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VocalSettings {
    pub preset: VocalPreset,
    pub overlap: VocalOverlap,
    pub release: VocalRelease,
    pub gain: f64,
    pub formant_scale: f64,
    pub breath: f64,
}

impl Default for VocalSettings {
    fn default() -> Self {
        Self {
            preset: VocalPreset::Soft,
            overlap: VocalOverlap::Polyphonic,
            release: VocalRelease::Natural,
            gain: 0.7,
            formant_scale: 1.0,
            breath: 1.0,
        }
    }
}

impl VocalSettings {
    pub(crate) fn validate(self) -> Result<(), String> {
        if !(0.0..=1.0).contains(&self.gain)
            || !(0.75..=1.35).contains(&self.formant_scale)
            || !(0.0..=2.0).contains(&self.breath)
        {
            return Err("Voice gain must be 0..1, formantScale 0.75..1.35, and breath 0..2".into());
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VocalCue {
    pub text: String,
    pub pitched: bool,
    pub call: usize,
}

impl VocalCue {
    pub(crate) fn validate(&self) -> Result<(), String> {
        if self.text.len() > MAX_CUE_BYTES || !self.text.chars().any(|c| c.is_ascii_alphanumeric())
        {
            return Err("A voice cue needs English text of up to 256 bytes".into());
        }
        Ok(())
    }
}
