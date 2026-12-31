//! Multi-controller configuration model inspired by yuzu and Ryujinx.
//! Supports the full Nintendo Switch / Switch 2 hardware maximum:
//! 8 player slots (p1..p8) plus a dedicated handheld slot.
use anyhow::{Result, bail, ensure};
use deckshare_core::feedback::VirtualStyle;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fmt, str::FromStr};

pub const MAX_PLAYER_SLOTS: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SlotId {
    P1,
    P2,
    P3,
    P4,
    P5,
    P6,
    P7,
    P8,
    Handheld,
}

impl SlotId {
    pub const PLAYERS: [Self; 8] = [
        Self::P1,
        Self::P2,
        Self::P3,
        Self::P4,
        Self::P5,
        Self::P6,
        Self::P7,
        Self::P8,
    ];

    pub const ALL: [Self; 9] = [
        Self::P1,
        Self::P2,
        Self::P3,
        Self::P4,
        Self::P5,
        Self::P6,
        Self::P7,
        Self::P8,
        Self::Handheld,
    ];

    pub fn protocol_index(self) -> u8 {
        match self {
            Self::P1 => 0,
            Self::P2 => 1,
            Self::P3 => 2,
            Self::P4 => 3,
            Self::P5 => 4,
            Self::P6 => 5,
            Self::P7 => 6,
            Self::P8 => 7,
            Self::Handheld => 0,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::P1 => "p1",
            Self::P2 => "p2",
            Self::P3 => "p3",
            Self::P4 => "p4",
            Self::P5 => "p5",
            Self::P6 => "p6",
            Self::P7 => "p7",
            Self::P8 => "p8",
            Self::Handheld => "handheld",
        }
    }
}

impl fmt::Display for SlotId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for SlotId {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "p1" | "1" | "player1" => Ok(Self::P1),
            "p2" | "2" | "player2" => Ok(Self::P2),
            "p3" | "3" | "player3" => Ok(Self::P3),
            "p4" | "4" | "player4" => Ok(Self::P4),
            "p5" | "5" | "player5" => Ok(Self::P5),
            "p6" | "6" | "player6" => Ok(Self::P6),
            "p7" | "7" | "player7" => Ok(Self::P7),
            "p8" | "8" | "player8" => Ok(Self::P8),
            "handheld" | "hh" => Ok(Self::Handheld),
            other => bail!("unknown controller slot `{other}`; expected p1..p8 or handheld"),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum VirtualControllerModel {
    Pro,
    #[default]
    JoyconDual,
    JoyconLeft,
    JoyconRight,
    Handheld,
}

impl VirtualControllerModel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pro => "pro",
            Self::JoyconDual => "joycon-dual",
            Self::JoyconLeft => "joycon-left",
            Self::JoyconRight => "joycon-right",
            Self::Handheld => "handheld",
        }
    }

    pub fn to_style(self) -> VirtualStyle {
        match self {
            Self::Pro => VirtualStyle::Pro,
            Self::JoyconDual => VirtualStyle::JoyDual,
            Self::JoyconLeft => VirtualStyle::JoyLeft,
            Self::JoyconRight => VirtualStyle::JoyRight,
            Self::Handheld => VirtualStyle::Handheld,
        }
    }

    pub fn is_hardware_verified(self) -> bool {
        matches!(self, Self::JoyconDual)
    }
}

impl FromStr for VirtualControllerModel {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "pro" | "pro-controller" | "fullkey" => Ok(Self::Pro),
            "joycon-dual" | "joydual" | "dual" => Ok(Self::JoyconDual),
            "joycon-left" | "joyleft" | "left" => Ok(Self::JoyconLeft),
            "joycon-right" | "joyright" | "right" => Ok(Self::JoyconRight),
            "handheld" => Ok(Self::Handheld),
            other => bail!(
                "unknown virtual controller model `{other}`; expected pro, joycon-dual, joycon-left, joycon-right, or handheld"
            ),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PhysicalPreset {
    #[default]
    Auto,
    SteamDeck,
    Xbox,
    SwitchPro,
    Ds4,
    DualSense,
    JoyconL,
    JoyconR,
    Generic,
    Keyboard,
}

impl PhysicalPreset {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::SteamDeck => "steamdeck",
            Self::Xbox => "xbox",
            Self::SwitchPro => "switch-pro",
            Self::Ds4 => "ds4",
            Self::DualSense => "dualsense",
            Self::JoyconL => "joycon-l",
            Self::JoyconR => "joycon-r",
            Self::Generic => "generic",
            Self::Keyboard => "keyboard",
        }
    }
}

impl FromStr for PhysicalPreset {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "steamdeck" | "steam-deck" | "deck" => Ok(Self::SteamDeck),
            "xbox" | "xinput" => Ok(Self::Xbox),
            "switch-pro" | "pro" | "nintendo" => Ok(Self::SwitchPro),
            "ds4" | "dualshock4" | "ps4" => Ok(Self::Ds4),
            "dualsense" | "ds5" | "ps5" => Ok(Self::DualSense),
            "joycon-l" | "joy-l" => Ok(Self::JoyconL),
            "joycon-r" | "joy-r" => Ok(Self::JoyconR),
            "generic" => Ok(Self::Generic),
            "keyboard" | "kb" => Ok(Self::Keyboard),
            other => bail!("unknown physical controller preset `{other}`"),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AbxyLayout {
    /// Physical Switch face-button positions (East=A, South=B, North=X, West=Y).
    #[default]
    Nintendo,
    /// Match printed Xbox labels (South=A, East=B, West=X, North=Y).
    Literal,
}

impl FromStr for AbxyLayout {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "nintendo" | "switch" | "positional" => Ok(Self::Nintendo),
            "literal" | "xbox" | "labels" => Ok(Self::Literal),
            other => bail!("unknown ABXY layout `{other}`; expected nintendo or literal"),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MultiControllerMode {
    /// Send each enabled slot separately (Player 1 verified; multi-slot host support experimental).
    #[default]
    PerSlot,
    /// Merge all enabled physical controllers into Player 1 (hardware-verified fallback).
    MergeToP1,
}

impl FromStr for MultiControllerMode {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "per-slot" | "multi" => Ok(Self::PerSlot),
            "merge-to-p1" | "merge" => Ok(Self::MergeToP1),
            other => bail!("unknown multi-controller mode `{other}`; expected per-slot or merge-to-p1"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SwitchButton {
    A,
    B,
    X,
    Y,
    L3,
    R3,
    L,
    R,
    Zl,
    Zr,
    Plus,
    Minus,
    DpadLeft,
    DpadUp,
    DpadRight,
    DpadDown,
    Sl,
    Sr,
    Home,
    Capture,
}

impl SwitchButton {
    pub const ALL: [Self; 20] = [
        Self::A,
        Self::B,
        Self::X,
        Self::Y,
        Self::L3,
        Self::R3,
        Self::L,
        Self::R,
        Self::Zl,
        Self::Zr,
        Self::Plus,
        Self::Minus,
        Self::DpadLeft,
        Self::DpadUp,
        Self::DpadRight,
        Self::DpadDown,
        Self::Sl,
        Self::Sr,
        Self::Home,
        Self::Capture,
    ];

    /// Bit index in the GameShare Npad 64-bit button mask.
    pub fn npad_bit(self) -> Option<u32> {
        match self {
            Self::A => Some(0),
            Self::B => Some(1),
            Self::X => Some(2),
            Self::Y => Some(3),
            Self::L3 => Some(4),
            Self::R3 => Some(5),
            Self::L => Some(6),
            Self::R => Some(7),
            Self::Zl => Some(8),
            Self::Zr => Some(9),
            Self::Plus => Some(10),
            Self::Minus => Some(11),
            Self::DpadLeft => Some(12),
            Self::DpadUp => Some(13),
            Self::DpadRight => Some(14),
            Self::DpadDown => Some(15),
            Self::Sl => Some(24),
            Self::Sr => Some(25),
            Self::Home => None,    // System button, intentionally omitted from stick bits 16/17
            Self::Capture => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::A => "a",
            Self::B => "b",
            Self::X => "x",
            Self::Y => "y",
            Self::L3 => "l3",
            Self::R3 => "r3",
            Self::L => "l",
            Self::R => "r",
            Self::Zl => "zl",
            Self::Zr => "zr",
            Self::Plus => "plus",
            Self::Minus => "minus",
            Self::DpadLeft => "dpad-left",
            Self::DpadUp => "dpad-up",
            Self::DpadRight => "dpad-right",
            Self::DpadDown => "dpad-down",
            Self::Sl => "sl",
            Self::Sr => "sr",
            Self::Home => "home",
            Self::Capture => "capture",
        }
    }
}

impl FromStr for SwitchButton {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "a" => Ok(Self::A),
            "b" => Ok(Self::B),
            "x" => Ok(Self::X),
            "y" => Ok(Self::Y),
            "l3" | "lstick" => Ok(Self::L3),
            "r3" | "rstick" => Ok(Self::R3),
            "l" => Ok(Self::L),
            "r" => Ok(Self::R),
            "zl" => Ok(Self::Zl),
            "zr" => Ok(Self::Zr),
            "plus" | "+" | "start" => Ok(Self::Plus),
            "minus" | "-" | "select" => Ok(Self::Minus),
            "dpad-left" | "left" => Ok(Self::DpadLeft),
            "dpad-up" | "up" => Ok(Self::DpadUp),
            "dpad-right" | "right" => Ok(Self::DpadRight),
            "dpad-down" | "down" => Ok(Self::DpadDown),
            "sl" => Ok(Self::Sl),
            "sr" => Ok(Self::Sr),
            "home" => Ok(Self::Home),
            "capture" => Ok(Self::Capture),
            other => bail!("unknown Switch button `{other}`"),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct ControllerColors {
    pub preset: String,
    pub left_body: String,
    pub left_buttons: String,
    pub right_body: String,
    pub right_buttons: String,
}

impl Default for ControllerColors {
    fn default() -> Self {
        Self::from_preset("gray").unwrap()
    }
}

impl ControllerColors {
    pub fn from_preset(name: &str) -> Result<Self> {
        let (lb, lbt, rb, rbt) = match name.to_ascii_lowercase().as_str() {
            "gray" | "grey" => ("#404040", "#202020", "#404040", "#202020"),
            "neon-blue-red" | "neon" => ("#0AB9E6", "#001E1E", "#FF3C28", "#1E0A0A"),
            "pro-black" | "pro" => ("#2D2D2D", "#E6E6E6", "#2D2D2D", "#E6E6E6"),
            "splatoon" => ("#1EDC00", "#0A1E0A", "#FF3278", "#1E0A14"),
            "zelda" | "totk" => ("#D4AF37", "#1E1E1E", "#2E8B57", "#1E1E1E"),
            other => bail!(
                "unknown color preset `{other}`; expected gray, neon-blue-red, pro-black, splatoon, or zelda"
            ),
        };
        Ok(Self {
            preset: name.to_ascii_lowercase(),
            left_body: lb.to_owned(),
            left_buttons: lbt.to_owned(),
            right_body: rb.to_owned(),
            right_buttons: rbt.to_owned(),
        })
    }

    pub fn to_rgba_u32(&self) -> Result<[u32; 4]> {
        Ok([
            parse_hex_rgba(&self.left_body)?,
            parse_hex_rgba(&self.left_buttons)?,
            parse_hex_rgba(&self.right_body)?,
            parse_hex_rgba(&self.right_buttons)?,
        ])
    }
}

pub fn parse_hex_rgba(hex: &str) -> Result<u32> {
    let s = hex.trim().trim_start_matches('#');
    ensure!(s.len() == 6 || s.len() == 8, "color `{hex}` must be #RRGGBB or #RRGGBBAA");
    let r = u32::from_str_radix(&s[0..2], 16)?;
    let g = u32::from_str_radix(&s[2..4], 16)?;
    let b = u32::from_str_radix(&s[4..6], 16)?;
    let a = if s.len() == 8 {
        u32::from_str_radix(&s[6..8], 16)?
    } else {
        0xff
    };
    Ok((r << 24) | (g << 16) | (b << 8) | a)
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct StickConfig {
    pub deadzone: f32,
    pub range: f32,
    pub invert_x: bool,
    pub invert_y: bool,
    pub rotate_90: bool,
}

impl Default for StickConfig {
    fn default() -> Self {
        Self {
            deadzone: 0.15,
            range: 1.0,
            invert_x: false,
            invert_y: false,
            rotate_90: false,
        }
    }
}

impl StickConfig {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.deadzone.is_finite() && (0.0..0.95).contains(&self.deadzone),
            "stick deadzone must be in 0.0..0.95"
        );
        ensure!(
            self.range.is_finite() && (0.5..=1.5).contains(&self.range),
            "stick range must be in 0.5..=1.5"
        );
        Ok(())
    }

    /// Transform raw normalized axes (-1.0..=1.0, where Linux Y is down-positive)
    /// into Switch stick integer coordinates (-32767..=32767, where Switch Y is up-positive).
    pub fn transform(&self, raw_x: f32, raw_y_down: f32) -> (i32, i32) {
        let mut x = raw_x.clamp(-1.0, 1.0);
        let mut y = (-raw_y_down).clamp(-1.0, 1.0);
        if self.invert_x {
            x = -x;
        }
        if self.invert_y {
            y = -y;
        }
        if self.rotate_90 {
            let (ox, oy) = (x, y);
            x = -oy;
            y = ox;
        }
        let mag = (x * x + y * y).sqrt();
        if mag <= self.deadzone {
            return (0, 0);
        }
        let scaled = (((mag - self.deadzone) / (1.0 - self.deadzone)) * self.range).clamp(0.0, 1.0);
        let factor = scaled / mag;
        let sx = (x * factor * 32767.0).round().clamp(-32767.0, 32767.0) as i32;
        let sy = (y * factor * 32767.0).round().clamp(-32767.0, 32767.0) as i32;
        (sx, sy)
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct TriggerConfig {
    pub threshold: f32,
}

impl Default for TriggerConfig {
    fn default() -> Self {
        Self { threshold: 0.50 }
    }
}

impl TriggerConfig {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.threshold.is_finite() && (0.05..=0.95).contains(&self.threshold),
            "trigger threshold must be in 0.05..=0.95"
        );
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MotionSource {
    #[default]
    Off,
    ControllerImu,
    Mouse,
}

impl FromStr for MotionSource {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "off" | "none" | "disabled" => Ok(Self::Off),
            "imu" | "controller-imu" | "gyro" => Ok(Self::ControllerImu),
            "mouse" => Ok(Self::Mouse),
            other => bail!("unknown motion source `{other}`; expected off, controller-imu, or mouse"),
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct MotionSlotConfig {
    pub enabled: bool,
    pub source: MotionSource,
    pub sensitivity: f64,
    pub invert_yaw: bool,
    pub invert_pitch: bool,
}

impl Default for MotionSlotConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            source: MotionSource::ControllerImu,
            sensitivity: 8000.0,
            invert_yaw: false,
            invert_pitch: false,
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct RumbleSlotConfig {
    pub enabled: bool,
    pub strength: f32,
}

impl Default for RumbleSlotConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            strength: 0.75,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct SlotConfig {
    pub enabled: bool,
    pub virtual_model: VirtualControllerModel,
    /// Device binding: "auto", "none", "keyboard", "js:0", "evdev:/dev/input/eventX", or "id:VVVV:PPPP#N".
    pub device: String,
    pub preset: PhysicalPreset,
    pub abxy_layout: AbxyLayout,
    pub colors: ControllerColors,
    pub left_stick: StickConfig,
    pub right_stick: StickConfig,
    pub triggers: TriggerConfig,
    pub motion: MotionSlotConfig,
    pub rumble: RumbleSlotConfig,
    pub pad_bindings: BTreeMap<String, crate::mapping::Source>,
    pub key_directions: BTreeMap<String, String>,
    pub keyboard_action: bool,
    pub keyboard_overrides: BTreeMap<SwitchButton, String>,
    /// Optional per-button Linux evdev keycode overrides (e.g. `a = 305` for BTN_EAST).
    pub button_overrides: BTreeMap<SwitchButton, u16>,
}

impl Default for SlotConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            virtual_model: VirtualControllerModel::JoyconDual,
            device: "auto".to_owned(),
            preset: PhysicalPreset::Auto,
            abxy_layout: AbxyLayout::Nintendo,
            colors: ControllerColors::default(),
            left_stick: StickConfig::default(),
            right_stick: StickConfig::default(),
            triggers: TriggerConfig::default(),
            motion: MotionSlotConfig::default(),
            rumble: RumbleSlotConfig::default(),
            pad_bindings: Default::default(),
            key_directions: Default::default(),
            keyboard_action: false,
            keyboard_overrides: BTreeMap::new(),
            button_overrides: BTreeMap::new(),
        }
    }
}

impl SlotConfig {
    pub fn validate(&self) -> Result<()> {
        self.colors.to_rgba_u32()?;
        self.left_stick.validate()?;
        self.right_stick.validate()?;
        self.triggers.validate()?;
        ensure!(
            self.rumble.strength.is_finite() && (0.0..=1.0).contains(&self.rumble.strength),
            "rumble strength must be in 0.0..=1.0"
        );
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct ControllerProfile {
    pub mapping_version: u16,
    pub name: String,
    pub multi_controller_mode: MultiControllerMode,
    pub slots: BTreeMap<SlotId, SlotConfig>,
}

impl Default for ControllerProfile {
    fn default() -> Self {
        let mut slots = BTreeMap::new();
        for slot in SlotId::ALL {
            let mut cfg = SlotConfig::default();
            if slot == SlotId::P1 {
                cfg.enabled = true;
            } else if slot == SlotId::Handheld {
                cfg.virtual_model = VirtualControllerModel::Handheld;
            }
            slots.insert(slot, cfg);
        }
        Self {
            mapping_version: 1,
            name: "default".to_owned(),
            multi_controller_mode: MultiControllerMode::PerSlot,
            slots,
        }
    }
}

impl ControllerProfile {
    pub fn validate(&self) -> Result<()> {
        ensure!(self.mapping_version == 1, "unsupported input mapping version");
        for (slot, cfg) in &self.slots {
            cfg.validate()
                .map_err(|e| anyhow::anyhow!("invalid configuration for slot {slot}: {e}"))?;
        }
        Ok(())
    }

    pub fn slot(&self, id: SlotId) -> SlotConfig {
        self.slots.get(&id).cloned().unwrap_or_default()
    }

    pub fn slot_mut(&mut self, id: SlotId) -> &mut SlotConfig {
        self.slots.entry(id).or_default()
    }

    pub fn enabled_slots(&self) -> Vec<(SlotId, &SlotConfig)> {
        SlotId::ALL
            .into_iter()
            .filter_map(|id| self.slots.get(&id).filter(|c| c.enabled).map(|c| (id, c)))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_profile_has_all_8_players_plus_handheld() {
        let p = ControllerProfile::default();
        assert_eq!(p.slots.len(), 9);
        assert_eq!(p.enabled_slots().len(), 1);
        assert_eq!(p.enabled_slots()[0].0, SlotId::P1);
        p.validate().unwrap();
    }

    #[test]
    fn stick_deadzone_range_and_rotation_work() {
        let stick = StickConfig {
            deadzone: 0.2,
            range: 1.0,
            invert_x: false,
            invert_y: false,
            rotate_90: false,
        };
        assert_eq!(stick.transform(0.1, 0.1), (0, 0));
        // Raw Linux Y=-1.0 is up -> Switch Y=+32767
        assert_eq!(stick.transform(0.0, -1.0), (0, 32767));

        let rotated = StickConfig {
            rotate_90: true,
            ..stick
        };
        // Pushing up (0, +1) rotated 90 deg CCW becomes left (-1, 0)
        assert_eq!(rotated.transform(0.0, -1.0), (-32767, 0));
    }

    #[test]
    fn color_presets_parse_to_rgba() {
        let neon = ControllerColors::from_preset("neon-blue-red").unwrap();
        let rgba = neon.to_rgba_u32().unwrap();
        assert_eq!(rgba[0], 0x0ab9e6ff);
        assert_eq!(rgba[2], 0xff3c28ff);
    }
}
