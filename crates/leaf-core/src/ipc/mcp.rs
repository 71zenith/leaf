use std::io::{BufRead, Write};
use std::path::PathBuf;

use serde_json::{Value, json};

use super::IpcClient;

const MCP_PROTOCOL_VERSION: &str = "2024-11-05";

/// Run a thin stdio MCP server that proxies tool calls to a running `leaf --ipc` Unix socket.
pub fn run_mcp_stdio(socket_path: PathBuf) -> std::io::Result<()> {
    tracing::info!(socket = %socket_path.display(), "MCP stdio server starting");
    let client = IpcClient::new(socket_path);
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut out = stdout.lock();

    for line in stdin.lock().lines() {
        let line = line?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let msg: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!(%e, "MCP JSON parse error");
                let err = json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": { "code": -32700, "message": format!("parse error: {e}") }
                });
                writeln!(out, "{err}")?;
                out.flush()?;
                continue;
            }
        };

        let Some(resp) = handle_mcp_message(&client, &msg) else {
            continue;
        };
        writeln!(out, "{resp}")?;
        out.flush()?;
    }
    tracing::info!("MCP stdio server reached EOF");
    Ok(())
}

/// Process a single MCP JSON-RPC message; returns `None` for notifications.
pub fn handle_mcp_message(client: &IpcClient, msg: &Value) -> Option<Value> {
    let id = msg.get("id").cloned();
    let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
    let params = msg.get("params").cloned().unwrap_or(Value::Null);

    // JSON-RPC notifications have no `id` and expect no reply.
    let id = id?;

    match method {
        "initialize" => Some(json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "protocolVersion": MCP_PROTOCOL_VERSION,
                "capabilities": { "tools": {} },
                "serverInfo": {
                    "name": "leaf-mcp",
                    "version": env!("CARGO_PKG_VERSION")
                }
            }
        })),
        "ping" => Some(json!({ "jsonrpc": "2.0", "id": id, "result": {} })),
        "tools/list" => Some(json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": { "tools": tool_definitions() }
        })),
        "tools/call" => Some(handle_tool_call(client, id, &params)),
        other => {
            tracing::warn!(method = other, "MCP unknown method");
            Some(json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": -32601, "message": format!("method not found: {other}") }
            }))
        }
    }
}

fn handle_tool_call(client: &IpcClient, id: Value, params: &Value) -> Value {
    let Some(name) = params.get("name").and_then(Value::as_str) else {
        tracing::warn!("MCP tools/call missing tool name");
        return json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": -32602, "message": "missing tool name" }
        });
    };
    let args = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));

    let rpc_method = match name {
        "leaf_ping" => "ping",
        "leaf_run_command" => "command.run",
        "leaf_send_keys" => "input.keys",
        "leaf_pointer" => "input.pointer",
        "leaf_picker_query" => "picker.query",
        "leaf_get_state" => "state.snapshot",
        "leaf_wait_idle" => "render.wait_idle",
        "leaf_screenshot" => "render.screenshot",
        "leaf_quit" => "app.quit",
        _ => {
            tracing::warn!(tool = name, "MCP unknown tool");
            return json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "isError": true,
                    "content": [{ "type": "text", "text": format!("unknown tool: {name}") }]
                }
            });
        }
    };

    tracing::debug!(tool = name, rpc_method, "MCP tool call");

    match client.call(rpc_method, args) {
        Ok(resp) => {
            if let Some(err) = resp.error {
                tracing::warn!(
                    tool = name,
                    code = err.code,
                    message = %err.message,
                    "MCP IPC error response"
                );
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "isError": true,
                        "content": [{ "type": "text", "text": format!("IPC error {}: {}", err.code, err.message) }]
                    }
                })
            } else {
                let result_val = resp.result.unwrap_or(Value::Null);
                let text =
                    serde_json::to_string_pretty(&result_val).unwrap_or_else(|_| "{}".to_owned());
                let mut content = vec![json!({ "type": "text", "text": text })];
                if name == "leaf_screenshot"
                    && let Some(path) = result_val.get("path").and_then(Value::as_str)
                {
                    match std::fs::read(path) {
                        Ok(bytes) => {
                            content.push(json!({
                                "type": "image",
                                "data": super::encode_base64(&bytes),
                                "mimeType": "image/png"
                            }));
                        }
                        Err(e) => {
                            tracing::warn!(path, %e, "MCP screenshot read failed");
                        }
                    }
                }
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": { "content": content }
                })
            }
        }
        Err(err) => {
            tracing::warn!(tool = name, %err, "MCP failed to reach leaf IPC socket");
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "isError": true,
                    "content": [{ "type": "text", "text": format!("failed to reach leaf IPC socket: {err}") }]
                }
            })
        }
    }
}

fn tool_definitions() -> Value {
    json!([
        {
            "name": "leaf_ping",
            "description": "Check whether a running leaf IPC instance is reachable.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "leaf_get_state",
            "description": "Return a JSON snapshot of the active leaf window (mode, buffer, page, zoom, open picker/float, toasts, TTS).",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "leaf_run_command",
            "description": "Execute a registered leaf dot-namespaced command (e.g. 'file.open', 'view.page_map', 'picker.confirm').",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "Registered command name" },
                    "arg": { "type": "string", "description": "Optional single argument" },
                    "args": { "type": "array", "items": { "type": "string" }, "description": "Optional argument list" }
                },
                "required": ["name"]
            }
        },
        {
            "name": "leaf_send_keys",
            "description": "Send whitespace-separated canonical key tokens (e.g. 'SPC f l', 'C-d', 'CR', 'ESC') through the real keymap.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "keys": { "type": "string", "description": "Whitespace-separated key tokens" }
                },
                "required": ["keys"]
            }
        },
        {
            "name": "leaf_pointer",
            "description": "Send a pointer action (move, down, up, click, drag, wheel, leave) to the active pane in pane-local coordinates.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["move", "down", "up", "click", "drag", "wheel", "leave"]
                    },
                    "x": { "type": "number", "description": "Pane-local X coordinate" },
                    "y": { "type": "number", "description": "Pane-local Y coordinate" },
                    "to_x": { "type": "number", "description": "Drag target X coordinate" },
                    "to_y": { "type": "number", "description": "Drag target Y coordinate" },
                    "dx": { "type": "number", "description": "Horizontal wheel delta" },
                    "dy": { "type": "number", "description": "Vertical wheel delta" },
                    "button": { "type": "string", "enum": ["left", "right", "middle"] },
                    "shift": { "type": "boolean" },
                    "ctrl": { "type": "boolean" },
                    "alt": { "type": "boolean" }
                },
                "required": ["action"]
            }
        },
        {
            "name": "leaf_picker_query",
            "description": "Set the query string of the currently open picker.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string" }
                },
                "required": ["query"]
            }
        },
        {
            "name": "leaf_wait_idle",
            "description": "Wait until visible page tiles finish rendering or timeout_ms elapses.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "timeout_ms": { "type": "integer", "description": "Maximum wait in milliseconds (default 3000)" }
                }
            }
        },
        {
            "name": "leaf_screenshot",
            "description": "Capture the current leaf window to a PNG file and return it inline.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Output PNG file path" }
                },
                "required": ["path"]
            }
        },
        {
            "name": "leaf_quit",
            "description": "Cleanly flush state and exit the running leaf IPC instance.",
            "inputSchema": { "type": "object", "properties": {} }
        }
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipc::{IpcRequest, bind_ipc_listener, dispatch_core_rpc};
    use std::io::{BufRead, BufReader, Write};

    #[test]
    fn mcp_initialize_and_tools_list() {
        let client = IpcClient::new(PathBuf::from("/tmp/leaf-nonexistent-test.sock"));
        let init = handle_mcp_message(
            &client,
            &json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {} }),
        )
        .expect("init response");
        assert_eq!(init["result"]["serverInfo"]["name"], "leaf-mcp");

        let list = handle_mcp_message(
            &client,
            &json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {} }),
        )
        .expect("tools/list response");
        let tools = list["result"]["tools"].as_array().expect("tools array");
        assert!(tools.iter().any(|t| t["name"] == "leaf_screenshot"));
        assert!(tools.iter().any(|t| t["name"] == "leaf_run_command"));

        // Notifications must return None.
        assert!(
            handle_mcp_message(
                &client,
                &json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })
            )
            .is_none()
        );
    }

    #[test]
    fn unix_socket_ipc_and_mcp_round_trip() {
        let sock = std::env::temp_dir().join(format!(
            "leaf-ipc-test-{}-{}.sock",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        let listener = bind_ipc_listener(&sock).expect("bind socket");
        let server_sock = sock.clone();
        let handle = std::thread::spawn(move || {
            let mut app = crate::ipc::tests::test_app();
            for incoming in listener.incoming().take(3) {
                let stream = incoming.expect("accept");
                let mut writer = stream.try_clone().expect("clone");
                let mut reader = BufReader::new(stream);
                let mut line = String::new();
                reader.read_line(&mut line).expect("read");
                let req: IpcRequest = serde_json::from_str(&line).expect("parse req");
                let resp = dispatch_core_rpc(&mut app, &req, false).expect("core rpc");
                let mut out = serde_json::to_string(&resp).expect("serialize");
                out.push('\n');
                writer.write_all(out.as_bytes()).expect("write");
            }
            let _ = std::fs::remove_file(&server_sock);
        });

        let client = IpcClient::new(sock);

        // 1. MCP leaf_ping
        let ping = handle_mcp_message(
            &client,
            &json!({
                "jsonrpc": "2.0",
                "id": 10,
                "method": "tools/call",
                "params": { "name": "leaf_ping", "arguments": {} }
            }),
        )
        .expect("ping");
        assert!(ping["result"]["isError"].is_null());
        let ping_text = ping["result"]["content"][0]["text"].as_str().expect("text");
        assert!(ping_text.contains("\"pong\": true"));

        // 2. MCP leaf_run_command (open command palette)
        let cmd = handle_mcp_message(
            &client,
            &json!({
                "jsonrpc": "2.0",
                "id": 11,
                "method": "tools/call",
                "params": { "name": "leaf_run_command", "arguments": { "name": "picker.commands" } }
            }),
        )
        .expect("cmd");
        assert!(cmd["result"]["isError"].is_null());

        // 3. MCP leaf_get_state verifies picker is open
        let state = handle_mcp_message(
            &client,
            &json!({
                "jsonrpc": "2.0",
                "id": 12,
                "method": "tools/call",
                "params": { "name": "leaf_get_state", "arguments": {} }
            }),
        )
        .expect("state");
        let state_text = state["result"]["content"][0]["text"]
            .as_str()
            .expect("text");
        assert!(state_text.contains("\"picker\""));
        assert!(state_text.contains("Commands"));

        handle.join().expect("server thread");
    }
}
