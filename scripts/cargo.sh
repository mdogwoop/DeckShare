#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

# Locate cargo/rustc either from PATH or the adjacent Steam Deck offline toolchain.
if ! command -v cargo >/dev/null 2>&1; then
  ALT_RUST="${DECKSHARE_RUST_ROOT:-$ROOT/../Deck-Receiver/build/rust}"
  if [[ -x "$ALT_RUST/rustc-gnu/bin/rustc" && -x "$ALT_RUST/cargo-gnu/bin/cargo" ]]; then
    export PATH="$ALT_RUST/rustc-gnu/bin:$ALT_RUST/cargo-gnu/bin:$PATH"
    export CARGO_HOME="${CARGO_HOME:-$ROOT/.cargo-home}"
  else
    echo "error: cargo not found in PATH and no fallback toolchain at $ALT_RUST" >&2
    exit 1
  fi
fi

# On SteamOS without a system C compiler, use rustc's bundled ld.lld for host
# build scripts/proc-macros and rust-lld + musl for target binaries.
if ! command -v cc >/dev/null 2>&1 && ! command -v gcc >/dev/null 2>&1 && ! command -v clang >/dev/null 2>&1; then
  SYSROOT="$(rustc --print sysroot)"
  RUST_LLD="$(find "$SYSROOT" -name rust-lld -type f 2>/dev/null | head -n 1 || true)"
  LD_LLD="$(find "$SYSROOT" -name ld.lld -type f 2>/dev/null | head -n 1 || true)"
  if [[ -n "$LD_LLD" ]]; then
    export DECKSHARE_LD_LLD="$LD_LLD"
    export CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER="$ROOT/scripts/lld-cc.sh"
  fi
  if [[ -n "$RUST_LLD" ]]; then
    export CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER="$RUST_LLD"
    SUBCMD="${1:-}"
    HAS_TARGET=0
    for arg in "$@"; do
      if [[ "$arg" == "--target" || "$arg" == --target=* ]]; then
        HAS_TARGET=1
        break
      fi
    done
    if [[ "$HAS_TARGET" -eq 0 ]]; then
      case "$SUBCMD" in
        build|check|test|run|clippy)
          shift
          exec cargo "$SUBCMD" --target x86_64-unknown-linux-musl "$@"
          ;;
      esac
    fi
  fi
fi

exec cargo "$@"
