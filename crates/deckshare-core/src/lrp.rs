//! LRP control protocol: room matching metadata, session setup, preview queries,
//! controller info, QoS feedback, and frame reference invalidation.
//! Note: LRP host signature verification is not implemented; connect only to trusted hosts.
use crate::{feedback::VirtualStyle, flat, profile, zstd_wire};
use anyhow::{Context, Result, ensure};
use serde::Serialize;

pub const MAX_CONTROL: usize = 4 * 1024 * 1024;
pub const CONTROL_DATA_PREFIX: usize = 0x4000;
pub const TRANSFER_HEADER_LEN: usize = 0x400;

#[derive(Debug, Clone, Serialize)]
pub struct MatchingInfo {
    pub app_id: String,
    pub variant: u8,
    pub control_port: u16,
    pub mode_flag: bool,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate: u32,
    pub audio_rate: u32,
    pub matching_id_bytes: usize,
    #[serde(skip)]
    pub scope: Option<[u8; 16]>,
    #[serde(skip)]
    pub host_user: [u8; 16],
    pub envelope_type: u8,
}

impl MatchingInfo {
    pub fn decode(app: &[u8]) -> Result<Self> {
        ensure!(
            app.len() > 68 && app[64..68] == [0x28, 0xb5, 0x2f, 0xfd],
            "not a signed Zstandard LRP advertisement"
        );
        let body = zstd_wire::decompress_bounded(&app[64..], 65536)?;
        let (kind, t) = flat::envelope(&body)?;
        ensure!(kind == 1, "not LRP matching information");
        let port = t.u16(2, 0)?;
        ensure!(port != 0, "missing control port");
        let raw_app_id = t.u64(5, 0)?;
        let app_id = format!("{raw_app_id:016X}");
        let variant = t.u8(6, 0)?;
        let mode_flag = (t.u8(9, 0)? & 0x10) != 0;
        let scope = match t.vector(0)? {
            Some(v) if v.len() == 16 => Some(v.try_into()?),
            _ => None,
        };
        Ok(Self {
            app_id,
            variant,
            control_port: port,
            mode_flag,
            width: t.u32(15, 0)?,
            height: t.u32(16, 0)?,
            fps: t.u32(17, 0)?,
            bitrate: t.u32(18, 0)?,
            audio_rate: t.u32(21, 0)?,
            matching_id_bytes: t.vector(0)?.map_or(0, <[u8]>::len),
            scope,
            host_user: t
                .inline(7)?
                .ok_or_else(|| anyhow::anyhow!("host user identifier missing"))?,
            envelope_type: kind,
        })
    }

    pub fn same_source(&self, other: &Self) -> bool {
        self.app_id == other.app_id
            && self.variant == other.variant
            && self.control_port == other.control_port
            && self.mode_flag == other.mode_flag
            && self.host_user == other.host_user
            && self.scope == other.scope
    }
}

pub struct ControlRecord {
    pub signature: [u8; 64],
    pub body: Vec<u8>,
}

#[derive(Default)]
pub struct ControlDecoder {
    buffer: Vec<u8>,
}

impl ControlDecoder {
    pub fn push(&mut self, data: &[u8]) -> Result<Vec<ControlRecord>> {
        ensure!(
            self.buffer.len() + data.len() <= MAX_CONTROL + 68,
            "control receive buffer exceeded"
        );
        self.buffer.extend_from_slice(data);
        let mut offset = 0;
        let mut out = Vec::new();
        while self.buffer.len() - offset >= 68 {
            let len = u32::from_be_bytes(self.buffer[offset..offset + 4].try_into()?) as usize;
            ensure!(
                len > 64 && len <= MAX_CONTROL + 64,
                "invalid control message length"
            );
            if self.buffer.len() - offset < 4 + len {
                break;
            }
            let signature = self.buffer[offset + 4..offset + 68].try_into()?;
            out.push(ControlRecord {
                signature,
                body: self.buffer[offset + 68..offset + 4 + len].to_vec(),
            });
            offset += 4 + len;
        }
        self.buffer.drain(..offset);
        Ok(out)
    }
}

pub fn frame_unsigned(body: &[u8]) -> Result<Vec<u8>> {
    ensure!(
        !body.is_empty() && body.len() <= MAX_CONTROL,
        "invalid control body"
    );
    let mut p = vec![0; 68];
    p[..4].copy_from_slice(&((body.len() + 64) as u32).to_be_bytes());
    p.extend_from_slice(body);
    Ok(p)
}

/// Read-only user profile query (envelope 2, request union 3). Works for host or guest user_ref.
pub fn user_profile_request(user_ref: &[u8; 16]) -> Result<Vec<u8>> {
    user_profile_request_with_serial(user_ref, 1)
}

/// Read-only user profile query with an explicit LRP transaction serial.
pub fn user_profile_request_with_serial(user_ref: &[u8; 16], serial: u16) -> Result<Vec<u8>> {
    ensure!(user_ref.iter().any(|&b| b != 0), "user reference is all zero");
    let mut b = Builder(vec![0; 4]);
    let root = b.table(16, &[8, 7, 12]);
    b.0[root + 7] = 2;
    let version = b.table(8, &[4]);
    b.0[version + 4..version + 8].copy_from_slice(&0x70000u32.to_le_bytes());
    b.pointer(root + 8, version);
    let req = b.table(16, &[8, 7, 12]);
    b.0[req + 7] = 3;
    b.pointer(root + 12, req);
    let tx = b.table(12, &[6, 8, 10]);
    for (o, v) in [(6, 1u16), (8, 4), (10, serial)] {
        b.0[tx + o..tx + o + 2].copy_from_slice(&v.to_le_bytes());
    }
    b.pointer(req + 8, tx);
    let payload = b.table(12, &[4, 8]);
    b.pointer(req + 12, payload);
    let mut nonce = [0; 32];
    getrandom::fill(&mut nonce).map_err(|_| anyhow::anyhow!("random source failed"))?;
    let p = b.vector(32, &nonce);
    b.pointer(payload + 4, p);
    let p = b.vector(1, user_ref);
    b.pointer(payload + 8, p);
    b.0[..4].copy_from_slice(&(root as u32).to_le_bytes());
    frame_unsigned(&b.0)
}

/// Alias matching NS2GameShare naming.
pub fn host_information_request(host_user: &[u8; 16]) -> Result<Vec<u8>> {
    user_profile_request(host_user)
}

/// Build the 128-byte application context used for read-only game info/cover queries.
pub fn build_application_context(app_id: u64) -> Result<[u8; 128]> {
    // Horizon OS 23.5.0 SystemUpdate version encoding: (23 << 26) | (5 << 20)
    build_application_context_with_version(app_id, 0x5C50_0000)
}

pub fn build_application_context_with_version(app_id: u64, fw_version: u32) -> Result<[u8; 128]> {
    let mut ctx = [0u8; 128];
    getrandom::fill(&mut ctx[0..8]).map_err(|_| anyhow::anyhow!("random source failed"))?;
    ctx[8..16].copy_from_slice(&app_id.to_le_bytes());
    ctx[16..23].copy_from_slice(b"zh-Hans");
    ctx[24..32].copy_from_slice(&0x0100_0000_0000_0816u64.to_le_bytes());
    ctx[32..36].copy_from_slice(&fw_version.to_le_bytes());
    Ok(ctx)
}

/// Read-only game control data & icon request (envelope 2, request union 2).
pub fn game_info_request(
    app_id: u64,
    variant: u8,
    application_context: &[u8; 128],
) -> Result<Vec<u8>> {
    game_info_request_with_serial(app_id, variant, application_context, 1)
}

/// Read-only game control data & icon request with an explicit LRP transaction serial.
pub fn game_info_request_with_serial(
    app_id: u64,
    variant: u8,
    application_context: &[u8; 128],
    serial: u16,
) -> Result<Vec<u8>> {
    let mut b = Builder(vec![0; 4]);
    let root = b.table(16, &[8, 7, 12]);
    b.0[root + 7] = 2;
    let version = b.table(8, &[4]);
    b.0[version + 4..version + 8].copy_from_slice(&0x70000u32.to_le_bytes());
    b.pointer(root + 8, version);
    let req = b.table(16, &[8, 7, 12]);
    b.0[req + 7] = 2;
    b.pointer(root + 12, req);
    let tx = b.table(12, &[6, 8, 10]);
    for (o, v) in [(6, 1u16), (8, 4), (10, serial)] {
        b.0[tx + o..tx + o + 2].copy_from_slice(&v.to_le_bytes());
    }
    b.pointer(req + 8, tx);
    let body = b.table_aligned(24, &[4, 8, 16, 20], 8);
    b.pointer(req + 12, body);
    let mut nonce = [0; 32];
    getrandom::fill(&mut nonce).map_err(|_| anyhow::anyhow!("random source failed"))?;
    let p = b.vector(32, &nonce);
    b.pointer(body + 4, p);
    b.0[body + 8..body + 16].copy_from_slice(&app_id.to_le_bytes());
    b.0[body + 16] = variant;
    let p = b.vector(128, application_context);
    b.pointer(body + 20, p);
    b.0[..4].copy_from_slice(&(root as u32).to_le_bytes());
    frame_unsigned(&b.0)
}

/// Build an initial session Connect request (envelope 2, request union 1) with custom avatar JPEG.
/// Returns `(framed_bytes, self_uid)`.
pub fn session_request_with_avatar(
    name: &str,
    avatar_jpeg: &[u8],
    feedback_port: u16,
    media_port: u16,
    width: u32,
    height: u32,
) -> Result<(Vec<u8>, [u8; 16])> {
    profile::validate_name(name)?;
    if !avatar_jpeg.is_empty() {
        profile::validate_avatar_jpeg(avatar_jpeg)?;
    }
    ensure!(
        feedback_port != 0 && media_port != 0 && feedback_port != media_port,
        "invalid session ports"
    );
    let mut b = Builder(vec![0; 4]);
    let root = b.table(16, &[8, 7, 12]);
    b.0[root + 7] = 2;
    let ver = b.table(8, &[4]);
    b.0[ver + 4..ver + 8].copy_from_slice(&0x70000u32.to_le_bytes());
    b.pointer(root + 8, ver);
    let req = b.table(16, &[8, 7, 12]);
    b.0[req + 7] = 1;
    b.pointer(root + 12, req);
    let header = b.table(12, &[6, 8, 10]);
    for (o, v) in [(6, 1u16), (8, 4), (10, 4)] {
        b.0[header + o..header + o + 2].copy_from_slice(&v.to_le_bytes());
    }
    b.pointer(req + 8, header);
    let payload = b.table(32, &[12, 6, 16, 8, 10, 20, 24, 28]);
    b.pointer(req + 12, payload);
    b.0[payload + 6..payload + 8].copy_from_slice(&1u16.to_le_bytes());
    b.0[payload + 8..payload + 10].copy_from_slice(&feedback_port.to_le_bytes());
    b.0[payload + 10..payload + 12].copy_from_slice(&media_port.to_le_bytes());
    b.0[payload + 16..payload + 20].copy_from_slice(&2u32.to_le_bytes());
    b.0[payload + 24..payload + 28].copy_from_slice(&0.01f32.to_le_bytes());
    let mut challenge = [0; 32];
    getrandom::fill(&mut challenge).map_err(|_| anyhow::anyhow!("random source failed"))?;
    let v = b.vector(32, &challenge);
    b.pointer(payload + 12, v);
    let profile_tbl = b.table(100, &[8, 28, 32, 4, 6, 96]);
    b.pointer(payload + 20, profile_tbl);
    let mut uid = [0; 16];
    getrandom::fill(&mut uid).map_err(|_| anyhow::anyhow!("random source failed"))?;
    b.0[profile_tbl + 8..profile_tbl + 24].copy_from_slice(&uid);
    b.0[profile_tbl + 32..profile_tbl + 37].fill(1);
    let mut display_name = name.as_bytes().to_vec();
    display_name.push(0);
    let v = b.vector(name.len() as u32, &display_name);
    b.pointer(profile_tbl + 28, v);
    if !avatar_jpeg.is_empty() {
        b.0[profile_tbl + 4..profile_tbl + 6]
            .copy_from_slice(&(profile::AVATAR_SIDE as u16).to_le_bytes());
        b.0[profile_tbl + 6..profile_tbl + 8]
            .copy_from_slice(&(profile::AVATAR_SIDE as u16).to_le_bytes());
    }
    let v = b.vector(avatar_jpeg.len() as u32, avatar_jpeg);
    b.pointer(profile_tbl + 96, v);
    let v = b.vector(2, &[0; 8]);
    b.pointer(payload + 28, v);
    for (i, (w, h)) in [(width, height), (width, height)].into_iter().enumerate() {
        let t = b.table(12, &[4, 8]);
        b.0[t + 4..t + 8].copy_from_slice(&w.to_le_bytes());
        b.0[t + 8..t + 12].copy_from_slice(&h.to_le_bytes());
        b.pointer(v + 4 + i * 4, t);
    }
    b.0[..4].copy_from_slice(&(root as u32).to_le_bytes());
    Ok((frame_unsigned(&b.0)?, uid))
}

pub fn session_request(
    name: &str,
    feedback_port: u16,
    media_port: u16,
    width: u32,
    height: u32,
) -> Result<Vec<u8>> {
    Ok(session_request_with_avatar(
        name,
        profile::DEFAULT_AVATAR_JPEG,
        feedback_port,
        media_port,
        width,
        height,
    )?
    .0)
}

pub struct SessionInfo {
    pub feedback_port: u16,
    pub ntp_port: u16,
    pub member_refs: Vec<[u8; 16]>,
}

impl SessionInfo {
    pub fn decode(t: flat::Table<'_>) -> Result<Self> {
        ensure!(!t.tables(1)?.is_empty(), "session node missing");
        let mut member_refs = Vec::new();
        if let Some(raw) = t.vector_stride(0, 16)? {
            for chunk in raw.chunks_exact(16) {
                let r: [u8; 16] = chunk.try_into()?;
                if r.iter().any(|&b| b != 0) && !member_refs.contains(&r) {
                    member_refs.push(r);
                }
            }
        }
        Ok(Self {
            feedback_port: t.u16(2, 0)?,
            ntp_port: t.u16(3, 0)?,
            member_refs,
        })
    }
}

/// Decoded user profile returned by an LRP subtype-3 response.
#[derive(Clone, Debug)]
pub struct DecodedUserProfile {
    pub user_ref: [u8; 16],
    pub name: String,
    pub avatar_jpeg: Vec<u8>,
}

/// Extract all decoded user profiles from an LRP subtype-3 response body (without 68B frame prefix).
pub fn parse_user_profiles_reply(body: &[u8]) -> Result<Vec<DecodedUserProfile>> {
    let (kind, msg) = flat::envelope(body)?;
    ensure!(kind == 3, "expected LRP response envelope (3), got {kind}");
    let header = msg.table(0)?.context("response header missing")?;
    let status = header.u16(3, 0)?;
    ensure!(status == 200, "profile query returned status {status}");
    ensure!(msg.u8(1, 0)? == 3, "expected profile response subtype 3");
    let resp_body = msg.table(2)?.context("profile response body missing")?;
    let profiles = resp_body.tables(0)?;
    let mut out = Vec::new();
    for tbl in profiles {
        let Some(uid) = tbl.inline::<16>(0)? else {
            continue;
        };
        if !uid.iter().any(|&b| b != 0) {
            continue;
        }
        let Some(name_bytes) = tbl.vector(1)? else {
            continue;
        };
        let name = std::str::from_utf8(name_bytes)
            .context("profile name is not valid UTF-8")?
            .trim_end_matches('\0')
            .to_owned();
        if profile::validate_name(&name).is_err() {
            continue;
        }
        let avatar = tbl.vector(5)?.unwrap_or_default().to_vec();
        ensure!(
            avatar.len() <= profile::MAX_AVATAR_BYTES,
            "profile avatar exceeds 40 KiB limit"
        );
        out.push(DecodedUserProfile {
            user_ref: uid,
            name,
            avatar_jpeg: avatar,
        });
    }
    Ok(out)
}

/// Extract the matching user profile from an LRP subtype-3 response body (without 68B frame prefix).
pub fn parse_user_profile_reply(body: &[u8], expected_ref: &[u8; 16]) -> Result<DecodedUserProfile> {
    let mut matched = None;
    for prof in parse_user_profiles_reply(body)? {
        if &prof.user_ref != expected_ref {
            continue;
        }
        ensure!(matched.is_none(), "ambiguous duplicate user profile in response");
        matched = Some(prof);
    }
    matched.context("requested user reference not found in response")
}

/// Decoded game cover JPEG and optional localized title from an LRP subtype-2 response.
#[derive(Clone, Debug)]
pub struct DecodedGameInfo {
    pub title: Option<String>,
    pub icon_jpeg: Vec<u8>,
}

fn extract_nacp_title(nacp: &[u8]) -> Option<String> {
    if nacp.len() < 0x3000 {
        return None;
    }
    // Prefer Simplified Chinese (14), Traditional Chinese (15), Japanese (2), American English (0), then any.
    let order = [14usize, 15, 2, 0, 1, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13];
    for idx in order {
        let start = idx * 0x300;
        let entry = &nacp[start..start + 0x200];
        let end = entry.iter().position(|&b| b == 0).unwrap_or(entry.len());
        if end == 0 {
            continue;
        }
        if let Ok(s) = std::str::from_utf8(&entry[..end]) {
            let trimmed = s.trim();
            if !trimmed.is_empty() && !trimmed.chars().any(char::is_control) {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

/// Extract game title (from NACP control data) and cover icon JPEG bytes from an LRP subtype-2 response.
pub fn parse_game_info_reply(
    body: &[u8],
    expected_context: Option<&[u8; 128]>,
) -> Result<DecodedGameInfo> {
    let (kind, msg) = flat::envelope(body)?;
    ensure!(kind == 3, "expected LRP response envelope (3), got {kind}");
    let header = msg.table(0)?.context("response header missing")?;
    let status = header.u16(3, 0)?;
    ensure!(status == 200, "game info query returned status {status}");
    ensure!(msg.u8(1, 0)? == 2, "expected game info response subtype 2");
    let resp_body = msg.table(2)?.context("game info response body missing")?;
    let blob = resp_body.vector(2)?.context("game info payload missing")?;
    ensure!(
        blob.len() > TRANSFER_HEADER_LEN + CONTROL_DATA_PREFIX,
        "game info payload too short"
    );
    if let Some(ctx) = expected_context {
        ensure!(
            &blob[64..192] == ctx.as_slice(),
            "game info response echoed a mismatched application_context"
        );
    }
    let ctrl_len = u64::from_le_bytes(blob[224..232].try_into()?) as usize;
    let icon_len = u64::from_le_bytes(blob[232..240].try_into()?) as usize;
    ensure!(
        ctrl_len == CONTROL_DATA_PREFIX && icon_len > 4,
        "unexpected game control/icon header lengths (ctrl={ctrl_len}, icon={icon_len})"
    );
    let ctrl_start = TRANSFER_HEADER_LEN;
    let icon_start = ctrl_start + ctrl_len;
    let icon_end = icon_start
        .checked_add(icon_len)
        .context("icon length overflow")?;
    ensure!(icon_end <= blob.len(), "game icon truncated");
    let title = extract_nacp_title(&blob[ctrl_start..icon_start]);
    Ok(DecodedGameInfo {
        title,
        icon_jpeg: blob[icon_start..icon_end].to_vec(),
    })
}

/// Extract game icon JPEG bytes from an LRP subtype-2 response body (without 68B frame prefix).
pub fn parse_game_icon_reply(
    body: &[u8],
    expected_context: Option<&[u8; 128]>,
) -> Result<Vec<u8>> {
    Ok(parse_game_info_reply(body, expected_context)?.icon_jpeg)
}

pub struct VideoStream {
    pub id: u32,
    pub width: u32,
    pub height: u32,
}

impl VideoStream {
    pub fn notice(message: flat::Table<'_>) -> Result<Option<Self>> {
        if message.u8(1, 0)? != 3 {
            return Ok(None);
        }
        let notice = message.table(2)?.context("stream notice missing")?;
        if notice.u8(0, 0)? != 1 {
            return Ok(None);
        }
        let id = u32::from_le_bytes(notice.inline::<4>(1)?.context("stream ID missing")?);
        let format = notice.table(2)?.context("video format missing")?;
        let (width, height) = (format.u32(0, 0)?, format.u32(1, 0)?);
        ensure!(
            (1..=8192).contains(&width) && (1..=8192).contains(&height),
            "invalid video dimensions"
        );
        Ok(Some(Self { id, width, height }))
    }
}

pub fn request_keyframe(session: u32, serial: u16) -> Result<Vec<u8>> {
    stream_command(session, 3, serial, |b| {
        let inner = b.table(8, &[4]);
        b.0[inner + 4..inner + 8].copy_from_slice(&session.to_le_bytes());
        inner
    })
}

pub fn qos(
    session: u32,
    serial: u16,
    flags: u8,
    capacity_bps: u32,
    error_bps: u32,
) -> Result<Vec<u8>> {
    stream_command(session, 6, serial, |b| {
        let inner = b.table(16, &[4, 8, 10, 12]);
        b.0[inner + 4..inner + 8].copy_from_slice(&session.to_le_bytes());
        b.0[inner + 8] = flags;
        for (offset, value) in [(10, capacity_bps), (12, error_bps)] {
            b.0[inner + offset..inner + offset + 2]
                .copy_from_slice(&((value >> 15).min(0x7fff) as u16).to_le_bytes());
        }
        inner
    })
}

pub fn invalidate(session: u32, serial: u16, first: u64, last: u64) -> Result<Vec<u8>> {
    ensure!(first <= last, "invalid missing-frame interval");
    stream_command(session, 3, serial, |b| {
        let inner = b.table_aligned(32, &[4, 8, 16, 24], 8);
        b.0[inner + 4..inner + 8].copy_from_slice(&session.to_le_bytes());
        b.0[inner + 8..inner + 16].copy_from_slice(&first.to_le_bytes());
        b.0[inner + 16..inner + 24].copy_from_slice(&last.to_le_bytes());
        inner
    })
}

fn stream_command(
    session: u32,
    kind: u8,
    serial: u16,
    payload: impl FnOnce(&mut Builder) -> usize,
) -> Result<Vec<u8>> {
    let mut b = Builder(vec![0; 4]);
    let root = b.table(16, &[8, 7, 12]);
    b.0[root + 7] = 4;
    let ver = b.table(8, &[4]);
    b.0[ver + 4..ver + 8].copy_from_slice(&0x70000u32.to_le_bytes());
    b.pointer(root + 8, ver);
    let message = b.table(16, &[8, 7, 12]);
    b.0[message + 7] = 4;
    b.pointer(root + 12, message);
    let header = b.table(12, &[6, 8, 10]);
    for (o, v) in [(6, 2u16), (8, 2), (10, serial)] {
        b.0[header + o..header + o + 2].copy_from_slice(&v.to_le_bytes());
    }
    b.pointer(message + 8, header);
    let command = b.table(16, &[8, 7, 12]);
    b.0[command + 7] = kind;
    b.0[command + 8..command + 12].copy_from_slice(&session.to_le_bytes());
    b.pointer(message + 12, command);
    let inner = payload(&mut b);
    b.pointer(command + 12, inner);
    b.0[..4].copy_from_slice(&(root as u32).to_le_bytes());
    frame_unsigned(&b.0)
}

/// Build an LRP controller info notice for the specified virtual controller style and RGBA colors.
/// Default colors match the hardware-verified JoyDual gray profile.
pub fn controller_info_custom(style: VirtualStyle, colors: [u32; 4]) -> Result<Vec<u8>> {
    let mut b = Builder(vec![0; 4]);
    let root = b.table(16, &[8, 7, 12]);
    b.0[root + 7] = 4;
    let ver = b.table(8, &[4]);
    b.0[ver + 4..ver + 8].copy_from_slice(&0x70000u32.to_le_bytes());
    b.pointer(root + 8, ver);
    let message = b.table(16, &[8, 7, 12]);
    b.0[message + 7] = 6;
    b.pointer(root + 12, message);
    let header = b.table(12, &[6, 8, 10]);
    for (o, v) in [(6, 1u16), (8, 4), (10, 2)] {
        b.0[header + o..header + o + 2].copy_from_slice(&v.to_le_bytes());
    }
    b.pointer(message + 8, header);
    let body = b.table(20, &[4, 8, 12, 16]);
    b.0[body + 8..body + 12].copy_from_slice(&style.as_u32().to_le_bytes());
    b.pointer(message + 12, body);
    let color_bytes: Vec<u8> = colors.into_iter().flat_map(u32::to_le_bytes).collect();
    let colors_vec = b.vector(4, &color_bytes);
    b.pointer(body + 16, colors_vec);
    b.0[..4].copy_from_slice(&(root as u32).to_le_bytes());
    frame_unsigned(&b.0)
}

pub fn controller_info() -> Result<Vec<u8>> {
    controller_info_custom(
        VirtualStyle::JoyDual,
        [0x404040ff, 0x202020ff, 0x404040ff, 0x202020ff],
    )
}

struct Builder(Vec<u8>);
impl Builder {
    fn align(&mut self) {
        while !self.0.len().is_multiple_of(4) {
            self.0.push(0)
        }
    }
    fn table(&mut self, len: u16, fields: &[u16]) -> usize {
        self.table_aligned(len, fields, 4)
    }
    fn table_aligned(&mut self, len: u16, fields: &[u16], alignment: usize) -> usize {
        self.align();
        let vt = self.0.len();
        self.0
            .extend_from_slice(&((4 + fields.len() * 2) as u16).to_le_bytes());
        self.0.extend_from_slice(&len.to_le_bytes());
        for f in fields {
            self.0.extend_from_slice(&f.to_le_bytes());
        }
        self.align();
        while !self.0.len().is_multiple_of(alignment) {
            self.0.push(0);
        }
        let p = self.0.len();
        self.0.resize(p + len as usize, 0);
        self.0[p..p + 4].copy_from_slice(&((p - vt) as i32).to_le_bytes());
        p
    }
    fn pointer(&mut self, at: usize, target: usize) {
        self.0[at..at + 4].copy_from_slice(&((target - at) as u32).to_le_bytes());
    }
    fn vector(&mut self, count: u32, data: &[u8]) -> usize {
        self.align();
        let p = self.0.len();
        self.0.extend_from_slice(&count.to_le_bytes());
        self.0.extend_from_slice(data);
        p
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_name_and_avatar_are_serialized() {
        let name = "DeckPlayer";
        let (bytes, uid) = session_request_with_avatar(
            name,
            profile::DEFAULT_AVATAR_JPEG,
            51000,
            51001,
            960,
            540,
        )
        .unwrap();
        assert_eq!(uid.len(), 16);
        let mut decoder = ControlDecoder::default();
        let records = decoder.push(&bytes).unwrap();
        let (_, request) = flat::envelope(&records[0].body).unwrap();
        let prof = request
            .table(2)
            .unwrap()
            .unwrap()
            .table(5)
            .unwrap()
            .unwrap();
        assert_eq!(prof.vector(1).unwrap().unwrap(), name.as_bytes());
        assert_eq!(prof.u16(3, 0).unwrap(), 180);
        assert_eq!(prof.u16(4, 0).unwrap(), 180);
        let icon = prof.vector(5).unwrap().unwrap();
        assert_eq!(icon, profile::DEFAULT_AVATAR_JPEG);
    }

    #[test]
    fn captured_notice_supplies_host_stream_id() {
        let bytes = crate::ldn::unhex(concat!(
            "04000000deffffff000000041000000020000000000006000a0004000600000000000700",
            "00000a001200080007000c000a00000000000003440000001000000000000a001000070008",
            "000c000a00000000000001785634120c00000008000e000400080008000000660400007602",
            "000000000a000c00060008000a000a0000000000010001000200"
        ))
        .unwrap();
        let (kind, message) = flat::envelope(&bytes).unwrap();
        assert_eq!(kind, 4);
        let stream = VideoStream::notice(message).unwrap().unwrap();
        assert_eq!(
            (stream.id, stream.width, stream.height),
            (0x12345678, 1126, 630)
        );
    }

    #[test]
    fn custom_controller_info_encodes_style_and_colors() {
        let frame = controller_info_custom(
            VirtualStyle::Pro,
            [0x112233ff, 0x445566ff, 0x778899ff, 0xaabbccff],
        )
        .unwrap();
        let mut d = ControlDecoder::default();
        let recs = d.push(&frame).unwrap();
        let (kind, msg) = flat::envelope(&recs[0].body).unwrap();
        assert_eq!(kind, 4);
        assert_eq!(msg.u8(1, 0).unwrap(), 6);
        let body = msg.table(2).unwrap().unwrap();
        assert_eq!(body.u32(1, 0).unwrap(), 1);
    }

    #[test]
    fn parses_game_info_reply_cover_and_nacp_title() {
        let app_id = 0x0400_CB30_24EF_8000u64;
        let ctx = build_application_context(app_id).unwrap();
        let icon = profile::DEFAULT_AVATAR_JPEG;

        let mut blob = vec![0u8; TRANSFER_HEADER_LEN + CONTROL_DATA_PREFIX + icon.len()];
        blob[64..192].copy_from_slice(&ctx);
        blob[224..232].copy_from_slice(&(CONTROL_DATA_PREFIX as u64).to_le_bytes());
        blob[232..240].copy_from_slice(&(icon.len() as u64).to_le_bytes());
        let zh_title = "胡闹厨房！2";
        let zh_off = TRANSFER_HEADER_LEN + 14 * 0x300;
        blob[zh_off..zh_off + zh_title.len()].copy_from_slice(zh_title.as_bytes());
        blob[TRANSFER_HEADER_LEN + CONTROL_DATA_PREFIX..].copy_from_slice(icon);

        let mut b = Builder(vec![0; 4]);
        let root = b.table(16, &[0, 7, 12]);
        b.0[root + 7] = 3;
        let msg = b.table(16, &[8, 7, 12]);
        b.0[msg + 7] = 2;
        b.pointer(root + 12, msg);
        let header = b.table(12, &[0, 0, 0, 6]);
        b.0[header + 6..header + 8].copy_from_slice(&200u16.to_le_bytes());
        b.pointer(msg + 8, header);
        let body = b.table_aligned(24, &[8, 16, 20], 8);
        b.0[body + 8..body + 16].copy_from_slice(&app_id.to_le_bytes());
        b.0[body + 16] = 0;
        let vec_p = b.vector(blob.len() as u32, &blob);
        b.pointer(body + 20, vec_p);
        b.pointer(msg + 12, body);
        b.0[..4].copy_from_slice(&(root as u32).to_le_bytes());

        let parsed = parse_game_info_reply(&b.0, Some(&ctx)).unwrap();
        assert_eq!(parsed.title.as_deref(), Some(zh_title));
        assert_eq!(parsed.icon_jpeg, icon);
    }
}
