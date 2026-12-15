#!/bin/bash
# Build the wasm package and copy it into the local Supabase db container
# (`supabase start` must be running). Then create a server with:
#
#   fdw_package_url 'file:///cloudinary_fdw.wasm',
#   fdw_package_name 'cloudinary:cloudinary-fdw',
#   fdw_package_version '0.1.0',

set -euxo pipefail

# build wasm fdw package
cargo component build --release --target wasm32-unknown-unknown

# set wasm file permission and copy it into supabase db container
chmod +r target/wasm32-unknown-unknown/release/*.wasm
db_container=`docker ps --format "{{.Names}}" | grep supabase_db_`
docker cp target/wasm32-unknown-unknown/release/*.wasm ${db_container}:/
