# Contributing

## Build and test

Requires Rust stable, `cargo-component` 0.21.1 and Docker.

```bash
rustup target add wasm32-unknown-unknown
cargo install --locked cargo-component --version 0.21.1

cargo test                                                       # unit tests (native)
cargo component build --release --target wasm32-unknown-unknown  # build the Wasm package
tests/run_integration.sh                                         # integration + acceptance tests
```

See [README.md](README.md) for test options and local Supabase setup.

## Before opening a pull request

- `cargo fmt --check` and `cargo clippy --all-targets -- -D warnings` must pass.
- Changes in behaviour need tests: unit tests for the pure modules, integration or acceptance tests for anything that changes rows returned or requests sent.
- Never commit credentials: no API keys, secrets or cloud names from real accounts in code, fixtures, SQL or logs.

## Security issues

Do not open public issues for security problems. Follow [SECURITY.md](SECURITY.md).
