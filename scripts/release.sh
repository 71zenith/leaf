#!/usr/bin/env bash
# Run the full check gate and produce an optimized release binary incrementally.
# Pass --clean for a full clean rebuild and target/debug removal, or
# --keep-debug to skip pruning stale debug artifacts.
set -euo pipefail
cd "$(dirname "$0")/.."

CLEAN=0
KEEP_DEBUG=0
for arg in "$@"; do
    case "$arg" in
        --clean) CLEAN=1 ;;
        --keep-debug) KEEP_DEBUG=1 ;;
        *)
            echo "usage: $0 [--clean] [--keep-debug]" >&2
            exit 2
            ;;
    esac
done

if [[ "$CLEAN" -eq 1 ]]; then
    cargo clean
fi

bash scripts/check.sh --release

if [[ "$CLEAN" -eq 1 && "$KEEP_DEBUG" -eq 0 ]]; then
    rm -rf target/debug
elif [[ "$KEEP_DEBUG" -eq 0 ]] && command -v cargo-sweep >/dev/null 2>&1; then
    cargo sweep --maxsize 4GB
fi

echo "binary: target/release/leaf ($(du -sh target/release/leaf | cut -f1))"
echo "target: $(du -sh target | cut -f1)"
