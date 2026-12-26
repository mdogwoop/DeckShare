//! Participant display name and 180x180 JPEG avatar validation and conversion.
use anyhow::{Context, Result, bail, ensure};
use image::{GenericImageView, codecs::jpeg::JpegEncoder, imageops::FilterType};
use std::{io::Cursor, path::Path};

pub const APP_NAME: &str = "DeckShare";
pub const MAX_NAME_BYTES: usize = 32;
pub const AVATAR_SIDE: u32 = 180;
pub const MAX_AVATAR_BYTES: usize = 0xa000; // 40,960 bytes
pub const DEFAULT_AVATAR_JPEG: &[u8] = include_bytes!("../assets/default_avatar.jpg");

pub fn validate_name(name: &str) -> Result<()> {
    let trimmed = name.trim();
    ensure!(
        !trimmed.is_empty() && name.len() <= MAX_NAME_BYTES && !name.chars().any(char::is_control),
        "display name must be non-empty, <= {MAX_NAME_BYTES} UTF-8 bytes, and contain no control characters"
    );
    ensure!(
        !matches!(trimmed, "lrp:host" | "lrp:client"),
        "display name cannot use reserved protocol role names (lrp:host / lrp:client)"
    );
    Ok(())
}

/// Validate raw JPEG bytes against the observed GameShare profile avatar constraints:
/// standalone JPEG (FFD8FF..FFD9), exact 180x180 dimensions, <= 40,960 bytes.
pub fn validate_avatar_jpeg(raw: &[u8]) -> Result<(u32, u32)> {
    ensure!(
        raw.len() >= 4 && raw.len() <= MAX_AVATAR_BYTES,
        "avatar JPEG size ({} bytes) must be within 4..={MAX_AVATAR_BYTES} bytes",
        raw.len()
    );
    ensure!(
        raw.starts_with(&[0xff, 0xd8, 0xff]) && raw.ends_with(&[0xff, 0xd9]),
        "avatar must be a complete standalone JPEG image"
    );
    let img = image::load_from_memory_with_format(raw, image::ImageFormat::Jpeg)
        .context("failed to decode avatar JPEG")?;
    let (w, h) = img.dimensions();
    ensure!(
        w == AVATAR_SIDE && h == AVATAR_SIDE,
        "avatar dimensions must be {AVATAR_SIDE}x{AVATAR_SIDE}, got {w}x{h}"
    );
    Ok((w, h))
}

/// Load a user-provided image (PNG, JPEG, or WebP), center-crop to 1:1,
/// resize to 180x180, and encode as JPEG within the 40,960-byte protocol limit.
pub fn convert_avatar_file(source: &Path) -> Result<Vec<u8>> {
    let raw = std::fs::read(source)
        .with_context(|| format!("failed to read avatar source {}", source.display()))?;
    convert_avatar_bytes(&raw)
}

pub fn convert_avatar_bytes(raw: &[u8]) -> Result<Vec<u8>> {
    let img = image::load_from_memory(raw)
        .context("failed to decode image (supported formats: PNG, JPEG, WebP)")?;
    let (w, h) = img.dimensions();
    ensure!(w > 0 && h > 0, "image has zero dimensions");

    let side = w.min(h);
    let x = (w - side) / 2;
    let y = (h - side) / 2;
    let cropped = img.crop_imm(x, y, side, side);
    let resized = cropped
        .resize_exact(AVATAR_SIDE, AVATAR_SIDE, FilterType::Lanczos3)
        .to_rgb8();

    for quality in [92u8, 85, 78, 70, 62, 54, 45, 35, 25] {
        let mut buf = Cursor::new(Vec::with_capacity(16 * 1024));
        let mut encoder = JpegEncoder::new_with_quality(&mut buf, quality);
        encoder
            .encode(
                resized.as_raw(),
                AVATAR_SIDE,
                AVATAR_SIDE,
                image::ExtendedColorType::Rgb8,
            )
            .context("JPEG encoding failed")?;
        let out = buf.into_inner();
        if out.len() <= MAX_AVATAR_BYTES {
            validate_avatar_jpeg(&out)?;
            return Ok(out);
        }
    }
    bail!("could not compress avatar within {MAX_AVATAR_BYTES} bytes")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn name_limits_are_utf8_bytes_not_characters() {
        assert!(validate_name("DeckShare").is_ok());
        assert!(validate_name("玩家测试1234").is_ok());
        assert!(validate_name(&"あ".repeat(11)).is_err());
        for bad in ["", "  ", "a\0b", "a\nb", "lrp:host", "lrp:client"] {
            assert!(validate_name(bad).is_err(), "should reject {bad:?}");
        }
    }

    #[test]
    fn default_avatar_is_valid() {
        assert_eq!(validate_avatar_jpeg(DEFAULT_AVATAR_JPEG).unwrap(), (180, 180));
    }

    #[test]
    fn converts_non_square_png_to_180_jpeg() {
        let img = image::RgbImage::from_fn(320, 200, |x, y| {
            image::Rgb([(x % 256) as u8, (y % 256) as u8, 128])
        });
        let mut png_bytes = Cursor::new(Vec::new());
        image::DynamicImage::ImageRgb8(img)
            .write_to(&mut png_bytes, image::ImageFormat::Png)
            .unwrap();
        let jpeg = convert_avatar_bytes(&png_bytes.into_inner()).unwrap();
        assert_eq!(validate_avatar_jpeg(&jpeg).unwrap(), (180, 180));
        assert!(jpeg.len() <= MAX_AVATAR_BYTES);
    }
}
