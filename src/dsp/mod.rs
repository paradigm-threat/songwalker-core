//! DSP Engine — Pure Rust audio synthesis and processing.
//!
//! All DSP runs in Rust for deterministic, cross-platform audio output.
//! The same code powers both the WebAudio (via AudioWorklet + WASM) and
//! the CLI renderer (offline WAV export).

mod automation;
mod peak_limiter;
pub(crate) mod track_automation;
pub mod chorus;
pub mod composite;
pub mod compressor;
pub mod delay;
pub mod engine;
pub mod envelope;
pub mod filter;
pub mod mixer;
pub mod oscillator;
mod english;
mod vocal;
pub mod renderer;
pub mod reverb;
pub mod sampler;
pub mod tuner;
pub mod voice;

pub(crate) mod phrase;

mod anticipation;
