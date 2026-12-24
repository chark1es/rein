#!/usr/bin/env bash
# Exercise ci-verified-tree.sh against a fake `gh`: it may only skip a gate when
# the same tree passed CI in this repository, and must run everything whenever
# an answer is missing. CI's packaging job runs it.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
WORK="$(mktemp -d)"
trap 'rm -rf "${WORK}"' EXIT
mkdir -p "${WORK}/bin"

# Answers each endpoint from a JSON file, through the caller's own --jq filter.
cat >"${WORK}/bin/gh" <<'GH'
#!/usr/bin/env bash
[[ "$1" == api && "$3" == --jq && "${5:---paginate}" == --paginate ]] || { echo "unexpected gh call: $*" >&2; exit 1; }
case "$2" in
  */git/commits/*) file=commit ;;
  */workflows/ci.yml/runs*) file=base ;;
  */actions/artifacts*) file=artifacts ;;
  */actions/runs/*) file=run ;;
  */compare/*) file=compare ;;
  */actions/caches*) file=caches ;;
  *) echo "unexpected endpoint: $2" >&2; exit 1 ;;
esac
[[ -f "${FAKE}/${file}" ]] || exit 1
exec jq -r "$4" "${FAKE}/${file}"
GH
chmod +x "${WORK}/bin/gh"

export PATH="${WORK}/bin:${PATH}" FAKE="${WORK}/fake" GITHUB_REPOSITORY=o/r
export BEFORE=1111111111111111111111111111111111111111 AFTER=2222222222222222222222222222222222222222

# A tree a pull request verified, on a green main, changing one source file.
reset() {
  rm -rf "${FAKE}"; mkdir -p "${FAKE}"
  echo '{"tree":{"sha":"t"}}' >"${FAKE}/commit"
  echo '{"workflow_runs":[{"conclusion":"success"}]}' >"${FAKE}/base"
  artifact false 7
  echo '{"path":".github/workflows/ci.yml"}' >"${FAKE}/run"
  files crates/rein-daemon/src/lib.rs
  caches ''
}
# Main's saved caches, without the ones whose key starts with $1.
caches() {
  printf '%s\n' v0-rust-{debug,rust-clippy,wasm,tauri-desktop,mobile-android}-Linux-x64-1-2 \
    v0-rust-rust-windows-terminal-Windows_NT-x64-1-2 v0-rust-mobile-ios-Darwin-arm64-1-2 \
    gradle-android-Linux-1 'index-connect-amd64-1-2#3' \
    | jq -Rn --arg gone "${1:-none}" '{actions_caches: [inputs | select(startswith($gone) | not) | {key: .}]}' >"${FAKE}/caches"
}
artifact() { # <expired> <head repository id>
  printf '{"artifacts":[{"expired":%s,"workflow_run":{"id":5,"repository_id":7,"head_repository_id":%s}}]}' "$1" "$2" >"${FAKE}/artifacts"
}
files() { jq -n '{files: [$ARGS.positional[] | {filename: .}]}' --args "$@" >"${FAKE}/compare"; }
expect() { # <what> <gates that must run, space separated>
  local got
  got="$("${ROOT}/scripts/ci-verified-tree.sh" gates rust ui desktop android ios docker docs 2>/dev/null \
    | sed -n 's/=true$//p' | tr '\n' ' ')"
  [[ "${got% }" == "$2" ]] || { printf 'FAIL: %s\n  want: %s\n  got:  %s\n' "$1" "$2" "${got% }" >&2; exit 1; }
}
every="rust ui desktop android ios docker docs"

reset; expect "a verified tree runs nothing" ""
reset; echo '{"artifacts":[]}' >"${FAKE}/artifacts"; expect "an unknown tree" "${every}"
reset; artifact true 7; expect "an expired record" "${every}"
reset; artifact false 8; expect "a fork's record" "${every}"
reset; echo '{"path":".github/workflows/other.yml"}' >"${FAKE}/run"; expect "another workflow's record" "${every}"
reset; echo '{"workflow_runs":[{"conclusion":"failure"},{"conclusion":null}]}' >"${FAKE}/base"; expect "a main that was not green" "${every}"
reset; BEFORE=0000000000000000000000000000000000000000 expect "a new branch" "${every}"
for missing in commit base artifacts compare caches; do
  reset; rm "${FAKE}/${missing}"; expect "no answer for ${missing}" "${every}"
done
reset; mapfile -t many < <(seq -f 'docs/%g.md' 300); files "${many[@]}"; expect "a truncated file list" "${every}"
reset; files Cargo.lock; expect "a new root lock file" "rust docker"
reset; files rust-toolchain.toml; expect "a new toolchain" "rust desktop android ios docker"
reset; files apps/mobile/native/android/app/build.gradle.kts; expect "a new Gradle key" "android"
reset; files crates/rein-connect/src/main.rs; expect "new relay layers" "docker"
reset; caches v0-rust-mobile-ios-; expect "an evicted iOS cache" "ios"
reset; caches gradle-android-; expect "an evicted Gradle cache" "android"
reset; caches v0-rust-rust-windows-terminal-; expect "one of several caches evicted" "rust"
reset; echo '{"actions_caches":[]}' >"${FAKE}/caches"; expect "no caches at all" "rust desktop android ios docker"
reset; files .github/workflows/ci.yml; expect "a new ci.yml" "${every}"
echo "ci-verified-tree: ok"
