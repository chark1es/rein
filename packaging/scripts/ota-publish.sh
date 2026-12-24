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
#       Never goes backwards: if the release already holds a newer bundle (in
#       the phone's order: createdAt, then id) it uploads nothing and exits 0.
#       The release notes name the newest bundle ever started, written before
#       any file is replaced, so the order survives an upload that broke off;
#       an older bundle then fails, and the same or a newer one repairs it.
#       Callers must not run two uploads for one fingerprint at once.
#
# Runs on Linux (the CI runners): `build` needs GNU tar (--sort, --mtime) and
# sha256sum for a reproducible archive. On macOS, run it in a Linux container.
#
# Environment:
#   REIN_TAURI_SIGNER   command that runs the Tauri CLI
#                       (default: bun run --cwd apps/desktop tauri)
#   REIN_UPDATER_PUBKEY the public key phones are built with. When set, the
#                       signed manifest is verified against it after signing
#                       and again before upload, so a private key that does
#                       not match fails here instead of on every phone.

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

# Refuses HTML the phone would refuse: an inline <script> needs a CSP hash a
# downloaded bundle does not get. Same rule as the phone
# (apps/mobile/src-tauri/src/ota/archive.rs `inline_script`).
check_html() {
  node "${REPO_ROOT}/packaging/scripts/ota-html-check.mjs" "$1"
}

# The manifest must verify against the key the phones carry.
check_key() {
  local dir="$1"
  if [[ -z "${REIN_UPDATER_PUBKEY:-}" ]]; then
    echo "ota-publish: REIN_UPDATER_PUBKEY is unset; not checking the key pair" >&2
    return 0
  fi
  node "${REPO_ROOT}/packaging/scripts/ota-verify.mjs" \
    "${dir}/manifest.json" "${dir}/manifest.json.sig" "${REIN_UPDATER_PUBKEY}" \
    || die "the signature does not verify against REIN_UPDATER_PUBKEY: TAURI_SIGNING_PRIVATE_KEY is not its pair, and phones would refuse this update"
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
  # Match MAX_MANIFEST_BYTES in the phone, including JSON escaping of notes.
  (( $(wc -c <"${out}/manifest.json") <= 16384 )) || die "manifest exceeds 16 KiB; shorten the notes"
  sign "${out}/manifest.json"
  check_key "${out}"
  echo "ota-publish: ${REIN_OTA_EMBEDDED_ID} for ${REIN_OTA_TAG} (${size} bytes)"
}

# Prints what to do with our bundle given what release `tag` holds, described
# by ${live}/release.json: `publish`, `superseded ID` (a newer signed manifest
# is live) or `unfinished ID` (a newer upload started, but is not usable).
compare_live() {
  local tag="$1" live="$2" names name verified=false
  # A broken upload can leave an asset that is listed but not "uploaded".
  names="$(node -p 'require(process.argv[1]).assets
    .filter((a) => a.state === "uploaded" && /^manifest\.json(\.sig)?$/.test(a.name))
    .map((a) => a.name).join("\n")' "${live}/release.json")" \
    || die "could not read the assets of ${tag}"
  for name in ${names}; do
    if ! gh release download "${tag}" --pattern "${name}" --dir "${live}" >&2 || [[ ! -s "${live}/${name}" ]]; then
      die "could not download ${name} from ${tag}; nothing was changed"
    fi
  done
  if [[ -f "${live}/manifest.json" && -f "${live}/manifest.json.sig" ]]; then
    if [[ -z "${REIN_UPDATER_PUBKEY:-}" ]] || node "${REPO_ROOT}/packaging/scripts/ota-verify.mjs" \
      "${live}/manifest.json" "${live}/manifest.json.sig" "${REIN_UPDATER_PUBKEY}"; then
      verified=true
    else
      echo "ota-publish: the live manifest of ${tag} does not verify" >&2
    fi
  fi
  # Same order as `BundleRef` in apps/mobile/src-tauri/src/ota/manifest.rs.
  node -e '
    const { existsSync, readFileSync } = require("node:fs");
    const [oursPath, live, verified] = process.argv.slice(1);
    const json = (path) => JSON.parse(readFileSync(path, "utf8"));
    const parse = (id) => {
      const match = /^(\d+)-[\w.-]+$/.exec(id);
      if (!match) throw new Error(`bad bundle id ${id}`);
      return { id, createdAt: BigInt(match[1]) };
    };
    const bundle = (path) => {
      const manifest = json(path);
      const ref = parse(manifest.id);
      if (ref.createdAt !== BigInt(manifest.createdAt)) throw new Error(`${ref.id} is not from ${manifest.createdAt}`);
      return { ...manifest, ...ref };
    };
    const newer = (a, b) => (a.createdAt === b.createdAt ? a.id > b.id : a.createdAt > b.createdAt);

    const ours = bundle(oursPath);
    const release = json(`${live}/release.json`);
    const started = /^Newest bundle: (\S+)\s*$/m.exec(release.body)?.[1];
    let answer = started && newer(parse(started), ours) ? `unfinished ${started}` : "publish";
    if (existsSync(`${live}/manifest.json`)) {
      const current = bundle(`${live}/manifest.json`);
      if (current.fingerprint !== ours.fingerprint) throw new Error("the live manifest is for another fingerprint");
      const broken = started && newer(parse(started), current);
      const archive = release.assets.find((a) => a.name === "bundle.tar.gz" && a.state === "uploaded");
      const usable = verified === "true" && archive && archive.size === current.archiveSize
        && (!archive.digest || archive.digest === "sha256:" + current.archiveSha256);
      if (!broken && newer(current, ours)) {
        answer = `${usable ? "superseded" : "unfinished"} ${current.id}`;
      } else if (!broken && usable && current.id === ours.id
        && readFileSync(oursPath).equals(readFileSync(`${live}/manifest.json`))) {
        answer = "identical";
      }
    }
    console.log(answer);
  ' "${out}/manifest.json" "${live}" "${verified}" \
    || die "could not compare this bundle with the one in ${tag}; nothing was changed"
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
  check_key "${out}"
  local id release_notes live decision
  id="$(node -p 'require(process.argv[1]).id' "${out}/manifest.json")"
  release_notes="Over-the-air interface bundle for phone builds with runtime fingerprint ${REIN_OTA_RUNTIME}. Not an app release; see docs/mobile-ota.md.

Newest bundle: ${id}"
  live="$(mktemp -d)"
  # shellcheck disable=SC2064
  trap "rm -rf '${live}'" EXIT
  if gh release view "${tag}" --json assets,body >"${live}/release.json" 2>"${live}/error"; then
    decision="$(compare_live "${tag}" "${live}")"
    case "${decision}" in
      publish) ;;
      identical)
        echo "ota-publish: ${tag} already has ${id}; nothing uploaded"
        return 0
        ;;
      superseded\ *)
        echo "ota-publish: ${tag} already has ${decision#* }, which is newer than ${id}; nothing uploaded"
        return 0
        ;;
      unfinished\ *)
        die "a newer upload to ${tag} (${decision#* }) did not finish; re-run that publish, or publish a newer commit, instead of ${id}"
        ;;
      *) die "unexpected answer comparing ${id} with ${tag}: ${decision}" ;;
    esac
    # Before any file is replaced: see "Never goes backwards" above.
    gh release edit "${tag}" --notes "${release_notes}" >/dev/null
  elif [[ "$(<"${live}/error")" == "release not found" ]]; then
    gh release create "${tag}" \
      --prerelease \
      --latest=false \
      --target "${REIN_OTA_COMMIT}" \
      --title "Phone interface update (${tag})" \
      --notes "${release_notes}"
  else
    die "could not read ${tag}; nothing was changed: $(<"${live}/error")"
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
