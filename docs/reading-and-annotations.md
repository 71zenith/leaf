# Reading, Navigation & Annotations

## Formats & Layouts

`leaf` natively renders **PDF**, **EPUB**, and **`.cbz`** archives through MuPDF and a custom `wgpu` shader viewport:

- **Shaders (`SPC t d`):** Cycle `none` → `dark` → `sepia`. In `dark` and `sepia` modes, embedded photos and diagrams stay uninverted when `[view] preserve_images = true` (`SPC t i`).
- **Spreads & Manga (`SPC t s`, `SPC t o`, `SPC t r`):** Toggle single/dual page spreads, cover-page offset, and LTR/RTL reading direction. `.cbz` files automatically default to paged, fit-page, dual RTL with cover offset via `[[rules]]`.
- **Smart Margin Crop (`SPC t c`):** Automatically trims blank margins via UV cropping while keeping text selection, search highlights, link hints, and magnifier aligned.
- **Auto-Scroll (`SPC t a`):** Smooth hands-free scrolling; adjust speed with `SPC t =` / `SPC t -` or stop immediately on manual scroll or `ESC`.
- **Per-Document Memory:** Zoom, shader, spread, cover offset, direction, scroll mode, margin crop, preserve images, and reading position are persisted per document in SQLite (`$XDG_DATA_HOME/leaf/state.db`).

---

## Splits & Workspaces

- **Vertical Splits:** `SPC w v` opens a second pane; `SPC w w` switches focus; `SPC w x` swaps panes; `SPC w <` / `SPC w >` resizes; `SPC w s` toggles synchronized scrolling across both panes; `SPC w q` (or `q`) closes the active pane.
- **Workspaces:** Save the current split layout, open documents, and pages with `SPC w n` (`:workspace.save <name>`), and restore any saved workspace later with `SPC w l` (`:picker.workspaces`).

---

## Visual Selection, Yank Ring & Search

- **Visual Mode:** Press `v` (character) or `V` (line) to select text using Vim motions (`h`/`j`/`k`/`l`, `w`/`b`/`e`, `f`/`t`, text objects); `g v` reselects the last region; `y` or `C-c` copies to the system clipboard and pushes to the persistent yank ring (`SPC s y`).
- **Search:** `/` (forward) or `?` (backward) opens the live-preview search picker with streaming results; `n` / `N` steps through matches; `SPC s c` cycles smart/insensitive/sensitive case; `SPC s w` toggles whole-word matching; `SPC s x` clears search highlights.

---

## Bookmarks & Highlights

- **Registers (Marks):** Press `m` followed by a letter to set a bookmark (`a–z` local to the current document, `A–Z` global across documents). Jump back with `'` + letter, or browse all bookmarks and highlights in `SPC b` (`:picker.annotations`).
- **Highlights:** Select text in Visual mode and press `SPC h a` to save a persistent highlight. Cycle colors (`yellow`, `green`, `blue`, `red`, `purple`) with `SPC h c`, remove with `SPC h d`, or export all highlights for the current document to Markdown with `SPC h e`.

---

## Link Hints, Page Map & Magnify

- **Link Hints:** Press `f` to overlay Base16 hint labels on visible internal/external links and jump to them; press `F` to open a floating `PdfLinkPeek` preview card without losing your place (works with `preserve_images` in dark/sepia mode).
- **Page Map (`SPC p`):** Full-viewport thumbnail grid with Vim navigation (`h`/`j`/`k`/`l`, `C-d`/`C-u`, `g`/`G`), `RET` or click to jump, and `q` / `ESC` to exit.
- **Magnify (`SPC m`):** Floating zoom lens over the page; move with mouse or `h`/`j`/`k`/`l`, resize with `H`/`J`/`K`/`L`, zoom with `+`/`-` or `Ctrl+Wheel`, and exit with `q`, `ESC`, or click.

---

## Reading Sessions & ETA

When `[session] enabled = true`, `leaf` tracks focused reading time, page pace, and remaining-time ETA in the statusline (`[session] statusline_eta = true`). Control timed focus sessions with `SPC e s` (toggle), `SPC e p` (pause/resume), and `SPC e i` (stats card).
