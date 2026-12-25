use std::hash::{Hash, Hasher};
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use futures::channel::mpsc as async_mpsc;
use leaf_core::ipc::{IpcRequest, IpcResponse, bind_ipc_listener};

pub type IpcReplySlot = Arc<Mutex<Option<mpsc::Sender<IpcResponse>>>>;

#[derive(Debug, Clone)]
pub struct IpcEnvelope {
    pub request: IpcRequest,
    pub reply: IpcReplySlot,
}

impl IpcEnvelope {
    pub fn respond(&self, response: IpcResponse) {
        if let Some(tx) = self.reply.lock().expect("ipc reply lock poisoned").take() {
            let _ = tx.send(response);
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

    std::thread::Builder::new()
        .name("leaf-ipc-server".to_owned())
        .spawn(move || {
            for incoming in listener.incoming() {
                let Ok(stream) = incoming else {
                    break;
                };
                let mut tx = tx.clone();
                std::thread::Builder::new()
                    .name("leaf-ipc-conn".to_owned())
                    .spawn(move || {
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(15)));
                        let _ = stream.set_write_timeout(Some(Duration::from_secs(15)));
                        let Ok(mut writer) = stream.try_clone() else {
                            return;
                        };
                        let reader = BufReader::new(stream);
                        for line in reader.lines() {
                            let Ok(line) = line else {
                                break;
                            };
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
                                        IpcResponse::err(id, -32603, "leaf UI channel closed")
                                    } else {
                                        match reply_rx.recv_timeout(Duration::from_secs(15)) {
                                            Ok(r) => r,
                                            Err(_) => IpcResponse::err(
                                                id,
                                                -32603,
                                                "IPC request timed out waiting for UI",
                                            ),
                                        }
                                    }
                                }
                                Err(e) => IpcResponse::err(
                                    serde_json::Value::Null,
                                    -32700,
                                    format!("parse error: {e}"),
                                ),
                            };
                            if let Ok(mut out) = serde_json::to_string(&resp) {
                                out.push('\n');
                                if writer.write_all(out.as_bytes()).is_err()
                                    || writer.flush().is_err()
                                {
                                    break;
                                }
                            }
                        }
                    })
                    .ok();
            }
        })?;

    Ok(IpcStreamHandle {
        receiver: Arc::new(Mutex::new(Some(rx))),
    })
}

impl Drop for super::LeafApp {
    fn drop(&mut self) {
        if let Some(path) = &self.ipc_socket_path {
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
        for (_seq, (id, reply)) in self.pending_ipc_idle.drain() {
            let resp = IpcResponse::ok(
                id,
                serde_json::json!({ "ok": true, "idle": true, "timed_out": false }),
            );
            if let Some(tx) = reply.lock().expect("ipc reply lock poisoned").take() {
                let _ = tx.send(resp);
            }
        }
    }

    pub(super) fn handle_ipc_request(&mut self, env: IpcEnvelope) -> iced::Task<super::Message> {
        if let Some(mut resp) =
            leaf_core::ipc::dispatch_core_rpc(&mut self.engine, &env.request, self.ipc_allow_unsafe)
        {
            if env.request.method == "state.snapshot"
                && let Some(obj) = resp
                    .result
                    .as_mut()
                    .and_then(serde_json::Value::as_object_mut)
            {
                obj.insert(
                    "window_size".to_owned(),
                    serde_json::json!([self.window_size.width, self.window_size.height]),
                );
            }
            self.sync_pane_viewports();
            let task = self.apply_effects();
            let task = self.focus_picker_if_open(task);
            env.respond(resp);
            return task;
        }

        match env.request.method.as_str() {
            "app.quit" => {
                env.respond(IpcResponse::ok(
                    env.request.id.clone(),
                    serde_json::json!({ "ok": true }),
                ));
                self.engine.shutdown_flush();
                iced::exit()
            }
            "render.screenshot" => {
                let Some(path_str) = env
                    .request
                    .params
                    .get("path")
                    .and_then(serde_json::Value::as_str)
                else {
                    env.respond(IpcResponse::err(
                        env.request.id.clone(),
                        -32602,
                        "missing string parameter 'path'",
                    ));
                    return iced::Task::none();
                };
                let Some(wid) = self.window_id else {
                    env.respond(IpcResponse::err(
                        env.request.id.clone(),
                        -32603,
                        "window not opened yet",
                    ));
                    return iced::Task::none();
                };
                self.ipc_seq = self.ipc_seq.wrapping_add(1);
                let seq = self.ipc_seq;
                let out_path = leaf_core::expand_tilde(&PathBuf::from(path_str));
                self.pending_ipc_screenshots
                    .insert(seq, (out_path, env.request.id.clone(), env.reply.clone()));
                iced::window::screenshot(wid)
                    .map(move |shot| super::Message::IpcScreenshotCaptured(seq, shot))
            }
            "render.wait_idle" => {
                if self.engine.is_render_idle() {
                    env.respond(IpcResponse::ok(
                        env.request.id.clone(),
                        serde_json::json!({ "ok": true, "idle": true, "timed_out": false }),
                    ));
                    return iced::Task::none();
                }
                let timeout_ms = env
                    .request
                    .params
                    .get("timeout_ms")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(3_000)
                    .clamp(50, 15_000);
                self.ipc_seq = self.ipc_seq.wrapping_add(1);
                let seq = self.ipc_seq;
                self.pending_ipc_idle
                    .insert(seq, (env.request.id.clone(), env.reply.clone()));
                super::timers::delayed_task(
                    Duration::from_millis(timeout_ms),
                    seq,
                    super::Message::IpcWaitIdleReady,
                )
            }
            other => {
                env.respond(IpcResponse::err(
                    env.request.id.clone(),
                    -32601,
                    format!("method not found: {other}"),
                ));
                iced::Task::none()
            }
        }
    }
}
