# DeckShare

**DeckShare** merges **NS2GameShare** and **Deck-Receiver** into a unified, Rust-first Nintendo Switch 2 local GameShare client for Steam Deck (SteamOS Gaming Mode) and Linux.

- **Pure Rust Workspace + Slint SteamOS GUI**: unified English `tracing` logging, zero C-compiler requirement (`rust-lld` + `musl` on SteamOS), embedded FFmpeg low-latency video playback in a single Gamescope window, authentic SteamOS Gaming Mode Settings with Material Icons and dynamic battery status, plus built-in **Key Management** (`prod.keys`, `passphrase.bin`, and NCA / NSO / full Switch firmware `.zip` & directory extraction).
- **Retained proven layers**: keeps the verified Python `ldn` wireless backend behind a minimal root-owned helper (`deckshare-wifi-helper`), keeps `ffmpeg`/`ffplay` for media playback, and preserves ESP32 / FX2LP bridge code & firmware under `crates/deckshare-bridge` and `firmware/`.
- **One-time root setup**: installs `/var/lib/deckshare/libexec/deckshare-wifi-helper` and a no-wildcard `/etc/sudoers.d/zz-deckshare-wifi` rule without touching SteamOS's read-only `/usr` partition.

---

## Quick Start

### 1. Download & Run AppImage (Steam Deck & Linux)

1. Download **`DeckShare-<version>-x86_64.AppImage`** from [GitHub Releases](https://github.com/mdogwoop/DeckShare/releases).
2. Switch Steam Deck to **Desktop Mode** (`STEAM → Power → Switch to Desktop`), make the file executable (`Properties → Permissions → Is Executable`, or `chmod +x DeckShare-*.AppImage`), and **double-click** to launch.
3. Follow the built-in **4-step First-Run Setup Wizard**:
   - **Step 1 — Connection Mode**: Choose your built-in / compatible Linux Wi-Fi adapter (authorizes the one-time Wi-Fi helper via SteamOS's graphical password prompt `pkexec`, never touching read-only `/usr`), **or** choose the reserved **ESP32 bridge mode** (requires **no root privileges**).
   - **Step 2 — Keys**: Use the native desktop file/folder picker to import `prod.keys` and either import `passphrase.bin` directly or extract it from an splay `.nca` / `main` NSO / full Switch firmware (`.zip` or folder).
   - **Step 3 — Profile**: Import your real Steam avatar & nickname from any locally logged-in Steam account (supports multi-account selection), or set a custom nickname & avatar image.
   - **Step 4 — Steam Integration**: Choose whether to add `DeckShare.AppImage` automatically as a Non-Steam Game so you can launch it directly in **Steam Gaming Mode (Gamescope)**.

> Tip: You can also invoke the embedded CLI directly from the AppImage at any time:
> ```bash
> ./DeckShare-v0.1.0-alpha.2-x86_64.AppImage --cli doctor
> ./DeckShare-v0.1.0-alpha.2-x86_64.AppImage --cli iface list
> ```

### Build From Source & Package AppImage

```bash
# Build CLI + Wi-Fi helper (static musl on SteamOS)
./scripts/cargo.sh build --release

# Build Slint SteamOS Big Picture GUI (glibc dynamic build, no gcc/pkg-config required)
./scripts/build-gui.sh build --release

# Package a self-contained x86_64 AppImage + SHA-256
./scripts/build-appimage.sh v0.1.0-alpha.2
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

### Steam Deck settings

- **设置 → 外观与诊断 → 视频解码** selects automatic VA-API, a specific DRM render device, or CPU decoding. The setting applies to the next embedded stream. A missing selected GPU uses software without changing the saved choice. If VA-API exits or cannot produce a first frame within three seconds of receiving data, the receiver retries in software on the same connection. The startup replay buffer is capped at 4 MiB. This setting does not change the Slint renderer or external ffplay.
- **设置 → 手柄 → 输入设备** assigns a physical controller to the selected player, enables automatic assignment, or disables the slot. Explicit choices take priority. Reopen the picker to refresh available devices. The next session uses the saved profile. Linux device identifiers are preferred, then port identifiers, then legacy indices. Identical pads without unique IDs may need reassignment after changing USB ports.
- The CLI play session owns the public control socket. Launch only one active Wi-Fi play session per runtime directory. Use matching GUI and CLI builds.
