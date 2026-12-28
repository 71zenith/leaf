# Library Browser, Calibre & Remote URLs

## Library Browser (`SPC f l`)

Open the Library with `SPC f l` (or launch directly with `leaf --library`). The Library aggregates:

1. **Calibre Library** (optional): reads `metadata.db` directly from `[calibre] library_path` (authors, series, volume numbers, covers, and preferred format order via `[calibre] format_priority`).
2. **Leaf Library**: all local documents you have previously opened, with reading progress and `[MISSING]` indicators if a file was moved or deleted on disk.

### Controls (`[keymap.library]`)

| Key | Command | Description |
| :--- | :--- | :--- |
| `h` / `j` / `k` / `l` | `library.left` / `down` / `up` / `right` | Navigate grid cards or list rows. |
| `{` / `}` | `library.prev_section` / `next_section` | Jump between library sections. |
| `g g` / `G` | `library.first` / `last` | Jump to first / last book. |
| `v` | `library.toggle_view` | Switch between cover `grid` and compact `list` views. |
| `+` / `-` | `library.zoom_in` / `zoom_out` | Resize cover cards in grid mode. |
| `/` / `n` / `N` | `library.filter` / `next` / `prev` | Search by title, author, series, or format (`:libclear` clears). |
| `f` | `link.follow` | Overlay hint badges on visible books to open them directly. |
| `RET` / `C-RET` | `library.open_selected` / `open_selected_split` | Open selected book in current pane or a vertical split. |
| `R` | `library.reload` | Rescan Calibre and local library metadata. |
| `d d` | `library.delete_local` | Remove a local book entry from `leaf`'s history (never deletes the file on disk). |

### Calibre Configuration

```toml
[calibre]
library_path = "~/Calibre Library"
default_mode = "grid"
card_width = 160.0
format_priority = ["epub", "pdf", "cbz"]
```

---

## Remote HTTPS URLs

You can open remote PDF, EPUB, or CBZ files directly via CLI, `:file.open https://...`, or saved workspaces:

- Only `https://` URLs resolving to public unicast IPs are permitted (private/loopback/link-local/CGNAT/ULA targets and non-HTTPS redirects are rejected).
- Downloads are bounded at 512 MiB, written atomically with `fsync`, and cached under `$XDG_CACHE_HOME/leaf/remote/`.
