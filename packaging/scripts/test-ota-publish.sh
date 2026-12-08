#!/usr/bin/env bash
# Publishes an interface bundle with a key generated here, then checks it with
# the phone's own verifier (ADR-120): the signature over the manifest, the
# archive's size and SHA-256, and a safe unpack with index.html at the root.
# No key material is committed or kept.
#
# Needs bun (`bun install` done), node, GNU tar and cargo. The verifier runs
# the ignored test `a_published_fixture_verifies` in the phone crate; set
# REIN_OTA_TEST_MANIFEST to run it from another Cargo.toml that includes the
# same `ota` modules.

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

REIN_OTA_FIXTURE_DIR="${work}/out" REIN_OTA_FIXTURE_PUBKEY="${work}/key.pub" \
  cargo test --manifest-path "${REIN_OTA_TEST_MANIFEST:-${REPO_ROOT}/apps/mobile/src-tauri/Cargo.toml}" \
  --lib -- --ignored --exact ota::runtime::tests::a_published_fixture_verifies

# HTML a phone would refuse is never published.
printf '<html><script>alert(1)</script></html>\n' >"${work}/dist/index.html"
if bash "${REPO_ROOT}/packaging/scripts/ota-publish.sh" build --dist "${work}/dist" --out "${work}/bad" 2>/dev/null; then
  fail "a bundle with an inline script was published"
fi

echo "test-ota-publish: ok"
