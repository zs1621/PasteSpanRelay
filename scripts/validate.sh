#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."

if ! command -v cargo >/dev/null 2>&1; then
  echo "ERROR: cargo is not installed; Rust tests/build were not verified locally." >&2
  echo "Use Rust 1.99.1 (e.g. in CI or Docker) and run: cargo test --all-targets && cargo build --release --locked" >&2
  exit 2
fi

echo "== cargo version =="
cargo --version
rustc --version

echo "== format check =="
if cargo fmt --version >/dev/null 2>&1; then
  cargo fmt --all -- --check
else
  echo "rustfmt unavailable; skipping format check"
fi

echo "== tests =="
cargo test --all-targets --locked

echo "== release build =="
cargo build --release --locked

echo "== example config =="
./target/release/pastespan-relay check-config --config config/relay.example.toml

echo "relay validation passed"
