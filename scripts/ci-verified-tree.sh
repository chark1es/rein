#!/usr/bin/env bash
# Decide which CI jobs a push to main still has to run.
#
#   scripts/ci-verified-tree.sh gates <gate>...   (ci.yml's `changes` job)
#
# Merging a pull request that was up to date with main puts exactly the files
# its CI run already tested on main. ci.yml's `Check` job records the tested git
# tree as an artifact named `ci-tree-<tree hash>`; when the pushed commit has
# the same tree, running the same jobs again cannot find anything new. A tree
# hash covers every file, so this does not depend on the path filters.
#
# Prints one `<gate>=true|false` line per gate. A gate is false only when all
# of these hold, and every failed lookup leaves everything on:
#   - a CI run of this repository (never a fork's) passed `Check` on this tree;
#   - CI passed on the commit main was at before, because the pull request
#     skipped the jobs it could not affect relative to that commit;
#   - the push changes nothing the gate's caches are keyed on. Only main saves
#     caches, so a new key has to be built here once;
#   - main still has the gate's caches. GitHub evicts entries past 10 GB, and
#     pull requests would compile from nothing until a run on main saves them.
#
# Needs GH_TOKEN (actions: read), GITHUB_REPOSITORY, BEFORE and AFTER.
set -euo pipefail

[[ "${1:-}" == gates && $# -gt 1 ]] || { echo "usage: ci-verified-tree.sh gates <gate>..." >&2; exit 2; }
shift
repo="repos/${GITHUB_REPOSITORY:?}"

all() { # <value> <reason>
  echo "$2" >&2
  for gate in "${gates[@]}"; do echo "${gate}=$1"; done
  exit 0
}
gates=("$@")

[[ "${BEFORE:-}" =~ ^[0-9a-f]{40}$ && ! "${BEFORE}" =~ ^0+$ ]] || all true "no previous commit to compare with"

tree="$(gh api "${repo}/git/commits/${AFTER:?}" --jq .tree.sha)" || all true "cannot read the pushed tree"

base="$(gh api "${repo}/actions/workflows/ci.yml/runs?event=push&head_sha=${BEFORE}&per_page=10" \
  --jq '[.workflow_runs[] | select(.conclusion == "success")] | length')" || all true "cannot read main's previous run"
[[ "${base}" -gt 0 ]] || all true "CI has not passed on ${BEFORE}"

verified=""
runs="$(gh api "${repo}/actions/artifacts?name=ci-tree-${tree}&per_page=20" --jq '
  .artifacts[] | select(.expired | not) | .workflow_run
  | select(.repository_id == .head_repository_id) | .id')" || all true "cannot look the tree up"
for run in ${runs}; do
  path="$(gh api "${repo}/actions/runs/${run}" --jq .path)" || continue
  if [[ "${path%@*}" == .github/workflows/ci.yml ]]; then verified="${run}"; break; fi
done
[[ -n "${verified}" ]] || all true "no CI run has passed on tree ${tree}"

# The compare API lists at most 300 files; a longer list is not complete.
files="$(gh api "${repo}/compare/${BEFORE}...${AFTER}" --jq '.files[].filename')" || all true "cannot list the changed files"
[[ "$(grep -c . <<<"${files}")" -lt 300 ]] || all true "too many changed files to check"

saved="$(gh api "${repo}/actions/caches?ref=refs/heads/main&per_page=100" --jq '.actions_caches[].key' --paginate)" \
  || all true "cannot list main's caches"

echo "tree ${tree} passed CI in run ${verified}" >&2
toolchain='rust-toolchain\.toml|\.cargo/.*'
for gate in "${gates[@]}"; do
  # The entries this gate's jobs save, by the start of their keys.
  caches=()
  case "${gate}" in
    rust) caches=(v0-rust-debug-Linux- v0-rust-rust-clippy-Linux- v0-rust-rust-windows-terminal-Windows) ;;
    wasm) caches=(v0-rust-wasm-Linux-) ;;
    desktop) caches=(v0-rust-tauri-desktop-Linux-) ;;
    ios) caches=(v0-rust-mobile-ios-Darwin-) ;;
    android) caches=(v0-rust-mobile-android-Linux- gradle-android-Linux-) ;;
    docker) caches=(index-connect-amd64-) ;;
  esac
  evicted=""
  for cache in "${caches[@]}"; do
    grep -q "^${cache}" <<<"${saved}" || evicted="${cache}"
  done
  if [[ -n "${evicted}" ]]; then
    echo "${gate}: runs, main has no ${evicted}* cache" >&2
    echo "${gate}=true"
    continue
  fi
  case "${gate}" in
    rust | bindings | wasm) keyed="Cargo\.toml|Cargo\.lock|crates/[^/]+/Cargo\.toml|${toolchain}" ;;
    desktop) keyed="apps/(desktop|mobile)/src-tauri/Cargo\.(toml|lock)|${toolchain}" ;;
    ios) keyed="apps/mobile/src-tauri/Cargo\.(toml|lock)|${toolchain}" ;;
    # The Gradle cache is keyed on the native Android sources.
    android) keyed="apps/mobile/src-tauri/Cargo\.(toml|lock)|apps/mobile/native/android/.*|${toolchain}" ;;
    # Image layers, which a release tag on this commit reuses.
    docker) keyed="deploy/Dockerfile|crates/rein-(connect|core|protocol|skills|ts-noop)/.*|Cargo\.toml|Cargo\.lock|crates/[^/]+/Cargo\.toml|rustfmt\.toml|${toolchain}" ;;
    # The package manager's download cache.
    ui) keyed="bun\.lock" ;;
    packaging | docs) keyed="" ;;
    *) echo "${gate}=true"; continue ;; # a gate this script does not know
  esac
  # A new ci.yml can change any key.
  if grep -qxE "\.github/workflows/ci\.yml${keyed:+|${keyed}}" <<<"${files}"; then
    echo "${gate}: runs, to save its cache" >&2
    echo "${gate}=true"
  else
    echo "${gate}=false"
  fi
done
