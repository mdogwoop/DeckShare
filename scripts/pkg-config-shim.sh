#!/usr/bin/env bash
# Minimal pkg-config shim for SteamOS (which ships /usr/lib/libfontconfig.so
# without the pkg-config binary).
set -euo pipefail

want_libs=0
want_cflags=0
want_modversion=0
pkg=""

for arg in "$@"; do
  case "$arg" in
    --libs|--libs-only-l|--libs-only-L) want_libs=1 ;;
    --cflags) want_cflags=1 ;;
    --modversion) want_modversion=1 ;;
    --exists|--atleast-version=*|--max-version=*|--exact-version=*|--variable=*) ;;
    -*) ;;
    *) pkg="$arg" ;;
  esac
done

case "$pkg" in
  fontconfig)
    [[ -e /usr/lib/libfontconfig.so ]] || exit 1
    if [[ "$want_modversion" -eq 1 ]]; then
      echo "2.15.0"
    elif [[ "$want_libs" -eq 1 ]]; then
      echo "-L/usr/lib -lfontconfig"
    elif [[ "$want_cflags" -eq 1 ]]; then
      echo "-I/usr/include"
    fi
    exit 0
    ;;
  *)
    exit 1
    ;;
esac
