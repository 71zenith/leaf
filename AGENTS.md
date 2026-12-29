# AGENTS.md — leaf

`leaf` is a Linux, keyboard-first reader for PDF, EPUB, and `.cbz` comics, split into `leaf-core` (engine, zero UI deps) and `leaf-ui` (`iced` frontend + custom `wgpu` viewport).

## Repo map

- **Domain terms / naming:** `GLOSSARY.md` (canonical terms and `_Avoid_` synonyms).
- **User documentation:** `docs/` (`config.md`, `keymaps.md`, `themes.md`, `reading-and-annotations.md`, `tts-and-dict.md`, `library-and-calibre.md`, `cli-and-ipc.md`).
- **Config, defaults, bindings, tunables:** `defaults/config.toml` (single source of defaults).
- **Public `leaf-core` API surface:** `crates/leaf-core/tests/contracts/`.
- **Security & fuzzing:** `deny.toml` (`cargo deny`), `fuzz/` (`cargo-fuzz` targets).
- **Releases & user-visible changes:** `CHANGELOG.md`, `scripts/release.sh`, `.github/workflows/release.yml` (publishes Linux `.tar.gz`, `.AppImage`, and `SHA256SUMS.txt`).
- **Desktop integration & assets:** `assets/leaf.svg` (`base08`), `assets/leaf.desktop`, `assets/showcase.png`, `scripts/install.sh`.
- **Task runner:** `justfile` (`check`, `fmt`, `release`, `sweep`, `install`, `clean`, `e2e`).

## Verify before landing

Run from the repo root inside the nix devshell (bare `cargo` fails):

```sh
nix develop --command cargo fmt --all
nix develop --command bash scripts/check.sh --fast     # inner-loop gate (skips --no-default-features)
nix develop --command bash scripts/check.sh            # full pre-commit gate
nix develop --command bash scripts/release.sh          # incremental check + release + cargo-sweep cap (4GB)
nix develop --command bash scripts/release.sh --clean  # full clean rebuild + prune debug
nix develop --command cargo audit && nix develop --command cargo deny check advisories
```

Always build in release mode (`--release`) for releases; `scripts/release.sh` builds incrementally by default and caps `target/` at 4GB via `cargo-sweep` (`just sweep`). The dev profile strips dep debuginfo (`[profile.dev.package."*"] debug = 0`) while keeping line tables for workspace crates. The release profile uses high optimization (`opt-level = 3`, `lto = "thin"`, `panic = "abort"`, `strip = "symbols"`).

Completion bar: `check: OK` after the final edit. For UI-visible changes, also run `just e2e` (which captures a screenshot via `--ipc` `render.screenshot`). Update `CHANGELOG.md` for user-visible releases.

## UI direction

- **Geometry & palette:** 0px border radius and physical 1px straight hairlines everywhere; flat `base01` cards with no gradients, drop shadows, glassmorphism, colored mode pills, or footer chrome. Swap-friendly Base16 monochrome (`defaults/themes/Dark.toml`): chrome `base00`/`base01`, hairlines `base03`, secondary text `base04`, primary `base05`, emphasis `base06`. Ration accents: `base0D` (active pane/progress, links, groups, fuzzy hits), `base0B`, `base0A`, `base08` (also app icon).
- **Typography & layout:** uses the system default monospace font (`theme.font_family = ""` → `Family::Monospace`, no bundled font binaries; optional override via `theme.font_family` or `theme.font_path`; sizes in `[theme.font_sizes]`). Spacing scale `4/6/10/14px`, slim header and statusline, compact picker rows, thin progress strip under the header with chapter ticks.
- **Statusline:** plain uppercase mode token on the left; right-aligned numeric counters (search `M/N`, pending count, zoom, page numbers) that never truncate. Hovered links fill the left side and truncate first.
- **Overlays:** tiered input — passive hints/notifications/peeks, exclusive modal pickers, scoped focus floats. Pickers truncate annotations at the end so the head stays visible.
- **Documents:** render pages through the custom `wgpu` shader viewport (never stock image widgets), stitched flush in spreads with a 1px outer frame. Dark and sepia modes invert the white baseline in the shader while keeping embedded images uninverted (`[view] preserve_images = true`).

## Architecture and invariants

- **Crate isolation:** `leaf-core` has zero dependencies on `iced`, `wgpu`, or windowing crates.
- **One effect path:** engine methods push `EngineEffect`s into `pending_effects`; `leaf-ui` drains them solely via `drain_pending_effects()` in `apply_effects`. Boundary functions never return effect lists (internal helpers may take `&mut Vec<EngineEffect>`).
- **Surfaces own input:** `engine/surface.rs` projects the **exclusive surface**, **picker**, **float** (sibling slots), and `has_search_or_selection` into a `Surfaces` snapshot, and owns all surface/overlay invalidation via `invalidate_surfaces(SurfaceInvalidation)`. Derive `InputMode` and `OverlayTier` from that snapshot; never store them separately. `AppState::escape` unwinds in order: picker → focused float → pending chord/count → magnify/region-select → search/selection.
- **Command-first:** keys, chains, picker actions (`keymap::resolve_picker_command` shared by UI and IPC), and Ex commands enqueue registered dot-namespaced commands on the FIFO `CommandQueue`. `SPC` is the leader; Space never scrolls. Keep leader chords **unshifted** (lowercase letters). `:set` parsing, clamping, and key metadata live in `config::set`.
- **Core owns geometry:** `SplitLayout` is vertical only (`Single` or `Dual { primary, secondary, ratio }`, separated by padding with no divider line, shared pagination). Use `SplitLayout::pane_rects` with physical-pixel snapping (never UI `FillPortion` weights), `PaneProjection` (`pane/projection.rs`) for bidirectional pane↔page coordinate math, `visible_tile_for` for per-pane margin crop + tile lookup, and `try_layout_for` / `try_active_layout` in core.
- **Threading:** main thread owns engine/UI state with no idle polling (one-shot tasks keyed by sequence id; POSIX self-pipe in `app/timers.rs` for `SIGINT`/`SIGTERM`/`SIGHUP`). The MuPDF worker pool (`[render] worker_threads` 1..4, default 4) handles rasterization, measurement, search, and EPUB pre-open/reflow behind a coalescing mailbox with `mupdf::Cookie` cancellation, LRU `WorkerDocs`, and `Option<Vec<BufferId>>` overflow handling on `removed_buffers_since`. `main_docs` caches synchronous text/link/image extraction on the main thread (never cache failures). File watching and SQLite writer run in the background; flush + `PRAGMA wal_checkpoint(TRUNCATE)` on every exit path.
- **Tile residency:** custom `wgpu` shader `Primitive`, one HiDPI-aware scissor-clipped texture per page, no rotation, keyed by `TileId(buffer, reload_epoch, page, zoom_bucket)` (`BufferId` carries slotmap generation). `TileCache::accept` solely owns residency: accepted rasters emit `EngineEffect::UploadTile`; CPU LRU/reload evictions emit `EngineEffect::TileEvicted`. The UI executes what it receives without re-checking epochs, and mounts a 1×1 drain-only `ViewportProgram` on non-document screens when `gpu_sync.ops` is non-empty.
- **Security & persistence:** enforce `UNSAFE_IPC_COMMANDS`, 1 MiB IPC line caps, `0700`/`0600` symlink-safe XDG/socket/SQLite permissions, canonicalized temp/cache screenshot confinement, HTTPS-only + public-IP SSRF checks on downloads (`engine/downloads.rs`), streaming `serde::de::Visitor` + `CappedReader` on Yomitan ZIP banks (`dict/import.rs`), and atomic `sync_all()` + rename writes for PNG/WAV/cover/symlink outputs. Sticky error toasts use `duration_ms == 0`.
- **AppState shape:** keep `AppState` grouped by subsystem structs (`OverlayState`, `SelectionVisualState`, `RenderState`, `DocCacheState`, `UserDataState`, `CommandRuntime`, `ViewFlags`, `LibraryRuntime`, `SearchRuntime`, `PasswordRuntime`, `TtsRuntime`, `PipeState`, `DiscordState`, `DictState`, `PendingOpenState`, `PointerState`) rather than adding loose top-level fields.
- **Three test seams only:** `AppState::with_parts` takes `Clock` (`SystemClock` / `TestClock::advance`), `TileRequests` (`WorkerMailbox` / `RecordingMailbox` — covering tile requests, measure/search/reload/open/cover worker jobs, epoch/removal, and `spawn_background`), and `Option<StoreHandle>` (no store trait). `AppState::new` delegates to it. Read engine time and backoffs through `Clock`, not `Instant::now`.
- **IPC seam:** `leaf-core::ipc::dispatch_rpc` owns snapshot assembly (`window_size`), `UNSAFE_IPC_COMMANDS`, and `validate_screenshot_path` confinement, returning a typed `IpcAction` for `leaf-ui`.
- **MuPDF & EPUB:** safe Rust `mupdf` only (no custom C, no bundled OCR; `pipe.ocr` pipes to external argv programs with whole-token substitution only, never shell strings). `.cbz` decodes via MuPDF (`zip` reads only the central directory for natural sort). EPUBs lay out at fixed virtual pages (default `480×680pt`, `36pt` margin); inject only page margin and white-paper CSS so publisher CSS wins. Keep font matching in MuPDF/fontconfig (our loader caches results and fills Linux fallback/CJK hooks only). Re-apply user CSS on the worker context before every EPUB layout.
- **Config & persistence:** user TOML deep-merges over `defaults/config.toml`; user `[[rules]]` prepend; window overrides survive `:config.reload`. `sys.pipe` substitutes whole argv tokens only. Expand tildes via `config::expand_tilde`.
- **No shell-outs outside pipes:** `crates/leaf-core/src/pipe/mod.rs` is the only place allowed to spawn `std::process::Command`. Use in-process libraries (`font-kit`, `ureq`, `base64`, `open`, `roxmltree`, etc.) for everything else.
- **Sessions & workspaces:** reading sessions can auto-start via `[general] auto_start_session = true`; named workspaces persist in SQLite.
- **TTS (default-on `tts` feature):** `leaf-core::tts` owns the sentence chunker, pure-Rust WSOLA speed stretcher (`0.5..=2.0`), and `TtsBackend` seam (`PocketOnnxBackend` via `ort` `load-dynamic` + `rodio`, or `StubTtsBackend` when `tts` is off). Loads INT8 `model.onnx` + `assets.json` from `$XDG_DATA_HOME/leaf/tts/` (or `[tts] model_dir`); built-in presets only, no silent downloads. `tts.*` commands live under `SPC a` (`SPC r` stays `mode.region_select`).

## Code standards

- **Naming & reuse:** follow `GLOSSARY.md` (one word per concept; avoid synonyms). Reuse existing canonical homes instead of adding duplicates: `config::expand_tilde`, `config` clamp helpers, `keymap::canonicalize_key`, `push_toast`, `apply_effects` drain, `Clock`, `TileRequests`. Keep visibility narrow (`private` < `pub(super)` < `pub(crate)` < `pub`); `pub` commits to `crates/leaf-core/tests/contracts/`.
- **Module shape:** one responsibility per `snake_case` file; target ≤1200 lines, split past ~1500 along a responsibility seam (avoid fragments under ~100 lines). Spread `impl AppState` across `engine/*.rs` by concern. Keep functions small enough to name in one phrase.
- **Logging:** use structured `tracing` (`error!`, `warn!`, `info!`, `debug!`, `trace!`) across startup, config, commands, IPC, workers, rendering, persistence, and every recoverable failure path — never `println!`/`eprintln!`. Logs write to `$XDG_STATE_HOME/leaf/leaf.log` (controlled via `--log-level` and `--log-stderr`).
- **Errors:** handle recoverable failures with `LeafError`/`Result` and toast on the main thread; never cache failures. Restrict `unwrap`/`expect` in production to lock poisoning (`.expect("<name> lock poisoned")`) and stated invariants.
- **Config:** delegate section defaults via `section_default`; match field names to TOML keys and `:set` names; expose user-relevant tunables with sanitize clamps.
- **Tests:** write thorough subsystem tests (unit tests beside pure logic; cross-boundary behaviour in `crates/leaf-core/tests/contracts/`; drive engine tests via `AppState::with_parts`) so regressions fail naturally under subsystem invariants rather than adding ad-hoc one-off patches.
- **Comments:** write for the next human, not the model. Explain *why*, never *what*, in one to three lines with one idea each. `///` states the contract and non-obvious invariants; `//` explains a local decision. Delete restatements, history ("used to", "now"), and step-by-step narration — git and `CHANGELOG.md` own history. Keep concrete facts only when they change a decision (units, limits, ordering, external quirks). No commented-out code; tie any `TODO`/`FIXME` to a concrete next step. If it needs more than a short paragraph, move it to a doc, a test, or a better function name.
- **Commits:** use concise single-line Conventional Commits (`type(scope): summary`, imperative, no multi-line body), one concern per commit. Update `AGENTS.md`, `GLOSSARY.md`, or `docs/` when a term, user-facing setting, or hard-to-reverse decision changes.
