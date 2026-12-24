#!/usr/bin/env bash
# Publishes an interface bundle with a key generated here, then checks it with
# the phone's own verifier (ADR-120): the signature over the manifest, the
# archive's size and SHA-256, and a safe unpack with index.html at the root.
# No key material is committed or kept.
#
# Needs bun (`bun install` done), node, jq, GNU tar and cargo. The verifier runs
# the ignored test `a_published_fixture_verifies` in the phone crate; set
# REIN_OTA_TEST_MANIFEST to run it from another Cargo.toml that includes the
# same `ota` modules.
#
# REIN_OTA_REAL_DIST=apps/ui/dist also publishes and verifies the interface
# the phone actually embeds (build it first with `bun run --cwd apps/ui build`),
# so its HTML check and the 50 MB cap run against the real thing in CI.

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
work="$(mktemp -d "${TMPDIR:-/tmp}/rein-ota-publish.XXXXXX")"
trap 'rm -rf "${work}"' EXIT

fail() {
  echo "test-ota-publish: $*" >&2
  exit 1
}

node "${REPO_ROOT}/packaging/scripts/ota-html-check.mjs" --self-test

bun run --cwd "${REPO_ROOT}/apps/desktop" tauri signer generate --ci -p "" -w "${work}/key" >/dev/null
[[ -s "${work}/key" && -s "${work}/key.pub" ]] || fail "no key was generated"

# A stand-in for apps/ui/dist: an external module script, as Vite writes.
mkdir -p "${work}/dist/assets"
printf '<!doctype html><html><head><script type="module" crossorigin src="/assets/index.js"></script></head><body><div id="root"></div></body></html>\n' \
  >"${work}/dist/index.html"
printf 'document.getElementById("root").textContent = "ok";\n' >"${work}/dist/assets/index.js"

export TAURI_SIGNING_PRIVATE_KEY
TAURI_SIGNING_PRIVATE_KEY="$(cat "${work}/key")"
export TAURI_SIGNING_PRIVATE_KEY_PASSWORD=""

bash "${REPO_ROOT}/packaging/scripts/ota-publish.sh" build \
  --dist "${work}/dist" --out "${work}/out" --notes "test"

# Reproducible: building again gives the same archive.
cp "${work}/out/bundle.tar.gz" "${work}/first.tar.gz"
bash "${REPO_ROOT}/packaging/scripts/ota-publish.sh" build --dist "${work}/dist" --out "${work}/out" >/dev/null
cmp -s "${work}/first.tar.gz" "${work}/out/bundle.tar.gz" || fail "the archive is not reproducible"

fingerprint="$(node "${REPO_ROOT}/scripts/ota-fingerprint.mjs")"
node -e '
  const m = require(process.argv[1]);
  const fp = process.argv[2];
  if (m.schema !== 1 || m.fingerprint !== fp || !/^\d+-[0-9a-f]{12}$/.test(m.id)) {
    console.error("unexpected manifest", m);
    process.exit(1);
  }
  if (!m.id.startsWith(`${m.createdAt}-`)) process.exit(1);
' "${work}/out/manifest.json" "${fingerprint}" || fail "the manifest is wrong"

# The phone's own verifier: signature, size, SHA-256 and a safe unpack.
phone_verify() {
  REIN_OTA_FIXTURE_DIR="$1" REIN_OTA_FIXTURE_PUBKEY="${work}/key.pub" \
    cargo test --manifest-path "${REIN_OTA_TEST_MANIFEST:-${REPO_ROOT}/apps/mobile/src-tauri/Cargo.toml}" \
    --lib -- --ignored --exact ota::runtime::tests::a_published_fixture_verifies
}
phone_verify "${work}/out"
bash "${REPO_ROOT}/packaging/scripts/test-ota-upload.sh" "${work}"

# The node verifier the publish uses agrees with the phone's: it accepts the
# pair, and refuses another key and a changed byte.
node "${REPO_ROOT}/packaging/scripts/ota-verify.mjs" \
  "${work}/out/manifest.json" "${work}/out/manifest.json.sig" "$(cat "${work}/key.pub")" \
  || fail "the publish verifier refused a good signature"
bun run --cwd "${REPO_ROOT}/apps/desktop" tauri signer generate --ci -p "" -w "${work}/other" >/dev/null
if node "${REPO_ROOT}/packaging/scripts/ota-verify.mjs" \
  "${work}/out/manifest.json" "${work}/out/manifest.json.sig" "$(cat "${work}/other.pub")" 2>/dev/null; then
  fail "the publish verifier accepted another key"
fi
sed 's/"schema": 1/"schema": 1 /' "${work}/out/manifest.json" >"${work}/tampered.json"
if node "${REPO_ROOT}/packaging/scripts/ota-verify.mjs" \
  "${work}/tampered.json" "${work}/out/manifest.json.sig" "$(cat "${work}/key.pub")" 2>/dev/null; then
  fail "the publish verifier accepted a changed manifest"
fi

# A signing key that is not the phones' key pair is refused before upload.
if REIN_UPDATER_PUBKEY="$(cat "${work}/other.pub")" bash "${REPO_ROOT}/packaging/scripts/ota-publish.sh" build \
  --dist "${work}/dist" --out "${work}/mismatch" 2>/dev/null; then
  fail "a key that does not match REIN_UPDATER_PUBKEY was published"
fi
REIN_UPDATER_PUBKEY="$(cat "${work}/key.pub")" bash "${REPO_ROOT}/packaging/scripts/ota-publish.sh" build \
  --dist "${work}/dist" --out "${work}/matched" >/dev/null \
  || fail "the matching REIN_UPDATER_PUBKEY was refused"

# HTML a phone would refuse is never published.
printf '<html><script>alert(1)</script></html>\n' >"${work}/dist/index.html"
if bash "${REPO_ROOT}/packaging/scripts/ota-publish.sh" build --dist "${work}/dist" --out "${work}/bad" 2>/dev/null; then
  fail "a bundle with an inline script was published"
fi

if [[ -n "${REIN_OTA_REAL_DIST:-}" ]]; then
  [[ -f "${REIN_OTA_REAL_DIST}/index.html" ]] || fail "${REIN_OTA_REAL_DIST} has no index.html"
  REIN_UPDATER_PUBKEY="$(cat "${work}/key.pub")" bash "${REPO_ROOT}/packaging/scripts/ota-publish.sh" build \
    --dist "${REIN_OTA_REAL_DIST}" --out "${work}/real"
  phone_verify "${work}/real"
  echo "test-ota-publish: the real interface publishes and verifies ($(wc -c <"${work}/real/bundle.tar.gz" | tr -d ' ') bytes)"
fi

echo "test-ota-publish: ok"
