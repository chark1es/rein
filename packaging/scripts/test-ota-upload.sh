#!/usr/bin/env bash
# A mock release with a signed manifest, as left by test-ota-publish.sh.
# Exercise late writers and retries without any real release operations.
set -euo pipefail
cd "$(dirname "$0")/../.."
work="$1"
export REIN_UPDATER_PUBKEY
REIN_UPDATER_PUBKEY="$(cat "$work/key.pub")"
export MOCK_RELEASE="$work/live"
mkdir -p "$MOCK_RELEASE"
cp "$work/out"/manifest.json* "$MOCK_RELEASE/"
touch "$MOCK_RELEASE/body"
jq '{name:"bundle.tar.gz",state:"uploaded",size:.archiveSize,digest:("sha256:"+.archiveSha256)}' \
  "$MOCK_RELEASE/manifest.json" >"$MOCK_RELEASE/archive"

gh() {
  case "$2" in
    view)
      if [[ "$5" == assets,body ]]; then
        jq -n --rawfile body "$MOCK_RELEASE/body" --slurpfile archive "$MOCK_RELEASE/archive" '{body:$body, assets:($archive+[
          {name:"manifest.json",state:"uploaded"}, {name:"manifest.json.sig",state:"uploaded"}])}'
      else
        echo 'false true'
      fi ;;
    download) cp "$MOCK_RELEASE/$5" "$7/" ;;
    edit|upload) echo "$2" >>"$MOCK_RELEASE/writes" ;;
    *) return 1 ;;
  esac
}
export -f gh

# Keep the live bundle signed and backdate the candidate by one second.
cp -R "$work/out" "$work/older"
jq '.createdAt -= 1 | .id = "\(.createdAt)-aaaaaaaaaaaa"' "$work/out/manifest.json" >"$work/older/manifest.json"
rm "$work/older/manifest.json.sig"
bun run --cwd apps/desktop tauri signer sign "$work/older/manifest.json" >/dev/null
upload() { bash packaging/scripts/ota-publish.sh upload --out "$work/$1"; }
upload older
upload out
[[ ! -e "$MOCK_RELEASE/writes" ]]

# A failed upload may still have a valid older manifest. Only a retry or
# something newer can replace its files.
echo "Newest bundle: 9999999999-ffffffffffff" >"$MOCK_RELEASE/body"
if upload out; then exit 1; fi
[[ ! -e "$MOCK_RELEASE/writes" ]]
echo "Newest bundle: $(jq -r .id "$MOCK_RELEASE/manifest.json")" >"$MOCK_RELEASE/body"
: >"$MOCK_RELEASE/archive"
if upload older; then exit 1; fi
[[ ! -e "$MOCK_RELEASE/writes" ]]
upload out
grep -qx upload "$MOCK_RELEASE/writes"
