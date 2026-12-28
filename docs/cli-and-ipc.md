# CLI, Remote Control, IPC & MCP

`leaf` can be driven from the command line, controlled remotely from editors/scripts (VimTeX, Typst, shell), or automated over JSON-RPC 2.0 and MCP.

---

## CLI Options

```sh
leaf [OPTIONS] [PATH ...]
```

| Flag | Description |
| :--- | :--- |
| `-c, --config <PATH>` | Load an alternate `config.toml` (persists across `:config.reload`). |
| `--no-config` | Ignore user `config.toml` and run with built-in defaults. |
| `--print-default-config` | Print the embedded default `config.toml` to stdout and exit. |
| `-p, --page <PAGE>` | Jump to a 1-based page number or PDF page label on the first opened file. |
| `--library` | Open directly into the Library browser. |
| `--zen` | Start in zen mode (hides header, progress bar, and statusline). |
| `--log-level <LEVEL>` | Set log verbosity: `error`, `warn`, `info`, `debug`, or `trace`. Logs write to `$XDG_STATE_HOME/leaf/leaf.log`. |
| `--log-stderr` | Mirror structured logs to stderr in addition to the log file. |
| `--ipc[=PATH]` | Enable the Unix-socket JSON-RPC 2.0 server (defaults to `$XDG_RUNTIME_DIR/leaf/ipc-<pid>.sock` with a `latest.sock` symlink). |
| `--ipc-allow-unsafe` | Allow shell-spawning, file-deleting, and download commands over IPC. |
| `--remote <CMD> [ARGS...]` | Send a registered command to a running `leaf --ipc` instance and print the JSON response. |
| `--mcp` | Run as a stdio MCP (`2024-11-05`) server proxying to the `--ipc` Unix socket. |

Multiple files passed on the command line open in order (with the first focused). HTTPS URLs (`https://...`) are downloaded atomically into `$XDG_CACHE_HOME/leaf/remote/` and opened.

---

## Remote Control (`--remote`)

Launch `leaf` with IPC enabled (or set `[general] ipc = true` in `config.toml`):

```sh
leaf --ipc paper.pdf
```

Send commands from another terminal, script, or editor:

```sh
leaf --remote nav.goto 12
leaf --remote view.toggle_shader
leaf --remote pane.split_vertical
leaf --remote file.open /path/to/other.pdf
```

To target a specific socket instead of `latest.sock`:

```sh
leaf --ipc=/tmp/leaf-tex.sock --remote nav.goto 5
```

---

## Unix-Socket JSON-RPC 2.0 (`--ipc`)

The socket is created with `0600` permissions inside a `0700` directory, refuses symlink ancestors and non-socket paths, caps concurrent connections at 16, and bounds each newline-delimited JSON-RPC request to 1 MiB.

### Supported Methods

| Method | Description |
| :--- | :--- |
| `ping` | Health check (`{ "pong": true }`). |
| `state.snapshot` | Full state snapshot: mode, split layout, `render_idle`, `window_size`, panes, buffer, library, page map, search, picker, float, toasts, and TTS state. |
| `command.run` | Execute any registered command (`{ "name": "nav.goto", "args": ["3"] }`). |
| `input.keys` | Send a key sequence (`{ "keys": "SPC t d" }`). |
| `input.pointer` | Inject pointer events (`move`, `down`, `up`, `click`, `drag`, `wheel`, `leave`) with optional modifiers. |
| `picker.query` | Update the active modal picker query. |
| `render.wait_idle` | Event-driven wait until all visible tile rasters finish (`{ "timeout_ms": 3000 }`). |
| `render.screenshot` | Capture the window as PNG (`{ "path": "/tmp/shot.png" }`). Without `--ipc-allow-unsafe`, output paths are confined to canonicalized temp/cache roots. |
| `app.quit` | Trigger a clean shutdown (flushes SQLite state and removes the socket). |

### Unsafe Command Gating

Without `--ipc-allow-unsafe`, destructive, shell-spawning, and network-download commands are blocked over IPC:
`sys.pipe`, `library.delete_local`, `pipe.ocr`, `dict.ocr`, `mode.region_select`, `file.reveal`, `tts.export`, `tts.download`, and `dict.download`.

---

## Stdio MCP Server (`--mcp`)

`leaf --mcp` exposes the running `leaf --ipc` window as Model Context Protocol tools:

- `leaf_ping`
- `leaf_get_state`
- `leaf_run_command`
- `leaf_send_keys`
- `leaf_pointer`
- `leaf_picker_query`
- `leaf_wait_idle`
- `leaf_screenshot` (returns inline base64 PNG image content)
- `leaf_quit`
