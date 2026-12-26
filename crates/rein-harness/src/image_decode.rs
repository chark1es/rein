//! Decoding an image within a memory budget.
//!
//! Attachments come from people and from agents, so an image is never decoded
//! before its header says what that will cost: a small file can declare
//! 30,000 x 30,000 pixels. The daemon's thumbnails and the images an adapter
//! fits for a model (`attachments.rs`) share these limits.

use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// One decoded image. The pixels are as stored: apply `orientation` after
/// shrinking them, or a phone photo lies on its side.
pub struct DecodedImage {
    /// The pixels.
    pub pixels: image::DynamicImage,
    /// How the file's EXIF data says to turn them.
    pub orientation: image::metadata::Orientation,
    /// The format the bytes are in, whatever the file is called.
    pub format: image::ImageFormat,
}

/// The widest or tallest image that is decoded. Checked from the file's
/// header before any pixel is decoded, so a small file that declares
/// 30,000 x 30,000 pixels costs nothing.
pub const MAX_SIDE: u32 = 12_000;

/// The largest decoded image: an 8000 x 6000 RGB
/// photo (a 48 MP phone camera, 144 MB) fits. Checked before decoding.
const MAX_ALLOC: u64 = 192 << 20;

/// The most one decode may need in all, checked before it starts: the decoded
/// image, the compressed file where the decoder keeps it whole (JPEG
/// and WebP), and the decoder's own working buffers (a progressive JPEG keeps
/// every coefficient until its last scan). A caller bounds how many decodes
/// run at once.
const MAX_TOTAL: u64 = 384 << 20;

fn limits() -> image::Limits {
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    limits.max_alloc = Some(MAX_ALLOC);
    limits
}

/// Decodes an image file, or `None` when it is over the limits or unreadable.
/// Everything the decode will need is added up from the header and the file's
/// size before a pixel is decoded. Blocking: call it off the async workers.
pub fn decode(path: &Path) -> Option<DecodedImage> {
    use image::ImageDecoder;
    let input = std::fs::metadata(path).ok()?.len();
    let mut reader = image::ImageReader::open(path)
        .and_then(|reader| reader.with_guessed_format())
        .ok()?;
    let format = reader.format()?;
    // The JPEG decoder reads the whole file before it parses the header, so
    // its plan comes from the header read here first.
    let jpeg = if format == image::ImageFormat::Jpeg {
        let plan = read_jpeg_plan(path)?;
        if !decode_need(
            format,
            input,
            plan.width,
            plan.height,
            plan.output_bytes(),
            Some(&plan),
        )
        .fits()
        {
            return None;
        }
        Some(plan)
    } else {
        None
    };
    reader.limits(limits());
    let mut decoder = reader.into_decoder().ok()?;
    let (width, height) = decoder.dimensions();
    if !decode_need(
        format,
        input,
        width,
        height,
        decoder.total_bytes(),
        jpeg.as_ref(),
    )
    .fits()
    {
        return None;
    }
    let orientation = decoder
        .orientation()
        .unwrap_or(image::metadata::Orientation::NoTransforms);
    Some(DecodedImage {
        pixels: image::DynamicImage::from_decoder(decoder).ok()?,
        orientation,
        format,
    })
}

/// What decoding one image will hold at its peak.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DecodeNeed {
    /// The decoded image.
    output: u64,
    /// The decoded image, the input the decoder keeps and its workspace.
    total: u64,
}

impl DecodeNeed {
    fn fits(self) -> bool {
        self.output <= MAX_ALLOC && self.total <= MAX_TOTAL
    }
}

/// Adds up a decode's peak memory from its header, conservatively.
fn decode_need(
    format: image::ImageFormat,
    input: u64,
    width: u32,
    height: u32,
    output: u64,
    jpeg: Option<&JpegPlan>,
) -> DecodeNeed {
    let pixels = u64::from(width) * u64::from(height);
    // Huffman and quantisation tables, zlib's window, palettes.
    const TABLES: u64 = 1 << 20;
    let workspace = match format {
        // The whole file, plus a full coefficient plane per component when
        // the image is progressive (or its first scan lacks a component).
        image::ImageFormat::Jpeg => match jpeg {
            Some(plan) => input.saturating_add(plan.workspace_bytes()),
            None => input.saturating_add(pixels.saturating_mul(8)),
        },
        // Read whole, then decoded through a 4-byte-per-pixel frame.
        image::ImageFormat::WebP => input.saturating_add(pixels.saturating_mul(4)),
        // A frame buffer beside the canvas.
        image::ImageFormat::Gif => output,
        // Streamed: a couple of rows at up to 8 bytes a pixel.
        _ => u64::from(width).saturating_mul(16),
    };
    DecodeNeed {
        output,
        total: output.saturating_add(workspace).saturating_add(TABLES),
    }
}

/// What a JPEG's header says about decoding it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct JpegPlan {
    width: u32,
    height: u32,
    /// Each component's horizontal and vertical sampling factors.
    sampling: Vec<(u8, u8)>,
    /// Progressive (SOF2, SOF6, SOF10, SOF14).
    progressive: bool,
    /// Components in the first scan; fewer than all means the decoder keeps
    /// every coefficient, as for a progressive image.
    first_scan: u8,
}

impl JpegPlan {
    /// The decoded image: grey stays one byte a pixel, anything else is RGB.
    fn output_bytes(&self) -> u64 {
        let channels = if self.sampling.len() == 1 { 1 } else { 3 };
        u64::from(self.width) * u64::from(self.height) * channels
    }

    /// The decoder's buffers beyond the output, from how zune-jpeg sizes them.
    fn workspace_bytes(&self) -> u64 {
        let h_max = u64::from(
            self.sampling
                .iter()
                .map(|(h, _)| *h)
                .max()
                .unwrap_or(1)
                .max(1),
        );
        let v_max = u64::from(
            self.sampling
                .iter()
                .map(|(_, v)| *v)
                .max()
                .unwrap_or(1)
                .max(1),
        );
        let mcu_w = u64::from(self.width).div_ceil(8 * h_max);
        let mcu_h = u64::from(self.height).div_ceil(8 * v_max);
        let whole = self.progressive || usize::from(self.first_scan) < self.sampling.len();
        self.sampling
            .iter()
            .map(|(h, v)| {
                let (h, v) = (u64::from(*h), u64::from(*v));
                // i16 coefficients: the whole plane, or one MCU row of it
                // (with room for the upsampler's copy).
                let rows = if whole { mcu_h * 8 * v } else { 8 * v * 2 };
                (mcu_w * 8 * h) * rows * 2
            })
            .sum()
    }
}

/// Reads a JPEG's frame header and its first scan's header, walking the
/// segments without reading what is inside them. `None` when the file is
/// not a JPEG this can plan for (then it is not decoded).
fn read_jpeg_plan(path: &Path) -> Option<JpegPlan> {
    let mut file = std::io::BufReader::new(std::fs::File::open(path).ok()?);
    let mut start = [0u8; 2];
    file.read_exact(&mut start).ok()?;
    if start != [0xFF, 0xD8] {
        return None;
    }
    read_jpeg_segments(&mut file)
}

fn read_jpeg_segments<R: Read + Seek>(file: &mut R) -> Option<JpegPlan> {
    fn read_u8<R: Read>(file: &mut R) -> Option<u8> {
        let mut one = [0u8; 1];
        file.read_exact(&mut one).ok().map(|()| one[0])
    }
    fn read_u16<R: Read>(file: &mut R) -> Option<u16> {
        let mut two = [0u8; 2];
        file.read_exact(&mut two)
            .ok()
            .map(|()| u16::from_be_bytes(two))
    }
    let mut frame: Option<JpegPlan> = None;
    // Real files have a few dozen segments before their first scan.
    for _ in 0..4096 {
        if read_u8(file)? != 0xFF {
            return None;
        }
        let mut marker = read_u8(file)?;
        while marker == 0xFF {
            marker = read_u8(file)?;
        }
        match marker {
            // Markers with no length.
            0x01 | 0xD0..=0xD8 => continue,
            0xD9 => return None,
            _ => {}
        }
        let length = read_u16(file)?;
        if length < 2 {
            return None;
        }
        let body = i64::from(length) - 2;
        match marker {
            // Start of frame (not DHT, JPG or DAC, which share the range).
            0xC0..=0xCF if !matches!(marker, 0xC4 | 0xC8 | 0xCC) => {
                let _precision = read_u8(file)?;
                let height = u32::from(read_u16(file)?);
                let width = u32::from(read_u16(file)?);
                let components = read_u8(file)?;
                if width == 0 || height == 0 || components == 0 || components > 4 {
                    return None;
                }
                let mut sampling = Vec::with_capacity(usize::from(components));
                for _ in 0..components {
                    let _id = read_u8(file)?;
                    let factors = read_u8(file)?;
                    let _table = read_u8(file)?;
                    sampling.push(((factors >> 4).max(1), (factors & 0x0F).max(1)));
                }
                let read = 6 + 3 * i64::from(components);
                if body < read {
                    return None;
                }
                file.seek(SeekFrom::Current(body - read)).ok()?;
                frame = Some(JpegPlan {
                    width,
                    height,
                    sampling,
                    progressive: matches!(marker, 0xC2 | 0xC6 | 0xCA | 0xCE),
                    first_scan: 0,
                });
            }
            // Start of scan: the header ends here.
            0xDA => {
                let mut plan = frame?;
                plan.first_scan = read_u8(file)?;
                return Some(plan);
            }
            _ => {
                file.seek(SeekFrom::Current(body)).ok()?;
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(width: u32, height: u32) -> Vec<u8> {
        let mut out = std::io::Cursor::new(Vec::new());
        image::GrayImage::new(width, height)
            .write_to(&mut out, image::ImageFormat::Png)
            .unwrap();
        out.into_inner()
    }

    fn jpeg(width: u32, height: u32) -> Vec<u8> {
        let mut out = std::io::Cursor::new(Vec::new());
        image::RgbImage::new(width, height)
            .write_to(&mut out, image::ImageFormat::Jpeg)
            .unwrap();
        out.into_inner()
    }

    /// A JPEG header with no image data: an APP0 segment to skip, the frame
    /// header and the first scan's header.
    fn jpeg_header(
        marker: u8,
        width: u16,
        height: u16,
        sampling: &[u8],
        first_scan: u8,
    ) -> Vec<u8> {
        let mut out = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10];
        out.extend(b"JFIF\0");
        out.extend([1, 1, 0, 0, 1, 0, 1, 0, 0]);
        let components = sampling.len() as u8;
        out.extend([0xFF, marker]);
        out.extend((8 + 3 * u16::from(components)).to_be_bytes());
        out.push(8);
        out.extend(height.to_be_bytes());
        out.extend(width.to_be_bytes());
        out.push(components);
        for (index, factors) in sampling.iter().enumerate() {
            out.extend([index as u8 + 1, *factors, 0]);
        }
        out.extend([0xFF, 0xDA, 0x00, 6 + 2 * first_scan, first_scan]);
        for index in 0..first_scan {
            out.extend([index + 1, 0]);
        }
        out.extend([0, 63, 0]);
        out
    }

    #[test]
    fn a_jpeg_plan_comes_from_its_header() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real.jpg");
        std::fs::write(&real, jpeg(300, 200)).unwrap();
        let plan = read_jpeg_plan(&real).expect("a plan");
        assert_eq!((plan.width, plan.height), (300, 200));
        assert_eq!(plan.sampling.len(), 3);
        assert!(!plan.progressive);
        assert_eq!(usize::from(plan.first_scan), plan.sampling.len());

        let progressive = dir.path().join("progressive.jpg");
        std::fs::write(
            &progressive,
            jpeg_header(0xC2, 8000, 6000, &[0x22, 0x11, 0x11], 1),
        )
        .unwrap();
        let plan = read_jpeg_plan(&progressive).expect("a plan");
        assert_eq!((plan.width, plan.height), (8000, 6000));
        assert_eq!(plan.sampling, vec![(2, 2), (1, 1), (1, 1)]);
        assert!(plan.progressive);
        assert_eq!(plan.first_scan, 1);

        let not_jpeg = dir.path().join("x.png");
        std::fs::write(&not_jpeg, png(4, 4)).unwrap();
        assert!(read_jpeg_plan(&not_jpeg).is_none());
    }

    fn plan(width: u32, height: u32, sampling: &[(u8, u8)], progressive: bool) -> JpegPlan {
        JpegPlan {
            width,
            height,
            sampling: sampling.to_vec(),
            progressive,
            first_scan: if progressive { 1 } else { sampling.len() as u8 },
        }
    }

    fn jpeg_need(plan: &JpegPlan, input: u64) -> DecodeNeed {
        decode_need(
            image::ImageFormat::Jpeg,
            input,
            plan.width,
            plan.height,
            plan.output_bytes(),
            Some(plan),
        )
    }

    #[test]
    fn a_decode_budgets_the_input_and_the_decoders_workspace() {
        const MIB: u64 = 1 << 20;
        let phone = [(2, 2), (1, 1), (1, 1)];
        // A 48 MP phone photo (8000 x 6000, 4:2:0) is decoded, baseline or
        // progressive.
        let baseline = jpeg_need(&plan(8000, 6000, &phone, false), 12 * MIB);
        assert_eq!(baseline.output, 144_000_000);
        assert!(baseline.fits(), "{baseline:?}");
        let progressive = jpeg_need(&plan(8000, 6000, &phone, true), 15 * MIB);
        assert!(
            progressive.total > baseline.total + 140_000_000,
            "{progressive:?}"
        );
        assert!(progressive.fits(), "{progressive:?}");

        // Under the output cap the old check had (128 MiB), but a progressive
        // CMYK image keeps four full coefficient planes: refused before
        // decoding.
        let cmyk = plan(6600, 6600, &[(1, 1); 4], true);
        let need = jpeg_need(&cmyk, 5 * MIB);
        assert!(need.output < 128 * MIB);
        assert!(need.total > MAX_TOTAL, "{need:?}");
        assert!(!need.fits());

        // The compressed input counts: the decoder keeps all of it.
        let rgb = plan(6600, 6600, &[(1, 1); 3], false);
        assert!(jpeg_need(&rgb, 5 * MIB).fits());
        assert!(!jpeg_need(&rgb, 300 * MIB).fits());

        // A decoded image over the output cap is refused whatever else.
        let wide = jpeg_need(&plan(9000, 9000, &[(1, 1); 3], false), MIB);
        assert!(wide.output > MAX_ALLOC);
        assert!(!wide.fits());

        // A streamed PNG needs little beside its output.
        let png_need = decode_need(
            image::ImageFormat::Png,
            10 * MIB,
            8000,
            6000,
            192_000_000,
            None,
        );
        assert!(png_need.fits(), "{png_need:?}");
    }

    #[test]
    fn an_image_over_the_budget_is_refused_from_its_header() {
        let dir = tempfile::tempdir().unwrap();
        // A few bytes declaring a progressive CMYK image whose coefficient
        // planes alone are over the budget.
        let path = dir.path().join("huge.jpg");
        std::fs::write(&path, jpeg_header(0xC2, 6600, 6600, &[0x11; 4], 1)).unwrap();
        let plan = read_jpeg_plan(&path).unwrap();
        assert!(!jpeg_need(&plan, 1024).fits());
        assert!(decode(&path).is_none());
    }
}
