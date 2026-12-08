#!/bin/sh
# Install the rein daemon (reind) on macOS or Linux, then run `reind up`.
#
#   curl -fsSL https://rein.spwnd.dev/install.sh | sh
#   curl -fsSL https://rein.spwnd.dev/install.sh | sh -s -- --connect https://relay.example.com
#
# Everything after `--` goes to `reind up`. It downloads the latest release's
# daemon archive from GitHub, checks it against the release's .sha256 file,
# installs `reind` into ~/.local/bin (no sudo), and then `reind up` installs the
# background service and signs this computer in (ADR-121).
#
# Environment:
#   REIN_VERSION      install this version (for example 2.4.0) instead of the latest
#   REIN_INSTALL_DIR  where to put reind (default ~/.local/bin)
#   REIN_NO_UP=1      install only; don't run `reind up`
#   REIN_REPO_URL     the repository whose releases to use (tests point it at a
#                     local server; the default is rein's own)
set -eu

REPO="${REIN_REPO_URL:-https://github.com/chark1es/rein}"
INSTALL_DIR="${REIN_INSTALL_DIR:-$HOME/.local/bin}"

say() { printf '%s\n' "$*"; }
fail() {
  printf 'rein install: %s\n' "$*" >&2
  exit 1
}

need() {
  command -v "$1" >/dev/null 2>&1 || fail "this needs \`$1\`; install it and run this again"
}

need curl
need tar
need uname
need mktemp

os="$(uname -s)"
arch="$(uname -m)"
case "$os" in
  Darwin) target="universal-apple-darwin" ;;
  Linux)
    case "$arch" in
      x86_64 | amd64)
        # A system without glibc (Alpine) gets the static build.
        if ldd --version 2>&1 | grep -qi musl || ! command -v ldd >/dev/null 2>&1; then
          target="x86_64-unknown-linux-musl"
        else
          target="x86_64-unknown-linux-gnu"
        fi
        ;;
      aarch64 | arm64) target="aarch64-unknown-linux-gnu" ;;
      *) fail "there is no reind build for Linux on $arch" ;;
    esac
    ;;
  *) fail "this installer is for macOS and Linux; on Windows, install the desktop app from $REPO/releases/latest" ;;
esac

if [ -n "${REIN_VERSION:-}" ]; then
  version="${REIN_VERSION#v}"
else
  # The latest release's page redirects to its tag.
  latest="$(curl -fsSLI -o /dev/null -w '%{url_effective}' "$REPO/releases/latest")" ||
    fail "could not reach GitHub to find the latest release"
  version="${latest##*/}"
  version="${version#v}"
  case "$version" in
    [0-9]*.[0-9]*.[0-9]*) ;;
    *) fail "could not read the latest version from $latest" ;;
  esac
fi

name="reind-v${version}-${target}"
archive="${name}.tar.gz"
base="$REPO/releases/download/v${version}"

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT INT TERM

say "Downloading reind ${version} for ${target}…"
curl -fsSL -o "$work/$archive" "$base/$archive" || fail "could not download $base/$archive"
curl -fsSL -o "$work/$archive.sha256" "$base/$archive.sha256" ||
  fail "could not download the checksum $base/$archive.sha256"

expected="$(cut -d ' ' -f 1 <"$work/$archive.sha256")"
if command -v sha256sum >/dev/null 2>&1; then
  actual="$(sha256sum "$work/$archive" | cut -d ' ' -f 1)"
elif command -v shasum >/dev/null 2>&1; then
  actual="$(shasum -a 256 "$work/$archive" | cut -d ' ' -f 1)"
else
  fail "this needs \`sha256sum\` or \`shasum\` to check the download"
fi
[ -n "$expected" ] && [ "$expected" = "$actual" ] ||
  fail "the download does not match its checksum; nothing was installed"
say "Checksum OK."

tar -xzf "$work/$archive" -C "$work" "$name/reind" || fail "the archive has no reind in it"
mkdir -p "$INSTALL_DIR"
# Replace in one step, so a running reind keeps its old file.
cp "$work/$name/reind" "$INSTALL_DIR/reind.new"
chmod 755 "$INSTALL_DIR/reind.new"
mv -f "$INSTALL_DIR/reind.new" "$INSTALL_DIR/reind"
say "Installed $INSTALL_DIR/reind"

case ":$PATH:" in
  *":$INSTALL_DIR:"*) ;;
  *) say "Add $INSTALL_DIR to your PATH to run reind by name." ;;
esac

if [ "${REIN_NO_UP:-}" = "1" ]; then
  say "Run \`$INSTALL_DIR/reind up\` to start it and sign this computer in."
  exit 0
fi

say ""
# exec skips the EXIT trap, so clean up first.
rm -rf "$work"
trap - EXIT INT TERM
exec "$INSTALL_DIR/reind" up "$@"
