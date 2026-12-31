#!/usr/bin/env bash
# Build a self-contained Type-2 AppImage (FUSE3 static runtime) for DeckShare on SteamOS & Linux.
#
# Usage:
#   ./scripts/build-appimage.sh v0.1.0-alpha.2 [OUT_DIR]
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
VERSION="${1:-v0.1.0-alpha.2}"
OUT_DIR="${2:-/tmp/deckshare-appimage-dist}"

command -v mksquashfs >/dev/null 2>&1 || {
  echo "error: mksquashfs is required to build an AppImage" >&2
  exit 1
}

ARCH="$(uname -m)"
case "$ARCH" in
  x86_64|amd64) ARCH="x86_64" ;;
  *)
    echo "error: unsupported AppImage architecture: $ARCH (expected x86_64)" >&2
    exit 1
    ;;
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

# Fetch or reuse official static Type-2 AppImage runtime (FUSE3 static, works on SteamOS without libfuse2)
RUNTIME_CACHE="$ROOT/build/appimage-runtime-${ARCH}"
mkdir -p "$ROOT/build"
if [[ ! -s "$RUNTIME_CACHE" ]]; then
  RUNTIME_URL="https://github.com/AppImage/type2-runtime/releases/download/continuous/runtime-${ARCH}"
  echo "[AppImage] Downloading static Type-2 runtime from $RUNTIME_URL ..."
  curl -fL --progress-bar "$RUNTIME_URL" -o "${RUNTIME_CACHE}.tmp"
  chmod 0755 "${RUNTIME_CACHE}.tmp"
  mv "${RUNTIME_CACHE}.tmp" "$RUNTIME_CACHE"
fi

STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE"' EXIT

APPDIR="$STAGE/DeckShare.AppDir"
mkdir -p \
  "$APPDIR/usr/bin" \
  "$APPDIR/usr/share/deckshare/assets" \
  "$APPDIR/usr/share/deckshare/python" \
  "$APPDIR/usr/share/deckshare/scripts"

install -m 0755 "$CLI_BIN" "$APPDIR/usr/bin/deckshare"
install -m 0755 "$HELPER_BIN" "$APPDIR/usr/bin/deckshare-wifi-helper"
install -m 0755 "$GUI_BIN" "$APPDIR/usr/bin/deckshare-gui"
install -m 0644 "$ROOT/python/ldn_backend.py" "$APPDIR/usr/share/deckshare/python/ldn_backend.py"
install -m 0644 "$ROOT/assets/deckshare-icon.svg" "$APPDIR/usr/share/deckshare/assets/deckshare-icon.svg"
install -m 0644 "$ROOT/assets/deckshare-icon.svg" "$APPDIR/deckshare.svg"
ln -sf deckshare.svg "$APPDIR/.DirIcon"
install -m 0755 "$ROOT/scripts/add-to-steam.py" "$APPDIR/usr/share/deckshare/scripts/add-to-steam.py"

mkdir -p "$APPDIR/usr/libexec/media"
for tool in ffmpeg ffplay ffprobe; do
  install -m 0755 "$ROOT/scripts/media-fallback.sh" "$APPDIR/usr/libexec/media/$tool"
done

# Bundle pure open-source Python LDN runtime (ldn + trio/pycryptodome/netlink) so SteamOS works out of the box.
copy_py_tree() {
  local src="$1"
  local dst="$2"
  mkdir -p "$dst"
  (cd "$src" && tar --exclude='__pycache__' --exclude='*.pyc' -cf - .) | tar -C "$dst" -xf -
}

if [[ -d "$ROOT/python/vendor/ldn" && -d "$ROOT/python/vendor/deps" ]]; then
  copy_py_tree "$ROOT/python/vendor/ldn" "$APPDIR/usr/share/deckshare/python/vendor/ldn"
  copy_py_tree "$ROOT/python/vendor/deps" "$APPDIR/usr/share/deckshare/python/vendor/deps"
elif [[ -d "$ROOT/../Deck-Receiver/build/ldn/ldn-0.0.22/ldn" && -d "$ROOT/../Deck-Receiver/build/ldn/deps" ]]; then
  copy_py_tree "$ROOT/../Deck-Receiver/build/ldn/ldn-0.0.22/ldn" "$APPDIR/usr/share/deckshare/python/vendor/ldn"
  copy_py_tree "$ROOT/../Deck-Receiver/build/ldn/deps" "$APPDIR/usr/share/deckshare/python/vendor/deps"
elif [[ -d "/var/lib/deckshare/libexec/python/vendor/ldn" && -d "/var/lib/deckshare/libexec/python/vendor/deps" ]]; then
  copy_py_tree "/var/lib/deckshare/libexec/python/vendor/ldn" "$APPDIR/usr/share/deckshare/python/vendor/ldn"
  copy_py_tree "/var/lib/deckshare/libexec/python/vendor/deps" "$APPDIR/usr/share/deckshare/python/vendor/deps"
else
  echo "warn: Python ldn vendor runtime not found locally; Wi-Fi helper will rely on system Python ldn package" >&2
fi

cat > "$APPDIR/deckshare.desktop" <<'EOF'
[Desktop Entry]
Type=Application
Name=DeckShare
Comment=Nintendo Switch 2 local GameShare client for Steam Deck
Exec=AppRun
Icon=deckshare
Terminal=false
Categories=Game;
EOF

cat > "$APPDIR/AppRun" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
export APPDIR="${APPDIR:-$HERE}"
export PATH="$HERE/usr/bin:$PATH:$HERE/usr/libexec/media"
if [[ "${1:-}" == "--cli" ]]; then
  shift
  exec "$HERE/usr/bin/deckshare" "$@"
fi
if [[ -n "${GAMESCOPE_WAYLAND_DISPLAY:-}" || "${SteamGamepadUI:-}" == "1" || "${STEAM_GAMEPADUI:-}" == "1" ]]; then
  export WINIT_X11_SCALE_FACTOR="${WINIT_X11_SCALE_FACTOR:-1}"
  export SLINT_SCALE_FACTOR="${SLINT_SCALE_FACTOR:-1}"
fi
exec "$HERE/usr/bin/deckshare-gui" "$@"
EOF
chmod 0755 "$APPDIR/AppRun"
chmod -R a+rX "$APPDIR"

SQUASH="$STAGE/deckshare.squashfs"
echo "[AppImage] Creating SquashFS filesystem..."
mksquashfs "$APPDIR" "$SQUASH" -root-owned -noappend -comp zstd -quiet

mkdir -p "$OUT_DIR"
OUT_FILE="$OUT_DIR/DeckShare-${VERSION}-${ARCH}.AppImage"
SHA_FILE="${OUT_FILE}.sha256"

cat "$RUNTIME_CACHE" "$SQUASH" > "${OUT_FILE}.tmp"
chmod 0755 "${OUT_FILE}.tmp"
mv -f "${OUT_FILE}.tmp" "$OUT_FILE"
(cd "$OUT_DIR" && sha256sum "$(basename "$OUT_FILE")" > "$(basename "$SHA_FILE")")

echo "[AppImage] Built successfully:"
ls -lh "$OUT_FILE" "$SHA_FILE"
cat "$SHA_FILE"
