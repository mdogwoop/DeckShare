#!/usr/bin/env bash
# Minimal GCC-driver compatible wrapper around rustc's bundled `ld.lld`
# for linking Rust build scripts and proc-macros on SteamOS without gcc/clang.
set -euo pipefail

LD_LLD="${DECKSHARE_LD_LLD:?DECKSHARE_LD_LLD must point to ld.lld}"

IS_SHARED=0
IS_STATIC=0
ARGS=()

while [[ $# -gt 0 ]]; do
  arg="$1"
  shift
  case "$arg" in
    -m64|-no-pie|-fPIC|-fPIE|-nodefaultlibs|-B*|-fuse-ld=*)
      ;;
    -pie)
      ARGS+=("-pie")
      ;;
    -shared)
      IS_SHARED=1
      ARGS+=("-shared")
      ;;
    -static)
      IS_STATIC=1
      ARGS+=("-static")
      ;;
    -Wl,*)
      IFS=',' read -r -a wl_parts <<< "${arg#-Wl,}"
      for p in "${wl_parts[@]}"; do
        ARGS+=("$p")
      done
      ;;
    -lgcc_s)
      if [[ -f /usr/lib/libgcc_s.so.1 ]]; then
        ARGS+=("/usr/lib/libgcc_s.so.1")
      fi
      ;;
    -lutil|-lrt|-lpthread|-ldl|-lm|-lc)
      ARGS+=("$arg")
      ;;
    *)
      ARGS+=("$arg")
      ;;
  esac
done

PREFIX=()
SUFFIX=()
if [[ "$IS_SHARED" -eq 1 ]]; then
  PREFIX+=("/usr/lib/crti.o")
  SUFFIX+=("/usr/lib/crtn.o")
elif [[ "$IS_STATIC" -eq 0 ]]; then
  PREFIX+=("--dynamic-linker" "/lib64/ld-linux-x86-64.so.2" "/usr/lib/Scrt1.o" "/usr/lib/crti.o")
  SUFFIX+=("/usr/lib/crtn.o")
fi

exec "$LD_LLD" \
  -m elf_x86_64 \
  --eh-frame-hdr \
  -L/usr/lib \
  -L/lib64 \
  "${PREFIX[@]}" \
  "${ARGS[@]}" \
  /usr/lib/libc.so \
  /usr/lib/libgcc_s.so.1 \
  "${SUFFIX[@]}"
