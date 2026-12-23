#!/usr/bin/env bash
# Clean old build artifacts, run the full check gate, and produce an
# optimized release binary with a minimal target/ footprint.
set -euo pipefail
cd "$(dirname "$0")/.."

KEEP_DEBUG=0
if [[ "${1:-}" == "--keep-debug" ]]; then
    KEEP_DEBUG=1
fi

if [[ "$KEEP_DEBUG" -eq 0 ]]; then
    cargo clean
fi

bash scripts/check.sh --release

if [[ "$KEEP_DEBUG" -eq 0 ]]; then
    rm -rf target/debug
fi

echo "binary: target/release/leaf ($(du -sh target/release/leaf | cut -f1))"
echo "target: $(du -sh target | cut -f1)"
