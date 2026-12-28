#!/usr/bin/env bash
#
# Checks that every file that carries rein's version carries this one.
#
#   packaging/scripts/check-version.sh 2.10.0
#
# The release workflow runs it for a tag, before anything is built or uploaded.
set -euo pipefail

want="${1:?usage: check-version.sh <version>}"
cd "$(dirname "${BASH_SOURCE[0]}")/../.."
wrong=0

check() {
  if [[ "$2" != "${want}" ]]; then
    echo "$1 says ${2:-nothing}, not ${want}" >&2
    wrong=1
  fi
}

toml() { sed -n 's/^version = "\(.*\)"/\1/p' "$1" | head -n 1; }
json() { sed -n 's/^  "version": "\(.*\)",*$/\1/p' "$1" | head -n 1; }

for file in Cargo.toml apps/desktop/src-tauri/Cargo.toml apps/mobile/src-tauri/Cargo.toml; do
  check "${file}" "$(toml "${file}")"
done
for file in package.json apps/ui/package.json apps/desktop/src-tauri/tauri.conf.json \
  apps/mobile/src-tauri/tauri.conf.json; do
  check "${file}" "$(json "${file}")"
done
check packaging/helm/rein-connect/Chart.yaml \
  "$(sed -n 's/^version: *"*\([^"]*\)"*$/\1/p' packaging/helm/rein-connect/Chart.yaml | head -n 1)"
check "apps/ui/src/lib/client/client.ts (APP_VERSION)" \
  "$(sed -n 's/^.*APP_VERSION = "\(.*\)";$/\1/p' apps/ui/src/lib/client/client.ts | head -n 1)"

if [[ "${wrong}" -ne 0 ]]; then
  echo "Bump them all (docs/release.md, section 2), merge, and move the tag." >&2
  exit 1
fi
echo "Every version is ${want}."
