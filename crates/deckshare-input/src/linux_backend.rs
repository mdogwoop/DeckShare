//! Pure-Rust Linux evdev and joydev physical controller enumeration and multi-slot runtime.
//! Supports up to 8 simultaneously connected physical controllers with stable VID:PID#index binding.
use crate::{
    model::{
        ControllerProfile, MultiControllerMode, PhysicalPreset, SlotConfig, SlotId,
    },
    presets::{self, ABS_HAT0X, ABS_HAT0Y, ABS_RX, ABS_RY, ABS_RZ, ABS_X, ABS_Y, ABS_Z},
};
use anyhow::{Context, Result, bail};
use deckshare_core::feedback::Controls;
use serde::Serialize;
use std::{
    collections::{BTreeMap, HashSet},
    fs::{self, File, OpenOptions},
    io::{self, Read},
    os::{fd::AsRawFd, unix::fs::OpenOptionsExt},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

// Linux evdev ioctl definitions (x86_64/arm64 asm-generic/ioctl.h)
const IOC_NRBITS: u32 = 8;
const IOC_TYPEBITS: u32 = 8;
const IOC_SIZEBITS: u32 = 14;
const IOC_NRSHIFT: u32 = 0;
const IOC_TYPESHIFT: u32 = IOC_NRSHIFT + IOC_NRBITS;
const IOC_SIZESHIFT: u32 = IOC_TYPESHIFT + IOC_TYPEBITS;
const IOC_DIRSHIFT: u32 = IOC_SIZESHIFT + IOC_SIZEBITS;
const IOC_READ: u32 = 2;

const fn ior(ty: u8, nr: u8, size: usize) -> libc::c_ulong {
    ((IOC_READ << IOC_DIRSHIFT)
        | ((ty as u32) << IOC_TYPESHIFT)
        | ((nr as u32) << IOC_NRSHIFT)
        | ((size as u32) << IOC_SIZESHIFT)) as libc::c_ulong
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct InputId {
    bustype: u16,
    vendor: u16,
    product: u16,
    version: u16,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct InputAbsInfo {
    value: i32,
    minimum: i32,
    maximum: i32,
    fuzz: i32,
    flat: i32,
    resolution: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct InputEvent {
    tv_sec: libc::c_long,
    tv_usec: libc::c_long,
    kind: u16,
    code: u16,
    value: i32,
}

const EV_KEY: u16 = 0x01;
const EV_ABS: u16 = 0x03;

#[derive(Clone, Debug, Serialize)]
pub struct PhysicalController {
    pub stable_id: String,
    pub path: PathBuf,
    pub backend: String,
    pub name: String,
    pub vendor: u16,
    pub product: u16,
    pub detected_preset: PhysicalPreset,
    pub has_accelerometer: bool,
}

fn bit_is_set(buf: &[u8], bit: usize) -> bool {
    buf.get(bit / 8)
        .is_some_and(|byte| (byte & (1 << (bit % 8))) != 0)
}

fn inspect_evdev(path: &Path) -> Option<(String, InputId, bool, bool)> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let fd = file.as_raw_fd();

    let mut ev_bits = [0u8; 4];
    if unsafe { libc::ioctl(fd, ior(b'E', 0x20, ev_bits.len()) as _, ev_bits.as_mut_ptr()) } < 0 {
        return None;
    }
    let has_key = bit_is_set(&ev_bits, EV_KEY as usize);
    let has_abs = bit_is_set(&ev_bits, EV_ABS as usize);

    let mut key_bits = [0u8; 96];
    if has_key {
        let _ = unsafe {
            libc::ioctl(
                fd,
                ior(b'E', 0x20 + EV_KEY as u8, key_bits.len()) as _,
                key_bits.as_mut_ptr(),
            )
        };
    }

    let mut props = [0u8; 4];
    let _ = unsafe { libc::ioctl(fd, ior(b'E', 0x09, props.len()) as _, props.as_mut_ptr()) };
    let has_accel = bit_is_set(&props, 6); // INPUT_PROP_ACCELEROMETER

    let is_gamepad = has_key
        && (bit_is_set(&key_bits, presets::BTN_SOUTH as usize)
            || bit_is_set(&key_bits, presets::BTN_EAST as usize)
            || bit_is_set(&key_bits, 0x120)); // BTN_TRIGGER / joystick

    if !is_gamepad && !(has_abs && has_accel) {
        return None;
    }

    let mut id = InputId::default();
    let _ = unsafe {
        libc::ioctl(
            fd,
            ior(b'E', 0x02, std::mem::size_of::<InputId>()) as _,
            &mut id as *mut InputId,
        )
    };

    let mut name_buf = [0u8; 256];
    let n = unsafe { libc::ioctl(fd, ior(b'E', 0x06, name_buf.len()) as _, name_buf.as_mut_ptr()) };
    let name = if n > 0 {
        let len = name_buf.iter().position(|&b| b == 0).unwrap_or(name_buf.len());
        String::from_utf8_lossy(&name_buf[..len]).trim().to_owned()
    } else {
        path.file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "unknown".into())
    };

    Some((name, id, is_gamepad, has_accel))
}

fn read_abs_info(fd: libc::c_int, axis: u16) -> Option<InputAbsInfo> {
    let mut info = InputAbsInfo::default();
    let rc = unsafe {
        libc::ioctl(
            fd,
            ior(b'E', 0x40 + axis as u8, std::mem::size_of::<InputAbsInfo>()) as _,
            &mut info as *mut InputAbsInfo,
        )
    };
    (rc >= 0 && info.maximum > info.minimum).then_some(info)
}

/// Enumerate all connected Linux game controllers (evdev first, joydev fallback).
pub fn enumerate_controllers() -> Vec<PhysicalController> {
    let mut out = Vec::new();
    let mut seen_counts: BTreeMap<(u16, u16), usize> = BTreeMap::new();

    if let Ok(entries) = fs::read_dir("/dev/input") {
        let mut ev_paths: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .and_then(|s| s.to_str())
                    .is_some_and(|n| n.starts_with("event"))
            })
            .collect();
        ev_paths.sort();

        for path in ev_paths {
            if let Some((name, id, is_gamepad, has_accel)) = inspect_evdev(&path)
                && is_gamepad
            {
                let idx = seen_counts.entry((id.vendor, id.product)).or_insert(0);
                let stable_id = format!("id:{:04x}:{:04x}#{idx}", id.vendor, id.product);
                *idx += 1;
                let preset = presets::detect_preset(id.vendor, id.product, &name);
                out.push(PhysicalController {
                    stable_id,
                    path,
                    backend: "evdev".into(),
                    name,
                    vendor: id.vendor,
                    product: id.product,
                    detected_preset: preset,
                    has_accelerometer: has_accel,
                });
            }
        }
    }

    // Fallback: list /dev/input/js* if evdev returned nothing (e.g. restricted container).
    if out.is_empty()
        && let Ok(entries) = fs::read_dir("/dev/input")
    {
        let mut js_paths: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .and_then(|s| s.to_str())
                    .is_some_and(|n| n.starts_with("js"))
            })
            .collect();
        js_paths.sort();
        for path in js_paths {
            let name = path
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| "js".into());
            out.push(PhysicalController {
                stable_id: format!("js:{}", name.trim_start_matches("js")),
                path,
                backend: "joydev".into(),
                name: format!("Linux Joystick ({name})"),
                vendor: 0,
                product: 0,
                detected_preset: PhysicalPreset::Xbox,
                has_accelerometer: false,
            });
        }
    }

    out
}

enum OpenDevice {
    Evdev {
        file: File,
        abs_ranges: BTreeMap<u16, InputAbsInfo>,
        raw_axes: BTreeMap<u16, f32>,
        hat_x: i32,
        hat_y: i32,
        held_keys: HashSet<u16>,
    },
    Joydev {
        file: File,
        state: Controls,
    },
}

#[path = "haptics.rs"]
mod haptics;
pub use haptics::{probe_slot_hardware, selected_evdev, test_rumble};

struct ActiveSlot {
    extra: haptics::Extras,
    slot_id: SlotId,
    config: SlotConfig,
    preset: PhysicalPreset,
    bindings: [crate::mapping::Source;26],
    bound_path: Option<PathBuf>,
    device: Option<OpenDevice>,
    state: Controls,
}

impl ActiveSlot {
    fn open(slot_id: SlotId, config: SlotConfig, dev: Option<&PhysicalController>) -> Self {
        let state = Controls {
            slot: slot_id.protocol_index(),
            style: config.virtual_model.to_style(),
            ..Default::default()
        };
        let mut slot = Self {
            extra: Default::default(),
            slot_id,
            config,
            preset: PhysicalPreset::Generic,
            bindings: std::array::from_fn(|_|crate::mapping::Source::Off),
            bound_path: None,
            device: None,
            state,
        };
        slot.bind_device(dev);
        slot
    }

    fn bind_device(&mut self, dev: Option<&PhysicalController>) {
        let effective_preset = match (self.config.preset, dev) {
            (PhysicalPreset::Auto, Some(d)) => d.detected_preset,
            (PhysicalPreset::Auto, None) => PhysicalPreset::Generic,
            (explicit, _) => explicit,
        };
        self.preset = effective_preset;
        self.bindings = crate::mapping::resolve(&self.config, effective_preset);
        self.extra = haptics::Extras::new(dev, &self.config);
        self.bound_path = None;
        self.device = dev.and_then(|d| {
            let file = OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(&d.path)
                .ok()?;
            self.bound_path = Some(d.path.clone());
            if d.backend == "joydev" {
                Some(OpenDevice::Joydev {
                    file,
                    state: Controls {
                        slot: self.slot_id.protocol_index(),
                        style: self.config.virtual_model.to_style(),
                        ..Default::default()
                    },
                })
            } else {
                let fd = file.as_raw_fd();
                let mut abs_ranges = BTreeMap::new();
                for axis in [
                    ABS_X, ABS_Y, ABS_Z, ABS_RX, ABS_RY, ABS_RZ, ABS_HAT0X, ABS_HAT0Y,
                ] {
                    if let Some(info) = read_abs_info(fd, axis) {
                        abs_ranges.insert(axis, info);
                    }
                }
                Some(OpenDevice::Evdev {
                    file,
                    abs_ranges,
                    raw_axes: BTreeMap::new(),
                    hat_x: 0,
                    hat_y: 0,
                    held_keys: HashSet::new(),
                })
            }
        });
    }

    fn wants_device(&self) -> bool {
        !matches!(self.config.device.as_str(), "none" | "keyboard")
    }

    fn poll(&mut self) -> Controls {
        let Some(dev) = &mut self.device else {
            return self.state;
        };
        let mut disconnected = false;
        match dev {
            OpenDevice::Evdev {
                file,
                abs_ranges,
                raw_axes,
                hat_x,
                hat_y,
                held_keys,
            } => {
                let mut ev = InputEvent::default();
                let ev_size = std::mem::size_of::<InputEvent>();
                for _ in 0..128 {
                    let slice = unsafe {
                        std::slice::from_raw_parts_mut((&mut ev as *mut InputEvent).cast::<u8>(), ev_size)
                    };
                    match file.read(slice) {
                        Ok(n) if n == ev_size => match ev.kind {
                            EV_KEY => {
                                if ev.value != 0 {
                                    held_keys.insert(ev.code);
                                } else {
                                    held_keys.remove(&ev.code);
                                }
                            }
                            EV_ABS => match ev.code {
                                ABS_HAT0X => *hat_x = ev.value,
                                ABS_HAT0Y => *hat_y = ev.value,
                                axis => {
                                    let norm = if let Some(info) = abs_ranges.get(&axis) {
                                        let span = (info.maximum - info.minimum) as f32;
                                        if axis == ABS_Z || axis == ABS_RZ {
                                            ((ev.value - info.minimum) as f32 / span).clamp(0.0, 1.0)
                                        } else {
                                            (((ev.value - info.minimum) as f32 / span) * 2.0 - 1.0)
                                                .clamp(-1.0, 1.0)
                                        }
                                    } else {
                                        (ev.value as f32 / 32767.0).clamp(-1.0, 1.0)
                                    };
                                    raw_axes.insert(axis, norm);
                                }
                            },
                            _ => {}
                        },
                        Ok(0) => {
                            disconnected = true;
                            break;
                        }
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                        Err(_) => {
                            disconnected = true;
                            break;
                        }
                        _ => break,
                    }
                }

                if !disconnected {
                    raw_axes.insert(ABS_HAT0X, *hat_x as f32);
                    raw_axes.insert(ABS_HAT0Y, *hat_y as f32);
                    let input = crate::mapping::Raw { keys: held_keys, axes: raw_axes };
                    (self.state.buttons, self.state.axes) = input.output(&self.config, &self.bindings, self.state.buttons);
                }
            }
            OpenDevice::Joydev { file, state } => {
                if read_joydev_events(file, state).is_err() {
                    disconnected = true;
                } else {
                    self.state = *state;
                }
            }
        }

        if disconnected {
            tracing::warn!(
                slot = %self.slot_id,
                path = ?self.bound_path,
                "physical controller disconnected; will auto-rebind when Steam Input or device returns"
            );
            self.extra = Default::default();
            self.state.motion = None;
            self.device = None;
            self.bound_path = None;
            self.state.buttons = 0;
            self.state.axes = [0; 4];
        }
        self.extra.update(&mut self.state, &self.config);
        self.state
    }
}

/// Legacy Linux joydev reader (compatible with `/dev/input/jsN`).
pub fn read_joydev_events(js: &mut impl Read, state: &mut Controls) -> Result<()> {
    let mut event = [0u8; 8];
    for _ in 0..64 {
        match js.read(&mut event) {
            Ok(8) => {}
            Ok(_) => bail!("joystick disconnected or short event"),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
            Err(e) => return Err(e.into()),
        }
        let v = i32::from(i16::from_ne_bytes([event[4], event[5]]));
        let mut button = |bit: u32, pressed: bool| {
            state.buttons &= !(1u64 << bit);
            state.buttons |= u64::from(pressed) << bit;
        };
        match (event[6] & 0x7f, event[7]) {
            (1, n @ (0..=7 | 9..=10)) => {
                button([1, 0, 3, 2, 6, 7, 11, 10, 0, 4, 5][usize::from(n)], v != 0);
            }
            (2, n @ (0 | 1 | 3 | 4)) => {
                let axis = [0, 1, 0, 2, 3][usize::from(n)];
                state.axes[axis] = if v.abs() < 4096 {
                    0
                } else if axis % 2 == 1 {
                    -v
                } else {
                    v
                };
            }
            (2, 2) => button(8, v > -24000),
            (2, 5) => button(9, v > -24000),
            (2, 6) => {
                button(12, v < 0);
                button(14, v > 0);
            }
            (2, 7) => {
                button(13, v < 0);
                button(15, v > 0);
            }
            _ => {}
        }
    }
    Ok(())
}

impl PhysicalController {
    /// Prefer a persistent device identifier, then a physical port, then the legacy index.
    pub fn binding_key(&self) -> String {
        if self.backend == "evdev" && let Some(event) = self.path.file_name() {
            let sys = Path::new("/sys/class/input").join(event).join("device");
            for attr in ["uniq", "phys"] {
                if let Ok(value) = fs::read_to_string(sys.join(attr))
                    && !value.trim().is_empty() && value.trim() != "00:00:00:00:00:00"
                {
                    return format!("{}:{:04x}:{:04x}:{}", attr, self.vendor, self.product, value.trim());
                }
            }
        }
        self.stable_id.clone()
    }
}

fn match_slot_device<'a>(
    spec: &str,
    physical: &'a [PhysicalController],
    used_paths: &HashSet<PathBuf>,
) -> Option<&'a PhysicalController> {
    physical.iter().find(|d| !used_paths.contains(&d.path) && match spec {
        "none" | "keyboard" => false,
        "auto" => true,
        s if s.starts_with("evdev:") => d.path == Path::new(&s[6..]),
        s if s.starts_with("js:") => d.path == PathBuf::from(format!("/dev/input/js{}", &s[3..])),
        s => d.stable_id == s || d.binding_key() == s,
    })
}

fn assign_devices<'a>(
    specs: &[&str], physical: &'a [PhysicalController], mut used: HashSet<PathBuf>,
) -> Vec<Option<&'a PhysicalController>> {
    let mut result = vec![None; specs.len()];
    // Explicit assignments take precedence over automatic slots, even after hotplug.
    for auto in [false, true] {
        for (i, &spec) in specs.iter().enumerate() {
            if (spec == "auto") == auto
                && let Some(dev) = match_slot_device(spec, physical, &used)
            {
                used.insert(dev.path.clone());
                result[i] = Some(dev);
            }
        }
    }
    result
}

/// Multi-slot input runtime managing up to 8 concurrent physical controllers with hot-plug recovery.
pub struct MultiControllerRuntime {
    mode: MultiControllerMode,
    slots: Vec<ActiveSlot>,
    last_scan: Instant,
    desktop: crate::desktop::Input,
}

impl MultiControllerRuntime {
    pub fn from_profile(profile: &ControllerProfile) -> Self {
        let physical = enumerate_controllers();
        let enabled = profile.enabled_slots();
        let specs: Vec<_> = enabled.iter().map(|(_, c)| c.device.as_str()).collect();
        let assignments = assign_devices(&specs, &physical, HashSet::new());
        let mut slots = Vec::new();
        for ((slot_id, cfg), matched) in enabled.into_iter().zip(assignments) {
            if let Some(dev) = matched {
                tracing::info!(
                    slot = %slot_id,
                    device = %dev.name,
                    path = %dev.path.display(),
                    stable_id = %dev.stable_id,
                    backend = %dev.backend,
                    virtual_model = cfg.virtual_model.as_str(),
                    "bound physical controller to slot"
                );
            } else if !matches!(cfg.device.as_str(), "none" | "keyboard") {
                tracing::warn!(
                    slot = %slot_id,
                    device_spec = %cfg.device,
                    detected_count = physical.len(),
                    "no physical controller bound yet; will keep polling for hot-plug"
                );
            }
            slots.push(ActiveSlot::open(slot_id, cfg.clone(), matched));
        }

        if slots.is_empty() {
            let neutral = SlotConfig { device: "none".into(), ..SlotConfig::default() };
            slots.push(ActiveSlot::open(SlotId::P1, neutral, None));
        }

        Self {
            mode: profile.multi_controller_mode,
            slots,
            last_scan: Instant::now(),
            desktop: Default::default(),
        }
    }

    fn try_rebind_disconnected(&mut self) {
        if self.last_scan.elapsed() < Duration::from_millis(400) {
            return;
        }
        let needs_bind = self
            .slots
            .iter()
            .any(|s| s.device.is_none() && s.wants_device());
        if !needs_bind {
            return;
        }
        self.last_scan = Instant::now();
        let physical = enumerate_controllers();
        if physical.is_empty() {
            return;
        }
        let used = self.slots.iter().filter_map(|s| s.bound_path.clone()).collect();
        let specs: Vec<_> = self.slots.iter().map(|s| {
            if s.device.is_some() { "none" } else { s.config.device.as_str() }
        }).collect();
        let assignments = assign_devices(&specs, &physical, used);
        for (slot, matched) in self.slots.iter_mut().zip(assignments) {
            if let Some(dev) = matched {
                slot.bind_device(Some(dev));
                if slot.device.is_some() {
                    tracing::info!(
                        slot = %slot.slot_id,
                        device = %dev.name,
                        path = %dev.path.display(),
                        stable_id = %dev.stable_id,
                        backend = %dev.backend,
                        "hot-plugged physical controller to slot"
                    );
                }
            }
        }
    }

    pub fn active_slot_count(&self) -> usize {
        self.slots.len()
    }

    pub fn preview_input(&self,id:SlotId)->(PhysicalPreset,Option<Vec<crate::mapping::Source>>){
        let Some(slot)=self.slots.iter().find(|s|s.slot_id==id) else{return (PhysicalPreset::Generic,None)};
        let pressed=match &slot.device {
            Some(OpenDevice::Evdev{raw_axes,held_keys,..})=>Some(crate::mapping::Raw{keys:held_keys,axes:raw_axes}.pressed()),
            _=>None
        };
        (slot.preset,pressed)
    }

    pub fn desktop_event(&mut self, data: &[u8]) {
        self.desktop.receive(data);
    }

    pub fn poll_all(&mut self) -> Vec<(SlotId, Controls)> {
        self.try_rebind_disconnected();
        let raw: Vec<(SlotId, Controls)> = self
            .slots
            .iter_mut()
            .map(|s| {
                let mut state = s.poll();
                if s.slot_id == SlotId::P1 {
                    self.desktop.apply(&s.config, &mut state);
                }
                (s.slot_id, state)
            })
            .collect();

        match self.mode {
            MultiControllerMode::PerSlot => raw,
            MultiControllerMode::MergeToP1 => {
                let mut merged = raw
                    .first()
                    .map(|(_, c)| *c)
                    .unwrap_or_default();
                merged.slot = 0;
                for (_, c) in raw.iter().skip(1) {
                    merged.buttons |= c.buttons;
                    for i in 0..4 {
                        if c.axes[i].abs() > merged.axes[i].abs() {
                            merged.axes[i] = c.axes[i];
                        }
                    }
                }
                vec![(SlotId::P1, merged)]
            }
        }
    }
}

/// Interactive single-button capture on an evdev controller (for `deckshare controller map`).
pub fn capture_single_button(path: &Path, timeout: Duration) -> Result<Option<u16>> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        .with_context(|| format!("failed to open input device {}", path.display()))?;
    let ev_size = std::mem::size_of::<InputEvent>();
    let mut ev = InputEvent::default();

    // Drain any buffered events first.
    loop {
        let slice = unsafe {
            std::slice::from_raw_parts_mut((&mut ev as *mut InputEvent).cast::<u8>(), ev_size)
        };
        match file.read(slice) {
            Ok(n) if n == ev_size => continue,
            _ => break,
        }
    }

    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        let slice = unsafe {
            std::slice::from_raw_parts_mut((&mut ev as *mut InputEvent).cast::<u8>(), ev_size)
        };
        match file.read(slice) {
            Ok(n) if n == ev_size => {
                if ev.kind == EV_KEY && ev.value == 1 {
                    return Ok(Some(ev.code));
                }
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => return Err(e.into()),
            _ => break,
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_slots_win_and_devices_are_exclusive() {
        let pads = [0, 1].map(|n| PhysicalController {
            stable_id: format!("id:0001:0002#{n}"),
            path: PathBuf::from(format!("/mock/event{n}")),
            backend: "mock".into(), name: "Pad".into(), vendor: 1, product: 2,
            detected_preset: PhysicalPreset::Generic, has_accelerometer: false,
        });
        let key = &pads[0].stable_id;
        let result = assign_devices(&["auto", key, "evdev:/mock/event0"], &pads, HashSet::new());
        assert_eq!(result[0].unwrap().path, pads[1].path);
        assert_eq!(result[1].unwrap().path, pads[0].path);
        assert!(result[2].is_none());
        let hot = assign_devices(&["auto", key], &pads, HashSet::from([pads[1].path.clone()]));
        assert!(hot[0].is_none());
        assert_eq!(hot[1].unwrap().path, pads[0].path);
    }

    #[test]
    fn maps_joydev_buttons_and_axes() {
        let mut state = Controls::default();
        let mut events = Vec::new();
        for (kind, number, value) in [(129, 0, 1i16), (2, 1, -8192), (2, 6, -32767), (2, 6, 32767)]
        {
            events.extend([0u8; 4]);
            events.extend(value.to_ne_bytes());
            events.extend([kind, number]);
        }
        struct WouldBlock;
        impl Read for WouldBlock {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::ErrorKind::WouldBlock.into())
            }
        }
        let mut input = events.as_slice().chain(WouldBlock);
        read_joydev_events(&mut input, &mut state).unwrap();
        assert_eq!(state.buttons, (1 << 1) | (1 << 14));
        assert_eq!(state.axes, [0, 8192, 0, 0]);
    }
}
