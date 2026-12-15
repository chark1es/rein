//! Pixels to PNG for window capture (ADR-154).
//!
//! Pure: the `png` crate only. Windows hands back BGRA rows from GDI whose
//! alpha is often zero (PrintWindow does not fill it), so the encoder makes
//! every pixel opaque. The other platforms already produce PNG files.

// Encoding is Windows-only; the PNG check is Linux-only.
#![cfg_attr(not(windows), allow(dead_code))]

/// Most bytes a capture may be: the daemon's attachment limit (50 MiB).
pub const MAX_IMAGE_BYTES: usize = 50 * 1024 * 1024;

/// Whether `bytes` start like a PNG file.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn is_png(bytes: &[u8]) -> bool {
    bytes.starts_with(b"\x89PNG\r\n\x1a\n")
}

/// A crop of a captured surface, in its own pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// Clamps `rect` to a `width`×`height` surface; None when nothing is left.
pub fn clamp(rect: Rect, width: u32, height: u32) -> Option<Rect> {
    let x = rect.x.min(width);
    let y = rect.y.min(height);
    let right = rect.x.saturating_add(rect.width).min(width);
    let bottom = rect.y.saturating_add(rect.height).min(height);
    (right > x && bottom > y).then_some(Rect {
        x,
        y,
        width: right - x,
        height: bottom - y,
    })
}

/// Encodes the `crop` of a top-down BGRA surface `stride` bytes per row as
/// an opaque RGB PNG.
pub fn encode_bgra(
    pixels: &[u8],
    stride: usize,
    surface: (u32, u32),
    crop: Rect,
) -> Result<Vec<u8>, String> {
    let crop = clamp(crop, surface.0, surface.1).ok_or("the window has no visible area")?;
    let needed = stride
        .checked_mul(surface.1 as usize)
        .ok_or("the window is too large")?;
    if pixels.len() < needed || stride < surface.0 as usize * 4 {
        return Err("the captured pixels are incomplete".to_owned());
    }
    let mut rgb = Vec::with_capacity(crop.width as usize * crop.height as usize * 3);
    for row in crop.y..crop.y + crop.height {
        let start = row as usize * stride + crop.x as usize * 4;
        let line = &pixels[start..start + crop.width as usize * 4];
        for pixel in line.chunks_exact(4) {
            rgb.extend_from_slice(&[pixel[2], pixel[1], pixel[0]]);
        }
    }
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, crop.width, crop.height);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Fast);
        let mut writer = encoder
            .write_header()
            .map_err(|error| format!("could not encode the capture: {error}"))?;
        writer
            .write_image_data(&rgb)
            .map_err(|error| format!("could not encode the capture: {error}"))?;
    }
    if out.len() > MAX_IMAGE_BYTES {
        return Err("the capture is larger than an attachment may be".to_owned());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamps_a_crop_to_the_surface() {
        let rect = Rect {
            x: 2,
            y: 1,
            width: 10,
            height: 10,
        };
        assert_eq!(
            clamp(rect, 4, 3),
            Some(Rect {
                x: 2,
                y: 1,
                width: 2,
                height: 2
            })
        );
        assert_eq!(clamp(rect, 2, 3), None);
    }

    #[test]
    fn encodes_an_opaque_crop_in_rgb_order() {
        // 3×2 surface with 4 bytes of row padding; alpha left at zero.
        let stride = 3 * 4 + 4;
        let mut pixels = vec![0u8; stride * 2];
        // (1, 1) is blue = 10, green = 20, red = 30.
        let at = stride + 4;
        pixels[at..at + 4].copy_from_slice(&[10, 20, 30, 0]);
        let crop = Rect {
            x: 1,
            y: 1,
            width: 2,
            height: 1,
        };
        let bytes = encode_bgra(&pixels, stride, (3, 2), crop).unwrap();
        assert!(is_png(&bytes));
        let decoder = png::Decoder::new(std::io::Cursor::new(bytes));
        let mut reader = decoder.read_info().unwrap();
        let mut buffer = vec![0; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut buffer).unwrap();
        assert_eq!((info.width, info.height), (2, 1));
        assert_eq!(info.color_type, png::ColorType::Rgb);
        assert_eq!(&buffer[..6], &[30, 20, 10, 0, 0, 0]);
    }

    #[test]
    fn refuses_short_buffers() {
        let crop = Rect {
            x: 0,
            y: 0,
            width: 2,
            height: 2,
        };
        assert!(encode_bgra(&[0; 8], 8, (2, 2), crop).is_err());
        assert!(!is_png(b"GIF89a"));
    }
}
