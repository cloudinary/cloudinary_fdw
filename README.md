# cloudinary_fdw

A [Supabase Wrappers](https://github.com/supabase/wrappers) Wasm foreign data wrapper that exposes Cloudinary as Postgres foreign tables: assets, folders, structured metadata fields, tags, current and daily usage, configuration (upload presets and mappings, transformations, streaming profiles, webhook triggers), and each asset's derived files and backed-up versions. It supports `update` of asset tags, context and structured metadata.

User documentation, in fdw.dev catalog format: [docs/cloudinary.md](docs/cloudinary.md). A runnable walkthrough: [examples/demo.sql](examples/demo.sql).

## Layout

```
src/
  lib.rs         Guest impl: init, scans, modify, import_foreign_schema (wasm32 only)
  client.rs      HTTP via the host interface: auth, stats, rate-limit headers (wasm32 only)
  objects.rs     object registry: row keys, cursors, columns, nested field pointers
  expression.rs  quals/sorts -> Search API request (pure)
  plan.rs        quals -> GET requests for the other tables, responses -> rows (pure)
  mapping.rs     JSON -> cells, update rows -> form params (pure)
  paging.rs      lazy cursor paging and max_pages cap (pure)
  error.rs       status errors, rate limits, credential redaction (pure)
  config.rs      server option validation (pure)
tests/
  integration_test.py  integration tests: rows returned + exact requests sent
  run_integration.sh   builds, starts mock + Supabase Postgres in Docker, runs the tests
  mock/                mock Cloudinary API (stdlib Python) and fixtures
  sql/                 setup and acceptance SQL with expected output
  smoke/               live smoke test against a sandbox cloud
supabase-wrappers-wit/ Wrappers host WIT v0.2.0, from supabase/wrappers wasm-wrappers/wit/v2
```

The pure modules have no host imports and are unit-tested natively. The host-bound modules compile only for `wasm32`.

## Build and test

Requires Rust stable, `cargo-component` 0.21.1 and Docker.

```bash
rustup target add wasm32-unknown-unknown
cargo install --locked cargo-component --version 0.21.1

cargo test                                                       # unit tests (native)
cargo component build --release --target wasm32-unknown-unknown  # target/wasm32-unknown-unknown/release/cloudinary_fdw.wasm
tests/run_integration.sh                                         # integration + acceptance tests
```

`tests/run_integration.sh` takes test-name filters (`tests/run_integration.sh update`), `KEEP=1` to leave the containers running, and `UPDATE_EXPECTED=1` to rewrite `tests/sql/acceptance.out`.

For a local Supabase stack, run `supabase start`, then `./local-dev.sh` to build and copy the package into the db container, and create the server with `fdw_package_url 'file:///cloudinary_fdw.wasm'`.

The live smoke test needs a sandbox cloud with a `fdw-smoke` folder of known size; see the header of `tests/smoke/run_smoke.sh`.

## Release

Bump the version in `Cargo.toml` and `wit/world.wit`, then push a `v*` tag. `.github/workflows/release_wasm_fdw.yml` builds the package, publishes `cloudinary_fdw.wasm` and its SHA-256 on the GitHub release, and writes the Available Versions row for the docs into the release's `README.txt`.

## License

Apache-2.0; see [LICENSE](LICENSE) and [NOTICE](NOTICE).
