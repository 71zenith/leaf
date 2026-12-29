# leaf

<p align="center">
  <img src="assets/leaf.svg" width="72" alt="leaf icon" />
</p>

<p align="center">
  <a href="https://github.com/71zenith/leaf/actions/workflows/ci.yml"><img src="https://github.com/71zenith/leaf/actions/workflows/ci.yml/badge.svg" alt="CI" /></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-c46b6b?style=flat-square" alt="License: MIT" /></a>
  <img src="https://img.shields.io/badge/version-0.11.2-6c95b8?style=flat-square" alt="Version: 0.11.2" />
  <img src="https://img.shields.io/badge/platform-Linux%20(Wayland%20%2F%20X11)-7ea883?style=flat-square" alt="Platform: Linux (Wayland / X11)" />
</p>

<p align="center">
  <strong>Keyboard-driven Linux reader for PDF, EPUB, and CBZ.</strong>
</p>

<p align="center">
  <img src="assets/showcase.png" alt="leaf screenshot" width="100%" />
</p>

## Features

- Dark and sepia modes that leave photos and diagrams uninverted.
- Two-page spreads (with cover offset), right-to-left manga mode, margin cropping, and auto-scroll.
- Vim-style navigation, `SPC` leader menu, `:` command prompt, link hints (`f`), visual text selection, highlights, and a page thumbnail grid (`SPC p`).
- Calibre library browser (`SPC f l`), split panes, saved workspaces, reading sessions, remote URLs, and password-protected PDFs.
- Offline read-aloud with speed control, sleep timer, per-book resume, and WAV export (omit with `--no-default-features`).
- Pop-up Yomitan dictionary (`K`) and region OCR (`SPC o o`, `SPC o d`).
- Control a running window from scripts or editors (`--remote`, `--ipc`, `--mcp`).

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
# Build and install from source
nix develop
cargo build --release
bash scripts/install.sh
```

Write the default config to `~/.config/leaf/config.toml` with `leaf --print-default-config > ~/.config/leaf/config.toml` (user keys merge over [`defaults/config.toml`](defaults/config.toml)).

Prebuilt Linux tarballs (with desktop entry and icons) and AppImages are published on the [GitHub Releases](https://github.com/71zenith/leaf/releases) page.

## Documentation

- [**Configuration Reference**](docs/config.md) — Every `[section]`, option, default, `[pipes.*]`, and `[[rules]]`.
- [**Keymaps & Commands**](docs/keymaps.md) — Mode tables, leader chords, unbinding, and picker shortcuts.
- [**Themes & Typography**](docs/themes.md) — Built-in Base16 themes, custom theme TOML schema, and font overrides.
- [**Reading & Annotations**](docs/reading-and-annotations.md) — Shaders, spreads, margin crop, splits, workspaces, visual mode, highlights, Page Map, and Magnify.
- [**TTS, Dictionary & OCR**](docs/tts-and-dict.md) — Offline Pocket TTS, Yomitan dictionaries, and `[pipes.ocr]` setup.
- [**Library & Calibre**](docs/library-and-calibre.md) — Library browser, Calibre `metadata.db` integration, and remote HTTPS URLs.
- [**CLI, Remote, IPC & MCP**](docs/cli-and-ipc.md) — CLI flags, `--remote`, JSON-RPC 2.0 `--ipc`, and `--mcp` server.

## Keybindings

Press `SPC k` for the searchable keymap list, or `SPC SPC` for the command palette.

| Action | Key |
| :--- | :--- |
| Commands / Prompt / Keymaps | `SPC SPC` · `:` · `SPC k` |
| Open file / Library / Buffers | `SPC f f` · `SPC f l` · `SPC ,` |
| Page overview / TOC / Link hints | `SPC p` · `SPC t t` · `f` |
| Search / Highlights / Annotations | `/` · `SPC h a` · `SPC b` |
| Splits / Workspaces / Sessions | `SPC w v` · `SPC w l` · `SPC e s` |
| Dark mode / Quick settings / Zen | `SPC t d` · `SPC t q` · `SPC t z` |
| Read aloud / Dictionary / OCR | `SPC a a` · `K` · `SPC o o` |

## Development

The workspace is split into `leaf-core` (engine, no UI deps) and `leaf-ui` (`iced` + `wgpu`). See [`docs/architecture.md`](docs/architecture.md), [`AGENTS.md`](AGENTS.md), [`CONTRIBUTING.md`](CONTRIBUTING.md), [`GLOSSARY.md`](GLOSSARY.md), and [`CHANGELOG.md`](CHANGELOG.md).

```sh
just check     # fmt, clippy (-D warnings), tests, and --no-default-features
just release   # check + release build + 4GB cargo-sweep cap
just sweep     # cap target/ at 4GB without dropping hot caches
just e2e       # IPC / --remote / --mcp smoke suite
```

## License

MIT. See [`LICENSE`](LICENSE).
