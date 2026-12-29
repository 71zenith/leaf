//! JSON-RPC over Unix socket: `dispatch_rpc`, `StateSnapshot`, and screenshot path confinement.

pub mod mcp;

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::command::{CommandInvocation, CommandRegistry};
use crate::engine::AppState;
use crate::keymap::{LogicalKey, ModifiersState, NamedKey, RawKeyInput};
use crate::pane::SplitLayout;

/// Maximum single JSON-RPC line accepted over IPC or MCP stdio (1 MiB).
pub const MAX_IPC_LINE_BYTES: usize = 1024 * 1024;

/// Commands blocked over IPC unless `--ipc-allow-unsafe` is passed.
pub const UNSAFE_IPC_COMMANDS: &[&str] = &[
    "sys.pipe",
    "library.delete_local",
    "pipe.ocr",
    "dict.ocr",
    "mode.region_select",
    "file.reveal",
    "tts.export",
    "tts.download",
    "dict.download",
];

fn current_uid() -> Option<u32> {
    std::fs::metadata("/proc/self").ok().map(|m| m.uid())
}

/// Directory for default per-PID IPC sockets (`$XDG_RUNTIME_DIR/leaf` or `/tmp/leaf-<uid>`).
pub fn default_socket_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
    {
        return dir.join("leaf");
    }
    let suffix = current_uid()
        .map(|uid| format!("leaf-{uid}"))
        .unwrap_or_else(|| "leaf".to_owned());
    PathBuf::from("/tmp").join(suffix)
}

/// Read a single newline-delimited line up to `max_bytes`.
/// Returns `Ok(0)` on clean EOF, `Err(InvalidData)` if the line exceeds `max_bytes`.
pub fn read_bounded_line(
    reader: &mut impl BufRead,
    max_bytes: usize,
    out: &mut String,
) -> std::io::Result<usize> {
    out.clear();
    let mut limited = reader.take((max_bytes as u64).saturating_add(1));
    let n = limited.read_line(out)?;
    if n > max_bytes {
        out.clear();
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("line exceeds {max_bytes} byte limit"),
        ));
    }
    Ok(n)
}

/// Default client socket path (`latest.sock` symlink to the most recent `ipc-<pid>.sock`).
pub fn default_socket_path() -> PathBuf {
    default_socket_dir().join("latest.sock")
}

/// Per-PID server socket path so multiple `leaf --ipc` windows can coexist.
pub fn pid_socket_path() -> PathBuf {
    default_socket_dir().join(format!("ipc-{}.sock", std::process::id()))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IpcRequest {
    #[serde(default = "default_jsonrpc")]
    pub jsonrpc: String,
    #[serde(default)]
    pub id: Value,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IpcResponse {
    pub jsonrpc: String,
    pub id: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<IpcError>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IpcError {
    pub code: i32,
    pub message: String,
}

fn default_jsonrpc() -> String {
    "2.0".to_owned()
}

impl IpcResponse {
    pub fn ok(id: Value, result: Value) -> Self {
        Self {
            jsonrpc: "2.0".to_owned(),
            id,
            result: Some(result),
            error: None,
        }
    }

    pub fn err(id: Value, code: i32, message: impl Into<String>) -> Self {
        Self {
            jsonrpc: "2.0".to_owned(),
            id,
            result: None,
            error: Some(IpcError {
                code,
                message: message.into(),
            }),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StateSnapshot {
    pub mode: String,
    pub split: String,
    pub render_idle: bool,
    pub window_size: [f32; 2],
    pub panes: Vec<PaneSnapshot>,
    pub buffer: Option<BufferSnapshot>,
    pub library: Option<LibrarySnapshot>,
    pub page_map: Option<PageMapSnapshot>,
    pub search: Option<SearchSnapshot>,
    pub picker: Option<PickerSnapshot>,
    pub float: Option<String>,
    pub toasts: Vec<ToastSnapshot>,
    pub tts_status: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PaneSnapshot {
    pub slot: String,
    pub active: bool,
    pub viewport: [f32; 2],
    pub buffer: Option<BufferSnapshot>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LibrarySnapshot {
    pub view_mode: String,
    pub filter: String,
    pub total_books: usize,
    pub visible_books: usize,
    pub loading: bool,
    pub selected_key: Option<String>,
    pub selected_title: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PageMapSnapshot {
    pub selected_page: usize,
    pub scroll_row: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchSnapshot {
    pub query: String,
    pub hits: usize,
    pub active_hit: Option<usize>,
    pub done: bool,
    pub backward: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BufferSnapshot {
    pub title: String,
    pub path: Option<String>,
    pub kind: String,
    pub page: usize,
    pub page_count: usize,
    pub zoom_mode: String,
    pub shader: String,
    pub spread: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PickerSnapshot {
    pub title: String,
    pub query: String,
    pub count: usize,
    pub selected: usize,
    pub items: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToastSnapshot {
    pub severity: String,
    pub title: String,
    pub body: String,
}

fn buffer_snapshot(engine: &AppState, pane: &crate::pane::Pane) -> Option<BufferSnapshot> {
    let view = pane.effective_view();
    let bid = pane.buffer_id?;
    let buf = engine.buffers().get(bid)?;
    Some(BufferSnapshot {
        title: buf.title.clone(),
        path: Some(buf.path.display().to_string()),
        kind: format!("{:?}", buf.format),
        page: pane.active_page.saturating_add(1) as usize,
        page_count: buf.page_count(),
        zoom_mode: format!("{:?}", view.zoom_mode),
        shader: format!("{:?}", view.shader),
        spread: format!("{:?}", view.spread),
    })
}

pub fn snapshot_state(engine: &AppState) -> StateSnapshot {
    let surfaces = engine.surfaces();
    let mode = format!("{:?}", engine.mode());
    let split = match engine.layout() {
        SplitLayout::Single(_) => "single".to_owned(),
        SplitLayout::Dual { .. } => "dual".to_owned(),
    };

    let active_slot = engine.active_slot();
    let mut panes = Vec::new();
    for slot in [
        crate::pane::SplitSlot::Primary,
        crate::pane::SplitSlot::Secondary,
    ] {
        if slot == crate::pane::SplitSlot::Secondary && !engine.layout().is_dual() {
            continue;
        }
        let p = engine.layout().active_pane(slot);
        panes.push(PaneSnapshot {
            slot: format!("{slot:?}"),
            active: slot == active_slot,
            viewport: [p.last_viewport.0, p.last_viewport.1],
            buffer: buffer_snapshot(engine, p),
        });
    }

    let pane = engine.active_pane();
    let buffer = buffer_snapshot(engine, pane);
    let library = pane.library().map(|lib| {
        let visible_books = lib.visible_sections.iter().map(|s| s.items.len()).sum();
        let selected_title = lib
            .selected_key
            .as_deref()
            .and_then(|k| lib.all_items.iter().find(|it| it.key == k))
            .map(|it| it.title().to_owned());
        LibrarySnapshot {
            view_mode: format!("{:?}", lib.view_mode),
            filter: lib.filter_query.clone(),
            total_books: lib.all_items.len(),
            visible_books,
            loading: lib.loading,
            selected_key: lib.selected_key.clone(),
            selected_title,
        }
    });

    let page_map = engine.page_map().map(|pm| PageMapSnapshot {
        selected_page: pm.selected_page.saturating_add(1) as usize,
        scroll_row: pm.scroll_row,
    });

    let s = engine.search();
    let search = (!s.query.is_empty()).then(|| SearchSnapshot {
        query: s.query.clone(),
        hits: s.hits.len(),
        active_hit: s.active_hit.map(|i| i + 1),
        done: s.done,
        backward: s.backward,
    });

    let picker = engine.picker().map(|p| {
        let items = p
            .candidates
            .iter()
            .take(20)
            .map(|c| c.primary.clone())
            .collect();
        PickerSnapshot {
            title: p.source.title().to_owned(),
            query: p.query.clone(),
            count: p.candidates.len(),
            selected: p.selected,
            items,
        }
    });

    let float = surfaces.float.map(|f| format!("{f:?}"));

    let toasts = engine
        .toasts()
        .items()
        .iter()
        .map(|t| ToastSnapshot {
            severity: format!("{:?}", t.severity),
            title: t.title.clone(),
            body: t.body.clone(),
        })
        .collect();

    let win = &engine.config().raw.window;
    StateSnapshot {
        mode,
        split,
        render_idle: engine.is_render_idle(),
        window_size: [win.width, win.height],
        panes,
        buffer,
        library,
        page_map,
        search,
        picker,
        float,
        toasts,
        tts_status: engine.tts_status_label(),
    }
}

fn param_str<'a>(params: &'a Value, key: &str) -> Option<&'a str> {
    params.get(key).and_then(Value::as_str)
}

fn req_str<'a>(req: &'a IpcRequest, key: &str) -> Result<&'a str, IpcResponse> {
    param_str(&req.params, key)
        .ok_or_else(|| invalid_params(&req.id, format!("missing string parameter '{key}'")))
}

fn param_f32(params: &Value, key: &str, default: f32) -> f32 {
    params
        .get(key)
        .and_then(Value::as_f64)
        .map(|v| v as f32)
        .filter(|v| v.is_finite())
        .unwrap_or(default)
}

fn param_bool(params: &Value, key: &str) -> bool {
    params.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn invalid_params(id: &Value, message: impl Into<String>) -> IpcResponse {
    IpcResponse::err(id.clone(), -32602, message)
}

/// Host context supplied by the UI adapter for one IPC request.
#[derive(Debug, Clone, Copy)]
pub struct IpcContext<'a> {
    pub allow_unsafe: bool,
    pub window_size: [f32; 2],
    pub cache_dir: &'a std::path::Path,
}

/// Typed action returned by `dispatch_rpc` for the UI adapter to execute.
#[derive(Debug)]
pub enum IpcAction {
    Respond(IpcResponse),
    Quit(IpcResponse),
    Screenshot { id: Value, path: PathBuf },
    WaitIdle { id: Value, timeout_ms: u64 },
}

/// Validate a `render.screenshot` destination path. Without `allow_unsafe`,
/// rejects symlinks, `..` components, relative paths, and destinations outside
/// the canonicalized system temp dir or `cache_dir`.
pub fn validate_screenshot_path(
    path_str: &str,
    allow_unsafe: bool,
    cache_dir: &std::path::Path,
) -> Result<PathBuf, &'static str> {
    let out_path = crate::config::expand_tilde(&PathBuf::from(path_str));
    if allow_unsafe {
        return Ok(out_path);
    }
    let has_symlink = out_path
        .ancestors()
        .any(|anc| std::fs::symlink_metadata(anc).is_ok_and(|m| m.file_type().is_symlink()));
    let mut allowed_roots = Vec::new();
    if let Ok(canon_tmp) = std::fs::canonicalize(std::env::temp_dir()) {
        allowed_roots.push(canon_tmp);
    }
    if let Ok(canon_cache) = std::fs::canonicalize(cache_dir) {
        allowed_roots.push(canon_cache);
    }
    let deepest_canon = out_path
        .ancestors()
        .find_map(|anc| std::fs::canonicalize(anc).ok());
    let in_allowed_root = out_path.is_absolute()
        && !out_path
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
        && deepest_canon
            .is_some_and(|canon| allowed_roots.iter().any(|root| canon.starts_with(root)));
    if has_symlink || !in_allowed_root {
        tracing::warn!(
            path = %out_path.display(),
            "blocked render.screenshot outside temp/cache dir without --ipc-allow-unsafe"
        );
        return Err("screenshot path outside temp/cache dir requires --ipc-allow-unsafe");
    }
    Ok(out_path)
}

/// Dispatch any IPC request through one core seam, returning a typed `IpcAction`.
pub fn dispatch_rpc(engine: &mut AppState, req: &IpcRequest, ctx: IpcContext<'_>) -> IpcAction {
    match req.method.as_str() {
        "state.snapshot" => {
            let mut snap = snapshot_state(engine);
            snap.window_size = ctx.window_size;
            match serde_json::to_value(snap) {
                Ok(v) => IpcAction::Respond(IpcResponse::ok(req.id.clone(), v)),
                Err(err) => IpcAction::Respond(IpcResponse::err(
                    req.id.clone(),
                    -32603,
                    format!("snapshot serialize failed: {err}"),
                )),
            }
        }
        "app.quit" => IpcAction::Quit(IpcResponse::ok(req.id.clone(), json!({ "ok": true }))),
        "render.screenshot" => {
            let path_str = match req_str(req, "path") {
                Ok(s) => s,
                Err(resp) => return IpcAction::Respond(resp),
            };
            match validate_screenshot_path(path_str, ctx.allow_unsafe, ctx.cache_dir) {
                Ok(path) => IpcAction::Screenshot {
                    id: req.id.clone(),
                    path,
                },
                Err(msg) => IpcAction::Respond(IpcResponse::err(req.id.clone(), -32001, msg)),
            }
        }
        "render.wait_idle" => {
            if engine.is_render_idle() {
                return IpcAction::Respond(IpcResponse::ok(
                    req.id.clone(),
                    json!({ "ok": true, "idle": true, "timed_out": false }),
                ));
            }
            let timeout_ms = req
                .params
                .get("timeout_ms")
                .and_then(Value::as_u64)
                .unwrap_or(3_000)
                .clamp(50, 14_000);
            IpcAction::WaitIdle {
                id: req.id.clone(),
                timeout_ms,
            }
        }
        _ => match dispatch_core_rpc(engine, req, ctx.allow_unsafe) {
            Some(resp) => IpcAction::Respond(resp),
            None => IpcAction::Respond(IpcResponse::err(
                req.id.clone(),
                -32601,
                format!("method not found: {}", req.method),
            )),
        },
    }
}

/// Handle core-level IPC methods on `AppState`.
/// Returns `None` for UI-only methods (`render.wait_idle`, `render.screenshot`).
pub fn dispatch_core_rpc(
    engine: &mut AppState,
    req: &IpcRequest,
    allow_unsafe: bool,
) -> Option<IpcResponse> {
    tracing::trace!(method = %req.method, id = ?req.id, "IPC RPC dispatch");
    match dispatch_core_result(engine, req, allow_unsafe) {
        Ok(Some(v)) => Some(IpcResponse::ok(req.id.clone(), v)),
        Ok(None) => None,
        Err(e) => Some(e),
    }
}

fn dispatch_core_result(
    engine: &mut AppState,
    req: &IpcRequest,
    allow_unsafe: bool,
) -> Result<Option<Value>, IpcResponse> {
    match req.method.as_str() {
        "ping" => Ok(Some(json!({
            "pong": true,
            "version": env!("CARGO_PKG_VERSION"),
            "pid": std::process::id(),
        }))),
        "state.snapshot" => serde_json::to_value(snapshot_state(engine))
            .map(Some)
            .map_err(|e| IpcResponse::err(req.id.clone(), -32603, e.to_string())),
        "command.run" => {
            let name = req_str(req, "name")?;
            let canonical = CommandRegistry::canonical_name(name)
                .ok_or_else(|| invalid_params(&req.id, format!("unknown command: {name}")))?;
            if !allow_unsafe && UNSAFE_IPC_COMMANDS.contains(&canonical) {
                tracing::warn!(command = canonical, "blocked unsafe command over IPC");
                return Err(IpcResponse::err(
                    req.id.clone(),
                    -32001,
                    format!(
                        "command '{canonical}' is disabled over IPC without --ipc-allow-unsafe"
                    ),
                ));
            }
            let args: Vec<String> = req
                .params
                .get("args")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .or_else(|| {
                    param_str(&req.params, "arg")
                        .filter(|s| !s.is_empty())
                        .map(|s| vec![s.to_owned()])
                })
                .unwrap_or_default();
            tracing::debug!(command = canonical, args = ?args, "IPC executing command");
            let prev_block = engine.ipc_block_unsafe;
            engine.ipc_block_unsafe = !allow_unsafe;
            engine.enqueue_command(CommandInvocation::new(canonical).with_args(args));
            engine.process_commands();
            engine.ipc_block_unsafe = prev_block;
            Ok(Some(json!({ "ok": true, "command": canonical })))
        }
        "picker.query" => {
            let query = req_str(req, "query")?;
            engine.update_picker_query(query.to_owned());
            Ok(Some(json!({ "ok": true })))
        }
        "input.keys" => {
            let keys = req_str(req, "keys")?;
            let prev_block = engine.ipc_block_unsafe;
            engine.ipc_block_unsafe = !allow_unsafe;
            let mut dispatched = 0usize;
            for tok in keys.split_whitespace() {
                let raw = match parse_key_token(tok) {
                    Some(raw) => raw,
                    None => {
                        engine.ipc_block_unsafe = prev_block;
                        return Err(invalid_params(&req.id, format!("invalid key token: {tok}")));
                    }
                };
                if engine.picker().is_some()
                    && let Some(inv) = crate::keymap::resolve_picker_command(
                        &raw,
                        &engine.config().raw.keymap.picker,
                    )
                {
                    engine.enqueue_command(inv);
                    engine.process_commands();
                    dispatched += 1;
                    continue;
                }
                engine.handle_key_press(&raw);
                dispatched += 1;
            }
            engine.ipc_block_unsafe = prev_block;
            tracing::debug!(keys, dispatched, "IPC dispatched key sequence");
            Ok(Some(json!({ "ok": true, "dispatched": dispatched })))
        }
        "input.pointer" => dispatch_pointer_rpc(engine, req, allow_unsafe).map(Some),
        "render.wait_idle" | "render.screenshot" | "app.quit" => Ok(None),
        other => Err(IpcResponse::err(
            req.id.clone(),
            -32601,
            format!("method not found: {other}"),
        )),
    }
}

fn dispatch_pointer_rpc(
    engine: &mut AppState,
    req: &IpcRequest,
    allow_unsafe: bool,
) -> Result<Value, IpcResponse> {
    let prev_block = engine.ipc_block_unsafe;
    engine.ipc_block_unsafe = !allow_unsafe;
    let res = dispatch_pointer_rpc_inner(engine, req);
    engine.ipc_block_unsafe = prev_block;
    res
}

fn dispatch_pointer_rpc_inner(
    engine: &mut AppState,
    req: &IpcRequest,
) -> Result<Value, IpcResponse> {
    let action = req_str(req, "action")?;
    let pane_id = engine.active_pane().id;
    let (x, y) = (
        param_f32(&req.params, "x", 0.0),
        param_f32(&req.params, "y", 0.0),
    );
    let mods = (
        param_bool(&req.params, "shift"),
        param_bool(&req.params, "alt"),
        param_bool(&req.params, "ctrl"),
    );

    tracing::trace!(action, x, y, "IPC pointer action");
    match action {
        "move" => engine.on_pane_pointer_moved_with_mods(pane_id, (x, y), mods),
        "down" => engine.on_pane_pointer_down(pane_id, (x, y)),
        "up" => engine.on_pane_pointer_up_with_mods(pane_id, (x, y), mods),
        "click" => match param_str(&req.params, "button").unwrap_or("left") {
            "left" => {
                engine.on_pane_pointer_down(pane_id, (x, y));
                engine.on_pane_pointer_up_with_mods(pane_id, (x, y), mods);
            }
            "right" => engine.on_pane_right_click(pane_id, (x, y)),
            "middle" => engine.on_pane_middle_click(pane_id, (x, y)),
            other => {
                return Err(invalid_params(
                    &req.id,
                    format!("unknown pointer button: {other}"),
                ));
            }
        },
        "drag" => {
            let to = (
                param_f32(&req.params, "to_x", x),
                param_f32(&req.params, "to_y", y),
            );
            engine.on_pane_pointer_down(pane_id, (x, y));
            engine.on_pane_pointer_moved_with_mods(pane_id, to, mods);
            engine.on_pane_pointer_up_with_mods(pane_id, to, mods);
        }
        "wheel" => {
            let (dx, dy) = (
                param_f32(&req.params, "dx", 0.0),
                param_f32(&req.params, "dy", 0.0),
            );
            if mods.2 {
                let step = engine.config().raw.view.wheel_zoom_step;
                let factor = if dy >= 0.0 { step } else { 1.0 / step };
                engine.handle_wheel_zoom(pane_id, factor, (x, y));
            } else {
                engine.handle_wheel_scroll(pane_id, dx, dy);
            }
        }
        "leave" => engine.on_pointer_left(),
        other => {
            return Err(invalid_params(
                &req.id,
                format!("unknown pointer action: {other}"),
            ));
        }
    }

    Ok(json!({ "ok": true, "action": action }))
}

/// Parse a canonical chord token (`SPC`, `C-d`, `M-x`, `CR`, `ESC`, `j`, `/`) into `RawKeyInput`.
pub fn parse_key_token(token: &str) -> Option<RawKeyInput> {
    let mut modifiers = ModifiersState::default();
    let mut rest = token;
    loop {
        if let Some(r) = rest.strip_prefix("C-") {
            modifiers.control = true;
            rest = r;
        } else if let Some(r) = rest.strip_prefix("M-") {
            modifiers.alt = true;
            rest = r;
        } else if let Some(r) = rest.strip_prefix("S-") {
            modifiers.shift = true;
            rest = r;
        } else {
            break;
        }
    }
    let key = match rest {
        "SPC" | "Space" => LogicalKey::Named(NamedKey::Space),
        "CR" | "RET" | "Enter" => LogicalKey::Named(NamedKey::Enter),
        "ESC" | "Esc" | "Escape" => LogicalKey::Named(NamedKey::Escape),
        "TAB" | "Tab" => LogicalKey::Named(NamedKey::Tab),
        "BS" | "Backspace" => LogicalKey::Named(NamedKey::Backspace),
        "DEL" | "Delete" => LogicalKey::Named(NamedKey::Delete),
        "Up" => LogicalKey::Named(NamedKey::Up),
        "Down" => LogicalKey::Named(NamedKey::Down),
        "Left" => LogicalKey::Named(NamedKey::Left),
        "Right" => LogicalKey::Named(NamedKey::Right),
        "PageUp" => LogicalKey::Named(NamedKey::PageUp),
        "PageDown" => LogicalKey::Named(NamedKey::PageDown),
        "Home" => LogicalKey::Named(NamedKey::Home),
        "End" => LogicalKey::Named(NamedKey::End),
        s if s.chars().count() == 1 => {
            let ch = s.chars().next()?;
            if ch.is_ascii_uppercase() {
                modifiers.shift = true;
            }
            LogicalKey::Character(s.to_owned())
        }
        _ => return None,
    };
    Some(RawKeyInput {
        physical_code: None,
        key,
        modifiers,
        is_repeat: false,
    })
}

/// Bind a Unix domain socket at `path` with `0700` parent dir and `0600` socket permissions.
/// Removes a stale socket file if no server is actively listening on it.
pub fn bind_ipc_listener(path: &Path) -> std::io::Result<UnixListener> {
    if let Some(parent) = path.parent() {
        if !parent.exists() {
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(parent)?;
        }
        let parent_meta = std::fs::symlink_metadata(parent)?;
        if parent_meta.file_type().is_symlink() || !parent_meta.is_dir() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!(
                    "IPC socket dir {} is not a real directory",
                    parent.display()
                ),
            ));
        }
        if let Some(uid) = current_uid()
            && parent_meta.uid() != uid
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                format!(
                    "IPC socket dir {} is owned by uid {} instead of {uid}",
                    parent.display(),
                    parent_meta.uid()
                ),
            ));
        }
        std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700))?;
    }
    if let Ok(meta) = std::fs::symlink_metadata(path) {
        if !meta.file_type().is_socket() {
            tracing::warn!(path = %path.display(), "refusing to overwrite non-socket IPC path");
            return Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                format!("refusing to overwrite non-socket path {}", path.display()),
            ));
        }
        if UnixStream::connect(path).is_ok() {
            tracing::warn!(path = %path.display(), "another leaf IPC server is already listening");
            return Err(std::io::Error::new(
                std::io::ErrorKind::AddrInUse,
                format!(
                    "another leaf IPC server is already listening on {}",
                    path.display()
                ),
            ));
        }
        match std::fs::remove_file(path) {
            Ok(()) => tracing::debug!(path = %path.display(), "removed stale IPC socket"),
            Err(e) => {
                tracing::warn!(path = %path.display(), %e, "failed to remove stale IPC socket")
            }
        }
    }
    let listener = UnixListener::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    tracing::info!(path = %path.display(), "IPC listener bound");
    if path.parent() == Some(default_socket_dir().as_path())
        && path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with("ipc-"))
    {
        let latest = default_socket_path();
        let tmp_latest = latest.with_file_name(format!(".latest.{}.sock.tmp", std::process::id()));
        if let Err(e) = std::fs::remove_file(&tmp_latest)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(path = %tmp_latest.display(), %e, "failed to clear temp latest.sock symlink");
        }
        match std::os::unix::fs::symlink(path, &tmp_latest) {
            Ok(()) => {
                if let Err(e) = std::fs::rename(&tmp_latest, &latest) {
                    tracing::warn!(latest = %latest.display(), %e, "failed to atomically replace latest.sock symlink");
                    let _ = std::fs::remove_file(&tmp_latest);
                } else {
                    tracing::debug!(latest = %latest.display(), target = %path.display(), "updated latest.sock symlink");
                }
            }
            Err(e) => {
                tracing::warn!(latest = %latest.display(), target = %path.display(), %e, "failed to create temp latest.sock symlink")
            }
        }
    }
    Ok(listener)
}

/// Remove a bound IPC socket and clean up `latest.sock` if it points to it.
pub fn cleanup_ipc_socket(path: &Path) {
    if let Ok(meta) = std::fs::symlink_metadata(path)
        && meta.file_type().is_socket()
    {
        match std::fs::remove_file(path) {
            Ok(()) => tracing::debug!(path = %path.display(), "removed IPC socket"),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => tracing::warn!(path = %path.display(), %e, "failed to remove IPC socket"),
        }
    }
    let latest = default_socket_path();
    if let Ok(target) = std::fs::read_link(&latest)
        && target == path
    {
        match std::fs::remove_file(&latest) {
            Ok(()) => tracing::debug!(path = %latest.display(), "removed latest.sock symlink"),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                tracing::warn!(path = %latest.display(), %e, "failed to remove latest.sock symlink")
            }
        }
    }
}

/// Standard base64 encoder for inline MCP image payloads.
pub fn encode_base64(bytes: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// Synchronous Unix-socket JSON-RPC client for `leaf --mcp`, CLI tools, and E2E tests.
pub struct IpcClient {
    path: PathBuf,
    timeout: Duration,
}

impl IpcClient {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            timeout: Duration::from_secs(10),
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn call(&self, method: &str, params: Value) -> std::io::Result<IpcResponse> {
        let mut stream = UnixStream::connect(&self.path)?;
        stream.set_read_timeout(Some(self.timeout))?;
        stream.set_write_timeout(Some(self.timeout))?;
        let req = IpcRequest {
            jsonrpc: "2.0".to_owned(),
            id: json!(1),
            method: method.to_owned(),
            params,
        };
        let mut line = serde_json::to_string(&req)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        line.push('\n');
        stream.write_all(line.as_bytes())?;
        stream.flush()?;

        let mut reader = BufReader::new(stream);
        let mut resp_line = String::new();
        read_bounded_line(&mut reader, MAX_IPC_LINE_BYTES, &mut resp_line)?;
        serde_json::from_str(&resp_line)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::clock::TestClock;
    use crate::config::{Config, XdgDirs};
    use crate::render::RecordingMailbox;

    pub(super) fn test_app() -> AppState {
        let dir = std::env::temp_dir().join(format!("leaf-ipc-xdg-{}", std::process::id()));
        let xdg = XdgDirs {
            config_dir: dir.join("config"),
            data_dir: dir.join("data"),
            cache_dir: dir.join("cache"),
            state_dir: dir.join("state"),
        };
        let (tx, _rx) = futures::channel::mpsc::channel(8);
        AppState::with_parts(
            xdg,
            Config::default(),
            tx,
            Arc::new(TestClock::new()),
            Arc::new(RecordingMailbox::default()),
            None,
        )
    }

    #[test]
    fn parse_key_token_handles_chords_and_specials() {
        let spc = parse_key_token("SPC").expect("SPC");
        assert_eq!(spc.key, LogicalKey::Named(NamedKey::Space));
        assert!(!spc.modifiers.control);

        let cd = parse_key_token("C-d").expect("C-d");
        assert!(cd.modifiers.control);
        assert_eq!(cd.key, LogicalKey::Character("d".to_owned()));

        assert!(parse_key_token("invalid_long_token").is_none());
    }

    #[test]
    fn unsafe_commands_are_blocked_by_default() {
        let mut app = test_app();
        let req = IpcRequest {
            jsonrpc: "2.0".to_owned(),
            id: json!(1),
            method: "command.run".to_owned(),
            params: json!({ "name": "library.delete_local" }),
        };
        let resp = dispatch_core_rpc(&mut app, &req, false).expect("handled");
        assert!(resp.error.is_some());

        // Indirect execution through the Ex picker must also be blocked without --ipc-allow-unsafe.
        let open_ex = IpcRequest {
            jsonrpc: "2.0".to_owned(),
            id: json!(2),
            method: "command.run".to_owned(),
            params: json!({ "name": "picker.ex" }),
        };
        dispatch_core_rpc(&mut app, &open_ex, false).expect("handled");
        let query = IpcRequest {
            jsonrpc: "2.0".to_owned(),
            id: json!(3),
            method: "picker.query".to_owned(),
            params: json!({ "query": "library.delete_local" }),
        };
        dispatch_core_rpc(&mut app, &query, false).expect("handled");
        let confirm = IpcRequest {
            jsonrpc: "2.0".to_owned(),
            id: json!(4),
            method: "command.run".to_owned(),
            params: json!({ "name": "picker.confirm" }),
        };
        dispatch_core_rpc(&mut app, &confirm, false).expect("handled");
        assert!(
            app.toasts()
                .items()
                .iter()
                .any(|t| t.title == "IPC blocked" && t.body.contains("library.delete_local"))
        );
    }

    #[test]
    fn encode_base64_matches_standard_rfc4648() {
        assert_eq!(encode_base64(b""), "");
        assert_eq!(encode_base64(b"f"), "Zg==");
        assert_eq!(encode_base64(b"fo"), "Zm8=");
        assert_eq!(encode_base64(b"foo"), "Zm9v");
        assert_eq!(encode_base64(b"leaf reader"), "bGVhZiByZWFkZXI=");
    }

    #[test]
    fn pointer_rpc_validates_actions_and_dispatches() {
        let mut app = test_app();
        for params in [
            json!({ "action": "move", "x": 100.0, "y": 120.0, "shift": true }),
            json!({ "action": "click", "x": 50.0, "y": 60.0, "button": "left" }),
            json!({ "action": "drag", "x": 10.0, "y": 10.0, "to_x": 80.0, "to_y": 80.0 }),
            json!({ "action": "wheel", "dy": -48.0 }),
            json!({ "action": "leave" }),
        ] {
            let req = IpcRequest {
                jsonrpc: "2.0".to_owned(),
                id: json!(2),
                method: "input.pointer".to_owned(),
                params,
            };
            let resp = dispatch_core_rpc(&mut app, &req, false).expect("handled");
            assert!(resp.error.is_none(), "unexpected error: {:?}", resp.error);
        }

        let bad = IpcRequest {
            jsonrpc: "2.0".to_owned(),
            id: json!(3),
            method: "input.pointer".to_owned(),
            params: json!({ "action": "teleport" }),
        };
        assert!(
            dispatch_core_rpc(&mut app, &bad, false)
                .expect("handled")
                .error
                .is_some()
        );
    }

    #[test]
    fn bind_ipc_listener_refuses_non_socket_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("book.pdf");
        std::fs::write(&file, b"keep-me").expect("write");
        let err = bind_ipc_listener(&file).expect_err("must reject regular file");
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&file).expect("read"), b"keep-me");
    }

    #[test]
    fn read_bounded_line_rejects_oversized_payload() {
        let payload = vec![b'a'; 128];
        let mut cursor = std::io::Cursor::new(payload);
        let mut out = String::new();
        let err = read_bounded_line(&mut cursor, 64, &mut out).expect_err("must reject long line");
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
        assert!(out.is_empty());

        let mut ok_cursor = std::io::Cursor::new(b"hello\n");
        let n = read_bounded_line(&mut ok_cursor, 64, &mut out).expect("short line ok");
        assert_eq!(n, 6);
        assert_eq!(out, "hello\n");
    }

    #[cfg(unix)]
    #[test]
    fn bind_ipc_listener_rejects_symlinked_parent_dir() {
        let dir = tempfile::tempdir().expect("tempdir");
        let real_dir = dir.path().join("real");
        std::fs::create_dir_all(&real_dir).expect("mkdir real");
        let link_dir = dir.path().join("link");
        std::os::unix::fs::symlink(&real_dir, &link_dir).expect("symlink parent");
        let sock = link_dir.join("leaf.sock");
        let err = bind_ipc_listener(&sock).expect_err("must reject symlinked parent");
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
    }

    #[cfg(unix)]
    #[test]
    fn validate_screenshot_path_enforces_temp_cache_and_symlink_confinement() {
        let dir = tempfile::tempdir().expect("tempdir");
        let cache_dir = dir.path().join("cache");
        std::fs::create_dir_all(&cache_dir).expect("mkdir cache");

        let ok_cache = cache_dir.join("shot.png");
        assert!(validate_screenshot_path(ok_cache.to_str().unwrap(), false, &cache_dir).is_ok());

        let traversal = cache_dir.join("../escape.png");
        assert!(validate_screenshot_path(traversal.to_str().unwrap(), false, &cache_dir).is_err());

        let link_dir = cache_dir.join("sym");
        std::os::unix::fs::symlink(dir.path(), &link_dir).expect("symlink");
        let via_sym = link_dir.join("shot.png");
        assert!(validate_screenshot_path(via_sym.to_str().unwrap(), false, &cache_dir).is_err());

        assert!(validate_screenshot_path("/etc/shot.png", false, &cache_dir).is_err());
        assert!(validate_screenshot_path("/etc/shot.png", true, &cache_dir).is_ok());
    }
}
