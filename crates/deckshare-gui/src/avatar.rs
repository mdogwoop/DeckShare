//! Anti-aliased circular avatar rendering, multi-account local Steam profile discovery,
//! and native desktop file picker import.
//!
//! No procedural/AI preset avatars and no automatic scanning of user folders.
use anyhow::{Context, Result, ensure};
use deckshare_core::profile::{self, DEFAULT_AVATAR_JPEG};
use image::{ImageBuffer, Rgba, RgbaImage, imageops::FilterType};
use slint::{Image, Rgba8Pixel, SharedPixelBuffer};
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

const MAX_LOCAL_IMAGE_BYTES: u64 = 15 * 1024 * 1024;

#[derive(Clone, Debug, Default)]
pub struct SteamAccountProfile {
    pub steam_id64: String,
    pub account_name: Option<String>,
    pub persona_name: Option<String>,
    pub most_recent: bool,
    pub avatar_path: Option<PathBuf>,
}

impl SteamAccountProfile {
    pub fn display_label(&self) -> String {
        self.persona_name
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .or(self.account_name.as_deref())
            .unwrap_or(&self.steam_id64)
            .to_owned()
    }
}

/// Pure, testable parser for Steam's `config/loginusers.vdf` returning ALL logged-in accounts
/// (sorted with `MostRecent = 1` first).
pub fn parse_loginusers_vdf(vdf: &str, steam_cfg: &Path) -> Vec<SteamAccountProfile> {
    let mut accounts: Vec<SteamAccountProfile> = Vec::new();
    let mut current: Option<SteamAccountProfile> = None;

    for raw_line in vdf.lines() {
        let line = raw_line.trim();
        let parts: Vec<&str> = line
            .split('"')
            .enumerate()
            .filter_map(|(i, s)| if i % 2 == 1 { Some(s) } else { None })
            .collect();

        if parts.len() == 1
            && parts[0].len() == 17
            && parts[0].chars().all(|c| c.is_ascii_digit())
        {
            if let Some(acc) = current.take() {
                accounts.push(acc);
            }
            let id = parts[0].to_owned();
            let av_path = steam_cfg.join("avatarcache").join(format!("{id}.png"));
            current = Some(SteamAccountProfile {
                steam_id64: id,
                account_name: None,
                persona_name: None,
                most_recent: false,
                avatar_path: av_path.is_file().then_some(av_path),
            });
        } else if parts.len() >= 2
            && let Some(acc) = current.as_mut()
        {
            if parts[0].eq_ignore_ascii_case("PersonaName") {
                acc.persona_name = Some(parts[1].to_owned());
            } else if parts[0].eq_ignore_ascii_case("AccountName") {
                acc.account_name = Some(parts[1].to_owned());
            } else if parts[0].eq_ignore_ascii_case("MostRecent") && parts[1] == "1" {
                acc.most_recent = true;
            }
        }
    }
    if let Some(acc) = current {
        accounts.push(acc);
    }

    // Put MostRecent account(s) first, then accounts with cached avatars, then by display name.
    accounts.sort_by(|a, b| {
        b.most_recent
            .cmp(&a.most_recent)
            .then_with(|| b.avatar_path.is_some().cmp(&a.avatar_path.is_some()))
            .then_with(|| a.display_label().cmp(&b.display_label()))
    });
    accounts
}

/// Discover ALL locally logged-in Steam accounts from `~/.local/share/Steam/config/loginusers.vdf`.
pub fn discover_all_steam_profiles() -> Vec<SteamAccountProfile> {
    let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) else {
        return Vec::new();
    };
    let candidates = [
        PathBuf::from(&home).join(".local/share/Steam/config"),
        PathBuf::from(&home).join(".steam/steam/config"),
    ];
    for steam_cfg in candidates {
        let vdf_path = steam_cfg.join("loginusers.vdf");
        if let Ok(vdf) = fs::read_to_string(&vdf_path) {
            let list = parse_loginusers_vdf(&vdf, &steam_cfg);
            if !list.is_empty() {
                return list;
            }
        }
    }
    Vec::new()
}

/// Truncate a Steam PersonaName safely on UTF-8 char boundaries to <= 32 bytes for GameShare.
pub fn sanitize_persona_name(raw: &str) -> String {
    let mut safe = String::new();
    for ch in raw.trim().chars() {
        if ch.is_control() {
            continue;
        }
        if safe.len() + ch.len_utf8() > profile::MAX_NAME_BYTES {
            break;
        }
        safe.push(ch);
    }
    safe
}

/// Request SteamOS / Big Picture to pop up the floating virtual keyboard automatically.
pub fn trigger_steamos_virtual_keyboard() {
    std::thread::spawn(|| {
        let launched = Command::new("steam")
            .args(["-ifrunning", "steam://open/keyboard"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .is_ok();
        if !launched {
            let _ = Command::new("xdg-open")
                .arg("steam://open/keyboard")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn();
        }
    });
}

/// Decode a square game cover JPEG/PNG into a smooth anti-aliased rounded-square `slint::Image`.
pub fn rounded_cover_image_from_path(path: &Path, size_px: u32, radius_px: f32) -> Option<Image> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_LOCAL_IMAGE_BYTES {
        return None;
    }
    let raw = fs::read(path).ok()?;
    let decoded = image::load_from_memory(&raw).ok()?.to_rgba8();
    let (w, h) = decoded.dimensions();
    let side = w.min(h).max(1);
    let ox = (w.saturating_sub(side)) / 2;
    let oy = (h.saturating_sub(side)) / 2;
    let cropped = image::imageops::crop_imm(&decoded, ox, oy, side, side).to_image();
    let resized = image::imageops::resize(&cropped, size_px, size_px, FilterType::Lanczos3);
    let mut out = resized.clone();

    let half = size_px as f32 * 0.5;
    let r = radius_px.clamp(0.0, half);
    let bx = half - r;
    let by = half - r;
    for y in 0..size_px {
        for x in 0..size_px {
            let px = (x as f32 + 0.5 - half).abs() - bx;
            let py = (y as f32 + 0.5 - half).abs() - by;
            let sd = (px.max(0.0).powi(2) + py.max(0.0).powi(2)).sqrt() + px.max(py).min(0.0) - r;
            let cov = (0.5 - sd).clamp(0.0, 1.0);
            let p = out.get_pixel_mut(x, y);
            p.0[3] = ((p.0[3] as f32) * cov).round().clamp(0.0, 255.0) as u8;
        }
    }
    Some(rgba_to_slint_image(&out))
}

/// Mask a square RGBA image into a true anti-aliased circle with an optional crisp ring border.
pub fn mask_circle_rgba(
    rgba: &RgbaImage,
    size_px: u32,
    ring_rgba: Option<[u8; 4]>,
    ring_width_px: f32,
) -> RgbaImage {
    let size = size_px.max(4);
    let (w, h) = rgba.dimensions();
    let square = if w == h && w == size {
        rgba.clone()
    } else {
        let side = w.min(h).max(1);
        let ox = (w.saturating_sub(side)) / 2;
        let oy = (h.saturating_sub(side)) / 2;
        let cropped = image::imageops::crop_imm(rgba, ox, oy, side, side).to_image();
        image::imageops::resize(&cropped, size, size, FilterType::Lanczos3)
    };

    let mut out = RgbaImage::new(size, size);
    let center = (size as f32 - 1.0) * 0.5;
    let outer_r = (size as f32) * 0.5 - 1.0;
    let inner_ring_r = (outer_r - ring_width_px.max(0.0)).max(0.0);

    for y in 0..size {
        for x in 0..size {
            let dx = x as f32 - center;
            let dy = y as f32 - center;
            let dist = (dx * dx + dy * dy).sqrt();

            let t_edge = ((outer_r + 0.75 - dist) / 1.5).clamp(0.0, 1.0);
            let outer_cov = t_edge * t_edge * (3.0 - 2.0 * t_edge);
            if outer_cov <= 0.0 {
                let bg = ring_rgba.unwrap_or([220, 222, 223, 0]);
                out.put_pixel(x, y, Rgba([bg[0], bg[1], bg[2], 0]));
                continue;
            }

            let src = square.get_pixel(x, y).0;
            let mut r = src[0] as f32;
            let mut g = src[1] as f32;
            let mut b = src[2] as f32;
            let src_a = src[3] as f32 / 255.0;

            if let Some(ring) = ring_rgba
                && ring_width_px > 0.0
            {
                let ring_cov = (dist - (inner_ring_r - 0.5)).clamp(0.0, 1.0)
                    * (ring[3] as f32 / 255.0);
                if ring_cov > 0.0 {
                    r = r * (1.0 - ring_cov) + ring[0] as f32 * ring_cov;
                    g = g * (1.0 - ring_cov) + ring[1] as f32 * ring_cov;
                    b = b * (1.0 - ring_cov) + ring[2] as f32 * ring_cov;
                }
            }

            let final_a = (outer_cov * src_a * 255.0).round().clamp(0.0, 255.0) as u8;
            out.put_pixel(
                x,
                y,
                Rgba([
                    r.round().clamp(0.0, 255.0) as u8,
                    g.round().clamp(0.0, 255.0) as u8,
                    b.round().clamp(0.0, 255.0) as u8,
                    final_a,
                ]),
            );
        }
    }

    out
}

pub fn rgba_to_slint_image(img: &RgbaImage) -> Image {
    let (w, h) = img.dimensions();
    let buf = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(img.as_raw(), w, h);
    Image::from_rgba8(buf)
}

/// Decode raw image bytes (JPEG/PNG/WebP) into a circular anti-aliased `slint::Image`.
pub fn circular_image_from_bytes(
    raw: &[u8],
    size_px: u32,
    ring_rgba: Option<[u8; 4]>,
) -> Option<Image> {
    let decoded = image::load_from_memory(raw).ok()?.to_rgba8();
    let ring_w = if ring_rgba.is_some() {
        (size_px as f32 * 0.038).clamp(1.5, 3.0)
    } else {
        0.0
    };
    let masked = mask_circle_rgba(&decoded, size_px, ring_rgba, ring_w);
    Some(rgba_to_slint_image(&masked))
}

/// Load a local image file (bounded to 15 MiB) into a circular anti-aliased `slint::Image`.
pub fn circular_image_from_path(
    path: &Path,
    size_px: u32,
    ring_rgba: Option<[u8; 4]>,
) -> Option<Image> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_LOCAL_IMAGE_BYTES {
        return None;
    }
    let raw = fs::read(path).ok()?;
    circular_image_from_bytes(&raw, size_px, ring_rgba)
}

/// Minimal neutral circular placeholder (used only while remote host/guest avatar is loading).
pub fn circular_placeholder_image(
    bg_top: [u8; 3],
    bg_bottom: [u8; 3],
    size_px: u32,
    ring_rgba: Option<[u8; 4]>,
) -> Image {
    let size = size_px.max(16);
    let mut base: RgbaImage = ImageBuffer::new(size, size);
    let fsize = size as f32;
    let cx = fsize * 0.5;
    for y in 0..size {
        let t = y as f32 / (fsize - 1.0).max(1.0);
        let bg_r = bg_top[0] as f32 * (1.0 - t) + bg_bottom[0] as f32 * t;
        let bg_g = bg_top[1] as f32 * (1.0 - t) + bg_bottom[1] as f32 * t;
        let bg_b = bg_top[2] as f32 * (1.0 - t) + bg_bottom[2] as f32 * t;
        for x in 0..size {
            let fx = x as f32 + 0.5;
            let fy = y as f32 + 0.5;
            let head_d = ((fx - cx).powi(2) + (fy - fsize * 0.37).powi(2)).sqrt();
            let head_c = (fsize * 0.17 + 0.7 - head_d).clamp(0.0, 1.0);
            let sh_dx = (fx - cx) / (fsize * 0.31);
            let sh_dy = (fy - fsize * 0.84) / (fsize * 0.27);
            let sh_c = ((1.0 - (sh_dx * sh_dx + sh_dy * sh_dy).sqrt()) * fsize * 0.22).clamp(0.0, 1.0);
            let alpha = head_c.max(sh_c) * 0.9;
            let r = (bg_r * (1.0 - alpha) + 255.0 * alpha) as u8;
            let g = (bg_g * (1.0 - alpha) + 255.0 * alpha) as u8;
            let b = (bg_b * (1.0 - alpha) + 255.0 * alpha) as u8;
            base.put_pixel(x, y, Rgba([r, g, b, 255]));
        }
    }
    let ring_w = if ring_rgba.is_some() {
        (size_px as f32 * 0.038).clamp(1.5, 3.0)
    } else {
        0.0
    };
    rgba_to_slint_image(&mask_circle_rgba(&base, size_px, ring_rgba, ring_w))
}

/// Render a circular preview for a Steam account (real cached PNG if available, neutral fallback otherwise).
pub fn steam_account_circular_avatar(account: &SteamAccountProfile, size_px: u32) -> Image {
    let ring = Some([0xdc, 0xde, 0xdf, 0xff]);
    if let Some(av) = &account.avatar_path
        && let Some(img) = circular_image_from_path(av, size_px, ring)
    {
        return img;
    }
    circular_placeholder_image([0x3b, 0x42, 0x52], [0x1f, 0x24, 0x30], size_px, ring)
}

/// Load the user's current circular avatar (`~/.config/deckshare/avatar.jpg`,
/// falling back to the default GameShare avatar JPEG).
pub fn load_self_circular_avatar(
    avatar_file: &Path,
    size_px: u32,
    ring_rgba: Option<[u8; 4]>,
) -> Image {
    if avatar_file.is_file()
        && let Some(img) = circular_image_from_path(avatar_file, size_px, ring_rgba)
    {
        return img;
    }
    circular_image_from_bytes(DEFAULT_AVATAR_JPEG, size_px, ring_rgba).unwrap_or_else(|| {
        circular_placeholder_image([0x1a, 0x9f, 0xff], [0x0f, 0x4c, 0x81], size_px, ring_rgba)
    })
}

/// Validate a user image path and convert it into a 180x180 GameShare JPEG (<= 40 KiB).
pub fn convert_local_image_to_avatar_jpeg(path: &Path) -> Result<Vec<u8>> {
    let meta = fs::symlink_metadata(path)
        .with_context(|| format!("cannot inspect {}", path.display()))?;
    ensure!(
        !meta.file_type().is_symlink() && meta.is_file(),
        "头像源文件必须是普通图片文件"
    );
    ensure!(
        meta.len() > 0 && meta.len() <= MAX_LOCAL_IMAGE_BYTES,
        "图片文件过大（上限 15 MiB）"
    );
    profile::convert_avatar_file(path)
}

/// Native desktop system file picker (`kdialog` on SteamOS KDE or `zenity` on GNOME).
pub fn pick_image_via_system_dialog() -> Option<PathBuf> {
    let home = std::env::var("HOME").unwrap_or_else(|_| "/home/deck".to_owned());
    let start_dir = {
        let pics = PathBuf::from(&home).join("Pictures");
        if pics.is_dir() {
            pics.display().to_string()
        } else {
            home
        }
    };

    if let Ok(out) = Command::new("kdialog")
        .args([
            "--title",
            "选择 DeckShare 自定义头像图片",
            "--getopenfilename",
            &start_dir,
            "图片文件 (*.png *.jpg *.jpeg *.webp)",
        ])
        .output()
        && out.status.success()
    {
        let s = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        if !s.is_empty() {
            return Some(PathBuf::from(s));
        }
    }

    if let Ok(out) = Command::new("zenity")
        .args([
            "--file-selection",
            "--title=选择 DeckShare 自定义头像图片",
            "--file-filter=图片文件 | *.png *.jpg *.jpeg *.webp",
        ])
        .output()
        && out.status.success()
    {
        let s = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        if !s.is_empty() {
            return Some(PathBuf::from(s));
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn circular_mask_clears_all_four_corners_and_keeps_center_opaque() {
        let base = RgbaImage::from_pixel(112, 112, Rgba([20, 120, 220, 255]));
        let masked = mask_circle_rgba(&base, 112, Some([220, 222, 223, 255]), 2.5);
        assert_eq!(masked.dimensions(), (112, 112));
        for (x, y) in [(0, 0), (111, 0), (0, 111), (111, 111), (2, 2), (109, 109)] {
            assert_eq!(
                masked.get_pixel(x, y).0[3],
                0,
                "corner pixel ({x}, {y}) must be fully transparent so avatar never overflows"
            );
        }
        assert_eq!(masked.get_pixel(56, 56).0[3], 255);
    }

    #[test]
    fn parses_multiple_steam_accounts_with_most_recent_first() {
        let vdf = r#"
"users"
{
    "76561198000000001"
    {
        "AccountName"   "player_one"
        "PersonaName"   "Alpha"
        "MostRecent"    "0"
    }
    "76561198000000002"
    {
        "AccountName"   "player_two"
        "PersonaName"   "Beta"
        "MostRecent"    "1"
    }
}
"#;
        let list = parse_loginusers_vdf(vdf, Path::new("/nonexistent"));
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].steam_id64, "76561198000000002");
        assert_eq!(list[0].persona_name.as_deref(), Some("Beta"));
        assert!(list[0].most_recent);
        assert_eq!(list[1].steam_id64, "76561198000000001");
        assert_eq!(list[1].persona_name.as_deref(), Some("Alpha"));
    }
}
