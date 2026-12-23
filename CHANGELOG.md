# Changelog

All notable changes to `leaf` are documented in this file.
Format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and versions follow [Semantic Versioning](https://semver.org/).

## [0.7.0] - 2026-12-23

### Added
- **Reading sessions** (`session.start`, `session.toggle`, `session.stop`, `session.stats`, `SPC e s/x/i`): focus timer with countdown or stopwatch, unique pages visited, reading pace, summary float, live `SESS` statusline badge, and `[general] auto_start_session`.
- **Desktop & repo polish**: `assets/leaf.svg` (`base08` icon), `assets/leaf.desktop`, `assets/showcase.png`, `scripts/install.sh`, `justfile`, `.github/workflows/release.yml`, issue templates, `.gitattributes`, `CONTRIBUTING.md`, `flake.nix` `packages.default`/`apps.default`, and `Cargo.toml` metadata.
- **Smart document diff** (`diff.toggle`, `diff.next`, `diff.prev`, `SPC t v`, `] d` / `[ d`): side-by-side line diff overlays in Dual Split.
- **Persistent workspaces** (`workspace.save`, `workspace.load`, `workspace.delete`, `picker.workspaces`, `SPC w l` / `SPC w n`): SQLite-backed named layouts storing split state, active pane, documents, and pages.
- **Multi-color highlights** (`SPC h 1..5`, `SPC h c`, `picker.highlights`, `SPC h h`): Base16 accent colors (`yellow`, `green`, `blue`, `red`, `purple`), color cycling, configurable `[view] highlight_color`, and highlights-only picker.
- **Search & navigation upgrades** (`search.toggle_case`, `search.toggle_whole_word`, `nav.goto_percent`, `SPC s c/w/x`, `%`): smart/sensitive/insensitive cycling, whole-word matching (`[search] whole_word`), and percentage jumps with `<count>%` support.
- **Visual text objects & marks**: sentence (`is`/`as`), delimited (`i"`/`a"`, `i'`/`a'`, `i(`/`)`/`a(`/`)`, `i[`/`]`/`a[`/`]`, `i{`/`}`/`a{`/`}`), and mark registers (`m<a-z>`, `'<a-z>`, `` `<a-z> ``) inside Visual mode.
- **Yomitan + OCR combo** (`dict.ocr`, `SPC d o`): crop a region, run `[dict] ocr_pipe`, and open the Yomitan dictionary float on the recognized text.
- **Image preservation in Dark/Sepia mode** (`[view] preserve_images = true`, `view.toggle_preserve_images`, `SPC t i`): keeps embedded images uninverted in both the viewport and the magnifier lens.
- **TTS listening upgrades**: persistent `rodio::OutputStream`, configurable lookahead prefetch (`[tts] prefetch_sentences`), clause splitting (`[tts] clause_split_chars`), shorter inter-sentence pause (`[tts] pause_ms`), 5ms edge fades, click-to-jump follow-along, and paragraph skip (`SPC a }` / `SPC a {`).
- **UX polish**: chrome toggles (`SPC t h/b/g`), `file.copy_path` (`SPC f y`), `file.reveal` (`SPC f o`), Ex aliases (`noh`, `session`, `timer`, `ws`, `wssave`, `wsload`, `wsdel`, `diff`, `percent`), `which-key` descriptions, and **Preserve images** / **Document diff** rows in the quick-settings menu.
- **Release tooling**: `scripts/release.sh` and maximum-optimization release profile (`opt-level = 3`, `lto = "fat"`, `codegen-units = 1`, `panic = "abort"`, `strip = "symbols"`).

### Changed
- Default UI font now uses the system monospace font (`Family::Monospace`) instead of bundled `DejaVu Sans Mono` binaries.
- Performance: dynamic GPU uniform buffer offsets, texture pooling, `O(log N)` LRU/`TileCache` eviction, `O(1)` EPUB detection with worker-0 affinity, SQLite EPUB layout cache, font pre-warming, active-page-first search with haystack cache, `Arc<PageTextData>`, and single-pass CBZ central-directory parsing.
- Worker pool extracts image bounding boxes for both visible and prefetched PDF/EPUB pages; `image_cache` raised from 64 to 256 entries.

### Removed
- Removed `ShaderMode::Dim` in favor of `None` / `Dark` / `Sepia`.

### Fixed
- Auto-exempt embedded images in Dark/Sepia mode on first display, scroll, shader toggle, and inside the magnifier lens (previously required pressing `f`).
- Comprehensive audit fixes for indexing/panic guards across search, visual mode, pickers, link hints, TTS, dictionary lookup, SQLite persistence, and viewport rendering.

## [0.6.0] - 2026-12-22

### Changed
- Optimized EPUB/PDF/CBZ pipelines and consolidated constants, font size groups, pickers, floats, and selection helpers.

### Fixed
- Fixed instant CLI open crashes, extreme zoom-out crashes, picker edge cases, and font loading bugs.

## [0.5.0] - 2026-12-22

### Added
- Persistent highlights with notes, annotations picker, and Markdown export (`SPC h`).
- Smart margin crop (`SPC t c`) and synchronized dual-pane scrolling (`SPC w s`).
- Structured Library filter tokens (`author`, `series`, `fmt`, `status`).
- Background CLI file buffers and opt-in session restore (`[general] restore_session`).
- TTS sentence lookahead prefetch and `tts.read_selection` (`SPC a r`).

### Fixed
- Split TTS headlines from body blocks and honored `one_shot` stepping.
- Rolled back failed SQLite transactions and expanded tilde in rule globs.
- Fixed `1gg` count handling, linewise visual rects, float line bounds, and unchecked indexing.
- Fixed `which-key` width, `C-BS` picker binding, and `SPC a =` speed-up binding.

## [0.4.0] - 2026-12-21

### Added
- Live offline Pocket TTS ONNX reader (`SPC a`) with sentence highlighting, WSOLA speed (`0.5–2.0×`), volume control, and automatic header/footer/page-number skipping.
- CLI flags (`--config`, `--no-config`, `--page`, `--library`, `--zen`, `--log-level`, `--log-stderr`).
- Feature matrix checking for `--no-default-features` and `qa-harness` in `scripts/check.sh`.

### Changed
- Aligned UI and Library spacing, 1px hairlines, and Base16 selection tokens.
- Extracted Ex-command completion (`picker/ex.rs`), `wgpu` pipeline, link hints, and bookmarks into focused modules.

### Fixed
- Engine now owns picker query cursor so `C-w` deletes at the cursor position.
- Kept search query clean when starting search with no open buffer.
- Invalidated staged page signatures on tile eviction and allowed mode keymaps to unbind global bindings.

## [0.3.0] - 2026-12-20

### Added
- Single `EngineEffect` queue (`pending_effects`), surface-derived `InputMode`/`OverlayTier`, and documented `Esc` unwind ladder.
- `AppState::with_parts` test seams (`Clock`, `TileRequests`, `Option<StoreHandle>`).
- `RenderTracker` for worker deduplication and failure backoff.
- Core-owned pane rectangles (`SplitLayout::pane_rects`), picker actions as registered commands, and cache-owned tile residency.

### Changed
- Consolidated viewport sync, pointer release, library filter, float, and wheel routing into `leaf-core`.
- Standardized naming across internal engine, store, and UI modules.

## [0.2.0] - 2026-12-18

### Added
- SQLite store schema v3.
- Shared `[keymap.global]` layer, configurable `[keymap.picker]`, and customizable welcome screen.
- `[epub] font_family` override and master `[epub] enabled` gate.
- `[general] toast_position`, `which_key_hide_delay_ms`, visual remaps, and configurable float sizes.
- `sys.pipe` selection piping and contextual picker labels.

### Changed
- Single-sourced defaults in embedded `defaults/config.toml`.
- Added workspace lints, `rustfmt.toml`, `clippy.toml`, `.editorconfig`, and `scripts/check.sh`.
- Split oversized UI and engine modules (`app/`, `buffer/fonts.rs`, `engine/visual/`, `pointer/extract.rs`, `store/schema.rs`).

## [0.1.0] - 2026-12-15

### Added
- Initial `leaf` Linux reader for PDF, EPUB, and `.cbz` comics built on safe Rust `mupdf` with a custom `wgpu` shader viewport.
- Display-list tile rendering, lazy page measurement, and cookie-cancellable worker pool.
- Keyboard visual mode, NFD/cross-page search, cross-page mouse selection with edge auto-scroll, and `app.version`.
- Library and Welcome pseudo-buffers, minimal reading analytics, and header quick-settings menu.
- Keymap shadowing warnings and CJK font fallback ranking.
