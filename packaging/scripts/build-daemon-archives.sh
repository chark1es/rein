#!/usr/bin/env bash
# Create the standalone `reind` release archive for one target.
#
#   packaging/scripts/build-daemon-archives.sh <target-triple|universal-apple-darwin> [output-dir]
#
# The archive contains the binary and the service files from packaging/daemon/
# so a user can install it without cloning the repository. Checksums are
# written beside each archive and consumed by update-manifests.sh.
#
# It also writes the same binary as `h4rnd-v<version>-<target>` with an
# `h4rnd` inside: the names an h4rn 1.x daemon's `h4rnd update` looks for, so
# 1.x installs update to this release (ADR-066). The publish job's signed
# SHA256SUMS covers both.
#
# REIN_DAEMON_BINARY=<path> packs that binary instead of building one (the
# release-script tests use it).
set -euo pipefail
# shellcheck source=../../scripts/lib/legacy-env.sh
source "$(dirname "${BASH_SOURCE[0]}")/../../scripts/lib/legacy-env.sh"

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
TARGET="${1:?usage: build-daemon-archives.sh <target-triple|universal-apple-darwin> [output-dir]}"
OUT_DIR="${2:-${ROOT}/dist/daemon}"
VERSION="${REIN_VERSION:-$(sed -n 's/^version = "\(.*\)"/\1/p' "${ROOT}/Cargo.toml" | head -n 1)}"
PREBUILT="${REIN_DAEMON_BINARY:-}"
export PATH="${HOME}/.cargo/bin:${PATH}"

mkdir -p "${OUT_DIR}"
OUT_DIR="$(cd "${OUT_DIR}" && pwd)"
STAGE="$(mktemp -d)"
trap 'rm -rf "${STAGE}"' EXIT
NAME="reind-v${VERSION}-${TARGET}"
BUNDLE="${STAGE}/${NAME}"
mkdir -p "${BUNDLE}/contrib"
EXE=""
[[ "${TARGET}" == *windows* ]] && EXE=".exe"

# The binary.
if [[ -n "${PREBUILT}" ]]; then
  cp "${PREBUILT}" "${BUNDLE}/reind${EXE}"
elif [[ "${TARGET}" == universal-apple-darwin ]]; then
  X86="${ROOT}/target/x86_64-apple-darwin/release/reind"
  ARM="${ROOT}/target/aarch64-apple-darwin/release/reind"
  [[ -x "${X86}" && -x "${ARM}" ]] || {
    printf 'error: both Apple targets must be built before creating the universal archive\n' >&2
    exit 1
  }
  lipo -create -output "${BUNDLE}/reind" "${X86}" "${ARM}"
else
  # As in stage-sidecar.sh: "s" for the whole build makes encryption slow.
  if [[ -n "${CARGO_PROFILE_RELEASE_OPT_LEVEL:-}" ]]; then
    printf 'error: unset CARGO_PROFILE_RELEASE_OPT_LEVEL to build the daemon\n' >&2
    exit 1
  fi
  cargo build --release --locked -p rein-daemon --target "${TARGET}"
  cp "${ROOT}/target/${TARGET}/release/reind${EXE}" "${BUNDLE}/reind${EXE}"
  # The musl build is what SSH installs copy to any x86_64 server, so it must
  # need no loader or library there. Releases up to 2.9.0 named Alpine's loader
  # and did not start on glibc systems.
  if [[ "${TARGET}" == *linux-musl ]]; then
    if ! headers="$(readelf -lW "${BUNDLE}/reind")" || grep -qw INTERP <<<"${headers}"; then
      printf 'error: the %s build is not static: it needs a program loader\n' "${TARGET}" >&2
      exit 1
    fi
    "${BUNDLE}/reind" --version
  fi
fi

# The service files.
case "${TARGET}" in
  universal-apple-darwin)
    cp "${ROOT}/packaging/daemon/launchd/dev.rein.reind.plist" "${BUNDLE}/contrib/"
    ;;
  *windows*)
    cp "${ROOT}/packaging/daemon/windows/install-scheduled-task.ps1" "${BUNDLE}/contrib/"
    cp "${ROOT}/packaging/daemon/windows/uninstall-scheduled-task.ps1" "${BUNDLE}/contrib/"
    ;;
  *)
    cp "${ROOT}/packaging/daemon/systemd/reind.service" "${BUNDLE}/contrib/"
    ;;
esac

cat >"${BUNDLE}/README.txt" <<EOF
reind ${VERSION} for ${TARGET}

Run the daemon in the foreground:

    ./reind serve

Install and manage the per-user background service:

    ./reind service install
    ./reind service status
    ./reind service logs

The same unit/plist/task is in contrib/ if you prefer to install it by hand.
Update a release build with \`./reind update\` (it refuses an unsigned build).

The data directory defaults to the platform application-data directory; use
--data-dir or REIN_DATA_DIR to override it.
EOF

# The same binary under h4rn 1.x's names, for `h4rnd update` (ADR-066).
LEGACY_NAME="h4rnd-v${VERSION}-${TARGET}"
LEGACY_BUNDLE="${STAGE}/${LEGACY_NAME}"
mkdir -p "${LEGACY_BUNDLE}"
cp -R "${BUNDLE}/contrib" "${LEGACY_BUNDLE}/contrib"
cp -p "${BUNDLE}/reind${EXE}" "${LEGACY_BUNDLE}/h4rnd${EXE}"
cat >"${LEGACY_BUNDLE}/README.txt" <<EOF
h4rn is now rein. This is reind ${VERSION} for ${TARGET}, named h4rnd so that
\`h4rnd update\` on an h4rn 1.x install finds it. Your data, settings and
pairings carry over. For a new install, download ${NAME} instead.

\`./h4rnd service install\` replaces the h4rn background service with rein's.
EOF

# Packs one staged folder into OUT_DIR and writes its .sha256 beside it.
pack() {
  local name="$1" archive
  if [[ "${TARGET}" == *windows* ]]; then
    if command -v zip >/dev/null 2>&1; then
      (cd "${STAGE}" && zip -qr "${OUT_DIR}/${name}.zip" "${name}")
    else
      # Git Bash on a Windows runner has no `zip`; PowerShell needs Windows
      # paths, so convert them instead of handing it the MSYS/WSL path.
      local stage_win out_win
      stage_win="$(cygpath -w "${STAGE}" 2>/dev/null || wslpath -w "${STAGE}")"
      out_win="$(cygpath -w "${OUT_DIR}" 2>/dev/null || wslpath -w "${OUT_DIR}")"
      powershell.exe -NoProfile -NonInteractive -Command \
        "Compress-Archive -Path '${stage_win}\\${name}' -DestinationPath '${out_win}\\${name}.zip' -Force" \
        >/dev/null
    fi
    archive="${OUT_DIR}/${name}.zip"
  else
    tar -C "${STAGE}" -czf "${OUT_DIR}/${name}.tar.gz" "${name}"
    archive="${OUT_DIR}/${name}.tar.gz"
  fi

  if command -v sha256sum >/dev/null 2>&1; then
    (cd "${OUT_DIR}" && sha256sum "$(basename "${archive}")" >"$(basename "${archive}").sha256")
  else
    (cd "${OUT_DIR}" && shasum -a 256 "$(basename "${archive}")" >"$(basename "${archive}").sha256")
  fi

  printf 'archive: %s (%s bytes)\n' "${archive}" "$(stat -c '%s' "${archive}" 2>/dev/null || stat -f '%z' "${archive}")"
}

pack "${NAME}"
pack "${LEGACY_NAME}"
