# Settled engine decisions

Seven architectural decisions landed in `leaf-core` and `leaf-ui` to eliminate duplicate state, split geometry, and untestable boundaries. For canonical terms see `GLOSSARY.md`; for the sibling-slot decision see `docs/adr/0001-sibling-picker-and-float-slots.md`.

## 1. One effect delivery shape (`f4fd1ad`)

- **Problem:** `AppState` exposed three effect shapes — returned `Vec<EngineEffect>` lists (`process_commands`, `handle_worker_event`, `commit_picker`), out-of-band tile ID returns (`set_scale_factor`), and `pending_effects` (`push_toast`). Two functions even returned empty `Vec`s copied from neighbours.
- **Decision:** Every effect lands in `pending_effects` and leaves through `drain_pending_effects()` alone. Engine boundary functions never return an effect list; internal helpers may take `&mut Vec<EngineEffect>`.
- **Consequence:** Forgetting to drain is now a single missing call instead of a silently dropped `Vec`.

## 2. The surface stack (`b62dfa3`, `9d84e45`, `5cfd233`)

- **Problem:** Input ownership lived in four types that drifted out of sync: a manually assigned `InputMode` field, a UI-derived `OverlayTier`, numbered `FloatTier` variants (`Tier1Hover` / `Tier3Focused`), and `EscAction`. Step five of `Esc` unwinding was already broken between `resolve_escape` and `leaf-ui`.
- **Decision:** `engine/surface.rs` projects facts into a `Surfaces` snapshot. `Surfaces::exclusive()` maps pane kind and open submodes by fixed precedence; `mode` and `tier` derive from that snapshot instead of being stored or re-derived in `leaf-ui`. `Surfaces::escape_plan()` selects the stage and `AppState::escape()` executes it; `EscAction` is deleted. `FloatTier` variants are `Hover` and `Focused`. Reload cache pruning moved to `prune_versions`.
- **Rejected:** One merged enum for picker and float (see `docs/adr/0001-sibling-picker-and-float-slots.md`); `dyn Surface` trait (dynamic dispatch for at most three owners with fixed precedence).
- **Consequence:** Pure unit tests cover pane-to-mode mapping, submode precedence, tier order, dictionary pointer focus, and `Esc` order without a window or document.

## 3. One layout query (`8797deb`)

- **Problem:** Scrolling, rendering, hit-testing, text extraction, and analytics each hand-assembled the same six inputs (effective view, viewport, buffer, spread rows, layout metrics). Three callers also re-derived scroll limits from separate viewport copies.
- **Decision:** `AppState::try_layout_for(slot) -> Option<Arc<ComputedLayout>>` and `try_active_layout()` live in `engine/layout.rs`. `ComputedLayout` stores `viewport_w` / `viewport_h` for `scroll_limits()` and provides `visible_page_indices()`.
- **Cost:** Reuses `compute_layout_with_metrics` caching; removes hand-assembly without adding another cache.

## 4. Pane rects belong in core (`cbc4cbc`)

- **Problem:** `leaf-ui` computed pane rectangles from `SplitLayout` while handing iced `FillPortion(weights)` — two geometry sources that can disagree by a pixel under fractional DPI.
- **Decision:** `SplitLayout::pane_rects(bounds, metrics) -> [[f32; 4]; 2]` in core drives `Length::Fixed` in `leaf-ui`. `split_pane_widths` is deleted.
- **Risk:** Fixed lengths must sum to bounds exactly under fractional DPI (verify at 1.5× and 2× scale factors).

## 5. Picker actions are commands (`14bf5af`)

- **Problem:** `PickerControlKey` bypassed the command queue, duplicating interception in `keyboard.rs` and spreading focus-restore calls across six control arms.
- **Decision:** Delete `PickerControlKey`. Register `picker.confirm`, `picker.cancel`, `picker.next`, `picker.prev`, `picker.clear_query`, and `picker.delete_word` as ordinary commands using `CommandInvocation::args`. Keep repeat suppression in the widget and centralize focus restoration in `process_engine_commands`.
- **Consequence:** The picker uses the same command path as keys, palette, and Ex commands.

## 6. Tile residency has one owner (`938f343`)

- **Problem:** `TileCache` accepted rasters while `leaf-ui` separately checked reload epochs and called `note_external_upload`.
- **Decision:** `TileCache::accept(...) -> Accepted | Rejected` owns residency and epoch checks. Accepted rasters emit `EngineEffect::UploadTile`; CPU LRU and reload evictions emit `EngineEffect::TileEvicted`. The UI epoch check and `note_external_upload` are deleted.
- **Cost:** `WorkerEvent::TileRendered` already carries `Arc<[u8]>`, so routing through the engine is an `Arc` clone.

## 7. Seams for tests (`0493d3c`)

- **Problem:** Engine and UI constructed a real clock, worker mailbox, and store inline.
- **Decision:** Exactly three test seams via `AppState::with_parts`: `Clock` (`SystemClock` / `TestClock`), `TileRequests` (`WorkerMailbox` / `RecordingMailbox`, three methods: `set_pane_requests`, `clear_pane`, `enqueue_single_visible`), and `Option<StoreHandle>` (no store trait). `AppState::new` builds the real collaborators and delegates.
- **Rejected:** Per-collaborator traits — polymorphism without a second implementation.
