#!/usr/bin/env bash
# Builds, signs and publishes an over-the-air interface bundle for the phone
# app (ADR-120, docs/mobile-ota.md). Shared by release.yml and ota.yml.
#
#   ota-publish.sh build --dist apps/ui/dist --out DIR [--notes TEXT] [--ui-version V]
#       Packs DIR/bundle.tar.gz from the built interface, writes
#       DIR/manifest.json for this checkout's runtime fingerprint
#       (scripts/ota-fingerprint.mjs) and signs it into DIR/manifest.json.sig
#       with the updater key (TAURI_SIGNING_PRIVATE_KEY, plus
#       TAURI_SIGNING_PRIVATE_KEY_PASSWORD if it has one).
#
#   ota-publish.sh upload --out DIR
#       Uploads the three files to the rolling `ota-<fingerprint>` GitHub
#       pre-release (created on first use), replacing what is there. The
#       release is never a draft and never `latest`, so the desktop updater
#       and `reind update` (which follow the latest release) never see it.
#       Needs GH_TOKEN with contents: write.
#
# Environment:
#   REIN_TAURI_SIGNER   command that runs the Tauri CLI
#                       (default: bun run --cwd apps/desktop tauri)

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
MAX_ARCHIVE_BYTES=$((50 * 1024 * 1024))

die() {
  echo "ota-publish: $*" >&2
  exit 1
}

command="${1:-}"
[[ -n "${command}" ]] || die "usage: ota-publish.sh build|upload [options]"
shift

dist=""
out=""
notes=""
ui_version=""
while [[ $# -gt 0 ]]; do
  case "$1" in
    --dist) dist="$2"; shift 2 ;;
    --out) out="$2"; shift 2 ;;
    --notes) notes="$2"; shift 2 ;;
    --ui-version) ui_version="$2"; shift 2 ;;
    *) die "unknown option $1" ;;
  esac
done
[[ -n "${out}" ]] || die "--out is required"

# REIN_OTA_RUNTIME, REIN_OTA_TAG, REIN_OTA_COMMIT, REIN_OTA_CREATED_AT and
# REIN_OTA_EMBEDDED_ID for the checked-out commit.
read_env() {
  local line
  while IFS= read -r line; do
    [[ -n "${line}" ]] && export "${line?}"
  done < <(node "${REPO_ROOT}/scripts/ota-fingerprint.mjs" --env)
}

# Refuses HTML the phone would refuse: inline scripts and <style> elements
# need CSP hashes or nonces a downloaded bundle does not get
# (apps/mobile/src-tauri/src/ota/archive.rs `needs_csp_hashes`).
check_html() {
  node - "$1" <<'JS'
const { readdirSync, readFileSync, statSync } = require("node:fs");
const { join } = require("node:path");
const bad = [];
const walk = (dir) => {
  for (const name of readdirSync(dir)) {
    const path = join(dir, name);
    if (statSync(path).isDirectory()) walk(path);
    else if (name.endsWith(".html")) {
      const html = readFileSync(path, "utf8").toLowerCase();
      for (const match of html.matchAll(/<script(?=[\s>\/])([^>]*)>([\s\S]*?)<\/script/g)) {
        if (!match[1].includes("src=") || match[2].trim() !== "") bad.push(`${path}: inline <script>`);
      }
      if (/<style(?=[\s>])/.test(html)) bad.push(`${path}: <style> element`);
    }
  }
};
walk(process.argv[2]);
if (bad.length > 0) {
  console.error(bad.join("\n"));
  process.exit(1);
}
JS
}

sign() {
  local file="$1"
  local signer="${REIN_TAURI_SIGNER:-bun run --cwd ${REPO_ROOT}/apps/desktop tauri}"
  [[ -n "${TAURI_SIGNING_PRIVATE_KEY:-}" ]] || die "TAURI_SIGNING_PRIVATE_KEY is not set"
  rm -f "${file}.sig"
  if [[ "${TAURI_SIGNING_PRIVATE_KEY}" == *"untrusted comment"* ]]; then
    # A minisign key file's text: hand it over as a file, as release.yml does.
    local key
    key="$(mktemp)"
    chmod 600 "${key}"
    printf '%s\n' "${TAURI_SIGNING_PRIVATE_KEY}" >"${key}"
    # shellcheck disable=SC2086
    env -u TAURI_SIGNING_PRIVATE_KEY ${signer} signer sign -f "${key}" "${file}" >/dev/null
    rm -f "${key}"
  else
    # shellcheck disable=SC2086
    ${signer} signer sign "${file}" >/dev/null
  fi
  [[ -s "${file}.sig" ]] || die "signing ${file} produced no signature"
}

build() {
  [[ -n "${dist}" ]] || die "--dist is required"
  [[ -f "${dist}/index.html" ]] || die "${dist} has no index.html; build apps/ui first"
  check_html "${dist}" || die "the interface has inline code a phone would refuse"
  read_env
  if [[ -z "${ui_version}" ]]; then
    ui_version="$(node -p 'require(process.argv[1]).version' "${REPO_ROOT}/apps/mobile/package.json")"
  fi

  mkdir -p "${out}"
  rm -f "${out}/bundle.tar.gz" "${out}/manifest.json" "${out}/manifest.json.sig"
  # Reproducible: sorted names, no timestamps, owners or gzip name/time.
  tar --sort=name --mtime='@0' --owner=0 --group=0 --numeric-owner --format=gnu \
    -C "${dist}" -cf - . | gzip -n -9 >"${out}/bundle.tar.gz"
  local size sha
  size="$(wc -c <"${out}/bundle.tar.gz" | tr -d ' ')"
  (( size <= MAX_ARCHIVE_BYTES )) || die "bundle.tar.gz is ${size} bytes, over the 50 MB cap"
  sha="$(sha256sum "${out}/bundle.tar.gz" | cut -d' ' -f1)"

  REIN_OTA_SIZE="${size}" REIN_OTA_SHA="${sha}" REIN_OTA_UI_VERSION="${ui_version}" \
    REIN_OTA_NOTES="${notes}" node -e '
      const env = process.env;
      const manifest = {
        schema: 1,
        id: env.REIN_OTA_EMBEDDED_ID,
        createdAt: Number(env.REIN_OTA_CREATED_AT),
        fingerprint: env.REIN_OTA_RUNTIME,
        uiVersion: env.REIN_OTA_UI_VERSION,
        archiveSha256: env.REIN_OTA_SHA,
        archiveSize: Number(env.REIN_OTA_SIZE),
        commit: env.REIN_OTA_COMMIT,
      };
      if (env.REIN_OTA_NOTES) manifest.notes = env.REIN_OTA_NOTES;
      process.stdout.write(`${JSON.stringify(manifest, null, 2)}\n`);
    ' >"${out}/manifest.json"
  sign "${out}/manifest.json"
  echo "ota-publish: ${REIN_OTA_EMBEDDED_ID} for ${REIN_OTA_TAG} (${size} bytes)"
}

upload() {
  for file in bundle.tar.gz manifest.json manifest.json.sig; do
    [[ -s "${out}/${file}" ]] || die "${out}/${file} is missing; run build first"
  done
  read_env
  local tag="${REIN_OTA_TAG}"
  local fingerprint
  fingerprint="$(node -p 'require(process.argv[1]).fingerprint' "${out}/manifest.json")"
  [[ "${fingerprint}" == "${REIN_OTA_RUNTIME}" ]] \
    || die "${out}/manifest.json is for another fingerprint than this checkout"
  if ! gh release view "${tag}" >/dev/null 2>&1; then
    gh release create "${tag}" \
      --prerelease \
      --latest=false \
      --target "${REIN_OTA_COMMIT}" \
      --title "Phone interface update (${tag})" \
      --notes "Over-the-air interface bundle for phone builds with runtime fingerprint ${REIN_OTA_RUNTIME}. Not an app release; see docs/mobile-ota.md."
  fi
  # The archive first: a phone that reads the new manifest finds its archive.
  gh release upload "${tag}" "${out}/bundle.tar.gz" --clobber
  gh release upload "${tag}" "${out}/manifest.json.sig" "${out}/manifest.json" --clobber
  gh release edit "${tag}" --draft=false --prerelease --latest=false >/dev/null
  # Never latest, never a draft: checked, not assumed.
  local flags
  flags="$(gh release view "${tag}" --json isDraft,isPrerelease --jq '"\(.isDraft) \(.isPrerelease)"')"
  [[ "${flags}" == "false true" ]] || die "${tag} is not a published pre-release (${flags})"
  echo "ota-publish: uploaded to ${tag}"
}

case "${command}" in
  build) build ;;
  upload) upload ;;
  *) die "unknown command ${command}; expected build or upload" ;;
esac
