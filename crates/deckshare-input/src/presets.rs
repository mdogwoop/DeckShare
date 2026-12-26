//! Physical controller auto-detection and default evdev/joydev button mappings.
use crate::model::{AbxyLayout, PhysicalPreset, SwitchButton};
use std::collections::BTreeMap;

// Standard Linux input-event-codes.h gamepad button constants
// Note: On Xbox 360 / Steam Input virtual pads (`28de:11ff`), 0x133 (BTN_X/BTN_NORTH)
// is the LEFT face button and 0x134 (BTN_Y/BTN_WEST) is the TOP face button.
pub const BTN_SOUTH: u16 = 0x130; // 304 (Xbox A / PS Cross / Switch B - bottom)
pub const BTN_EAST: u16 = 0x131;  // 305 (Xbox B / PS Circle / Switch A - right)
pub const BTN_NORTH: u16 = 0x133; // 307 (Linux BTN_X - left on Xbox/Steam Deck)
pub const BTN_WEST: u16 = 0x134;  // 308 (Linux BTN_Y - top on Xbox/Steam Deck)
pub const BTN_TL: u16 = 0x136;    // 310 (L / LB)
pub const BTN_TR: u16 = 0x137;    // 311 (R / RB)
pub const BTN_TL2: u16 = 0x138;   // 312 (ZL / LT digital)
pub const BTN_TR2: u16 = 0x139;   // 313 (ZR / RT digital)
pub const BTN_SELECT: u16 = 0x13a;// 314 (Minus / View / Share)
pub const BTN_START: u16 = 0x13b; // 315 (Plus / Menu / Options)
pub const BTN_MODE: u16 = 0x13c;  // 316 (Home / Guide / Steam)
pub const BTN_THUMBL: u16 = 0x13d;// 317 (L3)
pub const BTN_THUMBR: u16 = 0x13e;// 318 (R3)
pub const BTN_DPAD_UP: u16 = 0x220;
pub const BTN_DPAD_DOWN: u16 = 0x221;
pub const BTN_DPAD_LEFT: u16 = 0x222;
pub const BTN_DPAD_RIGHT: u16 = 0x223;
pub const BTN_TRIGGER_HAPPY1: u16 = 0x2c0;
pub const BTN_TRIGGER_HAPPY2: u16 = 0x2c1;

pub const ABS_X: u16 = 0x00;
pub const ABS_Y: u16 = 0x01;
pub const ABS_Z: u16 = 0x02;
pub const ABS_RX: u16 = 0x03;
pub const ABS_RY: u16 = 0x04;
pub const ABS_RZ: u16 = 0x05;
pub const ABS_HAT0X: u16 = 0x10;
pub const ABS_HAT0Y: u16 = 0x11;

pub fn detect_preset(vendor: u16, product: u16, name: &str) -> PhysicalPreset {
    let lower = name.to_ascii_lowercase();
    match (vendor, product) {
        (0x28de, 0x1205 | 0x11ff | 0x1142) => PhysicalPreset::SteamDeck,
        (0x057e, 0x2009) => PhysicalPreset::SwitchPro,
        (0x057e, 0x2006) => PhysicalPreset::JoyconL,
        (0x057e, 0x2007) => PhysicalPreset::JoyconR,
        (0x054c, 0x05c4 | 0x09cc | 0x0ba0) => PhysicalPreset::Ds4,
        (0x054c, 0x0ce6 | 0x0df2) => PhysicalPreset::DualSense,
        (0x045e, _) => PhysicalPreset::Xbox,
        _ => {
            if lower.contains("steam") || lower.contains("valve") {
                PhysicalPreset::SteamDeck
            } else if lower.contains("pro controller") || lower.contains("nintendo") {
                PhysicalPreset::SwitchPro
            } else if lower.contains("dualsense") {
                PhysicalPreset::DualSense
            } else if lower.contains("dualshock") || lower.contains("wireless controller") {
                PhysicalPreset::Ds4
            } else if lower.contains("xbox") || lower.contains("x-box") {
                PhysicalPreset::Xbox
            } else {
                PhysicalPreset::Generic
            }
        }
    }
}

/// Build the default Linux evdev keycode -> SwitchButton map for a given preset & ABXY layout.
pub fn default_evdev_buttons(
    preset: PhysicalPreset,
    layout: AbxyLayout,
) -> BTreeMap<SwitchButton, u16> {
    let mut map = BTreeMap::new();
    let nintendo_face = match (preset, layout) {
        // Switch Pro kernel hid-nintendo already emits BTN_EAST for A and BTN_SOUTH for B.
        (PhysicalPreset::SwitchPro, _) => true,
        (_, AbxyLayout::Nintendo) => true,
        (_, AbxyLayout::Literal) => false,
    };

    if nintendo_face {
        map.insert(SwitchButton::A, BTN_EAST);
        map.insert(SwitchButton::B, BTN_SOUTH);
        // Physical TOP on Xbox/Steam Deck is 0x134 (BTN_Y); physical LEFT is 0x133 (BTN_X).
        if matches!(preset, PhysicalPreset::SwitchPro) {
            map.insert(SwitchButton::X, BTN_NORTH);
            map.insert(SwitchButton::Y, BTN_WEST);
        } else {
            map.insert(SwitchButton::X, BTN_WEST);
            map.insert(SwitchButton::Y, BTN_NORTH);
        }
    } else {
        map.insert(SwitchButton::A, BTN_SOUTH);
        map.insert(SwitchButton::B, BTN_EAST);
        map.insert(SwitchButton::X, BTN_NORTH);
        map.insert(SwitchButton::Y, BTN_WEST);
    }

    map.insert(SwitchButton::L, BTN_TL);
    map.insert(SwitchButton::R, BTN_TR);
    map.insert(SwitchButton::Zl, BTN_TL2);
    map.insert(SwitchButton::Zr, BTN_TR2);
    map.insert(SwitchButton::Minus, BTN_SELECT);
    map.insert(SwitchButton::Plus, BTN_START);
    map.insert(SwitchButton::L3, BTN_THUMBL);
    map.insert(SwitchButton::R3, BTN_THUMBR);
    map.insert(SwitchButton::DpadUp, BTN_DPAD_UP);
    map.insert(SwitchButton::DpadDown, BTN_DPAD_DOWN);
    map.insert(SwitchButton::DpadLeft, BTN_DPAD_LEFT);
    map.insert(SwitchButton::DpadRight, BTN_DPAD_RIGHT);
    map.insert(SwitchButton::Home, BTN_MODE);
    map.insert(SwitchButton::Sl, BTN_TRIGGER_HAPPY1);
    map.insert(SwitchButton::Sr, BTN_TRIGGER_HAPPY2);
    map
}

pub fn evdev_code_name(code: u16) -> String {
    match code {
        BTN_SOUTH => "BTN_SOUTH".into(),
        BTN_EAST => "BTN_EAST".into(),
        BTN_NORTH => "BTN_NORTH".into(),
        BTN_WEST => "BTN_WEST".into(),
        BTN_TL => "BTN_TL".into(),
        BTN_TR => "BTN_TR".into(),
        BTN_TL2 => "BTN_TL2".into(),
        BTN_TR2 => "BTN_TR2".into(),
        BTN_SELECT => "BTN_SELECT".into(),
        BTN_START => "BTN_START".into(),
        BTN_MODE => "BTN_MODE".into(),
        BTN_THUMBL => "BTN_THUMBL".into(),
        BTN_THUMBR => "BTN_THUMBR".into(),
        BTN_DPAD_UP => "BTN_DPAD_UP".into(),
        BTN_DPAD_DOWN => "BTN_DPAD_DOWN".into(),
        BTN_DPAD_LEFT => "BTN_DPAD_LEFT".into(),
        BTN_DPAD_RIGHT => "BTN_DPAD_RIGHT".into(),
        other => format!("KEY_{other}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_common_controllers_by_vid_pid() {
        assert_eq!(detect_preset(0x28de, 0x1205, "Steam Deck"), PhysicalPreset::SteamDeck);
        assert_eq!(detect_preset(0x057e, 0x2009, "Pro Controller"), PhysicalPreset::SwitchPro);
        assert_eq!(detect_preset(0x054c, 0x0ce6, "DualSense"), PhysicalPreset::DualSense);
        assert_eq!(detect_preset(0x045e, 0x0b13, "Xbox"), PhysicalPreset::Xbox);
    }

    #[test]
    fn swaps_abxy_between_nintendo_and_literal_layouts() {
        let nin = default_evdev_buttons(PhysicalPreset::Xbox, AbxyLayout::Nintendo);
        let lit = default_evdev_buttons(PhysicalPreset::Xbox, AbxyLayout::Literal);
        assert_eq!(nin[&SwitchButton::A], BTN_EAST);
        assert_eq!(nin[&SwitchButton::B], BTN_SOUTH);
        assert_eq!(nin[&SwitchButton::X], BTN_WEST);  // physical top (0x134) -> Switch X
        assert_eq!(nin[&SwitchButton::Y], BTN_NORTH); // physical left (0x133) -> Switch Y
        assert_eq!(lit[&SwitchButton::A], BTN_SOUTH);
        assert_eq!(lit[&SwitchButton::B], BTN_EAST);
        assert_eq!(lit[&SwitchButton::X], BTN_NORTH);
        assert_eq!(lit[&SwitchButton::Y], BTN_WEST);
    }
}
