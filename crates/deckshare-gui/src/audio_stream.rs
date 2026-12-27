//! Embedded low-latency Opus -> PulseAudio/PipeWire audio receiver for `deckshare-gui`.
//!
//! Receives length-prefixed (`[u16 LE len][raw Opus bytes]`) 48 kHz stereo Opus packets
//! from `deckshare play --audio-socket <path>`, decodes them in-process via dynamically
//! loaded `libopus.so.0`, and streams S16LE PCM directly to PipeWire/PulseAudio via
//! `libpulse-simple.so.0` with a low-latency buffer (`tlength = 20 ms`, `prebuf = 0`) and
//! a bounded drop-oldest jitter queue (max 4 packets) to prevent latency accumulation.
//!
//! Zero C compiler or development headers are required: both libraries are resolved at
//! runtime with `libc::dlopen`, and if unavailable the GUI automatically omits
//! `--audio-socket` so `deckshare play` falls back to `ffplay`.
use anyhow::{Context, Result, bail};
use deckshare_core::config::ensure_private_dir;
use std::{
    collections::VecDeque,
    ffi::{CStr, CString, c_char, c_int, c_void},
    fs,
    io::Read,
    os::unix::net::{UnixListener, UnixStream},
    path::PathBuf,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

const SAMPLE_RATE: i32 = 48_000;
const CHANNELS: i32 = 2;
/// Maximum Opus frame size (120 ms at 48 kHz = 5760 samples per channel).
const MAX_OPUS_FRAME_SAMPLES: usize = 5760;
/// Bounded drop-oldest jitter queue depth (4 packets ≈ 40 ms for 10 ms packets, 80 ms for 20 ms).
const MAX_QUEUED_PACKETS: usize = 4;

const PA_STREAM_PLAYBACK: c_int = 1;
const PA_SAMPLE_S16LE: u32 = 3;

#[repr(C)]
struct PaSampleSpec {
    format: u32,
    rate: u32,
    channels: u8,
}

#[repr(C)]
struct PaBufferAttr {
    maxlength: u32,
    tlength: u32,
    prebuf: u32,
    minreq: u32,
    fragsize: u32,
}

type FnOpusDecoderCreate = unsafe extern "C" fn(i32, i32, *mut c_int) -> *mut c_void;
type FnOpusDecode =
    unsafe extern "C" fn(*mut c_void, *const u8, i32, *mut i16, i32, c_int) -> c_int;
type FnOpusDecoderDestroy = unsafe extern "C" fn(*mut c_void);

type FnPaSimpleNew = unsafe extern "C" fn(
    *const c_char,
    *const c_char,
    c_int,
    *const c_char,
    *const c_char,
    *const PaSampleSpec,
    *const c_void,
    *const PaBufferAttr,
    *mut c_int,
) -> *mut c_void;
type FnPaSimpleWrite =
    unsafe extern "C" fn(*mut c_void, *const c_void, usize, *mut c_int) -> c_int;
type FnPaSimpleFlush = unsafe extern "C" fn(*mut c_void, *mut c_int) -> c_int;
type FnPaSimpleFree = unsafe extern "C" fn(*mut c_void);

struct OpusLib {
    _handle: *mut c_void,
    create: FnOpusDecoderCreate,
    decode: FnOpusDecode,
    destroy: FnOpusDecoderDestroy,
}

// SAFETY: loaded library handle and function pointers are immutable process-wide symbols.
unsafe impl Send for OpusLib {}
unsafe impl Sync for OpusLib {}

struct PulseSimpleLib {
    _handle: *mut c_void,
    new: FnPaSimpleNew,
    write: FnPaSimpleWrite,
    flush: FnPaSimpleFlush,
    free: FnPaSimpleFree,
}

unsafe impl Send for PulseSimpleLib {}
unsafe impl Sync for PulseSimpleLib {}

unsafe fn load_symbol<T: Copy>(handle: *mut c_void, name: &CStr) -> Result<T> {
    let ptr = unsafe { libc::dlsym(handle, name.as_ptr()) };
    if ptr.is_null() {
        bail!("missing symbol {}", name.to_string_lossy());
    }
    Ok(unsafe { std::mem::transmute_copy(&ptr) })
}

fn dlopen_first(candidates: &[&CStr]) -> Result<*mut c_void> {
    for &soname in candidates {
        let h = unsafe { libc::dlopen(soname.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        if !h.is_null() {
            return Ok(h);
        }
    }
    bail!(
        "failed to dlopen any of {:?}",
        candidates
            .iter()
            .map(|c| c.to_string_lossy())
            .collect::<Vec<_>>()
    )
}

impl OpusLib {
    fn load() -> Result<Self> {
        let handle = dlopen_first(&[c"libopus.so.0", c"libopus.so"])?;
        unsafe {
            Ok(Self {
                _handle: handle,
                create: load_symbol(handle, c"opus_decoder_create")?,
                decode: load_symbol(handle, c"opus_decode")?,
                destroy: load_symbol(handle, c"opus_decoder_destroy")?,
            })
        }
    }
}

impl PulseSimpleLib {
    fn load() -> Result<Self> {
        let handle = dlopen_first(&[c"libpulse-simple.so.0", c"libpulse-simple.so"])?;
        unsafe {
            Ok(Self {
                _handle: handle,
                new: load_symbol(handle, c"pa_simple_new")?,
                write: load_symbol(handle, c"pa_simple_write")?,
                flush: load_symbol(handle, c"pa_simple_flush")?,
                free: load_symbol(handle, c"pa_simple_free")?,
            })
        }
    }
}

/// Bounded drop-oldest packet queue so Wi-Fi bursts never accumulate audio lag.
struct BoundedAudioQueue {
    max_len: usize,
    inner: Mutex<(VecDeque<Vec<u8>>, bool)>,
    cv: Condvar,
}

impl BoundedAudioQueue {
    fn new(max_len: usize) -> Self {
        Self {
            max_len: max_len.max(1),
            inner: Mutex::new((VecDeque::with_capacity(max_len), false)),
            cv: Condvar::new(),
        }
    }

    /// Push a packet, dropping the oldest queued packet if full. Returns true if a packet was dropped.
    fn push_drop_oldest(&self, pkt: Vec<u8>) -> bool {
        let mut guard = self.inner.lock().unwrap();
        let mut dropped = false;
        while guard.0.len() >= self.max_len {
            guard.0.pop_front();
            dropped = true;
        }
        guard.0.push_back(pkt);
        self.cv.notify_one();
        dropped
    }

    fn close(&self) {
        let mut guard = self.inner.lock().unwrap();
        guard.1 = true;
        self.cv.notify_all();
    }

    fn pop_blocking(&self) -> Option<Vec<u8>> {
        let mut guard = self.inner.lock().unwrap();
        loop {
            if let Some(pkt) = guard.0.pop_front() {
                return Some(pkt);
            }
            if guard.1 {
                return None;
            }
            guard = self.cv.wait(guard).unwrap();
        }
    }
}

pub struct EmbeddedAudioReceiver {
    socket_path: PathBuf,
    stop: Arc<AtomicBool>,
    muted: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl EmbeddedAudioReceiver {
    /// Start the embedded low-latency Opus + PulseAudio/PipeWire receiver.
    /// Returns `Err` if `libopus.so.0` or `libpulse-simple.so.0` is unavailable,
    /// allowing the caller to fall back to `ffplay` transparently.
    pub fn start(socket_path: PathBuf, initial_muted: bool) -> Result<Self> {
        let opus = Arc::new(OpusLib::load().context("libopus unavailable")?);
        let pulse = Arc::new(PulseSimpleLib::load().context("libpulse-simple unavailable")?);

        // Hint PipeWire's PulseAudio bridge to use a low-latency 10.7 ms quantum (512/48000)
        // instead of the default 42.7 ms (2048/48000) unless the user explicitly configured it.
        if std::env::var_os("PIPEWIRE_LATENCY").is_none() {
            // SAFETY: called once during single-threaded GUI initialization before spawning audio threads.
            unsafe {
                std::env::set_var("PIPEWIRE_LATENCY", "512/48000");
            }
        }

        if let Some(parent) = socket_path.parent() {
            ensure_private_dir(parent)?;
        }
        if socket_path.exists() {
            let _ = fs::remove_file(&socket_path);
        }

        let listener = UnixListener::bind(&socket_path).with_context(|| {
            format!(
                "failed to bind embedded audio socket at {}",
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
        let muted = Arc::new(AtomicBool::new(initial_muted));

        let stop_bg = stop.clone();
        let muted_bg = muted.clone();
        let handle = thread::Builder::new()
            .name("deckshare-audio-rx".to_owned())
            .spawn(move || {
                while !stop_bg.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            run_audio_session(stream, &opus, &pulse, &stop_bg, &muted_bg);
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
            muted,
            handle: Some(handle),
        })
    }

    pub fn socket_path(&self) -> &PathBuf {
        &self.socket_path
    }

    pub fn set_muted(&self, muted: bool) {
        self.muted.store(muted, Ordering::Relaxed);
    }
}

impl Drop for EmbeddedAudioReceiver {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
        let _ = fs::remove_file(&self.socket_path);
    }
}

fn run_audio_session(
    mut stream: UnixStream,
    opus: &Arc<OpusLib>,
    pulse: &Arc<PulseSimpleLib>,
    stop: &Arc<AtomicBool>,
    muted: &Arc<AtomicBool>,
) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_millis(250)));

    let mut opus_err: c_int = 0;
    let decoder = unsafe { (opus.create)(SAMPLE_RATE, CHANNELS, &mut opus_err) };
    if decoder.is_null() || opus_err != 0 {
        tracing::warn!(opus_err, "failed to create libopus decoder");
        return;
    }

    let app_name = CString::new("DeckShare").unwrap();
    let stream_name = CString::new("GameShare Audio").unwrap();
    let spec = PaSampleSpec {
        format: PA_SAMPLE_S16LE,
        rate: SAMPLE_RATE as u32,
        channels: CHANNELS as u8,
    };
    // 48 kHz * 2 ch * 2 bytes = 192,000 bytes/s -> 1,920 bytes = 10 ms, 3,840 bytes = 20 ms.
    // Note: in PulseAudio/pipewire-pulse, `prebuf = 0` disables auto-start (keeps the stream corked).
    // Setting `prebuf = 1_920` (10 ms) starts playback immediately upon the first decoded Opus packet.
    let attr = PaBufferAttr {
        maxlength: 11_520, // 60 ms ceiling
        tlength: 3_840,    // 20 ms target latency
        prebuf: 1_920,     // 10 ms -> auto-start on first packet
        minreq: 1_920,     // 10 ms request quantum
        fragsize: u32::MAX,
    };
    let mut pa_err: c_int = 0;
    let pa = unsafe {
        (pulse.new)(
            std::ptr::null(),
            app_name.as_ptr(),
            PA_STREAM_PLAYBACK,
            std::ptr::null(),
            stream_name.as_ptr(),
            &spec,
            std::ptr::null(),
            &attr,
            &mut pa_err,
        )
    };
    if pa.is_null() {
        tracing::warn!(pa_err, "failed to open low-latency PulseAudio/PipeWire stream");
        unsafe { (opus.destroy)(decoder) };
        return;
    }

    let queue = Arc::new(BoundedAudioQueue::new(MAX_QUEUED_PACKETS));
    let queue_rx = queue.clone();
    let stop_reader = stop.clone();

    let reader = thread::Builder::new()
        .name("deckshare-audio-net".to_owned())
        .spawn(move || {
            let mut len_buf = [0u8; 2];
            while !stop_reader.load(Ordering::Relaxed) {
                match stream.read_exact(&mut len_buf) {
                    Ok(()) => {}
                    Err(e)
                        if e.kind() == std::io::ErrorKind::WouldBlock
                            || e.kind() == std::io::ErrorKind::TimedOut =>
                    {
                        continue;
                    }
                    Err(_) => break,
                }
                let pkt_len = u16::from_le_bytes(len_buf) as usize;
                if pkt_len == 0 || pkt_len > 1500 {
                    break;
                }
                let mut pkt = vec![0u8; pkt_len];
                if stream.read_exact(&mut pkt).is_err() {
                    break;
                }
                queue_rx.push_drop_oldest(pkt);
            }
            queue_rx.close();
        });

    let mut pcm = vec![0i16; MAX_OPUS_FRAME_SAMPLES * (CHANNELS as usize)];
    while !stop.load(Ordering::Relaxed) {
        let Some(pkt) = queue.pop_blocking() else {
            break;
        };
        let samples_per_ch = unsafe {
            (opus.decode)(
                decoder,
                pkt.as_ptr(),
                pkt.len() as i32,
                pcm.as_mut_ptr(),
                MAX_OPUS_FRAME_SAMPLES as i32,
                0,
            )
        };
        if samples_per_ch <= 0 {
            continue;
        }
        let sample_count = (samples_per_ch as usize) * (CHANNELS as usize);
        if muted.load(Ordering::Relaxed) {
            pcm[..sample_count].fill(0);
        }
        let byte_len = sample_count * std::mem::size_of::<i16>();
        let mut write_err: c_int = 0;
        let rc = unsafe {
            (pulse.write)(
                pa,
                pcm.as_ptr() as *const c_void,
                byte_len,
                &mut write_err,
            )
        };
        if rc < 0 {
            tracing::warn!(write_err, "PulseAudio write failed; stopping audio session");
            break;
        }
    }

    queue.close();
    if let Ok(h) = reader {
        let _ = h.join();
    }
    let mut flush_err: c_int = 0;
    unsafe {
        (pulse.flush)(pa, &mut flush_err);
        (pulse.free)(pa);
        (opus.destroy)(decoder);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_queue_drops_oldest_when_full() {
        let q = BoundedAudioQueue::new(3);
        assert!(!q.push_drop_oldest(vec![1]));
        assert!(!q.push_drop_oldest(vec![2]));
        assert!(!q.push_drop_oldest(vec![3]));
        assert!(q.push_drop_oldest(vec![4]));
        q.close();
        assert_eq!(q.pop_blocking(), Some(vec![2]));
        assert_eq!(q.pop_blocking(), Some(vec![3]));
        assert_eq!(q.pop_blocking(), Some(vec![4]));
        assert_eq!(q.pop_blocking(), None);
    }

    #[test]
    fn dlopen_opus_decodes_stereo_silence_packet() {
        let opus = OpusLib::load().expect("libopus.so.0 should be available on SteamOS");
        let mut err: c_int = 0;
        let dec = unsafe { (opus.create)(SAMPLE_RATE, CHANNELS, &mut err) };
        assert!(!dec.is_null() && err == 0);
        let silence_20ms: [u8; 3] = [0xFC, 0xFF, 0xFE];
        let mut pcm = vec![0i16; 960 * 2];
        let decoded = unsafe {
            (opus.decode)(
                dec,
                silence_20ms.as_ptr(),
                silence_20ms.len() as i32,
                pcm.as_mut_ptr(),
                960,
                0,
            )
        };
        unsafe { (opus.destroy)(dec) };
        assert_eq!(decoded, 960);
    }
}
