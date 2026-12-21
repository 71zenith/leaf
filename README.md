# leaf

A minimal, keyboard-first reader for PDF, EPUB, and `.cbz` comics built on MuPDF (safe Rust `mupdf` crate) with a custom `wgpu` shader viewport. Linux only.

## Build & run

```sh
nix develop        # or direnv allow — provides the Rust toolchain and native libs
cargo build --release
./target/release/leaf [OPTIONS] [path ...]
```

Files passed on the command line open in panes; with no arguments, `leaf` starts on the welcome screen (`SPC f f` opens a file dialog, or run `:open <path>` from the Ex prompt). Run `leaf --help` for flags (`--config`, `--no-config`, `--page`, `--library`, `--zen`, `--log-level`, `--log-stderr`). Pass `--no-default-features` to `cargo build` to omit the optional Pocket TTS (`ort`/`rodio`) backend.

## Usage

Keys, the command palette (`SPC SPC`), and Ex commands (`:`) all enqueue the same registered dot-namespaced commands, so anything you can press you can also type and bind. `defaults/config.toml` documents every option and default binding; copy overrides to `~/.config/leaf/config.toml` (deep-merged over defaults).

- `SPC f l` library (Calibre-backed when configured), `SPC b` bookmarks, `SPC t q` quick settings, `SPC t z` zen mode
- Visual mode (`v`/`V`) for char/line selection, `y` yanks to clipboard, `SPC s y` replays the yank ring
- `/` search, `SPC o` OCR/image pipes via external argv programs (`[pipes.*]`, whole-token substitution only)
- `SPC a` live offline TTS via Pocket TTS INT8 ONNX (`$XDG_DATA_HOME/leaf/tts/`), with `0.5–2.0×` speed, volume, and automatic header/footer/page-number skipping
- EPUBs render as fixed virtual pages where publisher CSS wins; tune the baseline under `[epub]`

## Development

Crates: `leaf-core` (engine, no UI dependencies) and `leaf-ui` (`iced`/`wgpu` frontend). See `AGENTS.md` for UI direction, invariants, and code standards, and `GLOSSARY.md` for domain terms.

Run the gate inside the nix devshell:

```sh
./scripts/check.sh            # fmt --check + clippy -D warnings + tests
./scripts/check.sh --release  # + release build
```

## License

MIT — see `LICENSE`.
