# leaf

A fast, minimal, keyboard-first Linux reader for **PDF**, **EPUB**, and **`.cbz`** comics — built on safe Rust `mupdf` with a custom `wgpu` shader viewport, Base16 monochrome UI, and offline ONNX text-to-speech.

## Highlights

- **Custom `wgpu` viewport**: crisp HiDPI tiled rendering, continuous & paged modes, dual spreads with cover offset, RTL reading, smart margin crop, and Dark/Sepia shaders that **automatically preserve embedded images** in both the viewport and magnifier lens.
- **Modal, command-first workflow**: every keybinding, chord, picker action, and Ex command (`:`) dispatches the same registered dot-namespaced commands. `SPC` is the leader with a passive `which-key` popup.
- **Visual mode & annotations**: char/line selection, text objects (`is`/`as`, `i"`/`a"`, `i(`/`a(`, `i[`/`a[`, `i{`/`a{`), marks (`m<a-z>` / `'<a-z>`), multi-color highlights (`SPC h 1..5`) with notes, highlights-only picker (`SPC h f`), and Markdown export.
- **Reading sessions & workspaces**: focus timer with stats and statusline indicator (`SPC S s/i/x`), plus SQLite-backed named workspaces (`SPC w S` / `SPC w l`) storing split layout, open files, and page positions.
- **Smart document diff**: side-by-side line diff overlays in Dual Split (`SPC t D`, `] d` / `[ d`).
- **Search & navigation**: incremental NFD/cross-page search, case-mode cycling (`SPC s c`), whole-word toggle (`SPC s w`), `%` percentage jumps, TOC picker (`SPC t t`), on-canvas link hints (`f`/`F`), and jumplist (`C-o`/`C-i`).
- **Offline Pocket TTS** *(default-on `tts` feature)*: INT8 ONNX synthesis (`$XDG_DATA_HOME/leaf/tts/`) with lookahead prefetch, clause splitting for instant start on long sentences, pitch-preserving WSOLA speed (`0.5–2.0×`), click-to-jump follow-along, paragraph skip (`SPC a }` / `{`), and automatic header/footer/page-number skipping.
- **Yomitan dictionaries & OCR pipes**: shift-hover/lookup (`K`), OCR region pipes (`SPC o`), and direct OCR-to-dictionary lookup (`SPC d o`).
- **Unified Library**: Calibre-backed grid/list browser (`SPC f l`) with structured filter tokens (`author:`, `series:`, `fmt:`, `status:`).

## Quickstart

```sh
nix develop                                   # or direnv allow
cargo build --release                         # fat LTO, stripped, opt-level 3
./target/release/leaf [OPTIONS] [path ...]
```

With no file arguments, `leaf` opens the Welcome screen (`SPC f f` opens a file dialog, `:open <path>` opens a path). Pass `--no-default-features` to omit the optional Pocket TTS (`ort`/`rodio`) backend.

Run `leaf --help` for flags: `--config`, `--no-config`, `--page`, `--library`, `--zen`, `--log-level`, `--log-stderr`.

## Keybindings

All defaults and tunables live in [`defaults/config.toml`](defaults/config.toml). Place overrides in `~/.config/leaf/config.toml`.

| Action | Default | Command |
| :--- | :--- | :--- |
| Command palette / Ex | `SPC SPC` / `:` | `picker.commands` / `picker.ex` |
| Open file / Library / Buffers | `SPC f f` / `SPC f l` / `SPC ,` | `file.open_dialog` / `library.open` / `picker.buffers` |
| Copy path / Reveal folder | `SPC f y` / `SPC f o` | `file.copy_path` / `file.reveal` |
| Search / Case / Whole word / Clear | `/` / `SPC s c` / `SPC s w` / `SPC s x` | `picker.search` / `search.*` |
| Percent jump / Chapters | `<count>%` / `] ]` `[ [` | `nav.goto_percent` / `nav.next_chapter` |
| Split / Swap / Sync / Diff | `SPC w v` / `x` / `s` / `SPC t D` | `pane.*` / `diff.toggle` |
| Save / Load workspace | `SPC w S` / `SPC w l` | `workspace.save` / `picker.workspaces` |
| Reading session toggle / stats / stop | `SPC S s` / `i` / `x` | `session.*` |
| Shader / Preserve images / Quick settings | `SPC t d` / `SPC t i` / `SPC t q` | `view.*` |
| Header / Statusline / Progress bar / Zen | `SPC t h` / `b` / `g` / `z` | `view.toggle_*` |
| Highlight / Color 1–5 / Cycle / Export | `SPC h a` / `1..5` / `c` / `e` | `highlight.*` |
| Annotations / Highlights picker | `SPC b` / `SPC h f` | `picker.annotations` / `picker.highlights` |
| TTS toggle / Selection / Para skip | `SPC a a` / `r` / `}` `{` | `tts.*` |
| Dictionary / OCR / OCR → dict | `K` / `SPC o` / `SPC d o` | `dict.lookup` / `pipe.ocr` / `dict.ocr` |

## Development

Crates:
- `leaf-core`: document engine, layout, search, persistence, TTS, and command system (zero UI dependencies).
- `leaf-ui`: `iced` frontend and custom `wgpu` viewport.

See [`AGENTS.md`](AGENTS.md), [`GLOSSARY.md`](GLOSSARY.md), and [`CHANGELOG.md`](CHANGELOG.md).

```sh
nix develop --command bash scripts/check.sh            # fmt + clippy -D warnings + tests + feature matrix
nix develop --command bash scripts/check.sh --release  # + optimized release build
nix develop --command bash scripts/release.sh          # clean + check + fat-LTO release + prune debug
```

## License

MIT — see [`LICENSE`](LICENSE).
