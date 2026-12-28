# Configuration Reference

`leaf` reads its configuration from `$XDG_CONFIG_HOME/leaf/config.toml` (typically `~/.config/leaf/config.toml`).

- **Deep merge:** You only need to specify the keys you want to override. Missing keys inherit from [`defaults/config.toml`](../defaults/config.toml).
- **Generate a starter file:**
  ```sh
  mkdir -p ~/.config/leaf
  leaf --print-default-config > ~/.config/leaf/config.toml
  ```
- **Reload live:** Run `:config.reload` inside `leaf` (window geometry overrides survive reload).
- **Override per launch:** Pass `--config <path>` or `--no-config`.

---

## Table of Contents

- [`[general]`](#general)
- [`[window]`](#window)
- [`[theme]` & `[theme.font_sizes]`](#theme)
- [`[welcome]`](#welcome)
- [`[view]`](#view)
- [`[epub]`](#epub)
- [`[render]`](#render)
- [`[mouse]`](#mouse)
- [`[search]`](#search)
- [`[picker]`](#picker)
- [`[magnify]`](#magnify)
- [`[page_map]`](#page_map)
- [`[dict]`](#dict)
- [`[tts]`](#tts)
- [`[calibre]`](#calibre)
- [`[discord]`](#discord)
- [`[session]`](#session)
- [`[pipes.*]`](#pipes)
- [`[[rules]]`](#rules)

---

## `[general]`

Core startup, hints, notifications, cursor, and IPC behavior.

| Option | Type | Default | Description |
| :--- | :--- | :--- | :--- |
| `restore_session` | `bool` | `false` | Reopen the last panes and split layout on a bare `leaf` launch. |
| `hint_chars` | `string` | `"asdfghjklweruiop"` | Alphabet used for on-canvas link hints (`f` / `F`). |
| `which_key_enabled` | `bool` | `true` | Show the passive chord-hint popup after pressing a leader prefix. |
| `which_key_delay_ms` | `integer` | `300` | Delay in ms before which-key opens (`0` = instant). |
| `toast_position` | `string` | `"bottom-right"` | Notification corner: `"top-right"`, `"top-left"`, `"bottom-right"`, or `"bottom-left"`. |
| `ipc` | `bool` | `false` | Start the Unix-socket JSON-RPC IPC server automatically on launch. |
| `auto_hide_cursor` | `bool` | `true` | Hide the mouse cursor while reading after inactivity or a key press. |
| `cursor_hide_delay_ms` | `integer` | `2000` | Idle delay in ms before hiding the cursor (`0` = hide on key press only). |

---

## `[window]`

Initial window dimensions (logical pixels).

| Option | Type | Default | Description |
| :--- | :--- | :--- | :--- |
| `width` | `float` | `1280.0` | Initial window width in logical pixels. |
| `height` | `float` | `820.0` | Initial window height in logical pixels. |

---

## `[theme]`

Theme and UI typography. See [`docs/themes.md`](themes.md) for creating custom Base16 themes.

| Option | Type | Default | Description |
| :--- | :--- | :--- | :--- |
| `name` | `string` | `"Dark"` | Built-in theme (`"Dark"`, `"Light"`, `"Gruvbox"`, `"Nord"`) or filename under `$XDG_CONFIG_HOME/leaf/themes/`. |
| `font_family` | `string` | `""` | UI monospace font family name (empty = system default monospace). |
| `font_path` | `string` | `""` | Optional path to a custom `.ttf` / `.otf` font file (supports `~`). |

### `[theme.font_sizes]`

| Option | Type | Default | Description |
| :--- | :--- | :--- | :--- |
| `chrome` | `float` | `18.0` | Header title, chapter label, and statusline text size (px). |
| `picker` | `float` | `18.0` | Picker prompt and candidate rows (marginalia is derived at `-2px`). |
| `overlay` | `float` | `16.0` | Which-key popup and float body text (toast titles derived at `+1px`). |
| `caption` | `float` | `15.0` | Float footers and toast bodies. |

---

## `[welcome]`

Home screen shown when no document is open.

| Option | Type | Default | Description |
| :--- | :--- | :--- | :--- |
| `message` | `string` | `"hello"` | Greeting prefix displayed above the shortcuts list. |
| `show_username` | `bool` | `true` | Append `$USER` after `message`. |
| `shortcuts` | `string[]` | `["SPC f f", "SPC ,", "SPC b", "q"]` | Chord rows displayed on the Welcome screen (resolved from the active keymap). |

---

## `[view]`

Default document layout, shaders, chrome toggles, and scroll/zoom physics. Per-document overrides are remembered automatically in SQLite.

| Option | Type | Default | Description |
| :--- | :--- | :--- | :--- |
| `scroll_mode` | `string` | `"continuous"` | `"continuous"` or `"paged"`. |
| `zoom_mode` | `string` | `"fit_width"` | `"fit_width"` or `"fit_page"`. |
| `spread` | `string` | `"single"` | `"single"` or `"dual"` (two-page spread). |
| `direction` | `string` | `"ltr"` | Reading direction: `"ltr"` or `"rtl"` (manga). |
| `spread_offset` | `bool` | `false` | Isolate the cover page on its own first row in dual spread mode. |
| `crop_margins` | `bool` | `false` | Trim empty page margins via UV cropping. |
| `sync_scroll` | `bool` | `false` | Synchronize scrolling across dual split panes. |
| `shader` | `string` | `"none"` | Page color shader: `"none"`, `"dark"`, or `"sepia"`. |
| `preserve_images` | `bool` | `true` | Keep embedded images and diagrams uninverted in `dark` and `sepia` modes. |
| `highlight_color` | `string` | `"yellow"` | Default highlight color: `"yellow"`, `"green"`, `"blue"`, `"red"`, or `"purple"`. |
| `zen_mode` | `bool` | `false` | Hide header, progress bar, and statusline. |
| `show_header` | `bool` | `true` | Render the top header bar outside zen mode. |
| `show_statusline` | `bool` | `true` | Render the bottom statusline outside zen mode. |
| `show_progress_bar` | `bool` | `true` | Render the thin progress strip with chapter ticks below the header. |
| `smooth_scroll` | `bool` | `true` | Damped smooth scrolling in continuous mode. |
| `auto_scroll_speed_px` | `float` | `45.0` | Hands-free auto-scroll speed (px/sec). |
| `auto_scroll_step_px` | `float` | `15.0` | Speed increment/decrement step for `view.auto_scroll_faster` / `slower` (px/sec). |
| `scroll_step_px` | `float` | `64.0` | Distance scrolled per `h`/`j`/`k`/`l` press (px). |
| `wheel_scroll_px` | `float` | `48.0` | Distance scrolled per mouse wheel line (px). |
| `half_page_ratio` | `float` | `0.5` | Fraction of viewport height scrolled by `C-d` / `C-u`. |
| `zoom_step` | `float` | `1.15` | Multiplier applied by keyboard `+` / `-`. |
| `wheel_zoom_step` | `float` | `1.10` | Multiplier applied by `Ctrl+Wheel`. |

---

## `[epub]`

Fixed virtual page layout and CSS overrides for EPUB documents.

| Option | Type | Default | Description |
| :--- | :--- | :--- | :--- |
| `enabled` | `bool` | `true` | When `false`, publisher CSS wins completely with no overrides. |
| `page_width` | `float` | `480.0` | Virtual EPUB page width in points. |
| `page_height` | `float` | `680.0` | Virtual EPUB page height in points. |
| `margin` | `float` | `36.0` | Virtual page margin in points. |
| `font_size` | `float` | `11.5` | Base reading font size in points. |
| `font_family` | `string` | `""` | Override EPUB reading font family (empty = publisher fonts). |
| `user_css` | `string` | `""` | Extra CSS appended after the baseline stylesheet when `enabled = true`. |

---

## `[render]`

Background MuPDF worker pool and GPU/CPU tile cache budgets.

| Option | Type | Default | Description |
| :--- | :--- | :--- | :--- |
| `worker_threads` | `integer` | `4` | Number of MuPDF rasterization worker threads (`1..=4`). |
| `vram_budget_mb` | `integer` | `1024` | GPU texture residency budget (MB). |
| `ram_budget_mb` | `integer` | `1024` | CPU decoded page cache budget (MB). |
| `prefetch_pages` | `integer` | `24` | Adjacent pages prefetched ahead and behind the viewport. |

---

## `[mouse]`

Mouse button bindings on document links and magnifier exit behavior.

| Option | Type | Default | Description |
| :--- | :--- | :--- | :--- |
| `right_click` | `string` | `"follow"` | Action on right-clicking a link: `"follow"`, `"peek"`, or `"yank"`. |
| `middle_click` | `string` | `"peek"` | Action on middle-clicking a link: `"follow"`, `"peek"`, or `"yank"`. |
| `magnify_click_exit` | `bool` | `true` | Plain left-click exits Magnify mode. |

---

## `[search]`

In-document text search defaults.

| Option | Type | Default | Description |
| :--- | :--- | :--- | :--- |
| `case_mode` | `string` | `"smart"` | `"smart"` (case-insensitive unless uppercase present), `"insensitive"`, or `"sensitive"`. |
| `whole_word` | `bool` | `false` | Match whole words only. |
| `wrap` | `bool` | `true` | Wrap `n` / `N` navigation across document start/end boundaries. |

---

## `[picker]`

Modal picker behavior.

| Option | Type | Default | Description |
| :--- | :--- | :--- | :--- |
| `live_preview` | `bool` | `true` | Temporarily jump the viewport while browsing TOC, search results, or bookmarks. |

---

## `[magnify]`

Magnifier lens defaults (`SPC m`).

| Option | Type | Default | Description |
| :--- | :--- | :--- | :--- |
| `default_zoom` | `float` | `3.0` | Initial lens magnification (`1.5..=6.0`). |
| `zoom_step` | `float` | `0.5` | `+` / `-` and `Ctrl+Wheel` zoom increment in magnify mode. |
| `width` | `float` | `280.0` | Lens width (px). |
| `height` | `float` | `180.0` | Lens height (px). |
| `nudge_px` | `float` | `24.0` | Reticle step size for `h`/`j`/`k`/`l` in magnify mode (px). |

---

## `[page_map]`

Thumbnail overview grid (`SPC p`).

| Option | Type | Default | Description |
| :--- | :--- | :--- | :--- |
| `card_width` | `float` | `136.0` | Target thumbnail card width (`80.0..=320.0` px). |
| `gap` | `float` | `14.0` | Gap between thumbnail cards (`4.0..=40.0` px). |
| `padding` | `float` | `24.0` | Outer viewport padding (`0.0..=80.0` px). |

---

## `[dict]`

Offline Yomitan dictionary popup (`K` or hover + modifier).

| Option | Type | Default | Description |
| :--- | :--- | :--- | :--- |
| `enabled` | `bool` | `true` | Enable Yomitan dictionary lookups. |
| `scan_modifier` | `string` | `"shift"` | Hover-scan modifier: `"shift"`, `"ctrl"`, `"alt"`, or `"none"`. |
| `max_phrase_words` | `integer` | `4` | Maximum words scanned for multi-word phrase lookup (`1..=8`). |
| `ocr_pipe` | `string` | `"ocr"` | Pipe name under `[pipes.*]` used by `dict.ocr` (`SPC o d`). |

---

## `[tts]`

Offline Pocket TTS read-aloud (`SPC a` chords; omitted when built with `--no-default-features`).

| Option | Type | Default | Description |
| :--- | :--- | :--- | :--- |
| `enabled` | `bool` | `true` | Enable offline Pocket TTS playback. |
| `model_dir` | `string` | `""` | Directory containing `model.onnx` and `assets.json` (empty = `$XDG_DATA_HOME/leaf/tts`). |
| `voice` | `string` | `"alba"` | Built-in Pocket TTS preset voice. |
| `speed` | `float` | `1.0` | Pitch-preserving WSOLA playback speed (`0.5..=2.0`). |
| `volume` | `float` | `1.0` | Playback volume multiplier (`0.0..=2.0`). |
| `auto_scroll` | `bool` | `true` | Follow the currently spoken sentence across pages. |
| `skip_headers_footers` | `bool` | `true` | Skip running headers, footers, and standalone page numbers. |
| `stop_at_chapter_end` | `bool` | `false` | Automatically stop playback at chapter boundaries. |
| `default_sleep_minutes` | `integer` | `30` | Default duration in minutes for `tts.sleep` when invoked without arguments (`1..=480`). |

---

## `[calibre]`

Library browser (`SPC f l`) and Calibre metadata integration.

| Option | Type | Default | Description |
| :--- | :--- | :--- | :--- |
| `library_path` | `string` | `""` | Path to a Calibre library directory containing `metadata.db` (empty = disabled). |
| `default_mode` | `string` | `"grid"` | Initial library view: `"grid"` or `"list"`. |
| `card_width` | `float` | `160.0` | Cover card width in grid mode (`110.0..=280.0` px). |
| `format_priority` | `string[]` | `["epub", "pdf", "cbz"]` | Preferred format order when a Calibre book has multiple formats. |

---

## `[discord]`

Optional Discord Rich Presence integration.

| Option | Type | Default | Description |
| :--- | :--- | :--- | :--- |
| `enabled` | `bool` | `false` | Enable Discord Rich Presence. |
| `client_id` | `string` | `""` | Discord application client ID. |
| `hide_title` | `bool` | `false` | Omit the document title from presence status. |
| `show_library` | `bool` | `false` | Show activity while browsing the Library. |
| `debounce_secs` | `integer` | `15` | Seconds before publishing presence updates (`1..=300`). |
| `ignore_paths` | `string[]` | `[]` | Glob patterns excluded from Discord Rich Presence. |

---

## `[session]`

Local reading sessions and statusline ETA estimation.

| Option | Type | Default | Description |
| :--- | :--- | :--- | :--- |
| `enabled` | `bool` | `true` | Auto-start/save reading sessions and track local reading pace. |
| `statusline_eta` | `bool` | `true` | Show estimated remaining reading time in the statusline. |
| `ignore_paths` | `string[]` | `[]` | Glob patterns excluded from session and ETA tracking. |

---

## `[pipes.*]`

Define external commands invoked via `sys.pipe`, `pipe.ocr`, or `dict.ocr`. Arguments are passed directly as an `argv` array (no shell expansion); whole-token placeholders such as `{selection}`, `{image}`, `{path}`, and `{page}` are substituted safely.

```toml
[pipes.ocr]
program = "tesseract"
args = ["{image}", "stdout", "-l", "eng"]
```

---

## `[[rules]]`

Per-file view overrides matched by glob pattern against the filename or path. User `[[rules]]` are prepended ahead of the built-in defaults (first match wins).

```toml
[[rules]]
pattern = "*.cbz"
scroll_mode = "paged"
zoom_mode = "fit_page"
spread = "dual"
direction = "rtl"
spread_offset = true
shader = "none"
```
