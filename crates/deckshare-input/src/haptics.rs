use super::*;
use crate::model::MotionSource;
use deckshare_core::motion::Pose;
use std::io::Write;

struct Motor(File, i16);
impl Motor {
    fn open(path: &Path, strength: f32, length: u16) -> Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(path)?;
        // Linux EVIOCSFF: the first two u16 fields of the effect union are motor amplitudes.
        let mut fx: libc::ff_effect = unsafe { std::mem::zeroed() };
        fx.type_ = 0x50;
        fx.id = -1;
        fx.replay.length = length;
        let power = (strength.clamp(0., 1.) * 65535.) as u32;
        fx.u[0] = (power | ((power / 2) << 16)) as _;
        let request = 0x40004580u32 | ((std::mem::size_of_val(&fx) as u32) << 16);
        if unsafe { libc::ioctl(file.as_raw_fd(), request as _, &mut fx) } < 0 {
            return Err(io::Error::last_os_error().into());
        }
        Ok(Self(file, fx.id))
    }
    fn pulse(&mut self) -> Result<()> {
        let ev = InputEvent {
            kind: 0x15,
            code: self.1 as u16,
            value: 1,
            ..Default::default()
        };
        let bytes = unsafe {
            std::slice::from_raw_parts(
                (&ev as *const InputEvent).cast::<u8>(),
                std::mem::size_of_val(&ev),
            )
        };
        self.0.write_all(bytes)?;
        Ok(())
    }
}

pub fn selected_evdev(profile: &ControllerProfile, slot: SlotId) -> Result<PathBuf> {
    let pads = enumerate_controllers();
    let enabled = profile.enabled_slots();
    let specs: Vec<_> = enabled.iter().map(|(_, s)| s.device.as_str()).collect();
    let index = enabled
        .iter()
        .position(|(id, _)| *id == slot)
        .context("未启用该槽位")?;
    let pad = assign_devices(&specs, &pads, HashSet::new())[index].context("未连接实体手柄")?;
    anyhow::ensure!(pad.backend == "evdev", "需要 evdev 设备");
    Ok(pad.path.clone())
}
pub fn test_rumble(profile: &ControllerProfile, slot: SlotId) -> Result<()> {
    let path = selected_evdev(profile, slot)?;
    let mut motor = Motor::open(&path, profile.slot(slot).rumble.strength.max(0.25), 220)?;
    motor.pulse()?;
    std::thread::sleep(Duration::from_millis(260));
    Ok(())
}

struct Gyro {
    file: File,
    scale: [f64; 2],
    rates: [f64; 2],
    last: Instant,
    last_event: Instant,
    pose: Pose,
}
impl Gyro {
    fn find(pad: &PhysicalController) -> Option<Self> {
        let sys = |path: &Path| -> Option<PathBuf> {
            Path::new("/sys/class/input")
                .join(path.file_name()?)
                .join("device")
                .canonicalize()
                .ok()
        };
        let base = sys(&pad.path)?;
        for entry in fs::read_dir("/dev/input").ok()?.flatten() {
            let path = entry.path();
            if !entry.file_name().to_string_lossy().starts_with("event") {
                continue;
            }
            let Some(device) = sys(&path) else { continue };
            if device.parent() != base.parent() {
                continue;
            }
            let Some((_, id, _, true)) = inspect_evdev(&path) else {
                continue;
            };
            if (id.vendor, id.product) != (pad.vendor, pad.product) {
                continue;
            }
            let file = OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(&path)
                .ok()?;
            let resolution = |axis| {
                read_abs_info(file.as_raw_fd(), axis)
                    .map(|i| i.resolution)
                    .filter(|n| *n > 0)
            };
            let scale = [resolution(ABS_RZ)? as f64, resolution(ABS_RX)? as f64];
            return Some(Self {
                file,
                scale,
                rates: [0.; 2],
                last: Instant::now(),
                last_event: Instant::now(),
                pose: Pose::default(),
            });
        }
        None
    }
    fn sample(&mut self, cfg: &SlotConfig) -> Option<Pose> {
        let mut ev = InputEvent::default();
        for _ in 0..256 {
            let bytes = unsafe {
                std::slice::from_raw_parts_mut(
                    (&mut ev as *mut InputEvent).cast::<u8>(),
                    std::mem::size_of::<InputEvent>(),
                )
            };
            match self.file.read(bytes) {
                Ok(n) if n == bytes.len() => {
                    if ev.kind == EV_ABS
                        && let Some(i) = [ABS_RZ, ABS_RX].iter().position(|&a| a == ev.code)
                    {
                        let v = ev.value as f64 / self.scale[i];
                        self.rates[i] = if v.abs() < 0.025 { 0. } else { v };
                        self.last_event = Instant::now();
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                _ => return None,
            }
        }
        let dt = self.last.elapsed().as_secs_f64().min(0.03);
        self.last = Instant::now();
        if self.last_event.elapsed() > Duration::from_millis(100) {
            self.rates = [0.; 2];
        }
        let factor =
            dt / std::f64::consts::TAU * 8000. / cfg.motion.sensitivity.clamp(500., 200000.);
        self.pose.active = true;
        self.pose.yaw += self.rates[0] * factor * if cfg.motion.invert_yaw { -1. } else { 1. };
        self.pose.pitch = (self.pose.pitch
            + self.rates[1] * factor * if cfg.motion.invert_pitch { -1. } else { 1. })
        .clamp(-0.22, 0.22);
        Some(self.pose)
    }
}
#[derive(Default)]
pub(super) struct Extras {
    gyro: Option<Gyro>,
    motor: Option<Motor>,
    previous: u64,
    last: Option<Instant>,
}
impl Extras {
    pub(super) fn new(dev: Option<&PhysicalController>, cfg: &SlotConfig) -> Self {
        let mut out = Self::default();
        if let Some(pad) = dev
            && pad.backend == "evdev"
        {
            if cfg.motion.enabled && cfg.motion.source == MotionSource::ControllerImu {
                out.gyro = Gyro::find(pad);
                if out.gyro.is_none() {
                    tracing::warn!("no paired evdev gyro available");
                }
            }
            if cfg.rumble.enabled {
                out.motor = Motor::open(&pad.path, cfg.rumble.strength, 55).ok();
            }
        }
        out
    }
    pub(super) fn update(&mut self, state: &mut Controls, cfg: &SlotConfig) {
        state.motion = self.gyro.as_mut().and_then(|g| g.sample(cfg));
        if state.buttons & !self.previous & 0x3ff != 0
            && self
                .last
                .is_none_or(|t| t.elapsed() > Duration::from_millis(90))
            && let Some(m) = &mut self.motor
        {
            if m.pulse().is_err() {
                self.motor = None;
            }
            self.last = Some(Instant::now());
        }
        self.previous = state.buttons;
    }
}
