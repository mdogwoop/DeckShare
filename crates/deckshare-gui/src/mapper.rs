//! Slot-local draft. Only Apply writes the profile. Preview never sends stream packets.
use super::*;
use deckshare_input::{
    desktop::Focused,
    linux_backend::MultiControllerRuntime as Runtime,
    mapping::{self, Source},
    model::{MultiControllerMode, PhysicalPreset, SlotConfig, SwitchButton},
    presets::*,
};
use std::cell::RefCell;

const NAMES: [&str; 26] = [
    "A",
    "B",
    "X",
    "Y",
    "L3",
    "R3",
    "L",
    "R",
    "ZL",
    "ZR",
    "+",
    "−",
    "方向 左",
    "方向 上",
    "方向 右",
    "方向 下",
    "SL",
    "SR",
    "左摇杆 左",
    "左摇杆 右",
    "左摇杆 上",
    "左摇杆 下",
    "右摇杆 左",
    "右摇杆 右",
    "右摇杆 上",
    "右摇杆 下",
];
fn label(v: &Source, _p: PhysicalPreset) -> String {
    match v {
        Source::Off => "未绑定".into(),
        Source::Key { key } => match key.as_str() {
            "wheel_up" => "滚轮向上",
            "wheel_down" => "滚轮向下",
            "mouse1" => "鼠标左键",
            "mouse2" => "鼠标右键",
            "mouse3" => "鼠标中键",
            "mouse_left" => "鼠标向左",
            "mouse_right" => "鼠标向右",
            "mouse_up" => "鼠标向上",
            "mouse_down" => "鼠标向下",
            "\n" | "\r" => "Enter",
            "space" => "空格",
            _ => return key.to_uppercase(),
        }
        .into(),
        Source::Axis { code, positive } => {
            format!("轴 {}{}", code, if *positive { "+" } else { "-" })
        }
        Source::Button { code } => {
            let idx = match *code {
                BTN_SOUTH => Some(0),
                BTN_EAST => Some(1),
                BTN_WEST => Some(2),
                BTN_NORTH => Some(3),
                BTN_SELECT => Some(4),
                BTN_START => Some(6),
                BTN_THUMBL => Some(7),
                BTN_THUMBR => Some(8),
                BTN_TL => Some(9),
                BTN_TR => Some(10),
                BTN_DPAD_UP => Some(11),
                BTN_DPAD_DOWN => Some(12),
                BTN_DPAD_LEFT => Some(13),
                BTN_DPAD_RIGHT => Some(14),
                BTN_TL2 => Some(15),
                BTN_TR2 => Some(16),
                BTN_TRIGGER_HAPPY1 => Some(17),
                BTN_TRIGGER_HAPPY2 => Some(18),
                _ => None,
            };
            match idx {
                Some(n) => format!("按键 {n}"),
                None => format!("按键 {code}"),
            }
        }
    }
}
fn model<T: Clone + 'static>(v: Vec<T>) -> ModelRc<T> {
    ModelRc::from(Rc::new(VecModel::from(v)))
}
fn texts(v: &[&str]) -> ModelRc<SharedString> {
    model(v.iter().map(|s| SharedString::from(*s)).collect())
}
fn paint(w: &DeckShareWindow, c: &SlotConfig, p: PhysicalPreset) {
    w.set_map_names(texts(&NAMES));
    w.set_map_values(model(
        mapping::resolve(c, p)
            .iter()
            .map(|v| label(v, p).into())
            .collect(),
    ));
}
fn lights(w: &DeckShareWindow, mask: u64, a: [i32; 4]) {
    let mut lit = Vec::new();
    for b in SwitchButton::ALL.iter().take(18) {
        lit.push(mask & (1 << b.npad_bit().unwrap()) != 0);
    }
    for (i, x) in a.into_iter().enumerate() {
        let x = if i % 2 == 1 { -x } else { x };
        lit.extend([x < -5000, x > 5000]);
    }
    w.set_map_lit(model(lit));
    w.set_map_axes(model(a.map(|x| x as f32 / 32767.).to_vec()));
}
pub fn demo(w: &DeckShareWindow) {
    paint(w, &SlotConfig::default(), PhysicalPreset::SteamDeck);
    lights(w, 1, [16000, 12000, 0, 0]);
    w.set_map_title("P1   /   Steam Deck     ·     选择目标键，按 A 录入".into());
    w.set_map_info("蓝框表示当前选择，绿色表示实际输出。修改后按菜单键应用，下次串流生效。".into());
    w.set_map_open(true);
}

/// Project Eden's 3D gyroscope wireframe cuboid ({±0.7, ±1.0, ±0.5}) into a 48x48 SVG path.
pub fn project_gyro_cube_svg(pitch: f32, yaw: f32, roll: f32, size: f32) -> String {
    let verts = [
        [-0.7f32, -1.0, -0.5],
        [-0.7, 1.0, -0.5],
        [0.7, 1.0, -0.5],
        [0.7, -1.0, -0.5],
        [-0.7, -1.0, 0.5],
        [-0.7, 1.0, 0.5],
        [0.7, 1.0, 0.5],
        [0.7, -1.0, 0.5],
    ];
    let (sp, cp) = pitch.sin_cos();
    let (sy, cy) = yaw.sin_cos();
    let (sr, cr) = roll.sin_cos();
    let mut p = [(0.0f32, 0.0f32); 8];
    for (i, [mut x, mut y, mut z]) in verts.into_iter().enumerate() {
        let ny = cp * y - sp * z;
        z = sp * y + cp * z;
        y = ny;
        let nx = cy * x + sy * z;
        x = nx;
        let nx2 = cr * x - sr * y;
        let ny2 = sr * x + cr * y;
        p[i] = (24.0 + nx2 * size, 24.0 + ny2 * size);
    }
    format!(
        "M {:.1} {:.1} L {:.1} {:.1} L {:.1} {:.1} L {:.1} {:.1} Z \
         M {:.1} {:.1} L {:.1} {:.1} L {:.1} {:.1} L {:.1} {:.1} Z \
         M {:.1} {:.1} L {:.1} {:.1} M {:.1} {:.1} L {:.1} {:.1} \
         M {:.1} {:.1} L {:.1} {:.1} M {:.1} {:.1} L {:.1} {:.1}",
        p[0].0, p[0].1, p[1].0, p[1].1, p[2].0, p[2].1, p[3].0, p[3].1,
        p[4].0, p[4].1, p[5].0, p[5].1, p[6].0, p[6].1, p[7].0, p[7].1,
        p[0].0, p[0].1, p[4].0, p[4].1, p[1].0, p[1].1, p[5].0, p[5].1,
        p[2].0, p[2].1, p[6].0, p[6].1, p[3].0, p[3].1, p[7].0, p[7].1,
    )
}

struct Editor {
    id: SlotId,
    profile: ControllerProfile,
    history: Vec<SlotConfig>,
    rt: Runtime,
    preset: PhysicalPreset,
    pending: Option<(Source, Vec<usize>)>,
    kb: Focused,
    started: Instant,
    armed: bool,
    quiet: Instant,
    advanced: bool,
    last: Option<(u64, [i32; 4])>,
    last_motion: Option<(bool, i32, i32)>,
    hold_b_since: Option<Instant>,
    connected: bool,
}
fn preview(profile: &ControllerProfile, id: SlotId) -> Runtime {
    let mut p = profile.clone();
    p.multi_controller_mode = MultiControllerMode::PerSlot;
    p.slot_mut(id).enabled = true;
    for c in p.slots.values_mut() {
        c.rumble.enabled = false;
    }
    Runtime::from_profile(&p)
}
fn dialog(w: &DeckShareWindow, mode: i32, msg: &str, opts: &[&str]) {
    w.set_map_choice(0);
    w.set_map_options(texts(opts));
    w.set_map_prompt(msg.into());
    w.set_map_mode(mode);
}
impl Editor {
    fn cfg(&self) -> &SlotConfig {
        &self.profile.slots[&self.id]
    }
    fn keyboard(&self) -> bool {
        self.cfg().device == "keyboard"
    }
    fn refresh(&mut self, w: &DeckShareWindow) {
        let (p, pressed) = self.rt.preview_input(self.id);
        self.preset = p;
        self.connected = pressed.is_some();
        paint(w, self.cfg(), p);
        let device = if self.keyboard() {
            "键鼠"
        } else if self.connected {
            p.as_str()
        } else {
            "未连接 evdev"
        };
        let status = if !self.cfg().enabled {
            "槽位未启用"
        } else if self.history.is_empty() {
            "点击键位录入 · 手柄实时测试"
        } else {
            "有未应用的修改"
        };
        w.set_map_can_undo(!self.history.is_empty());
        w.set_map_title(format!("{}   /   {}     ·     {}", self.id, device, status).into());
        w.set_map_info(
            "直接按手柄键或推摇杆即可实时预览测试；点击屏幕上的键位可录入新映射。".into(),
        );
    }
    fn stop(&mut self, w: &DeckShareWindow) {
        self.pending = None;
        self.kb = Default::default();
        self.hold_b_since = None;
        w.set_map_hold_b_progress(0.0);
        w.set_map_index(-1);
        self.quiet = Instant::now() + Duration::from_millis(270);
        dialog(w, 0, "", &[]);
    }
    fn changed(&mut self, w: &DeckShareWindow) {
        self.stop(w);
        self.rt = preview(&self.profile, self.id);
        self.refresh(w);
    }
    fn assign(&mut self, w: &DeckShareWindow, v: Option<Source>, others: &[usize], swap: bool) {
        let n = w.get_map_index() as usize;
        let old = mapping::resolve(self.cfg(), self.preset)[n].clone();
        self.history.push(self.cfg().clone());
        if self.history.len() > 64 {
            self.history.remove(0);
        }
        let c = self.profile.slot_mut(self.id);
        for &other in others {
            mapping::set(c, other, Some(if swap { old.clone() } else { Source::Off }));
        }
        mapping::set(c, n, v);
        self.changed(w);
    }
    fn captured(&mut self, w: &DeckShareWindow, v: Source) {
        let n = w.get_map_index() as usize;
        let bindings = mapping::resolve(self.cfg(), self.preset);
        if v == bindings[n] {
            self.stop(w);
            return;
        }
        let owners = mapping::owners(&bindings, n, &v);
        if owners.is_empty() {
            self.assign(w, Some(v), &[], false);
            return;
        }
        let names = owners
            .iter()
            .map(|&i| NAMES[i])
            .collect::<Vec<_>>()
            .join("、");
        let opts = if owners.len() == 1
            && !matches!(&bindings[n],Source::Key{key} if key.starts_with("mouse_"))
        {
            vec!["交换", "移动", "共用", "取消"]
        } else {
            vec!["移动", "共用", "取消"]
        };
        dialog(
            w,
            2,
            &format!(
                "{} 已绑定到 {}，如何分配给 {}？",
                label(&v, self.preset),
                names,
                NAMES[n]
            ),
            &opts,
        );
        self.pending = Some((v, owners));
        self.quiet = Instant::now() + Duration::from_millis(300);
    }
    fn close(&mut self, w: &DeckShareWindow) {
        w.set_map_open(false);
        if self.advanced {
            w.invoke_edit_input();
        }
    }
    fn command(&mut self, w: &DeckShareWindow, cmd: &str, state: &Arc<Mutex<AppState>>) {
        let mode = w.get_map_mode();
        if cmd == "Blur" {
            self.kb = Default::default();
            if mode != 0 {
                self.stop(w);
            }
            return;
        }
        if cmd == "Escape" && mode != 0 {
            self.stop(w);
            return;
        }
        if cmd == "ClearCurrent" {
            self.stop_keep_index(w);
            self.assign(w, Some(Source::Off), &[], false);
            return;
        }
        if mode == 1 {
            return;
        }
        if mode == 4 {
            if cmd == "Menu" {
                self.stop(w);
            }
            return;
        }
        if self.quiet > Instant::now() && cmd != "Escape" {
            return;
        }
        let back = matches!(cmd, "Escape" | "Back");
        if mode != 0 {
            let len = w.get_map_options().row_count() as i32;
            let k = w.get_map_choice();
            if back {
                self.stop(w);
            } else if matches!(cmd, "Left" | "Right" | "Up" | "Down") {
                w.set_map_choice(
                    (k + if matches!(cmd, "Left" | "Up") { -1 } else { 1 }).rem_euclid(len),
                );
            } else if cmd == "Confirm" {
                if mode == 3 {
                    if k == 1 { self.close(w) } else { self.stop(w) }
                } else if let Some((v, others)) = self.pending.take() {
                    match len - k {
                        4 => self.assign(w, Some(v), &others, true),
                        3 => self.assign(w, Some(v), &others, false),
                        2 => self.assign(w, Some(v), &[], false),
                        _ => self.stop(w),
                    }
                }
            }
            return;
        }
        let n = w.get_map_index();
        match cmd {
            "Left" | "Right" => w.set_map_index((n + 13) % 26),
            "Down" => w.set_map_index((n + 1) % 26),
            "Up" => w.set_map_index((n + 25) % 26),
            "Confirm" => {
                if !self.keyboard() && !self.connected {
                    w.set_map_info("请先连接并选择 evdev 手柄，或在体感与预设中选择键鼠。".into());
                    return;
                }
                if w.get_map_index() < 0 {
                    w.set_map_index(0);
                }
                self.started = Instant::now();
                self.armed = false;
                self.hold_b_since = None;
                w.set_map_hold_b_progress(0.0);
                dialog(w, 1, "请松开按键…", &["清空此键", "取消"]);
            }
            "X" => {
                if w.get_map_index() < 0 {
                    w.set_map_index(0);
                }
                self.assign(w, Some(Source::Off), &[], false);
            }
            "L1" => {
                if let Some(c) = self.history.pop() {
                    *self.profile.slot_mut(self.id) = c;
                    self.changed(w);
                }
            }
            "ResetAll" => {
                self.history.push(self.cfg().clone());
                let kb = self.keyboard();
                let s = self.profile.slot_mut(self.id);
                if kb {
                    s.key_directions.clear();
                    s.keyboard_overrides.clear();
                } else {
                    s.pad_bindings.clear();
                    s.button_overrides.clear();
                }
                self.changed(w);
            }
            "Menu" => {
                let mut st = state.lock().unwrap();
                let mut next = st.ctrl_profile.clone();
                let cur_slot = next.slot(self.id).clone();
                *next.slot_mut(self.id) = self.cfg().clone();
                next.slot_mut(self.id).virtual_model = cur_slot.virtual_model;
                next.slot_mut(self.id).motion = cur_slot.motion;
                next.slot_mut(self.id).rumble = cur_slot.rumble;
                if let Err(err) = save_profile(&st.paths, &next) {
                    w.set_map_info(format!("保存失败 {err}").into());
                    return;
                }
                st.ctrl_profile = next;
                st.sync_to_window(w);
                w.set_map_open(false);
            }
            "Back" | "Escape" | "Advanced" | "QuickMenuChord" => {
                self.advanced = matches!(cmd, "Advanced" | "QuickMenuChord");
                if self.history.is_empty() {
                    self.close(w)
                } else {
                    dialog(w, 3, "离开会丢弃未应用的修改。", &["继续编辑", "丢弃修改"]);
                }
            }
            _ => {}
        }
    }
    fn tick(&mut self, w: &DeckShareWindow, state: &Arc<Mutex<AppState>>) {
        if self.keyboard() {
            self.rt
                .desktop_event(&self.kb.packet(&self.profile.slots[&self.id]));
        }
        let mut live_buttons = 0u64;
        if let Some((_, c)) = self
            .rt
            .poll_all()
            .into_iter()
            .find(|(id, _)| *id == self.id)
        {
            live_buttons = c.buttons;
            let next = (c.buttons, c.axes);
            if self.last != Some(next) {
                lights(w, c.buttons, c.axes);
                self.last = Some(next);
            }
            let motion_key = if w.get_map_motion_enabled() {
                c.motion.map(|m| {
                    (
                        true,
                        (m.pitch * 100.0).round() as i32,
                        (m.yaw * 100.0).round() as i32,
                    )
                })
            } else {
                None
            }
            .unwrap_or((false, 0, 0));
            if self.last_motion != Some(motion_key) {
                w.set_map_motion_available(motion_key.0);
                if motion_key.0 {
                    let pitch = (motion_key.1 as f32 / 100.0) * std::f32::consts::TAU;
                    let yaw = (motion_key.2 as f32 / 100.0) * std::f32::consts::TAU;
                    w.set_map_cube_path(project_gyro_cube_svg(pitch, yaw, 0.0, 14.0).into());
                } else {
                    w.set_map_cube_path(SharedString::default());
                }
                self.last_motion = Some(motion_key);
            }
        }
        let (p, pressed) = self.rt.preview_input(self.id);
        if p != self.preset || pressed.is_some() != self.connected {
            if w.get_map_mode() != 0 {
                self.stop(w);
            }
            self.refresh(w);
        }
        let held = pressed.unwrap_or_default();

        // Hold B for 800ms to safely exit the mapping screen without conflicting with short-press B testing.
        if w.get_map_mode() == 0 && !w.get_show_dropdown_modal() && !self.keyboard() {
            let holding_b = held.len() == 1
                && (matches!(held[0], Source::Button { code } if code == BTN_EAST)
                    || (live_buttons & (1 << 1)) != 0);
            if holding_b {
                let since = *self.hold_b_since.get_or_insert_with(Instant::now);
                let ms = since.elapsed().as_millis() as f32;
                let progress = (ms / 800.0).clamp(0.0, 1.0);
                w.set_map_hold_b_progress(progress);
                if progress >= 1.0 {
                    self.hold_b_since = None;
                    w.set_map_hold_b_progress(0.0);
                    self.command(w, "Back", state);
                    return;
                }
            } else if self.hold_b_since.is_some() {
                self.hold_b_since = None;
                w.set_map_hold_b_progress(0.0);
            }
        } else if self.hold_b_since.is_some() {
            self.hold_b_since = None;
            w.set_map_hold_b_progress(0.0);
        }

        let t = self.started.elapsed().as_millis();
        if w.get_map_mode() == 4 && t >= 30000 {
            self.stop(w);
        }
        if w.get_map_mode() != 1 {
            return;
        }
        if t >= 5200 {
            self.stop(w);
            return;
        }
        if t >= 180 && held.is_empty() {
            self.armed = true;
        }
        if self.armed {
            let idx = w.get_map_index();
            if idx < 0 || (idx as usize) >= NAMES.len() {
                self.stop(w);
                return;
            }
            let target = NAMES[idx as usize];
            let kind = if self.keyboard() {
                "按键盘键或鼠标键"
            } else {
                "按实体键或推动摇杆"
            };
            w.set_map_prompt(
                format!("绑定 {target}   ·   {kind}   {} 秒", (6199 - t) / 1000).into(),
            );
            if held.len() == 1 {
                self.captured(w, held[0].clone());
            }
        }
    }
    fn stop_keep_index(&mut self, w: &DeckShareWindow) {
        self.pending = None;
        self.kb = Default::default();
        self.hold_b_since = None;
        w.set_map_hold_b_progress(0.0);
        self.quiet = Instant::now() + Duration::from_millis(270);
        dialog(w, 0, "", &[]);
    }
}

pub fn install(win: &DeckShareWindow, state: Arc<Mutex<AppState>>) -> slint::Timer {
    let editor = Rc::new(RefCell::new(None::<Editor>));
    let weak = win.as_weak();
    let slot = editor.clone();
    let app = state.clone();
    win.on_open_mapper(move || {
        let Some(w) = weak.upgrade() else { return };
        let st = app.lock().unwrap();
        let id = st.active_slot;
        let mut profile = st.ctrl_profile.clone();
        drop(st);
        profile.slot_mut(id);
        let rt = preview(&profile, id);
        let mut e = Editor {
            id,
            profile,
            rt,
            history: vec![],
            preset: PhysicalPreset::Generic,
            pending: None,
            kb: Default::default(),
            started: Instant::now(),
            armed: false,
            quiet: Instant::now(),
            advanced: false,
            last: None,
            last_motion: None,
            hold_b_since: None,
            connected: false,
        };
        w.set_map_motion_available(false);
        w.set_map_cube_path(SharedString::default());
        w.set_map_hold_b_progress(0.0);
        w.set_map_can_undo(false);
        w.set_map_index(-1);
        dialog(&w, 0, "", &[]);
        e.refresh(&w);
        e.tick(&w, &app);
        *slot.borrow_mut() = Some(e);
        w.set_map_open(true);
    });
    let weak = win.as_weak();
    let slot = editor.clone();
    let cmd_state = state.clone();
    win.on_map_command(move |cmd| {
        let Some(w) = weak.upgrade() else { return };
        let Ok(mut s) = slot.try_borrow_mut() else {
            return;
        };
        if let Some(e) = s.as_mut() {
            e.command(&w, cmd.as_str(), &cmd_state);
        }
        if !w.get_map_open() {
            *s = None;
        }
    });
    let weak = win.as_weak();
    let slot = editor.clone();
    win.on_map_key(move |key, down| {
        let Some(w) = weak.upgrade() else { return };
        let Ok(mut s) = slot.try_borrow_mut() else {
            return;
        };
        let Some(e) = s.as_mut() else { return };
        if !e.keyboard() {
            return;
        }
        if w.get_map_mode() == 4 {
            e.kb.key(key.as_str(), down);
        } else if w.get_map_mode() == 1 && down && e.armed && !key.is_empty() {
            let key = if key == " " {
                "space".to_owned()
            } else {
                key.to_ascii_lowercase()
            };
            if key == "m" && e.cfg().motion.enabled {
                w.set_map_prompt("M 用于体感回正，请按其他键".into());
                return;
            }
            e.captured(&w, Source::Key { key });
        }
    });
    let slot = editor.clone();
    win.on_map_move(move |x, y| {
        if let Some(e) = slot.borrow_mut().as_mut() {
            e.kb.moved(x, y);
        }
    });
    let weak = win.as_weak();
    win.on_map_pick(move |n| {
        let Some(w) = weak.upgrade() else { return };
        match w.get_map_mode() {
            1 => {
                if n == 0 {
                    w.invoke_map_command("ClearCurrent".into());
                } else {
                    w.invoke_map_command("Escape".into());
                }
                return;
            }
            4 => {
                w.invoke_map_command("Escape".into());
                return;
            }
            0 => w.set_map_index(n),
            _ => w.set_map_choice(n),
        }
        w.invoke_map_command("Confirm".into());
    });
    let weak = win.as_weak();
    let timer = slint::Timer::default();
    let tick_state = state.clone();
    timer.start(
        slint::TimerMode::Repeated,
        Duration::from_millis(20),
        move || {
            if let Some(w) = weak.upgrade()
                && w.get_map_open()
                && let Some(e) = editor.borrow_mut().as_mut()
            {
                e.tick(&w, &tick_state);
            }
        },
    );
    timer
}

#[test]
fn keyboard_draft_conflict_undo_and_apply() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    window.set_size(PhysicalSize::new(1280, 800));
    slint::platform::set_platform(Box::new(HeadlessPlatform { window }))
        .ok()
        .unwrap();
    let w = DeckShareWindow::new().unwrap();
    let mut st = AppState::load().unwrap();
    let path = std::env::temp_dir().join(format!(
        "deckshare-mapping-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    st.paths = AppPaths::from_root(path.clone());
    st.ctrl_profile = ControllerProfile::default();
    st.ctrl_profile.slot_mut(SlotId::P1).device = "keyboard".into();
    let state = Arc::new(Mutex::new(st));
    let _timer = install(&w, state.clone());
    w.invoke_open_mapper();
    let cmd = |s: &str| w.invoke_map_command(s.into());
    let wait = || {
        std::thread::sleep(Duration::from_millis(320));
        slint::platform::update_timers_and_animations();
    };
    cmd("Confirm");
    assert_eq!(w.get_map_mode(), 1);
    w.invoke_map_key("q".into(), true);
    assert_eq!(w.get_map_mode(), 1);
    wait();
    w.invoke_map_key("c".into(), true);
    assert_eq!(w.get_map_mode(), 2);
    wait();
    cmd("Confirm");
    assert_eq!(w.get_map_values().row_data(0).unwrap(), "C");
    assert_eq!(w.get_map_values().row_data(1).unwrap(), "空格");
    wait();
    cmd("L1");
    assert_eq!(w.get_map_values().row_data(0).unwrap(), "空格");
    wait();
    cmd("X");
    wait();
    cmd("Back");
    assert_eq!(w.get_map_mode(), 3);
    cmd("Confirm");
    wait();
    assert!(!path.exists());
    cmd("Menu");
    assert!(!w.get_map_open());
    let profile = load_profile(&state.lock().unwrap().paths, "default").unwrap();
    assert_eq!(
        mapping::resolve(&profile.slot(SlotId::P1), PhysicalPreset::Keyboard)[0],
        Source::Off
    );
    fs::remove_dir_all(path).unwrap();
}
