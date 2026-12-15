#!/bin/bash
# Live smoke test against a dedicated sandbox Cloudinary cloud, using a
# released, checksum-verified package and a Vault-stored secret.
#
# The sandbox cloud must contain a folder named $SMOKE_FOLDER (default
# `fdw-smoke`) holding exactly $SMOKE_ASSET_COUNT image assets.
#
# Required environment:
#   DATABASE_URL            Postgres with the wrappers extension (e.g. a Supabase branch)
#   CLOUDINARY_CLOUD_NAME   sandbox cloud
#   CLOUDINARY_API_KEY      read by smoke.sql from the environment (\getenv)
#   CLOUDINARY_API_SECRET   read by smoke.sql from the environment (\getenv) and
#                           stored in Vault, never in server options
#   FDW_PACKAGE_URL         release URL of cloudinary_fdw.wasm
#   FDW_PACKAGE_VERSION     e.g. 0.1.0
#   FDW_PACKAGE_CHECKSUM    sha256 from the release
#   SMOKE_ASSET_COUNT       number of assets in the smoke folder
# Optional:
#   SMOKE_FOLDER            default fdw-smoke
#
# Requires psql 15 or later (for \getenv). The API key and secret are passed
# to psql through the environment, not on its command line, so they do not
# show up in the process list. Do not run this script with `bash -x`.

set -euo pipefail
set +x # never trace: the commands below expand credentials
cd "$(dirname "$0")"

: "${DATABASE_URL:?}" "${CLOUDINARY_CLOUD_NAME:?}" "${CLOUDINARY_API_KEY:?}"
: "${CLOUDINARY_API_SECRET:?}" "${FDW_PACKAGE_URL:?}" "${FDW_PACKAGE_VERSION:?}"
: "${FDW_PACKAGE_CHECKSUM:?}" "${SMOKE_ASSET_COUNT:?}"

psql_major=$(psql -X --version | sed -E 's/^[^0-9]*([0-9]+).*/\1/')
if [ "${psql_major:-0}" -lt 15 ]; then
  echo "run_smoke.sh needs psql 15 or later (\\getenv); found: $(psql -X --version)" >&2
  exit 1
fi

export CLOUDINARY_API_KEY CLOUDINARY_API_SECRET

psql "$DATABASE_URL" -X -v ON_ERROR_STOP=1 \
  -v cloud_name="$CLOUDINARY_CLOUD_NAME" \
  -v package_url="$FDW_PACKAGE_URL" \
  -v package_version="$FDW_PACKAGE_VERSION" \
  -v package_checksum="$FDW_PACKAGE_CHECKSUM" \
  -v smoke_folder="${SMOKE_FOLDER:-fdw-smoke}" \
  -v smoke_count="$SMOKE_ASSET_COUNT" \
  -f smoke.sql

echo "smoke test passed"
