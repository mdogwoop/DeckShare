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

/// Probe whether the slot's currently assigned physical controller exposes
/// paired evdev gyro hardware (or Steam Deck hidraw IMU) and/or Linux force-feedback rumble hardware.
pub fn probe_slot_hardware(profile: &ControllerProfile, slot: SlotId) -> (bool, bool) {
    let pads = enumerate_controllers();
    let enabled = profile.enabled_slots();
    let specs: Vec<_> = enabled.iter().map(|(_, s)| s.device.as_str()).collect();
    let Some(index) = enabled.iter().position(|(id, _)| *id == slot) else {
        return (false, false);
    };
    let Some(pad) = assign_devices(&specs, &pads, HashSet::new())[index] else {
        return (false, false);
    };
    if pad.backend != "evdev" {
        return (false, false);
    }
    let has_gyro = Gyro::is_available(pad);
    let has_rumble = Motor::open(&pad.path, 0.25, 40).is_ok();
    (has_gyro, has_rumble)
}

const STEAM_DECK_VID: u16 = 0x28de;
const XBOX360_VID: u16 = 0x045e;
const XBOX360_PID: u16 = 0x028e;
/// Steam Deck raw gyro full scale is ±2000 deg/s across signed 16-bit (-32768..32767).
const STEAM_DECK_GYRO_RAD_PER_LSB: f64 =
    (2000.0 / 32768.0) * (std::f64::consts::PI / 180.0);

fn is_steam_deck_pad(pad: &PhysicalController) -> bool {
    if pad.vendor == STEAM_DECK_VID {
        return true;
    }
    if pad.vendor == XBOX360_VID && pad.product == XBOX360_PID {
        // Steam Input exposes the Steam Deck built-in controller as a virtual Xbox 360 pad in Gaming Mode.
        return true;
    }
    let lower = pad.name.to_ascii_lowercase();
    lower.contains("steam") || lower.contains("deck") || lower.contains("valve")
}

/// Locate the Steam Deck controller's vendor-defined hidraw node (`28de:1205`, USB interface `02`).
fn find_steam_deck_hidraw() -> Option<PathBuf> {
    let entries = fs::read_dir("/sys/class/hidraw").ok()?;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let sys_dir = entry.path();
        let uevent = fs::read_to_string(sys_dir.join("device/uevent")).ok()?;
        let is_deck = uevent.lines().any(|line| {
            if let Some(id) = line.strip_prefix("HID_ID=") {
                let up = id.to_ascii_uppercase();
                up.contains("28DE") && up.contains("1205")
            } else {
                false
            }
        });
        if !is_deck {
            continue;
        }
        let ifnum = fs::read_to_string(sys_dir.join("device/../bInterfaceNumber"))
            .unwrap_or_default();
        if ifnum.trim() != "02" {
            continue;
        }
        let dev_path = Path::new("/dev").join(name);
        if dev_path.exists() {
            return Some(dev_path);
        }
    }
    None
}

/// Parse a 64-byte Steam Deck HID input report (`0x01 / 0x09`) into `(accel_xyz, gyro_xyz)`.
pub(crate) fn parse_steam_deck_imu_report(data: &[u8]) -> Option<([i16; 3], [i16; 3])> {
    if data.len() < 36 || data[0] != 0x01 || data[2] != 0x09 {
        return None;
    }
    let i16_le = |off: usize| i16::from_le_bytes([data[off], data[off + 1]]);
    let accel = [i16_le(24), i16_le(26), i16_le(28)];
    let gyro = [i16_le(30), i16_le(32), i16_le(34)];
    Some((accel, gyro))
}

/// Build the 65-byte Linux `HIDIOCSFEATURE` payload to enable Steam Deck raw accel + gyro (`0x18`).
pub(crate) fn steam_deck_imu_wake_feature_report() -> [u8; 65] {
    let mut buf = [0u8; 65];
    buf[0] = 0x00; // Report ID
    buf[1] = 0x87; // ID_SET_SETTINGS_VALUES
    buf[2] = 0x03; // Payload length: 1-byte setting ID + 2-byte value
    buf[3] = 0x30; // SETTING_IMU_MODE
    buf[4] = 0x18; // ACCEL (0x08) | GYRO (0x10)
    buf[5] = 0x00;
    buf
}

fn send_steam_deck_imu_wake(file: &File) -> io::Result<()> {
    let mut buf = steam_deck_imu_wake_feature_report();
    // Linux HIDIOCSFEATURE(len) = _IOWR('H', 0x06, len) = 0xC0004806 | (len << 16)
    let request = 0xC000_4806u64 | ((buf.len() as u64) << 16);
    let rc = unsafe { libc::ioctl(file.as_raw_fd(), request as _, buf.as_mut_ptr()) };
    if rc < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

struct EvdevGyro {
    file: File,
    scale: [f64; 2],
    rates: [f64; 2],
    last: Instant,
    last_event: Instant,
    pose: Pose,
}

impl EvdevGyro {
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
        integrate_pose(&mut self.pose, self.rates, dt, cfg);
        Some(self.pose)
    }
}

struct SteamDeckHidrawGyro {
    file: File,
    rates: [f64; 2],
    last: Instant,
    last_event: Instant,
    last_nonzero: Instant,
    last_wake: Instant,
    pose: Pose,
}

impl SteamDeckHidrawGyro {
    fn is_available(pad: &PhysicalController) -> bool {
        if !is_steam_deck_pad(pad) {
            return false;
        }
        let Some(path) = find_steam_deck_hidraw() else {
            return false;
        };
        OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&path)
            .is_ok()
    }

    fn open(pad: &PhysicalController) -> Option<Self> {
        if !is_steam_deck_pad(pad) {
            return None;
        }
        let path = find_steam_deck_hidraw()?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&path)
            .ok()?;
        let _ = send_steam_deck_imu_wake(&file);
        tracing::info!(hidraw = %path.display(), "opened Steam Deck hidraw IMU");
        let now = Instant::now();
        Some(Self {
            file,
            rates: [0.; 2],
            last: now,
            last_event: now,
            last_nonzero: now,
            last_wake: now,
            pose: Pose::default(),
        })
    }

    fn sample(&mut self, cfg: &SlotConfig) -> Option<Pose> {
        let mut buf = [0u8; 64];
        let mut saw_report = false;
        for _ in 0..64 {
            match self.file.read(&mut buf) {
                Ok(n) if n >= 36 => {
                    if let Some((accel, gyro)) = parse_steam_deck_imu_report(&buf[..n]) {
                        saw_report = true;
                        let nonzero = accel.iter().chain(gyro.iter()).any(|&v| v != 0);
                        if nonzero {
                            // Map Steam Deck gyro axes: gz -> yaw, gx -> pitch (matching EvdevGyro [ABS_RZ, ABS_RX])
                            let yaw_rad_s = gyro[2] as f64 * STEAM_DECK_GYRO_RAD_PER_LSB;
                            let pitch_rad_s = gyro[0] as f64 * STEAM_DECK_GYRO_RAD_PER_LSB;
                            self.rates[0] = if yaw_rad_s.abs() < 0.03 { 0.0 } else { yaw_rad_s };
                            self.rates[1] = if pitch_rad_s.abs() < 0.03 { 0.0 } else { pitch_rad_s };
                            self.last_event = Instant::now();
                            self.last_nonzero = self.last_event;
                        }
                    }
                }
                Ok(_) => continue,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                _ => return None,
            }
        }
        // If Steam Input reset IMU mode to idle (all-zero reports), lazily re-enable it.
        if saw_report
            && self.last_nonzero.elapsed() > Duration::from_millis(250)
            && self.last_wake.elapsed() > Duration::from_secs(1)
        {
            let _ = send_steam_deck_imu_wake(&self.file);
            self.last_wake = Instant::now();
        }
        let dt = self.last.elapsed().as_secs_f64().min(0.03);
        self.last = Instant::now();
        if self.last_event.elapsed() > Duration::from_millis(100) {
            self.rates = [0.; 2];
        }
        integrate_pose(&mut self.pose, self.rates, dt, cfg);
        Some(self.pose)
    }
}

fn integrate_pose(pose: &mut Pose, rates: [f64; 2], dt: f64, cfg: &SlotConfig) {
    let factor =
        dt / std::f64::consts::TAU * 8000. / cfg.motion.sensitivity.clamp(500., 200000.);
    pose.active = true;
    pose.yaw += rates[0] * factor * if cfg.motion.invert_yaw { -1. } else { 1. };
    pose.pitch = (pose.pitch
        + rates[1] * factor * if cfg.motion.invert_pitch { -1. } else { 1. })
    .clamp(-0.22, 0.22);
}

enum Gyro {
    Evdev(EvdevGyro),
    SteamDeckHidraw(SteamDeckHidrawGyro),
}

impl Gyro {
    fn is_available(pad: &PhysicalController) -> bool {
        EvdevGyro::find(pad).is_some() || SteamDeckHidrawGyro::is_available(pad)
    }

    fn find(pad: &PhysicalController) -> Option<Self> {
        if let Some(ev) = EvdevGyro::find(pad) {
            return Some(Self::Evdev(ev));
        }
        SteamDeckHidrawGyro::open(pad).map(Self::SteamDeckHidraw)
    }

    fn sample(&mut self, cfg: &SlotConfig) -> Option<Pose> {
        match self {
            Self::Evdev(g) => g.sample(cfg),
            Self::SteamDeckHidraw(g) => g.sample(cfg),
        }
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
                    tracing::debug!("no paired evdev gyro available for this controller");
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_steam_deck_hid_report_09_imu_values() {
        let mut pkt = [0u8; 64];
        pkt[0] = 0x01;
        pkt[2] = 0x09;
        pkt[3] = 0x40;
        pkt[24..26].copy_from_slice(&(-167i16).to_le_bytes());
        pkt[26..28].copy_from_slice(&(-234i16).to_le_bytes());
        pkt[28..30].copy_from_slice(&16062i16.to_le_bytes());
        pkt[30..32].copy_from_slice(&120i16.to_le_bytes());
        pkt[32..34].copy_from_slice(&(-45i16).to_le_bytes());
        pkt[34..36].copy_from_slice(&340i16.to_le_bytes());

        let (accel, gyro) = parse_steam_deck_imu_report(&pkt).expect("valid 0x09 report");
        assert_eq!(accel, [-167, -234, 16062]);
        assert_eq!(gyro, [120, -45, 340]);

        pkt[2] = 0x04;
        assert!(parse_steam_deck_imu_report(&pkt).is_none());
        assert!(parse_steam_deck_imu_report(&pkt[..10]).is_none());
    }

    #[test]
    fn builds_valid_steam_deck_imu_wake_feature_report() {
        let rep = steam_deck_imu_wake_feature_report();
        assert_eq!(rep.len(), 65);
        assert_eq!(&rep[0..6], &[0x00, 0x87, 0x03, 0x30, 0x18, 0x00]);
    }

    #[test]
    fn recognizes_steam_deck_and_virtual_xbox360_pads() {
        let make_pad = |vid, pid, name: &str| PhysicalController {
            stable_id: format!("{vid:04x}:{pid:04x}#0"),
            name: name.into(),
            path: PathBuf::from("/dev/input/event0"),
            backend: "evdev".into(),
            vendor: vid,
            product: pid,
            has_accelerometer: false,
            detected_preset: crate::presets::detect_preset(vid, pid, name),
        };
        assert!(is_steam_deck_pad(&make_pad(0x28de, 0x1205, "Steam Deck")));
        assert!(is_steam_deck_pad(&make_pad(0x28de, 0x11ff, "Steam Virtual Gamepad")));
        assert!(is_steam_deck_pad(&make_pad(0x045e, 0x028e, "Microsoft X-Box 360 pad")));
        assert!(!is_steam_deck_pad(&make_pad(0x054c, 0x0ce6, "DualSense Wireless Controller")));
    }
}
