#!/usr/bin/env bash
# Build and stage the `reind` sidecar where Tauri's externalBin expects it.
#
#   packaging/scripts/stage-sidecar.sh <target-triple|universal-apple-darwin>
#
# Linux/macOS runners use the ordinary target triple. A macOS universal build
# needs both Apple targets already built; this script lipos them into the
# `universal-apple-darwin` name Tauri looks for.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
TARGET="${1:?usage: stage-sidecar.sh <target-triple|universal-apple-darwin>}"
export PATH="${HOME}/.cargo/bin:${PATH}"

# An optimisation level set for the whole build reaches third-party crates, and
# "s" makes the daemon's encryption many times slower (Cargo.toml's release
# profile picks the rein crates built for size). Joining two built binaries is fine.
if [[ "${TARGET}" != universal-apple-darwin && -n "${CARGO_PROFILE_RELEASE_OPT_LEVEL:-}" ]]; then
  printf 'error: unset CARGO_PROFILE_RELEASE_OPT_LEVEL to build the daemon\n' >&2
  exit 1
fi

case "${TARGET}" in
  universal-apple-darwin)
    X86="${ROOT}/target/x86_64-apple-darwin/release/reind"
    ARM="${ROOT}/target/aarch64-apple-darwin/release/reind"
    [[ -x "${X86}" && -x "${ARM}" ]] || {
      printf 'error: build both Apple targets before staging the universal sidecar\n' >&2
      exit 1
    }
    OUT="${ROOT}/apps/desktop/src-tauri/binaries/reind-${TARGET}"
    lipo -create -output "${OUT}" "${X86}" "${ARM}"
    ;;
  *windows*)
    cargo build --release --locked -p rein-daemon --target "${TARGET}"
    OUT="${ROOT}/apps/desktop/src-tauri/binaries/reind-${TARGET}.exe"
    cp "${ROOT}/target/${TARGET}/release/reind.exe" "${OUT}"
    ;;
  *)
    cargo build --release --locked -p rein-daemon --target "${TARGET}"
    OUT="${ROOT}/apps/desktop/src-tauri/binaries/reind-${TARGET}"
    cp "${ROOT}/target/${TARGET}/release/reind" "${OUT}"
    ;;
esac

chmod +x "${OUT}" 2>/dev/null || true
printf 'sidecar: %s (%s bytes)\n' "${OUT}" "$(stat -c '%s' "${OUT}" 2>/dev/null || stat -f '%z' "${OUT}")"
