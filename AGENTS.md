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
