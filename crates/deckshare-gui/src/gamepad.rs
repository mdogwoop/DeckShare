//! Resilient multi-device Linux evdev + joydev gamepad navigator for Steam Deck GameScope.
//!
//! Automatically binds ALL connected Linux gamepads (via `deckshare_input::linux_backend::enumerate_controllers`
//! + `/dev/input/js*` fallback), handles Steam Input hot-plug re-creation seamlessly, fires
//! D-pad/stick directions instantaneously on press edge with smooth hold auto-repeat, and supports
//! L1+R1+Menu (≡) and View+Menu chords for toggling the in-stream Quick Menu overlay.
use deckshare_input::{
    linux_backend::enumerate_controllers,
    presets::{
        ABS_HAT0X, ABS_HAT0Y, ABS_X, ABS_Y, BTN_DPAD_DOWN, BTN_DPAD_LEFT, BTN_DPAD_RIGHT,
        BTN_DPAD_UP, BTN_EAST, BTN_NORTH, BTN_SELECT, BTN_SOUTH, BTN_START, BTN_TL, BTN_TR,
        BTN_WEST,
    },
};
use std::{
    collections::{BTreeMap, HashSet},
    fs::{self, File, OpenOptions},
    io::{self, Read},
    os::{fd::AsRawFd, unix::fs::OpenOptionsExt},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PadNavEvent {
    Up,
    Down,
    Left,
    Right,
    Confirm,
    Back,
    X,
    Y,
    Menu,
    L1,
    R1,
    QuickMenuChord,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct EvdevEvent {
    tv_sec: libc::c_long,
    tv_usec: libc::c_long,
    kind: u16,
    code: u16,
    value: i32,
}

const EV_KEY: u16 = 0x01;
const EV_ABS: u16 = 0x03;

const JS_EVENT_BUTTON: u8 = 0x01;
const JS_EVENT_AXIS: u8 = 0x02;
const JS_EVENT_INIT: u8 = 0x80;

const REPEAT_INITIAL: Duration = Duration::from_millis(340);
const REPEAT_INTERVAL: Duration = Duration::from_millis(120);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Dir {
    Up,
    Down,
    Left,
    Right,
}

impl Dir {
    fn to_event(self) -> PadNavEvent {
        match self {
            Self::Up => PadNavEvent::Up,
            Self::Down => PadNavEvent::Down,
            Self::Left => PadNavEvent::Left,
            Self::Right => PadNavEvent::Right,
        }
    }
}

struct DirRepeater {
    held: Option<Dir>,
    next_fire: Instant,
}

impl DirRepeater {
    fn new() -> Self {
        Self {
            held: None,
            next_fire: Instant::now(),
        }
    }

    fn set(&mut self, dir: Option<Dir>, emit: &impl Fn(PadNavEvent)) {
        if dir == self.held {
            return;
        }
        self.held = dir;
        if let Some(d) = dir {
            emit(d.to_event());
            self.next_fire = Instant::now() + REPEAT_INITIAL;
        }
    }

    fn tick(&mut self, emit: &impl Fn(PadNavEvent)) {
        if let Some(d) = self.held
            && Instant::now() >= self.next_fire
        {
            emit(d.to_event());
            self.next_fire = Instant::now() + REPEAT_INTERVAL;
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct EvdevAbsInfo {
    value: i32,
    minimum: i32,
    maximum: i32,
    fuzz: i32,
    flat: i32,
    resolution: i32,
}

fn read_evdev_axis_range(fd: libc::c_int, axis: u16) -> (i32, i32) {
    let mut info = EvdevAbsInfo::default();
    let req: libc::c_ulong = ((2u32 << 30)
        | ((b'E' as u32) << 8)
        | ((0x40 + axis as u8) as u32)
        | ((std::mem::size_of::<EvdevAbsInfo>() as u32) << 16))
        as libc::c_ulong;
    let rc = unsafe { libc::ioctl(fd, req as _, &mut info as *mut EvdevAbsInfo) };
    if rc >= 0 && info.maximum > info.minimum {
        (info.minimum, info.maximum)
    } else {
        (-32767, 32767)
    }
}

fn norm_axis(val: i32, range: (i32, i32)) -> f32 {
    let span = (range.1 - range.0) as f32;
    if span <= 0.0 {
        return 0.0;
    }
    (((val - range.0) as f32 / span) * 2.0 - 1.0).clamp(-1.0, 1.0)
}

enum NavSource {
    Evdev {
        file: File,
        hat_x: i32,
        hat_y: i32,
        stick_x: f32,
        stick_y: f32,
        x_range: (i32, i32),
        y_range: (i32, i32),
        dpad_x: i32,
        dpad_y: i32,
        l1: bool,
        r1: bool,
        select: bool,
    },
    Joydev {
        file: File,
        hat_x: i16,
        hat_y: i16,
        stick_x: i16,
        stick_y: i16,
        l1: bool,
        r1: bool,
        select: bool,
    },
}

impl NavSource {
    fn current_dir(&self) -> Option<Dir> {
        let (x, y) = match self {
            Self::Evdev {
                hat_x,
                hat_y,
                stick_x,
                stick_y,
                dpad_x,
                dpad_y,
                ..
            } => {
                let dx = if *hat_x != 0 {
                    *hat_x
                } else if *dpad_x != 0 {
                    *dpad_x
                } else if *stick_x < -0.45 {
                    -1
                } else if *stick_x > 0.45 {
                    1
                } else {
                    0
                };
                let dy = if *hat_y != 0 {
                    *hat_y
                } else if *dpad_y != 0 {
                    *dpad_y
                } else if *stick_y < -0.45 {
                    -1
                } else if *stick_y > 0.45 {
                    1
                } else {
                    0
                };
                (dx, dy)
            }
            Self::Joydev {
                hat_x,
                hat_y,
                stick_x,
                stick_y,
                ..
            } => {
                let dx = if *hat_x < -12000 || *stick_x < -15000 {
                    -1
                } else if *hat_x > 12000 || *stick_x > 15000 {
                    1
                } else {
                    0
                };
                let dy = if *hat_y < -12000 || *stick_y < -15000 {
                    -1
                } else if *hat_y > 12000 || *stick_y > 15000 {
                    1
                } else {
                    0
                };
                (dx, dy)
            }
        };
        if y < 0 {
            Some(Dir::Up)
        } else if y > 0 {
            Some(Dir::Down)
        } else if x < 0 {
            Some(Dir::Left)
        } else if x > 0 {
            Some(Dir::Right)
        } else {
            None
        }
    }

    /// Poll pending events; returns `false` if the device disconnected (`ENODEV` / EOF).
    fn poll(&mut self, emit: &impl Fn(PadNavEvent)) -> bool {
        match self {
            Self::Evdev {
                file,
                hat_x,
                hat_y,
                stick_x,
                stick_y,
                x_range,
                y_range,
                dpad_x,
                dpad_y,
                l1,
                r1,
                select,
            } => {
                let mut ev = EvdevEvent::default();
                let ev_size = std::mem::size_of::<EvdevEvent>();
                for _ in 0..64 {
                    let slice = unsafe {
                        std::slice::from_raw_parts_mut(
                            (&mut ev as *mut EvdevEvent).cast::<u8>(),
                            ev_size,
                        )
                    };
                    match file.read(slice) {
                        Ok(n) if n == ev_size => match ev.kind {
                            EV_KEY => {
                                let pressed = ev.value != 0;
                                match ev.code {
                                    BTN_SOUTH if pressed => emit(PadNavEvent::Confirm),
                                    BTN_EAST if pressed => emit(PadNavEvent::Back),
                                    BTN_NORTH if pressed => emit(PadNavEvent::X), // Xbox X (left)
                                    BTN_WEST if pressed => emit(PadNavEvent::Y),  // Xbox Y (top)
                                    BTN_TL => {
                                        *l1 = pressed;
                                        if pressed {
                                            emit(PadNavEvent::L1);
                                        }
                                    }
                                    BTN_TR => {
                                        *r1 = pressed;
                                        if pressed {
                                            emit(PadNavEvent::R1);
                                        }
                                    }
                                    BTN_SELECT => *select = pressed,
                                    BTN_START if pressed => {
                                        if (*l1 && *r1) || *select {
                                            emit(PadNavEvent::QuickMenuChord);
                                        } else {
                                            emit(PadNavEvent::Menu);
                                        }
                                    }
                                    BTN_DPAD_LEFT => *dpad_x = if pressed { -1 } else { 0 },
                                    BTN_DPAD_RIGHT => *dpad_x = if pressed { 1 } else { 0 },
                                    BTN_DPAD_UP => *dpad_y = if pressed { -1 } else { 0 },
                                    BTN_DPAD_DOWN => *dpad_y = if pressed { 1 } else { 0 },
                                    _ => {}
                                }
                            }
                            EV_ABS => match ev.code {
                                ABS_HAT0X => *hat_x = ev.value,
                                ABS_HAT0Y => *hat_y = ev.value,
                                ABS_X => *stick_x = norm_axis(ev.value, *x_range),
                                ABS_Y => *stick_y = norm_axis(ev.value, *y_range),
                                _ => {}
                            },
                            _ => {}
                        },
                        Ok(0) => return false,
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                        Err(_) => return false,
                        _ => break,
                    }
                }
                true
            }
            Self::Joydev {
                file,
                hat_x,
                hat_y,
                stick_x,
                stick_y,
                l1,
                r1,
                select,
            } => {
                let mut raw = [0u8; 8];
                for _ in 0..64 {
                    match file.read(&mut raw) {
                        Ok(8) => {
                            let val = i16::from_le_bytes([raw[4], raw[5]]);
                            let kind = raw[6];
                            let num = raw[7];
                            if kind & JS_EVENT_INIT != 0 {
                                continue;
                            }
                            match kind {
                                JS_EVENT_BUTTON => {
                                    let pressed = val != 0;
                                    match num {
                                        0 if pressed => emit(PadNavEvent::Confirm),
                                        1 if pressed => emit(PadNavEvent::Back),
                                        2 if pressed => emit(PadNavEvent::X),
                                        3 if pressed => emit(PadNavEvent::Y),
                                        4 => {
                                            *l1 = pressed;
                                            if pressed {
                                                emit(PadNavEvent::L1);
                                            }
                                        }
                                        5 => {
                                            *r1 = pressed;
                                            if pressed {
                                                emit(PadNavEvent::R1);
                                            }
                                        }
                                        6 => *select = pressed,
                                        7 if pressed => {
                                            if (*l1 && *r1) || *select {
                                                emit(PadNavEvent::QuickMenuChord);
                                            } else {
                                                emit(PadNavEvent::Menu);
                                            }
                                        }
                                        _ => {}
                                    }
                                }
                                JS_EVENT_AXIS => match num {
                                    0 => *stick_x = val,
                                    1 => *stick_y = val,
                                    6 => *hat_x = val,
                                    7 => *hat_y = val,
                                    _ => {}
                                },
                                _ => {}
                            }
                        }
                        Ok(_) => return false,
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                        Err(_) => return false,
                    }
                }
                true
            }
        }
    }
}

fn scan_nav_sources(existing: &mut BTreeMap<PathBuf, NavSource>) {
    // Prefer evdev gamepads (captures Steam Input virtual Xbox 360 pad + USB/BT controllers cleanly).
    let detected = enumerate_controllers();
    let mut found_evdev = false;
    for dev in detected {
        if dev.backend != "evdev" {
            continue;
        }
        found_evdev = true;
        if existing.contains_key(&dev.path) {
            continue;
        }
        if let Ok(file) = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&dev.path)
        {
            let fd = file.as_raw_fd();
            let x_range = read_evdev_axis_range(fd, ABS_X);
            let y_range = read_evdev_axis_range(fd, ABS_Y);
            existing.insert(
                dev.path,
                NavSource::Evdev {
                    file,
                    hat_x: 0,
                    hat_y: 0,
                    stick_x: 0.0,
                    stick_y: 0.0,
                    x_range,
                    y_range,
                    dpad_x: 0,
                    dpad_y: 0,
                    l1: false,
                    r1: false,
                    select: false,
                },
            );
        }
    }

    // Fallback to /dev/input/js* only if no evdev gamepads were opened (prevents double firing!).
    if !found_evdev && existing.is_empty()
        && let Ok(entries) = fs::read_dir("/dev/input")
    {
        for entry in entries.flatten() {
            let path = entry.path();
            if path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("js"))
                && !existing.contains_key(&path)
                && let Ok(file) = OpenOptions::new()
                    .read(true)
                    .custom_flags(libc::O_NONBLOCK)
                    .open(&path)
            {
                existing.insert(
                    path,
                    NavSource::Joydev {
                        file,
                        hat_x: 0,
                        hat_y: 0,
                        stick_x: 0,
                        stick_y: 0,
                        l1: false,
                        r1: false,
                        select: false,
                    },
                );
            }
        }
    }
}

/// Spawn a resilient hot-plugging gamepad navigator thread for the Slint GUI.
pub fn spawn_gamepad_nav(
    stop: Arc<AtomicBool>,
    emit: impl Fn(PadNavEvent) + Send + 'static,
) -> thread::JoinHandle<()> {
    thread::Builder::new()
        .name("deckshare-gui-pad".to_owned())
        .spawn(move || {
            let mut sources: BTreeMap<PathBuf, NavSource> = BTreeMap::new();
            let mut repeater = DirRepeater::new();
            let mut last_scan = Instant::now() - Duration::from_secs(10);

            while !stop.load(Ordering::Relaxed) {
                if last_scan.elapsed() >= Duration::from_millis(500) {
                    scan_nav_sources(&mut sources);
                    last_scan = Instant::now();
                }

                let mut dead = HashSet::new();
                let mut active_dir = None;
                for (path, src) in &mut sources {
                    if !src.poll(&emit) {
                        dead.insert(path.clone());
                    } else if active_dir.is_none() {
                        active_dir = src.current_dir();
                    }
                }
                for p in dead {
                    sources.remove(&p);
                }

                repeater.set(active_dir, &emit);
                repeater.tick(&emit);

                thread::sleep(Duration::from_millis(10));
            }
        })
        .expect("failed to spawn gamepad navigation thread")
}
