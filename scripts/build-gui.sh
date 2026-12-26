#!/usr/bin/env bash
# Build or check the Slint SteamOS GUI (`deckshare-gui`) targeting glibc
# (x86_64-unknown-linux-gnu) so winit can dynamically load Wayland/X11/xkbcommon
# and link against SteamOS's /usr/lib/libfontconfig.so without gcc/pkg-config.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
SUBCMD="${1:-build}"
shift || true
if ! command -v pkg-config >/dev/null 2>&1; then
  export PKG_CONFIG="$ROOT/scripts/pkg-config-shim.sh"
fi
exec bash "$ROOT/scripts/cargo.sh" "$SUBCMD" -p deckshare-gui --target x86_64-unknown-linux-gnu "$@"
