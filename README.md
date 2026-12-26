# leaf

<p align="center">
  <img src="assets/leaf.svg" width="72" alt="leaf icon" />
</p>

<p align="center">
  <a href="https://github.com/71zenith/leaf/actions/workflows/ci.yml"><img src="https://github.com/71zenith/leaf/actions/workflows/ci.yml/badge.svg" alt="CI" /></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-c46b6b?style=flat-square" alt="License: MIT" /></a>
  <img src="https://img.shields.io/badge/version-0.11.0-6c95b8?style=flat-square" alt="Version: 0.11.0" />
  <img src="https://img.shields.io/badge/platform-Linux%20%2F%20Wayland-7ea883?style=flat-square" alt="Platform: Linux / Wayland" />
</p>

<p align="center">
  <strong>Keyboard-first Linux reader for PDF, EPUB, and <code>.cbz</code>.</strong><br />
  Safe Rust <code>mupdf</code> · custom <code>wgpu</code> shader viewport · Base16 monochrome UI · offline ONNX TTS.
</p>

<p align="center">
  <img src="assets/showcase.png" alt="leaf screenshot" width="100%" />
</p>

## Why leaf

- **Sharp `wgpu` viewport** — HiDPI tiled rendering, spreads with cover offset, RTL, smart margin crop, auto-scroll, auto-hide cursor, and Dark/Sepia shaders that **preserve embedded images**.
- **Modal & command-first** — `SPC` leader with `which-key`, Ex commands (`:`), fuzzy pickers, on-canvas link hints (`f`), visual text objects, highlights, and a full-viewport page map (`SPC p`).
- **Built for real libraries** — Calibre grid/list browser (`SPC f l`), remote `http(s)` URLs, encrypted PDFs, named workspaces, and reading sessions.
- **Offline Pocket TTS** — local INT8 ONNX synthesis with WSOLA speed (`0.5–2.0×`), per-book resume, sleep timer, and WAV export (`--no-default-features` to omit).
- **Dictionaries & OCR** — Yomitan lookups (`K`) and external OCR pipes (`SPC o o` / `SPC o d`).
- **IPC, `--remote`, MCP & logging** — Unix-socket JSON-RPC (`--ipc`), single-command remote control (`--remote`), stdio MCP server (`--mcp`), structured `tracing` logs (`--log-level`, `--log-stderr`, `$XDG_STATE_HOME/leaf/leaf.log`), and E2E testing (`just e2e`).

## Install

```sh
# Run directly with Nix
nix run github:71zenith/leaf -- [OPTIONS] [path ...]
```

```nix
# NixOS flake input
leaf.url = "github:71zenith/leaf";
# configuration.nix
environment.systemPackages = [ inputs.leaf.packages.${pkgs.system}.default ];
```

```sh
# Build & install from source
nix develop
cargo build --release
bash scripts/install.sh
```

Generate a starter config with `leaf --print-default-config > ~/.config/leaf/config.toml` (overrides [`defaults/config.toml`](defaults/config.toml)).

## Keybindings

Press `SPC k` in-app for the searchable keymap picker, or `SPC SPC` for the command palette.

| Action | Key |
| :--- | :--- |
| Command palette / Ex / Keymaps | `SPC SPC` · `:` · `SPC k` |
| Open file / Library / Buffers | `SPC f f` · `SPC f l` · `SPC ,` |
| Page map / TOC / Link hints | `SPC p` · `SPC t t` · `f` |
| Search / Highlights / Annotations | `/` · `SPC h a` · `SPC b` |
| Splits / Workspaces / Sessions | `SPC w v` · `SPC w l` · `SPC e s` |
| Shader / Quick settings / Zen | `SPC t d` · `SPC t q` · `SPC t z` |
| TTS / Dictionary / OCR | `SPC a a` · `K` · `SPC o o` |

## Development

Split into `leaf-core` (engine, zero UI deps) and `leaf-ui` (`iced` + `wgpu`). See [`AGENTS.md`](AGENTS.md), [`CONTRIBUTING.md`](CONTRIBUTING.md), [`GLOSSARY.md`](GLOSSARY.md), and [`CHANGELOG.md`](CHANGELOG.md).

```sh
just check     # fmt + clippy -D warnings + tests + feature matrix
just release   # incremental check + thin-LTO release + 4GB cargo-sweep cap
just sweep     # cap target/ at 4GB while preserving hot incremental caches
just e2e       # deterministic IPC / --remote / --mcp E2E smoke test
```

## License

MIT — see [`LICENSE`](LICENSE).
