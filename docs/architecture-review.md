# Architecture review — leaf

A review of `leaf-core` / `leaf-ui` for places where a fact is stored
twice, where the same decision is made in two places, or where a
seam exists only as a convention. Seven candidates, each with the
evidence that motivated it, the decision taken, and its status.

The order below is the order of implementation: the cheapest
structural win first, the testing seams last (they are easier to cut
once the shapes above them have settled).

---

## Where the code stood

| Measure | Value |
| --- | --- |
| `AppState` fields | 68 |
| `AppState` public methods | 224 |
| Engine modules | 17 |
| Tests in `leaf-core` engine modules | 0 |
| `leaf-ui` → engine call sites | 284, across 100 distinct methods |
| Tests in `leaf-ui` | 0 (binary crate, no `lib.rs`) |
| `self.mode = InputMode::…` assignments | 18, across 10 files |
| `compute_layout_with_metrics` call sites | 20 |
| `effective_view()` call sites | 36 |
| `last_viewport` reads | 52 |

None of these numbers is a defect on its own. They matter because
each one is a place where a single fact is reconstructed by hand,
and hand-reconstruction is where the two divergences in this report
came from.

---

## 1. One effect delivery shape

**Status: landed** (`f4fd1ad`).

**Problem.** The `AppState` boundary had three shapes for one
concept:

- a returned list — `process_commands`, `handle_worker_event`,
  `commit_picker` each returned `Vec<EngineEffect>`;
- an out-of-band typed return — `set_scale_factor` returned tile ids
  the caller had to upload;
- an internal queue — `push_toast` appended to `pending_effects`.

A caller could not tell from a signature whether it owed a drain, so
the documented rule ("effects drain only in `apply_effects`") held by
discipline rather than by the interface. Two functions,
`on_link_hint_char` and `on_mark_register_key`, returned a `Vec` they
never filled — the shape was copied from neighbours, not chosen.

**Decision.** Every effect lands in `pending_effects` and leaves
through `drain_pending_effects()` alone. No engine boundary function
returns an effect list. Internal `&mut Vec<EngineEffect>` sink
parameters stay as an implementation detail; they never cross the
crate boundary.

**Consequence.** A call site that forgets to drain is now a missing
line, not a silently dropped `Vec`. The three returning functions
became `()`.

---

## 2. The surface stack

**Status: landed** — four commits: `b62dfa3`, `9d84e45`, `5cfd233`,
plus the `mode`/`tier` derivation in `b62dfa3`.

**Problem.** What could capture input was spread over four types that
had to agree:

- `InputMode` — a field on `AppState`, assigned by hand in 18 places;
- `OverlayTier` — derived in `leaf-ui` from picker, mode and float;
- `FloatTier` — `Tier1Hover` / `Tier3Focused`, named after a ladder
  with no second rung;
- `EscAction` — the router's idea of what `Esc` should do.

The `Esc` ladder was implemented in pieces across that seam, and
step five was already broken: `resolve_escape` returned
`ClearSearchOrSelection` or `NoOp`, but `leaf-ui` closed a
`Tier3Focused` float instead — in both arms — because the UI held
knowledge of the float tier that the ladder needed.

**Decision.**

- `engine/surface.rs` holds `Surfaces`, a snapshot of facts:
  pane kind, which submodes are open, whether a picker or float is
  open and at which tier.
- `Surfaces::exclusive()` maps the facts to one `Exclusive` surface
  (visual, magnify, region select, link hints, a mark prompt, or one
  of the three pane kinds). The mapping is total: if two submodes
  ever leak open, a fixed precedence decides, rather than call order.
- `mode` is derived (`Surfaces::mode()`), not stored. The `mode`
  field is gone; the register prompt carries a `MarkPending` payload
  so the derivation is total.
- `Surfaces::tier()` replaces the UI's re-derivation of
  `OverlayTier`.
- `Surfaces::escape_plan()` returns which stage of the documented
  ladder to unwind, and `AppState::escape()` applies it. `EscAction`
  is deleted; the router reports that `Esc` was pressed and nothing
  more.

**Rejected.**

- *One merged enum for picker and float.* The ladder must interleave
  them — a picker above a float, a float below a picker — and a
  single enum would have to encode every combination or collapse the
  ordering.
- *`dyn Surface` trait.* Every operation would need dynamic dispatch
  for a set of at most three owners whose order is fixed. The ladder
  is policy, not polymorphism.

**Why the projection is a fact snapshot.** The ladder is a pure
function over a handful of booleans and one small struct, so it is
unit-testable without a window, a worker pool or a document. Seven
tests cover the pane-to-mode mapping, submode precedence, tier order,
the dictionary pointer-focus rule, and the `Esc` order.

**Also in this candidate:** `FloatTier::Tier1Hover` / `Tier3Focused`
became `Hover` / `Focused` — the numbers referred to the input tiers
in `AGENTS.md`, not to an ordering among floats. And
`finish_buffer_reload`'s five identical `retain` calls over the
version-keyed caches became `prune_versions`, so a new cache cannot
be forgotten on reload.

---

## 3. One layout query

**Status: landed** (`8797deb`).

**Problem.** Every pane-relative operation — scrolling, rendering,
hit-testing, text extraction, analytics — gathers the same six
inputs by hand: the effective view, the viewport, the buffer, the
spread rows, the layout metrics. That prelude appeared about twenty
times. Three callers additionally re-derived maximum scroll from
`total_width_px` / `total_height_px` / `overscroll_px` and their own
copy of the viewport, because `ComputedLayout` did not expose it.

**Decision.**

- `AppState::try_layout_for(slot) -> Option<Arc<ComputedLayout>>` in
  a new `engine/layout.rs` (not `mod.rs`, which is near the
  1,200-line cap). `try_active_layout()` is the active-pane form.
- `ComputedLayout` stores `viewport_w` / `viewport_h`, so
  `scroll_limits()` is readable without the caller carrying a second
  copy of the viewport.
- `visible_page_indices()` answers "which pages touch the viewport"
  from the layout, replacing the ad-hoc row walk in visual find.

**Cost.** `compute_layout_with_metrics` already caches on the full
input set, so repeated calls are cheap; the query does not add a
cache, it removes the hand-assembly.

---

## 4. Pane rects belong in core

**Status: landed** (`cbc4cbc`).

**Problem.** `leaf-ui` computed the two pane rectangles from
`SplitLayout` and then told iced to lay out with `FillPortion(weights)`
— two different notions of the same geometry, one in core and one in
the view. Fractional DPI makes them disagree by a pixel.

**Decision.** `SplitLayout::pane_rects(bounds, metrics) -> [[f32; 4]; 2]`
in core (core has no iced `Rectangle`, so the return is a plain
array). The view switches from `FillPortion(weights)` to
`Length::Fixed` using those rects. `split_pane_widths` is deleted.

**Risk.** Fractional-DPI rounding: fixed lengths derived from core
must sum to the bounds exactly, or a hairline gap appears between
panes. Verify with a screenshot smoke at 1.5× and 2× scale factors
before landing.

---

## 5. Picker actions are commands

**Status: landed** (`14bf5af`).

**Problem.** The picker had its own control path: a
`PickerControlKey` enum carried `Esc` / `Enter { secondary }` /
next / prev / clear / delete-word out to `leaf-ui`, which matched on
it and called engine methods. A duplicate interception in
`keyboard.rs` had to be kept in step with the picker widget, and six
copies of "restore focus to the picker input" were spread across the
control arms.

**Decision.**

- Delete `PickerControlKey`. The actions become registered commands:
  `picker.confirm`, `picker.cancel`, `picker.next`, `picker.prev`,
  `picker.clear_query`, `picker.delete_word`. `CommandInvocation`
  already carries `args: Vec<String>`, so a secondary-confirm flag
  needs no new mechanism.
- Repeat suppression stays in the widget — it is an input detail,
  not a command concern.
- Delete the duplicate interception at `keyboard.rs:172-189`.
- Collapse the six focus-restore copies into `process_engine_commands`.

**Consequence.** The picker is no longer a second command system; it
is a set of commands that happen to be triggered from a modal.

---

## 6. Tile residency has one owner

**Status: landed** (`938f343`).

**Problem.** Residency was decided twice. `TileCache` accepted a
raster, and `leaf-ui` separately checked the reload epoch and called
`note_external_upload` for uploads it made itself. Two places
decided what lived on the GPU.

**Decision.**

- `TileCache::accept(...) -> Accepted | Rejected` — the cache decides
  residency, including the epoch check.
- `handle_worker_event(TileRendered)` pushes
  `EngineEffect::UploadTile { tile_id, width, height, rgba }`; the
  UI uploads what it is told to upload.
- Delete the UI epoch check and `note_external_upload`.

**Cost.** `WorkerEvent::TileRendered` already carries `Arc<[u8]>`, so
routing rasters through the engine is an `Arc` clone, not a copy.

---

## 7. Seams for tests

**Status: landed** (`0493d3c`).

**Problem.** `leaf-ui` has no tests because it has no seams: it
constructs a real clock, a real worker mailbox and a real store
inline. The engine has no tests because it constructs the same
things through `AppState::new`.

**Decision — exactly three seams, no more.**

- `Clock` — `SystemClock` / `TestClock`. Engine time reads and
  backoff checks go through it; `TestClock::advance` moves both the
  monotonic instant and Unix seconds.
- `TileRequests` — three methods (`set_pane_requests`, `clear_pane`,
  `enqueue_single_visible`) with `WorkerMailbox` / `RecordingMailbox`.
- The store stays `Option<StoreHandle>` — no trait. It is optional
  already; a trait would be a second way to say "absent".

`AppState::with_parts(...)` takes the three so a test can build a
state without a window, a worker pool or a database; `AppState::new`
creates the real collaborators and delegates to it.

**Rejected.** A trait for every collaborator. Three seams is the
smallest set that makes the engine testable; more would be
polymorphism without a second implementation.

---

## Terms

Two terms this review introduced are worth keeping fixed:

- **surface** — anything that can capture input: the exclusive
  surface, the picker, the float.
- **exclusive surface** — the one input owner below the picker and
  the float: a document pane, the welcome pane, the library pane, or
  a document submode (visual, magnify, region select, link hints,
  mark prompt).

The picker and the float are sibling slots, not variants of one
enum, because the `Esc` ladder interleaves them. That decision is
recorded in `docs/adr/0001-sibling-picker-and-float-slots.md`, and
the vocabulary lives in `GLOSSARY.md`.

---

## Method

Each candidate was taken to a settled design before any code
changed: the problem stated with evidence, the decision, the
alternatives considered and why they lost, and the cost of the
change. Candidates landed one at a time, each behind
`scripts/check.sh` (fmt + clippy `-D warnings` + tests), each as its
own commit with the reason in the message. A candidate that turned
out to be wrong on contact was re-scoped rather than forced — the
reload cache pruning in candidate 2 is the example: the stale-payload
rules stayed with their payloads, because they inspect payload
internals, and only the genuinely duplicated pruning moved.
