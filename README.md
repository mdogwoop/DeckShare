# DeckShare

**DeckShare** merges **NS2GameShare** and **Deck-Receiver** into a unified, Rust-first Nintendo Switch 2 local GameShare client for Steam Deck (SteamOS Gaming Mode) and Linux.

- **Pure Rust Workspace + Slint SteamOS GUI**: unified English `tracing` logging, zero C-compiler requirement (`rust-lld` + `musl` on SteamOS), embedded FFmpeg low-latency video playback in a single Gamescope window, authentic SteamOS Gaming Mode Settings with Material Icons and dynamic battery status, plus built-in **Key Management** (`prod.keys`, `passphrase.bin`, and NCA / NSO / full Switch firmware `.zip` & directory extraction).
- **Retained proven layers**: keeps the verified Python `ldn` wireless backend behind a minimal root-owned helper (`deckshare-wifi-helper`), keeps `ffmpeg`/`ffplay` for media playback, and preserves ESP32 / FX2LP bridge code & firmware under `crates/deckshare-bridge` and `firmware/`.
- **One-time root setup**: installs `/var/lib/deckshare/libexec/deckshare-wifi-helper` and a no-wildcard `/etc/sudoers.d/zz-deckshare-wifi` rule without touching SteamOS's read-only `/usr` partition.

---

## Quick Start

### 1. One-Command Prebuilt Install (Recommended for Steam Deck — No Rust Needed!)

```bash
curl -fsSL https://raw.githubusercontent.com/mdogwoop/DeckShare/main/install.sh | bash
```

Or download a prebuilt archive from [GitHub Releases](https://github.com/mdogwoop/DeckShare/releases) and run `./install.sh` inside the extracted folder.

To install a specific pre-release version or build directly from source:

```bash
# Install a specific release tag from GitHub Releases
curl -fsSL https://raw.githubusercontent.com/mdogwoop/DeckShare/main/install.sh | bash -s -- --version v0.1.0-alpha.1

# Build and install from a local git clone
git clone https://github.com/mdogwoop/DeckShare.git
cd DeckShare
./install.sh --from-source
```

`install.sh` automatically:
1. Downloads and SHA-256 verifies the prebuilt `deckshare`, `deckshare-wifi-helper`, and `deckshare-gui` binaries (or builds them from source with `--from-source`).
2. Installs user binaries into `~/.local/share/deckshare` and symlinks `~/.local/bin/{deckshare,deckshare-gui}` (never touches SteamOS's read-only `/usr`).
3. Initializes `~/.config/deckshare` (`0700`) and runs the one-time passwordless Wi-Fi helper setup (`sudo deckshare setup install`).
4. Registers **DeckShare** as a Non-Steam Game in Steam Gaming Mode and writes a `.desktop` entry.

Useful installer flags:
```bash
./install.sh --help                  # Show all options
./install.sh --from-release          # Download latest GitHub Release (falls back to prerelease)
./install.sh --version v0.1.0-alpha.1 # Install a specific GitHub Release tag
./install.sh --dry-run               # Preview actions without modifying files
./install.sh --cli-only --skip-sudo  # Unprivileged CLI-only install
./install.sh --with-decky            # Also install optional Decky Loader plugin
./install.sh --uninstall             # Clean uninstall (preserves ~/.config/deckshare keys)
```

### Manual Build

```bash
# Build CLI + Wi-Fi helper (static musl on SteamOS)
./scripts/cargo.sh build --release

# Build Slint SteamOS Big Picture GUI (glibc dynamic build, no gcc/pkg-config required)
./scripts/build-gui.sh build --release
```

Binaries:
- `target/x86_64-unknown-linux-musl/release/deckshare` — main unprivileged CLI
- `target/x86_64-unknown-linux-musl/release/deckshare-wifi-helper` — minimal root-owned Wi-Fi helper
- `target/x86_64-unknown-linux-gnu/release/deckshare-gui` — Steam Deck Gamescope / Big Picture Slint GUI

### 5. Live IPC Control & Optional Decky Quick Access Menu Plugin

Any running `deckshare play` or `deckshare-gui` session exposes an owner-only (`0600`) Unix domain socket at `$XDG_RUNTIME_DIR/deckshare/control.sock`:

```bash
deckshare ctl status
deckshare ctl mute on
deckshare ctl model pro --slot p1
deckshare ctl abxy on
deckshare ctl disconnect
```

For Steam Deck users with **Decky Loader**, build the TypeScript bundle in `decky-plugin/` (`pnpm install && pnpm run build`) and install without root into `~/homebrew/plugins/deckshare-qam`:

```bash
./scripts/install-decky-plugin.sh
```

Users **without** Decky Loader do not need it: `deckshare-gui` works standalone in Gamescope with full gamepad navigation and an in-app quick menu (`L1 + R1 + Menu` or `STEAM` button safe exit).

### 2. One-Time Passwordless Wi-Fi Authorization (No Root Needed Afterwards)

```bash
sudo ./target/x86_64-unknown-linux-musl/release/deckshare setup install
./target/x86_64-unknown-linux-musl/release/deckshare setup status
```

To remove the helper and sudoers rule cleanly at any time:

```bash
sudo deckshare setup uninstall
```

### 3. Configure Keys, Profile, Adapter & Controllers

```bash
# Initialize ~/.config/deckshare (0700) and open it in the file manager
deckshare config init
deckshare config open
deckshare config open --keys

# Import prod.keys and GameShare passphrase (stored 0600, never logged)
deckshare keys import-prod /path/to/prod.keys
deckshare keys import-passphrase /path/to/gameshare-passphrase.bin
deckshare keys status

# Set display name (<= 32 UTF-8 bytes) and avatar (auto-cropped to 180x180 JPEG <= 40 KiB)
deckshare profile set-name "SteamDeck"
deckshare profile set-avatar ~/Pictures/avatar.png
deckshare profile show

# Detect local Wi-Fi adapters and check LDN compatibility
deckshare iface list
deckshare iface check
deckshare iface set-default wlp4s0

# Inspect and configure up to 8 virtual/physical controllers (yuzu/Ryujinx style)
deckshare controller list
deckshare controller status
deckshare controller set p1 --model joycon-dual --device auto --preset steamdeck --abxy nintendo
deckshare controller set p2 --enable --model pro --device auto --preset xbox
deckshare controller tune p1 --left-deadzone 0.12 --trigger-threshold 0.45
deckshare controller test --seconds 10

# Run full read-only hardware/environment check
deckshare doctor --vaapi
```

### 4. Scan & Play

```bash
# Passively scan open Switch 2 GameShare rooms
deckshare scan -i wlp4s0

# Start directly using saved defaults or an explicit wireless adapter
deckshare play -i wlp4s0
deckshare play                      # uses saved default adapter or auto-recommends
```

---

## Verification Boundaries

| Area | Status | Notes |
|---|---|---|
| LDN3 GCM, LRP, LSP, Feedback, Profile, Config, Compat, Multi-Controller mapping | **Unit-tested offline** | Verified with synthetic fixtures (`./scripts/cargo.sh test`). |
| Realtek RTL8821CE (`rtw88_8821ce`) scan, LDN join, preview, 720p stream | **Hardware-verified (prior Deck-Receiver)** | Re-verification through the new `deckshare-wifi-helper` wrapper is pending live Switch 2 testing. |
| Steam Deck LCD RTL8822CE / OLED QCNFA765 | **Experimental** | Kernel capabilities detected statically; live GameShare validation with shared passphrase pending. |
| Virtual controller `joycon-dual` on P1 | **Hardware-verified (prior NS2GameShare)** | `pro`, `handheld`, `joycon-left`, `joycon-right`, and multi-slot `p2..p8` reporting are inferred/experimental pending live host capture validation. |
| Host LRP signature verification | **Not implemented** | Connect only to a Switch 2 host that you own and trust. |

---

## Workspace Layout

- `crates/deckshare-core` — LDN3, LRP, FlatBuffers, LSP, Npad/SixAxis feedback, QoS, pure-Rust Zstd, passphrase extraction, profile & avatar conversion, XDG config, unified English `tracing` logging.
- `crates/deckshare-media` — `ffplay`/`ffmpeg` video & Ogg/Opus playback, VA-API smoke probe, preview JPEG validator, offline PCAP replay & diagnosis.
- `crates/deckshare-wifi` — sysfs + `iw` + `nmcli` wireless inventory, two-layer compatibility grading, helper protocol, `SCM_RIGHTS` FD handoff, and one-time root setup installer.
- `crates/deckshare-wifi-helper` — minimal root-owned binary with strict JSON validation and zero CLI arguments.
- `crates/deckshare-input` — yuzu/Ryujinx-style 8-player + handheld controller model, VID:PID auto-detection presets, named profiles, and Linux `evdev`/`joydev` runtime.
- `crates/deckshare-ipc` — owner-only Unix domain socket JSON-RPC control plane shared by CLI, Slint GUI, and Decky QAM plugin.
- `crates/deckshare-gui` — Slint SteamOS Big Picture / Gamescope GUI implementing the Figma v3 charcoal dark + official light design system with `/dev/input/js0` gamepad navigation.
- `crates/deckshare-bridge` — preserved ESP32-C5 / FX2LP serial framing, `smoltcp` stack, Intel HEX parser, and unified session engine.
- `crates/deckshare-cli` — `deckshare` command-line interface (including `deckshare ctl`).
- `decky-plugin/` — optional Decky Loader Steam Quick Access Menu (`•••`) plugin (`@decky/ui` frontend + pure-stdlib Python Unix socket bridge, zero root flags).
- `python/ldn_backend.py` — controlled thin Python LDN backend emitting unified JSON logs and handing off bound sockets via `SCM_RIGHTS`.
- `firmware/` — preserved ESP32-C5, ESP32-Basic, and FX2LP firmware source trees.
