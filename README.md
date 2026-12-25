# leaf

<p align="center">
  <img src="assets/leaf.svg" width="72" alt="leaf icon" />
</p>

<p align="center">
  <a href="https://github.com/71zenith/leaf/actions/workflows/ci.yml"><img src="https://github.com/71zenith/leaf/actions/workflows/ci.yml/badge.svg" alt="CI" /></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-c46b6b?style=flat-square" alt="License: MIT" /></a>
  <img src="https://img.shields.io/badge/version-0.9.0-6c95b8?style=flat-square" alt="Version: 0.9.0" />
  <img src="https://img.shields.io/badge/platform-Linux%20%2F%20Wayland-7ea883?style=flat-square" alt="Platform: Linux / Wayland" />
</p>

A fast, minimal, keyboard-first Linux reader for **PDF**, **EPUB**, and **`.cbz`** comics — built on safe Rust `mupdf` with a custom `wgpu` shader viewport, Base16 monochrome UI, and offline ONNX text-to-speech.

<p align="center">
  <img src="assets/showcase.png" alt="leaf screenshot" width="100%" />
</p>

## Highlights

- **Custom `wgpu` viewport**: crisp HiDPI tiled rendering, continuous & paged modes, dual spreads with cover offset, RTL reading, smart margin crop, and Dark/Sepia shaders that **automatically preserve embedded images** in both the viewport and magnifier lens.
- **Encrypted PDFs**: masked password prompt on open with wrong-password retry; passwords stay in memory for the session and are never written to disk.
- **Modal, command-first workflow**: every keybinding, chord, picker action, and Ex command (`:`) dispatches the same registered dot-namespaced commands. `SPC` is the leader with a passive `which-key` popup.
- **Visual mode & annotations**: char/line selection, text objects (`is`/`as`, `i"`/`a"`, `i(`/`a(`, `i[`/`a[`, `i{`/`a{`), marks (`m<a-z>` / `'<a-z>`), multi-color highlights (`SPC h a/c/d/e`) with SQLite persistence and Markdown export, and unified annotations picker (`SPC b`).
- **Reading sessions & workspaces**: focus timer with stats and statusline indicator (`SPC e s/p/i`), plus SQLite-backed named workspaces (`SPC w n` / `SPC w l`) storing split layout, open files, and page positions.
- **Page map & navigation**: responsive full-viewport thumbnail page map (`SPC p`), incremental NFD/cross-page search, case-mode cycling (`SPC s c`), whole-word toggle (`SPC s w`), `%` percentage jumps, TOC picker (`SPC t t`), keymaps picker (`SPC k`), on-canvas link hints (`f`/`F`), and jumplist (`C-o`/`C-i`).
- **Offline Pocket TTS** *(default-on `tts` feature)*: INT8 ONNX synthesis (`$XDG_DATA_HOME/leaf/tts/`) with lookahead prefetch, pitch-preserving WSOLA speed (`0.5–2.0×`), per-book resume (`SPC a g`), chapter stop (`SPC a c`), sleep timer (`SPC a t`), offline WAV export (`SPC a w`), paragraph skip (`SPC a j` / `SPC a k`), and automatic header/footer/page-number skipping.
- **Yomitan dictionaries & OCR pipes**: shift-hover/lookup (`K`), OCR region pipes (`SPC o o`), and direct OCR-to-dictionary lookup (`SPC o d`).
- **Unified Library & remote URLs**: Calibre-backed grid/list browser (`SPC f l`, searchable via `SPC f s` or `/` with structured filter tokens and `f` link-hint open), plus direct `http://`/`https://` URL opening.

## Quickstart

### Nix (recommended)

```sh
nix run github:71zenith/leaf -- [OPTIONS] [path ...]
```

### NixOS

```nix
# flake.nix inputs:
leaf.url = "github:71zenith/leaf";

# configuration.nix:
environment.systemPackages = [
  inputs.leaf.packages.${pkgs.system}.default
];
```

### Build from source

```sh
nix develop                                   # or direnv allow
cargo build --release                         # thin LTO, stripped, opt-level 3
./target/release/leaf --print-default-config > ~/.config/leaf/config.toml
./target/release/leaf [OPTIONS] [path ...]
bash scripts/install.sh                       # install binary, .desktop, and icons to ~/.local
```

With no file arguments, `leaf` opens the Welcome screen (`SPC f f` opens a file dialog, `:open <path>` opens a path). Pass `--no-default-features` to omit the optional Pocket TTS (`ort`/`rodio`) backend.

Run `leaf --help` for flags: `--config`, `--no-config`, `--page`, `--library`, `--zen`, `--log-level`, `--log-stderr`.

## Keybindings

All defaults and tunables live in [`defaults/config.toml`](defaults/config.toml). Place overrides in `~/.config/leaf/config.toml`.

| Action | Default | Command |
| :--- | :--- | :--- |
| Command palette / Ex / Keymaps | `SPC SPC` / `:` / `SPC k` | `picker.commands` / `picker.ex` / `picker.keymaps` |
| Open file / Library / Search library / Buffers | `SPC f f` / `SPC f l` / `SPC f s` / `SPC ,` | `file.open_dialog` / `library.open` / `library.search` / `picker.buffers` |
| Copy path / Reveal folder | `SPC f y` / `SPC f o` | `file.copy_path` / `file.reveal` |
| Page map / TOC / Link hints | `SPC p` / `SPC t t` / `f` `F` | `view.page_map` / `picker.toc` / `link.follow` `link.peek` |
| Search / Case / Whole word / Clear | `/` / `SPC s c` / `SPC s w` / `SPC s x` | `picker.search` / `search.*` |
| Percent jump / Chapters | `<count>%` / `] ]` `[ [` | `nav.goto_percent` / `nav.next_chapter` |
| Split / Swap / Sync | `SPC w v` / `x` / `s` | `pane.*` |
| Save / Load workspace | `SPC w n` / `SPC w l` | `workspace.save` / `picker.workspaces` |
| Reading session toggle / pause / stats | `SPC e s` / `p` / `i` | `session.*` |
| Shader / Preserve images / Quick settings | `SPC t d` / `SPC t i` / `SPC t q` | `view.*` |
| Header / Statusline / Progress bar / Zen | `SPC t h` / `b` / `g` / `z` | `view.toggle_*` |
| Highlight add / cycle / remove / export | `SPC h a` / `c` / `d` / `e` | `highlight.*` |
| Annotations picker | `SPC b` | `picker.annotations` |
| TTS toggle / Selection / Para skip / Export / Sleep | `SPC a a` / `r` / `j` `k` / `w` / `t` | `tts.*` |
| Dictionary / OCR / OCR → dict | `K` / `SPC o o` / `SPC o d` | `dict.lookup` / `pipe.ocr` / `dict.ocr` |

## Development

Crates:
- `leaf-core`: document engine, layout, search, persistence, TTS, and command system (zero UI dependencies).
- `leaf-ui`: `iced` frontend and custom `wgpu` viewport.

See [`AGENTS.md`](AGENTS.md), [`CONTRIBUTING.md`](CONTRIBUTING.md), [`GLOSSARY.md`](GLOSSARY.md), and [`CHANGELOG.md`](CHANGELOG.md).

```sh
just check                                             # fmt + clippy -D warnings + tests + feature matrix
just release                                           # clean + check + thin-LTO release + prune debug
just install                                           # install release binary, .desktop, and icon
```

## License

MIT — see [`LICENSE`](LICENSE).
