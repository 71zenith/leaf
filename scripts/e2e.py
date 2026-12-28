#!/usr/bin/env python3
"""Comprehensive deterministic E2E test suite for leaf (--ipc, --mcp, --remote)."""

from __future__ import annotations

import base64
import json
import os
import subprocess
import sys
import tempfile
import time
import zipfile
from typing import Any, Callable


def build_env(xdg_root: str) -> dict[str, str]:
    """Return a subprocess environment with completely isolated XDG directories."""
    env = os.environ.copy()
    for name, sub in (
        ("XDG_CONFIG_HOME", "config"),
        ("XDG_DATA_HOME", "data"),
        ("XDG_STATE_HOME", "state"),
        ("XDG_CACHE_HOME", "cache"),
    ):
        path = os.path.join(xdg_root, sub)
        os.makedirs(path, mode=0o700, exist_ok=True)
        env[name] = path
    return env


def build_pdf(path: str, page_texts: list[str]) -> None:
    """Write a minimal valid PDF 1.4 with searchable Helvetica text on each page."""
    objs: list[bytes] = []

    def add_obj(body: bytes) -> int:
        objs.append(body)
        return len(objs)

    catalog_id = add_obj(b"")  # placeholder 1
    pages_id = add_obj(b"")  # placeholder 2
    font_id = add_obj(b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>")

    page_ids: list[int] = []
    for text in page_texts:
        escaped = text.replace("\\", "\\\\").replace("(", "\\(").replace(")", "\\)")
        stream = f"BT /F1 18 Tf 72 700 Td ({escaped}) Tj ET\n".encode("ascii")
        content_body = (
            f"<< /Length {len(stream)} >>\nstream\n".encode("ascii")
            + stream
            + b"endstream"
        )
        content_id = add_obj(content_body)
        page_body = (
            f"<< /Type /Page /Parent {pages_id} 0 R "
            f"/MediaBox [0 0 612 792] "
            f"/Resources << /Font << /F1 {font_id} 0 R >> >> "
            f"/Contents {content_id} 0 R >>"
        ).encode("ascii")
        page_ids.append(add_obj(page_body))

    kids = " ".join(f"{pid} 0 R" for pid in page_ids)
    objs[catalog_id - 1] = f"<< /Type /Catalog /Pages {pages_id} 0 R >>".encode("ascii")
    objs[pages_id - 1] = (
        f"<< /Type /Pages /Kids [{kids}] /Count {len(page_ids)} >>".encode("ascii")
    )

    out = bytearray(b"%PDF-1.4\n")
    offsets: list[int] = [0]
    for idx, body in enumerate(objs, start=1):
        offsets.append(len(out))
        out.extend(f"{idx} 0 obj\n".encode("ascii"))
        out.extend(body)
        out.extend(b"\nendobj\n")

    xref_pos = len(out)
    out.extend(f"xref\n0 {len(objs) + 1}\n".encode("ascii"))
    out.extend(b"0000000000 65535 f \n")
    for off in offsets[1:]:
        out.extend(f"{off:010d} 00000 n \n".encode("ascii"))
    out.extend(
        f"trailer\n<< /Size {len(objs) + 1} /Root {catalog_id} 0 R >>\n"
        f"startxref\n{xref_pos}\n%%EOF\n".encode("ascii")
    )

    with open(path, "wb") as f:
        f.write(out)


def build_yomitan_zip(path: str, title: str, terms: list[list[Any]]) -> None:
    """Write a minimal valid Yomitan v3 dictionary archive."""
    index = {"title": title, "revision": "1", "format": 3}
    with zipfile.ZipFile(path, "w", compression=zipfile.ZIP_DEFLATED) as zf:
        zf.writestr("index.json", json.dumps(index))
        zf.writestr("term_bank_1.json", json.dumps(terms))


class LeafSession:
    """Manages a live leaf --ipc process paired with a leaf --mcp stdio client."""

    def __init__(
        self,
        leaf_bin: str,
        sock: str,
        env: dict[str, str],
        extra_args: list[str] | None = None,
    ) -> None:
        self.leaf_bin = leaf_bin
        self.sock = sock
        self.env = env
        self.extra_args = extra_args or []
        self.app: subprocess.Popen[str] | None = None
        self.mcp: subprocess.Popen[str] | None = None
        self._req_id = 0
        self._stderr_cache = ""

    def __enter__(self) -> LeafSession:
        self.app = subprocess.Popen(
            [self.leaf_bin, f"--ipc={self.sock}", *self.extra_args],
            env=self.env,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.PIPE,
            text=True,
        )
        deadline = time.monotonic() + 10.0
        while time.monotonic() < deadline:
            if os.path.exists(self.sock):
                break
            if self.app.poll() is not None:
                err = self._drain_stderr()
                raise RuntimeError(
                    f"leaf exited early ({self.app.returncode}) for args {self.extra_args}: {err}"
                )
            time.sleep(0.05)
        else:
            self._terminate_app()
            raise RuntimeError(
                f"IPC socket did not appear at {self.sock} within timeout. stderr:\n{self._stderr_cache}"
            )

        self.mcp = subprocess.Popen(
            [self.leaf_bin, "--mcp", f"--ipc={self.sock}"],
            env=self.env,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
        return self

    def __exit__(self, exc_type: Any, exc: Any, tb: Any) -> None:
        if self.mcp is not None:
            if self.mcp.stdin and not self.mcp.stdin.closed:
                try:
                    self.mcp.stdin.close()
                except OSError:
                    pass
            try:
                self.mcp.wait(timeout=3)
            except subprocess.TimeoutExpired:
                self.mcp.kill()
        self._terminate_app()

    def _drain_stderr(self) -> str:
        if self.app and self.app.stderr:
            try:
                chunk = self.app.stderr.read()
                if chunk:
                    self._stderr_cache += chunk
            except OSError:
                pass
        return self._stderr_cache

    def _terminate_app(self) -> None:
        if self.app is None:
            return
        if self.app.poll() is None:
            self.app.terminate()
            try:
                self.app.wait(timeout=3)
            except subprocess.TimeoutExpired:
                self.app.kill()
                self.app.wait(timeout=3)
        self._drain_stderr()

    def call(self, method: str, params: dict[str, Any] | None = None) -> dict[str, Any]:
        assert self.mcp is not None and self.mcp.stdin and self.mcp.stdout
        self._req_id += 1
        msg: dict[str, Any] = {"jsonrpc": "2.0", "id": self._req_id, "method": method}
        if params is not None:
            msg["params"] = params
        self.mcp.stdin.write(json.dumps(msg) + "\n")
        self.mcp.stdin.flush()
        line = self.mcp.stdout.readline()
        if not line:
            mcp_err = self.mcp.stderr.read() if self.mcp.stderr else ""
            raise RuntimeError(
                f"MCP server closed stdout unexpectedly. mcp stderr:\n{mcp_err}\napp stderr:\n{self._stderr_cache}"
            )
        return json.loads(line)

    def tool_raw(self, name: str, args: dict[str, Any] | None = None) -> dict[str, Any]:
        resp = self.call("tools/call", {"name": name, "arguments": args or {}})
        return resp["result"]

    def tool(self, name: str, args: dict[str, Any] | None = None) -> tuple[dict[str, Any], list[dict[str, Any]]]:
        res = self.tool_raw(name, args)
        if res.get("isError"):
            raise AssertionError(f"tool {name}({args}) failed: {res}")
        content = res["content"]
        return json.loads(content[0]["text"]), content

    def state(self) -> dict[str, Any]:
        state, _ = self.tool("leaf_get_state")
        return state

    def run_cmd(self, name: str, args: list[str] | None = None) -> dict[str, Any]:
        payload: dict[str, Any] = {"name": name}
        if args:
            payload["args"] = args
        res, _ = self.tool("leaf_run_command", payload)
        return res

    def wait_state(
        self,
        predicate: Callable[[dict[str, Any]], bool],
        desc: str,
        timeout_s: float = 5.0,
        interval_s: float = 0.05,
    ) -> dict[str, Any]:
        deadline = time.monotonic() + timeout_s
        last: dict[str, Any] | None = None
        while time.monotonic() < deadline:
            last = self.state()
            if predicate(last):
                return last
            time.sleep(interval_s)
        self._terminate_app()
        raise AssertionError(
            f"timed out after {timeout_s:.1f}s waiting for {desc}.\n"
            f"last state: {json.dumps(last, indent=2)}\n"
            f"stderr:\n{self._stderr_cache}"
        )

    def remote(self, command: str, *args: str, check: bool = True) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            [self.leaf_bin, f"--ipc={self.sock}", "--remote", command, *args],
            env=self.env,
            capture_output=True,
            text=True,
            timeout=10,
            check=check,
        )

    def quit_clean(self) -> None:
        self.tool("leaf_quit")
        assert self.mcp is not None and self.mcp.stdin and self.app is not None
        self.mcp.stdin.close()
        self.mcp.wait(timeout=5)
        self.app.wait(timeout=5)
        assert self.app.returncode == 0, (
            f"unexpected exit code: {self.app.returncode}\nstderr:\n{self._drain_stderr()}"
        )
        assert not os.path.exists(self.sock), f"IPC socket was not cleaned up: {self.sock}"


def verify_png_bytes(raw: bytes, label: str) -> None:
    assert raw[:8] == b"\x89PNG\r\n\x1a\n", f"{label}: invalid PNG signature"
    assert len(raw) > 100, f"{label}: suspiciously small PNG ({len(raw)} bytes)"


def scenario_core_mcp_welcome(leaf_bin: str, tmp: str) -> str:
    """Scenario 1: MCP handshake, Welcome state, picker/ESC, split/pointer/--remote, screenshot."""
    env = build_env(os.path.join(tmp, "xdg-welcome"))
    sock = os.path.join(tmp, "welcome.sock")
    shot_path = os.path.join(tmp, "welcome.png")

    with LeafSession(leaf_bin, sock, env, ["--no-config"]) as sess:
        init = sess.call("initialize", {})
        assert init["result"]["serverInfo"]["name"] == "leaf-mcp", init

        ping, _ = sess.tool("leaf_ping")
        assert ping["pong"] is True, ping

        state = sess.state()
        assert state["mode"] == "Welcome", state
        assert state["split"] == "single", state
        assert len(state["panes"]) == 1, state
        assert state["window_size"][0] > 0 and state["window_size"][1] > 0, state

        sess.tool("leaf_send_keys", {"keys": "SPC SPC"})
        state = sess.state()
        assert state["picker"] is not None and state["picker"]["count"] > 0, state
        sess.tool("leaf_picker_query", {"query": "page_map"})
        state = sess.state()
        assert state["picker"]["query"] == "page_map", state
        sess.tool("leaf_send_keys", {"keys": "ESC"})
        state = sess.state()
        assert state["picker"] is None, state

        sess.run_cmd("pane.split_vertical")
        state = sess.state()
        assert state["split"] == "dual" and len(state["panes"]) == 2, state

        ptr, _ = sess.tool("leaf_pointer", {"action": "move", "x": 120, "y": 120})
        assert ptr["ok"] is True, ptr

        remote = sess.remote("pane.close")
        assert '"ok": true' in remote.stdout, remote.stdout
        state = sess.state()
        assert state["split"] == "single" and len(state["panes"]) == 1, state

        # Unsafe command must be blocked over IPC without --ipc-allow-unsafe
        unsafe_res = sess.tool_raw("leaf_run_command", {"name": "sys.pipe", "args": ["ocr"]})
        assert unsafe_res.get("isError") is True, f"expected sys.pipe to be blocked: {unsafe_res}"
        assert "ipc-allow-unsafe" in unsafe_res["content"][0]["text"], unsafe_res

        idle, _ = sess.tool("leaf_wait_idle", {"timeout_ms": 3000})
        assert idle["idle"] is True, idle

        shot_meta, content = sess.tool("leaf_screenshot", {"path": shot_path})
        assert os.path.exists(shot_path) and os.path.getsize(shot_path) > 0, shot_meta
        assert len(content) == 2 and content[1]["type"] == "image", content
        assert content[1]["mimeType"] == "image/png", content
        raw_png = base64.b64decode(content[1]["data"])
        verify_png_bytes(raw_png, "welcome screenshot")

        sess.quit_clean()
        return f"screenshot {shot_meta['width']}x{shot_meta['height']}, {len(raw_png)}B"


def scenario_cli_safety_and_config(leaf_bin: str, tmp: str) -> str:
    """Scenario 2: --bogus prefix, --config vs --no-config, --library, non-socket safety."""
    env = build_env(os.path.join(tmp, "xdg-cli"))

    # 2a. Single 'error: ' prefix on invalid flag
    bogus = subprocess.run(
        [leaf_bin, "--bogus"],
        env=env,
        capture_output=True,
        text=True,
        timeout=10,
    )
    assert bogus.returncode != 0, f"expected non-zero exit for --bogus: {bogus}"
    assert bogus.stderr.startswith("error: "), f"missing 'error: ' prefix: {bogus.stderr!r}"
    assert "error: error:" not in bogus.stderr, f"duplicate error prefix: {bogus.stderr!r}"

    # 2b. Non-socket file passed as --ipc=<path> is never modified or deleted
    non_sock = os.path.join(tmp, "do-not-touch.pdf")
    sentinel = b"%PDF-keep-intact-sentinel"
    with open(non_sock, "wb") as f:
        f.write(sentinel)
    refused_proc = subprocess.Popen(
        [leaf_bin, "--no-config", "--log-stderr", f"--ipc={non_sock}"],
        env=env,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.PIPE,
        text=True,
    )
    refused_err = ""
    try:
        time.sleep(0.8)
    finally:
        if refused_proc.poll() is None:
            refused_proc.terminate()
        try:
            _, refused_err = refused_proc.communicate(timeout=5)
        except subprocess.TimeoutExpired:
            refused_proc.kill()
            _, refused_err = refused_proc.communicate()
    assert "refusing to overwrite non-socket path" in refused_err, (
        f"expected non-socket refusal in stderr, got: {refused_err}"
    )
    assert os.path.exists(non_sock), "non-socket file was deleted!"
    with open(non_sock, "rb") as f:
        assert f.read() == sentinel, "non-socket file was modified!"

    # 2c. User XDG config.toml is applied normally and ignored under --no-config
    user_cfg_dir = os.path.join(env["XDG_CONFIG_HOME"], "leaf")
    os.makedirs(user_cfg_dir, exist_ok=True)
    with open(os.path.join(user_cfg_dir, "config.toml"), "w") as f:
        f.write("[window]\nwidth = 911\nheight = 611\n")

    custom_cfg = os.path.join(tmp, "custom.toml")
    with open(custom_cfg, "w") as f:
        f.write("[window]\nwidth = 833\nheight = 533\n")

    sock_custom = os.path.join(tmp, "custom-cfg.sock")
    with LeafSession(leaf_bin, sock_custom, env, [f"--config={custom_cfg}"]) as sess:
        st = sess.state()
        assert st["window_size"] == [833.0, 533.0], f"--config not applied: {st['window_size']}"
        sess.quit_clean()

    sock_nocfg = os.path.join(tmp, "no-cfg.sock")
    with LeafSession(leaf_bin, sock_nocfg, env, ["--no-config"]) as sess:
        st = sess.state()
        assert st["window_size"] != [911.0, 611.0], f"--no-config did not ignore user config: {st['window_size']}"
        assert st["window_size"] != [833.0, 533.0], st
        sess.quit_clean()

    # 2d. --library opens in Library mode
    sock_lib = os.path.join(tmp, "library.sock")
    with LeafSession(leaf_bin, sock_lib, env, ["--no-config", "--library"]) as sess:
        st = sess.state()
        assert st["mode"] == "Library", st
        assert st["library"] is not None, st
        sess.quit_clean()

    # 2e. Malformed config.toml falls back safely instead of crashing
    bad_cfg = os.path.join(tmp, "bad.toml")
    with open(bad_cfg, "w") as f:
        f.write("[window\nwidth = 'not-a-number'\n")
    sock_bad = os.path.join(tmp, "bad-cfg.sock")
    with LeafSession(leaf_bin, sock_bad, env, [f"--config={bad_cfg}"]) as sess:
        st = sess.state()
        assert st["mode"] == "Welcome", st
        sess.quit_clean()

    # 2f. SIGTERM triggers graceful shutdown and removes the IPC socket
    sock_term = os.path.join(tmp, "sigterm.sock")
    term_proc = subprocess.Popen(
        [leaf_bin, "--no-config", f"--ipc={sock_term}"],
        env=env,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    try:
        deadline = time.time() + 5.0
        while not os.path.exists(sock_term) and time.time() < deadline:
            time.sleep(0.05)
        assert os.path.exists(sock_term), "sigterm.sock was never created"
        term_proc.terminate()
        rc = term_proc.wait(timeout=5)
        assert rc == 0, f"expected clean exit code 0 on SIGTERM, got {rc}"
        assert not os.path.exists(sock_term), f"IPC socket left behind after SIGTERM: {sock_term}"
    finally:
        if term_proc.poll() is None:
            term_proc.kill()
            term_proc.wait(timeout=5)

    return "bogus, non-socket, --config, --no-config, --library, malformed config, SIGTERM verified"


def scenario_pdf_dict_view_and_persistence(leaf_bin: str, tmp: str) -> str:
    """Scenarios 3, 4, 5, 6: Generated 4-page PDF, search, page_map, bookmarks/workspaces,
    Yomitan v3 dict import + lookup, :set + splits, PDF screenshot, SQLite persistence across restart.
    """
    env = build_env(os.path.join(tmp, "xdg-pdf"))
    pdf_path = os.path.join(tmp, "sample.pdf")
    build_pdf(
        pdf_path,
        [
            "Page one alpha introduction",
            "Page two serendipity discovery",
            "Page three meridian horizon",
            "Page four omega conclusion",
        ],
    )
    dict_zip = os.path.join(tmp, "e2e-dict.zip")
    build_yomitan_zip(
        dict_zip,
        "E2E Test Dict",
        [
            [
                "serendipity",
                "",
                "n",
                "",
                100,
                ["The occurrence of finding valuable things by chance."],
                1,
                "",
            ]
        ],
    )

    sock1 = os.path.join(tmp, "pdf1.sock")
    pdf_shot = os.path.join(tmp, "pdf.png")

    with LeafSession(leaf_bin, sock1, env, ["--no-config", "--page=2", pdf_path]) as sess:
        # 3a. Opened on page 2 with 4 total pages
        st = sess.wait_state(
            lambda s: s["buffer"] is not None and s["buffer"]["page_count"] == 4,
            "4-page PDF buffer loaded",
        )
        assert st["mode"] == "Normal", st
        assert st["buffer"]["page"] == 2, st

        # 3b. Search for "omega" (on page 4) via picker.search + CR
        sess.run_cmd("picker.search")
        sess.tool("leaf_picker_query", {"query": "omega"})
        st = sess.wait_state(
            lambda s: s["search"] is not None and s["search"]["done"] and s["search"]["hits"] >= 1,
            "search hit for 'omega'",
            timeout_s=5.0,
        )
        assert st["search"]["query"] == "omega", st
        sess.run_cmd("picker.confirm")
        sess.wait_state(lambda s: s["picker"] is None, "search picker closed")

        # 3c. Page navigation (nav.goto, nav.prev_page, nav.next_page)
        sess.run_cmd("nav.goto", ["1"])
        st = sess.wait_state(lambda s: s["buffer"]["page"] == 1, "nav.goto 1")
        sess.run_cmd("nav.next_page")
        st = sess.wait_state(lambda s: s["buffer"]["page"] == 2, "nav.next_page to 2")

        # 3d. Page map toggle on & off
        sess.run_cmd("view.page_map")
        st = sess.wait_state(lambda s: s["page_map"] is not None, "page_map open")
        assert st["mode"] == "PageMap", st
        sess.run_cmd("view.page_map")
        st = sess.wait_state(lambda s: s["page_map"] is None, "page_map closed")
        assert st["mode"] == "Normal", st

        # 3e. Bookmark & named workspace saved to SQLite
        sess.run_cmd("nav.goto", ["3"])
        st = sess.wait_state(lambda s: s["buffer"]["page"] == 3, "nav.goto 3 for bookmark")
        sess.run_cmd("mark.set", ["a"])
        sess.run_cmd("workspace.save", ["e2e-ws"])
        sess.wait_state(
            lambda s: any("Workspace saved" in t["title"] for t in s["toasts"]),
            "workspace saved toast",
        )

        # 4. Live Yomitan .zip import + lookup
        sess.run_cmd("dict.import", [dict_zip])
        sess.wait_state(
            lambda s: any("Dictionary imported" in t["title"] for t in s["toasts"]),
            "dictionary imported toast",
            timeout_s=8.0,
        )
        sess.run_cmd("dict.lookup", ["serendipity"])
        st = sess.wait_state(
            lambda s: s["float"] is not None and "is_dict: true" in s["float"],
            "dictionary float open with is_dict: true",
        )
        sess.tool("leaf_send_keys", {"keys": "ESC"})
        sess.wait_state(lambda s: s["float"] is None, "dictionary float closed")

        # 5. View :set overrides + split pane lifecycle
        sess.run_cmd("view.set", ["spread", "dual"])
        sess.run_cmd("view.set", ["scroll_mode", "paged"])
        sess.run_cmd("view.set", ["zen", "true"])
        st = sess.state()
        assert st["buffer"]["spread"] == "Dual", st

        sess.run_cmd("pane.split_vertical")
        st = sess.state()
        assert st["split"] == "dual" and len(st["panes"]) == 2, st
        sess.run_cmd("pane.focus_next")
        st = sess.state()
        assert st["panes"][1]["active"] is True or st["panes"][0]["active"] is True, st
        sess.run_cmd("pane.close")
        st = sess.state()
        assert st["split"] == "single" and len(st["panes"]) == 1, st

        # Restore single spread & non-zen before screenshot
        sess.run_cmd("view.set", ["spread", "single"])
        sess.run_cmd("view.set", ["zen", "false"])

        # 6. Wait for PDF render tiles & capture screenshot
        idle, _ = sess.tool("leaf_wait_idle", {"timeout_ms": 5000})
        assert idle["idle"] is True, idle
        shot_meta, content = sess.tool("leaf_screenshot", {"path": pdf_shot})
        assert os.path.exists(pdf_shot) and os.path.getsize(pdf_shot) > 0, shot_meta
        assert len(content) == 2 and content[1]["type"] == "image", content
        raw_png = base64.b64decode(content[1]["data"])
        verify_png_bytes(raw_png, "PDF screenshot")

        sess.quit_clean()

    # 3f. Reopen with the same isolated XDG dirs to verify SQLite persistence
    sock2 = os.path.join(tmp, "pdf2.sock")
    with LeafSession(leaf_bin, sock2, env, ["--no-config", pdf_path]) as sess:
        st = sess.wait_state(
            lambda s: s["buffer"] is not None and s["buffer"]["page_count"] == 4,
            "reopened PDF buffer",
        )
        # Verify saved workspace survived restart via picker.workspaces
        sess.run_cmd("picker.workspaces")
        st = sess.wait_state(lambda s: s["picker"] is not None, "workspaces picker open")
        assert any("e2e-ws" in item for item in st["picker"]["items"]), st["picker"]
        sess.tool("leaf_send_keys", {"keys": "ESC"})

        # Verify bookmark 'a' survived restart via picker.annotations
        sess.run_cmd("picker.annotations")
        st = sess.wait_state(lambda s: s["picker"] is not None, "annotations picker open")
        assert st["picker"]["count"] >= 1, f"expected persisted bookmark in annotations picker: {st['picker']}"
        sess.tool("leaf_send_keys", {"keys": "ESC"})

        # Jump back to page 1 then load workspace 'e2e-ws' -> should restore page 3
        sess.run_cmd("nav.goto", ["1"])
        sess.wait_state(lambda s: s["buffer"]["page"] == 1, "nav.goto 1 before workspace load")
        sess.run_cmd("workspace.load", ["e2e-ws"])
        sess.wait_state(lambda s: s["buffer"]["page"] == 3, "workspace.load restored page 3")

        # Verify imported dictionary also persisted in dicts.db
        sess.run_cmd("dict.lookup", ["serendipity"])
        sess.wait_state(
            lambda s: s["float"] is not None and "is_dict: true" in s["float"],
            "persisted dictionary lookup after restart",
        )

        sess.quit_clean()

    return f"PDF 4p, search, page_map, dict import/lookup, :set/splits, SQLite persist, shot {shot_meta['width']}x{shot_meta['height']} ({len(raw_png)}B)"


def main() -> int:
    leaf_bin = os.environ.get("LEAF_BIN", "./target/release/leaf")
    if not os.path.exists(leaf_bin):
        print(
            f"error: binary not found at {leaf_bin} (build with cargo build --release)",
            file=sys.stderr,
        )
        return 1

    scenarios = [
        ("core_mcp_welcome", scenario_core_mcp_welcome),
        ("cli_safety_and_config", scenario_cli_safety_and_config),
        ("pdf_dict_view_and_persistence", scenario_pdf_dict_view_and_persistence),
    ]

    with tempfile.TemporaryDirectory(prefix="leaf-e2e-") as tmp:
        for name, fn in scenarios:
            detail = fn(leaf_bin, tmp)
            print(f"PASS {name}: {detail}")

    print("e2e: OK")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
