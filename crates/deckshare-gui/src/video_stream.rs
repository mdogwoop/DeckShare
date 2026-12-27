//! Embedded low-latency H.264 -> RGB24 video receiver for `deckshare-gui`.
//!
//! Instead of spawning a separate external `ffplay` window, `deckshare-gui` binds a private
//! Unix domain stream socket (`$XDG_RUNTIME_DIR/deckshare/video-<pid>.sock`), accepts raw Annex B
//! H.264 bytes from `deckshare play --video-socket <path>`, decodes them via headless `ffmpeg`
//! into fixed 1280x720 RGB24 frames, and delivers only the newest frame to Slint so the game
//! video and Quick Menu / FPS overlay live inside one single Gamescope window.
use anyhow::{Context, Result};
use deckshare_core::config::ensure_private_dir;
use std::{
    fs,
    io::{Read, Write},
    os::unix::net::{UnixListener, UnixStream},
    path::PathBuf,
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

pub const STREAM_WIDTH: u32 = 1280;
pub const STREAM_HEIGHT: u32 = 720;
pub const STREAM_FRAME_BYTES: usize = (STREAM_WIDTH as usize) * (STREAM_HEIGHT as usize) * 3;

pub struct EmbeddedVideoReceiver {
    socket_path: PathBuf,
    stop: Arc<AtomicBool>,
    preference: Arc<Mutex<Option<String>>>,
    latest_frame: Arc<Mutex<Option<Vec<u8>>>>,
    fps_x10: Arc<AtomicU32>,
    handle: Option<JoinHandle<()>>,
}

impl EmbeddedVideoReceiver {
    pub fn start(
        socket_path: PathBuf,
        preferred: Option<String>,
        on_frame: impl Fn() + Send + Sync + 'static,
        on_ended: impl Fn() + Send + Sync + 'static,
    ) -> Result<Self> {
        if let Some(parent) = socket_path.parent() {
            ensure_private_dir(parent)?;
        }
        if socket_path.exists() {
            let _ = fs::remove_file(&socket_path);
        }

        let listener = UnixListener::bind(&socket_path).with_context(|| {
            format!(
                "failed to bind embedded video socket at {}",
                socket_path.display()
            )
        })?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&socket_path, fs::Permissions::from_mode(0o600));
        }
        listener.set_nonblocking(true)?;

        let stop = Arc::new(AtomicBool::new(false));
        let preference = Arc::new(Mutex::new(preferred));
        let latest_frame: Arc<Mutex<Option<Vec<u8>>>> = Arc::new(Mutex::new(None));
        let fps_x10 = Arc::new(AtomicU32::new(0));

        let stop_bg = stop.clone();
        let hw_bg = preference.clone();
        let frame_bg = latest_frame.clone();
        let fps_bg = fps_x10.clone();
        let on_frame_arc: Arc<dyn Fn() + Send + Sync> = Arc::new(on_frame);
        let on_ended_arc = Arc::new(on_ended);

        let handle = thread::Builder::new()
            .name("deckshare-video-rx".to_owned())
            .spawn(move || {
                while !stop_bg.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            let selected = hw_bg.lock().unwrap().clone();
                            let choice = selected.and_then(|key| {
                                devices()
                                    .into_iter()
                                    .find(|gpu| key.is_empty() || gpu.key == key)
                            });
                            decode_stream_session(
                                stream,
                                &stop_bg,
                                choice,
                                &frame_bg,
                                &fps_bg,
                                &on_frame_arc,
                            );
                            fps_bg.store(0, Ordering::Relaxed);
                            if let Ok(mut guard) = frame_bg.lock() {
                                *guard = None;
                            }
                            on_ended_arc();
                        }
                        Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(25));
                        }
                        Err(_) => {
                            thread::sleep(Duration::from_millis(50));
                        }
                    }
                }
            })?;

        Ok(Self {
            socket_path,
            stop,
            preference,
            latest_frame,
            fps_x10,
            handle: Some(handle),
        })
    }

    pub fn set_decoder(&self, choice: Option<String>) {
        *self.preference.lock().unwrap() = choice;
    }

    pub fn take_latest_frame(&self) -> Option<Vec<u8>> {
        self.latest_frame.lock().ok().and_then(|mut g| g.take())
    }

    pub fn fps(&self) -> f32 {
        self.fps_x10.load(Ordering::Relaxed) as f32 / 10.0
    }
}

impl Drop for EmbeddedVideoReceiver {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
        let _ = fs::remove_file(&self.socket_path);
    }
}

fn open_decoder_stderr() -> Stdio {
    if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        let log_dir = PathBuf::from(home).join(".config/deckshare/cache");
        if log_dir.is_dir()
            && let Ok(f) = fs::File::create(log_dir.join("video-decoder.log"))
        {
            return Stdio::from(f);
        }
    }
    Stdio::null()
}

pub struct Gpu {
    pub key: String,
    pub label: String,
    pub path: PathBuf,
}

pub fn devices() -> Vec<Gpu> {
    let mut result = Vec::new();
    for entry in fs::read_dir("/dev/dri").into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(index) = name
            .strip_prefix("renderD")
            .and_then(|n| n.parse::<u32>().ok())
        else {
            continue;
        };
        let sys = PathBuf::from("/sys/class/drm").join(&name).join("device");
        let read = |field| {
            fs::read_to_string(sys.join(field))
                .unwrap_or_default()
                .trim()
                .to_owned()
        };
        let key = sys
            .canonicalize()
            .ok()
            .and_then(|p| p.file_name().map(|s| s.to_string_lossy().into_owned()))
            .unwrap_or_else(|| name.clone());
        let vendor = match read("vendor").as_str() {
            "0x1002" => "AMD",
            "0x8086" => "Intel",
            "0x10de" => "NVIDIA",
            _ => "GPU",
        };
        let model = read("product_name");
        let model = if model.is_empty() {
            read("device")
        } else {
            model
        };
        let label = format!("显卡 {} · {vendor} {model}", index.saturating_sub(128) + 1);
        result.push(Gpu {
            key,
            label,
            path: entry.path(),
        });
    }
    result.sort_by_key(|g| g.path.clone());
    result
}

fn spawn_ffmpeg_decoder(node: Option<&PathBuf>) -> Option<std::process::Child> {
    let scale_pad = format!(
        "scale={STREAM_WIDTH}:{STREAM_HEIGHT}:force_original_aspect_ratio=decrease,\
         pad={STREAM_WIDTH}:{STREAM_HEIGHT}:(ow-iw)/2:(oh-ih)/2:black"
    );
    // Note: Do NOT pass `-fflags nobuffer` or `-analyzeduration 0` to `ffmpeg` with raw
    // `-f h264 -i pipe:0` + `-vf`: FFmpeg drops all frames if stream probing fails.
    // `-flags low_delay -probesize 262144 -analyzeduration 200000 -framerate 60
    //  -fps_mode passthrough` outputs 100% of frames with ~195ms initial lock.
    if let Some(render_node) = node {
        let vf = format!("hwdownload,format=nv12,{scale_pad}");
        let res = Command::new("ffmpeg")
            .args([
                "-nostdin",
                "-loglevel",
                "warning",
                "-hwaccel",
                "vaapi",
                "-hwaccel_device",
            ])
            .arg(&render_node)
            .args([
                "-hwaccel_output_format",
                "vaapi",
                "-flags",
                "low_delay",
                "-probesize",
                "262144",
                "-analyzeduration",
                "200000",
                "-framerate",
                "60",
                "-f",
                "h264",
                "-i",
                "pipe:0",
                "-fps_mode",
                "passthrough",
                "-vf",
                &vf,
                "-f",
                "rawvideo",
                "-pix_fmt",
                "rgb24",
                "pipe:1",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(open_decoder_stderr())
            .spawn();
        if let Ok(child) = res {
            tracing::info!(device = %render_node.display(), "started VA-API hardware H.264 decoder");
            return Some(child);
        }
        return None;
    }

    Command::new("ffmpeg")
        .args([
            "-nostdin",
            "-loglevel",
            "warning",
            "-flags",
            "low_delay",
            "-threads",
            "1",
            "-probesize",
            "262144",
            "-analyzeduration",
            "200000",
            "-framerate",
            "60",
            "-f",
            "h264",
            "-i",
            "pipe:0",
            "-fps_mode",
            "passthrough",
            "-vf",
            &scale_pad,
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgb24",
            "pipe:1",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(open_decoder_stderr())
        .spawn()
        .ok()
}

fn decode_stream_session(
    mut stream: UnixStream,
    stop: &Arc<AtomicBool>,
    gpu: Option<Gpu>,
    latest_frame: &Arc<Mutex<Option<Vec<u8>>>>,
    fps_x10: &Arc<AtomicU32>,
    on_frame: &Arc<dyn Fn() + Send + Sync>,
) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_millis(250)));

    // Retain the incoming Annex B prefix until a hardware frame is confirmed.
    // A failed child must never close the live socket before the software retry.
    let mut prefix = Vec::new();
    for node in gpu
        .as_ref()
        .map(|g| Some(&g.path))
        .into_iter()
        .chain([None])
    {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let Some(mut child) = spawn_ffmpeg_decoder(node) else {
            tracing::warn!(?node, "cannot spawn video decoder");
            continue;
        };
        let ff_stdin = child.stdin.take().unwrap();
        let mut ff_stdout = child.stdout.take().unwrap();
        let produced = AtomicBool::new(false);
        let done = AtomicBool::new(false);
        let started = std::sync::OnceLock::new();
        let eof = AtomicBool::new(false);
        let overflow = AtomicBool::new(false);
        thread::scope(|scope| {
            let writer = scope.spawn(|| {
                let mut pipe = ff_stdin;
                if pipe.write_all(&prefix).is_err() {
                    return;
                }
                prefix.clear();
                let mut buf = [0u8; 65536];
                while !done.load(Ordering::Acquire) && !stop.load(Ordering::Relaxed) {
                    match stream.read(&mut buf) {
                        Ok(0) => {
                            eof.store(true, Ordering::Release);
                            break;
                        }
                        Ok(n) => {
                            started.get_or_init(Instant::now);
                            if node.is_some() && !produced.load(Ordering::Acquire) {
                                prefix.extend_from_slice(&buf[..n]);
                                if prefix.len() >= 4 * 1024 * 1024 {
                                    overflow.store(true, Ordering::Release);
                                    break;
                                }
                            } else {
                                prefix.clear();
                            }
                            if pipe.write_all(&buf[..n]).is_err() {
                                break;
                            }
                        }
                        Err(e)
                            if matches!(
                                e.kind(),
                                std::io::ErrorKind::WouldBlock
                                    | std::io::ErrorKind::TimedOut
                                    | std::io::ErrorKind::Interrupted
                            ) =>
                        {
                            continue;
                        }
                        Err(_) => break,
                    }
                }
            });
            let reader = scope.spawn(|| {
                let mut frame_buf = vec![0u8; STREAM_FRAME_BYTES];
                let mut window_start = Instant::now();
                let mut window_frames = 0u32;

                while !stop.load(Ordering::Relaxed) {
                    if ff_stdout.read_exact(&mut frame_buf).is_err() {
                        break;
                    }
                    produced.store(true, Ordering::Release);
                    window_frames += 1;
                    let elapsed = window_start.elapsed();
                    if elapsed >= Duration::from_millis(500) {
                        let cur_fps = (window_frames as f32 / elapsed.as_secs_f32() * 10.0)
                            .round()
                            .clamp(0.0, 2400.0) as u32;
                        fps_x10.store(cur_fps, Ordering::Relaxed);
                        window_frames = 0;
                        window_start = Instant::now();
                    }
                    if let Ok(mut guard) = latest_frame.lock() {
                        // Recycle any unrendered buffer to avoid per-frame 2.76 MB allocations.
                        let next_buf = guard
                            .take()
                            .unwrap_or_else(|| vec![0u8; STREAM_FRAME_BYTES]);
                        let ready = std::mem::replace(&mut frame_buf, next_buf);
                        *guard = Some(ready);
                    }
                    on_frame();
                }
            });
            while !stop.load(Ordering::Relaxed) && !reader.is_finished() {
                if overflow.load(Ordering::Acquire) {
                    break;
                }
                if node.is_some()
                    && !produced.load(Ordering::Acquire)
                    && started
                        .get()
                        .is_some_and(|t| t.elapsed() >= Duration::from_secs(3))
                {
                    break;
                }
                thread::sleep(Duration::from_millis(20));
            }
            done.store(true, Ordering::Release);
            let _ = child.kill();
            let _ = child.wait();
            let _ = writer.join();
            let _ = reader.join();
        });
        if node.is_none()
            || stop.load(Ordering::Relaxed)
            || (produced.load(Ordering::Acquire) && eof.load(Ordering::Acquire))
        {
            break;
        }
        tracing::warn!(?node, "hardware decoder failed, retrying with software");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_h264() -> Vec<u8> {
        let h264 = Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=s=1280x720:r=60:d=1",
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
                "-profile:v",
                "baseline",
                "-tune",
                "zerolatency",
                "-g",
                "30",
                "-f",
                "h264",
                "pipe:1",
            ])
            .output()
            .expect("ffmpeg must be available for test")
            .stdout;
        assert!(h264.len() > 1024);
        h264
    }

    #[test]
    fn failed_vaapi_child_replays_the_same_stream_in_software() {
        let h264 = sample_h264();
        let (mut tx, stream) = UnixStream::pair().unwrap();
        let sender = thread::spawn(move || tx.write_all(&h264).unwrap());
        let frames = Arc::new(AtomicU32::new(0));
        let counter = frames.clone();
        let callback: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            counter.fetch_add(1, Ordering::Relaxed);
        });
        let latest = Arc::new(Mutex::new(None));
        let gpu = Gpu {
            key: "missing".into(),
            label: "missing".into(),
            path: PathBuf::from("/dev/dri/missing-deckshare-test"),
        };
        decode_stream_session(
            stream,
            &Arc::new(AtomicBool::new(false)),
            Some(gpu),
            &latest,
            &Arc::new(AtomicU32::new(0)),
            &callback,
        );
        sender.join().unwrap();
        assert!(frames.load(Ordering::Relaxed) >= 10);
        let frame = latest.lock().unwrap().take().unwrap();
        assert_eq!(frame.len(), STREAM_FRAME_BYTES);
        assert!(frame.iter().any(|&b| b != 0));
    }

    #[test]
    fn decodes_real_h264_stream_over_unix_socket_into_rgb24_frames() {
        check_receiver(None, "software");
    }

    #[test]
    fn automatic_decoder_on_local_devices() {
        check_receiver(Some(String::new()), "auto");
    }

    fn check_receiver(choice: Option<String>, mode: &str) {
        let h264 = sample_h264();

        let test_dir = std::env::temp_dir().join(format!(
            "deckshare-video-test-{mode}-{}",
            std::process::id()
        ));
        let sock_path = test_dir.join("video.sock");
        let decoded_count = Arc::new(AtomicU32::new(0));
        let count_cb = decoded_count.clone();
        let rx = EmbeddedVideoReceiver::start(
            sock_path.clone(),
            choice,
            move || {
                count_cb.fetch_add(1, Ordering::Relaxed);
            },
            || {},
        )
        .unwrap();

        let mut tx = UnixStream::connect(&sock_path).unwrap();
        tx.write_all(&h264).unwrap();
        drop(tx);

        let deadline = Instant::now() + Duration::from_secs(5);
        while decoded_count.load(Ordering::Relaxed) < 10 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }

        let got = decoded_count.load(Ordering::Relaxed);
        assert!(got >= 10, "expected >= 10 decoded RGB24 frames, got {got}");
        if let Some(frame) = rx.take_latest_frame() {
            assert_eq!(frame.len(), STREAM_FRAME_BYTES);
            assert!(
                frame.iter().any(|&b| b != 0),
                "decoded frame should not be all black"
            );
        }
        drop(rx);
        let _ = fs::remove_dir_all(&test_dir);
    }
}
