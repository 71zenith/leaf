#!/usr/bin/env bash
# The pre-commit gate: formatting, lints, tests. Must pass before every
# commit. Pass --release to also build the release binary afterwards.
set -euo pipefail
cd "$(dirname "$0")/.."

cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo check --workspace --no-default-features
cargo check -p leaf-ui --features qa-harness

if [[ "${1:-}" == "--release" ]]; then
    cargo build --release
fi
echo "check: OK"
