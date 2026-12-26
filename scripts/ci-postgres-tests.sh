#!/usr/bin/env bash
# Run the Postgres-backed test suites in CI, several databases side by side.
#
#   REIN_TEST_DATABASE_URL=postgres://user:pass@host:port/db scripts/ci-postgres-tests.sh [workers]
#
# rein-connect's `postgres` and `skills` suites and rein-daemon's `relay_ci`
# (an in-process rein-connect with sessions minted through its own store; the
# full OrbitID run remains scripts/test-remote.sh). They are `#[ignore]`d
# because they need Postgres, and they share tables, so tests on one database
# run one at a time. Most of their time is waiting for timers and backoffs, so
# each worker takes its share of the tests on a database of its own.
#
# The test selection matches ci.yml's integration tests, so this compiles
# nothing after them.
set -euo pipefail

BASE="${REIN_TEST_DATABASE_URL:?set REIN_TEST_DATABASE_URL}"
WORKERS="${1:-6}"
LOGS="$(mktemp -d)"
trap 'rm -rf "${LOGS}"' EXIT

# The data is thrown away, so do not wait for the disk on every commit.
psql "${BASE}" -v ON_ERROR_STOP=1 -q \
  -c "ALTER SYSTEM SET fsync = off" \
  -c "ALTER SYSTEM SET synchronous_commit = off" \
  -c "ALTER SYSTEM SET full_page_writes = off" \
  -c "SELECT pg_reload_conf()" >/dev/null

pids=()
for ((i = 1; i <= WORKERS; i++)); do
  psql "${BASE}" -v ON_ERROR_STOP=1 -q -c "CREATE DATABASE rein_ci_${i}"
  REIN_TEST_DATABASE_URL="${BASE%/*}/rein_ci_${i}" \
    cargo nextest run --workspace --test '*' --locked --profile ci \
    --run-ignored only --partition "count:${i}/${WORKERS}" --test-threads 1 \
    -E 'binary(=postgres) | binary(=skills) | (binary(=integration) & test(/^relay_ci::/))' >"${LOGS}/${i}" 2>&1 &
  pids+=("$!")
done

status=0
for ((i = 1; i <= WORKERS; i++)); do
  wait "${pids[i - 1]}" || status=1
  echo "::group::Postgres tests, worker ${i}/${WORKERS}"
  cat "${LOGS}/${i}"
  echo "::endgroup::"
done
exit "${status}"
