use anyhow::{Result, bail};
use clap::{Args, Subcommand};
use deckshare_core::config::{AppConfig, AppPaths};
use deckshare_wifi::{
    compat::{assess_all, recommend_adapter},
    inventory::discover_wireless,
    protocol::validate_interface_name,
};

#[derive(Args)]
pub struct IfaceCmd {
    #[command(subcommand)]
    action: IfaceAction,
}

#[derive(Subcommand)]
enum IfaceAction {
    /// List all wireless adapters on this device with compatibility ratings
    List {
        #[arg(long)]
        json: bool,
    },
    /// Run a detailed compatibility check on one or all wireless adapters
    Check {
        /// Optional interface name (checks all adapters if omitted)
        iface: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Save a default wireless adapter for `deckshare play`
    SetDefault { iface: String },
    /// Clear the saved default wireless adapter
    ClearDefault,
}

pub fn run(paths: &AppPaths, cmd: IfaceCmd) -> Result<()> {
    match cmd.action {
        IfaceAction::List { json } => {
            let overview = discover_wireless()?;
            let assessments = assess_all(&overview);
            let recommended = recommend_adapter(&assessments).map(|a| a.adapter.interface.clone());
            let cfg = AppConfig::load(paths).unwrap_or_default();

            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "ethernet_connected": overview.ethernet_connected,
                        "default_interface": cfg.default_interface,
                        "recommended": recommended,
                        "adapters": assessments,
                    }))?
                );
                return Ok(());
            }

            if assessments.is_empty() {
                println!("No wireless adapters found under /sys/class/net.");
                return Ok(());
            }

            println!(
                "{:<10} {:<5} {:<30} {:<14} {:<11} {:<13} {}",
                "IFACE", "BUS", "CHIPSET", "DRIVER", "BANDS", "COMPAT", "STATUS"
            );
            for a in &assessments {
                let bands = if a.adapter.capabilities.bands.is_empty() {
                    "-".to_owned()
                } else {
                    a.adapter.capabilities.bands.join(",")
                };
                let mut status = a
                    .adapter
                    .nm_state
                    .clone()
                    .unwrap_or_else(|| a.adapter.operstate.clone());
                if cfg.default_interface.as_deref() == Some(a.adapter.interface.as_str()) {
                    status.push_str(" [default]");
                }
                if recommended.as_deref() == Some(a.adapter.interface.as_str()) {
                    status.push_str(" (recommended)");
                }
                println!(
                    "{:<10} {:<5} {:<30} {:<14} {:<11} {:<13} {}",
                    a.adapter.interface,
                    a.adapter.bus,
                    a.chipset_label,
                    a.adapter.driver.as_deref().unwrap_or("-"),
                    bands,
                    a.grade.as_str(),
                    status
                );
            }
            println!(
                "\nWired Ethernet: {}",
                if overview.ethernet_connected {
                    "connected"
                } else {
                    "not connected"
                }
            );
            Ok(())
        }
        IfaceAction::Check { iface, json } => {
            let overview = discover_wireless()?;
            let mut assessments = assess_all(&overview);
            if let Some(target) = &iface {
                validate_interface_name(target)?;
                assessments.retain(|a| &a.adapter.interface == target);
                if assessments.is_empty() {
                    bail!("wireless adapter `{target}` not found");
                }
            }
            if json {
                println!("{}", serde_json::to_string_pretty(&assessments)?);
                return Ok(());
            }
            if assessments.is_empty() {
                println!("No wireless adapters found.");
                return Ok(());
            }
            for a in &assessments {
                println!("=== {} ({}) ===", a.adapter.interface, a.chipset_label);
                println!("  Compatibility : {} (hardware_verified={}, ready_now={})",
                    a.grade.as_str(), a.hardware_verified, a.ready_now);
                println!(
                    "  Driver / PHY  : {} / {} (bus={}, id={}:{})",
                    a.adapter.driver.as_deref().unwrap_or("unknown"),
                    a.adapter.phy,
                    a.adapter.bus,
                    a.adapter.vendor_id.as_deref().unwrap_or("????"),
                    a.adapter.device_id.as_deref().unwrap_or("????"),
                );
                println!(
                    "  Capabilities  : managed={} monitor={} ccmp={} control_port_nl80211={} ldn_channels={}",
                    a.adapter.capabilities.has_managed,
                    a.adapter.capabilities.has_monitor,
                    a.adapter.capabilities.has_ccmp,
                    a.adapter.capabilities.control_port_over_nl80211,
                    a.adapter.capabilities.ldn_channels.len(),
                );
                for f in &a.findings {
                    println!("  Note          : {f}");
                }
                for r in &a.recommendations {
                    println!("  Action        : {r}");
                }
            }
            Ok(())
        }
        IfaceAction::SetDefault { iface } => {
            validate_interface_name(&iface)?;
            let overview = discover_wireless()?;
            let assessments = assess_all(&overview);
            if let Some(found) = assessments.iter().find(|a| a.adapter.interface == iface) {
                tracing::info!(
                    iface = %iface,
                    compat = found.grade.as_str(),
                    "selected default wireless adapter"
                );
            } else {
                tracing::warn!(
                    iface = %iface,
                    "interface is not currently present; saving as default anyway"
                );
            }
            let mut cfg = AppConfig::load(paths)?;
            cfg.default_interface = Some(iface.clone());
            cfg.save(paths)?;
            println!("Default wireless adapter set to `{iface}`.");
            Ok(())
        }
        IfaceAction::ClearDefault => {
            let mut cfg = AppConfig::load(paths)?;
            cfg.default_interface = None;
            cfg.save(paths)?;
            println!("Default wireless adapter cleared (auto-select enabled).");
            Ok(())
        }
    }
}
