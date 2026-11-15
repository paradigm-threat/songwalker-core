//! WAV file decoding for prerendered audio instruments.
//!
//! Decodes WAV bytes to a SampleBuffer for use with the Sampler.

#[cfg(feature = "wav")]
use hound::WavReader;

use super::sampler::{LoadedZone, SampleBuffer};

/// Decode WAV bytes to a mono f64 SampleBuffer.
/// Supports 8/16/24/32-bit PCM and float.
#[cfg(feature = "wav")]
pub fn decode_wav(bytes: &[u8]) -> Result<SampleBuffer, String> {
    let mut reader = WavReader::new(std::io::Cursor::new(bytes))
        .map_err(|e| format!("WAV parse error: {e}"))?;
    let spec = reader.spec();
    let sample_rate = spec.sample_rate;

    let samples: Vec<f64> = match spec.sample_format {
        hound::SampleFormat::Int => {
            let max_val = (1i32 << (spec.bits_per_sample - 1)) as f64;
            reader
                .samples::<i32>()
                .map(|s| s.map(|v| v as f64 / max_val).unwrap_or(0.0))
                .collect()
        }
        hound::SampleFormat::Float => reader
            .samples::<f32>()
            .map(|s| s.map(|v| v as f64).unwrap_or(0.0))
            .collect(),
    };

    // Convert stereo to mono by averaging channels
    let mono: Vec<f64> = if spec.channels == 2 {
        samples
            .chunks(2)
            .map(|c| if c.len() == 2 { (c[0] + c[1]) / 2.0 } else { c[0] })
            .collect()
    } else {
        samples
    };

    Ok(SampleBuffer::new(mono, sample_rate))
}

/// Build a single-zone LoadedZone from a decoded WAV for use as an instrument.
#[cfg(feature = "wav")]
pub fn wav_to_zone(buffer: SampleBuffer, root_note: u8) -> LoadedZone {
    LoadedZone {
        key_range_low: 0,
        key_range_high: 127,
        root_note,
        fine_tune_cents: 0.0,
        sample_rate: buffer.sample_rate,
        loop_start: None,
        loop_end: None,
        buffer,
    }
}

#[cfg(not(feature = "wav"))]
pub fn decode_wav(_bytes: &[u8]) -> Result<SampleBuffer, String> {
    Err("WAV support disabled. Enable the 'wav' feature.".to_string())
}

#[cfg(not(feature = "wav"))]
pub fn wav_to_zone(_buffer: SampleBuffer, _root_note: u8) -> LoadedZone {
    unreachable!("wav_to_zone requires wav feature")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "wav")]
    #[test]
    fn decode_simple_wav() {
        // Minimal 16-bit mono WAV: 1 second of silence at 44100 Hz
        let mut wav = vec![
            b'R', b'I', b'F', b'F',
            0x24, 0x08, 0x00, 0x00, // size
            b'W', b'A', b'V', b'E',
            b'f', b'm', b't', b' ',
            16, 0, 0, 0, // fmt chunk size
            1, 0, // PCM
            1, 0, // mono
            0x44, 0xac, 0x00, 0x00, // 44100
            0x88, 0x58, 0x01, 0x00, // byte rate
            2, 0, // block align
            16, 0, // bits
            b'd', b'a', b't', b'a',
            0x00, 0x08, 0x00, 0x00, // 2048 bytes
        ];
        wav.extend(std::iter::repeat(0u8).take(2048));
        let buf = decode_wav(&wav).unwrap();
        assert_eq!(buf.sample_rate, 44100);
        assert_eq!(buf.len(), 1024);
    }
}
