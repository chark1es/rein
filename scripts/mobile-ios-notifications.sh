#!/usr/bin/env bash
# Add rein's Notification Service Extension, privacy manifest and (with
# REIN_IOS_WIDGETS=1) its widget extension to the generated iOS project.
#
# `tauri ios init` writes apps/mobile/src-tauri/gen/apple from Tauri's own
# XcodeGen template, and the tree is git-ignored and recreated by every init.
# This script runs after init: it writes an XcodeGen spec for the extension
# target next to the generated project.yml, includes it from there, and runs
# XcodeGen again. XcodeGen merges an included spec into the main one and
# appends arrays, so the app target gains the extension as a dependency (and
# embeds it) without this script editing Tauri's template.
#
# The extension words each alert in the phone's language (ADR-055). Its code
# and words live in apps/mobile/native/ios-notifications.
#
# The widget extension (ADR-118) draws the home-screen widget and the Live
# Activity from apps/mobile/native/ios-widgets. It needs an App Group shared
# with the app, so it is only added when REIN_IOS_WIDGETS=1: a signed build
# then needs the owner's App Group and a profile for the extension's App ID
# (docs/mobile-notifications.md). Without it the app builds as before and
# reports the widget and Live Activity as unavailable.
#
# Usage:
#   bun run --cwd apps/mobile tauri ios init --ci
#   scripts/mobile-ios-notifications.sh
#
# Run it again after every `tauri ios init`; running it twice is harmless.
#
# Environment:
#   APPLE_DEVELOPMENT_TEAM  team id for the extension's automatic signing; the
#                           same variable Tauri reads for the app target.
#                           Defaults to the team in the generated project, if
#                           any. Simulator builds need none.
#   REIN_IOS_WIDGETS        `1` adds the ReinWidgets extension and the App
#                           Group `group.<bundle id>` to the app and to it.
#                           Default off.
#   REIN_IOS_SIGNING_STYLE  `Manual` makes the release configuration of the app
#                           and the extension use manual signing, so the App
#                           Store export takes the profiles named in
#                           ExportOptions.plist (the release workflow does
#                           this). Default `Automatic`.
#
# Signing material (the App ID, provisioning profiles, the APNs key) is never
# read or written here; see docs/mobile-notifications.md.

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
GEN_DIR="${REPO_ROOT}/apps/mobile/src-tauri/gen/apple"
SPEC="${GEN_DIR}/project.yml"
FRAGMENT="rein-notifications.yml"
TARGET="ReinNotifications"
# From gen/apple to apps/mobile/native/ios-notifications; XcodeGen resolves
# an included spec's paths against the directory it lives in.
SOURCES="../../../native/ios-notifications"
# The app's privacy manifest (App Store uploads are refused without one).
PRIVACY_MANIFEST="../../../native/ios-privacy/PrivacyInfo.xcprivacy"
WIDGETS_TARGET="ReinWidgets"
WIDGETS_SOURCES="../../../native/ios-widgets"

die() {
  printf 'error: %s\n' "$*" >&2
  exit 1
}

# The value of the first `key: value` line in the spec, without quotes.
spec_value() {
  local line
  line="$(grep -m 1 -E "^[[:space:]]+$1:[[:space:]]*[^[:space:]]" "${SPEC}" || true)"
  line="${line#*:}"
  line="${line#"${line%%[![:space:]]*}"}"
  line="${line%"${line##*[![:space:]]}"}"
  line="${line#\"}"
  line="${line%\"}"
  printf '%s' "${line}"
}

[[ -f "${SPEC}" ]] ||
  die "${SPEC} does not exist; run 'bun run --cwd apps/mobile tauri ios init' first"
[[ -d "${REPO_ROOT}/apps/mobile/native/ios-notifications/NotificationService" ]] ||
  die "apps/mobile/native/ios-notifications is missing"

# Tauri names the app target `<app name>_iOS`, two spaces in under `targets:`.
app_targets="$(grep -E '^  [^[:space:]#][^:]*_iOS:[[:space:]]*$' "${SPEC}" || true)"
[[ -n "${app_targets}" ]] || die "no <name>_iOS app target in ${SPEC}"
[[ "$(printf '%s\n' "${app_targets}" | wc -l | tr -d ' ')" == "1" ]] ||
  die "more than one <name>_iOS target in ${SPEC}"
app_target="$(printf '%s' "${app_targets}" | sed -E 's/^  ([^:]+):.*$/\1/')"

# The app's own bundle id, version and build number, as Tauri wrote them. The
# extension's must match: its id is a child of the app's, and App Store
# Connect warns when an extension's version differs from its app's.
# `tauri ios build --build-number` later updates every target's build number
# together (agvtool new-version -all).
bundle_id="$(spec_value PRODUCT_BUNDLE_IDENTIFIER)"
short_version="$(spec_value CFBundleShortVersionString)"
version="$(spec_value CFBundleVersion)"
[[ -n "${bundle_id}" ]] || die "no PRODUCT_BUNDLE_IDENTIFIER in ${SPEC}"
[[ -n "${short_version}" && -n "${version}" ]] ||
  die "no CFBundleShortVersionString / CFBundleVersion in ${SPEC}"
team="${APPLE_DEVELOPMENT_TEAM:-$(spec_value DEVELOPMENT_TEAM)}"
team_setting=""
if [[ -n "${team}" ]]; then
  team_setting="        DEVELOPMENT_TEAM: \"${team}\""
fi
widgets="${REIN_IOS_WIDGETS:-0}"
case "${widgets}" in
  0 | 1) ;;
  *) die "REIN_IOS_WIDGETS must be 0 or 1, not ${widgets}" ;;
esac
if [[ "${widgets}" == "1" ]]; then
  [[ -d "${REPO_ROOT}/apps/mobile/native/ios-widgets/Widgets" ]] ||
    die "apps/mobile/native/ios-widgets is missing"
  command -v python3 >/dev/null || die "python3 is needed to add the App Group"
fi
app_group="group.${bundle_id}"
signing_style="${REIN_IOS_SIGNING_STYLE:-Automatic}"
case "${signing_style}" in
  Automatic | Manual) ;;
  *) die "REIN_IOS_SIGNING_STYLE must be Automatic or Manual, not ${signing_style}" ;;
esac

# Writes the fragment. $1 is the app's entitlements file to name in its build
# settings, or empty to leave Tauri's choice alone.
write_fragment() {
  local app_entitlements="$1"
  local widgets_dependency="" app_settings_base="" widgets_target=""
  if [[ "${widgets}" == "1" ]]; then
    widgets_dependency="      - target: ${WIDGETS_TARGET}"
    if [[ -n "${app_entitlements}" ]]; then
      app_settings_base="      base:
        CODE_SIGN_ENTITLEMENTS: ${app_entitlements}"
    fi
    widgets_target="  ${WIDGETS_TARGET}:
    type: app-extension
    platform: iOS
    deploymentTarget: \"16.2\"
    sources:
      - path: ${WIDGETS_SOURCES}/Sources/ReinGlance
      - path: ${WIDGETS_SOURCES}/Widgets
    info:
      path: ${WIDGETS_TARGET}/Info.plist
      properties:
        CFBundleDisplayName: rein
        CFBundleShortVersionString: \"${short_version}\"
        CFBundleVersion: \"${version}\"
        NSExtension:
          NSExtensionPointIdentifier: com.apple.widgetkit-extension
    entitlements:
      path: ${WIDGETS_TARGET}/${WIDGETS_TARGET}.entitlements
      properties:
        com.apple.security.application-groups:
          - ${app_group}
    settings:
      base:
        PRODUCT_BUNDLE_IDENTIFIER: ${bundle_id}.widgets
        PRODUCT_NAME: ${WIDGETS_TARGET}
        SWIFT_VERSION: \"5.0\"
        TARGETED_DEVICE_FAMILY: \"1,2\"
        ENABLE_BITCODE: false
        SKIP_INSTALL: true
        CODE_SIGN_STYLE: Automatic
${team_setting}
      configs:
        release:
          CODE_SIGN_STYLE: ${signing_style}"
  fi
  cat >"${GEN_DIR}/${FRAGMENT}" <<YAML
# Written by scripts/mobile-ios-notifications.sh; do not edit. Included from
# project.yml, so XcodeGen merges it into Tauri's spec (ADR-055).
targets:
  ${app_target}:
    dependencies:
      - target: ${TARGET}
${widgets_dependency}
    sources:
      - path: ../../../native/ios-launch/Launch.xcassets
        buildPhase: resources
      - path: ${PRIVACY_MANIFEST}
        buildPhase: resources
    settings:
${app_settings_base}
      configs:
        release:
          CODE_SIGN_STYLE: ${signing_style}
${widgets_target}
  ${TARGET}:
    type: app-extension
    platform: iOS
    sources:
      - path: ${SOURCES}/Sources/ReinAlertWords
      - path: ${SOURCES}/NotificationService
    info:
      path: ${TARGET}/Info.plist
      properties:
        CFBundleDisplayName: rein
        CFBundleShortVersionString: "${short_version}"
        CFBundleVersion: "${version}"
        NSExtension:
          NSExtensionPointIdentifier: com.apple.usernotifications.service
          NSExtensionPrincipalClass: \$(PRODUCT_MODULE_NAME).NotificationService
    settings:
      base:
        PRODUCT_BUNDLE_IDENTIFIER: ${bundle_id}.notifications
        PRODUCT_NAME: ${TARGET}
        SWIFT_VERSION: "5.0"
        TARGETED_DEVICE_FAMILY: "1,2"
        ENABLE_BITCODE: false
        SKIP_INSTALL: true
        CODE_SIGN_STYLE: Automatic
${team_setting}
      configs:
        release:
          CODE_SIGN_STYLE: ${signing_style}
YAML
}

write_fragment ""

if grep -qE '^include:' "${SPEC}"; then
  grep -qF "${FRAGMENT}" "${SPEC}" ||
    die "${SPEC} already has an include: list; add ${FRAGMENT} to it by hand"
else
  {
    printf 'include:\n  - %s\n' "${FRAGMENT}"
    cat "${SPEC}"
  } >"${SPEC}.rein"
  mv "${SPEC}.rein" "${SPEC}"
fi

command -v xcodegen >/dev/null ||
  die "xcodegen is not on PATH ('tauri ios init' installs it with Homebrew)"
(cd "${GEN_DIR}" && xcodegen generate --spec project.yml)

# Fail here, not at install time, if the merge did not embed the extension.
pbxproj="$(find "${GEN_DIR}" -maxdepth 2 -path '*.xcodeproj/project.pbxproj' | head -n 1)"
[[ -n "${pbxproj}" ]] || die "XcodeGen wrote no project.pbxproj"

# Adds the App Group to the app's own entitlements, keeping what is already
# there (the file is Tauri's). Exits 3 when the app target names no
# entitlements file at all.
add_app_group() {
  python3 - "${GEN_DIR}" "${pbxproj}" "${app_group}" "${WIDGETS_TARGET}" <<'PY'
import pathlib, plistlib, re, sys
gen, pbxproj, group, widgets = pathlib.Path(sys.argv[1]), sys.argv[2], sys.argv[3], sys.argv[4]
text = open(pbxproj, encoding="utf-8").read()
paths = {
    match.strip('"')
    for match in re.findall(r"CODE_SIGN_ENTITLEMENTS = ([^;]+);", text)
    if widgets not in match
}
if not paths:
    sys.exit(3)
for relative in sorted(paths):
    path = gen / relative
    data = plistlib.loads(path.read_bytes()) if path.exists() and path.stat().st_size else {}
    groups = data.setdefault("com.apple.security.application-groups", [])
    if group not in groups:
        groups.append(group)
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(plistlib.dumps(data))
    print(f"App Group {group} in {relative}")
PY
}

if [[ "${widgets}" == "1" ]]; then
  status=0
  add_app_group || status=$?
  if [[ "${status}" == "3" ]]; then
    # Tauri named no entitlements file: give the app one and generate again.
    write_fragment "${app_target}/${app_target}.entitlements"
    (cd "${GEN_DIR}" && xcodegen generate --spec project.yml)
    add_app_group || die "could not add the App Group to ${app_target}'s entitlements"
  elif [[ "${status}" != "0" ]]; then
    die "could not add the App Group to ${app_target}'s entitlements"
  fi
  grep -q "${WIDGETS_TARGET}.appex in " "${pbxproj}" ||
    die "${app_target} does not embed ${WIDGETS_TARGET}.appex; check ${GEN_DIR}/${FRAGMENT}"
  grep -q 'com.apple.widgetkit-extension' "${GEN_DIR}/${WIDGETS_TARGET}/Info.plist" ||
    die "${WIDGETS_TARGET}/Info.plist does not declare a widget extension"
fi
grep -q "${TARGET}.appex in " "${pbxproj}" ||
  die "${app_target} does not embed ${TARGET}.appex; check ${GEN_DIR}/${FRAGMENT}"
grep -q "PrivacyInfo.xcprivacy in Resources" "${pbxproj}" ||
  die "${app_target} does not bundle PrivacyInfo.xcprivacy; check ${GEN_DIR}/${FRAGMENT}"
grep -q 'com.apple.usernotifications.service' "${GEN_DIR}/${TARGET}/Info.plist" ||
  die "${TARGET}/Info.plist does not declare a notification service"
if [[ "${signing_style}" == "Manual" ]]; then
  [[ "$(grep -c 'CODE_SIGN_STYLE = Manual;' "${pbxproj}")" -ge $((2 + widgets)) ]] ||
    die "the release configurations did not switch to manual signing; check ${GEN_DIR}/${FRAGMENT}"
fi

printf 'Added %s (%s.notifications) to %s\n' "${TARGET}" "${bundle_id}" "${app_target}"
if [[ "${widgets}" == "1" ]]; then
  printf 'Added %s (%s.widgets) and the App Group %s to %s\n' \
    "${WIDGETS_TARGET}" "${bundle_id}" "${app_group}" "${app_target}"
fi
