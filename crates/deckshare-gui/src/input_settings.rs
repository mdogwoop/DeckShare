use super::*;
use deckshare_input::{
    desktop,
    linux_backend::{probe_slot_hardware, test_rumble},
    model::{MotionSource, SlotConfig},
};
use std::{cell::RefCell, os::unix::net::UnixDatagram};

pub(super) fn sync(w: &DeckShareWindow, profile: &ControllerProfile, id: SlotId) {
    let p = profile.slot(SlotId::P1);
    w.set_keyboard_pad(p.enabled && p.device == "keyboard");
    w.set_mouse_gyro(p.enabled && p.motion.enabled && p.motion.source == MotionSource::Mouse);

    let s = profile.slot(id);
    let (has_gyro, has_rumble) = if s.device == "keyboard" {
        (false, false)
    } else {
        probe_slot_hardware(profile, id)
    };
    w.set_map_hw_gyro(has_gyro);
    w.set_map_hw_rumble(has_rumble);
    w.set_map_motion_enabled(s.motion.enabled && s.motion.source != MotionSource::Off);
    w.set_map_motion_source(match (s.motion.enabled, s.motion.source) {
        (true, MotionSource::ControllerImu) => 1,
        (true, MotionSource::Mouse) => 2,
        _ => 0,
    });
    w.set_map_motion_sens(if s.motion.sensitivity >= 10000.0 {
        0
    } else if s.motion.sensitivity <= 6000.0 {
        2
    } else {
        1
    });
    w.set_map_motion_inv_yaw(s.motion.invert_yaw);
    w.set_map_motion_inv_pitch(s.motion.invert_pitch);

    w.set_map_rumble_enabled(s.rumble.enabled);
    let pct = (s.rumble.strength * 100.0).round() as i32;
    w.set_map_rumble_level(match pct {
        0..=37 => 0,
        38..=62 => 1,
        63..=87 => 2,
        _ => 3,
    });

    let n = if s.device == "keyboard" {
        s.keyboard_overrides.len() + s.key_directions.len()
    } else {
        s.button_overrides.len() + s.pad_bindings.len()
    };
    let keys_txt = if n == 0 {
        "默认键位".to_owned()
    } else {
        format!("{n} 个自定义键位")
    };
    let motion_txt = match (s.motion.enabled, s.motion.source) {
        (true, MotionSource::Mouse) => "鼠标体感",
        (true, MotionSource::ControllerImu) if has_gyro => "陀螺仪已就绪",
        (true, MotionSource::ControllerImu) => "陀螺仪自动",
        _ => "体感关闭",
    };
    let rumble_txt = if s.rumble.enabled {
        format!("震动 {}%", pct.max(25))
    } else {
        "震动关闭".to_owned()
    };
    w.set_input_summary(format!("{keys_txt} · {motion_txt} · {rumble_txt}").into());
}

fn mutate_active_slot(
    w: &DeckShareWindow,
    state: &Arc<Mutex<AppState>>,
    f: impl FnOnce(&mut SlotConfig),
) {
    let mut st = state.lock().unwrap();
    let id = st.active_slot;
    f(st.ctrl_profile.slot_mut(id));
    let _ = save_profile(&st.paths, &st.ctrl_profile);
    st.sync_to_window(w);
}

pub(super) fn install(
    win: &DeckShareWindow,
    state: Arc<Mutex<AppState>>,
    path: PathBuf,
) -> Result<slint::Timer> {
    // Eden-style direct vibration & motion toggles and clean settings dialogs
    {
        let weak = win.as_weak();
        let st_ref = state.clone();
        win.on_toggle_slot_rumble(move || {
            let Some(w) = weak.upgrade() else { return };
            mutate_active_slot(&w, &st_ref, |s| {
                s.rumble.enabled = !s.rumble.enabled;
                if s.rumble.enabled && s.rumble.strength < 0.1 {
                    s.rumble.strength = 0.75;
                }
            });
        });
    }
    {
        let weak = win.as_weak();
        let st_ref = state.clone();
        win.on_set_slot_rumble_level(move |lvl| {
            let Some(w) = weak.upgrade() else { return };
            let strength = [0.25f32, 0.50, 0.75, 1.00][lvl.clamp(0, 3) as usize];
            mutate_active_slot(&w, &st_ref, |s| {
                s.rumble.enabled = true;
                s.rumble.strength = strength;
            });
        });
    }
    {
        let weak = win.as_weak();
        let st_ref = state.clone();
        win.on_test_slot_rumble(move || {
            let Some(w) = weak.upgrade() else { return };
            let (profile, id) = {
                let st = st_ref.lock().unwrap();
                (st.ctrl_profile.clone(), st.active_slot)
            };
            w.set_rumble_test_status("正在试震…".into());
            let weak_bg = w.as_weak();
            std::thread::spawn(move || {
                let msg = match test_rumble(&profile, id) {
                    Ok(()) => "试震成功（220 ms）".to_owned(),
                    Err(e) => format!("无法试震：{e}"),
                };
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(w) = weak_bg.upgrade() {
                        w.set_rumble_test_status(msg.into());
                    }
                });
            });
        });
    }
    {
        let weak = win.as_weak();
        let st_ref = state.clone();
        win.on_toggle_slot_motion(move || {
            let Some(w) = weak.upgrade() else { return };
            mutate_active_slot(&w, &st_ref, |s| {
                if s.motion.enabled && s.motion.source != MotionSource::Off {
                    s.motion.enabled = false;
                    s.motion.source = MotionSource::Off;
                } else {
                    s.motion.enabled = true;
                    s.motion.source = if s.device == "keyboard" {
                        MotionSource::Mouse
                    } else {
                        MotionSource::ControllerImu
                    };
                }
            });
        });
    }
    {
        let weak = win.as_weak();
        let st_ref = state.clone();
        win.on_set_slot_motion_source(move |src| {
            let Some(w) = weak.upgrade() else { return };
            mutate_active_slot(&w, &st_ref, |s| match src {
                1 => {
                    s.motion.enabled = true;
                    s.motion.source = MotionSource::ControllerImu;
                }
                2 => {
                    s.motion.enabled = true;
                    s.motion.source = MotionSource::Mouse;
                }
                _ => {
                    s.motion.enabled = false;
                    s.motion.source = MotionSource::Off;
                }
            });
        });
    }
    {
        let weak = win.as_weak();
        let st_ref = state.clone();
        win.on_set_slot_motion_sens(move |idx| {
            let Some(w) = weak.upgrade() else { return };
            let sens = [12000.0f64, 8000.0, 4000.0][idx.clamp(0, 2) as usize];
            mutate_active_slot(&w, &st_ref, |s| {
                s.motion.sensitivity = sens;
            });
        });
    }
    {
        let weak = win.as_weak();
        let st_ref = state.clone();
        win.on_toggle_slot_motion_inv_yaw(move || {
            let Some(w) = weak.upgrade() else { return };
            mutate_active_slot(&w, &st_ref, |s| {
                s.motion.invert_yaw = !s.motion.invert_yaw;
            });
        });
    }
    {
        let weak = win.as_weak();
        let st_ref = state.clone();
        win.on_toggle_slot_motion_inv_pitch(move || {
            let Some(w) = weak.upgrade() else { return };
            mutate_active_slot(&w, &st_ref, |s| {
                s.motion.invert_pitch = !s.motion.invert_pitch;
            });
        });
    }
    {
        let weak = win.as_weak();
        win.on_edit_input(move || {
            if let Some(w) = weak.upgrade() {
                w.set_show_motion_modal(true);
            }
        });
    }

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
