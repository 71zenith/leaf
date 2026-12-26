# Contributing to leaf

Thanks for contributing! `leaf` uses a Nix devshell for reproducible builds and native dependencies (`mupdf`, `wgpu`, `wayland`, `onnxruntime`, `alsa-lib`).

## Setup

```sh
nix develop   # or `direnv allow`
```

## Workflow

1. Follow the invariants and code standards in [`AGENTS.md`](AGENTS.md) and canonical terms in [`GLOSSARY.md`](GLOSSARY.md).
2. Keep changes focused and add thorough subsystem unit tests or cross-boundary tests in `crates/leaf-core/tests/contracts/`.
3. Log state transitions, IPC/worker activity, and recoverable errors with structured `tracing` (`--log-level`, `--log-stderr`, `$XDG_STATE_HOME/leaf/leaf.log`) — never `println!`/`eprintln!`, and never spawn external commands outside `pipe/mod.rs`.
4. Run the verification gate before opening a PR:
   ```sh
   nix develop --command cargo fmt --all
   nix develop --command bash scripts/check.sh --fast   # inner-loop check
   nix develop --command bash scripts/check.sh          # full pre-commit gate
   nix develop --command bash scripts/release.sh        # incremental release + 4GB target cap
   ```
5. For UI-visible changes, verify with `just e2e` or capture a screenshot via `--ipc` `render.screenshot`.

## Comments

Write for the next human. Explain *why*, never *what*, in one to three lines with one idea each.

- `///` states the contract and non-obvious invariants; `//` explains a local decision.
- Delete comments that restate the code, narrate history ("used to", "now"), or walk through the implementation. Git and [`CHANGELOG.md`](CHANGELOG.md) own history.
- Keep concrete facts only when they change a decision: units, limits, ordering, external format quirks.
- No commented-out code. `TODO`/`FIXME` must name the next concrete step.
- If a comment needs more than a short paragraph, move the detail into a doc, a test, or a better function name.

## Commits

Use short Conventional Commits (`type(scope): summary`, imperative):
- `feat(scope): ...`
- `fix(scope): ...`
- `perf(scope): ...`
- `refactor(scope): ...`
- `docs: ...`
- `chore(release): ...`

Update [`CHANGELOG.md`](CHANGELOG.md) for user-visible releases.
