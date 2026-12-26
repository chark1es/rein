//! The recording as the speech program reads it: 16 kHz, mono, 16-bit WAV.

use super::LocalSpeechError;

/// Samples a second, which is what the models hear.
pub(super) const SAMPLE_RATE: u32 = 16_000;

/// Samples the voice detector takes at a time.
const DETECTOR_WINDOW: usize = 512;

/// Half a second of silence, added after the recording.
const TAIL_SAMPLES: usize = SAMPLE_RATE as usize / 2;

fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?))
}

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

/// The samples of a 16 kHz mono 16-bit PCM WAV, or `None` for anything else.
fn samples(wav: &[u8]) -> Option<&[u8]> {
    if wav.get(..4)? != b"RIFF" || wav.get(8..12)? != b"WAVE" {
        return None;
    }
    let mut at = 12;
    let mut right_format = false;
    loop {
        let id = wav.get(at..at + 4)?;
        let length = usize::try_from(u32_at(wav, at + 4)?).ok()?;
        let start = at + 8;
        if id == b"fmt " {
            right_format = length >= 16
                && u16_at(wav, start)? == 1
                && u16_at(wav, start + 2)? == 1
                && u32_at(wav, start + 4)? == SAMPLE_RATE
                && u16_at(wav, start + 14)? == 16;
        } else if id == b"data" {
            let end = start.checked_add(length)?.min(wav.len());
            let data = wav.get(start..end)?;
            return right_format.then(|| &data[..data.len() & !1]);
        }
        // Chunks are padded to an even length.
        at = start.checked_add(length)?.checked_add(length & 1)?;
    }
}

/// Checks a recording and rewrites it with a plain header and a silent tail.
///
/// The program hands the detector whole windows and flushes it on the first
/// incomplete one. A recording that ends exactly on a window would never be
/// flushed, and its last words would be lost, so the tail always leaves one
/// incomplete.
pub(super) fn prepare(wav: &[u8]) -> Result<Vec<u8>, LocalSpeechError> {
    let data = samples(wav).ok_or_else(|| {
        LocalSpeechError::InvalidAudio(
            "a local speech model needs a 16 kHz mono WAV recording".into(),
        )
    })?;
    let mut tail = TAIL_SAMPLES;
    if (data.len() / 2 + tail).is_multiple_of(DETECTOR_WINDOW) {
        tail += DETECTOR_WINDOW / 2;
    }
    let length = data.len() + tail * 2;
    let size = u32::try_from(length)
        .ok()
        .and_then(|length| length.checked_add(36))
        .ok_or_else(|| LocalSpeechError::InvalidAudio("the recording is too long".into()))?;
    let mut out = Vec::with_capacity(length + 44);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&size.to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16_u32.to_le_bytes());
    out.extend_from_slice(&1_u16.to_le_bytes());
    out.extend_from_slice(&1_u16.to_le_bytes());
    out.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    out.extend_from_slice(&(SAMPLE_RATE * 2).to_le_bytes());
    out.extend_from_slice(&2_u16.to_le_bytes());
    out.extend_from_slice(&16_u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(size - 36).to_le_bytes());
    out.extend_from_slice(data);
    out.resize(length + 44, 0);
    Ok(out)
}

/// A WAV of `count` samples at `rate`, for tests.
#[cfg(test)]
pub(super) fn sample_wav(rate: u32, count: usize) -> Vec<u8> {
    let length = u32::try_from(count * 2).expect("short");
    let mut wav = Vec::new();
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(length + 36).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16_u32.to_le_bytes());
    wav.extend_from_slice(&[1, 0, 1, 0]);
    wav.extend_from_slice(&rate.to_le_bytes());
    wav.extend_from_slice(&(rate * 2).to_le_bytes());
    wav.extend_from_slice(&[2, 0, 16, 0]);
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&length.to_le_bytes());
    wav.resize(44 + count * 2, 7);
    wav
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_window_is_always_incomplete() {
        for count in [0, 1, 192, 511, 512, 1024, 16_000, 16_064] {
            let out = prepare(&sample_wav(SAMPLE_RATE, count)).expect("a recording");
            let data = samples(&out).expect("still a recording");
            assert_eq!(out.len(), 44 + data.len());
            assert!(data.len() / 2 >= count + TAIL_SAMPLES);
            assert!(!(data.len() / 2).is_multiple_of(DETECTOR_WINDOW), "{count}");
            assert!(data[..count * 2].iter().all(|byte| *byte == 7));
            assert!(data[count * 2..].iter().all(|byte| *byte == 0));
        }
    }

    #[test]
    fn chunks_before_the_samples_are_skipped() {
        let mut wav = sample_wav(SAMPLE_RATE, 4);
        // An odd-sized chunk, with its padding byte.
        drop(wav.splice(36..36, *b"LIST\x03\x00\x00\x00abc\x00"));
        assert_eq!(samples(&wav).map(<[u8]>::len), Some(8));
    }

    #[test]
    fn anything_else_is_refused_without_a_panic() {
        let whole = sample_wav(SAMPLE_RATE, 4);
        assert!(prepare(&sample_wav(48_000, 4)).is_err());
        assert!(prepare(b"\x1aE\xdf\xa3 webm").is_err());
        for length in 0..44 {
            assert!(prepare(&whole[..length]).is_err(), "{length}");
        }
    }
}
