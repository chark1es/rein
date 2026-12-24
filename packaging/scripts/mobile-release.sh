#!/usr/bin/env bash
# Stable releases record the runtime actually embedded in the store builds.
# Comparing that value (rather than re-hashing an old checkout with new code)
# works even when the fingerprint algorithm itself changes.
set -euo pipefail

plan() {
  local runtime latest base="" previous="" build=true
  # An app built without the updater keys cannot take a later OTA. Never
  # record it as a reusable runtime, even if signing is enabled next time.
  if [[ "${OTA_ENABLED:-true}" != true ]]; then
    echo "mobile_build=true" >> "$GITHUB_OUTPUT"
    return
  fi
  runtime="$(node scripts/ota-fingerprint.mjs)"
  [[ "$runtime" =~ ^[0-9a-f]{64}$ ]] || exit 1

  # Pin subsequent downloads to this tag, even if latest moves during a build.
  if latest="$(gh release view --json tagName,assets)"; then
    base="$(jq -er '.tagName' <<<"$latest")"
    [[ "$base" =~ ^v[0-9]+\.[0-9]+\.[0-9]+(\+[0-9A-Za-z.-]+)?$ ]] || exit 1
    if jq -e 'any(.assets[]; .name == "mobile-runtime.txt")' <<<"$latest" >/dev/null; then
      previous="$(gh release download "$base" -p mobile-runtime.txt -O -)"
      [[ "$previous" == disabled || "$previous" =~ ^[0-9a-f]{64}$ ]] || { echo "Invalid mobile runtime for $base" >&2; exit 1; }
    fi
  else
    # Only a repository with no stable release can bootstrap after a failed lookup.
    [[ "$(gh release list --exclude-drafts --exclude-pre-releases --limit 1 --json tagName)" == '[]' ]] || exit 1
  fi

  if [[ "$runtime" == "$previous" && "${FORCE_MOBILE_BUILD:-}" != true && "${FORCE_MOBILE_BUILD:-}" != "${GITHUB_REF_NAME:-main}" ]]; then
    build=false
  fi
  echo "Latest stable: ${base:-none}, runtime: ${previous:-unknown}. Current: $runtime. Native build: $build"
  {
    echo "mobile_runtime=$runtime"
    echo "mobile_base=$base"
    echo "mobile_build=$build"
  } >> "$GITHUB_OUTPUT"
}

# The website links to the APK on releases/latest. Keep both Android downloads
# intact on a UI-only release, without submitting the same version to Play.
carry() {
  local base="$1" dist="$2"
  gh release download "$base" -p app-release.apk -p app-release.aab --dir "$dist" --clobber
  local sums digest
  sums="$(gh release download "$base" -p SHA256SUMS -O -)"
  for file in app-release.apk app-release.aab; do
    [[ -s "$dist/$file" ]] || { echo "Missing $file on $base" >&2; exit 1; }
    digest="$(cd "$dist" && sha256sum "./$file")"
    grep -Fx "$digest" <<<"$sums" || { echo "Invalid $file on $base" >&2; exit 1; }
  done
}

case "$1" in
  plan) plan ;;
  carry) carry "$2" "$3" ;;
  *) echo "usage: mobile-release.sh plan | carry TAG DIR" >&2; exit 1 ;;
esac
