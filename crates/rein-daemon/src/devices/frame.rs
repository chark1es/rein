//! Turning a device's screenshot into a still worth sending (ADR-153).
//!
//! Android's `screencap` without `-p` writes the raw framebuffer, which the
//! phone produces far faster than a PNG; the daemon reads it here. iOS
//! Simulators give an image file. Either way the still is scaled to at most
//! [`DEVICE_FRAME_MAX_SIDE`] and encoded as a JPEG under
//! [`DEVICE_FRAME_MAX_BYTES`].

use image::codecs::jpeg::JpegEncoder;
use image::{DynamicImage, RgbImage, RgbaImage};
use rein_protocol::{DEVICE_FRAME_MAX_BYTES, DEVICE_FRAME_MAX_SIDE};

/// A JPEG still and the screen it came from.
#[derive(Clone, Debug)]
pub struct Still {
    /// The JPEG.
    pub jpeg: Vec<u8>,
    /// The JPEG's own size.
    pub width: u32,
    /// The JPEG's own size.
    pub height: u32,
    /// The screen's size in device pixels, which input coordinates use.
    pub screen_width: u32,
    /// The screen's size in device pixels.
    pub screen_height: u32,
    /// A cheap fingerprint of the screen, to skip sending a still that did
    /// not change.
    pub fingerprint: u64,
}

/// Reads `screencap`'s raw output: a header of width, height, pixel format
/// (and, from Android 8, a colour space), each a little-endian `u32`, then
/// the pixels.
pub fn decode_raw_screencap(bytes: &[u8]) -> Result<DynamicImage, String> {
    let word = |at: usize| -> Option<u32> {
        Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
    };
    let (Some(width), Some(height), Some(format)) = (word(0), word(4), word(8)) else {
        return Err("the screenshot was cut short".into());
    };
    if width == 0 || height == 0 || width > 8192 || height > 8192 {
        return Err(format!("the screenshot says it is {width}×{height}"));
    }
    // 1 RGBA_8888, 2 RGBX_8888, 3 RGB_888, 5 BGRA_8888.
    let bpp = match format {
        1 | 2 | 5 => 4,
        3 => 3,
        other => return Err(format!("the screenshot uses pixel format {other}")),
    };
    let pixels = width as usize * height as usize * bpp;
    let header = [16, 12]
        .into_iter()
        .find(|header| bytes.len() == header + pixels)
        .ok_or_else(|| "the screenshot was cut short".to_owned())?;
    let data = &bytes[header..header + pixels];
    let image = match format {
        1 | 2 => {
            let mut rgba = data.to_vec();
            if format == 2 {
                rgba.chunks_exact_mut(4).for_each(|px| px[3] = 255);
            }
            DynamicImage::ImageRgba8(RgbaImage::from_raw(width, height, rgba).ok_or("bad size")?)
        }
        5 => {
            let mut rgba = data.to_vec();
            rgba.chunks_exact_mut(4).for_each(|px| px.swap(0, 2));
            DynamicImage::ImageRgba8(RgbaImage::from_raw(width, height, rgba).ok_or("bad size")?)
        }
        _ => DynamicImage::ImageRgb8(
            RgbImage::from_raw(width, height, data.to_vec()).ok_or("bad size")?,
        ),
    };
    Ok(image)
}

/// FNV-1a over a sample of the pixels: enough to tell an unchanged screen,
/// cheap enough to run on every capture.
fn fingerprint(image: &DynamicImage) -> u64 {
    let bytes = image.as_bytes();
    let step = (bytes.len() / 65_536).max(1);
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes.iter().step_by(step) {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash ^ (u64::from(image.width()) << 32) ^ u64::from(image.height())
}

/// Scales and encodes one screenshot.
pub fn encode_still(image: DynamicImage) -> Result<Still, String> {
    let (screen_width, screen_height) = (image.width(), image.height());
    let fingerprint = fingerprint(&image);
    let longest = screen_width.max(screen_height);
    let scaled = if longest > DEVICE_FRAME_MAX_SIDE {
        let ratio = f64::from(DEVICE_FRAME_MAX_SIDE) / f64::from(longest);
        let width = ((f64::from(screen_width) * ratio).round() as u32).max(1);
        let height = ((f64::from(screen_height) * ratio).round() as u32).max(1);
        image.thumbnail_exact(width, height)
    } else {
        image
    };
    let rgb = scaled.to_rgb8();
    for quality in [72, 55, 40, 25] {
        let mut jpeg = Vec::new();
        JpegEncoder::new_with_quality(&mut jpeg, quality)
            .encode_image(&rgb)
            .map_err(|error| format!("the screenshot could not be encoded: {error}"))?;
        if jpeg.len() <= DEVICE_FRAME_MAX_BYTES {
            return Ok(Still {
                jpeg,
                width: rgb.width(),
                height: rgb.height(),
                screen_width,
                screen_height,
                fingerprint,
            });
        }
    }
    Err("the screenshot is too detailed to send".into())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A raw `screencap` of a `width`×`height` screen in one colour, with
    /// the 16-byte header Android 8 and later write.
    pub(crate) fn raw_screencap(width: u32, height: u32, rgba: [u8; 4]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&width.to_le_bytes());
        out.extend_from_slice(&height.to_le_bytes());
        out.extend_from_slice(&1u32.to_le_bytes());
        out.extend_from_slice(&1u32.to_le_bytes());
        for _ in 0..width * height {
            out.extend_from_slice(&rgba);
        }
        out
    }

    #[test]
    fn reads_a_raw_screencap_with_either_header() {
        let modern = raw_screencap(4, 3, [10, 20, 30, 255]);
        let image = decode_raw_screencap(&modern).unwrap();
        assert_eq!((image.width(), image.height()), (4, 3));
        assert_eq!(image.to_rgba8().get_pixel(0, 0).0, [10, 20, 30, 255]);

        // Android 7 and earlier: no colour space word.
        let mut old = modern[..12].to_vec();
        old.extend_from_slice(&modern[16..]);
        assert_eq!(decode_raw_screencap(&old).unwrap().width(), 4);
    }

    #[test]
    fn bgra_is_swapped_into_rgba() {
        let mut raw = raw_screencap(1, 1, [1, 2, 3, 255]);
        raw[8] = 5;
        let image = decode_raw_screencap(&raw).unwrap();
        assert_eq!(image.to_rgba8().get_pixel(0, 0).0, [3, 2, 1, 255]);
    }

    #[test]
    fn a_short_or_odd_screencap_is_an_error_not_a_panic() {
        assert!(decode_raw_screencap(&[]).is_err());
        let raw = raw_screencap(4, 4, [0, 0, 0, 255]);
        assert!(decode_raw_screencap(&raw[..raw.len() - 1]).is_err());
        let mut odd = raw.clone();
        odd[8] = 9;
        assert!(decode_raw_screencap(&odd).is_err());
        let mut huge = raw;
        huge[0..4].copy_from_slice(&100_000u32.to_le_bytes());
        assert!(decode_raw_screencap(&huge).is_err());
    }

    #[test]
    fn a_large_screen_is_scaled_and_keeps_its_device_size() {
        let raw = raw_screencap(1080, 2400, [200, 100, 50, 255]);
        let still = encode_still(decode_raw_screencap(&raw).unwrap()).unwrap();
        assert_eq!((still.screen_width, still.screen_height), (1080, 2400));
        assert_eq!(still.height, DEVICE_FRAME_MAX_SIDE);
        assert_eq!(still.width, 576);
        assert!(still.jpeg.len() <= DEVICE_FRAME_MAX_BYTES);
        assert_eq!(&still.jpeg[..2], &[0xff, 0xd8]);
    }

    #[test]
    fn the_fingerprint_tells_screens_apart() {
        let a = decode_raw_screencap(&raw_screencap(8, 8, [0, 0, 0, 255])).unwrap();
        let b = decode_raw_screencap(&raw_screencap(8, 8, [9, 0, 0, 255])).unwrap();
        assert_eq!(fingerprint(&a), fingerprint(&a.clone()));
        assert_ne!(fingerprint(&a), fingerprint(&b));
    }
}
