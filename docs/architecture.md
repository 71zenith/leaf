# Architecture & Maintenance Guide

This guide is for a human returning to `leaf` after months away. For canonical domain terms (`surface`, `pane`, `buffer`, `tile`, `reload epoch`, `margin crop`), see [`GLOSSARY.md`](../GLOSSARY.md).

## 1. Two-crate split

`leaf` is split into two workspace crates:

- **`crates/leaf-core`** — the entire reader engine (MuPDF, layout, keymaps, surfaces, commands, search, TTS, dictionary, library, SQLite store, IPC). It has **zero** dependencies on `iced`, `wgpu`, or windowing crates, so 235+ unit and contract tests run in under a second without a GPU.
- **`crates/leaf-ui`** — thin `iced` + custom `wgpu` frontend. It forwards input into `leaf-core`, drains `EngineEffect`s, renders document pages through the custom shader viewport, and draws chrome/pickers/floats.

```text
  input / IPC / worker events
              │
              ▼
   leaf-core::AppState  ──(pending_effects)──▶  leaf-ui::LeafApp::apply_effects
        │                                              │
        ├── TileRequests ──▶ MuPDF WorkerPool          └── wgpu ViewportProgram
        └── StoreHandle  ──▶ SQLite writer thread
```

## 2. Five load-bearing invariants

Keep these five rules intact and almost everything else stays easy to reason about:

1. **One effect path:** Engine methods push `EngineEffect`s into `pending_effects`. `leaf-ui` drains them solely via `drain_pending_effects()` in `app/effects.rs`.
2. **Surfaces own input:** `engine/surface.rs` projects `AppState` into a `Surfaces` snapshot (`exclusive`, `picker`, `float`, `has_search_or_selection`). `InputMode`, `OverlayTier`, and the `Esc` unwind ladder are derived from that snapshot — never stored separately. All submode/float cleanup routes through `invalidate_surfaces(SurfaceInvalidation)`.
3. **Command-first:** Keybindings, chains, modal picker actions (`keymap::resolve_picker_command`), Ex commands, and IPC all enqueue dot-namespaced commands onto `CommandQueue`. `:set` parsing, clamping, and key metadata live in `config/set.rs`.
4. **Core owns geometry & tile residency:** `PaneProjection` (`pane/projection.rs`) owns bidirectional pane ↔ page coordinate math (display scroll + per-pane `margin crop`). `visible_tile_for` (`engine/navigation.rs`) owns crop UV + zoom bucket + tile lookup. `TileCache::accept` solely decides what uploads to or evicts from the GPU.
5. **Three test seams only:** `AppState::with_parts` injects `Clock` (`SystemClock` / `TestClock`), `TileRequests` (`WorkerMailbox` / `RecordingMailbox`, covering all worker jobs and `spawn_background`), and `Option<StoreHandle>`. Read engine time through `Clock`, never `Instant::now()`.

## 3. Threading & persistence

- **Main thread:** owns `AppState` and `LeafApp` with no idle polling. Timers are one-shot tasks keyed by sequence ID; POSIX signals (`SIGINT`/`SIGTERM`/`SIGHUP`) use a self-pipe in `leaf-ui/src/app/timers.rs`.
- **MuPDF worker pool** (`render/pool.rs` + `render/mailbox.rs`): 1–4 threads behind a coalescing priority mailbox. Cancels in-flight rasters via typed `CookieAbortHandle` (`buffer/backend.rs`) and caches open MuPDF documents per thread in an LRU.
- **`main_docs` cache:** synchronous text/link/image extraction on the main thread (never caches failures).
- **SQLite writer** (`store/mod.rs`): single background thread with WAL mode; every exit path flushes and runs `PRAGMA wal_checkpoint(TRUNCATE)`.

## 4. Where to look when changing X

| If you want to change… | Start here |
| --- | --- |
| Default config, keymaps, or tunables | `defaults/config.toml`, `crates/leaf-core/src/config/mod.rs`, `config/sanitize.rs` |
| `:set` options | `crates/leaf-core/src/config/set.rs`, `engine/commands_set.rs` |
| Key routing, chords, or picker keys | `crates/leaf-core/src/keymap/{router.rs,trie.rs,canonical.rs}` |
| `Esc` unwinding or overlay invalidation | `crates/leaf-core/src/engine/surface.rs` |
| Command execution (`nav.*`, `view.*`, `pane.*`, …) | `crates/leaf-core/src/engine/commands.rs` |
| Document opening, password unlock, or EPUB reflow | `crates/leaf-core/src/engine/{open_path.rs,password.rs,reload.rs}` |
| Page layout, spreads, or pane↔page coordinates | `crates/leaf-core/src/pane/{layout.rs,projection.rs,split.rs}` |
| Rendering, tile cache, or worker pool | `crates/leaf-core/src/render/{mailbox.rs,pool.rs,cache.rs,requests.rs}` |
| Custom `wgpu` shader or dark/sepia inversion | `crates/leaf-ui/src/viewport/{mod.rs,pipeline.rs}` |
| Document viewport overlays & link hints | `crates/leaf-ui/src/app/document_view.rs` |
| Quick Settings menu or floats | `crates/leaf-core/src/float.rs`, `engine/settings.rs`, `leaf-ui/src/widgets/float.rs` |
| IPC RPCs or screenshot confinement | `crates/leaf-core/src/ipc/mod.rs`, `leaf-ui/src/app/ipc_server.rs` |
| TTS playback state machine or ONNX backend | `crates/leaf-core/src/engine/tts.rs`, `crates/leaf-core/src/tts/mod.rs` |
| Yomitan dictionary import or lookup | `crates/leaf-core/src/dict/{import.rs,lookup.rs,deinflect.rs}` |
| Library / Calibre browser | `crates/leaf-core/src/library/`, `leaf-ui/src/widgets/library.rs` |
| Cross-boundary contract tests | `crates/leaf-core/tests/contracts/` |

## 5. Daily maintenance commands

Run all commands inside the Nix devshell:

```sh
nix develop --command cargo fmt --all
nix develop --command bash scripts/check.sh --fast   # inner-loop check + tests
nix develop --command bash scripts/check.sh          # full gate (includes --no-default-features)
nix develop --command bash scripts/release.sh        # check + release build + target/ sweep
just e2e                                             # screenshot smoke test via --ipc
```
