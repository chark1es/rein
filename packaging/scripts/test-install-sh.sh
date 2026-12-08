#!/usr/bin/env bash
# Tests apps/site/public/install.sh (ADR-121) against a fake release served
# from a local folder: a good archive installs, a tampered one installs
# nothing, and arguments after `--` reach `reind up`.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
SCRIPT="$ROOT/apps/site/public/install.sh"
WORK="$(mktemp -d)"
SERVER_PID=""
cleanup() {
  [[ -n "$SERVER_PID" ]] && kill "$SERVER_PID" 2>/dev/null || true
  rm -rf "$WORK"
}
trap cleanup EXIT

fail() {
  echo "FAIL: $*" >&2
  exit 1
}

VERSION=9.9.9
case "$(uname -s)" in
  Darwin) TARGET=universal-apple-darwin ;;
  Linux)
    case "$(uname -m)" in
      x86_64 | amd64)
        if ldd --version 2>&1 | grep -qi musl || ! command -v ldd >/dev/null 2>&1; then
          TARGET=x86_64-unknown-linux-musl
        else
          TARGET=x86_64-unknown-linux-gnu
        fi
        ;;
      aarch64 | arm64) TARGET=aarch64-unknown-linux-gnu ;;
      *) echo "skip: no build for $(uname -m)"; exit 0 ;;
    esac
    ;;
  *) echo "skip: $(uname -s)"; exit 0 ;;
esac

NAME="reind-v${VERSION}-${TARGET}"
RELEASE="$WORK/site/releases/download/v${VERSION}"
mkdir -p "$WORK/stage/$NAME" "$RELEASE"
# A stand-in reind that records how `reind up` was called.
cat >"$WORK/stage/$NAME/reind" <<'EOF'
#!/bin/sh
printf '%s\n' "$*" >"$REIN_TEST_CALLS"
EOF
chmod 755 "$WORK/stage/$NAME/reind"
tar -czf "$RELEASE/$NAME.tar.gz" -C "$WORK/stage" "$NAME"
(cd "$RELEASE" && sha256sum "$NAME.tar.gz" >"$NAME.tar.gz.sha256")

PORT="$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1]); s.close()')"
python3 -m http.server "$PORT" --bind 127.0.0.1 --directory "$WORK/site" >/dev/null 2>&1 &
SERVER_PID=$!
for _ in $(seq 50); do
  curl -fsS -o /dev/null "http://127.0.0.1:$PORT/" 2>/dev/null && break
  sleep 0.1
done

run() {
  REIN_REPO_URL="http://127.0.0.1:$PORT" REIN_VERSION="$VERSION" \
    REIN_INSTALL_DIR="$WORK/bin" REIN_TEST_CALLS="$WORK/calls" \
    sh "$SCRIPT" "$@"
}

# 1. A good archive installs and runs `reind up` with the arguments.
run --connect https://relay.example.com >"$WORK/out" 2>&1 || {
  cat "$WORK/out"
  fail "a good install failed"
}
[[ -x "$WORK/bin/reind" ]] || fail "reind was not installed"
[[ "$(cat "$WORK/calls")" == "up --connect https://relay.example.com" ]] ||
  fail "reind up got: $(cat "$WORK/calls")"
grep -q "Checksum OK." "$WORK/out" || fail "no checksum line"

# 2. REIN_NO_UP installs without running it.
rm -f "$WORK/calls"
REIN_NO_UP=1 run >/dev/null 2>&1 || fail "install-only failed"
[[ ! -e "$WORK/calls" ]] || fail "REIN_NO_UP still ran reind up"

# 3. A tampered archive installs nothing.
rm -rf "$WORK/bin"
echo "0000000000000000000000000000000000000000000000000000000000000000  $NAME.tar.gz" \
  >"$RELEASE/$NAME.tar.gz.sha256"
if run >"$WORK/out" 2>&1; then
  fail "a tampered archive was accepted"
fi
grep -q "does not match its checksum" "$WORK/out" || fail "no checksum refusal: $(cat "$WORK/out")"
[[ ! -e "$WORK/bin/reind" ]] || fail "a tampered reind was installed"

echo "install.sh: ok"
