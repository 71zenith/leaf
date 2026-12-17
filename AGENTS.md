# AGENTS.md — leaf

`leaf` is a Linux, keyboard-first reader for PDF, EPUB, and `.cbz`
comics, split into `leaf-core` (engine) and `leaf-ui` (iced frontend +
custom `wgpu` viewport). This file is the binding UI direction and
structural contract.

Read on demand:

- `GLOSSARY.md` — canonical domain language (`surface`, `exclusive surface`).
- `defaults/config.toml` — the annotated source of every config key, default
  binding, and tunable.
- `docs/architecture-review.md` and `docs/adr/` — why the engine is shaped the
  way it is and which alternatives were rejected.
- `crates/leaf-core/tests/contracts.rs` — the public `leaf-core` API surface
  that tests pin.

## Verify before landing

Run the gate from the repo root inside the nix devshell:

```sh
nix develop --command cargo fmt --all
nix develop --command bash scripts/check.sh
nix develop --command bash scripts/check.sh --release  # also builds release
```

The devshell supplies the toolchain, linker, and fontconfig/pkg-config
libraries; bare `cargo` outside it fails. `scripts/check.sh` runs
`cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`,
and `cargo test --workspace`.

**Completion: `check: OK` after the final edit.** A commit that fails the gate
does not land. UI-visible changes also get a screenshot smoke before landing
(see `LEAF_BOOT_COMMANDS` / `LEAF_SCREENSHOT_AFTER_MS`, behind the
`qa-harness` feature).

## UI direction — "minimal, architectural, high-craft"

- **Geometry:** 0px border radius everywhere. Physical 1px straight
  hairlines only. No gradients, drop shadows, glassmorphism, or
  colored mode pills.
- **Palette:** Base16 monochrome (`defaults/themes/base16_mono.toml`,
  swappable). Dark matte chrome (`base00`/`base01`), hairline borders
  (`base03`), muted secondary text (`base04`), primary text (`base05`),
  active emphasis (`base06`). Accents are rationed: blue `base0D`
  (active pane/progress, links, groups, fuzzy hits), green `base0B`,
  amber `base0A`, red `base08` — used sparingly, never decoratively.
- **Typography:** monospaced everywhere (bundled fallback font);
  per-element sizes are configurable in `[theme.font_sizes]`.
- **Layout discipline:** comfy spacing scale (4/6/10/14px), header and
  statusline are slim bars, picker rows are compact. Progress stays
  visible as a thin strip under the header with chapter ticks.
- **Statusline:** mode token on the left in plain uppercase; all
  numeric counters (search `M/N`, pending count, zoom, page numbers)
  right-aligned and never truncated. Hovered links fill the left side
  and truncate before ever pushing the right cluster out.
- **Overlays:** tiered input — passive hints/notifications/peeks,
  exclusive modal pickers, scoped focus floats. Pickers truncate
  annotations at the head (start visible, ellipsis at the end), never
  show only a tail fragment. Cards are flat `base01` rectangles with a
  1px border and no footer chrome.
- **Documents:** pages render through the custom `wgpu` shader
  viewport (never stock image widgets), stitched flush in spreads
  with a 1px outer frame. Dark/sepia are shader-side inversions of
  the white page baseline.

## Architecture and invariants

- **Crate isolation:** `leaf-core` has zero dependencies on `iced`,
  `wgpu`, or windowing crates. UI lives in `leaf-ui`.
- **Effects have one path:** engine methods push `EngineEffect`s into
  `pending_effects`; the UI drains them once through
  `drain_pending_effects()` at its apply point (`apply_effects`). No engine
  boundary function returns an effect list; internal helpers may take a
  `&mut Vec<EngineEffect>` sink.
- **Surfaces own input:** an **exclusive surface** (welcome, library,
  document, or a document submode), a **picker**, and a **float** are
  projected as a `Surfaces` snapshot in `engine/surface.rs`. `InputMode` and
  `OverlayTier` are derived from that snapshot, never stored as a second
  field. The picker and the float are sibling slots, not one enum. Esc
  unwinds in one place (`AppState::escape`) in this order: picker →
  focused float → pending chord/count → magnify/region-select →
  search/selection.
- **Command-first:** keys, chains, picker actions, and Ex commands enqueue
  registered dot-namespaced commands on a FIFO `CommandQueue` — never
  direct UI callbacks. Picker actions (`picker.confirm`, `picker.cancel`,
  `picker.next`, `picker.prev`, `picker.clear_query`,
  `picker.delete_word`) are ordinary commands. `SPC` is the leader; Space
  never scrolls.
- **Core owns geometry and layout:** `SplitLayout` is vertical only
  (`Single(Pane)` or `Dual { primary, secondary, ratio }`, no divider line;
  pane padding separates; both panes share pagination settings). Pane
  rectangles come from `SplitLayout::pane_rects` with physical-pixel
  snapping, not from UI `FillPortion` weights. Layout queries such as
  `try_layout_for` / `try_active_layout` live in core; the UI does not
  re-derive them.
- **Threading:** the main thread owns engine/UI state with no idle polling
  (one-shot tasks keyed by sequence id only). A MuPDF worker pool (2
  threads by default, `[render] worker_threads` 1..4) owns rasterization,
  page measurement, search, and EPUB pre-open/layout behind a coalescing
  mailbox with `mupdf::Cookie` cancellation. `main_docs` on the main thread
  caches text/link/image extraction for selection, visual mode, and dict
  lookup (synchronous by design; failures are never cached). File watching
  and the SQLite writer run in the background; flush on every exit path.
- **Rendering and tile residency:** the viewport is a custom `wgpu` shader
  `Primitive`, one texture per page, HiDPI-aware, scissor-clipped to the
  pane. No rotation. GPU textures are keyed by
  `TileId(buffer, reload_epoch, page, zoom_bucket)` (slotmap generation
  lives inside `BufferId`). `TileCache::accept` is the sole owner of tile
  residency: only an accepted raster produces `EngineEffect::UploadTile`,
  and CPU LRU/reload evictions produce `EngineEffect::TileEvicted` in
  lockstep. The UI uploads/evicts what it is told; it does not re-check
  epochs.
- **Test seams are exactly three:** `AppState::with_parts` takes a `Clock`
  (`SystemClock` in production, `TestClock` with `advance` in tests),
  `TileRequests` (three calls: `set_pane_requests`, `clear_pane`,
  `enqueue_single_visible`; `WorkerMailbox` / `RecordingMailbox`), and
  `Option<StoreHandle>` (no store trait). `AppState::new` creates the real
  collaborators and delegates. Engine time reads and backoff checks go
  through the injected clock, not `Instant::now`.
- **MuPDF only:** safe Rust `mupdf` crate, no custom C. No bundled OCR
  engine — `pipe.ocr` shells out to a user-configured external argv pipe
  (whole tokens only, never a shell string). `.cbz` images decode
  exclusively through MuPDF (`zip` reads only the central directory for
  natural-sort page remap).
- **EPUB fixed pages:** `Document::layout(w, h, em)` at fixed virtual
  dimensions (default 480×680pt, 36pt margin) — never stretched to pane
  width. Like Zathura, we inject no typography CSS: user CSS is only the
  page margin and white-paper baseline; publisher CSS wins everything
  else. Font matching is MuPDF/fontconfig's; our loader only caches
  results and fills the fallback/CJK hooks upstream leaves empty on Linux
  — no family-name matching of our own. Re-apply user CSS on the worker
  context before every EPUB layout.
- **Config and persistence:** user TOML deep-merges over
  `defaults/config.toml`; user `[[rules]]` prepend; window overrides
  survive `:config.reload`. `sys.pipe` substitutes whole argv tokens only —
  never shell strings. Tilde expansion is `config::expand_tilde`.
- **Platform:** Linux.

## Code standards

- **Naming:** files are `snake_case` nouns naming one responsibility;
  functions/variables `snake_case`, types `PascalCase`, constants
  `SCREAMING_SNAKE_CASE`. One word per concept everywhere (buffer, pane,
  tile, epoch — never synonyms like doc/handle mixed in). No stutter
  (`font_loader::load_font`), no cryptic abbreviations (standard ones only:
  `id`, `uri`, `url`, `dpi`, `db`, `sql`, and the normalized-coordinate
  pair `nx`/`ny`). Booleans read as predicates (`is_open`,
  `has_selection`); conversions say which way (`to_raw_key_input`,
  `into_…`); fallible lookups say so (`checked_…`, `try_…`). A name that
  lies gets renamed, not explained in a comment.
- **One way of doing things:** before writing a helper, search for the
  existing one and reuse it — the second implementation gets deleted and
  call sites move. Canonical homes: tilde expansion →
  `config::expand_tilde`; finite clamping → the `config` clamp helpers; key
  tokens → `keymap::canonicalize_key`; toasts → `push_toast`; effects drain
  only in `apply_effects`; time in the engine → the injected `Clock`; tile
  requests → `TileRequests`; lock poisoning → `.expect("<name> lock
  poisoned")`. New shared helpers live with their concept at the narrowest
  visibility that works (private < `pub(super)` < `pub(crate)` < `pub`);
  `pub` is an API commitment guarded by
  `crates/leaf-core/tests/contracts.rs`.
- **Shape:** one responsibility per module/file; target ≤1200 lines, split
  past ~1500 along a responsibility seam (never a dumping-ground module,
  never fragments under ~100 lines). Functions stay small enough to name
  in one phrase; extract helpers instead of nesting. `impl AppState`
  spreads across `engine/*.rs` by concern (pointer, visual, navigation,
  render, worker, surface, …).
- **Formatting:** `cargo fmt` only, config in `rustfmt.toml`; `.editorconfig`
  for everything else. Never hand-format, never commit commented-out code.
- **Errors:** no `unwrap`/`expect` in production code except lock poisoning
  (above) and invariants stated in the `expect` message; recoverable
  failures go through `LeafError`/`Result` and, on the main thread, surface
  as toasts. Failures are never cached.
- **Config:** `defaults/config.toml` is the single source of defaults
  (sections delegate via `section_default`); every field name matches its
  TOML key and `:set` name; every tunable literal a user could reasonably
  want is a config key with a sanitize clamp. Hardcoded numbers stay only
  when they are internal invariants (caps, epochs) or truly useless to
  expose.
- **Comments:** explain why, never what; concise. No TODO/FIXME without a
  concrete next step.
- **Tests:** pure logic gets unit tests beside the code; behaviour
  crossing crate/module boundaries gets a `contracts.rs` test; engine
  behaviour should be drivable through `AppState::with_parts` without a
  window, worker pool, or database. A bugfix or behaviour change ships its
  test in the same commit.
- **Commits:** Conventional Commits (`type(scope): summary`,
  imperative). One concern per commit; pure refactors carry no behaviour
  change and say so; feature/fix commits state why. Run the gate first;
  update `GLOSSARY.md`, `docs/architecture-review.md`, or an ADR when a
  term or hard-to-reverse decision changes.
