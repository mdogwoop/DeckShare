//! Only virtual controls leave the focused GUI. No global keyboard device is opened.
use crate::{
    linux_backend::MultiControllerRuntime,
    model::{MotionSource, SlotConfig, SwitchButton},
};
use deckshare_core::{
    feedback::Controls,
    motion::{Config, Integrator},
};
use std::{
    collections::HashSet,
    os::unix::net::UnixDatagram,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

pub struct Receiver(UnixDatagram, PathBuf);
impl Receiver {
    pub fn bind(video: &Path) -> std::io::Result<Self> {
        let path = video.with_extension("pad");
        use std::os::unix::fs::FileTypeExt;
        if std::fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_socket())
            && UnixDatagram::unbound()?
                .connect(&path)
                .is_err_and(|e| e.kind() == std::io::ErrorKind::ConnectionRefused)
        {
            std::fs::remove_file(&path)?;
        }
        let socket = UnixDatagram::bind(&path)?;
        socket.set_nonblocking(true)?;
        Ok(Self(socket, path))
    }
    pub fn poll(&self, runtime: &mut MultiControllerRuntime) {
        let mut buf = [0; 17];
        for _ in 0..32 {
            let Ok(n) = self.0.recv(&mut buf) else { break };
            runtime.desktop_event(&buf[..n]);
        }
    }
}
impl Drop for Receiver {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.1);
    }
}

pub const KEYS: &[&str] = &[
    "space", "j", "k", "l", "i", "u", "o", "q", "e", "r", "f", "c", "v", "z", "x", "1", "2", "3",
    "4", "5", "mouse1", "mouse2", "mouse3", "t", "g", "b", "h", "n", "p", "y", "6", "7", "8", "9",
    "0",
];
pub fn binding(cfg: &SlotConfig, btn: SwitchButton) -> &str {
    let keys = if cfg.keyboard_action {
        [
            "j", "space", "i", "k", "c", "v", "u", "o", "q", "e", "1", "2", "3", "4", "5", "6",
            "mouse1", "mouse2",
        ]
    } else {
        [
            "space", "c", "r", "f", "z", "x", "q", "e", "mouse2", "mouse1", "1", "2", "j", "i",
            "l", "k", "u", "o",
        ]
    };
    cfg.keyboard_overrides
        .get(&btn)
        .map(String::as_str)
        .unwrap_or_else(|| {
            SwitchButton::ALL
                .iter()
                .position(|&b| b == btn)
                .and_then(|i| keys.get(i).copied())
                .unwrap_or("")
        })
}

#[derive(Default)]
pub struct Focused {
    held: HashSet<String>,
    wheel: Option<Instant>,
    pub cursor: Option<(i32, i32)>,
    dx: i32,
    dy: i32,
}
impl Focused {
    pub fn key(&mut self, text: &str, down: bool) {
        let k = if text == " " {
            "space".into()
        } else {
            text.to_ascii_lowercase()
        };
        if down && matches!(text, "wheel_up" | "wheel_down") {
            self.held.remove("wheel_up");
            self.held.remove("wheel_down");
            self.wheel = Some(Instant::now());
        }
        if down {
            self.held.insert(k);
        } else {
            self.held.remove(&k);
        }
    }
    pub fn moved(&mut self, x: i32, y: i32) {
        if let Some((a, b)) = self.cursor.replace((x, y)) {
            self.dx += (x - a).clamp(-128, 128);
            self.dy += (y - b).clamp(-128, 128);
        }
    }
    pub fn packet(&mut self, cfg: &SlotConfig) -> [u8; 16] {
        if self
            .wheel
            .is_some_and(|t| t.elapsed() >= Duration::from_millis(60))
        {
            self.held.remove("wheel_up");
            self.held.remove("wheel_down");
            self.wheel = None;
        }
        let mut bytes = [0; 16];
        let mut mask = 0u64;
        for b in SwitchButton::ALL {
            if let Some(bit) = b.npad_bit()
                && self.held.contains(binding(cfg, b))
            {
                mask |= 1 << bit;
            }
        }
        bytes[..8].copy_from_slice(&mask.to_le_bytes());
        let held = |n| self.held.contains(crate::mapping::direction(cfg, n)) as i8;
        bytes[8] = (held(1) - held(0)) as u8;
        bytes[9] = (held(3) - held(2)) as u8;
        for n in 0..4 {
            bytes[15] |= (held(n + 4) as u8) << n;
        }
        bytes[10..12].copy_from_slice(&(self.dx.clamp(-2048, 2048) as i16).to_le_bytes());
        bytes[12..14].copy_from_slice(&(self.dy.clamp(-2048, 2048) as i16).to_le_bytes());
        bytes[14] = self.held.contains("m") as u8;
        self.dx = 0;
        self.dy = 0;
        bytes
    }
}

#[derive(Default)]
pub struct Input {
    latest: Option<Instant>,
    data: [u8; 16],
    integrator: Option<Integrator>,
    delta: (i32, i32),
    stick: (i32, i32),
    moved: Option<Instant>,
}
impl Input {
    pub fn receive(&mut self, data: &[u8]) {
        if data.len() != 16 {
            return;
        }
        self.latest = Some(Instant::now());
        self.data.copy_from_slice(data);
        self.delta.0 += i16::from_le_bytes([data[10], data[11]]) as i32;
        self.delta.1 += i16::from_le_bytes([data[12], data[13]]) as i32;
    }
    pub fn apply(&mut self, cfg: &SlotConfig, c: &mut Controls) {
        if !self
            .latest
            .is_some_and(|t| t.elapsed() < Duration::from_millis(150))
        {
            *self = Self::default();
            return;
        }
        let (dx, dy) = std::mem::take(&mut self.delta);
        let mouse = cfg.motion.enabled && cfg.motion.source == MotionSource::Mouse;
        if cfg.device == "keyboard" {
            c.buttons = u64::from_le_bytes(self.data[..8].try_into().unwrap());
            let (x, y) = cfg
                .left_stick
                .transform(self.data[8] as i8 as f32, self.data[9] as i8 as f32);
            if dx != 0 || dy != 0 {
                let limit = |d: i32, n: usize| {
                    if cfg
                        .key_directions
                        .contains_key(crate::mapping::DIR[n + usize::from(d > 0)])
                    {
                        0
                    } else {
                        d
                    }
                };
                self.stick = (limit(dx, 4), limit(dy, 6));
                self.moved = Some(Instant::now());
            }
            if mouse
                || !self
                    .moved
                    .is_some_and(|t| t.elapsed() < Duration::from_millis(35))
            {
                self.stick = (0, 0);
            }
            let digital = |n: u8| ((self.data[15] >> n) & 1) as f32;
            let (rx, ry) = cfg.right_stick.transform(
                (self.stick.0 as f32 / 28. + digital(1) - digital(0)).clamp(-1., 1.),
                (self.stick.1 as f32 / 28. + digital(3) - digital(2)).clamp(-1., 1.),
            );
            c.axes = [x, y, rx, ry];
        }
        if mouse {
            let s = cfg.motion.sensitivity.clamp(500., 200000.);
            let gyro = self.integrator.get_or_insert_with(|| {
                Integrator::new(Config {
                    yaw_counts_per_turn: s,
                    pitch_counts_per_turn: s,
                    invert_yaw: cfg.motion.invert_yaw,
                    invert_pitch: cfg.motion.invert_pitch,
                    ..Default::default()
                })
            });
            c.motion = Some(gyro.sample(dx, dy, true, self.data[14] != 0));
        }
    }
}
#[test]
fn focused_bindings_and_timeout() {
    let mut cfg = SlotConfig {
        device: "keyboard".into(),
        ..Default::default()
    };
    let mut ui = Focused::default();
    let mut input = Input::default();
    let mut c = Controls::default();
    ui.key("W", true);
    ui.key("mouse1", true);
    ui.moved(1, 1);
    ui.moved(28, 2);
    input.receive(&ui.packet(&cfg));
    input.apply(&cfg, &mut c);
    assert_eq!(c.buttons, 1 << 9);
    assert!(c.axes[1] > 0 && c.axes[2] > 0);
    cfg.keyboard_action = true;
    cfg.keyboard_overrides.insert(SwitchButton::A, "p".into());
    ui.key("p", true);
    cfg.motion.enabled = true;
    cfg.motion.source = MotionSource::Mouse;
    ui.moved(45, 9);
    input.receive(&ui.packet(&cfg));
    input.apply(&cfg, &mut c);
    assert_eq!(c.buttons, 1 | (1 << 24));
    assert_ne!(c.motion.unwrap().yaw, 0.);
    input.latest = None;
    let mut neutral = Controls::default();
    input.apply(&cfg, &mut neutral);
    assert_eq!(neutral.buttons, 0);
}

#[test]
fn gui_socket_to_runtime() {
    use crate::model::{ControllerProfile, SlotId};
    let path = std::env::temp_dir().join(format!("pad-test-{}.sock", std::process::id()));
    let dst = path.with_extension("pad");
    drop(UnixDatagram::bind(&dst).unwrap());
    let rx = Receiver::bind(&path).unwrap();
    assert!(Receiver::bind(&path).is_err());
    let mut profile = ControllerProfile::default();
    profile.slot_mut(SlotId::P1).device = "keyboard".into();
    let mut runtime = MultiControllerRuntime::from_profile(&profile);
    let mut input = Focused::default();
    input.key(" ", true);
    let tx = UnixDatagram::unbound().unwrap();
    tx.send_to(&input.packet(&profile.slot(SlotId::P1)), &dst)
        .unwrap();
    rx.poll(&mut runtime);
    assert_eq!(runtime.poll_all()[0].1.buttons, 1);
    input.key(" ", false);
    tx.send_to(&input.packet(&profile.slot(SlotId::P1)), &dst)
        .unwrap();
    rx.poll(&mut runtime);
    assert_eq!(runtime.poll_all()[0].1.buttons, 0);
    drop(rx);
    assert!(!dst.exists());
}

#[cfg(test)]
#[test]
fn remapped_keyboard_directions() {
    let mut c = SlotConfig {
        device: "keyboard".into(),
        ..Default::default()
    };
    c.key_directions.insert("ls_left".into(), "".into());
    c.key_directions.insert("rs_left".into(), "a".into());
    let mut k = Focused::default();
    k.key("a", true);
    let mut input = Input::default();
    input.receive(&k.packet(&c));
    let mut out = Controls::default();
    input.apply(&c, &mut out);
    assert_eq!(out.axes[0], 0);
    assert!(out.axes[2] < 0);
}
