//! Anti-aliased circular avatar rendering, built-in presets, and local image discovery.
//!
//! Slint's `renderer-software` does not clip child rectangles to circular `border-radius`,
//! so every avatar (self, Switch 2 host, joined members, and presets) is rendered into an
//! RGBA pixel buffer with a true sub-pixel anti-aliased circular alpha mask in Rust.
use anyhow::{Context, Result, ensure};
use deckshare_core::profile::{self, AVATAR_SIDE, DEFAULT_AVATAR_JPEG};
use image::{ImageBuffer, Rgba, RgbaImage, imageops::FilterType};
use slint::{Image, Rgba8Pixel, SharedPixelBuffer};
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::SystemTime,
};

#[derive(Clone, Debug, Default)]
pub struct SteamAccountProfile {
    pub persona_name: Option<String>,
    pub avatar_path: Option<PathBuf>,
}

/// Read the active Steam user's PersonaName and locally cached avatar PNG from
/// `~/.local/share/Steam/config/loginusers.vdf` and `config/avatarcache/<id>.png`.
pub fn discover_local_steam_profile() -> Option<SteamAccountProfile> {
    let home = std::env::var_os("HOME").filter(|v| !v.is_empty())?;
    let steam_cfg = PathBuf::from(home).join(".local/share/Steam/config");
    let vdf = fs::read_to_string(steam_cfg.join("loginusers.vdf")).ok()?;

    let mut current_id: Option<String> = None;
    let mut current_name: Option<String> = None;
    let mut current_recent = false;
    let mut best: Option<(bool, String, Option<String>)> = None;

    for raw_line in vdf.lines() {
        let line = raw_line.trim();
        let parts: Vec<&str> = line
            .split('"')
            .enumerate()
            .filter_map(|(i, s)| if i % 2 == 1 { Some(s) } else { None })
            .collect();
        if parts.len() == 1 && parts[0].len() == 17 && parts[0].chars().all(|c| c.is_ascii_digit())
        {
            if let Some(id) = current_id.take() {
                if current_recent || best.is_none() {
                    best = Some((current_recent, id, current_name.take()));
                }
            }
            current_id = Some(parts[0].to_owned());
            current_name = None;
            current_recent = false;
        } else if parts.len() >= 2 && current_id.is_some() {
            if parts[0].eq_ignore_ascii_case("PersonaName") {
                current_name = Some(parts[1].to_owned());
            } else if parts[0].eq_ignore_ascii_case("MostRecent") && parts[1] == "1" {
                current_recent = true;
            }
        }
    }
    if let Some(id) = current_id {
        if current_recent || best.is_none() {
            best = Some((current_recent, id, current_name));
        }
    }

    let (_, steam_id64, persona_name) = best?;
    let av_path = steam_cfg
        .join("avatarcache")
        .join(format!("{steam_id64}.png"));
    let avatar_path = av_path.is_file().then_some(av_path);
    Some(SteamAccountProfile {
        persona_name,
        avatar_path,
    })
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

const MAX_LOCAL_IMAGE_BYTES: u64 = 15 * 1024 * 1024;

#[derive(Clone, Copy, Debug)]
pub struct AvatarPreset {
    pub label: &'static str,
    pub bg_top: [u8; 3],
    pub bg_bottom: [u8; 3],
    pub accent: [u8; 3],
    pub icon_kind: u8,
}

pub const AVATAR_PRESETS: [AvatarPreset; 8] = [
    AvatarPreset {
        label: "蒸汽蓝",
        bg_top: [0x1a, 0x9f, 0xff],
        bg_bottom: [0x0f, 0x4c, 0x81],
        accent: [0xff, 0xff, 0xff],
        icon_kind: 0,
    },
    AvatarPreset {
        label: "主机红",
        bg_top: [0xe6, 0x00, 0x12],
        bg_bottom: [0x99, 0x1b, 0x1b],
        accent: [0xff, 0xff, 0xff],
        icon_kind: 1,
    },
    AvatarPreset {
        label: "活力青",
        bg_top: [0x06, 0xb6, 0xd4],
        bg_bottom: [0x0f, 0x76, 0x6e],
        accent: [0xfe, 0xf9, 0xc3],
        icon_kind: 2,
    },
    AvatarPreset {
        label: "勇者金",
        bg_top: [0xf5, 0x9e, 0x0b],
        bg_bottom: [0x15, 0x80, 0x3d],
        accent: [0xff, 0xfb, 0xeb],
        icon_kind: 0,
    },
    AvatarPreset {
        label: "星云紫",
        bg_top: [0x8b, 0x5c, 0xf6],
        bg_bottom: [0x31, 0x2e, 0x81],
        accent: [0xf3, 0xe8, 0xff],
        icon_kind: 1,
    },
    AvatarPreset {
        label: "日落橙",
        bg_top: [0xf9, 0x73, 0x16],
        bg_bottom: [0x9a, 0x34, 0x12],
        accent: [0xff, 0xf7, 0xed],
        icon_kind: 2,
    },
    AvatarPreset {
        label: "森屿绿",
        bg_top: [0x22, 0xc5, 0x5e],
        bg_bottom: [0x16, 0x65, 0x34],
        accent: [0xf0, 0xfd, 0xf4],
        icon_kind: 0,
    },
    AvatarPreset {
        label: "经典灰",
        bg_top: [0x52, 0x58, 0x66],
        bg_bottom: [0x23, 0x26, 0x2e],
        accent: [0xe5, 0xe7, 0xeb],
        icon_kind: 1,
    },
];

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
    let outer_r = (size as f32) * 0.5 - 0.5;
    let inner_ring_r = (outer_r - ring_width_px.max(0.0)).max(0.0);

    for y in 0..size {
        for x in 0..size {
            let dx = x as f32 - center;
            let dy = y as f32 - center;
            let dist = (dx * dx + dy * dy).sqrt();

            // Smooth 1px anti-aliased outer edge
            let outer_cov = (outer_r + 0.5 - dist).clamp(0.0, 1.0);
            if outer_cov <= 0.0 {
                out.put_pixel(x, y, Rgba([0, 0, 0, 0]));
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

/// Render a clean geometric user-silhouette RGBA image (used for presets and loading fallback).
pub fn render_silhouette_rgba(
    bg_top: [u8; 3],
    bg_bottom: [u8; 3],
    accent: [u8; 3],
    size_px: u32,
    icon_kind: u8,
) -> RgbaImage {
    let size = size_px.max(16);
    let mut img: RgbaImage = ImageBuffer::new(size, size);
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
            let dx = (fx - cx) / fsize;
            let dy = (fy - fsize * 0.5) / fsize;

            // Soft radial highlight at top-left
            let hl_dist = ((dx + 0.18).powi(2) + (dy + 0.22).powi(2)).sqrt();
            let hl = (0.35 - hl_dist).max(0.0) * 0.65;

            let mut r = (bg_r + hl * 85.0).min(255.0);
            let mut g = (bg_g + hl * 85.0).min(255.0);
            let mut b = (bg_b + hl * 85.0).min(255.0);

            // Clean centered silhouette (head + shoulders) or emblem variant
            let glyph_cov = match icon_kind % 3 {
                // Classic user bust (head + rounded shoulders)
                0 => {
                    let head_d = ((fx - cx).powi(2) + (fy - fsize * 0.37).powi(2)).sqrt();
                    let head_r = fsize * 0.175;
                    let head_c = (head_r + 0.7 - head_d).clamp(0.0, 1.0);

                    let sh_dx = (fx - cx) / (fsize * 0.31);
                    let sh_dy = (fy - fsize * 0.84) / (fsize * 0.27);
                    let sh_d = (sh_dx * sh_dx + sh_dy * sh_dy).sqrt();
                    let sh_c = ((1.0 - sh_d) * fsize * 0.22).clamp(0.0, 1.0);

                    head_c.max(sh_c)
                }
                // Stylized gamepad silhouette
                1 => {
                    let body_dx = (fx - cx).abs() - fsize * 0.13;
                    let body_dy = (fy - fsize * 0.50).abs() - fsize * 0.08;
                    let box_d = (body_dx.max(0.0).powi(2) + body_dy.max(0.0).powi(2)).sqrt()
                        + body_dx.max(body_dy).min(0.0)
                        - fsize * 0.09;
                    let body_c = (0.8 - box_d).clamp(0.0, 1.0);

                    let l_grip = ((fx - fsize * 0.34).powi(2) + (fy - fsize * 0.58).powi(2)).sqrt();
                    let r_grip = ((fx - fsize * 0.66).powi(2) + (fy - fsize * 0.58).powi(2)).sqrt();
                    let grip_r = fsize * 0.115;
                    let g_c = (grip_r + 0.7 - l_grip.min(r_grip)).clamp(0.0, 1.0);

                    // Two subtle dark button cutouts
                    let l_btn = ((fx - fsize * 0.38).powi(2) + (fy - fsize * 0.48).powi(2)).sqrt();
                    let r_btn = ((fx - fsize * 0.62).powi(2) + (fy - fsize * 0.48).powi(2)).sqrt();
                    let cut = (fsize * 0.042 + 0.5 - l_btn.min(r_btn)).clamp(0.0, 1.0);

                    (body_c.max(g_c) * (1.0 - cut * 0.75)).clamp(0.0, 1.0)
                }
                // Crisp smiling star / badge
                _ => {
                    let outer_d = ((fx - cx).powi(2) + (fy - fsize * 0.48).powi(2)).sqrt();
                    let ring_c = (1.0 - ((outer_d - fsize * 0.24).abs() - fsize * 0.042) * 1.4)
                        .clamp(0.0, 1.0);
                    let core_c = (fsize * 0.11 + 0.7 - outer_d).clamp(0.0, 1.0);
                    ring_c.max(core_c)
                }
            };

            if glyph_cov > 0.0 {
                let alpha = glyph_cov * 0.94;
                r = r * (1.0 - alpha) + accent[0] as f32 * alpha;
                g = g * (1.0 - alpha) + accent[1] as f32 * alpha;
                b = b * (1.0 - alpha) + accent[2] as f32 * alpha;
            }

            img.put_pixel(x, y, Rgba([r as u8, g as u8, b as u8, 255]));
        }
    }

    img
}

pub fn circular_placeholder_image(
    bg_top: [u8; 3],
    bg_bottom: [u8; 3],
    size_px: u32,
    ring_rgba: Option<[u8; 4]>,
) -> Image {
    let base = render_silhouette_rgba(bg_top, bg_bottom, [255, 255, 255], size_px, 0);
    let ring_w = if ring_rgba.is_some() {
        (size_px as f32 * 0.038).clamp(1.5, 3.0)
    } else {
        0.0
    };
    let masked = mask_circle_rgba(&base, size_px, ring_rgba, ring_w);
    rgba_to_slint_image(&masked)
}

pub fn circular_preset_image(preset: &AvatarPreset, size_px: u32, ring_rgba: Option<[u8; 4]>) -> Image {
    let base = render_silhouette_rgba(
        preset.bg_top,
        preset.bg_bottom,
        preset.accent,
        size_px,
        preset.icon_kind,
    );
    let ring_w = if ring_rgba.is_some() {
        (size_px as f32 * 0.038).clamp(1.5, 3.0)
    } else {
        0.0
    };
    let masked = mask_circle_rgba(&base, size_px, ring_rgba, ring_w);
    rgba_to_slint_image(&masked)
}

/// Encode a built-in preset into a valid 180x180 Switch 2 GameShare avatar JPEG (<= 40 KiB).
pub fn preset_to_avatar_jpeg(preset: &AvatarPreset) -> Result<Vec<u8>> {
    let rgba = render_silhouette_rgba(
        preset.bg_top,
        preset.bg_bottom,
        preset.accent,
        AVATAR_SIDE,
        preset.icon_kind,
    );
    let mut png_buf = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(rgba)
        .write_to(&mut png_buf, image::ImageFormat::Png)
        .context("failed to encode preset avatar PNG")?;
    profile::convert_avatar_bytes(&png_buf.into_inner())
}

/// Load the user's current circular avatar (`~/.config/deckshare/avatar.jpg`,
/// falling back to the local Steam account avatar PNG if present, then default JPEG).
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
    if let Some(steam_prof) = discover_local_steam_profile()
        && let Some(av_path) = &steam_prof.avatar_path
        && let Some(img) = circular_image_from_path(av_path, size_px, ring_rgba)
    {
        return img;
    }
    circular_image_from_bytes(DEFAULT_AVATAR_JPEG, size_px, ring_rgba).unwrap_or_else(|| {
        circular_placeholder_image([0x1a, 0x9f, 0xff], [0x0f, 0x4c, 0x81], size_px, ring_rgba)
    })
}

/// Validate a square/non-square user image path and convert it into a 180x180 GameShare JPEG.
pub fn convert_local_image_to_avatar_jpeg(path: &Path) -> Result<Vec<u8>> {
    let meta = fs::symlink_metadata(path)
        .with_context(|| format!("cannot inspect {}", path.display()))?;
    ensure!(
        !meta.file_type().is_symlink() && meta.is_file(),
        "avatar source must be a regular image file"
    );
    ensure!(
        meta.len() > 0 && meta.len() <= MAX_LOCAL_IMAGE_BYTES,
        "image file size is too large (max 15 MiB)"
    );
    profile::convert_avatar_file(path)
}

#[derive(Clone, Debug)]
pub enum AvatarCandidateSource {
    LocalFile(PathBuf),
    Preset(usize),
}

#[derive(Clone, Debug)]
pub struct AvatarCandidate {
    pub label: String,
    pub sublabel: String,
    pub source: AvatarCandidateSource,
}

fn is_supported_image_ext(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "png" | "jpg" | "jpeg" | "webp"
    )
}

/// Scan user image directories (`~/Pictures`, `~/Downloads`, `~/Desktop`) and combine
/// with built-in presets into a clean 8-slot picker list (controller 4x2 grid).
pub fn collect_avatar_candidates() -> Vec<AvatarCandidate> {
    let mut local_files: Vec<(SystemTime, PathBuf, &'static str)> = Vec::new();
    if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        let home_path = PathBuf::from(home);
        for (rel, folder_label) in [
            ("Pictures", "图片"),
            ("Downloads", "下载"),
            ("Desktop", "桌面"),
        ] {
            let dir = home_path.join(rel);
            let Ok(entries) = fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if !is_supported_image_ext(&path) {
                    continue;
                }
                let Ok(meta) = fs::symlink_metadata(&path) else {
                    continue;
                };
                if meta.file_type().is_symlink()
                    || !meta.is_file()
                    || meta.len() == 0
                    || meta.len() > MAX_LOCAL_IMAGE_BYTES
                {
                    continue;
                }
                let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
                local_files.push((mtime, path, folder_label));
            }
        }
    }

    local_files.sort_by(|a, b| b.0.cmp(&a.0));

    let mut out = Vec::with_capacity(8);
    // Slot 0: local Steam Deck account avatar (if available)
    if let Some(steam_prof) = discover_local_steam_profile()
        && let Some(av_path) = steam_prof.avatar_path
    {
        out.push(AvatarCandidate {
            label: "Steam 头像".to_owned(),
            sublabel: steam_prof
                .persona_name
                .unwrap_or_else(|| "Steam 账号".to_owned())
                .chars()
                .take(10)
                .collect(),
            source: AvatarCandidateSource::LocalFile(av_path),
        });
    }
    // Include up to 3 more recent valid local images so user's own pictures are right at the top.
    for (_, path, folder_label) in local_files.into_iter() {
        if out.len() >= 4 {
            break;
        }
        // Quick decode check so broken files don't occupy a slot.
        if let Ok(raw) = fs::read(&path)
            && image::load_from_memory(&raw).is_ok()
        {
            let stem = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("本地图片")
                .chars()
                .take(12)
                .collect::<String>();
            out.push(AvatarCandidate {
                label: stem,
                sublabel: folder_label.to_owned(),
                source: AvatarCandidateSource::LocalFile(path),
            });
        }
    }

    // Fill remaining slots up to 8 with built-in presets (always at least 4 presets visible).
    for (idx, preset) in AVATAR_PRESETS.iter().enumerate() {
        if out.len() >= 8 {
            break;
        }
        out.push(AvatarCandidate {
            label: preset.label.to_owned(),
            sublabel: "内置预设".to_owned(),
            source: AvatarCandidateSource::Preset(idx),
        });
    }

    out
}

pub fn render_candidate_preview(candidate: &AvatarCandidate, size_px: u32) -> Image {
    let ring = Some([0xdc, 0xde, 0xdf, 0xff]);
    match &candidate.source {
        AvatarCandidateSource::LocalFile(path) => circular_image_from_path(path, size_px, ring)
            .unwrap_or_else(|| {
                circular_placeholder_image([0x52, 0x58, 0x66], [0x23, 0x26, 0x2e], size_px, ring)
            }),
        AvatarCandidateSource::Preset(idx) => {
            let preset = &AVATAR_PRESETS[(*idx).min(AVATAR_PRESETS.len() - 1)];
            circular_preset_image(preset, size_px, ring)
        }
    }
}

/// Optional desktop file picker (`kdialog` on SteamOS KDE or `zenity` on GNOME).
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

    if let Ok(out) = std::process::Command::new("kdialog")
        .args([
            "--title",
            "选择 DeckShare 头像图片",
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

    if let Ok(out) = std::process::Command::new("zenity")
        .args([
            "--file-selection",
            "--title=选择 DeckShare 头像图片",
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
        let base = render_silhouette_rgba([220, 40, 40], [120, 20, 20], [255, 255, 255], 112, 0);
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
    fn all_presets_encode_to_valid_gameshare_jpegs() {
        for preset in &AVATAR_PRESETS {
            let jpeg = preset_to_avatar_jpeg(preset).unwrap();
            assert_eq!(profile::validate_avatar_jpeg(&jpeg).unwrap(), (180, 180));
            assert!(jpeg.len() <= profile::MAX_AVATAR_BYTES);
        }
    }
}
