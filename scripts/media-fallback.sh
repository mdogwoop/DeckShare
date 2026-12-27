#!/usr/bin/env bash
# Used only when the host PATH has no matching media command.
set -eu
tool="${0##*/}"
for root in "${XDG_DATA_HOME:-$HOME/.local/share}/flatpak/runtime" /var/lib/flatpak/runtime; do
  for branch in 26.08 25.08 24.08; do
    base="$root/org.freedesktop.Platform/x86_64/$branch/active/files"
    [[ -x "$base/bin/$tool" ]] || continue
    libs="$base/lib/x86_64-linux-gnu"
    extra="$root/org.freedesktop.Platform.codecs-extra/x86_64/$branch-extra/active/files/lib"
    export LD_LIBRARY_PATH="$extra:$libs:$libs/pulseaudio"
    exec "$base/bin/$tool" "$@"
  done
done
echo "DeckShare: $tool is unavailable. Install FFmpeg with H.264 support." >&2
exit 127
