# Keymaps & Commands

`leaf` is command-first: every keybinding, chord, picker action, and `:` Ex command invokes a registered dot-namespaced command. Press `SPC k` at any time to browse and filter your active keybindings, or `SPC SPC` to open the command palette.

---

## Keymap Tables

Keymaps are configured under `[keymap.<mode>]` in `~/.config/leaf/config.toml`:

| Table | Active when |
| :--- | :--- |
| `[keymap.global]` | Merged under `normal`, `welcome`, and `library` (mode-specific bindings win on the same chord). |
| `[keymap.normal]` | Reading a document. |
| `[keymap.welcome]` | On the Welcome screen. |
| `[keymap.magnify]` | In Magnify mode (`SPC m`). |
| `[keymap.page_map]` | In Page Map thumbnail grid (`SPC p`). |
| `[keymap.library]` | In the Library browser (`SPC f l`). |
| `[keymap.picker]` | Inside any modal picker (`SPC SPC`, `/`, `:`, etc.). |
| `[keymap.visual_remap]` | Remaps single-key tokens inside Visual selection mode (`v` / `V`). |

### Binding Syntax

```toml
[keymap.normal]
# Short form
"J" = "nav.next_page"

# Detailed form (shown in which-key and SPC k)
"SPC t d" = { cmd = "view.toggle_shader", desc = "cycle shader" }

# Unbind a default key
"q" = { unbind = true }
```

- **`SPC`** is the leader key (`Space` never scrolls).
- Modifiers use `C-` (Ctrl), `S-` (Shift), `A-` (Alt), e.g. `C-d`, `C-u`, `C-RET`, `S-TAB`.
- Special keys: `ESC`, `RET`, `TAB`, `BS`, `Up`, `Down`, `Left`, `Right`, `PageUp`, `PageDown`, `Home`, `End`.

---

## Default Bindings

### Global (`[keymap.global]`)

| Key | Command | Description |
| :--- | :--- | :--- |
| `:` | `picker.ex` | Ex command prompt |
| `C-o` / `C-i` | `nav.jump_back` / `nav.jump_forward` | Jump list back / forward |
| `q` | `pane.close` | Close active pane |
| `'` | `mark.jump_prompt` | Jump to bookmark register |
| `SPC SPC` | `picker.commands` | Command palette |
| `SPC ,` | `picker.buffers` | Open buffers & recent files |
| `SPC k` | `picker.keymaps` | Searchable keymaps |
| `SPC b` | `picker.annotations` | Bookmarks & highlights |
| `SPC f f` | `file.open_dialog` | Open file dialog |
| `SPC f l` | `library.open` | Open Library browser |
| `SPC f s` | `library.search` | Search Library |
| `SPC s y` | `picker.yanks` | Yank ring |
| `SPC e s` / `p` / `i` | `session.toggle` / `pause` / `stats` | Reading session controls |
| `SPC t z` / `q` | `view.toggle_zen` / `view.settings_menu` | Zen mode / Quick settings |
| `SPC w v` / `w` / `x` / `s` | `pane.split_vertical` / `focus_next` / `swap` / `toggle_sync_scroll` | Split pane controls |
| `SPC w <` / `>` / `q` | `pane.shrink` / `pane.grow` / `pane.close` | Resize / close split |
| `SPC w n` / `l` | `workspace.save` / `picker.workspaces` | Save / load workspace |
| `SPC q q` | `app.quit` | Quit `leaf` |

### Reading (`[keymap.normal]`)

| Key | Command | Description |
| :--- | :--- | :--- |
| `h` / `j` / `k` / `l` | `nav.scroll_*` | Scroll (also arrow keys) |
| `C-d` / `C-u` | `nav.half_page_down` / `up` | Half-page scroll |
| `PageDown` / `PageUp` | `nav.next_page` / `prev_page` | Next / previous page |
| `] ]` / `[ [` | `nav.next_chapter` / `prev_chapter` | Next / previous chapter |
| `g g` / `G` / `%` | `nav.goto_first` / `goto_last` / `goto_percent` | Jump to start, end, or percentage |
| `a` / `s` / `+` / `-` | `view.zoom_fit_page` / `fit_width` / `zoom_in` / `zoom_out` | Zoom controls |
| `/` / `?` / `n` / `N` | `picker.search` / `search_backward` / `search.next` / `prev` | Search forward / backward |
| `v` / `V` / `g v` | `visual.enter` / `enter_line` / `reselect` | Visual text selection |
| `y` / `C-c` | `selection.yank` | Copy selection |
| `f` / `F` | `link.follow` / `link.peek` | Follow or peek links via hints |
| `m` | `mark.set_prompt` | Set bookmark register |
| `K` | `dict.lookup` | Yomitan dictionary lookup |
| `SPC m` / `SPC p` / `SPC r` | `mode.magnify` / `view.page_map` / `mode.region_select` | Magnify, Page Map, Region select |
| `SPC t d` / `i` / `c` / `s` / `o` / `r` | `view.toggle_shader` / `preserve_images` / `crop` / `spread` / `spread_offset` / `direction` | View & shader toggles |
| `SPC t a` / `=` / `-` | `view.toggle_auto_scroll` / `faster` / `slower` | Auto-scroll controls |
| `SPC t t` / `SPC u t` | `picker.toc` / `picker.themes` | Table of contents / Theme switcher |
| `SPC o o` / `d` | `pipe.ocr` / `dict.ocr` | Region OCR / OCR to dictionary |
| `SPC a a` / `r` / `s` / `n` / `p` | `tts.toggle` / `read_selection` / `stop` / `next` / `prev` | TTS playback |
| `SPC a =` / `-` / `]` / `[` / `v` / `g` / `w` / `t` | `tts.speed_*` / `volume_*` / `voice` / `resume` / `export` / `sleep` | TTS tuning & export |
| `SPC h a` / `c` / `d` / `e` | `highlight.add` / `set_color` / `remove` / `export` | Highlight actions |

### Picker (`[keymap.picker]`)

| Key | Action | Description |
| :--- | :--- | :--- |
| `RET` | `confirm` | Confirm highlighted candidate |
| `C-RET` / `S-RET` / `C-SPC` | `confirm-split` | Open candidate in a split pane |
| `ESC` | `cancel` | Close picker |
| `Down` / `C-n` / `C-j` | `next` | Next candidate |
| `Up` / `C-p` / `C-k` / `S-TAB` | `prev` | Previous candidate |
| `C-u` / `C-w` / `C-BS` | `clear-line` / `delete-word` | Clear query / delete previous word |
| `C-a` / `C-e` | *(built-in)* | Move cursor to start / end of query |
