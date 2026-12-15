use std::collections::{BTreeMap, VecDeque};

pub const COMMAND_QUEUE_TICK_CAP: usize = 64;

#[derive(Debug, Clone, PartialEq)]
pub struct CommandInvocation {
    pub name: String,
    pub args: Vec<String>,
    pub count: Option<u32>,
    pub cursor_pane_pos: Option<(f32, f32)>,
}

impl CommandInvocation {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            args: Vec::new(),
            count: None,
            cursor_pane_pos: None,
        }
    }

    pub fn with_args(mut self, args: Vec<String>) -> Self {
        self.args = args;
        self
    }
}

#[derive(Debug, Clone)]
pub struct CommandSpec {
    pub name: &'static str,
    pub description: &'static str,
    pub aliases: &'static [&'static str],
}

#[derive(Debug)]
pub struct CommandRegistry {
    commands: BTreeMap<&'static str, CommandSpec>,
}

impl Default for CommandRegistry {
    fn default() -> Self {
        Self::with_builtins()
    }
}

impl CommandRegistry {
    pub fn with_builtins() -> Self {
        let mut reg = Self {
            commands: BTreeMap::new(),
        };
        for spec in BUILTIN_COMMANDS {
            reg.commands.insert(spec.name, spec.clone());
        }
        reg
    }

    /// Canonical spec for a name or alias (linear scan over the static
    /// builtin table; used at keymap-build time, not per keypress).
    pub fn canonical_name(name: &str) -> Option<&'static str> {
        BUILTIN_COMMANDS
            .iter()
            .find(|s| s.name == name || s.aliases.contains(&name))
            .map(|s| s.name)
    }

    pub fn all(&self) -> impl Iterator<Item = &CommandSpec> {
        self.commands.values()
    }
}

#[derive(Debug, Default)]
pub struct CommandQueue {
    queue: VecDeque<CommandInvocation>,
}

impl CommandQueue {
    pub fn new() -> Self {
        Self {
            queue: VecDeque::new(),
        }
    }

    pub fn push(&mut self, inv: CommandInvocation) {
        self.queue.push_back(inv);
    }

    pub fn pop_capped(&mut self, processed_this_tick: usize) -> Option<CommandInvocation> {
        if processed_this_tick >= COMMAND_QUEUE_TICK_CAP {
            if !self.queue.is_empty() {
                tracing::warn!(
                    dropped = self.queue.len(),
                    "command queue tick cap reached; dropping remaining commands"
                );
            }
            self.queue.clear();
            return None;
        }
        self.queue.pop_front()
    }

    pub fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }

    pub fn len(&self) -> usize {
        self.queue.len()
    }

    pub fn clear(&mut self) {
        self.queue.clear();
    }
}

const BUILTIN_COMMANDS: &[CommandSpec] = &[
    CommandSpec {
        name: "nav.scroll_down",
        description: "Scroll down or next page in paged mode",
        aliases: &[],
    },
    CommandSpec {
        name: "nav.scroll_up",
        description: "Scroll up or previous page in paged mode",
        aliases: &[],
    },
    CommandSpec {
        name: "nav.scroll_left",
        description: "Pan left or turn page by reading direction",
        aliases: &[],
    },
    CommandSpec {
        name: "nav.scroll_right",
        description: "Pan right or turn page by reading direction",
        aliases: &[],
    },
    CommandSpec {
        name: "nav.half_page_down",
        description: "Scroll half viewport height down",
        aliases: &[],
    },
    CommandSpec {
        name: "nav.half_page_up",
        description: "Scroll half viewport height up",
        aliases: &[],
    },
    CommandSpec {
        name: "nav.next_page",
        description: "Jump to next page or spread",
        aliases: &[],
    },
    CommandSpec {
        name: "nav.prev_page",
        description: "Jump to previous page or spread",
        aliases: &[],
    },
    CommandSpec {
        name: "nav.goto_first",
        description: "Jump to first page",
        aliases: &[],
    },
    CommandSpec {
        name: "nav.goto_last",
        description: "Jump to last page (or count page)",
        aliases: &[],
    },
    CommandSpec {
        name: "nav.goto",
        description: "Go to page number or label",
        aliases: &["goto", "g"],
    },
    CommandSpec {
        name: "nav.jump_back",
        description: "Jump back in Jump List (C-o)",
        aliases: &[],
    },
    CommandSpec {
        name: "nav.jump_forward",
        description: "Jump forward in Jump List (C-i)",
        aliases: &[],
    },
    CommandSpec {
        name: "view.zoom_fit_width",
        description: "Fit active spread to pane width",
        aliases: &["fit-width"],
    },
    CommandSpec {
        name: "view.zoom_fit_page",
        description: "Fit active spread inside pane",
        aliases: &["fit-page"],
    },
    CommandSpec {
        name: "view.zoom_in",
        description: "Zoom in by 15%",
        aliases: &[],
    },
    CommandSpec {
        name: "view.zoom_out",
        description: "Zoom out by 15%",
        aliases: &[],
    },
    CommandSpec {
        name: "view.toggle_shader",
        description: "Cycle pane shader (none -> dark -> sepia)",
        aliases: &["shader"],
    },
    CommandSpec {
        name: "view.toggle_dark",
        description: "Toggle Smart Dark Mode shader in active pane",
        aliases: &["dark"],
    },
    CommandSpec {
        name: "view.toggle_spread",
        description: "Toggle single/dual page spread",
        aliases: &["spread"],
    },
    CommandSpec {
        name: "view.toggle_spread_offset",
        description: "Toggle cover page spread offset",
        aliases: &["offset"],
    },
    CommandSpec {
        name: "view.toggle_scroll_mode",
        description: "Toggle continuous/paged scroll mode",
        aliases: &["paged"],
    },
    CommandSpec {
        name: "view.toggle_direction",
        description: "Toggle LTR/RTL reading direction",
        aliases: &["rtl"],
    },
    CommandSpec {
        name: "view.cycle_zoom",
        description: "Cycle zoom mode: fit-width, fit-page, 100%",
        aliases: &[],
    },
    CommandSpec {
        name: "view.toggle_zen",
        description: "Toggle Zen Mode chrome",
        aliases: &["zen"],
    },
    CommandSpec {
        name: "view.settings_menu",
        description: "Toggle the header quick-settings menu",
        aliases: &["settings"],
    },
    CommandSpec {
        name: "view.toggle_smooth_scroll",
        description: "Toggle smooth scrolling in continuous mode",
        aliases: &["smooth"],
    },
    CommandSpec {
        name: "view.set",
        description: "Set pane, theme, or epub option (:set key val)",
        aliases: &["set"],
    },
    CommandSpec {
        name: "pane.split_vertical",
        description: "Split active pane vertically",
        aliases: &["vsplit", "vsp", "vs"],
    },
    CommandSpec {
        name: "pane.focus_next",
        description: "Switch focus between split panes",
        aliases: &[],
    },
    CommandSpec {
        name: "pane.focus_left",
        description: "Focus left split pane",
        aliases: &[],
    },
    CommandSpec {
        name: "pane.focus_right",
        description: "Focus right split pane",
        aliases: &[],
    },
    CommandSpec {
        name: "pane.swap",
        description: "Swap primary and secondary panes",
        aliases: &[],
    },
    CommandSpec {
        name: "pane.shrink",
        description: "Decrease primary split ratio",
        aliases: &[],
    },
    CommandSpec {
        name: "pane.grow",
        description: "Increase primary split ratio",
        aliases: &[],
    },
    CommandSpec {
        name: "pane.close",
        description: "Close active pane (quits if last pane)",
        aliases: &["q", "quit"],
    },
    CommandSpec {
        name: "buffer.welcome",
        description: "Show the welcome screen in the active pane",
        aliases: &["welcome"],
    },
    CommandSpec {
        name: "buffer.close",
        description: "Close active buffer (:bd)",
        aliases: &["bd", "bdelete"],
    },
    CommandSpec {
        name: "file.open",
        description: "Open file path (:e <path>)",
        aliases: &["e", "edit", "open"],
    },
    CommandSpec {
        name: "file.open_dialog",
        description: "Open native file dialog",
        aliases: &[],
    },
    CommandSpec {
        name: "config.reload",
        description: "Hot-reload config.toml preserving WindowOverrides",
        aliases: &["reload"],
    },
    CommandSpec {
        name: "picker.commands",
        description: "Open Command Palette",
        aliases: &[],
    },
    CommandSpec {
        name: "picker.ex",
        description: "Open Ex Command prompt (:)",
        aliases: &[],
    },
    CommandSpec {
        name: "picker.buffers",
        description: "Switch open buffer (MRU)",
        aliases: &["b", "buffers"],
    },
    CommandSpec {
        name: "picker.recent",
        description: "Open recent files",
        aliases: &["recent"],
    },
    CommandSpec {
        name: "picker.toc",
        description: "Open Table of Contents",
        aliases: &["toc"],
    },
    CommandSpec {
        name: "picker.bookmarks",
        description: "Open Bookmarks (local + cross-buffer)",
        aliases: &["marks", "bookmarks"],
    },
    CommandSpec {
        name: "link.follow",
        description: "Show on-canvas link hints and jump (f)",
        aliases: &[],
    },
    CommandSpec {
        name: "link.peek",
        description: "Show on-canvas link hints and peek in float (F)",
        aliases: &[],
    },
    CommandSpec {
        name: "mark.set_prompt",
        description: "Set local (a-z) or global (A-Z) bookmark (m)",
        aliases: &[],
    },
    CommandSpec {
        name: "mark.jump_prompt",
        description: "Jump to local (a-z) or global (A-Z) bookmark (')",
        aliases: &[],
    },
    CommandSpec {
        name: "mark.set",
        description: "Set bookmark register (:mark <reg>)",
        aliases: &["mark", "k"],
    },
    CommandSpec {
        name: "mark.del",
        description: "Delete bookmark register (:delmarks <reg>)",
        aliases: &["delmarks", "delm"],
    },
    CommandSpec {
        name: "picker.search",
        description: "Full-text forward search (/)",
        aliases: &["search"],
    },
    CommandSpec {
        name: "picker.search_backward",
        description: "Full-text backward search (?)",
        aliases: &["search-back"],
    },
    CommandSpec {
        name: "picker.yanks",
        description: "Open persistent Yank List",
        aliases: &["yanks"],
    },
    CommandSpec {
        name: "library.open",
        description: "Open Unified Library (:lib)",
        aliases: &["lib", "library"],
    },
    CommandSpec {
        name: "library.left",
        description: "Move left in Library grid or jump to section start",
        aliases: &[],
    },
    CommandSpec {
        name: "library.right",
        description: "Move right in Library grid or open item in List mode",
        aliases: &[],
    },
    CommandSpec {
        name: "library.down",
        description: "Move down in Library grid or list",
        aliases: &[],
    },
    CommandSpec {
        name: "library.up",
        description: "Move up in Library grid or list",
        aliases: &[],
    },
    CommandSpec {
        name: "library.prev_section",
        description: "Jump to first item of previous series section",
        aliases: &[],
    },
    CommandSpec {
        name: "library.next_section",
        description: "Jump to first item of next series section",
        aliases: &[],
    },
    CommandSpec {
        name: "library.first",
        description: "Jump to first Library item",
        aliases: &[],
    },
    CommandSpec {
        name: "library.last",
        description: "Jump to last Library item",
        aliases: &[],
    },
    CommandSpec {
        name: "library.half_page_down",
        description: "Half-pane scroll down in Library",
        aliases: &[],
    },
    CommandSpec {
        name: "library.half_page_up",
        description: "Half-pane scroll up in Library",
        aliases: &[],
    },
    CommandSpec {
        name: "library.toggle_view",
        description: "Toggle Library Grid / List view",
        aliases: &[],
    },
    CommandSpec {
        name: "library.filter",
        description: "Filter Library items",
        aliases: &[],
    },
    CommandSpec {
        name: "library.filter_next",
        description: "Jump to next visible Library item",
        aliases: &[],
    },
    CommandSpec {
        name: "library.filter_prev",
        description: "Jump to previous visible Library item",
        aliases: &[],
    },
    CommandSpec {
        name: "library.open_selected",
        description: "Open selected Library book in active pane",
        aliases: &[],
    },
    CommandSpec {
        name: "library.open_selected_split",
        description: "Open selected Library book in secondary split",
        aliases: &[],
    },
    CommandSpec {
        name: "library.reload",
        description: "Reload Calibre and Leaf Library off-thread",
        aliases: &[],
    },
    CommandSpec {
        name: "library.delete_local",
        description: "Remove Leaf Library entry from state.db",
        aliases: &[],
    },
    CommandSpec {
        name: "search.next",
        description: "Jump to next search match",
        aliases: &[],
    },
    CommandSpec {
        name: "search.prev",
        description: "Jump to previous search match",
        aliases: &[],
    },
    CommandSpec {
        name: "search.clear",
        description: "Clear search highlights and selection",
        aliases: &[],
    },
    CommandSpec {
        name: "magnify.exit",
        description: "Exit magnify mode",
        aliases: &[],
    },
    CommandSpec {
        name: "magnify.left",
        description: "Nudge magnifier left",
        aliases: &[],
    },
    CommandSpec {
        name: "magnify.right",
        description: "Nudge magnifier right",
        aliases: &[],
    },
    CommandSpec {
        name: "magnify.up",
        description: "Nudge magnifier up",
        aliases: &[],
    },
    CommandSpec {
        name: "magnify.down",
        description: "Nudge magnifier down",
        aliases: &[],
    },
    CommandSpec {
        name: "magnify.narrow",
        description: "Shrink magnifier width",
        aliases: &[],
    },
    CommandSpec {
        name: "magnify.wider",
        description: "Grow magnifier width",
        aliases: &[],
    },
    CommandSpec {
        name: "magnify.shorter",
        description: "Shrink magnifier height",
        aliases: &[],
    },
    CommandSpec {
        name: "magnify.taller",
        description: "Grow magnifier height",
        aliases: &[],
    },
    CommandSpec {
        name: "magnify.zoom_in",
        description: "Zoom magnifier lens in",
        aliases: &[],
    },
    CommandSpec {
        name: "magnify.zoom_out",
        description: "Zoom magnifier lens out",
        aliases: &[],
    },
    CommandSpec {
        name: "selection.yank",
        description: "Copy active selection to clipboard + Yank List",
        aliases: &[],
    },
    CommandSpec {
        name: "mode.magnify",
        description: "Toggle HiDPI Magnify lens submode",
        aliases: &["magnify"],
    },
    CommandSpec {
        name: "mode.region_select",
        description: "Select rectangular page region for pipe",
        aliases: &["region"],
    },
    CommandSpec {
        name: "sys.pipe",
        description: "Run external argv pipe command",
        aliases: &["pipe"],
    },
    CommandSpec {
        name: "pipe.ocr",
        description: "Run system Tesseract OCR on a selected region",
        aliases: &["ocr"],
    },
    CommandSpec {
        name: "dict.lookup_selection",
        description: "Look up selected word or phrase in English dictionaries",
        aliases: &[],
    },
    CommandSpec {
        name: "dict.lookup",
        description: "Look up a word or phrase (:dict <term>)",
        aliases: &["dict"],
    },
    CommandSpec {
        name: "dict.import",
        description: "Import a Yomitan v3 .zip archive or folder (:dict.import <path>)",
        aliases: &[],
    },
    CommandSpec {
        name: "dict.list",
        description: "List installed Yomitan dictionaries",
        aliases: &[],
    },
    CommandSpec {
        name: "dict.toggle",
        description: "Enable or disable a dictionary (:dict.toggle <title>)",
        aliases: &[],
    },
    CommandSpec {
        name: "dict.remove",
        description: "Remove a dictionary (:dict.remove <title>)",
        aliases: &[],
    },
    CommandSpec {
        name: "dict.priority",
        description: "Set dictionary sort priority (:dict.priority <title> <num>)",
        aliases: &[],
    },
    CommandSpec {
        name: "visual.enter",
        aliases: &[],
        description: "Enter visual mode (caret) to select text with the keyboard",
    },
    CommandSpec {
        name: "visual.enter_line",
        aliases: &[],
        description: "Enter visual mode with the caret line selected",
    },
    CommandSpec {
        name: "visual.reselect",
        aliases: &[],
        description: "Re-enter visual mode with the last selection (gv)",
    },
    CommandSpec {
        name: "visual.exit",
        aliases: &[],
        description: "Exit visual mode, keeping the last selection for gv",
    },
    CommandSpec {
        name: "visual.yank",
        aliases: &[],
        description: "Yank the visual selection (or start a yank operator)",
    },
    CommandSpec {
        name: "app.version",
        description: "Show leaf version and build information",
        aliases: &["version"],
    },
    CommandSpec {
        name: "app.quit",
        description: "Flush state and quit immediately (:qa)",
        aliases: &["qa", "qall"],
    },
];
