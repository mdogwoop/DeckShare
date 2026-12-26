//! Validated preview asset decoding (game icon and user avatars) and private disk export.
//! Replaces Deck-Receiver/main/host_media.py image checks and preview saving in pure Rust.
use anyhow::{Context, Result, ensure};
use deckshare_core::config::atomic_write_private;
use image::GenericImageView;
use serde::Serialize;
use std::path::{Path, PathBuf};

pub const MAX_PREVIEW_IMAGE_BYTES: usize = 0x36400 - 0x4000;

#[derive(Clone, Debug, Serialize)]
pub struct SavedPreviewAsset {
    pub kind: String,
    pub path: PathBuf,
    pub width: u32,
    pub height: u32,
    pub bytes: usize,
}

/// Validate a standalone square JPEG (<= 1024x1024) by actually decoding it in memory.
pub fn validate_square_jpeg(raw: &[u8]) -> Result<u32> {
    ensure!(
        raw.len() >= 4 && raw.len() <= MAX_PREVIEW_IMAGE_BYTES,
        "preview JPEG length ({} bytes) out of bounds",
        raw.len()
    );
    ensure!(
        raw.starts_with(&[0xff, 0xd8, 0xff]) && raw.ends_with(&[0xff, 0xd9]),
        "preview asset is not a complete standalone JPEG"
    );
    let img = image::load_from_memory_with_format(raw, image::ImageFormat::Jpeg)
        .context("failed to decode preview JPEG")?;
    let (w, h) = img.dimensions();
    ensure!(
        w == h && w > 0 && w <= 1024,
        "expected square JPEG (1..=1024), got {w}x{h}"
    );
    Ok(w)
}

pub fn save_preview_jpeg(
    out_dir: &Path,
    filename: &str,
    kind: &str,
    raw: &[u8],
) -> Result<SavedPreviewAsset> {
    let side = validate_square_jpeg(raw)?;
    let path = out_dir.join(filename);
    atomic_write_private(&path, raw, 0o600)?;
    Ok(SavedPreviewAsset {
        kind: kind.to_owned(),
        path,
        width: side,
        height: side,
        bytes: raw.len(),
    })
}

pub fn save_preview_name(out_dir: &Path, filename: &str, name: &str) -> Result<PathBuf> {
    let path = out_dir.join(filename);
    atomic_write_private(&path, name.as_bytes(), 0o600)?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_default_avatar_as_square_jpeg() {
        let side = validate_square_jpeg(deckshare_core::profile::DEFAULT_AVATAR_JPEG).unwrap();
        assert_eq!(side, 180);
        assert!(validate_square_jpeg(b"not-a-jpeg").is_err());
    }
}
