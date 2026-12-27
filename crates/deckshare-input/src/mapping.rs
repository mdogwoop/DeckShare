//! Virtual targets are ordered like SwitchButton::ALL, followed by four halves per stick.
use crate::{
    desktop,
    model::{PhysicalPreset, SlotConfig, SwitchButton},
    presets::*,
};
use std::collections::{BTreeMap, HashSet};
pub const DIR: [&str; 8] = [
    "ls_left", "ls_right", "ls_up", "ls_down", "rs_left", "rs_right", "rs_up", "rs_down",
];
#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Source {
    Off,
    Button { code: u16 },
    Axis { code: u16, positive: bool },
    Key { key: String },
}
use Source::*;
pub fn direction(c: &SlotConfig, n: usize) -> &str {
    c.key_directions.get(DIR[n]).map(String::as_str).unwrap_or(
        [
            "a",
            "d",
            "w",
            "s",
            "mouse_left",
            "mouse_right",
            "mouse_up",
            "mouse_down",
        ][n],
    )
}
pub fn axis(code: u16, positive: bool) -> Source {
    let pair = match code {
        16 => [BTN_DPAD_LEFT, BTN_DPAD_RIGHT],
        17 => [BTN_DPAD_UP, BTN_DPAD_DOWN],
        2 if positive => [BTN_TL2; 2],
        5 if positive => [BTN_TR2; 2],
        _ => return Axis { code, positive },
    };
    Button {
        code: pair[positive as usize],
    }
}
pub fn resolve(c: &SlotConfig, p: PhysicalPreset) -> [Source; 26] {
    let buttons = default_evdev_buttons(p, c.abxy_layout);
    std::array::from_fn(|n| {
        if c.device == "keyboard" {
            let k = if n < 18 {
                desktop::binding(c, SwitchButton::ALL[n])
            } else {
                direction(c, n - 18)
            };
            return if k.is_empty() {
                Off
            } else {
                Key { key: k.into() }
            };
        }
        if n < 18 {
            let b = SwitchButton::ALL[n];
            if let Some(&code) = c.button_overrides.get(&b) {
                return Button { code };
            }
            c.pad_bindings
                .get(b.as_str())
                .cloned()
                .unwrap_or_else(|| Button { code: buttons[&b] })
        } else {
            c.pad_bindings
                .get(DIR[n - 18])
                .cloned()
                .unwrap_or_else(|| axis([0, 1, 3, 4][(n - 18) / 2], n % 2 == 1))
        }
    })
}
pub fn set(c: &mut SlotConfig, n: usize, value: Option<Source>) {
    if c.device == "keyboard" {
        let k = match value {
            Some(Key { key }) => Some(key),
            Some(Off) => Some(String::new()),
            None => None,
            _ => return,
        };
        if n < 18 {
            let b = SwitchButton::ALL[n];
            c.keyboard_overrides.remove(&b);
            if let Some(k) = k {
                c.keyboard_overrides.insert(b, k);
            }
        } else {
            let d = DIR[n - 18];
            c.key_directions.remove(d);
            if let Some(k) = k {
                c.key_directions.insert(d.into(), k);
            }
        }
    } else {
        let name = if n < 18 {
            let b = SwitchButton::ALL[n];
            c.button_overrides.remove(&b);
            b.as_str()
        } else {
            DIR[n - 18]
        };
        c.pad_bindings.remove(name);
        if let Some(v) = value {
            if n < 18
                && let Button { code } = v
            {
                c.button_overrides.insert(SwitchButton::ALL[n], code);
            } else {
                c.pad_bindings.insert(name.into(), v);
            }
        }
    }
}
pub fn owners(bindings: &[Source; 26], target: usize, v: &Source) -> Vec<usize> {
    (0..26)
        .filter(|&n| n != target && *v != Off && bindings[n] == *v)
        .collect()
}
pub struct Raw<'a> {
    pub keys: &'a HashSet<u16>,
    pub axes: &'a BTreeMap<u16, f32>,
}
impl Raw<'_> {
    fn strength(&self, s: &Source) -> f32 {
        let a = |i| self.axes.get(&i).copied().unwrap_or_default();
        match *s {
            Button { code } if self.keys.contains(&code) => 1.,
            Button { code } => match code {
                BTN_TL2 => a(2),
                BTN_TR2 => a(5),
                BTN_DPAD_LEFT => -a(16),
                BTN_DPAD_RIGHT => a(16),
                BTN_DPAD_UP => -a(17),
                BTN_DPAD_DOWN => a(17),
                _ => 0.,
            }
            .max(0.),
            Axis { code, positive } => (a(code) * if positive { 1. } else { -1. }).max(0.),
            _ => 0.,
        }
    }
    pub fn pressed(&self) -> Vec<Source> {
        let mut v: Vec<_> = self.keys.iter().map(|&code| Button { code }).collect();
        for (&code, &x) in self.axes {
            if matches!(code, 0..=5 | 16 | 17) && x.abs() > 0.6 {
                let s = axis(code, x > 0.);
                if !v.contains(&s) {
                    v.push(s);
                }
            }
        }
        v
    }
    pub fn output(&self, c: &SlotConfig, b: &[Source; 26], previous: u64) -> (u64, [i32; 4]) {
        let mut mask = 0;
        for (n, s) in b[..18].iter().enumerate() {
            let threshold = if matches!(
                s,
                Button {
                    code: BTN_TL2 | BTN_TR2
                }
            ) {
                c.triggers.threshold
            } else {
                0.5
            };
            let x = self.strength(s);
            let bit = 1u64 << SwitchButton::ALL[n].npad_bit().unwrap();
            let release = if previous & bit != 0 {
                threshold * 0.8
            } else {
                threshold
            };
            if x > 0. && x >= release {
                mask |= bit;
            }
        }
        let pair = |n: usize| self.strength(&b[n + 1]) - self.strength(&b[n]);
        let (x, y) = c.left_stick.transform(pair(18), pair(20));
        let (z, w) = c.right_stick.transform(pair(22), pair(24));
        (mask, [x, y, z, w])
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn defaults_and_unbind() {
        let mut c = SlotConfig::default();
        let raw = Raw {
            keys: &HashSet::from([BTN_TL2]),
            axes: &BTreeMap::from([(2, 1.), (16, -1.)]),
        };
        assert_eq!(raw.pressed().len(), 2);
        let out = |c: &SlotConfig| raw.output(c, &resolve(c, PhysicalPreset::Xbox), 0).0;
        assert_eq!(out(&c), 0x1100);
        set(&mut c, 8, Some(Off));
        set(&mut c, 12, Some(Off));
        assert_eq!(out(&c), 0);
        set(&mut c, 8, None);
        assert_eq!(out(&c), 256);
    }
    #[test]
    fn stick_and_button_swap() {
        let mut c = SlotConfig::default();
        let b = resolve(&c, PhysicalPreset::Xbox);
        assert_eq!(owners(&b, 0, &axis(0, true)), vec![19]);
        set(&mut c, 0, Some(b[19].clone()));
        set(&mut c, 19, Some(b[0].clone()));
        let c: SlotConfig = toml::from_str(&toml::to_string(&c).unwrap()).unwrap();
        let raw = Raw {
            keys: &HashSet::new(),
            axes: &BTreeMap::from([(0, 0.8)]),
        };
        assert_eq!(
            raw.output(&c, &resolve(&c, PhysicalPreset::Xbox), 0),
            (1, [0; 4])
        );
    }
}

#[test]
fn all_targets_clear_restore_and_hysteresis() {
    for kb in [true, false] {
        let mut c = SlotConfig::default();
        if kb {
            c.device = "keyboard".into();
        }
        let p = PhysicalPreset::SteamDeck;
        let initial = resolve(&c, p);
        for n in 0..26 {
            set(&mut c, n, Some(Off));
            assert_eq!(resolve(&c, p)[n], Off);
            set(&mut c, n, None);
            assert_eq!(resolve(&c, p), initial);
        }
    }
    let mut c = SlotConfig::default();
    set(&mut c, 0, Some(axis(0, true)));
    let b = resolve(&c, PhysicalPreset::Generic);
    let raw = Raw {
        keys: &HashSet::new(),
        axes: &BTreeMap::from([(0, 0.45)]),
    };
    assert_eq!(raw.output(&c, &b, 0).0, 0);
    assert_eq!(raw.output(&c, &b, 1).0, 1);
}
