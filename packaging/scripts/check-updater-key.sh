#!/usr/bin/env bash
# Check which of a release job's two daemon builds carries the updater key.
#
#   REIN_UPDATER_PUBKEY=... packaging/scripts/check-updater-key.sh <sidecar> <standalone>
#
# Both come from one target directory, so a stale binary would be easy to ship
# unnoticed: a sidecar with the key would update itself outside the app, and a
# standalone daemon without it could never update. With no key (a dry run, or a
# release without updater secrets) there is nothing to tell apart.
set -euo pipefail

SIDECAR="${1:?usage: check-updater-key.sh <sidecar> <standalone>}"
STANDALONE="${2:?usage: check-updater-key.sh <sidecar> <standalone>}"
[[ -s "${SIDECAR}" && -s "${STANDALONE}" ]] || {
  printf 'error: missing daemon binary: %s or %s\n' "${SIDECAR}" "${STANDALONE}" >&2
  exit 1
}

# The key may be a whole `.key.pub` file; its last line is the key itself.
key="$(printf '%s\n' "${REIN_UPDATER_PUBKEY:-}" | tr -d '\r' | sed '/^[[:space:]]*$/d' | tail -n 1)"
if [[ -z "${key}" ]]; then
  echo "no updater key in this build; nothing to compare"
  exit 0
fi
if LC_ALL=C grep -aqF -- "${key}" "${SIDECAR}"; then
  echo "error: the desktop sidecar was built with the updater key" >&2
  exit 1
fi
LC_ALL=C grep -aqF -- "${key}" "${STANDALONE}" || {
  echo "error: the standalone daemon was built without the updater key" >&2
  exit 1
}
echo "updater key: in the standalone daemon, not in the sidecar"
