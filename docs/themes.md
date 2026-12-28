# Themes & Typography

`leaf` uses a flat, swap-friendly **Base16** monochrome palette with 0px border radius and 1px hairlines.

## Built-in Themes

| Theme | Description |
| :--- | :--- |
| `Dark` | Default low-glare dark chrome (`#0c0c0c` background, `#6c95b8` accent). |
| `Light` | Crisp light chrome for daytime reading. |
| `Gruvbox` | Warm retro dark palette. |
| `Nord` | Cool arctic dark palette. |

Switch themes live with `SPC u t` (`:picker.themes`) or set `[theme] name = "Nord"` in `~/.config/leaf/config.toml`.

---

## Custom Themes

Drop any `.toml` file into `$XDG_CONFIG_HOME/leaf/themes/<Name>.toml` (e.g. `~/.config/leaf/themes/Catppuccin.toml`) and set `name = "Catppuccin"` under `[theme]`.

```toml
name = "Dark"

# Chrome & text (Base16)
base00 = "#0c0c0c"  # primary background / canvas
base01 = "#141414"  # cards, pickers, floats, header, statusline
base02 = "#222222"  # selection / active row background
base03 = "#242424"  # 1px hairlines & dividers
base04 = "#888888"  # secondary text / marginalia
base05 = "#d8d8d8"  # primary text
base06 = "#ededed"  # emphasized text
base07 = "#ffffff"  # highest-contrast highlight

# Accents (Base16)
base08 = "#c46b6b"  # errors / destructive / app icon
base09 = "#c9a86a"  # warnings / secondary accent
base0A = "#c9a86a"  # highlights / search hits
base0B = "#7ea883"  # success / ok
base0C = "#6c95b8"  # info / secondary link
base0D = "#6c95b8"  # active pane, progress strip, links, fuzzy hits
base0E = "#9e84b8"  # purple highlight / accent
base0F = "#5e5e5e"  # muted chrome

# Document viewport & shaders
border_strong = "#2e2e2e"  # active frame border
page_frame = "#1e1e1e"     # 1px outer frame around stitched pages
dark_paper = "#0f0f0f"     # inverted white-paper target in dark mode
sepia_paper = "#f4ecd8"    # paper tone in sepia mode
sepia_ink = "#3b3228"      # ink tone in sepia mode
```

---

## Typography

By default, `leaf` uses your system's default monospace font (`font_family = ""`).

```toml
[theme]
font_family = "JetBrains Mono"         # system font family name
# font_path = "~/fonts/Iosevka.ttf"    # or load a specific TTF/OTF file directly

[theme.font_sizes]
chrome = 18.0
picker = 18.0
overlay = 16.0
caption = 15.0
```
