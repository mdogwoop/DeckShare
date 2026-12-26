//! Read-only media toolchain and VA-API hardware decode smoke probing.
//! Replaces Deck-Receiver/main/probe.py in pure Rust.
use serde::Serialize;
use std::{
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

#[derive(Clone, Debug, Serialize)]
pub struct CodecProbe {
    pub codec: String,
    pub status: String,
    pub detail: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct MediaProbeReport {
    pub ffmpeg_found: bool,
    pub ffplay_found: bool,
    pub render_nodes: Vec<PathBuf>,
    pub vaapi: Vec<CodecProbe>,
}

fn has_command(name: &str) -> bool {
    Command::new("which")
        .arg(name)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn find_render_nodes() -> Vec<PathBuf> {
    let mut nodes = Vec::new();
    if let Ok(entries) = std::fs::read_dir("/dev/dri") {
        for entry in entries.flatten() {
            let name = entry.file_name();
            if name.to_string_lossy().starts_with("renderD") {
                nodes.push(entry.path());
            }
        }
    }
    nodes.sort();
    nodes
}

fn probe_vaapi_codec(node: &Path, encoder: &str) -> CodecProbe {
    let sample = Command::new("ffmpeg")
        .args([
            "-nostdin",
            "-v",
            "error",
            "-xerror",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=320x240:rate=30",
            "-frames:v",
            "8",
            "-c:v",
            encoder,
            "-f",
            "matroska",
            "pipe:1",
        ])
        .output();

    let sample = match sample {
        Ok(out) if out.status.success() && !out.stdout.is_empty() => out.stdout,
        Ok(out) => {
            return CodecProbe {
                codec: encoder.to_owned(),
                status: "SKIP".to_owned(),
                detail: Some(
                    String::from_utf8_lossy(&out.stderr)
                        .trim()
                        .chars()
                        .take(160)
                        .collect(),
                ),
            };
        }
        Err(e) => {
            return CodecProbe {
                codec: encoder.to_owned(),
                status: "SKIP".to_owned(),
                detail: Some(e.to_string()),
            };
        }
    };

    let mut child = match Command::new("ffmpeg")
        .args([
            "-nostdin",
            "-v",
            "error",
            "-xerror",
            "-hwaccel",
            "vaapi",
            "-hwaccel_device",
        ])
        .arg(node)
        .args([
            "-hwaccel_output_format",
            "vaapi",
            "-i",
            "pipe:0",
            "-vf",
            "hwdownload,format=nv12",
            "-f",
            "rawvideo",
            "pipe:1",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            return CodecProbe {
                codec: encoder.to_owned(),
                status: "FAIL".to_owned(),
                detail: Some(e.to_string()),
            };
        }
    };

    if let Some(mut stdin) = child.stdin.take() {
        use std::io::Write;
        let _ = stdin.write_all(&sample);
    }

    match child.wait_with_output() {
        Ok(out) if out.status.success() && out.stdout.len() == 8 * 320 * 240 * 3 / 2 => {
            CodecProbe {
                codec: encoder.to_owned(),
                status: "PASS".to_owned(),
                detail: Some("8 frames decoded via VA-API".to_owned()),
            }
        }
        Ok(out) => CodecProbe {
            codec: encoder.to_owned(),
            status: "FAIL".to_owned(),
            detail: Some(
                String::from_utf8_lossy(&out.stderr)
                    .trim()
                    .chars()
                    .take(200)
                    .collect(),
            ),
        },
        Err(e) => CodecProbe {
            codec: encoder.to_owned(),
            status: "FAIL".to_owned(),
            detail: Some(e.to_string()),
        },
    }
}

pub fn probe_media(run_vaapi_smoke: bool) -> MediaProbeReport {
    let ffmpeg_found = has_command("ffmpeg");
    let ffplay_found = has_command("ffplay");
    let render_nodes = find_render_nodes();
    let mut vaapi = Vec::new();
    if run_vaapi_smoke {
        if let (true, Some(node)) = (ffmpeg_found, render_nodes.first()) {
            for codec in ["libx264", "libx265", "libvpx-vp9"] {
                vaapi.push(probe_vaapi_codec(node, codec));
            }
        } else {
            vaapi.push(CodecProbe {
                codec: "vaapi".to_owned(),
                status: "SKIP".to_owned(),
                detail: Some("requires both ffmpeg and /dev/dri/renderD*".to_owned()),
            });
        }
    }
    MediaProbeReport {
        ffmpeg_found,
        ffplay_found,
        render_nodes,
        vaapi,
    }
}
