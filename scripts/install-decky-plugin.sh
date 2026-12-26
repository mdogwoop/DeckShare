#!/usr/bin/env bash
# Install the DeckShare Quick Access Menu plugin into ~/homebrew/plugins/deckshare-qam
# without touching SteamOS read-only /usr.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
SRC="$ROOT/decky-plugin"
DEST="${HOME}/homebrew/plugins/deckshare-qam"

if [[ ! -d "${HOME}/homebrew/plugins" ]]; then
  echo "error: Decky Loader plugins directory not found at ${HOME}/homebrew/plugins" >&2
  exit 1
fi

if [[ ! -f "$SRC/dist/index.js" ]]; then
  echo "note: $SRC/dist/index.js not built yet; build the TypeScript bundle with pnpm/npm (`cd decky-plugin && pnpm install && pnpm run build`) before restarting Decky Loader." >&2
fi

mkdir -p "$DEST"
cp "$SRC/plugin.json" "$SRC/main.py" "$DEST/"
if [[ -d "$SRC/dist" ]]; then
  rm -rf "$DEST/dist"
  cp -r "$SRC/dist" "$DEST/dist"
fi

echo "Installed DeckShare Decky plugin files to $DEST"
