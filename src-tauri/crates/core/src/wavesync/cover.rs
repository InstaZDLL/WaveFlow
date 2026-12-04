//! An entry's cover, as it crosses a session (RFC-010 lot 6).
//!
//! The owner of an entry sends a small rendition of its cover, never its
//! artwork file: [`render`] decodes the owner's own image and encodes a JPEG
//! at most [`COVER_EDGE`] pixels a side. A listener takes nothing it did not
//! make itself: [`accept`] checks the bytes it got (their length, that they
//! are a JPEG), decodes them under limits and encodes them again the same
//! way, so what reaches a webview or the system's media card was written by
//! this machine's encoder.

use std::io::Cursor;

use fast_image_resize as fr;
use image::{DynamicImage, ImageFormat, ImageReader, Limits};

/// The longest side of a cover as it crosses a session.
pub const COVER_EDGE: u32 = 600;

/// Most bytes a cover may carry: one data frame, and a 600-pixel JPEG is a
/// fraction of it.
pub const MAX_COVER_BYTES: u32 = 512 * 1024;

/// Most bytes of the owner's own image read to make a rendition.
pub const MAX_SOURCE_BYTES: u64 = 32 * 1024 * 1024;

/// The widest and tallest image a listener decodes: three times what an
/// owner sends.
const MAX_ACCEPTED_EDGE: u32 = 2048;

/// The memory one decode is allowed: a budget the decoders are asked to
/// keep, not a bound they all enforce (`image` leaves some free to ignore
/// it). What holds for every format is the edge checked before decoding:
/// a listener's image is at most 2048 pixels a side, 16 MiB once decoded.
const MAX_DECODE_ALLOC: u64 = 64 * 1024 * 1024;

/// The widest and tallest of the owner's own images it decodes.
const MAX_SOURCE_EDGE: u32 = 12_000;

/// Why a cover is not made, or not taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum CoverError {
    #[error("the cover is too large")]
    TooLarge,
    #[error("the cover is not an image this side reads")]
    Format,
    #[error("the cover does not decode")]
    Decode,
    #[error("the cover could not be encoded")]
    Encode,
}

/// Whether `key` may name a cover: 1 to 64 lowercase hexadecimal digits.
/// Covers are shared by key between an owner's entries (an album's tracks),
/// and a key is only ever compared, never used as a path.
pub fn valid_key(key: &str) -> bool {
    (1..=64).contains(&key.len()) && key.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// The owner's side: a rendition of its own image `source` (JPEG, PNG,
/// WebP, GIF, BMP or TIFF), a JPEG at most [`COVER_EDGE`] a side.
pub fn render(source: &[u8]) -> Result<Vec<u8>, CoverError> {
    if source.len() as u64 > MAX_SOURCE_BYTES {
        return Err(CoverError::TooLarge);
    }
    let format = image::guess_format(source).map_err(|_| CoverError::Format)?;
    let image = decode(source, format, MAX_SOURCE_EDGE)?;
    encode(&image)
}

/// The listener's side: the bytes a peer sent for a cover, checked and made
/// again. Only a JPEG within [`MAX_COVER_BYTES`] and [`MAX_ACCEPTED_EDGE`]
/// is taken.
pub fn accept(bytes: &[u8]) -> Result<Vec<u8>, CoverError> {
    if bytes.len() > MAX_COVER_BYTES as usize {
        return Err(CoverError::TooLarge);
    }
    if image::guess_format(bytes).ok() != Some(ImageFormat::Jpeg) {
        return Err(CoverError::Format);
    }
    let image = decode(bytes, ImageFormat::Jpeg, MAX_ACCEPTED_EDGE)?;
    encode(&image)
}

fn decode(bytes: &[u8], format: ImageFormat, max_edge: u32) -> Result<DynamicImage, CoverError> {
    let mut limits = Limits::default();
    limits.max_image_width = Some(max_edge);
    limits.max_image_height = Some(max_edge);
    limits.max_alloc = Some(MAX_DECODE_ALLOC);
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    reader.limits(limits);
    reader.decode().map_err(|err| match err {
        image::ImageError::Limits(_) => CoverError::TooLarge,
        image::ImageError::Unsupported(_) => CoverError::Format,
        _ => CoverError::Decode,
    })
}

/// `image` within [`COVER_EDGE`], as a JPEG within [`MAX_COVER_BYTES`].
fn encode(image: &DynamicImage) -> Result<Vec<u8>, CoverError> {
    let (width, height) = (image.width(), image.height());
    if width == 0 || height == 0 {
        return Err(CoverError::Decode);
    }
    let scale = f64::from(COVER_EDGE) / f64::from(width.max(height));
    let rgb = if scale < 1.0 {
        let target_w = ((f64::from(width) * scale).round() as u32).max(1);
        let target_h = ((f64::from(height) * scale).round() as u32).max(1);
        let source = image.to_rgb8();
        let source =
            fr::images::Image::from_vec_u8(width, height, source.into_raw(), fr::PixelType::U8x3)
                .map_err(|_| CoverError::Encode)?;
        let mut target = fr::images::Image::new(target_w, target_h, fr::PixelType::U8x3);
        fr::Resizer::new()
            .resize(&source, &mut target, &fr::ResizeOptions::new())
            .map_err(|_| CoverError::Encode)?;
        image::RgbImage::from_raw(target_w, target_h, target.into_vec())
            .ok_or(CoverError::Encode)?
    } else {
        image.to_rgb8()
    };
    for quality in [85, 70, 50] {
        let mut out = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality)
            .encode_image(&rgb)
            .map_err(|_| CoverError::Encode)?;
        if out.len() <= MAX_COVER_BYTES as usize {
            return Ok(out);
        }
    }
    Err(CoverError::TooLarge)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(width: u32, height: u32) -> Vec<u8> {
        let image = image::RgbImage::from_fn(width, height, |x, y| {
            image::Rgb([(x % 251) as u8, (y % 241) as u8, ((x + y) % 239) as u8])
        });
        let mut out = Cursor::new(Vec::new());
        image.write_to(&mut out, ImageFormat::Png).unwrap();
        out.into_inner()
    }

    fn jpeg(width: u32, height: u32) -> Vec<u8> {
        let image = image::RgbImage::from_fn(width, height, |x, _| image::Rgb([x as u8, 0, 0]));
        let mut out = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 80)
            .encode_image(&image)
            .unwrap();
        out
    }

    fn size_of(jpeg: &[u8]) -> (u32, u32) {
        let image = image::load_from_memory_with_format(jpeg, ImageFormat::Jpeg).unwrap();
        (image.width(), image.height())
    }

    #[test]
    fn an_owners_image_becomes_a_small_jpeg() {
        let rendition = render(&png(1200, 800)).unwrap();
        assert_eq!(image::guess_format(&rendition).unwrap(), ImageFormat::Jpeg);
        assert_eq!(size_of(&rendition), (600, 400));
        assert!(rendition.len() <= MAX_COVER_BYTES as usize);
        // A small one keeps its size.
        assert_eq!(size_of(&render(&png(300, 300)).unwrap()), (300, 300));
    }

    #[test]
    fn a_listener_takes_a_rendition_and_makes_it_again() {
        let rendition = render(&png(900, 900)).unwrap();
        let taken = accept(&rendition).unwrap();
        assert_eq!(size_of(&taken), (600, 600));
    }

    #[test]
    fn a_listener_refuses_what_is_not_a_small_jpeg() {
        assert_eq!(accept(&png(10, 10)), Err(CoverError::Format));
        assert_eq!(accept(b"not an image at all"), Err(CoverError::Format));
        assert_eq!(accept(&[]), Err(CoverError::Format));
        let mut oversized = jpeg(8, 8);
        oversized.resize(MAX_COVER_BYTES as usize + 1, 0);
        assert_eq!(accept(&oversized), Err(CoverError::TooLarge));
        // Wider than any owner sends.
        assert_eq!(
            accept(&jpeg(MAX_ACCEPTED_EDGE + 1, 4)),
            Err(CoverError::TooLarge)
        );
        // A JPEG cut short does not decode.
        let whole = jpeg(64, 64);
        assert_eq!(accept(&whole[..whole.len() / 2]), Err(CoverError::Decode));
    }

    #[test]
    fn a_header_that_claims_a_huge_image_is_refused_before_decoding() {
        // A JPEG whose frame header says 60 000 × 60 000.
        let mut forged = jpeg(16, 16);
        let sof = forged
            .windows(2)
            .position(|w| w == [0xFF, 0xC0])
            .expect("a baseline frame header");
        forged[sof + 5..sof + 7].copy_from_slice(&60_000u16.to_be_bytes());
        forged[sof + 7..sof + 9].copy_from_slice(&60_000u16.to_be_bytes());
        assert_eq!(accept(&forged), Err(CoverError::TooLarge));
    }

    #[test]
    fn keys_are_short_lowercase_hex() {
        assert!(valid_key("0123abcdef"));
        assert!(!valid_key(""));
        assert!(!valid_key("ABCDEF"));
        assert!(!valid_key("../etc"));
        assert!(!valid_key(&"a".repeat(65)));
    }
}
