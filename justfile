# Run with `just <recipe>` (inside `nix develop` or via `direnv`).

default:
    @just --list

# Format, clippy (-D warnings), tests, and feature matrix checks
check:
    nix develop --command bash scripts/check.sh

# Format all crates
fmt:
    nix develop --command cargo fmt --all

# Check, build thin-LTO stripped release binary incrementally, and prune old artifacts
release:
    nix develop --command bash scripts/release.sh

# Install release binary, desktop entry, and icon to ~/.local
install:
    bash scripts/install.sh

# Cap target/ at 4GB by pruning oldest unused artifacts (keeps hot incremental cache)
sweep:
    nix develop --command cargo sweep --maxsize 4GB

# Remove build artifacts
clean:
    nix develop --command cargo clean

# Run deterministic IPC / --remote / --mcp E2E smoke test against the release binary
e2e:
    python3 scripts/e2e.py
