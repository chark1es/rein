#!/usr/bin/env bash
# The compose files keep an h4rn 1.x deployment on its database (ADR-066).
#
# Renders deploy/coolify.compose.yml and deploy/docker-compose.yml with
# `docker compose config` for an h4rn deployment's variables (H4RN_* only, as
# prod's Coolify app has them), a new install's (REIN_* only) and both, and
# checks the relay's database URL, the Postgres role/database choice and the
# volume. With neither set, rendering must stop at the required variables.
# Nothing is started.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$ROOT"

fail() {
  echo "test-compose-legacy: $*" >&2
  exit 1
}

OLD=(H4RN_PG_PASSWORD=oldpw H4RN_CONNECT_KEK=oldkek H4RN_CONNECT_SIGNING_KEY=oldsig
  H4RN_CONNECT_PUBLIC_BASE_URL=https://h4rn.example
  H4RN_CONNECT_PUBLIC_BASE_URL_ALIASES=https://h4rn-old.example
  'H4RN_CONNECT_OIDC_PROVIDERS=[{"id":"orbitid"}]')
NEW=(REIN_PG_PASSWORD=newpw REIN_CONNECT_KEK=newkek REIN_CONNECT_SIGNING_KEY=newsig
  REIN_CONNECT_PUBLIC_BASE_URL=https://rein.example)

# Renders one file as JSON with only the given variables in the environment.
# Leading `--profile NAME` pairs enable optional services.
render() {
  local file=$1
  shift
  local profiles=()
  while [[ "${1:-}" == --profile ]]; do
    profiles+=("$1" "$2")
    shift 2
  done
  env -i PATH="$PATH" HOME="${HOME:-/tmp}" "$@" \
    docker compose -f "$file" ${profiles[@]+"${profiles[@]}"} config --format json
}

# The value at a path of keys (`services connect environment X`), or "".
value() {
  local json=$1
  shift
  python3 -c '
import json, sys
node = json.loads(sys.stdin.read())
for key in sys.argv[1:]:
    node = node.get(key) if isinstance(node, dict) else None
print("" if node is None else node)
' "$@" <<<"$json"
}

expect() {
  local label=$1 got=$2 want=$3
  [[ "$got" == "$want" ]] || fail "$label: got '$got', want '$want'"
}

# The role/database the Postgres entrypoint picks for a rendered config.
postgres_names() {
  local json=$1
  local legacy user database default=rein
  legacy=$(value "$json" services postgres environment REIN_PG_LEGACY)
  user=$(value "$json" services postgres environment REIN_PG_USER)
  database=$(value "$json" services postgres environment REIN_PG_DATABASE)
  [[ -n "$legacy" ]] && default=h4rn
  echo "${user:-$default}/${database:-$default}"
}

# The URL the relay uses: REIN_CONNECT_DATABASE_URL, else DATABASE_URL. The
# Coolify file sets neither; its relay wrapper builds the URL from REIN_PG_*
# with the same role/database choice as Postgres, modelled here.
relay_url() {
  local json=$1 url legacy user database password default=rein
  url=$(value "$json" services connect environment REIN_CONNECT_DATABASE_URL)
  [[ -n "$url" ]] || url=$(value "$json" services connect environment DATABASE_URL)
  if [[ -z "$url" ]]; then
    legacy=$(value "$json" services connect environment REIN_PG_LEGACY)
    [[ -n "$legacy" ]] && default=h4rn
    user=$(value "$json" services connect environment REIN_PG_USER)
    database=$(value "$json" services connect environment REIN_PG_DATABASE)
    password=$(value "$json" services connect environment REIN_PG_PASSWORD)
    url="postgres://${user:-$default}:${password}@postgres:5432/${database:-$default}"
  fi
  echo "$url"
}

# Coolify parses every `${...}` itself and accepts only the `:-`, `-`, `:?`
# and `?` forms; a `:+` stops the deploy ("The key must start with a letter").
if grep -nE '(^|[^$])\$\{[A-Za-z_][A-Za-z0-9_]*:?\+' deploy/coolify.compose.yml; then
  fail 'deploy/coolify.compose.yml: Coolify cannot parse ${VAR:+...}'
fi
grep -q 'exec rein-connect' deploy/coolify.compose.yml || fail "coolify: relay wrapper missing"

for file in deploy/coolify.compose.yml deploy/docker-compose.yml; do
  json=$(render "$file" "${OLD[@]}")
  expect "$file old: relay URL" "$(relay_url "$json")" "postgres://h4rn:oldpw@postgres:5432/h4rn"
  expect "$file old: postgres" "$(postgres_names "$json")" "h4rn/h4rn"
  expect "$file old: password" "$(value "$json" services postgres environment POSTGRES_PASSWORD)" oldpw
  expect "$file old: KEK" "$(value "$json" services connect environment REIN_CONNECT_KEK)" oldkek
  expect "$file old: providers" \
    "$(value "$json" services connect environment REIN_CONNECT_OIDC_PROVIDERS)" '[{"id":"orbitid"}]'

  expect "$file old: aliases" \
    "$(value "$json" services connect environment REIN_CONNECT_PUBLIC_BASE_URL_ALIASES)" \
    https://h4rn-old.example

  json=$(render "$file" "${NEW[@]}")
  expect "$file new: aliases" \
    "$(value "$json" services connect environment REIN_CONNECT_PUBLIC_BASE_URL_ALIASES)" ""
  json=$(render "$file" "${NEW[@]}" REIN_CONNECT_PUBLIC_BASE_URL_ALIASES=https://h4rn.example)
  expect "$file renamed: aliases" \
    "$(value "$json" services connect environment REIN_CONNECT_PUBLIC_BASE_URL_ALIASES)" \
    https://h4rn.example

  json=$(render "$file" "${NEW[@]}")
  expect "$file new: relay URL" "$(relay_url "$json")" "postgres://rein:newpw@postgres:5432/rein"
  expect "$file new: postgres" "$(postgres_names "$json")" "rein/rein"
  expect "$file new: KEK" "$(value "$json" services connect environment REIN_CONNECT_KEK)" newkek

  json=$(render "$file" "${OLD[@]}" "${NEW[@]}")
  expect "$file both: relay URL" "$(relay_url "$json")" "postgres://h4rn:newpw@postgres:5432/h4rn"
  expect "$file both: postgres" "$(postgres_names "$json")" "h4rn/h4rn"
  expect "$file both: KEK" "$(value "$json" services connect environment REIN_CONNECT_KEK)" newkek
  json=$(render "$file" "${OLD[@]}" "${NEW[@]}" REIN_CONNECT_PUBLIC_BASE_URL_ALIASES=https://h4rn.example)
  expect "$file both: aliases" \
    "$(value "$json" services connect environment REIN_CONNECT_PUBLIC_BASE_URL_ALIASES)" \
    https://h4rn.example

  # The relay settings ADR-218 added reach it, with the relay's defaults.
  json=$(render "$file" "${NEW[@]}")
  for pair in FORWARDED_FOR_HOPS=1 RATE_ACTIVITY_PER_MINUTE=120 REVOKED_DEVICE_RETENTION_DAYS=30 \
    PUSH_DEVICE_RETENTION_DAYS=270 RELAY_CREDENTIAL_RECHECK_SECS=300; do
    expect "$file default: ${pair%%=*}" \
      "$(value "$json" services connect environment "REIN_CONNECT_${pair%%=*}")" "${pair#*=}"
  done
  json=$(render "$file" "${NEW[@]}" REIN_CONNECT_FORWARDED_FOR_HOPS=2 \
    REIN_CONNECT_RATE_ACTIVITY_PER_MINUTE=30 REIN_CONNECT_REVOKED_DEVICE_RETENTION_DAYS=7 \
    REIN_CONNECT_PUSH_DEVICE_RETENTION_DAYS=0 REIN_CONNECT_RELAY_CREDENTIAL_RECHECK_SECS=60)
  for pair in FORWARDED_FOR_HOPS=2 RATE_ACTIVITY_PER_MINUTE=30 REVOKED_DEVICE_RETENTION_DAYS=7 \
    PUSH_DEVICE_RETENTION_DAYS=0 RELAY_CREDENTIAL_RECHECK_SECS=60; do
    expect "$file set: ${pair%%=*}" \
      "$(value "$json" services connect environment "REIN_CONNECT_${pair%%=*}")" "${pair#*=}"
  done

  json=$(render "$file" "${OLD[@]}" REIN_PG_USER=custom REIN_PG_DATABASE=customdb)
  expect "$file explicit: relay URL" "$(relay_url "$json")" "postgres://custom:oldpw@postgres:5432/customdb"
  expect "$file explicit: postgres" "$(postgres_names "$json")" "custom/customdb"

  if render "$file" >/dev/null 2>&1; then
    fail "$file: rendering with no variables must stop at the required ones"
  fi
done

# The optional OrbitID development profiles read 1.x's image and port names too.
published() {
  local json=$1 service=$2
  python3 -c '
import json, sys
ports = json.loads(sys.stdin.read())["services"][sys.argv[1]]["ports"]
print(",".join(str(p["published"]) for p in ports))
' "$service" <<<"$json"
}
orbitid() {
  render deploy/docker-compose.yml --profile orbitid --profile orbitid-alt "$@"
}
json=$(orbitid "${OLD[@]}" H4RN_ORBITID_IMAGE=registry.example/orbitid:1 \
  H4RN_ORBITID_PORT=4400 H4RN_ORBITID_ALT_PORT=4401)
expect "orbitid old: image" "$(value "$json" services orbitid image)" registry.example/orbitid:1
expect "orbitid-alt old: image" "$(value "$json" services orbitid-alt image)" registry.example/orbitid:1
expect "orbitid old: port" "$(published "$json" orbitid)" 4400
expect "orbitid-alt old: port" "$(published "$json" orbitid-alt)" 4401
json=$(orbitid "${OLD[@]}" H4RN_ORBITID_IMAGE=old:1 H4RN_ORBITID_PORT=4400 \
  REIN_ORBITID_IMAGE=new:2 REIN_ORBITID_PORT=4500 REIN_ORBITID_ALT_PORT=4501)
expect "orbitid both: image" "$(value "$json" services orbitid image)" new:2
expect "orbitid both: port" "$(published "$json" orbitid)" 4500
expect "orbitid-alt both: port" "$(published "$json" orbitid-alt)" 4501
json=$(orbitid "${NEW[@]}")
expect "orbitid default: image" "$(value "$json" services orbitid image)" orbitid:local
expect "orbitid default: port" "$(published "$json" orbitid)" 4000
expect "orbitid-alt default: port" "$(published "$json" orbitid-alt)" 4001

# The standalone file keeps the 1.x project name, so its volume stays attached.
json=$(render deploy/docker-compose.yml "${OLD[@]}")
expect "docker-compose volume" "$(value "$json" volumes postgres-data name)" h4rn_postgres-data
# Coolify names the project itself; the volume key is what must not change.
json=$(render deploy/coolify.compose.yml "${OLD[@]}")
[[ -n "$(value "$json" volumes postgres-data name)" ]] || fail "coolify: postgres-data volume key missing"

# The website builds from the repository root in both files. Coolify passes
# the repository root as --project-directory, which relative build contexts
# resolve against, so its file says `.` where docker-compose.yml says `..`.
json=$(env -i PATH="$PATH" HOME="${HOME:-/tmp}" "${NEW[@]}" docker compose \
  --project-directory "$ROOT" -f "$ROOT/deploy/coolify.compose.yml" config --format json)
expect "coolify: site context" "$(value "$json" services site build context)" "$ROOT"
json=$(render deploy/docker-compose.yml --profile site "${NEW[@]}")
expect "docker-compose: site context" "$(value "$json" services site build context)" "$ROOT"
json=$(render deploy/docker-compose.yml "${NEW[@]}")
[[ -z "$(value "$json" services site)" ]] || fail "docker-compose: site must run only with its profile"

# The relay serves what the site service copies into the shared volume.
site_mounts() {
  python3 -c '
import json, sys
services = json.loads(sys.stdin.read())["services"]
def mount(name):
    return ",".join(
        "%s:%s:%s" % (v["source"], v["target"], "ro" if v.get("read_only") else "rw")
        for v in services[name].get("volumes", []) if v.get("source") == "site")
print(mount("connect") + "|" + mount("site"))
' <<<"$1"
}
json=$(env -i PATH="$PATH" HOME="${HOME:-/tmp}" "${NEW[@]}" docker compose \
  --project-directory "$ROOT" -f "$ROOT/deploy/coolify.compose.yml" config --format json)
expect "coolify: web dir" "$(value "$json" services connect environment REIN_CONNECT_WEB_DIR)" /srv/site
expect "coolify: site volume" "$(site_mounts "$json")" "site:/srv/site:ro|site:/srv/site:rw"
json=$(render deploy/docker-compose.yml --profile site "${NEW[@]}")
expect "docker-compose: web dir" "$(value "$json" services connect environment REIN_CONNECT_WEB_DIR)" /srv/site
expect "docker-compose: site volume" "$(site_mounts "$json")" "site:/srv/site:ro|site:/srv/site:rw"

echo "test-compose-legacy: ok"
