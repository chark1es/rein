#!/usr/bin/env bash
# Exercise the decisions shared by tagged releases and main without writing to GitHub.
set -euo pipefail
cd "$(dirname "$0")/../.."
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
export GITHUB_OUTPUT="$work/outputs" GITHUB_REF_NAME=v3.0.0
runtime="$(node scripts/ota-fingerprint.mjs)"

gh() {
  case "$*" in
    'release view --json tagName,assets')
      case "$BASE" in
        none|error) return 1 ;;
        legacy) echo '{"tagName":"v2.9.0","assets":[]}' ;;
        *) echo '{"tagName":"v2.9.0","assets":[{"name":"mobile-runtime.txt"}]}' ;;
      esac ;;
    'release list '*) [[ "$BASE" == none ]] && echo '[]' ;;
    'release download v2.9.0 -p mobile-runtime.txt -O -') echo "$BASE" ;;
    *) echo "Unexpected gh call: $*" >&2; return 1 ;;
  esac
}
export -f gh

plan() {
  : >"$GITHUB_OUTPUT"
  BASE="$1" FORCE_MOBILE_BUILD="${3:-}" bash packaging/scripts/mobile-release.sh plan
  grep -qx "mobile_build=$2" "$GITHUB_OUTPUT"
  if [[ "$2" == false ]]; then
    grep -qx "mobile_base=v2.9.0" "$GITHUB_OUTPUT"
    grep -qx "mobile_runtime=$runtime" "$GITHUB_OUTPUT"
  fi
}

plan none true
plan legacy true
plan disabled true
plan "$(printf '%064d' 0)" true
plan "$runtime" false
plan "$runtime" true v3.0.0
plan "$runtime" false v2.9.0
plan "$runtime" true true
OTA_ENABLED=false plan "$runtime" true
for invalid in error malformed; do
  if BASE="$invalid" bash packaging/scripts/mobile-release.sh plan; then
    echo "accepted a broken release lookup ($invalid)" >&2
    exit 1
  fi
done
echo "mobile release planning passed"
