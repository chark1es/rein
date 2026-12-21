//! Compression of bulk application frames before they are sealed (ADR-211).
//!
//! A thread page, the thread list and a replayed event are JSON full of
//! repeated keys and ids, and over the relay or a cellular link they used to
//! go out at full size. The daemon may now deflate such a frame before the
//! session layer fragments and seals it; the receiving session layer inflates
//! it again before the application sees it. Compression happens *inside* the
//! Noise channel, so the relay still sees only ciphertext.
//!
//! Only frames the application marks as bulk are ever compressed, each on its
//! own (no dictionary shared between frames), and only for a peer whose
//! engine said it inflates when its path attached; an engine that does not
//! never receives a compressed record (see `server`). Compress-then-encrypt lets the compressed
//! length depend on how much of a frame repeats, which is the CRIME/BREACH
//! class of leak; see the threat-model note in `docs/transport.md` for why
//! limiting compression to server-generated bulk frames keeps that
//! impractical.

use crate::DEFAULT_MAX_FRAME_BYTES;
#[cfg(feature = "native")]
use crate::session::AppFrame;

/// Frames shorter than this are never compressed: the saving is a few
/// 256-byte padding buckets at most and costs the receiver a decode.
pub const COMPRESS_MIN_BYTES: usize = 8 * 1024;

/// Deflate level. Level 1 keeps a 256 KiB page at a few milliseconds of
/// daemon CPU and still shrinks transcript JSON several times over.
#[cfg(feature = "native")]
const LEVEL: u8 = 1;

/// Compresses `frame` when it is worth it: at least [`COMPRESS_MIN_BYTES`],
/// within the frame limit (so the receiver's inflate bound holds), and at
/// least an eighth smaller once compressed. Anything else is returned as it
/// came. The result has [`AppFrame::compressed`] set when it was compressed.
#[cfg(feature = "native")]
pub fn deflate_frame(frame: AppFrame) -> AppFrame {
    let len = frame.payload.len();
    if frame.compressed || !(COMPRESS_MIN_BYTES..=DEFAULT_MAX_FRAME_BYTES).contains(&len) {
        return frame;
    }
    let packed = miniz_oxide::deflate::compress_to_vec(&frame.payload, LEVEL);
    if packed.len() > len - len / 8 {
        return frame;
    }
    AppFrame {
        binary: frame.binary,
        compressed: true,
        payload: packed,
    }
}

/// Inflates one reassembled compressed frame, refusing anything that would
/// grow past the application frame limit (a peer cannot make the receiver
/// allocate more than an uncompressed frame could).
pub(crate) fn inflate(payload: &[u8]) -> Option<Vec<u8>> {
    miniz_oxide::inflate::decompress_to_vec_with_limit(payload, DEFAULT_MAX_FRAME_BYTES).ok()
}

#[cfg(all(test, feature = "native"))]
mod tests {
    use super::*;

    fn bulk_json(len: usize) -> Vec<u8> {
        let mut out = String::from("[");
        let mut index = 0u64;
        while out.len() < len {
            out.push_str(&format!(
                r#"{{"seq":{index},"event":{{"type":"message_delta","thread_id":"thr_0123456789","text":"line {index} of the reply"}}}},"#
            ));
            index += 1;
        }
        out.push(']');
        out.into_bytes()
    }

    #[test]
    fn a_bulk_frame_round_trips_smaller() {
        let original = AppFrame::text(String::from_utf8(bulk_json(64 * 1024)).unwrap());
        let packed = deflate_frame(original.clone());
        assert!(packed.compressed);
        assert!(
            packed.payload.len() * 4 < original.payload.len(),
            "{}",
            packed.payload.len()
        );
        assert_eq!(inflate(&packed.payload).unwrap(), original.payload);
    }

    #[test]
    fn small_incompressible_and_oversized_frames_are_left_alone() {
        let small = AppFrame::text("x".repeat(COMPRESS_MIN_BYTES - 1));
        assert_eq!(deflate_frame(small.clone()), small);

        // Bytes that do not repeat do not shrink by an eighth.
        let mut noise = vec![0u8; 32 * 1024];
        getrandom::fill(&mut noise).unwrap();
        let random = AppFrame::binary(noise);
        assert_eq!(deflate_frame(random.clone()), random);

        let huge = AppFrame::text("y".repeat(DEFAULT_MAX_FRAME_BYTES + 1));
        assert!(!deflate_frame(huge).compressed);
    }

    #[test]
    fn inflating_refuses_a_bomb_past_the_frame_limit() {
        let bomb =
            miniz_oxide::deflate::compress_to_vec(&vec![0u8; DEFAULT_MAX_FRAME_BYTES + 1], 6);
        assert!(bomb.len() < 4096);
        assert!(inflate(&bomb).is_none());
        assert!(inflate(b"not deflate at all").is_none());
    }
}
