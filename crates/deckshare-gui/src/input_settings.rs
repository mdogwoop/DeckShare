use super::*;
use deckshare_input::{desktop, linux_backend::test_rumble, model::MotionSource};
use std::{cell::RefCell, os::unix::net::UnixDatagram};

pub(super) fn sync(w: &DeckShareWindow, profile: &ControllerProfile, id: SlotId) {
    let p = profile.slot(SlotId::P1);
    w.set_keyboard_pad(p.enabled && p.device == "keyboard");
    w.set_mouse_gyro(p.enabled && p.motion.enabled && p.motion.source == MotionSource::Mouse);
    let s = profile.slot(id);
    let n = if s.device == "keyboard" {
        s.keyboard_overrides.len() + s.key_directions.len()
    } else {
        s.button_overrides.len() + s.pad_bindings.len()
    };
    let motion = match s.motion.source {
        MotionSource::Mouse => "鼠标体感",
        MotionSource::ControllerImu => "手柄陀螺仪",
        _ => "体感关闭",
    };
    let rumble = if s.rumble.enabled {
        format!("本地震动 {:.0}%", s.rumble.strength * 100.)
    } else {
        "震动关闭".into()
    };
    w.set_input_summary(format!("{n} 个自定义按键 · {motion} · {rumble}").into());
}

pub(super) fn install(
    win: &DeckShareWindow,
    state: Arc<Mutex<AppState>>,
    path: PathBuf,
) -> Result<slint::Timer> {
    let weak = win.as_weak();
    let editor = state.clone();
    win.on_edit_input(move || {
        if let Some(w) = weak.upgrade() {
            open(&w, &mut editor.lock().unwrap(), 0);
        }
    });
    let input = Rc::new(RefCell::new(desktop::Focused::default()));
    let keys = input.clone();
    win.on_pad_key(move |key, down| keys.borrow_mut().key(key.as_str(), down));
    let pointer = input.clone();
    win.on_pad_move(move |x, y| pointer.borrow_mut().moved(x, y));
    let clear = input.clone();
    win.on_clear_pad(move || *clear.borrow_mut() = Default::default());
    let sock = UnixDatagram::unbound()?;
    sock.set_nonblocking(true)?;
    let timer = slint::Timer::default();
    let weak = win.as_weak();
    timer.start(
        slint::TimerMode::Repeated,
        Duration::from_millis(8),
        move || {
            let Some(w) = weak.upgrade() else { return };
            if !(w.get_keyboard_pad() || w.get_mouse_gyro())
                || !w.get_has_live_video()
                || w.get_page() != 5
                || w.get_show_stream_qam()
            {
                return;
            }
            let st = state.lock().unwrap();
            if let Some(slot) = st.ctrl_profile.slots.get(&SlotId::P1) {
                let _ = sock.send_to(&input.borrow_mut().packet(slot), &path);
            }
        },
    );
    Ok(timer)
}

type Row = (String, String, String, bool);
fn show(w: &DeckShareWindow, st: &mut AppState, title: String, rows: Vec<Row>, focus: usize) {
    st.device_choices = rows.iter().map(|r| r.0.clone()).collect();
    let items: Vec<_> = rows
        .into_iter()
        .map(|(_, label, sub, selected)| DropdownOptionItem {
            label: label.into(),
            sublabel: sub.into(),
            selected,
            ..Default::default()
        })
        .collect();
    w.set_dropdown_title(title.into());
    w.set_dropdown_options(ModelRc::from(Rc::new(VecModel::from(items))));
    w.set_dropdown_focus(focus.min(st.device_choices.len().saturating_sub(1)) as i32);
    w.set_show_dropdown_modal(true);
}
fn open(w: &DeckShareWindow, st: &mut AppState, focus: usize) {
    st.active_dropdown = ActiveDropdown::InputEditor;
    let s = st.ctrl_profile.slot(st.active_slot);
    let kb = s.device == "keyboard";
    let mut rows: Vec<Row> = Vec::new();
    if st.active_slot == SlotId::P1 {
        rows.push((
            "fps".into(),
            "键鼠预设 · 射击".into(),
            "WASD 移动 · 左右键 ZR / ZL · 空格 A · 清除键鼠改键".into(),
            kb && !s.keyboard_action,
        ));
        rows.push((
            "action".into(),
            "键鼠预设 · 动作".into(),
            "WASD 移动 · J / 空格 / I / K 对应 A / B / X / Y · 重置键鼠".into(),
            kb && s.keyboard_action,
        ));
        rows.push((
            "off".into(),
            "关闭体感".into(),
            "键鼠模式下移动鼠标控制右摇杆".into(),
            !s.motion.enabled,
        ));
        if !kb {
            rows.push((
                "imu".into(),
                "手柄陀螺仪".into(),
                "需同一设备下的 Linux evdev 运动传感器".into(),
                s.motion.source == MotionSource::ControllerImu,
            ));
        }
        rows.push((
            "mouse".into(),
            "鼠标模拟体感".into(),
            "移动鼠标调整视角 · M 回正 · Esc 打开菜单".into(),
            s.motion.source == MotionSource::Mouse,
        ));
        for (v, t) in [(12000, "低"), (8000, "中"), (4000, "高")] {
            rows.push((
                format!("sens{v}"),
                format!("体感灵敏度 · {t}"),
                "影响手柄及鼠标体感".into(),
                s.motion.sensitivity == v as f64,
            ));
        }
    }
    if !kb {
        for n in [0, 25, 50, 75, 100] {
            rows.push((
                format!("ff{n}"),
                format!("本地按键震动 · {n}%"),
                "按下动作键时短震，非游戏回传震动".into(),
                if n == 0 {
                    !s.rumble.enabled
                } else {
                    s.rumble.enabled && (s.rumble.strength * 100.).round() == n as f32
                },
            ));
        }
        rows.push((
            "test".into(),
            "测试震动".into(),
            "试震 220 毫秒 · 需支持 Linux FF_RUMBLE".into(),
            false,
        ));
    }
    for (side, title, stick) in [
        ("left", "左摇杆", s.left_stick),
        ("right", "右摇杆", s.right_stick),
    ] {
        for (field, name, val, help) in [
            (
                "deadzone",
                "死区",
                stick.deadzone,
                "切换 0 / 5 / 10 / 15 / 20 / 25 / 30%",
            ),
            (
                "range",
                "范围",
                stick.range,
                "切换 50 / 75 / 100 / 125 / 150%",
            ),
        ] {
            rows.push((
                format!("{side}.{field}"),
                format!("{title} · {name} {:.0}%", val * 100.),
                help.into(),
                false,
            ));
        }
        for (field, name, val) in [
            ("x", "反转 X 轴", stick.invert_x),
            ("y", "反转 Y 轴", stick.invert_y),
            ("rotate", "旋转 90°", stick.rotate_90),
        ] {
            rows.push((
                format!("{side}.{field}"),
                format!("{title} · {name}"),
                if val { "已开启" } else { "已关闭" }.into(),
                val,
            ));
        }
    }
    if !kb {
        rows.push((
            "threshold".into(),
            format!("扳机触发阈值 · {:.0}%", s.triggers.threshold * 100.),
            "切换 15 / 25 / 50 / 75 / 90%".into(),
            false,
        ));
    }
    rows.push((
        "reset".into(),
        "恢复当前设备的默认键位".into(),
        "仅清除本槽位当前输入类型的自定义映射".into(),
        false,
    ));
    show(
        w,
        st,
        format!("{} · 输入配置（下次串流生效）", st.active_slot),
        rows,
        focus,
    )
}
pub(super) fn select(w: &DeckShareWindow, st: &mut AppState, index: usize) {
    let Some(key) = st.device_choices.get(index).cloned() else {
        return;
    };
    let id = st.active_slot;
    let mut next = st.ctrl_profile.clone();
    let s = next.slot_mut(id);
    let kb = s.device == "keyboard";
    let focus = index;
    match key.as_str() {
        "fps" | "action" => {
            s.enabled = true;
            s.device = "keyboard".into();
            s.keyboard_action = key == "action";
            s.key_directions.clear();
            s.keyboard_overrides.clear();
            s.motion = Default::default();
            s.rumble.enabled = false;
        }
        "off" | "imu" | "mouse" => {
            s.motion.enabled = key != "off";
            s.motion.source = match key.as_str() {
                "imu" => MotionSource::ControllerImu,
                "mouse" => MotionSource::Mouse,
                _ => MotionSource::Off,
            };
        }
        "reset" => {
            if kb {
                s.key_directions.clear();
                s.keyboard_overrides.clear()
            } else {
                s.pad_bindings.clear();
                s.button_overrides.clear()
            }
        }
        "test" => {
            let profile = next.clone();
            let weak = w.as_weak();
            w.set_dropdown_title("正在试震…".into());
            std::thread::spawn(move || {
                let msg = match test_rumble(&profile, id) {
                    Ok(()) => "试震指令已发送".into(),
                    Err(e) => format!("无法试震：{e}"),
                };
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(w) = weak.upgrade()
                        && w.get_dropdown_title() == "正在试震…"
                    {
                        w.set_dropdown_title(msg.into())
                    }
                });
            });
            return;
        }
        "threshold" => cycle(&mut s.triggers.threshold, &[15, 25, 50, 75, 90]),
        k if k.contains('.') => {
            let Some((side, field)) = k.split_once('.') else {
                return;
            };
            let stick = if side == "left" {
                &mut s.left_stick
            } else {
                &mut s.right_stick
            };
            match field {
                "deadzone" => cycle(&mut stick.deadzone, &[0, 5, 10, 15, 20, 25, 30]),
                "range" => cycle(&mut stick.range, &[50, 75, 100, 125, 150]),
                "x" => stick.invert_x = !stick.invert_x,
                "y" => stick.invert_y = !stick.invert_y,
                "rotate" => stick.rotate_90 = !stick.rotate_90,
                _ => return,
            }
        }
        k if k.starts_with("sens") => s.motion.sensitivity = k[4..].parse().unwrap_or(8000.),
        k if k.starts_with("ff") => {
            s.rumble.strength = k[2..].parse::<f32>().unwrap_or_default() / 100.;
            s.rumble.enabled = s.rumble.strength > 0.;
        }
        _ => return,
    }
    if let Err(e) = save_profile(&st.paths, &next) {
        w.set_dropdown_title(format!("保存失败：{e}").into());
        return;
    }
    st.ctrl_profile = next;
    st.sync_to_window(w);
    open(w, st, focus)
}

fn cycle(value: &mut f32, choices: &[u8]) {
    let current = (*value * 100.).round() as u8;
    *value = choices
        .iter()
        .copied()
        .find(|v| *v > current)
        .unwrap_or(choices[0]) as f32
        / 100.;
}
