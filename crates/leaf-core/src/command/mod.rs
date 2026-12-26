use std::collections::{BTreeMap, VecDeque};

const COMMAND_QUEUE_TICK_CAP: usize = 64;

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

impl CommandSpec {
    const fn new(name: &'static str, description: &'static str) -> Self {
        Self {
            name,
            description,
            aliases: &[],
        }
    }

    const fn with_aliases(
        name: &'static str,
        description: &'static str,
        aliases: &'static [&'static str],
    ) -> Self {
        Self {
            name,
            description,
            aliases,
        }
    }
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
        let mut registry = Self {
            commands: BTreeMap::new(),
        };
        for spec in BUILTIN_COMMANDS {
            registry.commands.insert(spec.name, spec.clone());
        }
        registry
    }

    /// Canonical name for a name or alias; the linear scan only runs at keymap-build time.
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
        tracing::trace!(
            command = %inv.name,
            args = ?inv.args,
            count = ?inv.count,
            queue_len = self.queue.len() + 1,
            "command queued"
        );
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
        let inv = self.queue.pop_front();
        if let Some(ref cmd) = inv {
            tracing::trace!(
                command = %cmd.name,
                remaining = self.queue.len(),
                "command dequeued"
            );
        }
        inv
    }

    pub fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }
}

const BUILTIN_COMMANDS: &[CommandSpec] = &[
    CommandSpec::new("nav.scroll_down", "Scroll down or next page in paged mode"),
    CommandSpec::new("nav.scroll_up", "Scroll up or previous page in paged mode"),
    CommandSpec::new(
        "nav.scroll_left",
        "Pan left or turn page by reading direction",
    ),
    CommandSpec::new(
        "nav.scroll_right",
        "Pan right or turn page by reading direction",
    ),
    CommandSpec::new("nav.half_page_down", "Scroll half viewport height down"),
    CommandSpec::new("nav.half_page_up", "Scroll half viewport height up"),
    CommandSpec::new("nav.next_page", "Jump to next page or spread"),
    CommandSpec::new("nav.prev_page", "Jump to previous page or spread"),
    CommandSpec::new("nav.next_chapter", "Jump to next TOC chapter"),
    CommandSpec::new("nav.prev_chapter", "Jump to previous TOC chapter"),
    CommandSpec::new("nav.goto_first", "Jump to first page"),
    CommandSpec::new("nav.goto_last", "Jump to last page (or count page)"),
    CommandSpec::with_aliases("nav.goto", "Go to page number or label", &["goto", "g"]),
    CommandSpec::new("nav.jump_back", "Jump back in Jump List (C-o)"),
    CommandSpec::new("nav.jump_forward", "Jump forward in Jump List (C-i)"),
    CommandSpec::with_aliases(
        "view.zoom_fit_width",
        "Fit active spread to pane width",
        &["fit-width"],
    ),
    CommandSpec::with_aliases(
        "view.zoom_fit_page",
        "Fit active spread inside pane",
        &["fit-page"],
    ),
    CommandSpec::new("view.zoom_in", "Zoom in by 15%"),
    CommandSpec::new("view.zoom_out", "Zoom out by 15%"),
    CommandSpec::with_aliases(
        "view.toggle_shader",
        "Cycle pane shader (none -> dark -> sepia)",
        &["shader", "dark"],
    ),
    CommandSpec::with_aliases(
        "view.toggle_spread",
        "Toggle single/dual page spread",
        &["spread"],
    ),
    CommandSpec::with_aliases(
        "view.toggle_spread_offset",
        "Toggle cover page spread offset",
        &["offset"],
    ),
    CommandSpec::with_aliases(
        "view.toggle_scroll_mode",
        "Toggle continuous/paged scroll mode",
        &["paged"],
    ),
    CommandSpec::with_aliases(
        "view.toggle_direction",
        "Toggle LTR/RTL reading direction",
        &["rtl"],
    ),
    CommandSpec::new(
        "view.cycle_zoom",
        "Cycle zoom mode: fit-width, fit-page, 100%",
    ),
    CommandSpec::with_aliases("view.toggle_zen", "Toggle Zen Mode chrome", &["zen"]),
    CommandSpec::new("view.toggle_crop", "Toggle smart page margin crop"),
    CommandSpec::new("epub.font_up", "Increase EPUB base font size (+1pt)"),
    CommandSpec::new("epub.font_down", "Decrease EPUB base font size (-1pt)"),
    CommandSpec::with_aliases(
        "view.settings_menu",
        "Toggle the header quick-settings menu",
        &["settings"],
    ),
    CommandSpec::with_aliases(
        "view.toggle_smooth_scroll",
        "Toggle smooth scrolling in continuous mode",
        &["smooth"],
    ),
    CommandSpec::with_aliases(
        "view.toggle_auto_scroll",
        "Toggle hands-free auto-scrolling in continuous mode",
        &["autoscroll"],
    ),
    CommandSpec::new("view.auto_scroll_faster", "Increase auto-scroll speed"),
    CommandSpec::new("view.auto_scroll_slower", "Decrease auto-scroll speed"),
    CommandSpec::with_aliases(
        "view.set",
        "Set pane, theme, or epub option (:set key val)",
        &["set"],
    ),
    CommandSpec::with_aliases(
        "pane.split_vertical",
        "Split active pane vertically",
        &["vsplit", "vsp", "vs"],
    ),
    CommandSpec::new("pane.focus_next", "Switch focus between split panes"),
    CommandSpec::new("pane.swap", "Swap primary and secondary panes"),
    CommandSpec::new(
        "pane.toggle_sync_scroll",
        "Toggle synchronized dual-pane scrolling",
    ),
    CommandSpec::new("pane.shrink", "Decrease primary split ratio"),
    CommandSpec::new("pane.grow", "Increase primary split ratio"),
    CommandSpec::with_aliases(
        "pane.close",
        "Close active pane (quits if last pane)",
        &["q", "quit"],
    ),
    CommandSpec::with_aliases(
        "buffer.welcome",
        "Show the welcome screen in the active pane",
        &["welcome"],
    ),
    CommandSpec::with_aliases(
        "view.page_map",
        "Toggle thumbnail page map grid",
        &["pagemap", "pm", "thumbs"],
    ),
    CommandSpec::with_aliases(
        "buffer.close",
        "Close active buffer (:bd)",
        &["bd", "bdelete"],
    ),
    CommandSpec::with_aliases(
        "file.open",
        "Open file path (:e <path>)",
        &["e", "edit", "open"],
    ),
    CommandSpec::new("file.open_dialog", "Open native file dialog"),
    CommandSpec::with_aliases(
        "config.reload",
        "Hot-reload config.toml preserving WindowOverrides",
        &["reload"],
    ),
    CommandSpec::new("picker.commands", "Open Command Palette"),
    CommandSpec::new("picker.ex", "Open Ex Command prompt (:)"),
    CommandSpec::new(
        "picker.confirm",
        "Confirm the selected picker candidate (secondary arg splits)",
    ),
    CommandSpec::new("picker.cancel", "Close the picker and restore preview"),
    CommandSpec::new("picker.next", "Select the next picker candidate"),
    CommandSpec::new("picker.prev", "Select the previous picker candidate"),
    CommandSpec::new("picker.clear_query", "Clear the picker query"),
    CommandSpec::new(
        "picker.delete_word",
        "Delete the last word of the picker query",
    ),
    CommandSpec::with_aliases(
        "picker.buffers",
        "Switch open buffer or recent file (MRU)",
        &["b", "buffers", "recent"],
    ),
    CommandSpec::with_aliases("picker.toc", "Open Table of Contents", &["toc"]),
    CommandSpec::with_aliases(
        "picker.annotations",
        "Browse bookmarks and highlights",
        &["marks", "bookmarks", "highlights"],
    ),
    CommandSpec::new("link.follow", "Show on-canvas link hints and jump (f)"),
    CommandSpec::new(
        "link.peek",
        "Show on-canvas link hints and peek in float (F)",
    ),
    CommandSpec::new(
        "mark.set_prompt",
        "Set local (a-z) or global (A-Z) bookmark (m)",
    ),
    CommandSpec::new(
        "mark.jump_prompt",
        "Jump to local (a-z) or global (A-Z) bookmark (')",
    ),
    CommandSpec::with_aliases(
        "mark.set",
        "Set bookmark register (:mark <reg>)",
        &["mark", "k"],
    ),
    CommandSpec::with_aliases(
        "mark.del",
        "Delete bookmark register (:delmarks <reg>)",
        &["delmarks", "delm"],
    ),
    CommandSpec::with_aliases("picker.search", "Full-text forward search (/)", &["search"]),
    CommandSpec::with_aliases(
        "picker.search_backward",
        "Full-text backward search (?)",
        &["search-back"],
    ),
    CommandSpec::with_aliases("picker.yanks", "Open persistent Yank List", &["yanks"]),
    CommandSpec::with_aliases(
        "library.open",
        "Open Unified Library (:lib)",
        &["lib", "library"],
    ),
    CommandSpec::new(
        "library.left",
        "Move left in Library grid or jump to section start",
    ),
    CommandSpec::new(
        "library.right",
        "Move right in Library grid or open item in List mode",
    ),
    CommandSpec::new("library.down", "Move down in Library grid or list"),
    CommandSpec::new("library.up", "Move up in Library grid or list"),
    CommandSpec::new(
        "library.prev_section",
        "Jump to first item of previous series section",
    ),
    CommandSpec::new(
        "library.next_section",
        "Jump to first item of next series section",
    ),
    CommandSpec::new("library.first", "Jump to first Library item"),
    CommandSpec::new("library.last", "Jump to last Library item"),
    CommandSpec::new("library.half_page_down", "Half-pane scroll down in Library"),
    CommandSpec::new("library.half_page_up", "Half-pane scroll up in Library"),
    CommandSpec::new("library.toggle_view", "Toggle Library Grid / List view"),
    CommandSpec::new("library.zoom_in", "Increase Library grid cover width"),
    CommandSpec::new("library.zoom_out", "Decrease Library grid cover width"),
    CommandSpec::with_aliases(
        "library.search",
        "Search Library books from any pane",
        &["lsbooks", "books"],
    ),
    CommandSpec::new("library.filter", "Filter Library items"),
    CommandSpec::with_aliases(
        "library.clear_filter",
        "Clear active Library filter",
        &["libclear"],
    ),
    CommandSpec::new("library.filter_next", "Jump to next visible Library item"),
    CommandSpec::new(
        "library.filter_prev",
        "Jump to previous visible Library item",
    ),
    CommandSpec::new(
        "library.open_selected",
        "Open selected Library book in active pane",
    ),
    CommandSpec::new(
        "library.open_selected_split",
        "Open selected Library book in secondary split",
    ),
    CommandSpec::new(
        "library.reload",
        "Reload Calibre and Leaf Library off-thread",
    ),
    CommandSpec::new(
        "library.delete_local",
        "Remove Leaf Library entry from state.db",
    ),
    CommandSpec::new("search.next", "Jump to next search match"),
    CommandSpec::new("search.prev", "Jump to previous search match"),
    CommandSpec::with_aliases(
        "search.clear",
        "Clear search highlights and selection",
        &["noh", "nohl", "nohlsearch"],
    ),
    CommandSpec::new("magnify.exit", "Exit magnify mode"),
    CommandSpec::new("page_map.left", "Move selection left in Page Map"),
    CommandSpec::new("page_map.right", "Move selection right in Page Map"),
    CommandSpec::new("page_map.up", "Move selection up in Page Map"),
    CommandSpec::new("page_map.down", "Move selection down in Page Map"),
    CommandSpec::new("page_map.half_page_down", "Half-page down in Page Map"),
    CommandSpec::new("page_map.half_page_up", "Half-page up in Page Map"),
    CommandSpec::new("page_map.first", "Jump to first page in Page Map"),
    CommandSpec::new("page_map.last", "Jump to last page in Page Map"),
    CommandSpec::new("page_map.open", "Open selected page from Page Map"),
    CommandSpec::new("page_map.exit", "Close Page Map"),
    CommandSpec::new("magnify.left", "Nudge magnifier left"),
    CommandSpec::new("magnify.right", "Nudge magnifier right"),
    CommandSpec::new("magnify.up", "Nudge magnifier up"),
    CommandSpec::new("magnify.down", "Nudge magnifier down"),
    CommandSpec::new("magnify.narrow", "Shrink magnifier width"),
    CommandSpec::new("magnify.wider", "Grow magnifier width"),
    CommandSpec::new("magnify.shorter", "Shrink magnifier height"),
    CommandSpec::new("magnify.taller", "Grow magnifier height"),
    CommandSpec::new("magnify.zoom_in", "Zoom magnifier lens in"),
    CommandSpec::new("magnify.zoom_out", "Zoom magnifier lens out"),
    CommandSpec::new(
        "selection.yank",
        "Copy active selection to clipboard + Yank List",
    ),
    CommandSpec::with_aliases(
        "mode.magnify",
        "Toggle HiDPI Magnify lens submode",
        &["magnify"],
    ),
    CommandSpec::with_aliases(
        "mode.region_select",
        "Select rectangular page region for pipe",
        &["region"],
    ),
    CommandSpec::with_aliases("sys.pipe", "Run external argv pipe command", &["pipe"]),
    CommandSpec::with_aliases(
        "pipe.ocr",
        "Run system Tesseract OCR on a selected region",
        &["ocr"],
    ),
    CommandSpec::with_aliases(
        "dict.lookup",
        "Look up a word, phrase, or active selection (:dict [term])",
        &["dict"],
    ),
    CommandSpec::new(
        "dict.import",
        "Import a Yomitan v3 .zip archive or folder (:dict.import <path>)",
    ),
    CommandSpec::new("dict.list", "List installed Yomitan dictionaries"),
    CommandSpec::new(
        "dict.toggle",
        "Enable or disable a dictionary (:dict.toggle <title>)",
    ),
    CommandSpec::new("dict.remove", "Remove a dictionary (:dict.remove <title>)"),
    CommandSpec::new(
        "dict.priority",
        "Set dictionary sort priority (:dict.priority <title> <num>)",
    ),
    CommandSpec::new("tts.toggle", "Start, pause, or resume TTS read aloud"),
    CommandSpec::new("tts.read_selection", "Read only the active selection aloud"),
    CommandSpec::new("tts.stop", "Stop TTS read aloud"),
    CommandSpec::new("tts.next", "Skip to next TTS sentence"),
    CommandSpec::new("tts.prev", "Skip to previous TTS sentence"),
    CommandSpec::new("tts.next_paragraph", "Skip to next TTS paragraph"),
    CommandSpec::new("tts.prev_paragraph", "Skip to previous TTS paragraph"),
    CommandSpec::with_aliases(
        "session.toggle",
        "Start or stop reading session (:session.toggle [mins])",
        &["session", "timer"],
    ),
    CommandSpec::new("session.pause", "Pause or resume active reading session"),
    CommandSpec::with_aliases(
        "session.stats",
        "Show reading session stats, totals, and recent history",
        &["stats"],
    ),
    CommandSpec::with_aliases("picker.themes", "Switch Base16 color theme", &["theme"]),
    CommandSpec::with_aliases(
        "picker.keymaps",
        "Search active keybindings across modes",
        &["keymaps", "keys", "map"],
    ),
    CommandSpec::with_aliases(
        "discord.toggle",
        "Toggle Discord Rich Presence",
        &["discord"],
    ),
    CommandSpec::with_aliases(
        "workspace.save",
        "Save named workspace (:workspace.save <name>)",
        &["wssave"],
    ),
    CommandSpec::with_aliases(
        "workspace.load",
        "Load named workspace (:workspace.load <name>)",
        &["wsload"],
    ),
    CommandSpec::with_aliases(
        "workspace.delete",
        "Delete named workspace (:workspace.delete <name>)",
        &["wsdel"],
    ),
    CommandSpec::with_aliases("picker.workspaces", "Open saved workspaces picker", &["ws"]),
    CommandSpec::new(
        "search.toggle_case",
        "Cycle search case sensitivity (smart/sensitive/insensitive)",
    ),
    CommandSpec::new(
        "search.toggle_whole_word",
        "Toggle whole-word search matching",
    ),
    CommandSpec::with_aliases(
        "nav.goto_percent",
        "Jump to percentage of document (:nav.goto_percent <0-100>)",
        &["percent"],
    ),
    CommandSpec::new(
        "dict.ocr",
        "OCR a region and look it up in Yomitan dictionaries",
    ),
    CommandSpec::new(
        "view.toggle_preserve_images",
        "Toggle uninverted images in Dark/Sepia mode",
    ),
    CommandSpec::new("view.toggle_header", "Toggle top header bar"),
    CommandSpec::new("view.toggle_statusline", "Toggle bottom statusline"),
    CommandSpec::new("view.toggle_progress_bar", "Toggle progress strip"),
    CommandSpec::new("file.copy_path", "Copy current document path to clipboard"),
    CommandSpec::new("file.reveal", "Open current document folder"),
    CommandSpec::new("tts.speed_up", "Increase TTS playback speed"),
    CommandSpec::new("tts.speed_down", "Decrease TTS playback speed"),
    CommandSpec::new("tts.volume_up", "Increase TTS playback volume"),
    CommandSpec::new("tts.volume_down", "Decrease TTS playback volume"),
    CommandSpec::new("tts.voice", "Choose a built-in TTS voice preset"),
    CommandSpec::with_aliases(
        "tts.resume",
        "Resume TTS from the book's saved position",
        &["ttsresume"],
    ),
    CommandSpec::with_aliases(
        "tts.toggle_chapter_stop",
        "Stop TTS automatically at the end of the current chapter",
        &["ttschapterstop"],
    ),
    CommandSpec::with_aliases(
        "tts.sleep",
        "Set TTS sleep timer in minutes (0 cancels)",
        &["sleep"],
    ),
    CommandSpec::with_aliases(
        "tts.export",
        "Export TTS audio to WAV (page|selection|chapter [path])",
        &["ttsexport"],
    ),
    CommandSpec::new(
        "tts.download",
        "Download Pocket TTS INT8 model files into $XDG_DATA_HOME/leaf/tts",
    ),
    CommandSpec::new(
        "dict.download",
        "Download and import an EN or JP Yomitan dictionary (:dict.download en|jp)",
    ),
    CommandSpec::new(
        "highlight.add",
        "Highlight active selection with optional color and note",
    ),
    CommandSpec::new(
        "highlight.set_color",
        "Set or cycle color of last highlight on page",
    ),
    CommandSpec::new(
        "highlight.remove",
        "Remove a highlight by id or last on current page",
    ),
    CommandSpec::new("highlight.export", "Export document highlights as Markdown"),
    CommandSpec::new(
        "visual.enter",
        "Enter visual mode (caret) to select text with the keyboard",
    ),
    CommandSpec::new(
        "visual.enter_line",
        "Enter visual mode with the caret line selected",
    ),
    CommandSpec::new(
        "visual.reselect",
        "Re-enter visual mode with the last selection (gv)",
    ),
    CommandSpec::with_aliases(
        "app.version",
        "Show leaf version and build information",
        &["version"],
    ),
    CommandSpec::with_aliases(
        "app.quit",
        "Flush state and quit immediately (:qa)",
        &["qa", "qall"],
    ),
];
