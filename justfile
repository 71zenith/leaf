# Run with `just <recipe>` (inside `nix develop` or via `direnv`).

default:
    @just --list

# Format, clippy (-D warnings), tests, and feature matrix checks
check:
    nix develop --command bash scripts/check.sh

# Format all crates
fmt:
    nix develop --command cargo fmt --all

# Clean, verify, build thin-LTO stripped release binary, and prune debug
release:
    nix develop --command bash scripts/release.sh

# Install release binary, desktop entry, and icon to ~/.local
install:
    bash scripts/install.sh

# Remove build artifacts
clean:
    nix develop --command cargo clean

# Run deterministic IPC / --remote / --mcp E2E smoke test against the release binary
e2e:
    python3 scripts/e2e.py

# Capture a QA harness screenshot (usage: just smoke path/to/doc.pdf out.png)
smoke file out="/tmp/leaf-smoke.png":
    LEAF_SCREENSHOT_AFTER_MS="1500:{{out}}" nix develop --command cargo run --features qa-harness -- "{{file}}"
