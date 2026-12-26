//! Read-only Linux wireless adapter discovery via /sys/class/net, iw, and nmcli.
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

/// Standard LDN channels supported by Switch/Switch 2 local wireless.
pub const LDN_CHANNELS: &[u8] = &[
    1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 36, 40, 44, 48, 52, 56, 60, 64, 100, 104, 108, 112, 116,
    120, 124, 128, 132, 136, 140, 144, 149, 153, 157, 161, 165,
];

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PhyCapabilities {
    pub iw_available: bool,
    pub modes: Vec<String>,
    pub has_managed: bool,
    pub has_monitor: bool,
    pub has_ap: bool,
    pub has_ccmp: bool,
    pub control_port_over_nl80211: bool,
    pub bands: Vec<String>,
    pub ldn_channels: Vec<u8>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WirelessAdapter {
    pub interface: String,
    pub phy: String,
    pub bus: String,
    pub vendor_id: Option<String>,
    pub device_id: Option<String>,
    pub driver: Option<String>,
    pub operstate: String,
    pub is_up: bool,
    pub nm_state: Option<String>,
    pub rfkill_soft_blocked: bool,
    pub rfkill_hard_blocked: bool,
    pub capabilities: PhyCapabilities,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NetworkOverview {
    pub ethernet_connected: bool,
    pub nmcli_available: bool,
    pub adapters: Vec<WirelessAdapter>,
}

fn read_trimmed(path: &Path) -> Option<String> {
    fs::read_to_string(path).ok().map(|s| s.trim().to_owned())
}

fn normalize_hex_id(raw: Option<String>) -> Option<String> {
    raw.map(|s| {
        s.trim()
            .trim_start_matches("0x")
            .trim_start_matches("0X")
            .to_ascii_lowercase()
    })
    .filter(|s| !s.is_empty())
}

fn detect_bus_and_ids(dev_path: &Path) -> (String, Option<String>, Option<String>) {
    let device = dev_path.join("device");
    let bus = fs::read_link(device.join("subsystem"))
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_uppercase()))
        .unwrap_or_else(|| "UNKNOWN".to_owned());

    // PCI / SDIO expose vendor & device directly on `device/`.
    let mut vendor = normalize_hex_id(read_trimmed(&device.join("vendor")));
    let mut product = normalize_hex_id(read_trimmed(&device.join("device")));

    // USB Wi-Fi interfaces expose idVendor / idProduct on the parent USB device node.
    if vendor.is_none() || product.is_none() {
        let mut cursor: Option<PathBuf> = fs::canonicalize(&device).ok();
        for _ in 0..3 {
            let Some(dir) = cursor.clone() else { break };
            let v = normalize_hex_id(read_trimmed(&dir.join("idVendor")));
            let p = normalize_hex_id(read_trimmed(&dir.join("idProduct")));
            if v.is_some() && p.is_some() {
                vendor = v;
                product = p;
                break;
            }
            cursor = dir.parent().map(Path::to_path_buf);
        }
    }

    (bus, vendor, product)
}

fn detect_rfkill(dev_path: &Path) -> (bool, bool) {
    let mut soft = false;
    let mut hard = false;
    let phy_dir = dev_path.join("phy80211");
    if let Ok(entries) = fs::read_dir(&phy_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            if name.to_string_lossy().starts_with("rfkill") {
                if read_trimmed(&entry.path().join("soft")).as_deref() == Some("1") {
                    soft = true;
                }
                if read_trimmed(&entry.path().join("hard")).as_deref() == Some("1") {
                    hard = true;
                }
            }
        }
    }
    (soft, hard)
}

pub fn parse_iw_phy_info(output: &str) -> PhyCapabilities {
    let mut caps = PhyCapabilities {
        iw_available: true,
        ..Default::default()
    };
    let mut in_modes = false;
    let mut in_ciphers = false;
    let mut bands = BTreeSet::new();
    let mut channels = BTreeSet::new();

    for raw_line in output.lines() {
        let line = raw_line.trim();
        if line == "Supported interface modes:" {
            in_modes = true;
            in_ciphers = false;
            continue;
        }
        if line == "Supported Ciphers:" {
            in_ciphers = true;
            in_modes = false;
            continue;
        }
        if in_modes {
            if let Some(mode) = line.strip_prefix("* ") {
                caps.modes.push(mode.to_owned());
                match mode {
                    "managed" => caps.has_managed = true,
                    "monitor" => caps.has_monitor = true,
                    "AP" => caps.has_ap = true,
                    _ => {}
                }
                continue;
            } else {
                in_modes = false;
            }
        }
        if in_ciphers {
            if let Some(cipher) = line.strip_prefix("* ") {
                if cipher.contains("CCMP-128") || cipher.contains("00-0f-ac:4") {
                    caps.has_ccmp = true;
                }
                continue;
            } else {
                in_ciphers = false;
            }
        }

        if line.contains("control port over nl80211")
            || line.contains("CONTROL_PORT_OVER_NL80211")
        {
            caps.control_port_over_nl80211 = true;
        }

        // Parse channel lines like: "* 2412.0 MHz [1] (20.0 dBm)" or "* 5180 MHz [36] (20.0 dBm)"
        if line.starts_with("* ") && line.contains(" MHz [") && !line.contains("disabled") {
            if let Some((freq_part, rest)) = line[2..].split_once(" MHz [")
                && let Some((ch_str, _)) = rest.split_once(']')
                && let (Ok(freq_f), Ok(ch)) = (freq_part.trim().parse::<f64>(), ch_str.trim().parse::<u8>())
            {
                let freq = freq_f.round() as u32;
                if (2400..2500).contains(&freq) {
                    bands.insert("2.4GHz".to_owned());
                } else if (5000..5900).contains(&freq) {
                    bands.insert("5GHz".to_owned());
                } else if freq >= 5925 {
                    bands.insert("6GHz".to_owned());
                }
                if LDN_CHANNELS.contains(&ch) {
                    channels.insert(ch);
                }
            }
        }
    }

    caps.bands = bands.into_iter().collect();
    caps.ldn_channels = channels.into_iter().collect();
    caps
}

fn query_iw_phy(phy: &str) -> PhyCapabilities {
    match Command::new("iw").args(["phy", phy, "info"]).output() {
        Ok(out) if out.status.success() => {
            let text = String::from_utf8_lossy(&out.stdout);
            if !text.contains("Wiphy ") {
                return PhyCapabilities {
                    iw_available: false,
                    ..Default::default()
                };
            }
            parse_iw_phy_info(&text)
        }
        _ => PhyCapabilities {
            iw_available: false,
            ..Default::default()
        },
    }
}

fn query_nm_status() -> (bool, bool, std::collections::BTreeMap<String, String>) {
    let mut states = std::collections::BTreeMap::new();
    let Ok(out) = Command::new("nmcli")
        .args(["-t", "-f", "DEVICE,TYPE,STATE", "device"])
        .output()
    else {
        return (false, false, states);
    };
    if !out.status.success() {
        return (false, false, states);
    }
    let mut eth_connected = false;
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let mut parts = line.splitn(3, ':');
        if let (Some(dev), Some(kind), Some(state)) = (parts.next(), parts.next(), parts.next()) {
            if kind == "ethernet" && state == "connected" {
                eth_connected = true;
            }
            states.insert(dev.to_owned(), state.to_owned());
        }
    }
    (true, eth_connected, states)
}

/// Enumerate all wireless network interfaces on the system (read-only).
pub fn discover_wireless() -> Result<NetworkOverview> {
    let (nmcli_available, ethernet_connected, nm_states) = query_nm_status();
    let mut adapters = Vec::new();
    let sys_net = Path::new("/sys/class/net");
    if let Ok(entries) = fs::read_dir(sys_net) {
        let mut names: Vec<String> = entries
            .flatten()
            .filter_map(|e| e.file_name().to_str().map(str::to_owned))
            .collect();
        names.sort();

        for iface in names {
            let dev_path = sys_net.join(&iface);
            let phy_link = dev_path.join("phy80211");
            if !phy_link.exists() && !dev_path.join("wireless").exists() {
                continue;
            }
            let phy = fs::canonicalize(&phy_link)
                .ok()
                .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
                .unwrap_or_else(|| "unknown".to_owned());
            let (bus, vendor_id, device_id) = detect_bus_and_ids(&dev_path);
            let driver = fs::read_link(dev_path.join("device/driver"))
                .ok()
                .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()));
            let operstate = read_trimmed(&dev_path.join("operstate"))
                .unwrap_or_else(|| "unknown".to_owned());
            let is_up = read_trimmed(&dev_path.join("flags"))
                .and_then(|s| u32::from_str_radix(s.trim_start_matches("0x"), 16).ok())
                .is_some_and(|flags| flags & 1 != 0);
            let (rfkill_soft_blocked, rfkill_hard_blocked) = detect_rfkill(&dev_path);
            let capabilities = if phy != "unknown" {
                query_iw_phy(&phy)
            } else {
                PhyCapabilities::default()
            };

            adapters.push(WirelessAdapter {
                nm_state: nm_states.get(&iface).cloned(),
                interface: iface,
                phy,
                bus,
                vendor_id,
                device_id,
                driver,
                operstate,
                is_up,
                rfkill_soft_blocked,
                rfkill_hard_blocked,
                capabilities,
            });
        }
    }

    Ok(NetworkOverview {
        ethernet_connected,
        nmcli_available,
        adapters,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_iw_phy_capabilities_and_channels() {
        let sample = r#"
Wiphy phy0
	Supported Ciphers:
		* WEP40 (00-0f-ac:1)
		* CCMP-128 (00-0f-ac:4)
	Supported interface modes:
		 * IBSS
		 * managed
		 * AP
		 * monitor
	Band 1:
		Frequencies:
			* 2412.0 MHz [1] (20.0 dBm)
			* 2437.0 MHz [6] (20.0 dBm)
			* 2467.0 MHz [12] (disabled)
	Band 2:
		Frequencies:
			* 5180.0 MHz [36] (20.0 dBm)
			* 5240.0 MHz [48] (disabled)
	Supported extended features:
		* [ CONTROL_PORT_OVER_NL80211 ]: control port over nl80211
"#;
        let caps = parse_iw_phy_info(sample);
        assert!(caps.has_managed);
        assert!(caps.has_monitor);
        assert!(caps.has_ap);
        assert!(caps.has_ccmp);
        assert!(caps.control_port_over_nl80211);
        assert_eq!(caps.bands, vec!["2.4GHz", "5GHz"]);
        assert_eq!(caps.ldn_channels, vec![1, 6, 36]);
    }
}
