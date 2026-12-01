#!/usr/bin/env python3
"""fast100 V1 lane — capture the Rust CLI's wire request for tool-advertising
scenarios, and record the *tools* array exactly as sent (names, order, and
description lengths).

Why this exists
---------------
`tests/golden/fast100/rust_request.json` only covers one invocation (no tool
flags).  D2/D3 in `docs/rust-rewrite/fast100/feature-diff.md` need more than
that: does `--tools` narrow the advertised set, is the wire order still ASCII
sorted, and does the stream-json path advertise the same tools?  This harness
answers those three questions from real loopback requests, not from reading
`rust/tools/mod.rs`.

It is a capture tool, not a pass/fail test: it writes the measured summary to
`tests/golden/fast100/rust_wire_summary.json` and exits non-zero only when a
scenario fails to produce a request at all.  That keeps a host hiccup from
being mistaken for a product regression, while still making "no request" loud.

Usage
-----
    python tests/fast100_wire_capture.py \
        --bin /c/Users/Administrator/Desktop/claudex-standalone-20261116/claudex.exe

    # keep raw bodies too (large, default dir is target/fast100-wire)
    python tests/fast100_wire_capture.py --bin ... --raw-dir target/fast100-wire

The loopback server binds 127.0.0.1:0, so it cannot collide with a running
provider.  Every scenario runs with a scratch cwd and a scratch config dir.
"""
from __future__ import annotations

import argparse
import json
import os
import subprocess
import sys
import tempfile
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

REPO = Path(__file__).resolve().parents[1]
GOLDEN_DIR = REPO / "tests" / "golden" / "fast100"

SSE = b"".join(
    [
        b"event: message_start\ndata: " + json.dumps({
            "type": "message_start",
            "message": {
                "id": "msg_fixture",
                "type": "message",
                "role": "assistant",
                "model": "fixture-model",
                "content": [],
                "stop_reason": None,
                "stop_sequence": None,
                "usage": {"input_tokens": 7, "output_tokens": 1},
            },
        }).encode() + b"\n\n",
        b"event: content_block_start\ndata: " + json.dumps({
            "type": "content_block_start",
            "index": 0,
            "content_block": {"type": "text", "text": ""},
        }).encode() + b"\n\n",
        b"event: content_block_delta\ndata: " + json.dumps({
            "type": "content_block_delta",
            "index": 0,
            "delta": {"type": "text_delta", "text": "ok"},
        }).encode() + b"\n\n",
        b"event: content_block_stop\ndata: " + json.dumps({
            "type": "content_block_stop",
            "index": 0,
        }).encode() + b"\n\n",
        b"event: message_delta\ndata: " + json.dumps({
            "type": "message_delta",
            "delta": {"stop_reason": "end_turn", "stop_sequence": None},
            "usage": {"output_tokens": 1},
        }).encode() + b"\n\n",
        b"event: message_stop\ndata: " + json.dumps({"type": "message_stop"}).encode() + b"\n\n",
    ]
)

PLAIN = json.dumps({
    "id": "msg_fixture",
    "type": "message",
    "role": "assistant",
    "model": "fixture-model",
    "content": [{"type": "text", "text": "ok"}],
    "stop_reason": "end_turn",
    "stop_sequence": None,
    "usage": {"input_tokens": 7, "output_tokens": 3},
}).encode()


class Capture:
    """Thread-safe list of request records, one per POST."""

    def __init__(self) -> None:
        self.records: list[dict] = []
        self.lock = threading.Lock()

    def add(self, record: dict) -> None:
        with self.lock:
            self.records.append(record)


def make_handler(capture: Capture):
    class Handler(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def do_POST(self):  # noqa: N802 (http.server API)
            length = int(self.headers.get("Content-Length", "0"))
            raw = self.rfile.read(length) if length else b"{}"
            try:
                body = json.loads(raw.decode("utf-8"))
            except Exception:
                body = {"_unparsed": raw.decode("utf-8", "replace")}
            capture.add({"path": self.path, "headers": dict(self.headers), "body": body})

            payload = SSE if body.get("stream") is True else PLAIN
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream" if body.get("stream") else "application/json")
            self.send_header("Content-Length", str(len(payload)))
            self.end_headers()
            self.wfile.write(payload)

        def do_HEAD(self):  # noqa: N802
            self.send_response(204)
            self.send_header("Content-Length", "0")
            self.end_headers()

        def log_message(self, *args):  # silence
            pass

    return Handler


def tool_record(tool: dict) -> dict:
    schema = tool.get("input_schema") or {}
    props = schema.get("properties") if isinstance(schema, dict) else None
    return {
        "name": tool.get("name"),
        "description_len": len(tool.get("description") or ""),
        "input_schema_keys": sorted(props) if isinstance(props, dict) else [],
    }


def is_ascii_sorted(names: list[str]) -> bool:
    return names == sorted(names)


def run_scenario(
    name: str,
    argv: list[str],
    stdin_data: str | None,
    bin_path: Path,
    workdir: Path,
    config_dir: Path,
    timeout_s: int,
) -> dict:
    capture = Capture()
    server = ThreadingHTTPServer(("127.0.0.1", 0), make_handler(capture))
    port = server.server_address[1]
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()

    env = {
        "PATH": os.environ.get("PATH", ""),
        "SystemRoot": os.environ.get("SystemRoot", r"C:\Windows"),
        "TEMP": os.environ.get("TEMP", str(workdir)),
        "TMP": os.environ.get("TMP", str(workdir)),
        "HOME": str(workdir),
        "USERPROFILE": str(workdir),
        "CLAUDE_CONFIG_DIR": str(config_dir),
        "DOGE_CONFIG_DIR": str(config_dir),
        # `applyPersistedCustomApiEndpointEnv` (src/utils/managedEnv.ts:204-214)
        # deletes ANTHROPIC_BASE_URL before provider resolution, so all three
        # spellings are set — same containment the Rust API suite uses
        # (tests/api_protocol_verification.rs:312-323). Without CLAUDEX_BASE_URL
        # the request goes to the real api.anthropic.com.
        "ANTHROPIC_BASE_URL": f"http://127.0.0.1:{port}",
        "CLAUDEX_BASE_URL": f"http://127.0.0.1:{port}",
        "OPENAI_BASE_URL": f"http://127.0.0.1:{port}",
        "ANTHROPIC_API_KEY": "test-key",
        "CLAUDEX_API_KEY": "test-key",
        "CLAUDEX_MAX_RETRIES": "0",
        "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC": "1",
        "NO_PROXY": "127.0.0.1,localhost",
        "no_proxy": "127.0.0.1,localhost",
        "CLAUDE_CODE_GIT_BASH_PATH": r"E:\app\Git\bin\bash.exe",
    }
    effective_argv = [
        "--api-format",
        "anthropic",
        "--no-session-persistence",
        *argv,
    ]

    started = threading.Event()
    result: dict = {}

    def invoke() -> None:
        started.set()
        try:
            completed = subprocess.run(
                [str(bin_path), *effective_argv],
                input=(stdin_data.encode() if stdin_data is not None else b""),
                cwd=str(workdir),
                env=env,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                timeout=timeout_s,
            )
            result.update(
                exit=completed.returncode,
                stdout=completed.stdout.decode("utf-8", "replace")[:4000],
                stderr=completed.stderr.decode("utf-8", "replace")[:4000],
            )
        except subprocess.TimeoutExpired as err:
            result.update(
                exit="timeout",
                stdout=(err.stdout or b"").decode("utf-8", "replace")[:4000],
                stderr=(err.stderr or b"").decode("utf-8", "replace")[:4000],
            )

    worker = threading.Thread(target=invoke)
    worker.start()
    started.wait(5)
    worker.join(timeout_s + 15)
    server.shutdown()
    server.server_close()

    record = {
        "scenario": name,
        "argv": argv,
        "effective_argv": effective_argv,
        "stdin": stdin_data,
        "exit": result.get("exit"),
        "stdout_head": result.get("stdout", "")[:600],
        "stderr_head": result.get("stderr", "")[:600],
        "requests": len(capture.records),
    }
    if not capture.records:
        record["error"] = "no request reached the loopback provider"
        return record

    body = capture.records[0]["body"]
    tools = body.get("tools") or []
    names = [t.get("name") for t in tools]
    record.update(
        path=capture.records[0]["path"],
        model=body.get("model"),
        stream=body.get("stream"),
        max_tokens=body.get("max_tokens"),
        system_len=len(json.dumps(body.get("system"))) if body.get("system") is not None else 0,
        message_count=len(body.get("messages") or []),
        tool_count=len(tools),
        tool_names=names,
        ascii_sorted=is_ascii_sorted([n for n in names if isinstance(n, str)]),
        tools=[tool_record(t) for t in tools],
        beta_header=capture.records[0]["headers"].get("anthropic-beta"),
    )
    return record


SCENARIOS = [
    ("default", ["-p", "hi"], None),
    ("tools_subset", ["-p", "hi", "--tools", "Read", "Grep"], None),
    (
        "stream_json",
        ["-p", "--input-format", "stream-json", "--output-format", "stream-json", "--verbose"],
        json.dumps({"type": "user", "message": {"role": "user", "content": "hi"}}) + "\n",
    ),
]


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--bin", type=Path, required=True, help="claudex binary to drive")
    parser.add_argument("--out", type=Path, default=GOLDEN_DIR / "rust_wire_summary.json")
    parser.add_argument("--raw-dir", type=Path, default=None, help="also write raw request bodies here")
    parser.add_argument("--timeout", type=int, default=90)
    args = parser.parse_args()

    if not args.bin.exists():
        print(f"binary not found: {args.bin}", file=sys.stderr)
        return 2

    scratch = Path(tempfile.mkdtemp(prefix="fast100-wire-", dir=os.environ.get("TEMP") or None))
    workdir = scratch / "cwd"
    config_dir = scratch / "config"
    workdir.mkdir(parents=True, exist_ok=True)
    config_dir.mkdir(parents=True, exist_ok=True)

    results = []
    failures = 0
    for name, argv, stdin_data in SCENARIOS:
        record = run_scenario(name, argv, stdin_data, args.bin, workdir, config_dir, args.timeout)
        results.append(record)
        if record.get("requests", 0) == 0:
            failures += 1
            print(f"[{name}] NO REQUEST  exit={record.get('exit')} stderr={record.get('stderr_head','')!r}")
        else:
            print(
                f"[{name}] tools={record['tool_count']} sorted={record['ascii_sorted']} "
                f"model={record['model']} stream={record['stream']} exit={record['exit']}"
            )
            print("    " + " ".join(record["tool_names"]))

    summary = {
        "binary": str(args.bin),
        "captured_at": __import__("datetime").datetime.now().astimezone().isoformat(timespec="seconds"),
        "scenarios": results,
    }
    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text(json.dumps(summary, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print(f"summary -> {args.out}")

    if args.raw_dir:
        args.raw_dir.mkdir(parents=True, exist_ok=True)
        for record in results:
            (args.raw_dir / f"{record['scenario']}.json").write_text(
                json.dumps(record, indent=2, ensure_ascii=False) + "\n", encoding="utf-8"
            )

    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())
