//! Low-latency video (H.264 Annex B) and audio (Ogg/Opus) playback via ffplay/ffmpeg.
use anyhow::{Context, Result, ensure};
use deckshare_core::lsp::MediaUnit;
use std::{
    io::{self, Write},
    process::{Child, ChildStdin, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

pub struct VideoPlayer {
    child: Child,
}

impl VideoPlayer {
    pub fn spawn(headless: bool, live: bool, window_title: Option<&str>) -> Result<(Self, ChildStdin)> {
        let mut cmd = if headless {
            let mut c = Command::new("ffmpeg");
            c.args([
                "-nostdin",
                "-xerror",
                "-abort_on",
                "empty_output",
                "-f",
                "h264",
                "-i",
                "pipe:0",
                "-f",
                "null",
                "-",
            ]);
            c
        } else {
            let mut c = Command::new("ffplay");
            c.args([
                "-autoexit",
                "-framedrop",
                "-flags",
                "low_delay",
                "-probesize",
                "32768",
                "-analyzeduration",
                "0",
            ]);
            if let Some(title) = window_title {
                c.args(["-window_title", title]);
            }
            if live {
                c.args(["-fflags", "nobuffer", "-threads", "1", "-vf", "setpts=0"]);
            }
            c.args(["-f", "h264", "-i", "pipe:0"]);
            c
        };
        let mut child = cmd
            .args(["-loglevel", "error"])
            .stdin(Stdio::piped())
            .spawn()
            .context("failed to start ffmpeg/ffplay for video playback")?;
        let stdin = child.stdin.take().context("video player stdin missing")?;
        Ok((Self { child }, stdin))
    }

    pub fn is_running(&mut self) -> Result<bool> {
        Ok(self.child.try_wait()?.is_none())
    }

    pub fn finish(&mut self) -> Result<()> {
        let status = self.child.wait()?;
        ensure!(status.success(), "media decoder exited with {status}");
        Ok(())
    }

    /// Bounded live teardown so ffplay never stalls helper cleanup on exit.
    pub fn finish_live(&mut self, headless: bool) -> Result<()> {
        if headless {
            return self.finish();
        }
        let deadline = Instant::now() + Duration::from_millis(1500);
        while self.child.try_wait()?.is_none() {
            if Instant::now() >= deadline {
                tracing::warn!("live ffplay did not drain after EOF; terminating player");
                let _ = self.child.kill();
                let _ = self.child.wait();
                return Ok(());
            }
            thread::sleep(Duration::from_millis(20));
        }
        self.finish()
    }
}

impl Drop for VideoPlayer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Wrap raw 48 kHz stereo Opus packets into Ogg pages for streaming to ffplay/ffmpeg.
pub fn write_ogg_page(pipe: &mut impl Write, index: u32, samples: u64, data: &[u8]) -> io::Result<()> {
    let mut page = b"OggS\0\0".to_vec();
    if index == 0 {
        page[5] = 2;
    }
    page.extend(samples.to_le_bytes());
    page.extend(1u32.to_le_bytes());
    page.extend(index.to_le_bytes());
    page.extend([0; 4]);
    page.push((data.len() / 255 + 1) as u8);
    page.extend(std::iter::repeat_n(255, data.len() / 255));
    page.push((data.len() % 255) as u8);
    page.extend(data);
    let mut crc = 0u32;
    for &b in &page {
        crc ^= u32::from(b) << 24;
        for _ in 0..8 {
            crc = (crc << 1) ^ if crc >> 31 == 1 { 0x04c11db7 } else { 0 };
        }
    }
    page[22..26].copy_from_slice(&crc.to_le_bytes());
    pipe.write_all(&page)
}

pub fn run_audio_worker(rx: mpsc::Receiver<MediaUnit>, headless: bool) -> Result<()> {
    let muted = Arc::new(AtomicBool::new(false));
    let pid_slot = Arc::new(AtomicU32::new(0));
    run_audio_worker_controlled(rx, headless, muted, pid_slot)
}

/// Stream Ogg/Opus packets to `ffplay`/`ffmpeg` while honoring live mute toggling
/// and recording the spawned player PID for optional PipeWire per-PID mute control.
pub fn run_audio_worker_controlled(
    rx: mpsc::Receiver<MediaUnit>,
    headless: bool,
    muted: Arc<AtomicBool>,
    audio_pid_slot: Arc<AtomicU32>,
) -> Result<()> {
    const OPUS_STEREO_SILENCE_20MS: &[u8] = &[0xFC, 0xFF, 0xFE];

    let Ok(first) = rx.recv() else {
        return Ok(());
    };
    let mut cmd = Command::new(if headless { "ffmpeg" } else { "ffplay" });
    if headless {
        cmd.args(["-nostdin", "-xerror", "-abort_on", "empty_output"]);
    } else {
        cmd.args(["-nodisp", "-autoexit", "-fflags", "nobuffer"]);
    }
    cmd.args([
        "-loglevel",
        "error",
        "-probesize",
        "2048",
        "-analyzeduration",
        "1",
        "-f",
        "ogg",
        "-i",
        "pipe:0",
    ]);
    if headless {
        cmd.args(["-f", "null", "-"]);
    }
    let mut child = cmd
        .stdin(Stdio::piped())
        .spawn()
        .context("failed to start ffmpeg/ffplay for audio playback")?;
    audio_pid_slot.store(child.id(), Ordering::Relaxed);
    let mut pipe = child.stdin.take().context("audio player stdin missing")?;
    let mut player = VideoPlayer { child };

    write_ogg_page(&mut pipe, 0, 0, b"OpusHead\x01\x02\0\0\x80\xbb\0\0\0\0\0")?;
    write_ogg_page(&mut pipe, 1, 0, b"OpusTags\0\0\0\0\0\0\0\0")?;

    let mut samples = 0u64;
    for (i, packet) in std::iter::once(first).chain(rx).enumerate() {
        let bytes = packet.payload;
        ensure!(
            (9..=1283).contains(&bytes.len())
                && u32::from_be_bytes(bytes[..4].try_into()?) as usize == bytes.len() - 8,
            "invalid GameShare audio wrapper length"
        );
        let opus = &bytes[8..];
        let config = opus[0] >> 3;
        let per_frame = match config {
            0..=11 => [480u64, 960, 1920, 2880][usize::from(config % 4)],
            12..=15 => 480 << (config % 2),
            _ => 120 << (config % 4),
        };
        let frames = match opus[0] & 3 {
            0 => 1,
            3 => u64::from(*opus.get(1).context("missing Opus frame count")? & 63),
            _ => 2,
        };
        let duration = frames * per_frame;
        ensure!(
            (1..=5760).contains(&duration),
            "invalid Opus frame duration"
        );
        samples += duration;
        let payload = if muted.load(Ordering::Relaxed) && duration == 960 {
            OPUS_STEREO_SILENCE_20MS
        } else {
            opus
        };
        if let Err(err) = write_ogg_page(&mut pipe, i as u32 + 2, samples, payload) {
            tracing::warn!(error = %err, "audio pipe closed");
            break;
        }
    }
    audio_pid_slot.store(0, Ordering::Relaxed);
    drop(pipe);
    player.finish_live(headless)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ogg_page_writes_valid_magic_and_crc() {
        let mut out = Vec::new();
        write_ogg_page(&mut out, 0, 0, b"OpusHead\x01\x02\0\0\x80\xbb\0\0\0\0\0").unwrap();
        assert_eq!(&out[..4], b"OggS");
        assert_eq!(out[5], 2);
        assert_ne!(&out[22..26], &[0, 0, 0, 0]);
    }
}
