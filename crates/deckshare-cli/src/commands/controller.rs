use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};
use deckshare_core::{
    cancel,
    config::{AppConfig, AppPaths},
};
use deckshare_input::{
    linux_backend::{MultiControllerRuntime, capture_single_button, enumerate_controllers},
    model::{
        AbxyLayout, ControllerColors, MotionSource, MultiControllerMode, PhysicalPreset, SlotId,
        SwitchButton, VirtualControllerModel,
    },
    presets::evdev_code_name,
    profile_store::{delete_profile, list_profiles, load_profile, save_profile},
};
use std::time::{Duration, Instant};

#[derive(Args)]
pub struct ControllerCmd {
    #[command(subcommand)]
    action: ControllerAction,
}

#[derive(Subcommand)]
enum ControllerAction {
    /// List connected physical game controllers on this device
    List {
        #[arg(long)]
        json: bool,
    },
    /// Show the 8-player + handheld virtual controller configuration table
    Status {
        #[arg(long)]
        profile: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Configure a controller slot (p1..p8 or handheld)
    Set {
        slot: SlotId,
        /// Enable this slot
        #[arg(long)]
        enable: bool,
        /// Virtual controller model reported to Switch 2 (pro, joycon-dual, joycon-left, joycon-right, handheld)
        #[arg(long)]
        model: Option<VirtualControllerModel>,
        /// Physical device binding (auto, none, keyboard, js:N, evdev:/dev/input/eventX, id:VVVV:PPPP#N)
        #[arg(long)]
        device: Option<String>,
        /// Physical input layout preset (auto, steamdeck, xbox, switch-pro, ds4, dualsense, joycon-l, joycon-r, generic, keyboard)
        #[arg(long)]
        preset: Option<PhysicalPreset>,
        /// Face button mapping style (nintendo or literal)
        #[arg(long)]
        abxy: Option<AbxyLayout>,
        /// Built-in controller color preset (gray, neon-blue-red, pro-black, splatoon, zelda)
        #[arg(long)]
        color_preset: Option<String>,
        /// Custom left/body hex color (#RRGGBB)
        #[arg(long)]
        left_color: Option<String>,
        /// Custom right hex color (#RRGGBB)
        #[arg(long)]
        right_color: Option<String>,
        /// Rotate left stick 90 degrees for sideways single Joy-Con grip
        #[arg(long)]
        rotate_stick: Option<bool>,
        #[arg(long)]
        profile: Option<String>,
    },
    /// Disable a controller slot
    Disable {
        slot: SlotId,
        #[arg(long)]
        profile: Option<String>,
    },
    /// Set multi-controller reporting mode (per-slot or merge-to-p1)
    Mode {
        mode: MultiControllerMode,
        #[arg(long)]
        profile: Option<String>,
    },
    /// Tune stick deadzones, range, axis inversion, trigger threshold, and motion
    Tune {
        slot: SlotId,
        #[arg(long)]
        left_deadzone: Option<f32>,
        #[arg(long)]
        left_range: Option<f32>,
        #[arg(long)]
        right_deadzone: Option<f32>,
        #[arg(long)]
        right_range: Option<f32>,
        #[arg(long)]
        invert_lx: Option<bool>,
        #[arg(long)]
        invert_ly: Option<bool>,
        #[arg(long)]
        invert_rx: Option<bool>,
        #[arg(long)]
        invert_ry: Option<bool>,
        #[arg(long)]
        trigger_threshold: Option<f32>,
        #[arg(long)]
        motion: Option<MotionSource>,
        #[arg(long)]
        profile: Option<String>,
    },
    /// Interactively bind a physical button to a Switch button on a slot
    Map {
        slot: SlotId,
        /// Specific Switch button to bind (if omitted, iterates common face/shoulder buttons)
        #[arg(long)]
        button: Option<SwitchButton>,
        /// Clear custom button overrides on this slot
        #[arg(long)]
        reset: bool,
        #[arg(long, default_value_t = 10)]
        timeout: u64,
        #[arg(long)]
        profile: Option<String>,
    },
    /// Manage named controller profiles (similar to yuzu/Ryujinx Input Profiles)
    Profile {
        #[command(subcommand)]
        action: ProfileAction,
    },
    /// Live offline input tester across all enabled controller slots
    Test {
        /// Duration in seconds (0 = until Ctrl+C)
        #[arg(long, default_value_t = 15)]
        seconds: u64,
        #[arg(long)]
        profile: Option<String>,
    },
}

#[derive(Subcommand)]
enum ProfileAction {
    List,
    Save { name: String },
    Load { name: String },
    Delete { name: String },
}

fn active_profile_name(paths: &AppPaths, explicit: Option<&str>) -> Result<String> {
    if let Some(name) = explicit {
        return Ok(name.to_owned());
    }
    Ok(AppConfig::load(paths)?.active_controller_profile)
}

pub fn run(paths: &AppPaths, cmd: ControllerCmd) -> Result<()> {
    match cmd.action {
        ControllerAction::List { json } => {
            let devices = enumerate_controllers();
            if json {
                println!("{}", serde_json::to_string_pretty(&devices)?);
                return Ok(());
            }
            if devices.is_empty() {
                println!("No game controllers detected under /dev/input.");
                return Ok(());
            }
            println!(
                "{:<18} {:<7} {:<12} {:<5} {:<22} {}",
                "STABLE ID", "BACKEND", "PRESET", "IMU", "PATH", "NAME"
            );
            for d in &devices {
                println!(
                    "{:<18} {:<7} {:<12} {:<5} {:<22} {}",
                    d.stable_id,
                    d.backend,
                    d.detected_preset.as_str(),
                    if d.has_accelerometer { "yes" } else { "no" },
                    d.path.display(),
                    d.name
                );
            }
            Ok(())
        }
        ControllerAction::Status { profile, json } => {
            let name = active_profile_name(paths, profile.as_deref())?;
            let prof = load_profile(paths, &name)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&prof)?);
                return Ok(());
            }
            println!(
                "Active controller profile: {} (multi_mode={:?})",
                prof.name, prof.multi_controller_mode
            );
            println!(
                "{:<9} {:<8} {:<13} {:<18} {:<11} {:<10} {:<14} {}",
                "SLOT", "ENABLED", "VIRTUAL MODEL", "DEVICE", "PRESET", "ABXY", "COLORS", "PROTOCOL"
            );
            for slot_id in SlotId::ALL {
                let s = prof.slot(slot_id);
                let verified = if slot_id == SlotId::P1 && s.virtual_model.is_hardware_verified() {
                    "verified"
                } else {
                    "experimental"
                };
                println!(
                    "{:<9} {:<8} {:<13} {:<18} {:<11} {:<10} {:<14} {}",
                    slot_id.as_str(),
                    if s.enabled { "yes" } else { "no" },
                    s.virtual_model.as_str(),
                    s.device,
                    s.preset.as_str(),
                    format!("{:?}", s.abxy_layout).to_lowercase(),
                    s.colors.preset,
                    verified
                );
            }
            Ok(())
        }
        ControllerAction::Set {
            slot,
            enable,
            model,
            device,
            preset,
            abxy,
            color_preset,
            left_color,
            right_color,
            rotate_stick,
            profile,
        } => {
            let name = active_profile_name(paths, profile.as_deref())?;
            let mut prof = load_profile(paths, &name)?;
            let s = prof.slot_mut(slot);
            if enable {
                s.enabled = true;
            }
            if let Some(m) = model {
                s.virtual_model = m;
                if matches!(m, VirtualControllerModel::JoyconLeft | VirtualControllerModel::JoyconRight)
                    && rotate_stick.is_none()
                {
                    s.left_stick.rotate_90 = true;
                }
            }
            if let Some(dev) = device {
                s.device = dev;
            }
            if let Some(p) = preset {
                s.preset = p;
            }
            if let Some(l) = abxy {
                s.abxy_layout = l;
            }
            if let Some(cp) = color_preset {
                s.colors = ControllerColors::from_preset(&cp)?;
            }
            if let Some(lc) = left_color {
                s.colors.preset = "custom".into();
                s.colors.left_body = lc;
            }
            if let Some(rc) = right_color {
                s.colors.preset = "custom".into();
                s.colors.right_body = rc;
            }
            if let Some(rot) = rotate_stick {
                s.left_stick.rotate_90 = rot;
            }
            let summary = (s.enabled, s.virtual_model, s.device.clone(), s.preset);
            save_profile(paths, &prof)?;
            println!(
                "Updated slot `{slot}` in profile `{name}`: enabled={}, model={}, device={}, preset={}",
                summary.0,
                summary.1.as_str(),
                summary.2,
                summary.3.as_str()
            );
            if !summary.1.is_hardware_verified() || slot != SlotId::P1 {
                println!(
                    "Note: `{}` on `{slot}` is experimental on GameShare hosts; verify live with your Switch 2.",
                    summary.1.as_str()
                );
            }
            Ok(())
        }
        ControllerAction::Disable { slot, profile } => {
            let name = active_profile_name(paths, profile.as_deref())?;
            let mut prof = load_profile(paths, &name)?;
            prof.slot_mut(slot).enabled = false;
            save_profile(paths, &prof)?;
            println!("Disabled slot `{slot}` in profile `{name}`.");
            Ok(())
        }
        ControllerAction::Mode { mode, profile } => {
            let name = active_profile_name(paths, profile.as_deref())?;
            let mut prof = load_profile(paths, &name)?;
            prof.multi_controller_mode = mode;
            save_profile(paths, &prof)?;
            println!("Set multi-controller mode to `{mode:?}` in profile `{name}`.");
            Ok(())
        }
        ControllerAction::Tune {
            slot,
            left_deadzone,
            left_range,
            right_deadzone,
            right_range,
            invert_lx,
            invert_ly,
            invert_rx,
            invert_ry,
            trigger_threshold,
            motion,
            profile,
        } => {
            let name = active_profile_name(paths, profile.as_deref())?;
            let mut prof = load_profile(paths, &name)?;
            let s = prof.slot_mut(slot);
            if let Some(v) = left_deadzone { s.left_stick.deadzone = v; }
            if let Some(v) = left_range { s.left_stick.range = v; }
            if let Some(v) = right_deadzone { s.right_stick.deadzone = v; }
            if let Some(v) = right_range { s.right_stick.range = v; }
            if let Some(v) = invert_lx { s.left_stick.invert_x = v; }
            if let Some(v) = invert_ly { s.left_stick.invert_y = v; }
            if let Some(v) = invert_rx { s.right_stick.invert_x = v; }
            if let Some(v) = invert_ry { s.right_stick.invert_y = v; }
            if let Some(v) = trigger_threshold { s.triggers.threshold = v; }
            if let Some(m) = motion {
                s.motion.source = m;
                s.motion.enabled = m != MotionSource::Off;
            }
            save_profile(paths, &prof)?;
            println!("Saved tuning parameters for slot `{slot}` in profile `{name}`.");
            Ok(())
        }
        ControllerAction::Map {
            slot,
            button,
            reset,
            timeout,
            profile,
        } => {
            let name = active_profile_name(paths, profile.as_deref())?;
            let mut prof = load_profile(paths, &name)?;
            if reset {
                prof.slot_mut(slot).button_overrides.clear();
                prof.slot_mut(slot).pad_bindings.clear();
                save_profile(paths, &prof)?;
                println!("Cleared custom button overrides for slot `{slot}`.");
                return Ok(());
            }
            let devices = enumerate_controllers();
            let evdev_dev = devices
                .iter()
                .find(|d| d.backend == "evdev")
                .context("interactive button mapping requires a readable /dev/input/event* controller")?;

            let targets: Vec<SwitchButton> = match button {
                Some(b) => vec![b],
                None => vec![
                    SwitchButton::A,
                    SwitchButton::B,
                    SwitchButton::X,
                    SwitchButton::Y,
                    SwitchButton::L,
                    SwitchButton::R,
                    SwitchButton::Zl,
                    SwitchButton::Zr,
                    SwitchButton::Plus,
                    SwitchButton::Minus,
                ],
            };
            println!(
                "Listening on `{}` ({}). Press the physical button for each prompt (timeout {}s)...",
                evdev_dev.name,
                evdev_dev.path.display(),
                timeout
            );
            for btn in targets {
                print!("  Press button for Switch [{}] ... ", btn.as_str().to_uppercase());
                use std::io::Write;
                std::io::stdout().flush()?;
                match capture_single_button(&evdev_dev.path, Duration::from_secs(timeout))? {
                    Some(code) => {
                        println!("bound to {} ({code})", evdev_code_name(code));
                        prof.slot_mut(slot).pad_bindings.remove(btn.as_str());
                        prof.slot_mut(slot).button_overrides.insert(btn, code);
                    }
                    None => {
                        println!("timed out (skipped)");
                    }
                }
            }
            save_profile(paths, &prof)?;
            println!("Saved button bindings for slot `{slot}` in profile `{name}`.");
            Ok(())
        }
        ControllerAction::Profile { action } => match action {
            ProfileAction::List => {
                let active = AppConfig::load(paths)?.active_controller_profile;
                for name in list_profiles(paths)? {
                    let marker = if name == active { " *" } else { "" };
                    println!("{name}{marker}");
                }
                Ok(())
            }
            ProfileAction::Save { name } => {
                let current = AppConfig::load(paths)?.active_controller_profile;
                let mut prof = load_profile(paths, &current)?;
                prof.name = name.clone();
                save_profile(paths, &prof)?;
                let mut cfg = AppConfig::load(paths)?;
                cfg.active_controller_profile = name.clone();
                cfg.save(paths)?;
                println!("Saved and activated controller profile `{name}`.");
                Ok(())
            }
            ProfileAction::Load { name } => {
                let _ = load_profile(paths, &name)?;
                let mut cfg = AppConfig::load(paths)?;
                cfg.active_controller_profile = name.clone();
                cfg.save(paths)?;
                println!("Activated controller profile `{name}`.");
                Ok(())
            }
            ProfileAction::Delete { name } => {
                let mut cfg = AppConfig::load(paths)?;
                delete_profile(paths, &name)?;
                if cfg.active_controller_profile == name {
                    cfg.active_controller_profile = "default".into();
                    cfg.save(paths)?;
                }
                println!("Deleted controller profile `{name}`.");
                Ok(())
            }
        },
        ControllerAction::Test { seconds, profile } => {
            let name = active_profile_name(paths, profile.as_deref())?;
            let prof = load_profile(paths, &name)?;
            let mut runtime = MultiControllerRuntime::from_profile(&prof);
            println!(
                "Testing {} enabled slot(s) from profile `{name}` ({}). Press Ctrl+C to stop.",
                runtime.active_slot_count(),
                if seconds == 0 {
                    "unlimited".to_owned()
                } else {
                    format!("{seconds}s")
                }
            );
            let start = Instant::now();
            let mut last_snapshot: Vec<(SlotId, u64, [i32; 4])> = Vec::new();
            while !cancel::requested()
                && (seconds == 0 || start.elapsed() < Duration::from_secs(seconds))
            {
                let states = runtime.poll_all();
                let snap: Vec<_> = states
                    .iter()
                    .map(|(id, c)| (*id, c.buttons, c.axes))
                    .collect();
                if snap != last_snapshot {
                    for (id, c) in &states {
                        println!(
                            "  [{id}] style={:?} buttons=0x{:08x} L=({:+6},{:+6}) R=({:+6},{:+6})",
                            c.style, c.buttons, c.axes[0], c.axes[1], c.axes[2], c.axes[3]
                        );
                    }
                    last_snapshot = snap;
                }
                std::thread::sleep(Duration::from_millis(16));
            }
            if last_snapshot.is_empty() {
                bail!("no controller slots active");
            }
            Ok(())
        }
    }
}
