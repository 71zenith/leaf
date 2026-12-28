# Offline Read-Aloud (TTS), Dictionary & OCR

## Offline Read-Aloud (Pocket TTS)

`leaf` includes an offline ONNX Runtime + WSOLA read-aloud engine (compiled by default; omit with `--no-default-features`).

### Setup

Place `model.onnx` and `assets.json` in `$XDG_DATA_HOME/leaf/tts/` (typically `~/.local/share/leaf/tts/`), or set `[tts] model_dir` in `config.toml`. You can also fetch the default INT8 English model inside `leaf` via `:tts.download` (or from Quick Settings `SPC t q`).

### Controls

| Key | Command | Description |
| :--- | :--- | :--- |
| `SPC a a` | `tts.toggle` | Start / pause / resume read-aloud from the current page. |
| `SPC a r` | `tts.read_selection` | Read the currently selected text. |
| `SPC a s` | `tts.stop` | Stop playback. |
| `SPC a n` / `p` | `tts.next` / `tts.prev` | Skip to next / previous sentence. |
| `SPC a j` / `k` | `tts.next_paragraph` / `prev_paragraph` | Skip to next / previous paragraph. |
| `SPC a =` / `-` | `tts.speed_up` / `speed_down` | Adjust pitch-preserving WSOLA speed (`0.5x..=2.0x`). |
| `SPC a ]` / `[` | `tts.volume_up` / `volume_down` | Adjust volume (`0.0..=2.0`). |
| `SPC a v` | `tts.voice` | Choose a built-in Pocket TTS preset voice. |
| `SPC a g` | `tts.resume` | Jump to and resume the saved TTS position for this book. |
| `SPC a c` | `tts.toggle_chapter_stop` | Toggle auto-stop at chapter boundaries. |
| `SPC a t` | `tts.sleep` | Toggle sleep timer (defaults to `[tts] default_sleep_minutes`). |
| `SPC a w` | `tts.export` | Export page, selection, or chapter to an offline 16-bit WAV file. |

---

## Yomitan Dictionary Lookup

`leaf` supports offline Yomitan v3 dictionary ZIPs (English, Japanese/CJK, and frequency metadata) stored in `$XDG_DATA_HOME/leaf/dicts.db`.

### Importing Dictionaries

- Import a local `.zip` or directory of `.zip` files: `:dict.import /path/to/dictionary.zip`
- Download starter dictionaries inside `leaf`: `:dict.download`
- Manage priority, enable/disable, or remove imported dictionaries via `:dict.list`, `:dict.toggle <title>`, `:dict.priority <title> <n>`, and `:dict.remove <title>`.

### Looking Up Words

- Press `K` in Normal or Visual mode to look up the word/selection under the cursor.
- Hold the configured hover modifier (`[dict] scan_modifier = "shift"` by default) and hover over text to trigger instant pop-up lookups, including English deinflection and unspaced Japanese/CJK prefix matching.

---

## Region OCR (`[pipes.ocr]`)

`leaf` never bundles OCR binaries; instead, it rasterizes a user-drawn region to a temporary PNG and pipes it to an external `argv` program (zero shell expansion).

Add a `[pipes.ocr]` entry to `~/.config/leaf/config.toml`:

```toml
[pipes.ocr]
program = "tesseract"
args = ["{image}", "stdout", "-l", "eng"]
```

- `SPC o o` (`pipe.ocr`): drag a region on the page, run `[pipes.ocr]`, and copy the recognized text.
- `SPC o d` (`dict.ocr`): drag a region, run `[dict] ocr_pipe`, and send the recognized text directly to the Yomitan dictionary popup.
- `SPC r` (`mode.region_select`): drag a region to copy a crisp rasterized image crop to the clipboard.
