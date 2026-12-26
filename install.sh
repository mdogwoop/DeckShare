#!/usr/bin/env bash
# DeckShare installer & uninstaller for Steam Deck (SteamOS) and Linux.
#
# Preserves SteamOS's read-only /usr partition:
#   - User binaries & assets install under ~/.local/share/deckshare (override via --prefix)
#   - Symlinks created under ~/.local/bin/{deckshare,deckshare-gui}
#   - One-time root Wi-Fi helper installs under /var/lib/deckshare/libexec and /etc/sudoers.d/
#   - Optional Steam Non-Steam Game shortcut & XDG .desktop entry
set -euo pipefail

ROOT="$(cd "$(dirname "$0")" && pwd)"
PREFIX="${DECKSHARE_PREFIX:-${HOME}/.local/share/deckshare}"
BIN_DIR="${HOME}/.local/bin"
DESKTOP_FILE="${HOME}/.local/share/applications/deckshare.desktop"

DO_BUILD=1
DO_GUI=1
DO_SUDO=1
DO_STEAM=1
DO_DECKY=0
DO_OFFLINE=0
DRY_RUN=0
UNINSTALL=0
LDN_VENDOR=""

log()  { printf '\033[1;34m[DeckShare]\033[0m %s\n' "$*"; }
ok()   { printf '\033[1;32m[   OK    ]\033[0m %s\n' "$*"; }
warn() { printf '\033[1;33m[  WARN   ]\033[0m %s\n' "$*"; }
err()  { printf '\033[1;31m[  ERROR  ]\033[0m %s\n' "$*" >&2; }

usage() {
  cat <<'EOF'
DeckShare Installer for Steam Deck (SteamOS) & Linux

Usage:
  ./install.sh [OPTIONS]

Options:
  --prefix DIR          Install user files under DIR (default: ~/.local/share/deckshare)
  --no-build            Skip cargo build and install already-compiled release binaries
  --cli-only            Install CLI + Wi-Fi helper only (skip Slint GUI and Steam shortcut)
  --skip-sudo           Skip one-time `sudo deckshare setup install` Wi-Fi authorization
  --no-steam            Do not register DeckShare in Steam shortcuts.vdf or .desktop entry
  --with-decky          Also install optional Decky Loader plugin into ~/homebrew/plugins
  --ldn-vendor DIR      Optional Python LDN vendor directory passed to `setup install`
  --offline             Pass `--offline` to Cargo builds (requires cached crates)
  --dry-run             Print planned actions without modifying any files or invoking sudo
  --uninstall           Remove installed binaries, desktop entry, and Wi-Fi helper
  -h, --help            Show this help message

Examples:
  ./install.sh                        # Full build + install + Steam shortcut + Wi-Fi setup
  ./install.sh --no-build             # Install prebuilt binaries without recompiling
  ./install.sh --cli-only --skip-sudo # Unprivileged CLI-only install
  ./install.sh --uninstall            # Clean uninstall (preserves ~/.config/deckshare keys)
EOF
}

run_cmd() {
  if [[ "$DRY_RUN" -eq 1 ]]; then
    printf '  [dry-run] %s\n' "$*"
  else
    "$@"
  fi
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --prefix)
      [[ $# -ge 2 ]] || { err "--prefix requires a directory path"; exit 1; }
      PREFIX="$2"
      shift 2
      ;;
    --ldn-vendor)
      [[ $# -ge 2 ]] || { err "--ldn-vendor requires a directory path"; exit 1; }
      LDN_VENDOR="$2"
      shift 2
      ;;
    --no-build)   DO_BUILD=0; shift ;;
    --cli-only)   DO_GUI=0; DO_STEAM=0; shift ;;
    --skip-sudo)  DO_SUDO=0; shift ;;
    --no-steam)   DO_STEAM=0; shift ;;
    --with-decky) DO_DECKY=1; shift ;;
    --offline)    DO_OFFLINE=1; shift ;;
    --dry-run)    DRY_RUN=1; shift ;;
    --uninstall)  UNINSTALL=1; shift ;;
    -h|--help)    usage; exit 0 ;;
    *)
      err "Unknown option: $1 (use --help for usage)"
      exit 1
      ;;
  esac
done

if [[ "${EUID}" -eq 0 ]]; then
  err "Do not run ./install.sh as root or via sudo."
  err "Run as your regular user (e.g. 'deck'); the script invokes sudo only for the one-time Wi-Fi helper setup."
  exit 1
fi

# ---------------------------------------------------------------------------
# Uninstall path
# ---------------------------------------------------------------------------
if [[ "$UNINSTALL" -eq 1 ]]; then
  log "Uninstalling DeckShare..."
  if [[ "$DO_SUDO" -eq 1 ]]; then
    if [[ -x "$PREFIX/bin/deckshare" ]]; then
      log "Removing root Wi-Fi helper and sudoers rule..."
      run_cmd sudo "$PREFIX/bin/deckshare" setup uninstall
    elif command -v deckshare >/dev/null 2>&1; then
      log "Removing root Wi-Fi helper and sudoers rule..."
      run_cmd sudo "$(command -v deckshare)" setup uninstall
    elif [[ -e /var/lib/deckshare || -e /etc/sudoers.d/zz-deckshare-wifi ]]; then
      warn "deckshare binary not found; remove /var/lib/deckshare and /etc/sudoers.d/zz-deckshare-wifi manually if present."
    fi
  fi

  run_cmd rm -f "$BIN_DIR/deckshare" "$BIN_DIR/deckshare-gui" "$DESKTOP_FILE"
  run_cmd rm -rf "$PREFIX"

  if [[ -d "${HOME}/homebrew/plugins/deckshare-qam" ]]; then
    run_cmd rm -rf "${HOME}/homebrew/plugins/deckshare-qam"
    ok "Removed Decky plugin at ~/homebrew/plugins/deckshare-qam"
  fi

  ok "DeckShare uninstalled."
  log "Your private config & keys under ~/.config/deckshare were preserved (delete manually if desired)."
  exit 0
fi

# ---------------------------------------------------------------------------
# Environment & dependency checks
# ---------------------------------------------------------------------------
log "Checking environment..."

MISSING_RUNTIME=()
for tool in python3 ffmpeg iw; do
  if ! command -v "$tool" >/dev/null 2>&1; then
    MISSING_RUNTIME+=("$tool")
  fi
done
if [[ "${#MISSING_RUNTIME[@]}" -gt 0 ]]; then
  warn "Missing runtime tool(s): ${MISSING_RUNTIME[*]}"
  warn "Live GameShare sessions require python3, ffmpeg, and iw."
fi

if [[ "$DO_BUILD" -eq 1 ]]; then
  if [[ -d "${HOME}/.cargo/bin" ]]; then
    export PATH="${HOME}/.cargo/bin:$PATH"
  fi
  if ! command -v cargo >/dev/null 2>&1; then
    ALT_RUST="${DECKSHARE_RUST_ROOT:-$ROOT/../Deck-Receiver/build/rust}"
    if [[ ! -x "$ALT_RUST/cargo-gnu/bin/cargo" ]]; then
      err "Rust toolchain (cargo) not found in PATH."
      err "Install rustup first: curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh"
      err "Or run with --no-build if release binaries are already compiled."
      exit 1
    fi
  fi
fi

# ---------------------------------------------------------------------------
# Step 1: Build release binaries
# ---------------------------------------------------------------------------
CARGO_FLAGS=(build --release)
if [[ "$DO_OFFLINE" -eq 1 ]]; then
  CARGO_FLAGS+=(--offline)
fi

if [[ "$DO_BUILD" -eq 1 ]]; then
  log "Building DeckShare CLI and Wi-Fi helper (release)..."
  run_cmd bash "$ROOT/scripts/cargo.sh" "${CARGO_FLAGS[@]}"

  if [[ "$DO_GUI" -eq 1 ]]; then
    log "Building DeckShare Slint SteamOS GUI (release)..."
    run_cmd bash "$ROOT/scripts/build-gui.sh" "${CARGO_FLAGS[@]}"
  fi
fi

find_binary() {
  local name="$1"
  shift
  for candidate in "$@"; do
    if [[ -x "$candidate" ]]; then
      printf '%s\n' "$candidate"
      return 0
    fi
  done
  return 1
}

CLI_SRC="$(find_binary deckshare \
  "$ROOT/target/x86_64-unknown-linux-musl/release/deckshare" \
  "$ROOT/target/release/deckshare" \
  "$ROOT/target/x86_64-unknown-linux-gnu/release/deckshare" || true)"

HELPER_SRC="$(find_binary deckshare-wifi-helper \
  "$ROOT/target/x86_64-unknown-linux-musl/release/deckshare-wifi-helper" \
  "$ROOT/target/release/deckshare-wifi-helper" \
  "$ROOT/target/x86_64-unknown-linux-gnu/release/deckshare-wifi-helper" || true)"

GUI_SRC=""
if [[ "$DO_GUI" -eq 1 ]]; then
  GUI_SRC="$(find_binary deckshare-gui \
    "$ROOT/target/x86_64-unknown-linux-gnu/release/deckshare-gui" \
    "$ROOT/target/release/deckshare-gui" || true)"
fi

if [[ "$DRY_RUN" -eq 0 ]]; then
  [[ -n "$CLI_SRC" ]] || { err "Compiled deckshare binary not found. Run without --no-build."; exit 1; }
  [[ -n "$HELPER_SRC" ]] || { err "Compiled deckshare-wifi-helper binary not found. Run without --no-build."; exit 1; }
  if [[ "$DO_GUI" -eq 1 && -z "$GUI_SRC" ]]; then
    err "Compiled deckshare-gui binary not found. Run without --no-build or pass --cli-only."
    exit 1
  fi
else
  CLI_SRC="${CLI_SRC:-$ROOT/target/x86_64-unknown-linux-musl/release/deckshare}"
  HELPER_SRC="${HELPER_SRC:-$ROOT/target/x86_64-unknown-linux-musl/release/deckshare-wifi-helper}"
  GUI_SRC="${GUI_SRC:-$ROOT/target/x86_64-unknown-linux-gnu/release/deckshare-gui}"
fi

# ---------------------------------------------------------------------------
# Step 2: Install binaries, launcher, icon, and Python backend under $PREFIX
# ---------------------------------------------------------------------------
log "Installing files to $PREFIX ..."
run_cmd mkdir -p "$PREFIX/bin" "$PREFIX/assets" "$PREFIX/python" "$BIN_DIR"

run_cmd install -m 0755 "$CLI_SRC" "$PREFIX/bin/deckshare"
run_cmd install -m 0755 "$HELPER_SRC" "$PREFIX/bin/deckshare-wifi-helper"
run_cmd install -m 0644 "$ROOT/python/ldn_backend.py" "$PREFIX/python/ldn_backend.py"
if [[ -f "$ROOT/assets/deckshare-icon.svg" ]]; then
  run_cmd install -m 0644 "$ROOT/assets/deckshare-icon.svg" "$PREFIX/assets/deckshare-icon.svg"
fi

run_cmd ln -sfn "$PREFIX/bin/deckshare" "$BIN_DIR/deckshare"

if [[ "$DO_GUI" -eq 1 ]]; then
  run_cmd install -m 0755 "$GUI_SRC" "$PREFIX/bin/deckshare-gui"
  run_cmd ln -sfn "$PREFIX/bin/deckshare-gui" "$BIN_DIR/deckshare-gui"

  LAUNCHER="$PREFIX/bin/launch-deckshare.sh"
  if [[ "$DRY_RUN" -eq 1 ]]; then
    printf '  [dry-run] write standalone launcher %s\n' "$LAUNCHER"
  else
    cat > "$LAUNCHER" <<EOF
#!/usr/bin/env bash
set -euo pipefail
export PATH="$PREFIX/bin:\$PATH"
cd "$PREFIX"
exec "$PREFIX/bin/deckshare-gui" "\$@"
EOF
    chmod 0755 "$LAUNCHER"
  fi
fi

ok "Installed user binaries into $PREFIX/bin and linked into $BIN_DIR"

# ---------------------------------------------------------------------------
# Step 3: Initialize private user configuration (~/.config/deckshare, 0700)
# ---------------------------------------------------------------------------
log "Initializing ~/.config/deckshare (0700)..."
run_cmd "$PREFIX/bin/deckshare" config init

# ---------------------------------------------------------------------------
# Step 4: One-time root passwordless Wi-Fi helper setup
# ---------------------------------------------------------------------------
if [[ "$DO_SUDO" -eq 1 ]]; then
  log "Installing one-time passwordless Wi-Fi helper (requires sudo password once)..."
  SETUP_ARGS=(setup install --helper-bin "$PREFIX/bin/deckshare-wifi-helper" --python-dir "$PREFIX/python")
  if [[ -n "$LDN_VENDOR" ]]; then
    SETUP_ARGS+=(--ldn-vendor "$LDN_VENDOR")
  fi
  run_cmd sudo "$PREFIX/bin/deckshare" "${SETUP_ARGS[@]}"
  log "Verifying passwordless Wi-Fi helper..."
  run_cmd "$PREFIX/bin/deckshare" setup status
  ok "One-time Wi-Fi helper authorization complete."
else
  warn "Skipped sudo Wi-Fi setup (--skip-sudo). Run later: sudo $PREFIX/bin/deckshare setup install"
fi

# ---------------------------------------------------------------------------
# Step 5: Register DeckShare in Steam (Non-Steam Game) & Desktop Menu
# ---------------------------------------------------------------------------
if [[ "$DO_STEAM" -eq 1 && "$DO_GUI" -eq 1 ]]; then
  if [[ -d "${HOME}/.local/share/Steam/userdata" || -d "${HOME}/.steam/steam/userdata" ]]; then
    log "Registering DeckShare as a Non-Steam Game in Steam..."
    ICON_ARG=()
    if [[ -f "$PREFIX/assets/deckshare-icon.svg" || "$DRY_RUN" -eq 1 ]]; then
      ICON_ARG=(--icon "$PREFIX/assets/deckshare-icon.svg")
    fi
    run_cmd python3 "$ROOT/scripts/add-to-steam.py" \
      --name "DeckShare" \
      --exe "$PREFIX/bin/launch-deckshare.sh" \
      --start-dir "$PREFIX" \
      "${ICON_ARG[@]}"
    ok "Registered DeckShare in Steam (restart Steam or switch to Gaming Mode to see it)."
  else
    warn "Steam userdata directory not found; skipping Steam shortcut registration."
  fi
fi

# ---------------------------------------------------------------------------
# Step 6: Optional Decky Loader plugin
# ---------------------------------------------------------------------------
if [[ "$DO_DECKY" -eq 1 ]]; then
  if [[ -d "${HOME}/homebrew/plugins" ]]; then
    log "Installing Decky Loader Quick Access plugin..."
    run_cmd bash "$ROOT/scripts/install-decky-plugin.sh"
    ok "Installed Decky plugin into ~/homebrew/plugins/deckshare-qam"
  else
    warn "Decky Loader plugins directory not found at ~/homebrew/plugins; skipping Decky plugin."
  fi
fi

# ---------------------------------------------------------------------------
# Summary
# ---------------------------------------------------------------------------
echo ""
ok "DeckShare installation finished!"
if [[ ":$PATH:" != *":$BIN_DIR:"* ]]; then
  warn "$BIN_DIR is not currently in your PATH. Add: export PATH=\"\$HOME/.local/bin:\$PATH\""
fi
cat <<EOF

Next steps:
  1. Launch DeckShare from Steam Gaming Mode (or run: $PREFIX/bin/launch-deckshare.sh)
  2. Open Settings -> Key Management (设置 -> 密钥管理) to import your prod.keys
     and either import passphrase.bin or extract it from an NCA / firmware package.
  3. Or run CLI diagnostics anytime:
       $PREFIX/bin/deckshare doctor
       $PREFIX/bin/deckshare iface list
EOF
