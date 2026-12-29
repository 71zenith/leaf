//! Async Unix-socket IPC server forwarding requests into `leaf_core::ipc::dispatch_rpc`.

use std::hash::{Hash, Hasher};
use std::io::{BufReader, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use futures::channel::mpsc as async_mpsc;
use leaf_core::ipc::{
    IpcRequest, IpcResponse, MAX_IPC_LINE_BYTES, bind_ipc_listener, read_bounded_line,
};

const MAX_CONCURRENT_IPC_CONNS: usize = 16;

struct ConnGuard(Arc<AtomicUsize>);

impl Drop for ConnGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

pub type IpcReplySlot = Arc<Mutex<Option<mpsc::Sender<IpcResponse>>>>;

#[derive(Debug, Clone)]
pub struct IpcEnvelope {
    pub request: IpcRequest,
    pub reply: IpcReplySlot,
}

impl IpcEnvelope {
    pub fn respond(&self, response: IpcResponse) {
        if let Some(tx) = self.reply.lock().expect("ipc reply lock poisoned").take()
            && tx.send(response).is_err()
        {
            tracing::warn!(id = %self.request.id, method = %self.request.method, "IPC reply receiver dropped");
        }
    }
}

#[derive(Clone)]
pub struct IpcStreamHandle {
    pub receiver: Arc<Mutex<Option<async_mpsc::Receiver<IpcEnvelope>>>>,
}

impl Hash for IpcStreamHandle {
    fn hash<H: Hasher>(&self, state: &mut H) {
        Arc::as_ptr(&self.receiver).hash(state);
    }
}

/// Bind the Unix socket at `socket_path` and spawn a background listener thread
/// that forwards JSON-RPC requests into an `iced`-compatible async stream.
pub fn spawn_ipc_server(socket_path: PathBuf) -> std::io::Result<IpcStreamHandle> {
    let listener = bind_ipc_listener(&socket_path)?;
    let (tx, rx) = async_mpsc::channel::<IpcEnvelope>(64);

    let active_conns = Arc::new(AtomicUsize::new(0));
    std::thread::Builder::new()
        .name("leaf-ipc-server".to_owned())
        .spawn(move || {
            for incoming in listener.incoming() {
                let stream = match incoming {
                    Ok(stream) => stream,
                    Err(err) => {
                        tracing::error!(%err, "IPC accept loop error; stopping listener");
                        break;
                    }
                };
                if active_conns.fetch_add(1, Ordering::AcqRel) >= MAX_CONCURRENT_IPC_CONNS {
                    active_conns.fetch_sub(1, Ordering::AcqRel);
                    tracing::warn!(
                        limit = MAX_CONCURRENT_IPC_CONNS,
                        "dropping IPC connection: concurrency limit reached"
                    );
                    continue;
                }
                let guard = ConnGuard(Arc::clone(&active_conns));
                tracing::debug!("IPC client connected");
                let mut tx = tx.clone();
                if let Err(err) = std::thread::Builder::new()
                    .name("leaf-ipc-conn".to_owned())
                    .spawn(move || {
                        let _guard = guard;
                        if let Err(err) = stream.set_read_timeout(Some(Duration::from_secs(15))) {
                            tracing::warn!(%err, "failed to set IPC read timeout");
                        }
                        if let Err(err) = stream.set_write_timeout(Some(Duration::from_secs(15))) {
                            tracing::warn!(%err, "failed to set IPC write timeout");
                        }
                        let mut writer = match stream.try_clone() {
                            Ok(w) => w,
                            Err(err) => {
                                tracing::warn!(%err, "failed to clone IPC stream");
                                return;
                            }
                        };
                        let mut reader = BufReader::new(stream);
                        let mut line = String::new();
                        loop {
                            match read_bounded_line(&mut reader, MAX_IPC_LINE_BYTES, &mut line) {
                                Ok(0) => break,
                                Ok(_) => {}
                                Err(err) if err.kind() == std::io::ErrorKind::InvalidData => {
                                    tracing::warn!(%err, "IPC request exceeded max line size");
                                    let resp = IpcResponse::err(
                                        serde_json::Value::Null,
                                        -32600,
                                        err.to_string(),
                                    );
                                    if let Ok(mut out) = serde_json::to_string(&resp) {
                                        out.push('\n');
                                        let _ = writer.write_all(out.as_bytes());
                                        let _ = writer.flush();
                                    }
                                    break;
                                }
                                Err(err) => {
                                    tracing::debug!(%err, "IPC read error; closing connection");
                                    break;
                                }
                            }
                            let trimmed = line.trim();
                            if trimmed.is_empty() {
                                continue;
                            }
                            let resp = match serde_json::from_str::<IpcRequest>(trimmed) {
                                Ok(request) => {
                                    let id = request.id.clone();
                                    let (reply_tx, reply_rx) = mpsc::channel();
                                    let env = IpcEnvelope {
                                        request,
                                        reply: Arc::new(Mutex::new(Some(reply_tx))),
                                    };
                                    if futures::executor::block_on(futures::SinkExt::send(
                                        &mut tx, env,
                                    ))
                                    .is_err()
                                    {
                                        tracing::warn!(%id, "IPC UI channel closed");
                                        IpcResponse::err(id, -32603, "leaf UI channel closed")
                                    } else {
                                        match reply_rx.recv_timeout(Duration::from_secs(20)) {
                                            Ok(r) => r,
                                            Err(_) => {
                                                tracing::warn!(%id, "IPC request timed out waiting for UI");
                                                IpcResponse::err(id, -32603, "IPC request timed out waiting for UI")
                                            }
                                        }
                                    }
                                }
                                Err(e) => {
                                    tracing::warn!(%e, "IPC JSON-RPC parse error");
                                    IpcResponse::err(
                                        serde_json::Value::Null,
                                        -32700,
                                        format!("parse error: {e}"),
                                    )
                                }
                            };
                            match serde_json::to_string(&resp) {
                                Ok(mut out) => {
                                    out.push('\n');
                                    if let Err(err) = writer.write_all(out.as_bytes()) {
                                        tracing::warn!(%err, "IPC write error; closing connection");
                                        break;
                                    }
                                    if let Err(err) = writer.flush() {
                                        tracing::warn!(%err, "IPC flush error; closing connection");
                                        break;
                                    }
                                }
                                Err(err) => {
                                    tracing::warn!(%err, "failed to serialize IPC response");
                                }
                            }
                        }
                        tracing::debug!("IPC client disconnected");
                    })
                {
                    tracing::error!(%err, "failed to spawn IPC connection thread");
                }
            }
        })?;

    Ok(IpcStreamHandle {
        receiver: Arc::new(Mutex::new(Some(rx))),
    })
}

impl Drop for super::LeafApp {
    fn drop(&mut self) {
        if let Some(path) = &self.ipc_socket_path {
            tracing::debug!(path = %path.display(), "cleaning up IPC socket on drop");
            leaf_core::ipc::cleanup_ipc_socket(path);
        }
    }
}

impl super::LeafApp {
    /// Wake any `render.wait_idle` IPC callers once the engine reaches an idle render state.
    pub(super) fn resolve_ipc_idle_if_ready(&mut self) {
        if self.pending_ipc_idle.is_empty() || !self.engine.is_render_idle() {
            return;
        }
        tracing::debug!(
            count = self.pending_ipc_idle.len(),
            "resolving pending IPC render.wait_idle requests"
        );
        for (_seq, (id, reply)) in self.pending_ipc_idle.drain() {
            let resp = IpcResponse::ok(
                id,
                serde_json::json!({ "ok": true, "idle": true, "timed_out": false }),
            );
            if let Some(tx) = reply.lock().expect("ipc reply lock poisoned").take()
                && tx.send(resp).is_err()
            {
                tracing::warn!("IPC wait_idle reply receiver dropped");
            }
        }
    }

    pub(super) fn handle_ipc_request(&mut self, env: IpcEnvelope) -> iced::Task<super::Message> {
        let _span =
            tracing::debug_span!("ipc.request", method = %env.request.method, id = %env.request.id)
                .entered();
        tracing::debug!(id = %env.request.id, method = %env.request.method, "handling IPC request");
        let prev_font_path = self.engine.config().raw.theme.font_path.clone();
        let ctx = leaf_core::ipc::IpcContext {
            allow_unsafe: self.ipc_allow_unsafe,
            window_size: [self.window_size.width, self.window_size.height],
            cache_dir: &self.cache_dir,
        };
        match leaf_core::ipc::dispatch_rpc(&mut self.engine, &env.request, ctx) {
            leaf_core::ipc::IpcAction::Respond(resp) => {
                let task = self.finish_engine_step(prev_font_path);
                env.respond(resp);
                task
            }
            leaf_core::ipc::IpcAction::Quit(resp) => {
                tracing::info!(id = %env.request.id, "IPC app.quit received; flushing and exiting");
                env.respond(resp);
                self.engine.shutdown_flush();
                iced::exit()
            }
            leaf_core::ipc::IpcAction::Screenshot { id, path } => {
                let Some(wid) = self.window_id else {
                    env.respond(IpcResponse::err(id, -32603, "window not opened yet"));
                    return iced::Task::none();
                };
                self.ipc_seq = self.ipc_seq.wrapping_add(1);
                let seq = self.ipc_seq;
                self.pending_ipc_screenshots
                    .insert(seq, (path, id, env.reply.clone()));
                iced::window::screenshot(wid)
                    .map(move |shot| super::Message::IpcScreenshotCaptured(seq, shot))
            }
            leaf_core::ipc::IpcAction::WaitIdle { id, timeout_ms } => {
                self.ipc_seq = self.ipc_seq.wrapping_add(1);
                let seq = self.ipc_seq;
                self.pending_ipc_idle.insert(seq, (id, env.reply.clone()));
                super::timers::delayed_task(
                    Duration::from_millis(timeout_ms),
                    seq,
                    super::Message::IpcWaitIdleReady,
                )
            }
        }
    }
}
