# Changelog

All notable changes to `leaf` are documented in this file.
Format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and versions follow [Semantic Versioning](https://semver.org/).

## [Unreleased]

## [0.11.2] - 2026-12-30

### Fixed
- **Async EPUB reflow position**: preserve proportional reading position (`old_page_count` and per-pane anchors) when `WorkerEvent::ReloadVerified` applies an async EPUB reflow (e.g. `:set epub.font_size`).
- **SQLite transaction recovery**: roll back on failed `COMMIT` in `write_epub_layout` and `write_yank` so a transient commit error cannot wedge the reused SQLite writer connection.
- **Split-pane margin crop & OCR state**: derive `crop_margins` per pane (fixing dual-pane overrides and inactive-pane pointer/link-hint projection via `PaneProjection`); clear `pipe.region_output_override` when switching panes drops `RegionSelect`.

### Changed
- **Architecture & maintainability**: consolidated surface projection and invalidation (`engine/surface.rs`), unified modal picker key resolution (`keymap::resolve_picker_command`), unified visible-tile queries (`visible_tile_for`), typed MuPDF cookie cancellation (`CookieAbortHandle`) and `BufferManager::is_current`, moved all 22 Quick Settings rows and dispatch into `FloatPayload::SettingsMenu`, unified sync/async/password document open completion (`complete_document_open`), widened `TileRequests` to cover all worker jobs and `spawn_background`, moved `:set` parsing/clamping/help into `config::set` (with uniform `true|on|1|false|off|0` booleans), moved IPC `StateSnapshot` `window_size` and screenshot path confinement into `leaf-core::ipc::dispatch_rpc`, deepened `TtsState`, removed unused `pub` helpers, and split large command/worker dispatchers.

### Documentation
- Added [`docs/architecture.md`](docs/architecture.md), module-level `//!` overviews across core/UI modules, and user guides under `docs/`.

## [0.11.1] - 2026-12-29

### Security
- **IPC & download hardening**: expanded `UNSAFE_IPC_COMMANDS` (`pipe.ocr`, `dict.ocr`, `mode.region_select`, `file.reveal`, `tts.export`, `tts.download`, `dict.download`); propagated `ipc_block_unsafe` into `dispatch_pointer_rpc`, `launch_pipe`, and `open_remote_url`; bounded IPC/MCP lines to 1 MiB (`read_bounded_line`); capped concurrent IPC connections at 16; enforced `0700`/`0600` socket, XDG dir, and SQLite permissions with symlink and UID ownership checks; confined `render.screenshot` without `--ipc-allow-unsafe` to canonicalized temp/cache roots rejecting symlink ancestors; enforced HTTPS-only downloads with bounded redirect validation, DNS/IP SSRF blocking (private/loopback/link-local/CGNAT/ULA), `fsync`, and a `verify_file_blake3` helper.
- **Untrusted input caps**: streamed Yomitan ZIP JSON banks via `serde::de::Visitor` + `CappedReader` (64 MiB/bank, 1 GiB total), deduplicated ZIP entries by index, and counted all seen rows; rejected empty, `.`, `..`, `/`, `\`, and `\0` in `theme.name`; fixed `~//` override in `expand_tilde`; stripped `\r`/`\n` in EPUB CSS `font_family`; bounded cover image decoding with atomic writes; required canonicalized Calibre format paths.

### Fixed
- **Crash & concurrency safety**: guarded non-finite PDF/EPUB/CBZ dimensions, glyph quads, and image probe rects; checked `wgpu` `max_texture_dimension_2d` and validated RGBA slices before reusing/creating GPU textures; rejected zero/`> i32::MAX` dims in `save_rgba_png`; fixed `MagnifyState` ULP clamp and layout/split NaN guards; switched TTS `KvCache::new` and `window_tensor` to checked fallible allocation, made ORT env init retryable, capped plain-text TTS chunks at 600 chars, rejected non-finite SentencePiece scores, and tightened WAV RIFF caps; removed `.expect("visual")`/`.unwrap()` in `engine/visual.rs`; closed the `register_cookie` cancellation race and switched `abort_cookie_ptr` to `AtomicI32`; handled 256-entry `removed_buffers` ring wrap-around.
- **State, persistence & UI**: switched highlight IDs to 63-bit BLAKE3-derived IDs sorted by `(page, created_at, id)`; wrapped `write_epub_layout` and `write_yank` in explicit SQLite transactions and added `PRAGMA wal_checkpoint(TRUNCATE)` on shutdown; added `sync_all()` + atomic writes for PNG, WAV, cover, and `latest.sock` symlink; enabled `x11` feature on `iced`, queried initial window `scale_factor`, guarded concurrent file dialogs, and cached `cache_dir`; added sticky startup config error toasts, `Ctrl+A`/`Ctrl+E` + CJK cursor hit-testing in picker, preserved embedded images in `PdfLinkPeek`, drain-only GPU primitive on Home/Library/Welcome, smooth Page Map wheel scroll, pane-scoped Welcome actions, and empty-Library `"Open file…"` button; removed `"LAST"` prefix on Welcome resume row; silenced `panfrost`/`virtio`/`gfxstream` Vulkan ICD probing in `flake.nix`.
- **Release & packaging**: switched GitHub Release workflow to `ubuntu-22.04` native toolchain (no `/nix/store` ELF interpreter), restored `codegen-units = 1`, enabled `doCheck = true` and `cargo-audit`/`cargo-deny`/`cargo-fuzz` in `flake.nix`, added `deny.toml` and `fuzz/` targets, updated `scripts/install.sh` with Nix fallback, and bumped `base64` to `0.23` (removing the duplicate crate).

### Changed
- **Performance & architecture**: replaced 100ms signal polling with POSIX self-pipe (`SIGINT`/`SIGTERM`/`SIGHUP`); eliminated double font loads via `entry_from_loaded` and switched `ENTRY_DEDUPE` to `Weak`; added true LRU eviction to `WorkerDocs`; offloaded EPUB reflow (`reflow_open_epubs`), dict management, region-crop rasterization, and IPC screenshot PNG writes off the UI thread; cleared `texture_pool` in `ViewportPipeline::trim()` and coalesced evicted GPU uploads; migrated `dict/import.rs`, `tts/tokenizer.rs`, `tts/mod.rs`, `tts/pocket_model.rs`, and `store/mod.rs` to `LeafError`; decomposed `AppState` from 98 fields down to 34 subsystem fields.

## [0.11.0] - 2026-12-27

### Added
- **Auto-Scroll & Auto-Hide Cursor**: continuous auto-scroll (`view.toggle_auto_scroll`, `view.auto_scroll_faster`, `view.auto_scroll_slower`, `[view] auto_scroll_speed_px`) driven cleanly on Wayland, plus idle cursor hiding (`[general] auto_hide_cursor`, `cursor_hide_delay_ms`).
- **Configurable Page Map**: `[keymap.page_map]` bindings backed by registered `page_map.*` commands (count prefixes, listed in `SPC k`), plus `[page_map]` layout tunables `card_width`, `gap`, and `padding`.
- **TTS defaults**: `[tts] stop_at_chapter_end` and `default_sleep_minutes` (bare `tts.sleep` toggles a timer of that length).
- **Structured logging**: comprehensive `tracing` instrumentation across CLI, engine, workers, IPC, persistence, and UI with `--log-level` and `--log-stderr` (writing to `$XDG_STATE_HOME/leaf/leaf.log`).
- **Incremental build ergonomics**: `[profile.dev.package."*"] debug = 0`, `scripts/check.sh --fast`, incremental `scripts/release.sh` with `cargo-sweep --maxsize 4GB`, and `just sweep`.

### Changed
- **Zero external font subprocesses**: replaced `fc-match` and `fc-query` with in-process `font-kit` helpers (`font_family_from_bytes`, `resolve_system_monospace_font`); `pipe/mod.rs` is now the only `Command::new` call in the workspace.
- **Library reuse & module splits**: switched `ipc::encode_base64` to the `base64` crate; extracted `engine/config_reload.rs` and `store/queries.rs`.

### Fixed
- **PUA ligatures & character-level selection**: expanded Linux Libertine/Libertinus PUA ligatures (`Th`, `tt`, `ck`, `ch`, `ft`, `Qu`, `&`), small caps, and oldstyle digits during text extraction, splitting multi-letter ligature bboxes horizontally so selection, search, snippets, copy, dict, and TTS operate on individual letters.
- **Smart margin crop (`crop_margins`)**: fixed `[x0, y0, x1, y1]` vs `[u, v, w, h]` UV rect mismatch in the WGSL shader, preserved-image quads, and magnifier; remapped all pointer hit-testing, overlays, link hints, floats, and region select through `crop_uv`; extracted visible PDF page text on workers; queried the cropped zoom bucket; and preserved Light-mode paper placeholders.
- **Keyboard & navigation**: ignored bare modifier `KeyPressed` events (`Shift`/`Ctrl`/`Alt`) so counts (`5G`, `50%`), chords (`SPC w >`), and Visual operators (`fA`, `ya(`) aren't cleared; enabled zoomed vertical scrolling in `ScrollMode::Paged`; fixed continuous scroll page-boundary dead zones and narrow-row horizontal panning; fixed region-select edge overshoot; wired `:nav.goto` / `:g` to resolve PDF page labels; and carried CLI `--page` across encrypted PDF prompts.
- **Text, search, dict, TTS & highlights**: fixed Japanese/CJK unspaced dictionary prefix scanning, CJK line-wrap search/yank, CJK fallback font ranking, whole-word search after NFD combining marks, cross-page highlights & trailing-space false concat, `preserve_images` 1-bit `ImageMask` inversion, EPUB `#fragment` / `../` footnotes, TTS pause-vs-`SentenceFinished` stall, `one_shot` click-to-jump, and `e.g.`/`i.e.`/`Ph.D.,` sentence splitting.
- **UI, IPC, persistence & config**: closed `UNSAFE_IPC_COMMANDS` bypasses via Ex picker/`input.keys`, fixed IPC pointer `ctrl`/`alt` swap, added Ex argument quoting, fixed `[keymap.picker]` `{ unbind = true }`, Library grid subtitle clipping, custom `theme.font_path` & XDG theme picker, async password input focus, live-preview tile staging, Page Map resize/extreme-aspect/close cleanup, Focus session completion toast, `:set` view persistence, `:config.reload` resync, `library.delete_local` in-memory purge, workspace missing-file warnings, watcher rewatch reloads, and SQLite `user_version == 0` migrations.

## [0.10.0] - 2026-12-25

### Added
- **Unix-socket JSON-RPC IPC (`--ipc [PATH]`, `[general] ipc = false`)**: newline-delimited JSON-RPC 2.0 over a `0600` per-PID socket (`$XDG_RUNTIME_DIR/leaf/ipc-<pid>.sock` + `latest.sock` symlink) with stale-socket cleanup and automatic removal on exit. Supports `ping`, `state.snapshot` (mode, split, `render_idle`, live `window_size`, panes, buffer, library, page map, search, picker, float, toasts, TTS), `command.run`, `input.keys`, `input.pointer` (`move`, `down`, `up`, `click`, `drag`, `wheel`, `leave` with modifiers), `picker.query`, event-driven `render.wait_idle`, `render.screenshot`, and `app.quit`. Destructive/shell commands (`sys.pipe`, `library.delete_local`) are blocked unless `--ipc-allow-unsafe` is passed.
- **Stdio MCP server (`leaf --mcp`)**: lightweight MCP (`2024-11-05`) proxy over the IPC socket exposing `leaf_ping`, `leaf_get_state`, `leaf_run_command`, `leaf_send_keys`, `leaf_pointer`, `leaf_picker_query`, `leaf_wait_idle`, `leaf_screenshot` (returning inline base64 PNGs), and `leaf_quit`.
- **Remote CLI control (`leaf --remote <command> [args...]`)**: send registered commands to a running `leaf --ipc` instance from scripts, VimTeX, or Typst workflows.
- **Deterministic E2E smoke suite (`scripts/e2e.py`, `just e2e`)**: exercises MCP handshake, key chords, picker filtering, split panes, pointer events, `--remote`, `render.wait_idle`, inline screenshot capture, and clean shutdown.

## [0.9.0] - 2026-12-25

### Added
- **Password decryption**: masked password prompt for encrypted PDFs on open (CLI, dialog, drag-and-drop, library, picker, workspaces), session-only in-memory password cache shared with the worker pool for rendering, search, and reloads, with wrong-password retry and `ESC` cancel.
- **Remote URL open**: open `http://` and `https://` PDF/EPUB/CBZ URLs directly from the CLI, `:file.open`, or workspaces, cached atomically under `$XDG_CACHE_HOME/leaf/remote/`.
- **TTS playback & export upgrades**: per-book resume (`tts.resume`, `SPC a g`), end-of-chapter auto-stop (`tts.toggle_chapter_stop`, `SPC a c`), sleep timer (`tts.sleep <mins>`), offline 16-bit WAV export (`tts.export [page|selection|chapter] [path]`, `SPC a w`), and live sentence/chapter/timer counters in the statusline.
- **Keymaps picker**: searchable `picker.keymaps` (`SPC k`, `:keymaps`) listing active effective bindings across modes; confirming runs the bound command.
- **Per-document remembered settings**: persist margin crop (`crop_margins`) alongside zoom, shader, spread, cover offset, scroll mode, direction, smooth scroll, preserve images, and TTS position across all view toggles.
- **Library picker search & hint mode**: `/` in the Library now opens the unified `PickerSource::Library` search modal (matching title, author, series, volume, and format with live details), `f` enters link-hint mode overlaying Base16 badges on visible book cards and list rows to open them directly, added `library.clear_filter` (`:libclear`), and added a `LIBRARY` header title.
- **Page map**: thumbnail overview overlay (`view.page_map`, `SPC p`, aliases `:pagemap`, `:pm`, `:thumbs`, also in Quick Settings under `NAVIGATE`) with a responsive grid that fills the viewport, `h/j/k/l`/`C-d`/`C-u`/`g`/`G` navigation, `RET`/click jump, and minimal `MAP` statusline counter.

### Changed
- **Theme names**: renamed built-in themes to `Dark`, `Light`, `Gruvbox`, and `Nord` (default `Dark`).
- **Higher default render budgets**: raised `[render]` defaults to `worker_threads = 4`, `vram_budget_mb = 1024`, `ram_budget_mb = 1024`, and `prefetch_pages = 24`.
- **SQLite highlights**: migrated highlights from `highlights.json` into the `highlights` table in `state.db` with secondary indexes on hot query columns.
- **Unified UI & core helpers**: shared `link_hint_badge`, `ViewportProgram::from_palette`, `UiTheme::selection_bg`, `sharp_outline_style`, `surface_header`, `section_label`, `scroll_window`, `simple_progress_bar`, and `library::grid_cols`; split oversized modules (`engine/commands_set.rs`, `pane/layout_tests.rs`, `render/events.rs`, `tts/pocket_model.rs`, `app/boot.rs`, `app/effects.rs`).

### Fixed
- **Rendering & fonts**: resolved system fontconfig monospace font when `theme.font_family` is empty, injected `[epub] font_family` CSS override, prevented Dark/Sepia white placeholder flashes for `preserved_image_quads`, snapped spread/overlay edges at fractional HiDPI scales, and switched GPU staging buffer writes to incremental offsets.
- **TTS, search & reliability**: fixed WSOLA stall at `speed = 0.5`, empty cancelled TTS prefetch caching, TTS sleep-timer toast auto-dismiss, `PocketOnnxBackend` `Drop` cleanup, `whole_word` overlapping & NFD combining-mark search bugs, CBZ corrupt page-0 fallback, `:set scroll_step_px`/`crop_margins`, cross-pane region-select/submode leaks, and Calibre/dictionary `busy_timeout`.
- **Library & Quick Settings**: added monochrome volume/format badges, clearer progress bars & unread/finished states, single-volume badge cleanup, responsive grid width, `workspace.save` prefilled Ex prompt, removed float key hints, and suppressed routine `Info`/`Ok` toasts when adjusting settings from inside Quick Settings.
- **Live session timer**: tick the UI once per second while a reading session is running (or a TTS sleep timer is armed) so the statusline countdown/stopwatch updates without requiring mouse or keyboard input.
- **Nix package**: added `sqlite` to the flake's build and runtime inputs so `nix run github:71zenith/leaf` links instead of failing with `mold: fatal: library not found: sqlite3`.
- **Downloads**: repointed Pocket TTS and the English Yomitan dictionary at working public mirrors (the previous sources returned `401`/`404`).

## [0.8.0] - 2026-12-23

### Added
- **Command palette frecency**: SQLite-persisted `command_frecency` table with time-decayed ranking (`<1h` 4×, `<1d` 2×, `<1w` 1×, `<30d` 0.5×, older 0.25×), sorting habitual commands first on empty queries and breaking fuzzy ties.
- **Command palette / picker UX**: wider modal (`840px`), inline description line for the selected command, match counter (`M / N`), 2px vertical scroll-position hairline, dimmed namespace prefixes (`view.`, `tts.`, `nav.`), `•` frecency dot on empty queries, terminal-style block cursor with exact shaped glyph alignment, and `C-j` / `C-k` navigation aliases.
- **Quick Settings**: `h`/`l` (and `Left`/`Right`) live adjustment without closing the menu, TTS `STOP` and `VOICE` buttons, clickable speed & volume bars, inline `[h/l skip]` hint, `DOWNLOAD MODEL` button when Pocket TTS isn't installed, `Cover offset` / `Highlight color` / `Session` (`ACTIVE`/`PAUSED`/`OFF`) rows, and row windowing on short panes.
- **Reading sessions & stats**: `session.pause` (`SPC e p`, `SESS PAUSED` in `base0a`), structured scrollable `StatsCard` with `PAUSE`/`RESUME`/`STOP` and `START 25m` / `START 50m` buttons.
- **Light theme & navigation**: built-in `base16_light` theme, clickable welcome shortcuts + single-row `LAST` resume link, active-pane progress strip focus color (`base0d` active / `base04` inactive), internal (`base0a`) vs external (`base0d`) link hint colors, `epub.font_up` / `epub.font_down`, `library.zoom_in` / `library.zoom_out`, numeric `[view] zoom_mode` defaults, search picker `[smart]`/`[word]` badge, and friendly `which-key` group breadcrumbs.
- **Pure-Rust HTTP downloads**: replaced `curl` in `tts.download` / `dict.download` with `ureq` emitting `WorkerEvent::DownloadFinished` toasts and auto-importing downloaded dictionaries.
- **CLI & crate cleanup**: switched `cli.rs` to `clap` (`derive`), `tokenizer.rs` to `base64` and `half`, `float.rs` to `percent-encoding`, and `file.reveal` to `open::that_detached`.

### Changed
- **Unified persistence**: merged `restore_session` into the reserved `"_last"` SQLite workspace (removed `session.json`).
- **Session commands**: collapsed `session.start` and `session.stop` into `session.toggle [mins]` alongside `session.pause` and `session.stats`.
- **TTS click-to-jump**: now requires `Alt+Left-Click` so plain left-click remains free for text selection/highlighting.
- **Unshifted TTS chords**: paragraph skip moved to `SPC a j` / `SPC a k`.
- **Statusline**: prioritized `M/N` search counter ahead of `TTS` on narrow panes, added `·` separator after pending keys, and added pointer hover cursors on clickable tokens.
- **Lean defaults**: moved internal TTS/toast tunables (`pause_ms`, `clause_split_chars`, `prefetch_sentences`, `toast_max_items`, `toast_duration_ms`) into `config::constants`; search is always incremental; raised `which_key_delay_ms` to `300`.
- **Drag-and-drop overlay**: light translucent wash with `base0d` border *(note: native Wayland DnD awaits `winit` Wayland `wl_data_device` support)*.

### Removed
- Removed Document Diff (`diff.toggle`, `diff.next`, `diff.prev`, `] d` / `[ d`, `SPC t v`, overlay pass).
- Removed redundant `picker.highlights` (`SPC h l` — use `picker.annotations` under `SPC b`), `SPC h 1..5`, `SPC e t` / `SPC e x`, and `notify.clear` / `notify.history`.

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
