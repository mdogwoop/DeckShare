#!/usr/bin/env bash
# Launch DeckShare Slint GUI cleanly from Steam Gaming Mode (Gamescope) or Desktop Mode.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
CLI_BIN="$ROOT/target/x86_64-unknown-linux-musl/release/deckshare"
GUI_BIN="$ROOT/target/x86_64-unknown-linux-gnu/release/deckshare-gui"

if [[ ! -x "$GUI_BIN" ]]; then
  GUI_BIN="$ROOT/target/x86_64-unknown-linux-gnu/debug/deckshare-gui"
fi
if [[ ! -x "$CLI_BIN" ]]; then
  CLI_BIN="$ROOT/target/x86_64-unknown-linux-musl/debug/deckshare"
fi

export PATH="$(dirname "$CLI_BIN"):$PATH"
cd "$ROOT"
exec "$GUI_BIN" "$@"
