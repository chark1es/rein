#!/usr/bin/env bash
# Install the C toolchain a Linux daemon target needs on an Ubuntu runner.
#
#   packaging/scripts/install-cross-toolchain.sh <target-triple>
#
# Only what that target links with: the arm64 cross compiler is a 46 MB
# download that has taken over ten minutes from the Ubuntu mirror, and the musl
# build does not use it.
set -euo pipefail

case "${1:?usage: install-cross-toolchain.sh <target-triple>}" in
  aarch64-unknown-linux-gnu) packages=(gcc-aarch64-linux-gnu libc6-dev-arm64-cross) ;;
  x86_64-unknown-linux-musl) packages=(musl-tools) ;;
  *) echo "no extra toolchain for $1"; exit 0 ;;
esac
sudo apt-get update
sudo apt-get install -y --no-install-recommends "${packages[@]}"
