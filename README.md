# leaf

A minimal, keyboard-first reader for PDF, EPUB, and `.cbz` comics.
Built on MuPDF (safe Rust `mupdf` crate) with a custom `wgpu` shader
viewport. Linux only.

## Build & run

```sh
nix develop        # or direnv allow — provides the Rust toolchain/linkers
cargo build --release
./target/release/leaf [path ...]
```

Files opened on the command line appear in panes; with no files, leaf
starts on the welcome screen (`SPC f f` opens a file dialog, or use
`:open <path>` from the Ex prompt).

## Usage

Everything is a command: keys, the command palette (`SPC SPC`), and
Ex commands (`:`) all enqueue the same registered dot-namespaced
commands, so anything you can press you can also type and bind.
`defaults/config.toml` is the annotated reference for every option
and default keybinding; copy the sections you want to override into
`~/.config/leaf/config.toml` (deep-merged over the defaults, so
partial files are fine). Highlights:

- `SPC f l` library (calibre-backed when configured), `SPC b`
  bookmarks, `SPC t q` quick settings, `SPC t z` zen mode
- Visual mode (`v`/`V`) for char/line selection, `y` yanks to the
  clipboard; `SPC s y` replays the yank ring
- `/` search, `SPC o` OCR/image pipes via user-configured external
  argv programs (`[pipes.*]`, whole-token substitution only)
- EPUBs use fixed virtual pages with publisher CSS winning;
  `[epub] enabled/font_family/user_css/margin/...` tune the baseline

## Development

`AGENTS.md` holds the UI direction and the code standards every
change must meet. The pre-commit gate is:

```sh
./scripts/check.sh            # fmt --check + clippy -D warnings + tests
./scripts/check.sh --release  # + release build
```

Run it inside the nix devshell. Crates: `leaf-core` (engine, no UI
dependencies) and `leaf-ui` (iced/wgpu frontend).

## License

MIT — see `LICENSE`.
