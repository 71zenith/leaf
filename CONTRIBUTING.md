# Contributing to leaf

Thanks for contributing! `leaf` uses a Nix devshell for reproducible builds and native dependencies (`mupdf`, `wgpu`, `wayland`, `onnxruntime`, `alsa-lib`).

## Setup

```sh
nix develop   # or `direnv allow`
```

## Workflow

1. Follow the invariants and code standards in [`AGENTS.md`](AGENTS.md) and canonical terms in [`GLOSSARY.md`](GLOSSARY.md).
2. Keep changes focused and add unit tests or cross-boundary tests in `crates/leaf-core/tests/contracts.rs`.
3. Run the verification gate before opening a PR:
   ```sh
   nix develop --command cargo fmt --all
   nix develop --command bash scripts/check.sh
   nix develop --command bash scripts/release.sh   # clean + check + fat-LTO release
   ```
4. For UI-visible changes, attach a screenshot captured with the `qa-harness` feature (`LEAF_BOOT_COMMANDS` / `LEAF_SCREENSHOT_AFTER_MS`).

## Commits

Use short Conventional Commits (`type(scope): summary`, imperative):
- `feat(scope): ...`
- `fix(scope): ...`
- `perf(scope): ...`
- `refactor(scope): ...`
- `docs: ...`
- `chore(release): ...`

Update [`CHANGELOG.md`](CHANGELOG.md) for user-visible releases.
