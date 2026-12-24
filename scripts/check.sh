#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."

cargo fmt --all -- --check
if [[ $(uname -s) == Linux ]]; then
  cargo clippy --locked --all-targets -- -D warnings
  cargo test --locked -- --test-threads=1
else
  cargo clippy --locked --lib -- -D warnings
  cargo test --locked --lib
fi
