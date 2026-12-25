#!/usr/bin/env python3
"""Decide which caches release-cache.yml has to build.

    scripts/release-cache-plan.py plan     # writes the job matrices
    scripts/release-cache-plan.py --self-test

A warm-up job that finds its entry already saved still costs a runner start, a
toolchain and a cache download, and four of the ten targets need macOS. So one
Linux job compares main's saved entries with what they should hold, and only
missing or outdated ones get a runner.

rust-cache's key cannot be computed here (it hashes the runner's compiler), so
a finished run records the inputs it built from as a tiny cache entry,
`release-cache-<group>-<hash>`. An entry is current when that record exists for
today's inputs and the entry itself has not been evicted. The hash covers what
decides the third-party build, and leaves out what does not: like rust-cache it
ignores the versions of rein's own crates, so a release's version bump rebuilds
nothing.

Pull requests, the weekly run and manual runs build everything. So does any
failure to read the list of caches.
"""

import hashlib
import json
import os
import pathlib
import subprocess
import sys
import tomllib

ROOT = pathlib.Path(__file__).resolve().parent.parent

LINUX, WINDOWS, MACOS = "ubuntu-22.04", "windows-latest", "macos-latest"
# The runner each target is released from (release.yml's `desktop` and `daemon`).
GROUPS = {
    "daemon": {
        "manifests": ["Cargo.toml", "crates/*/Cargo.toml"],
        "lock": "Cargo.lock",
        "entries": {
            "x86_64-unknown-linux-gnu": LINUX,
            "aarch64-unknown-linux-gnu": LINUX,
            "x86_64-unknown-linux-musl": LINUX,
            "x86_64-pc-windows-msvc": WINDOWS,
            "aarch64-apple-darwin": MACOS,
            "x86_64-apple-darwin": MACOS,
        },
        "prefix": "v0-rust-release-{}-",
    },
    "desktop": {
        "manifests": ["apps/desktop/src-tauri/Cargo.toml"],
        "lock": "apps/desktop/src-tauri/Cargo.lock",
        "entries": {
            "x86_64-unknown-linux-gnu": LINUX,
            "x86_64-pc-windows-msvc": WINDOWS,
            "aarch64-apple-darwin": MACOS,
            "x86_64-apple-darwin": MACOS,
        },
        "prefix": "v0-rust-desktop-{}-",
    },
}
# fastlane's gems, saved per runner OS under actions/cache's own key.
GEMS = {
    "ubuntu-latest": ("android", "Linux"),
    MACOS: ("ios", "macOS"),
}
SHARED = ["rust-toolchain.toml", ".cargo/config.toml", ".github/workflows/release-cache.yml"]


def without_own_versions(manifest):
    """The manifest without the versions of rein's own crates."""
    for package in (manifest.get("package"), manifest.get("workspace", {}).get("package")):
        if package and "version" in package:
            package["version"] = "0.0.0"
    return manifest


def inputs_hash(group, root=ROOT):
    digest = hashlib.sha256()

    def add(name, data):
        digest.update(f"{name}\0{len(data)}\0".encode() + data)

    for name in SHARED:
        path = root / name
        add(name, path.read_bytes() if path.exists() else b"")
    for pattern in group["manifests"]:
        for path in sorted(root.glob(pattern)):
            manifest = without_own_versions(tomllib.loads(path.read_text(encoding="utf-8")))
            add(str(path.relative_to(root)), json.dumps(manifest, sort_keys=True).encode())
    lock = tomllib.loads((root / group["lock"]).read_text(encoding="utf-8"))
    external = [package for package in lock["package"] if "source" in package]
    add(group["lock"], json.dumps(external, sort_keys=True).encode())
    return digest.hexdigest()


def stale(group, record, keys):
    """The group's targets to build, given the keys saved on main (or None)."""
    if keys is None or record not in keys:
        return list(group["entries"])
    return [
        target
        for target in group["entries"]
        if not any(key.startswith(group["prefix"].format(target)) for key in keys)
    ]


def gems_key(lane, runner_os, root=ROOT):
    """What `fastlane-<lane>-<runner OS>-${{ hashFiles(Gemfile) }}` expands to."""
    gemfile = (root / f"packaging/fastlane/{lane}/Gemfile").read_bytes()
    return f"fastlane-{lane}-{runner_os}-{hashlib.sha256(hashlib.sha256(gemfile).digest()).hexdigest()}"


def saved_keys():
    try:
        out = subprocess.run(
            ["gh", "api", "--paginate", "--jq", ".actions_caches[].key",
             f"repos/{os.environ['GITHUB_REPOSITORY']}/actions/caches?ref=refs/heads/main&per_page=100"],
            check=True, capture_output=True, text=True,
        ).stdout
    except (OSError, subprocess.CalledProcessError) as error:
        print(f"cannot list the caches, building everything: {error}", file=sys.stderr)
        return None
    return set(out.split())


def plan():
    keys = saved_keys() if os.environ.get("GITHUB_EVENT_NAME") == "push" else None
    with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as output:
        for name, group in GROUPS.items():
            record = f"release-cache-{name}-{inputs_hash(group)}"
            targets = stale(group, record, keys)
            matrix = [{"target": target, "os": group["entries"][target]} for target in targets]
            print(f"{name}: {', '.join(targets) or 'nothing to build'}")
            output.write(f"{name}={json.dumps(matrix)}\n{name}_record={record}\n")
        gems = [
            {"os": runner, "lane": lane}
            for runner, (lane, runner_os) in GEMS.items()
            if keys is None or gems_key(lane, runner_os) not in keys
        ]
        print(f"fastlane gems: {', '.join(gem['lane'] for gem in gems) or 'nothing to build'}")
        output.write(f"gems={json.dumps(gems)}\n")


def self_test():
    group = GROUPS["desktop"]
    entries = {group["prefix"].format(target) + "Linux-x64-1-2" for target in group["entries"]}
    everything = list(group["entries"])
    assert stale(group, "r", None) == everything, "an unreadable list builds everything"
    assert stale(group, "r", entries) == everything, "without a record the entries may be outdated"
    assert stale(group, "r", entries | {"r"}) == [], "recorded and present"
    evicted = {key for key in entries if "aarch64-apple-darwin" not in key}
    assert stale(group, "r", evicted | {"r"}) == ["aarch64-apple-darwin"], "only the evicted entry"
    assert stale(GROUPS["daemon"], "r", entries | {"r"}) == list(GROUPS["daemon"]["entries"]), \
        "one group's entries never stand in for the other's"

    import shutil
    import tempfile
    with tempfile.TemporaryDirectory() as temp:
        copy = pathlib.Path(temp)
        for name, group in GROUPS.items():
            for pattern in [*group["manifests"], group["lock"], *SHARED]:
                for path in ROOT.glob(pattern):
                    target = copy / path.relative_to(ROOT)
                    target.parent.mkdir(parents=True, exist_ok=True)
                    shutil.copy(path, target)
        group = GROUPS["daemon"]
        before = inputs_hash(group, copy)
        assert before == inputs_hash(group), "the hash depends only on the files"

        def edited(name, old, new):
            path = copy / name
            text = path.read_text(encoding="utf-8")
            assert old in text, f"{old!r} is not in {name}"
            path.write_text(text.replace(old, new, 1), encoding="utf-8")
            result = inputs_hash(group, copy)
            path.write_text(text, encoding="utf-8")
            return result

        version = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))["workspace"]["package"]["version"]
        assert edited("Cargo.toml", f'version = "{version}"', 'version = "99.0.0"') == before, "a version bump"
        assert edited("Cargo.toml", 'anyhow = "', 'anyhow = "=') != before, "a dependency change"
        assert edited("Cargo.lock", 'checksum = "', 'checksum = "0') != before, "a lock file change"
        assert edited("rust-toolchain.toml", "channel", "# \nchannel") != before, "a toolchain change"
    print("release-cache-plan: ok")


if __name__ == "__main__":
    if sys.argv[1:] == ["--self-test"]:
        self_test()
    elif sys.argv[1:] == ["plan"]:
        plan()
    else:
        sys.exit(__doc__)
