#!/usr/bin/env bash
# The pre-commit gate: formatting, lints, tests. Must pass before every
# commit. Pass --release to also build the release binary afterwards, or
# --fast to skip the --no-default-features matrix check during iteration.
set -euo pipefail
cd "$(dirname "$0")/.."

FAST=0
RELEASE=0
for arg in "$@"; do
    case "$arg" in
        --fast) FAST=1 ;;
        --release) RELEASE=1 ;;
        *)
            echo "usage: $0 [--fast] [--release]" >&2
            exit 2
            ;;
    esac
done

cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
if [[ "$FAST" -eq 0 ]]; then
    cargo check --workspace --no-default-features
fi

if [[ "$RELEASE" -eq 1 ]]; then
    cargo build --release
fi
echo "check: OK"
