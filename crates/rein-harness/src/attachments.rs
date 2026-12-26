//! Per-harness attachment delivery (ADR-008).
//!
//! Context addressing is daemon-side; what the model actually receives is the
//! harness's business. This module owns that matrix so each adapter can ask
//! "how should this attachment be delivered?" instead of re-deriving media
//! types and prompt lines. The rule that never changes is the path line: every
//! attachment tells the model the absolute path it was materialised at, even
//! when a native block also carries the bytes.
//!
//! Only a PNG, JPEG, GIF or WebP counts as an image here. Anything else
//! (HEIC, AVIF, BMP, TIFF, SVG) goes by path: no provider takes those, and an
//! image a provider refuses stays in the conversation and fails every later
//! turn of the thread. [`native_image`] holds the inlined ones to that rule by
//! their bytes (ADR-253).
//!
//! | Harness | Images | PDFs and other files |
//! | --- | --- | --- |
//! | Claude Code | native `image` block (base64) | path reference |
//! | Codex | native `localImage` path item | path reference |
//! | OpenCode | `file://` part for local servers | path reference |
//! | Antigravity (ACP) | image block when the capability negotiated | path reference |

use std::path::Path;
use std::sync::Mutex;

use image::{DynamicImage, ImageFormat};
use rein_protocol::HarnessKind;

use crate::image_decode::{self, DecodedImage};
use crate::{AttachmentRef, HarnessError};

/// The longest side of an image sent in a message. Anthropic refuses a larger
/// one once a request holds more than 20 images, and Claude Code forwards an
/// image steered into a running turn unchanged, so one phone photo would break
/// every later request of its conversation (t3code #19364).
const MAX_IMAGE_SIDE: u32 = 2_000;

/// The most bytes one image sent in a message may have: 5 MB once base64
/// encoded, the smallest per-image limit of the providers behind Claude Code.
const MAX_IMAGE_BYTES: usize = 5_000_000 / 4 * 3;

/// The most image bytes one message carries; the rest go by path.
const MAX_TOTAL_IMAGE_BYTES: usize = 80 * 1024 * 1024;

/// The JPEG quality of a fitted photo.
const JPEG_QUALITY: u8 = 85;

/// What kind of content an attachment holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AttachmentClass {
    /// An image format every provider reads; a harness may accept it natively.
    Image,
    /// PDF or another document that some harnesses accept natively.
    Document,
    /// Everything else, always delivered by path.
    Other,
}

impl AttachmentClass {
    /// Classifies a media type, falling back to the file extension.
    pub fn of(media_type: &str, path: &Path) -> Self {
        let media_type = if media_type.is_empty() {
            media_type_from_path(path).to_owned()
        } else {
            media_type.to_ascii_lowercase()
        };
        if matches!(
            media_type.as_str(),
            "image/png" | "image/jpeg" | "image/jpg" | "image/gif" | "image/webp"
        ) {
            Self::Image
        } else if media_type == "application/pdf" {
            Self::Document
        } else {
            Self::Other
        }
    }
}

/// How one attachment reaches one harness.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AttachmentDelivery {
    /// Native base64 image content block (Claude Code).
    NativeImageBlock,
    /// Native `localImage` path item (Codex).
    LocalImagePath,
    /// ACP image block, only after the capability was negotiated.
    AcpImageBlock,
    /// `file://` prompt part (OpenCode, local servers only).
    FileUrl,
    /// A line in the prompt naming the absolute path.
    PathReference,
}

/// The delivery strategy for a harness and attachment class.
pub fn strategy(harness: HarnessKind, class: AttachmentClass) -> AttachmentDelivery {
    if class != AttachmentClass::Image {
        // Phase 2 deliberately keeps PDFs and documents on the path fallback;
        // native document blocks land with the per-harness capability work.
        return AttachmentDelivery::PathReference;
    }
    match harness {
        HarnessKind::ClaudeCode => AttachmentDelivery::NativeImageBlock,
        HarnessKind::Codex => AttachmentDelivery::LocalImagePath,
        HarnessKind::Opencode => AttachmentDelivery::FileUrl,
        HarnessKind::Antigravity | HarnessKind::Acp => AttachmentDelivery::AcpImageBlock,
    }
}

/// Resolves the definitive media type for an attachment.
///
/// Adapters that read bytes must not guess differently from the daemon, so the
/// declared type wins and the extension is only a fallback when the blob has
/// no usable type.
pub fn media_type(attachment: &AttachmentRef) -> String {
    if !attachment.media_type.is_empty() {
        return attachment.media_type.clone();
    }
    media_type_from_path(&attachment.path).to_owned()
}

/// An image ready to travel inside a message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativeImage {
    /// The media type of `bytes`, read from them and not from a file name.
    pub media_type: &'static str,
    /// The encoded image.
    pub bytes: Vec<u8>,
}

/// Counts the image bytes of one message against its limit.
#[derive(Debug, Default)]
pub struct ImageBudget {
    used: usize,
}

impl ImageBudget {
    /// [`native_image`], unless the message is full.
    pub fn take(&mut self, attachment: &AttachmentRef) -> Option<NativeImage> {
        let image = native_image(attachment)?;
        let used = self.used.saturating_add(image.bytes.len());
        if used > MAX_TOTAL_IMAGE_BYTES {
            return None;
        }
        self.used = used;
        Some(image)
    }
}

/// The image to put in a message for `attachment`, or `None` when it has to go
/// by path alone: another kind of file, bytes that do not decode, or an image
/// over the decode budget.
///
/// An image within the limits is sent byte for byte. A larger one is fitted
/// for the message only; the attached file and its path line stay the
/// original. Blocking: it decodes, so call it off the async workers.
pub fn native_image(attachment: &AttachmentRef) -> Option<NativeImage> {
    if AttachmentClass::of(&media_type(attachment), &attachment.path) != AttachmentClass::Image {
        return None;
    }
    // One decode at a time, as each may hold hundreds of megabytes.
    static DECODING: Mutex<()> = Mutex::new(());
    let _turn = DECODING
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let image = image_decode::decode(&attachment.path)?;
    let media_type = match image.format {
        ImageFormat::Png => "image/png",
        ImageFormat::Jpeg => "image/jpeg",
        ImageFormat::Gif => "image/gif",
        ImageFormat::WebP => "image/webp",
        _ => return None,
    };
    let length = std::fs::metadata(&attachment.path).ok()?.len();
    if image.pixels.width().max(image.pixels.height()) <= MAX_IMAGE_SIDE
        && length <= MAX_IMAGE_BYTES as u64
    {
        let bytes = std::fs::read(&attachment.path).ok()?;
        return Some(NativeImage { media_type, bytes });
    }
    fit_image(image)
}

/// Shrinks an image to the message limits. A drawing or a screenshot (PNG,
/// GIF, or anything see-through) stays a PNG while that is small enough; the
/// rest becomes a JPEG.
fn fit_image(image: DecodedImage) -> Option<NativeImage> {
    let DecodedImage {
        mut pixels,
        orientation,
        format,
    } = image;
    let side = pixels.width().max(pixels.height());
    if side >= MAX_IMAGE_SIDE * 2 {
        // Averages whole pixels, without the float copy a filter makes of an
        // image this size.
        pixels = pixels.thumbnail(MAX_IMAGE_SIDE, MAX_IMAGE_SIDE);
    } else if side > MAX_IMAGE_SIDE {
        pixels = pixels.resize(
            MAX_IMAGE_SIDE,
            MAX_IMAGE_SIDE,
            image::imageops::FilterType::CatmullRom,
        );
    }
    pixels.apply_orientation(orientation);
    let lossless =
        matches!(format, ImageFormat::Png | ImageFormat::Gif) || pixels.color().has_alpha();
    if lossless && let Some(image) = encode(&pixels, ImageFormat::Png) {
        return Some(image);
    }
    encode(&pixels, ImageFormat::Jpeg)
}

/// Encodes `pixels`, or `None` when the result is over [`MAX_IMAGE_BYTES`].
fn encode(pixels: &DynamicImage, format: ImageFormat) -> Option<NativeImage> {
    let mut bytes = Vec::new();
    let media_type = if format == ImageFormat::Png {
        pixels
            .write_to(&mut std::io::Cursor::new(&mut bytes), format)
            .ok()?;
        "image/png"
    } else {
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, JPEG_QUALITY)
            .encode_image(&pixels.to_rgb8())
            .ok()?;
        "image/jpeg"
    };
    (bytes.len() <= MAX_IMAGE_BYTES).then_some(NativeImage { media_type, bytes })
}

/// Runs a prompt `build` that may decode attachments, off the async workers
/// when there are any.
pub(crate) async fn build_off_thread<T: Send + 'static>(
    harness: HarnessKind,
    attachments: Vec<AttachmentRef>,
    build: impl FnOnce(&[AttachmentRef]) -> Result<T, HarnessError> + Send + 'static,
) -> Result<T, HarnessError> {
    if attachments.is_empty() {
        return build(&attachments);
    }
    tokio::task::spawn_blocking(move || build(&attachments))
        .await
        .unwrap_or_else(|error| {
            Err(HarnessError::Protocol {
                harness,
                message: format!("could not prepare the attachments: {error}"),
            })
        })
}

/// The prompt line that tells the model where the bytes live.
///
/// It is intentionally identical across harnesses: the model can always fall
/// back to reading the file when a native block was not negotiated.
pub fn path_line(attachment: &AttachmentRef) -> String {
    let name = attachment
        .path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| attachment.id.to_string());
    let kind = match AttachmentClass::of(&media_type(attachment), &attachment.path) {
        AttachmentClass::Image => "image",
        AttachmentClass::Document => "document",
        AttachmentClass::Other => "file",
    };
    format!(
        "[Attached {kind} \"{name}\" is saved at: {}]",
        attachment.path.display()
    )
}

/// Reads a text attachment, decoding UTF-8 (with or without a BOM) and
/// UTF-16LE/UTF-16BE with a byte-order mark.
///
/// Returns `None` when the bytes are not valid text in a supported encoding so
/// the caller can keep delivering the file by path instead of inlining it. A
/// UTF-8 BOM is stripped; it is an encoding marker, not content.
pub fn read_text(path: &Path) -> Option<String> {
    decode_text(&std::fs::read(path).ok()?)
}

fn decode_text(bytes: &[u8]) -> Option<String> {
    // UTF-32LE starts with the UTF-16LE BOM bytes followed by two NULs, and
    // would otherwise decode as NUL-filled text. Neither UTF-32 order is
    // inlineable, so the file stays a link.
    if bytes.starts_with(&[0x00, 0x00, 0xFE, 0xFF]) || bytes.starts_with(&[0xFF, 0xFE, 0x00, 0x00])
    {
        return None;
    }
    let text = if let Some(body) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        std::str::from_utf8(body).ok().map(str::to_owned)
    } else if let Some(body) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        decode_utf16(body, u16::from_le_bytes)
    } else if let Some(body) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        decode_utf16(body, u16::from_be_bytes)
    } else {
        std::str::from_utf8(bytes).ok().map(str::to_owned)
    }?;
    // A NUL means the bytes were not the text they appeared to be (for
    // example a binary file that happens to decode). Keep it a link.
    (!text.contains('\0')).then_some(text)
}

fn decode_utf16(bytes: &[u8], decode: fn([u8; 2]) -> u16) -> Option<String> {
    if bytes.len() % 2 != 0 {
        return None;
    }
    let units = bytes
        .chunks_exact(2)
        .map(|pair| decode([pair[0], pair[1]]))
        .collect::<Vec<_>>();
    String::from_utf16(&units).ok()
}

fn media_type_from_path(path: &Path) -> &'static str {
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase);
    match extension.as_deref() {
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("pdf") => "application/pdf",
        Some("txt") => "text/plain",
        Some("csv") => "text/csv",
        Some("json") => "application/json",
        Some("md") => "text/markdown",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use rein_protocol::AttachmentId;

    use super::*;

    fn attachment(path: &str, media_type: &str) -> AttachmentRef {
        AttachmentRef {
            id: AttachmentId::from_content(path.as_bytes()),
            path: PathBuf::from(path),
            media_type: media_type.into(),
        }
    }

    #[test]
    fn images_use_the_native_strategy_for_each_harness() {
        assert_eq!(
            strategy(HarnessKind::ClaudeCode, AttachmentClass::Image),
            AttachmentDelivery::NativeImageBlock
        );
        assert_eq!(
            strategy(HarnessKind::Codex, AttachmentClass::Image),
            AttachmentDelivery::LocalImagePath
        );
        assert_eq!(
            strategy(HarnessKind::Opencode, AttachmentClass::Image),
            AttachmentDelivery::FileUrl
        );
        assert_eq!(
            strategy(HarnessKind::Antigravity, AttachmentClass::Image),
            AttachmentDelivery::AcpImageBlock
        );
    }

    #[test]
    fn documents_and_other_files_always_fall_back_to_a_path() {
        for harness in [
            HarnessKind::ClaudeCode,
            HarnessKind::Codex,
            HarnessKind::Opencode,
            HarnessKind::Antigravity,
        ] {
            assert_eq!(
                strategy(harness, AttachmentClass::Document),
                AttachmentDelivery::PathReference
            );
            assert_eq!(
                strategy(harness, AttachmentClass::Other),
                AttachmentDelivery::PathReference
            );
        }
    }

    #[test]
    fn classes_fall_back_to_the_extension() {
        assert_eq!(
            AttachmentClass::of("", Path::new("/tmp/a.PNG")),
            AttachmentClass::Image
        );
        assert_eq!(
            AttachmentClass::of("", Path::new("/tmp/a.pdf")),
            AttachmentClass::Document
        );
        assert_eq!(
            AttachmentClass::of("", Path::new("/tmp/a.bin")),
            AttachmentClass::Other
        );
    }

    #[test]
    fn a_format_no_provider_reads_goes_by_path() {
        for media_type in [
            "image/heif",
            "image/heic",
            "image/avif",
            "image/bmp",
            "image/tiff",
            "image/svg+xml",
        ] {
            assert_eq!(
                AttachmentClass::of(media_type, Path::new("/tmp/a.png")),
                AttachmentClass::Other,
                "{media_type}"
            );
        }
        assert_eq!(
            AttachmentClass::of("image/jpg", Path::new("/tmp/a")),
            AttachmentClass::Image
        );
    }

    fn encoded(pixels: DynamicImage, format: ImageFormat) -> Vec<u8> {
        let mut bytes = std::io::Cursor::new(Vec::new());
        pixels.write_to(&mut bytes, format).expect("encode");
        bytes.into_inner()
    }

    fn sized(image: &NativeImage) -> (u32, u32) {
        let decoded = image::load_from_memory(&image.bytes).expect("decode");
        (decoded.width(), decoded.height())
    }

    #[test]
    fn an_image_within_the_limits_is_sent_byte_for_byte() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("small.png");
        let bytes = encoded(DynamicImage::new_rgb8(40, 30), ImageFormat::Png);
        std::fs::write(&path, &bytes).expect("write");
        // The type comes from the bytes, whatever the blob claims.
        let image = native_image(&attachment(path.to_str().unwrap(), "image/jpeg"));
        assert_eq!(
            image,
            Some(NativeImage {
                media_type: "image/png",
                bytes
            })
        );
    }

    #[test]
    fn a_large_image_is_fitted_and_its_file_left_alone() {
        let dir = tempfile::tempdir().expect("tempdir");
        for (name, format, media_type, size, fitted) in [
            // A phone screenshot and a phone photo.
            (
                "a.png",
                ImageFormat::Png,
                "image/png",
                (1290, 2796),
                (923, 2000),
            ),
            (
                "b.jpg",
                ImageFormat::Jpeg,
                "image/jpeg",
                (4032, 3024),
                (2000, 1500),
            ),
        ] {
            let path = dir.path().join(name);
            let bytes = encoded(DynamicImage::new_rgb8(size.0, size.1), format);
            std::fs::write(&path, &bytes).expect("write");
            let image =
                native_image(&attachment(path.to_str().unwrap(), media_type)).expect("an image");
            assert_eq!(image.media_type, media_type);
            assert_eq!(sized(&image), fitted);
            assert_eq!(std::fs::read(&path).expect("read"), bytes);
        }
    }

    #[test]
    fn a_fitted_photo_is_turned_upright() {
        let image = fit_image(DecodedImage {
            pixels: DynamicImage::new_rgb8(4000, 3000),
            orientation: image::metadata::Orientation::Rotate90,
            format: ImageFormat::Jpeg,
        })
        .expect("an image");
        assert_eq!(sized(&image), (1500, 2000));
    }

    #[test]
    fn bytes_that_do_not_decode_are_never_inlined() {
        let dir = tempfile::tempdir().expect("tempdir");
        let whole = encoded(DynamicImage::new_rgb8(64, 64), ImageFormat::Png);
        for (name, bytes) in [
            ("empty.png", b"".as_slice()),
            ("header.png", b"\x89PNG".as_slice()),
            ("cut.png", &whole[..whole.len() / 2]),
        ] {
            let path = dir.path().join(name);
            std::fs::write(&path, bytes).expect("write");
            assert_eq!(
                native_image(&attachment(path.to_str().unwrap(), "image/png")),
                None,
                "{name}"
            );
        }
        assert_eq!(native_image(&attachment("/nowhere/a.png", "")), None);
    }

    #[test]
    fn text_attachments_decode_utf8_and_both_utf16_byte_orders() {
        let utf8 = "Aim: 🚀\n".as_bytes();
        assert_eq!(decode_text(utf8).as_deref(), Some("Aim: 🚀\n"));

        let mut utf8_bom = vec![0xEF, 0xBB, 0xBF];
        utf8_bom.extend_from_slice(utf8);
        assert_eq!(decode_text(&utf8_bom).as_deref(), Some("Aim: 🚀\n"));

        let text = "日本語 notes\n";
        let mut utf16_le = vec![0xFF, 0xFE];
        for unit in text.encode_utf16() {
            utf16_le.extend_from_slice(&unit.to_le_bytes());
        }
        assert_eq!(decode_text(&utf16_le).as_deref(), Some(text));

        let mut utf16_be = vec![0xFE, 0xFF];
        for unit in text.encode_utf16() {
            utf16_be.extend_from_slice(&unit.to_be_bytes());
        }
        assert_eq!(decode_text(&utf16_be).as_deref(), Some(text));
    }

    #[test]
    fn binary_attachments_stay_unreadable() {
        assert_eq!(decode_text(&[0xFF, 0x00, 0xFE, 0x01]), None);
        assert_eq!(decode_text(&[0xFF, 0xFE, 0x41]), None);
        assert_eq!(decode_text(&[0x89, b'P', b'N', b'G']), None);
    }

    #[test]
    fn utf32_files_are_links_not_nul_filled_text() {
        // UTF-32LE starts with the UTF-16LE BOM followed by two NULs.
        let mut utf32_le = vec![0xFF, 0xFE, 0x00, 0x00];
        for ch in "notes\n".chars() {
            utf32_le.extend_from_slice(&(ch as u32).to_le_bytes());
        }
        assert_eq!(decode_text(&utf32_le), None);

        let mut utf32_be = vec![0x00, 0x00, 0xFE, 0xFF];
        for ch in "notes\n".chars() {
            utf32_be.extend_from_slice(&(ch as u32).to_be_bytes());
        }
        assert_eq!(decode_text(&utf32_be), None);
    }

    #[test]
    fn decoded_text_with_a_nul_is_not_inlined() {
        // UTF-16LE "A\0" decodes cleanly but is not text worth embedding.
        assert_eq!(decode_text(&[0xFF, 0xFE, 0x41, 0x00, 0x00, 0x00]), None);
        assert_eq!(decode_text(b"a\0b"), None);
    }

    #[test]
    fn read_text_uses_the_file_bytes() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("notes.txt");
        let mut encoded = vec![0xFF, 0xFE];
        for unit in "héllo".encode_utf16() {
            encoded.extend_from_slice(&unit.to_le_bytes());
        }
        std::fs::write(&path, encoded).expect("write");
        assert_eq!(read_text(&path).as_deref(), Some("héllo"));
    }

    #[test]
    fn path_lines_name_the_kind_and_absolute_path() {
        assert_eq!(
            path_line(&attachment("/tmp/shot.png", "image/png")),
            "[Attached image \"shot.png\" is saved at: /tmp/shot.png]"
        );
        assert_eq!(
            path_line(&attachment("/tmp/spec.pdf", "application/pdf")),
            "[Attached document \"spec.pdf\" is saved at: /tmp/spec.pdf]"
        );
        assert_eq!(
            path_line(&attachment("/tmp/notes.csv", "")),
            "[Attached file \"notes.csv\" is saved at: /tmp/notes.csv]"
        );
    }
}
