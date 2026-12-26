//! Two-layer wireless adapter compatibility evaluator:
//! Layer 1: Read-only kernel/driver capability verification (managed+monitor, CCMP, control-port, channels).
//! Layer 2: Hardware-tested chipset matrix separating verified devices from untested/experimental ones.
use crate::inventory::{NetworkOverview, WirelessAdapter};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum CompatGrade {
    Verified,
    Experimental,
    Warning,
    Incompatible,
}

impl CompatGrade {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Verified => "VERIFIED",
            Self::Experimental => "EXPERIMENTAL",
            Self::Warning => "WARNING",
            Self::Incompatible => "INCOMPATIBLE",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AdapterAssessment {
    pub adapter: WirelessAdapter,
    pub chipset_label: String,
    pub grade: CompatGrade,
    pub hardware_verified: bool,
    pub ready_now: bool,
    pub findings: Vec<String>,
    pub recommendations: Vec<String>,
}

struct KnownChipset {
    vendor: &'static str,
    device: &'static str,
    driver_hint: &'static str,
    label: &'static str,
    verified: bool,
    note: &'static str,
}

const KNOWN_CHIPSETS: &[KnownChipset] = &[
    KnownChipset {
        vendor: "10ec",
        device: "c821",
        driver_hint: "rtw88_8821ce",
        label: "Realtek RTL8821CE",
        verified: true,
        note: "Hardware-verified for GameShare discovery, LDN join, preview media, and 720p streaming.",
    },
    KnownChipset {
        vendor: "10ec",
        device: "c822",
        driver_hint: "rtw88_8822ce",
        label: "Realtek RTL8822CE (Steam Deck LCD)",
        verified: false,
        note: "Wi-Fi association verified; earlier default-parameter LDN auth timed out. Re-test with shared passphrase pending.",
    },
    KnownChipset {
        vendor: "17cb",
        device: "1103",
        driver_hint: "ath11k_pci",
        label: "Qualcomm QCNFA765 (Steam Deck OLED)",
        verified: false,
        note: "Untested on GameShare hardware; kernel capability check only.",
    },
];

fn lookup_chipset(adapter: &WirelessAdapter) -> Option<&'static KnownChipset> {
    let v = adapter.vendor_id.as_deref()?;
    let d = adapter.device_id.as_deref()?;
    KNOWN_CHIPSETS
        .iter()
        .find(|c| c.vendor == v && c.device == d)
}

pub fn assess_adapter(adapter: &WirelessAdapter, ethernet_connected: bool) -> AdapterAssessment {
    let known = lookup_chipset(adapter);
    let chipset_label = match known {
        Some(k) => k.label.to_owned(),
        None => match (&adapter.vendor_id, &adapter.device_id) {
            (Some(v), Some(d)) => format!("{} {v}:{d}", adapter.bus),
            _ => format!("{} ({})", adapter.bus, adapter.driver.as_deref().unwrap_or("unknown")),
        },
    };

    let mut findings = Vec::new();
    let mut recommendations = Vec::new();
    let mut incompatible = false;
    let mut warn = false;

    if let Some(k) = known {
        findings.push(k.note.to_owned());
        if let Some(drv) = &adapter.driver
            && drv != k.driver_hint
        {
            warn = true;
            findings.push(format!(
                "Loaded driver `{drv}` differs from tested driver `{}`.",
                k.driver_hint
            ));
        }
    }

    if adapter.rfkill_hard_blocked {
        incompatible = true;
        findings.push("Radio is hardware rfkill-blocked.".to_owned());
        recommendations.push("Enable the hardware Wi-Fi switch before use.".to_owned());
    } else if adapter.rfkill_soft_blocked {
        warn = true;
        findings.push("Radio is software rfkill-blocked.".to_owned());
        recommendations.push("Run `rfkill unblock wifi` before connecting.".to_owned());
    }

    let caps = &adapter.capabilities;
    if !caps.iw_available {
        warn = true;
        findings.push("`iw` command is unavailable; kernel nl80211 capability check skipped.".to_owned());
        recommendations.push("Install `iw` to inspect monitor mode, CCMP, and channels.".to_owned());
    } else {
        if !caps.has_managed {
            incompatible = true;
            findings.push("Driver does not advertise `managed` (station) mode.".to_owned());
        }
        if !caps.has_monitor {
            incompatible = true;
            findings.push("Driver does not advertise `monitor` mode required for LDN discovery.".to_owned());
        }
        if !caps.has_ccmp {
            incompatible = true;
            findings.push("Driver does not advertise CCMP-128 cipher support.".to_owned());
        }
        if !caps.control_port_over_nl80211 {
            warn = true;
            findings.push("Driver did not report `control port over nl80211`; LDN OUI authentication frames may fail.".to_owned());
        }
        if caps.ldn_channels.is_empty() {
            incompatible = true;
            findings.push("No enabled LDN channels detected on this radio.".to_owned());
        } else if !caps.bands.iter().any(|b| b == "5GHz") {
            findings.push("Only 2.4 GHz LDN channels are available (5 GHz rooms will not be visible).".to_owned());
        }
    }

    let mut ready_now = !incompatible && !adapter.rfkill_soft_blocked;
    if adapter.nm_state.as_deref() == Some("connected") {
        ready_now = false;
        warn = true;
        findings.push(format!(
            "Interface `{}` is currently connected to a Wi-Fi network.",
            adapter.interface
        ));
        recommendations.push(format!(
            "Disconnect Wi-Fi first (`nmcli device disconnect {}`) before starting GameShare.",
            adapter.interface
        ));
    }

    if !ethernet_connected {
        findings.push("No active wired Ethernet detected (required unless `--allow-no-ethernet` is set).".to_owned());
    }

    let hardware_verified = known.is_some_and(|k| k.verified)
        && adapter.driver.as_deref() == known.map(|k| k.driver_hint);

    let grade = if incompatible {
        CompatGrade::Incompatible
    } else if warn {
        CompatGrade::Warning
    } else if hardware_verified {
        CompatGrade::Verified
    } else {
        CompatGrade::Experimental
    };

    AdapterAssessment {
        adapter: adapter.clone(),
        chipset_label,
        grade,
        hardware_verified,
        ready_now,
        findings,
        recommendations,
    }
}

pub fn assess_all(overview: &NetworkOverview) -> Vec<AdapterAssessment> {
    overview
        .adapters
        .iter()
        .map(|a| assess_adapter(a, overview.ethernet_connected))
        .collect()
}

/// Select the best candidate wireless adapter when the user does not pass `--iface`.
pub fn recommend_adapter(assessments: &[AdapterAssessment]) -> Option<&AdapterAssessment> {
    assessments
        .iter()
        .filter(|a| a.grade != CompatGrade::Incompatible)
        .min_by_key(|a| {
            (
                a.grade,
                !a.ready_now,
                !a.hardware_verified,
                a.adapter.interface.clone(),
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inventory::PhyCapabilities;

    fn mock_adapter(vendor: &str, device: &str, driver: &str, nm_state: &str) -> WirelessAdapter {
        WirelessAdapter {
            interface: "wlp4s0".into(),
            phy: "phy0".into(),
            bus: "PCI".into(),
            vendor_id: Some(vendor.into()),
            device_id: Some(device.into()),
            driver: Some(driver.into()),
            operstate: "down".into(),
            is_up: false,
            nm_state: Some(nm_state.into()),
            rfkill_soft_blocked: false,
            rfkill_hard_blocked: false,
            capabilities: PhyCapabilities {
                iw_available: true,
                modes: vec!["managed".into(), "monitor".into()],
                has_managed: true,
                has_monitor: true,
                has_ap: true,
                has_ccmp: true,
                control_port_over_nl80211: true,
                bands: vec!["2.4GHz".into(), "5GHz".into()],
                ldn_channels: vec![1, 6, 11, 36, 40, 44, 48],
            },
        }
    }

    #[test]
    fn grades_verified_realtek_and_rejects_no_monitor() {
        let rt = mock_adapter("10ec", "c821", "rtw88_8821ce", "disconnected");
        let a = assess_adapter(&rt, true);
        assert_eq!(a.grade, CompatGrade::Verified);
        assert!(a.hardware_verified);
        assert!(a.ready_now);

        let mut no_mon = mock_adapter("8086", "2725", "iwlwifi", "disconnected");
        no_mon.capabilities.has_monitor = false;
        let b = assess_adapter(&no_mon, true);
        assert_eq!(b.grade, CompatGrade::Incompatible);
        assert!(!b.ready_now);
    }

    #[test]
    fn recommends_verified_disconnected_adapter_first() {
        let mut deck = mock_adapter("10ec", "c822", "rtw88_8822ce", "disconnected");
        deck.interface = "wlan0".into();
        let rt = mock_adapter("10ec", "c821", "rtw88_8821ce", "disconnected");
        let all = vec![assess_adapter(&deck, true), assess_adapter(&rt, true)];
        let best = recommend_adapter(&all).unwrap();
        assert_eq!(best.adapter.interface, "wlp4s0");
    }
}
