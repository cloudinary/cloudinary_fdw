#!/bin/bash
# Build the wasm package, start the mock API and a Supabase Postgres with
# Wrappers in Docker, run tests/integration_test.py, then clean up.
#
#   tests/run_integration.sh                 # build + run all tests
#   tests/run_integration.sh update_tags     # run tests whose name matches
#   KEEP=1 tests/run_integration.sh          # leave containers running
#   UPDATE_EXPECTED=1 tests/run_integration.sh acceptance  # rewrite acceptance.out

set -euo pipefail

cd "$(dirname "$0")/.."

PG_IMAGE=${PG_IMAGE:-supabase/postgres:17.11.0.014}
NETWORK=cldfdw
export DB_CONTAINER=cldfdw-db
export MOCK_HOST=cldfdw-mock
export MOCK_URL=http://localhost:18080

cleanup() {
  if [ -z "${KEEP:-}" ]; then
    docker rm -f "$DB_CONTAINER" "$MOCK_HOST" >/dev/null 2>&1 || true
    docker network rm "$NETWORK" >/dev/null 2>&1 || true
  fi
}
trap cleanup EXIT

if [ -z "${SKIP_BUILD:-}" ]; then
  cargo component build --release --target wasm32-unknown-unknown
fi
WASM=target/wasm32-unknown-unknown/release/cloudinary_fdw.wasm

docker rm -f "$DB_CONTAINER" "$MOCK_HOST" >/dev/null 2>&1 || true
docker network create "$NETWORK" >/dev/null 2>&1 || true

docker run -d --name "$MOCK_HOST" --network "$NETWORK" -p 18080:8080 \
  -v "$PWD/tests/mock:/mock:ro" python:3.12-alpine python /mock/server.py 8080 >/dev/null
docker run -d --name "$DB_CONTAINER" --network "$NETWORK" \
  -e POSTGRES_PASSWORD=postgres "$PG_IMAGE" >/dev/null

echo "waiting for postgres..."
# the image restarts postgres once after its init scripts, so wait for
# three consecutive successful connections rather than the first
ready=0
for _ in $(seq 1 90); do
  if docker exec "$DB_CONTAINER" psql -U supabase_admin -d postgres -c 'select 1' >/dev/null 2>&1; then
    ready=$((ready + 1))
    [ "$ready" -ge 3 ] && break
  else
    ready=0
  fi
  sleep 2
done
[ "$ready" -ge 3 ] || { echo "postgres did not become ready"; exit 1; }
for _ in $(seq 1 30); do
  curl -sf "$MOCK_URL/__requests" >/dev/null && break
  sleep 1
done

docker cp "$WASM" "$DB_CONTAINER":/cloudinary_fdw.wasm
docker exec -u root "$DB_CONTAINER" chmod 644 /cloudinary_fdw.wasm

python3 tests/integration_test.py "$@"
