# AGENTS.md — leaf

Rust reader for PDF, EPUB, and `.cbz` comics (`leaf-core` + `leaf-ui`).
UI direction and structural rules below; there is no other spec.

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

## Structure

- **Crate isolation:** `leaf-core` has zero dependencies on `iced`,
  `wgpu`, or windowing crates. UI lives in `leaf-ui`.
- **Threading:** main thread owns engine/UI state with no idle polling
  (one-shot tasks keyed by sequence id only). A MuPDF worker pool
  (2 threads by default, `[render] worker_threads` 1..4) owns
  rendering `!Send` documents behind a coalescing mailbox with
  `mupdf::Cookie` cancellation. The one sanctioned main-thread
  exception is `main_docs`: text/link/image extraction for
  selection, visual mode, and dict lookup (synchronous by design;
  failures are never cached). I/O, file watching, and the SQLite
  writer run in the background; flush on every exit path.
- **MuPDF only:** safe Rust `mupdf` crate, no custom C. No bundled
  OCR engine — `pipe.ocr` shells out to a user-configured external
  argv pipe (whole tokens only, never a shell string).
  `.cbz` images decode exclusively through MuPDF (`zip` reads only
  the central directory for natural-sort page remap).
- **EPUB fixed pages:** `Document::layout(w, h, em)` at fixed virtual
  dimensions (default 480×680pt, 36pt margin) — never stretched to
  pane width. Like Zathura, we inject no typography CSS: user CSS is
  only the page margin and white-paper baseline; publisher CSS wins
  everything else. Font matching is MuPDF/fontconfig's (as upstream);
  our loader only caches results and fills the fallback/CJK hooks
  upstream leaves empty on Linux — no family-name matching of our own.
  Re-apply user CSS on the worker context before every EPUB layout.
- **Viewport:** custom `wgpu` shader `Primitive`, one texture per
  page, HiDPI-aware, scissor-clipped to the pane. No rotation.
- **Split:** vertical only — `Single(Pane)` or
  `Dual { primary, secondary, ratio }`, no divider line; pane padding
  separates. Dual panes share identical pagination settings.
- **IDs/textures:** `slotmap` generational `BufferId`/`PaneId`
  (buffers deduplicated by canonical path). GPU textures keyed by
  `TileId(buffer, reload_epoch, page, zoom_bucket)` (the slotmap
  generation rides inside `BufferId` itself);
  CPU LRU eviction and reload swaps emit `TileEvicted` in lockstep.
- **Command-first:** keys, chains, picker actions, and Ex commands
  enqueue registered dot-namespaced commands on a FIFO
  `CommandQueue` — never direct UI callbacks. `SPC` is the leader;
  Space never scrolls.
- **Config:** deep-merge user TOML over defaults; prepend user
  `[[rules]]`; preserve window overrides across `:config.reload`.
  `sys.pipe` substitutes whole argv tokens only — never shell strings.
- **Esc unwinds in order:** picker → focused float → pending
  chord/count → magnify/region-select → search/selection.
- **Platform:** Linux.

## Code standards

Enforced by `scripts/check.sh` (fmt + clippy `-D warnings` + tests);
a commit that fails the gate does not land.

- **Naming:** files are `snake_case` nouns naming one responsibility;
  functions/variables `snake_case`, types `PascalCase`, constants
  `SCREAMING_SNAKE_CASE`. One word per concept everywhere (buffer,
  pane, tile, epoch — never synonyms like doc/handle mixed in).
  No stutter (`font_loader::load_font`), no cryptic abbreviations
  (standard ones only: `id`, `uri`, `url`, `dpi`, `db`, `sql`, and
  the normalized-coordinate pair `nx`/`ny`). Booleans read as
  predicates (`is_open`, `has_selection`); conversions say which
  way (`to_raw_key_input`, `into_…`); fallible lookups say so
  (`checked_…`, `try_…`). A name that lies gets renamed, not
  explained in a comment.
- **One way of doing things:** before writing a helper, search for
  the existing one and reuse it — the second implementation gets
  deleted, call sites move. Canonical homes: tilde expansion →
  `config::expand_tilde`; finite clamping → the `config` clamp
  helpers; key tokens → `keymap::canonicalize_key`; toasts →
  `push_toast`; effects drain only in `apply_effects`; lock
  poisoning → `.expect("<name> lock poisoned")`. New shared helpers
  live with their concept, at the narrowest visibility that works
  (private < `pub(super)` < `pub(crate)` < `pub`); `pub` is an API
  commitment guarded by `crates/leaf-core/tests/contracts.rs`.
- **Shape:** one responsibility per module/file; target ≤1200
  lines, split past ~1500 along a responsibility seam (never a
  dumping-ground module, never fragments under ~100 lines).
  Functions stay small enough to name in one phrase; extract
  helpers instead of nesting. `impl AppState` spreads across
  `engine/*.rs` by concern (pointer, visual, navigation, …).
- **Formatting:** `cargo fmt` only, config in `rustfmt.toml`;
  `.editorconfig` for everything else. Never hand-format, never
  commit commented-out code.
- **Errors:** no `unwrap`/`expect` in production code except lock
  poisoning (above) and invariants stated in the `expect` message;
  recoverable failures go through `LeafError`/`Result` and, on the
  main thread, surface as toasts. Failures are never cached.
- **Config:** `defaults/config.toml` is the single source of
  defaults (sections delegate via `section_default`); every field
  name matches its TOML key and `:set` name; every tunable literal
  a user could reasonably want is a config key with a sanitize
  clamp. Hardcoded numbers stay only when they are internal
  invariants (caps, epochs) or truly useless to expose.
- **Comments:** explain why, never what; concise. No TODO/FIXME
  without a concrete next step.
- **Tests:** pure logic gets unit tests beside the code; behaviour
  crossing crate/module boundaries gets a `contracts.rs` test.
  A bugfix or behaviour change ships its test in the same commit.
- **Commits:** Conventional Commits (`type(scope): summary`,
  imperative). One concern per commit; pure refactors carry no
  behaviour change and say so; feature/fix commits state why.
  Run `scripts/check.sh` first; UI-visible changes get a
  screenshot smoke before landing.
