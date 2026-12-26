#!/usr/bin/env bash
# Package prebuilt DeckShare release binaries & assets into a self-contained tarball + SHA-256 file.
#
# Usage:
#   ./scripts/package-release.sh v0.1.0-alpha.1 [OUT_DIR]
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
VERSION="${1:-}"
OUT_DIR="${2:-/tmp/deckshare-release-dist}"

if [[ -z "$VERSION" ]]; then
  echo "Usage: $0 <version-tag> [out-dir]" >&2
  echo "Example: $0 v0.1.0-alpha.1 /tmp/deckshare-release-dist" >&2
  exit 1
fi

ARCH="$(uname -m)"
case "$ARCH" in
  x86_64|amd64) ARCH="x86_64" ;;
  aarch64|arm64) ARCH="aarch64" ;;
esac

find_bin() {
  for p in "$@"; do
    if [[ -x "$p" ]]; then
      printf '%s\n' "$p"
      return 0
    fi
  done
  return 1
}

CLI_BIN="$(find_bin \
  "$ROOT/target/x86_64-unknown-linux-musl/release/deckshare" \
  "$ROOT/target/release/deckshare" \
  "$ROOT/target/x86_64-unknown-linux-gnu/release/deckshare")" || {
  echo "error: release deckshare binary not found; build first with ./scripts/cargo.sh build --release" >&2
  exit 1
}

HELPER_BIN="$(find_bin \
  "$ROOT/target/x86_64-unknown-linux-musl/release/deckshare-wifi-helper" \
  "$ROOT/target/release/deckshare-wifi-helper" \
  "$ROOT/target/x86_64-unknown-linux-gnu/release/deckshare-wifi-helper")" || {
  echo "error: release deckshare-wifi-helper binary not found" >&2
  exit 1
}

GUI_BIN="$(find_bin \
  "$ROOT/target/x86_64-unknown-linux-gnu/release/deckshare-gui" \
  "$ROOT/target/release/deckshare-gui")" || {
  echo "error: release deckshare-gui binary not found; build first with ./scripts/build-gui.sh build --release" >&2
  exit 1
}

PKG_NAME="deckshare-${VERSION}-linux-${ARCH}"
STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE"' EXIT

DEST="$STAGE/$PKG_NAME"
mkdir -p "$DEST/bin" "$DEST/assets" "$DEST/python" "$DEST/scripts" "$DEST/decky-plugin/src"

install -m 0755 "$CLI_BIN" "$DEST/bin/deckshare"
install -m 0755 "$HELPER_BIN" "$DEST/bin/deckshare-wifi-helper"
install -m 0755 "$GUI_BIN" "$DEST/bin/deckshare-gui"

install -m 0644 "$ROOT/python/ldn_backend.py" "$DEST/python/ldn_backend.py"

# Bundle open-source Python LDN runtime (ldn + trio/pycryptodome/netlink) when available
# so SteamOS users do not need pip or internet Python installs after extracting the release.
copy_py_tree() {
  local src="$1"
  local dst="$2"
  mkdir -p "$dst"
  (cd "$src" && tar --exclude='__pycache__' --exclude='*.pyc' -cf - .) | tar -C "$dst" -xf -
}

if [[ -d "$ROOT/python/vendor/ldn" && -d "$ROOT/python/vendor/deps" ]]; then
  copy_py_tree "$ROOT/python/vendor/ldn" "$DEST/python/vendor/ldn"
  copy_py_tree "$ROOT/python/vendor/deps" "$DEST/python/vendor/deps"
elif [[ -d "$ROOT/../Deck-Receiver/build/ldn/ldn-0.0.22/ldn" && -d "$ROOT/../Deck-Receiver/build/ldn/deps" ]]; then
  copy_py_tree "$ROOT/../Deck-Receiver/build/ldn/ldn-0.0.22/ldn" "$DEST/python/vendor/ldn"
  copy_py_tree "$ROOT/../Deck-Receiver/build/ldn/deps" "$DEST/python/vendor/deps"
elif [[ -d "/var/lib/deckshare/libexec/python/vendor/ldn" && -d "/var/lib/deckshare/libexec/python/vendor/deps" ]]; then
  copy_py_tree "/var/lib/deckshare/libexec/python/vendor/ldn" "$DEST/python/vendor/ldn"
  copy_py_tree "/var/lib/deckshare/libexec/python/vendor/deps" "$DEST/python/vendor/deps"
fi

install -m 0644 "$ROOT/assets/deckshare-icon.svg" "$DEST/assets/deckshare-icon.svg"
install -m 0755 "$ROOT/scripts/add-to-steam.py" "$DEST/scripts/add-to-steam.py"
install -m 0755 "$ROOT/scripts/install-decky-plugin.sh" "$DEST/scripts/install-decky-plugin.sh"
install -m 0755 "$ROOT/install.sh" "$DEST/install.sh"
install -m 0644 "$ROOT/README.md" "$DEST/README.md"
install -m 0644 "$ROOT/LICENSE" "$DEST/LICENSE"

# Include Decky plugin source/metadata (excluding __pycache__)
install -m 0644 "$ROOT/decky-plugin/plugin.json" "$DEST/decky-plugin/plugin.json"
install -m 0644 "$ROOT/decky-plugin/main.py" "$DEST/decky-plugin/main.py"
install -m 0644 "$ROOT/decky-plugin/package.json" "$DEST/decky-plugin/package.json"
install -m 0644 "$ROOT/decky-plugin/tsconfig.json" "$DEST/decky-plugin/tsconfig.json"
install -m 0644 "$ROOT/decky-plugin/rollup.config.js" "$DEST/decky-plugin/rollup.config.js"
install -m 0644 "$ROOT/decky-plugin/src/index.tsx" "$DEST/decky-plugin/src/index.tsx"
if [[ -d "$ROOT/decky-plugin/dist" ]]; then
  cp -r "$ROOT/decky-plugin/dist" "$DEST/decky-plugin/dist"
fi

printf '%s\n' "$VERSION" > "$DEST/VERSION"

mkdir -p "$OUT_DIR"
TARBALL="$OUT_DIR/${PKG_NAME}.tar.gz"
SHAFILE="${TARBALL}.sha256"

tar -C "$STAGE" -czf "$TARBALL" "$PKG_NAME"
(cd "$OUT_DIR" && sha256sum "$(basename "$TARBALL")" > "$(basename "$SHAFILE")")

echo "Packaged release archive:"
ls -lh "$TARBALL" "$SHAFILE"
cat "$SHAFILE"
