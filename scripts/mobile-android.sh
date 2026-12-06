#!/usr/bin/env bash
# Build, install and verify the rein Android app from WSL2.
#
# The build runs on the Linux side: the Rust toolchain, Android SDK and NDK are
# all here, and building in place avoids mirroring the worktree to a Windows
# path (which is what apps/desktop needs only because WebKitGTK is unavailable).
# Gradle/APK artefacts go through the Windows adb.exe to the Windows emulator.
#
# Usage:
#   scripts/mobile-android.sh <command>
#
# Commands:
#   init         Generate src-tauri/gen/android and apply native/overlay files
#   build        Build debug APKs, one per ABI (see REIN_ANDROID_TARGETS)
#   build-release
#                Build the release AAB and APK. Signing is read from
#                ANDROID_KEYSTORE_PATH/_PASSWORD, ANDROID_KEY_ALIAS and
#                ANDROID_KEY_PASSWORD; without them Gradle signs with the debug
#                key so locally produced artifacts stay installable.
#   test         Run the app's JVM unit tests (app/src/test) in the project
#                `build` produced, for the first ABI in REIN_ANDROID_TARGETS.
#                Run `build` first: Gradle needs the files its Rust build writes.
#   install      Install the newest APK on the running emulator/device
#   run          build + install + daemon + adb reverse + deep-link launch + screenshot
#   screenshot   Capture the emulator screen to apps/mobile/screenshots/
#   logs         Dump filtered logcat to apps/mobile/screenshots/logcat.txt
#   daemon       Start the demo daemon (fake harness) if it is not running
#
# Environment:
#   REIN_ANDROID_TARGETS   space-separated rust targets for debug builds
#                          (default: "x86_64 aarch64": emulator + phone ABIs,
#                          one APK per ABI)
#   REIN_ANDROID_RELEASE_TARGETS
#                          ABIs for `build-release` (default:
#                          "aarch64 armv7 x86_64")
#   REIN_ANDROID_CONFIG    extra Tauri config overlay for release builds
#                          (used for the versionCode from the CI run number)
#   REIN_AVD               emulator AVD (default: Medium_Phone_API_36.0)
#   REIN_PORT              daemon port (default: 47800)
#   REIN_DATA_DIR          daemon data dir
#                          (default: ~/.local/share/rein-mobile-daemon)
#   REIN_DAEMON_BIN        reind binary (default: $CARGO_TARGET_DIR or
#                          target/debug/reind)
#   REIN_ADB / REIN_EMULATOR  Windows tool paths
#   REIN_WIN_USER          Windows profile name for the default tool paths
#                          (default: $USER)
#   REIN_ANDROID_REINIT=1  regenerate gen/android before building
#   REIN_NO_EMULATOR=1     never start the emulator
#
# The emulator reaches the Windows host at 10.0.2.2. WSL2 forwards its loopback
# listeners to Windows localhost, so `adb reverse tcp:47800 tcp:47800` lets the
# app use ws://127.0.0.1:47800/ws through the Windows adb server, which is both
# faster than NAT and the same URL a desktop/dev browser uses.

set -euo pipefail
# shellcheck source=lib/legacy-env.sh
source "$(dirname "${BASH_SOURCE[0]}")/lib/legacy-env.sh"

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
MOBILE_DIR="${REPO_ROOT}/apps/mobile"
GEN_DIR="${MOBILE_DIR}/src-tauri/gen/android"
OVERLAY_DIR="${MOBILE_DIR}/native/android"
SCREENSHOT_DIR="${MOBILE_DIR}/screenshots"
ANDROID_SDK="${ANDROID_HOME:-${HOME}/Android/Sdk}"

# The Windows side of WSL is where Android Studio installed the device tools.
# The Windows profile name normally matches $USER; override it with
# REIN_WIN_USER (or pass full REIN_ADB / REIN_EMULATOR paths) when it does not.
WIN_USER="${REIN_WIN_USER:-${USER}}"
ADB="${REIN_ADB:-/mnt/c/Users/${WIN_USER}/AppData/Local/Android/Sdk/platform-tools/adb.exe}"
EMULATOR="${REIN_EMULATOR:-/mnt/c/Users/${WIN_USER}/AppData/Local/Android/Sdk/emulator/emulator.exe}"
AVD="${REIN_AVD:-Medium_Phone_API_36.0}"
PACKAGE="dev.spwnd.rein"
PORT="${REIN_PORT:-47800}"
DATA_DIR="${REIN_DATA_DIR:-${HOME}/.local/share/rein-mobile-daemon}"
TARGET_DIR="${CARGO_TARGET_DIR:-${REPO_ROOT}/target}"
[[ "${TARGET_DIR}" = /* ]] || TARGET_DIR="${REPO_ROOT}/${TARGET_DIR}"
DAEMON_BIN="${REIN_DAEMON_BIN:-${TARGET_DIR}/debug/reind}"
TARGETS="${REIN_ANDROID_TARGETS:-x86_64 aarch64}"

log() {
  printf '\n== %s ==\n' "$*"
}

die() {
  printf 'error: %s\n' "$*" >&2
  exit 1
}

find_java() {
  if [[ -n "${JAVA_HOME:-}" && -x "${JAVA_HOME}/bin/java" ]]; then
    return
  fi
  local candidate
  candidate="$(ls -d "${HOME}"/.local/jdk/jdk-21* 2>/dev/null | sort -V | tail -n 1 || true)"
  if [[ -z "${candidate}" ]]; then
    log "Downloading Temurin JDK 21 into ~/.local/jdk"
    mkdir -p "${HOME}/.local/jdk"
    curl -fsSL --retry 3 -o /tmp/rein-jdk21.tar.gz \
      "https://api.adoptium.net/v3/binary/latest/21/ga/linux/x64/jdk/hotspot/normal/eclipse"
    tar -xzf /tmp/rein-jdk21.tar.gz -C "${HOME}/.local/jdk"
    rm -f /tmp/rein-jdk21.tar.gz
    candidate="$(ls -d "${HOME}"/.local/jdk/jdk-21* 2>/dev/null | sort -V | tail -n 1 || true)"
  fi
  [[ -n "${candidate}" ]] || die "could not install a JDK 21"
  JAVA_HOME="${candidate}"
  export JAVA_HOME
}

setup_env() {
  find_java
  export ANDROID_HOME="${ANDROID_SDK}"
  export ANDROID_SDK_ROOT="${ANDROID_SDK}"
  if [[ -z "${NDK_HOME:-}" ]]; then
    NDK_HOME="$(ls -d "${ANDROID_SDK}"/ndk/* 2>/dev/null | sort -V | tail -n 1 || true)"
    export NDK_HOME
  fi
  export PATH="${HOME}/.cargo/bin:${JAVA_HOME}/bin:${ANDROID_SDK}/platform-tools:${PATH}"
  export CI="${CI:-1}"
  [[ -d "${ANDROID_SDK}" ]] || die "Android SDK not found at ${ANDROID_SDK}"
  [[ -n "${NDK_HOME:-}" && -d "${NDK_HOME}" ]] || die "Android NDK not found under ${ANDROID_SDK}/ndk"
  command -v bun >/dev/null || die "bun is not on PATH"
  command -v cargo >/dev/null || die "cargo is not on PATH"
}

rust_target_triple() {
  case "$1" in
    x86_64) printf 'x86_64-linux-android' ;;
    aarch64) printf 'aarch64-linux-android' ;;
    armv7) printf 'armv7-linux-androideabi' ;;
    i686) printf 'i686-linux-android' ;;
    *) die "unknown Android target $1 (expected x86_64, aarch64, armv7 or i686)" ;;
  esac
}

ensure_rust_targets() {
  local target triple installed
  local targets="${1:-${TARGETS}}"
  installed="$(rustup target list --installed)"
  for target in ${targets}; do
    triple="$(rust_target_triple "${target}")"
    if ! grep -qx "${triple}" <<<"${installed}"; then
      log "Installing Rust target ${triple}"
      rustup target add "${triple}"
    fi
  done
}

apply_native_overlay() {
  [[ -d "${OVERLAY_DIR}/app" ]] || die "native overlay is missing at ${OVERLAY_DIR}/app"
  # The overlay owns the manifest, MainActivity, Keystore plugin and network
  # security policy. The overlay manifest carries the rein:// intent filter
  # inside the deep-link plugin's AUTO-GENERATED comment block: the plugin
  # rewrites that block when its build script runs, and the filter stays
  # present when an up-to-date cargo build skips the plugin entirely (cargo
  # build scripts are not rerun just because the generated manifest changed).
  cp -a "${OVERLAY_DIR}/app/." "${GEN_DIR}/app/"
  # Firebase configuration is an operator secret, never checked in. The
  # Google Services plugin is only applied when this file is present, so a
  # build without one still compiles and reports alerts unavailable.
  if [[ -n "${REIN_ANDROID_GOOGLE_SERVICES_FILE:-}" ]]; then
    [[ -f "${REIN_ANDROID_GOOGLE_SERVICES_FILE}" ]] \
      || die "REIN_ANDROID_GOOGLE_SERVICES_FILE does not exist"
    cp "${REIN_ANDROID_GOOGLE_SERVICES_FILE}" "${GEN_DIR}/app/google-services.json"
  else
    rm -f "${GEN_DIR}/app/google-services.json"
  fi
}

ensure_android_project() {
  if [[ ! -d "${GEN_DIR}" || "${REIN_ANDROID_REINIT:-0}" == "1" ]]; then
    log "Generating the Tauri Android project"
    rm -rf "${GEN_DIR}"
    (cd "${MOBILE_DIR}" && bun run tauri android init --ci)
  fi
  apply_native_overlay
}

build_apk() {
  setup_env
  ensure_rust_targets
  ensure_android_project

  local -a targets
  read -r -a targets <<<"${TARGETS}"
  local -a args=(--debug --apk --ci)
  args+=(--target "${targets[@]}")
  if [[ "${#targets[@]}" -gt 1 ]]; then
    args+=(--split-per-abi)
  fi

  log "Building the debug APK (${TARGETS})"
  # Debug APKs keep the daemon URL + token form under Add a computer →
  # Connect by URL (ADR-083); `vite build` folds it away in release builds.
  (cd "${MOBILE_DIR}" && VITE_REIN_DEV_CONNECT=1 bun run tauri android build "${args[@]}")

  local apk
  apk="$(newest_apk || true)"
  [[ -n "${apk}" ]] || die "the build produced no APK"
  log "APK ${apk}"
}

build_release() {
  setup_env
  local targets="${REIN_ANDROID_RELEASE_TARGETS:-aarch64 armv7 x86_64}"
  TARGETS="${targets}"
  ensure_rust_targets "${targets}"
  ensure_android_project

  if [[ -n "${ANDROID_KEYSTORE_PATH:-}" && -n "${ANDROID_KEYSTORE_PASSWORD:-}" && -n "${ANDROID_KEY_ALIAS:-}" ]]; then
    printf 'Signing release with keystore %s (alias %s)\n' \
      "${ANDROID_KEYSTORE_PATH}" "${ANDROID_KEY_ALIAS}"
  else
    printf 'warning: no release keystore configured; the release variant is debug-signed\n' >&2
    printf '         set ANDROID_KEYSTORE_PATH, ANDROID_KEYSTORE_PASSWORD, ANDROID_KEY_ALIAS,\n' >&2
    printf '         and optionally ANDROID_KEY_PASSWORD (see docs/release.md)\n' >&2
  fi

  local -a args=(--apk --aab --ci --target ${targets})
  if [[ -n "${REIN_ANDROID_CONFIG:-}" ]]; then
    args+=(--config "${REIN_ANDROID_CONFIG}")
  fi
  log "Building the release APK and AAB (${targets})"
  (cd "${MOBILE_DIR}" && bun run tauri android build "${args[@]}")

  local aab apk
  # Tauri's Gradle invocation puts the universal AAB under
  # bundle/universalRelease and the APK under apk/universal/release, so search
  # the whole outputs tree and take the newest of each kind.
  aab="$(find "${GEN_DIR}/app/build/outputs/bundle" -type f -name '*.aab' \
    -printf '%T@ %p\n' 2>/dev/null | sort -nr | awk 'NR == 1 { print $2 }' || true)"
  apk="$(find "${GEN_DIR}/app/build/outputs/apk" -type f -name '*.apk' -path '*release*' \
    -printf '%T@ %p\n' 2>/dev/null | sort -nr | awk 'NR == 1 { print $2 }' || true)"
  [[ -n "${aab}" ]] || die "the release build produced no AAB"
  [[ -n "${apk}" ]] || die "the release build produced no APK"
  log "AAB ${aab}"
  log "APK ${apk}"
}

# The Gradle product flavor Tauri's Rust plugin creates for a Rust target.
gradle_flavor() {
  case "$1" in
    x86_64) printf 'X86_64' ;;
    aarch64) printf 'Arm64' ;;
    armv7) printf 'Arm' ;;
    i686) printf 'X86' ;;
    *) die "unknown Android target $1 (expected x86_64, aarch64, armv7 or i686)" ;;
  esac
}

run_unit_tests() {
  setup_env
  # `tauri.settings.gradle` (the Tauri Android library and plugin projects)
  # is written by the Rust build, so the project cannot configure before one.
  # Check it first: `test` never generates or deletes the project, whatever
  # REIN_ANDROID_REINIT says.
  [[ -f "${GEN_DIR}/tauri.settings.gradle" ]] \
    || die "the Android project has not been built yet; run scripts/mobile-android.sh build first"
  # Copy the overlay again so the tests and resources under test are the
  # checked-in ones, even if they changed since the last build.
  apply_native_overlay
  # Gradle passes a unit-test task with no test sources (NO-SOURCE), so a
  # broken overlay copy must fail here instead of passing with nothing run.
  [[ -f "${GEN_DIR}/app/src/test/java/dev/spwnd/rein/PushResourcesTest.kt" ]] \
    || die "the unit tests did not reach ${GEN_DIR}/app/src/test; check the native overlay"

  local -a targets
  read -r -a targets <<<"${TARGETS}"
  # The tests are plain JVM code, the same for every ABI. Use a flavor
  # `build` already compiled, so Gradle reuses its classes and resources and
  # the dependencies it downloaded instead of building another variant:
  # `build` compiles the universal flavor for one target and one flavor per
  # ABI for several (--split-per-abi). The unit-test task does not depend on
  # the Rust library, so no Rust is rebuilt.
  local flavor="Universal"
  if [[ "${#targets[@]}" -gt 1 ]]; then
    flavor="$(gradle_flavor "${targets[0]}")"
  fi
  local task="test${flavor}DebugUnitTest"
  log "Running the JVM unit tests (${task})"
  (cd "${GEN_DIR}" && ./gradlew --console=plain "${task}")
}

newest_apk() {
  local preferred="${1:-}"
  local found
  if [[ -n "${preferred}" ]]; then
    found="$(find "${GEN_DIR}/app/build/outputs/apk" -type f -name "*${preferred}*.apk" \
      -printf '%T@ %p\n' 2>/dev/null | sort -nr | awk 'NR == 1 { print $2 }')"
    if [[ -n "${found}" ]]; then
      printf '%s\n' "${found}"
      return
    fi
  fi
  find "${GEN_DIR}/app/build/outputs/apk" -type f -name '*.apk' \
    -printf '%T@ %p\n' 2>/dev/null | sort -nr | awk 'NR == 1 { print $2 }'
}

device_connected() {
  "${ADB}" start-server >/dev/null 2>&1 || true
  # Windows adb.exe emits CRLF; strip the CR so the state column matches.
  "${ADB}" devices | tr -d '\r' | awk '$2 == "device" { found = 1 } END { exit !found }'
}

wait_for_boot() {
  local deadline=$((SECONDS + 240))
  while ((SECONDS < deadline)); do
    if [[ "$("${ADB}" shell getprop sys.boot_completed 2>/dev/null | tr -d '\r')" == "1" ]]; then
      return
    fi
    sleep 2
  done
  die "the emulator did not finish booting"
}

ensure_device() {
  if device_connected; then
    log "Using the connected Android device"
    return
  fi
  [[ "${REIN_NO_EMULATOR:-0}" == "1" ]] && die "no Android device is connected"

  log "Starting the ${AVD} emulator"
  nohup "${EMULATOR}" -avd "${AVD}" -no-snapshot-save \
    >/tmp/rein-emulator.log 2>&1 &
  wait_for_boot
}

install_apk() {
  ensure_device
  local apk="${REIN_APK:-$(newest_apk x86_64)}"
  if [[ -z "${apk}" ]]; then
    apk="$(newest_apk)"
  fi
  [[ -n "${apk}" ]] || die "no APK found; run the build command first"
  log "Installing $(basename "${apk}")"
  # A Windows adb.exe cannot open a Linux path, and `adb install` on one hangs
  # instead of failing. Stage the APK under the Windows temp dir when the adb
  # binary is a /mnt/c path, then install from the Windows path.
  local install_path="${apk}"
  if [[ "${ADB}" == /mnt/* ]]; then
    local win_temp="/mnt/c/Users/${WIN_USER}/AppData/Local/Temp/rein-mobile"
    mkdir -p "${win_temp}"
    cp -f "${apk}" "${win_temp}/app.apk"
    install_path="C:\\Users\\${WIN_USER}\\AppData\\Local\\Temp\\rein-mobile\\app.apk"
  fi
  "${ADB}" install -r -t "${install_path}"
}

daemon_healthy() {
  curl -fsS -m 2 -o /dev/null "http://127.0.0.1:${PORT}/healthz" 2>/dev/null
}

ensure_daemon() {
  mkdir -p "${DATA_DIR}"
  if daemon_healthy; then
    log "Daemon already listening on 127.0.0.1:${PORT}"
  else
    if [[ ! -x "${DAEMON_BIN}" ]]; then
      log "Building reind"
      (cd "${REPO_ROOT}" && cargo build -p rein-daemon)
    fi
    log "Starting the demo daemon on 127.0.0.1:${PORT} (fake harness)"
    (cd "${REPO_ROOT}" && REIN_FAKE_HARNESS=1 nohup "${DAEMON_BIN}" \
      --data-dir "${DATA_DIR}" --bind "127.0.0.1:${PORT}" serve \
      >"${DATA_DIR}/daemon.log" 2>&1 &)
    local deadline=$((SECONDS + 30))
    while ((SECONDS < deadline)); do
      if daemon_healthy; then
        break
      fi
      sleep 1
    done
    daemon_healthy || {
      tail -n 40 "${DATA_DIR}/daemon.log" >&2 || true
      die "the daemon did not answer on 127.0.0.1:${PORT}"
    }
  fi

  TOKEN="$("${DAEMON_BIN}" --data-dir "${DATA_DIR}" token)"
  [[ -n "${TOKEN}" ]] || die "could not read the daemon access token"
}

urlencode() {
  python3 -c 'import sys, urllib.parse; print(urllib.parse.quote(sys.argv[1], safe=""))' "$1"
}

wire_reverse() {
  log "Wiring adb reverse tcp:${PORT} tcp:${PORT}"
  "${ADB}" reverse "tcp:${PORT}" "tcp:${PORT}" >/dev/null
  "${ADB}" reverse --list

  # WSL2's localhost forwarding normally makes the WSL listener visible to the
  # Windows adb server. Surface the check instead of failing later inside the
  # WebView, where the only signal is an offline banner.
  if command -v powershell.exe >/dev/null; then
    local status
    status="$(powershell.exe -NoProfile -Command \
      "& curl.exe -s -m 3 -o NUL -w '%{http_code}' http://127.0.0.1:${PORT}/healthz" \
      2>/dev/null | tr -d '\r' || true)"
    if [[ "${status}" != "200" ]]; then
      printf 'warning: Windows cannot reach 127.0.0.1:%s (%s). Check WSL localhostForwarding.\n' \
        "${PORT}" "${status:-no response}" >&2
    fi
  fi
}

launch_with_pairing() {
  local daemon_url="ws://127.0.0.1:${PORT}/ws"
  # The app acts on each launch link once, even after a restart (ADR-083), so
  # every run's link is made new with a `launch` value the app ignores.
  local deep_link="rein://connect?daemon=$(urlencode "${daemon_url}")&token=${TOKEN}&launch=$(date +%s)"
  log "Launching through ${daemon_url}"
  "${ADB}" shell "am force-stop ${PACKAGE}" >/dev/null 2>&1 || true
  if ! "${ADB}" shell "am start -W -a android.intent.action.VIEW -c android.intent.category.BROWSABLE -d '${deep_link}' ${PACKAGE}" 2>&1 | tee /tmp/rein-am-start.log | grep -q "Status: ok"; then
    printf 'warning: the rein:// deep link did not launch the app; falling back to the launcher\n' >&2
    "${ADB}" shell monkey -p "${PACKAGE}" -c android.intent.category.LAUNCHER 1 >/dev/null
  fi
}

screenshot() {
  ensure_device
  mkdir -p "${SCREENSHOT_DIR}"
  local name="${1:-mobile-$(date +%Y%m%d-%H%M%S).png}"
  [[ "${name}" == *.png ]] || name="${name}.png"
  local path="${SCREENSHOT_DIR}/${name}"
  # exec-out keeps the PNG bytes intact through the Windows adb.exe interop.
  if ! "${ADB}" exec-out screencap -p >"${path}" || [[ ! -s "${path}" ]]; then
    "${ADB}" shell screencap -p /sdcard/rein-screen.png
    "${ADB}" pull /sdcard/rein-screen.png "${path}" >/dev/null
  fi
  printf 'Screenshot: %s\n' "${path}"
}

dump_logs() {
  ensure_device
  mkdir -p "${SCREENSHOT_DIR}"
  local path="${SCREENSHOT_DIR}/logcat.txt"
  "${ADB}" logcat -d -v threadtime 2>/dev/null |
    grep -Ei 'rein|tauri|chromium|AndroidRuntime|RustStdoutStderr|SecretStore' |
    tail -n 600 >"${path}" || true
  printf 'Logcat: %s\n' "${path}"
  tail -n 60 "${path}" || true
}

command="${1:-run}"
case "${command}" in
  init)
    setup_env
    ensure_android_project
    ;;
  build)
    build_apk
    ;;
  build-release)
    build_release
    ;;
  test)
    run_unit_tests
    ;;
  install)
    setup_env
    install_apk
    ;;
  run)
    build_apk
    ensure_device
    ensure_daemon
    wire_reverse
    install_apk
    launch_with_pairing
    log "Waiting for the WebView to connect"
    sleep 8
    screenshot "mobile-emulator.png"
    dump_logs
    ;;
  screenshot)
    setup_env
    screenshot "${2:-mobile-$(date +%Y%m%d-%H%M%S).png}"
    ;;
  logs)
    dump_logs
    ;;
  daemon)
    setup_env
    ensure_daemon
    printf 'Token: %s\n' "${TOKEN}"
    ;;
  *)
    die "unknown command ${command}; expected init, build, build-release, test, install, run, screenshot, logs or daemon"
    ;;
esac
