# leaf

A keyboard-first reader for paginated and reflowable documents, where input belongs to one **surface** at a time.

## Language

**surface**:
Anything that can capture input: the **exclusive surface**, the **picker**, or the **float**.

**exclusive surface**:
The single input owner below the **picker** and the **float**: a document **pane**, the welcome **pane**, the library **pane**, or a document submode.
_Avoid_: mode

**picker**:
An exclusive modal list that filters and dispatches a command on confirmation.
_Avoid_: modal, popup, palette

**float**:
A scoped overlay anchored above the **exclusive surface** that is either passive (hover) or focused for input.
_Avoid_: tooltip, popover

**buffer**:
A single opened document and its backing state, independent of where it is displayed.
_Avoid_: doc, document handle

**pane**:
A viewport region displaying one **buffer**, the welcome screen, or the library.
_Avoid_: split, window, view

**password prompt**:
A masked **picker** that unlocks one encrypted **buffer**'s document; accepted passwords live only in memory for the session.
_Avoid_: login, unlock dialog

**spread**:
A horizontal group of one or more pages laid out side by side as a single row.
_Avoid_: page pair, row

**tile**:
A rasterized page image at a specific zoom level and **reload epoch**, cached for display.
_Avoid_: bitmap, texture, page image

**reload epoch**:
A monotonically increasing counter for a **buffer** that invalidates stale **tile**s and caches after a file reload.
_Avoid_: generation, version

**page map**:
A full-viewport **exclusive surface** displaying page thumbnails for jumping across a **buffer**.
_Avoid_: thumbnail grid, overview

**workspace**:
A SQLite-persisted split, **buffer**, and page layout (`_last` is reserved for session restore).
_Avoid_: layout preset, session snapshot

**reading session**:
An active stopwatch or countdown tracking elapsed time, unique pages, and reading pace.
_Avoid_: pomodoro, study timer

**margin crop**:
A per-page normalized `[u, v, w, h]` UV crop derived from extracted text and image bounds.
_Avoid_: auto-crop, trim
