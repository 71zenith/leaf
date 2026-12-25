#!/usr/bin/env python3
"""Deterministic E2E smoke test for leaf IPC, --remote, and --mcp."""

import base64
import json
import os
import subprocess
import sys
import tempfile
import time


def main() -> int:
    leaf_bin = os.environ.get("LEAF_BIN", "./target/release/leaf")
    if not os.path.exists(leaf_bin):
        print(f"error: binary not found at {leaf_bin} (build with cargo build --release)", file=sys.stderr)
        return 1

    with tempfile.TemporaryDirectory(prefix="leaf-e2e-") as tmp:
        sock = os.path.join(tmp, "e2e.sock")
        shot_path = os.path.join(tmp, "shot.png")

        app = subprocess.Popen(
            [leaf_bin, "--no-config", f"--ipc={sock}"],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.PIPE,
            text=True,
        )
        try:
            for _ in range(100):
                if os.path.exists(sock):
                    break
                if app.poll() is not None:
                    err = app.stderr.read() if app.stderr else ""
                    raise RuntimeError(f"leaf exited early ({app.returncode}): {err}")
                time.sleep(0.05)
            else:
                raise RuntimeError(f"IPC socket did not appear at {sock}")

            mcp = subprocess.Popen(
                [leaf_bin, "--mcp", f"--ipc={sock}"],
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
            )
            req_id = 0

            def call(method: str, params: dict | None = None) -> dict:
                nonlocal req_id
                req_id += 1
                msg = {"jsonrpc": "2.0", "id": req_id, "method": method}
                if params is not None:
                    msg["params"] = params
                assert mcp.stdin and mcp.stdout
                mcp.stdin.write(json.dumps(msg) + "\n")
                mcp.stdin.flush()
                line = mcp.stdout.readline()
                if not line:
                    raise RuntimeError("MCP server closed stdout unexpectedly")
                return json.loads(line)

            def tool(name: str, args: dict | None = None) -> tuple[dict, list[dict]]:
                resp = call("tools/call", {"name": name, "arguments": args or {}})
                res = resp["result"]
                if res.get("isError"):
                    raise AssertionError(f"tool {name} failed: {res}")
                content = res["content"]
                return json.loads(content[0]["text"]), content

            # 1. MCP handshake & ping
            init = call("initialize", {})
            assert init["result"]["serverInfo"]["name"] == "leaf-mcp"
            ping, _ = tool("leaf_ping")
            assert ping["pong"] is True

            # 2. Initial state snapshot (window_size, panes, Welcome mode)
            state, _ = tool("leaf_get_state")
            assert state["mode"] == "Welcome", state
            assert state["split"] == "single", state
            assert len(state["panes"]) == 1, state
            assert state["window_size"][0] > 0 and state["window_size"][1] > 0, state

            # 3. Keys + picker query + ESC unwind
            tool("leaf_send_keys", {"keys": "SPC SPC"})
            state, _ = tool("leaf_get_state")
            assert state["picker"] is not None and state["picker"]["count"] > 0, state
            tool("leaf_picker_query", {"query": "page_map"})
            state, _ = tool("leaf_get_state")
            assert state["picker"]["query"] == "page_map", state
            tool("leaf_send_keys", {"keys": "ESC"})
            state, _ = tool("leaf_get_state")
            assert state["picker"] is None, state

            # 4. Split pane via MCP + pointer event + close via --remote CLI
            tool("leaf_run_command", {"name": "pane.split_vertical"})
            state, _ = tool("leaf_get_state")
            assert state["split"] == "dual" and len(state["panes"]) == 2, state

            ptr, _ = tool("leaf_pointer", {"action": "move", "x": 120, "y": 120})
            assert ptr["ok"] is True

            remote = subprocess.run(
                [leaf_bin, f"--ipc={sock}", "--remote", "pane.close"],
                capture_output=True,
                text=True,
                check=True,
            )
            assert '"ok": true' in remote.stdout
            state, _ = tool("leaf_get_state")
            assert state["split"] == "single" and len(state["panes"]) == 1, state

            # 5. Event-driven wait_idle + screenshot with inline base64 PNG
            idle, _ = tool("leaf_wait_idle", {"timeout_ms": 3000})
            assert idle["idle"] is True, idle

            shot_meta, content = tool("leaf_screenshot", {"path": shot_path})
            assert os.path.exists(shot_path) and os.path.getsize(shot_path) > 0, shot_meta
            assert len(content) == 2 and content[1]["type"] == "image", content
            assert content[1]["mimeType"] == "image/png"
            raw_png = base64.b64decode(content[1]["data"])
            assert raw_png[:8] == b"\x89PNG\r\n\x1a\n"

            # 6. Clean quit via leaf_quit
            tool("leaf_quit")
            assert mcp.stdin
            mcp.stdin.close()
            mcp.wait(timeout=5)
            app.wait(timeout=5)
            assert app.returncode == 0, f"unexpected exit code: {app.returncode}"
            assert not os.path.exists(sock), "IPC socket was not cleaned up on exit"

            print(
                f"e2e: OK (screenshot {shot_meta['width']}x{shot_meta['height']}, "
                f"{len(raw_png)} bytes)"
            )
            return 0
        finally:
            if app.poll() is None:
                app.terminate()
                try:
                    app.wait(timeout=3)
                except subprocess.TimeoutExpired:
                    app.kill()


if __name__ == "__main__":
    raise SystemExit(main())
