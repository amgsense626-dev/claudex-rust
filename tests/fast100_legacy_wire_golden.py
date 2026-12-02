#!/usr/bin/env python3
"""Build `tests/golden/fast100/legacy_wire_real.json` from a real legacy run.

This is the companion to `tests/fast100_wire_capture.py` (which drives the Rust
binary).  It does not run the legacy CLI; it summarises the request bodies a
loopback mock provider recorded, so the golden file can be regenerated from a
fresh capture without hand-editing.

The legacy CLI cannot reach api.anthropic.com from this host, so the capture is
produced with `tests/fast100_legacy_stall_probe.ts`:

    bun --preload tests/fast100_legacy_stall_probe.ts src/bootstrap-entry.ts \
        -p "hi" --debug-file <log>

with FAST100_FAKE_PRECONNECT=1 (answer the preconnect HEAD locally) and
FAST100_PATCH_FILE_PERSISTENCE=1 (restore three constants the reconstructed
`src/utils/filePersistence/types.ts` lost).  Those switches only affect the
harness: the Messages request below is emitted by unmodified legacy code.

Usage:
    python tests/fast100_legacy_wire_golden.py \
        --all E:/agent/tmp/w5/legacy_capture.json.all \
        --headers E:/agent/tmp/w5/legacy_capture.json \
        --rust tests/golden/fast100/rust_request_final.json

The mock writes a headers-less `{"path","body"}` line per request to `.all`
and the last full record to `--headers` (headers for the final request only).
"""
from __future__ import annotations

import argparse
import datetime
import hashlib
import json
import sys
from pathlib import Path

REPO = Path(__file__).resolve().parents[1]
DEFAULT_OUT = REPO / "tests" / "golden" / "fast100" / "legacy_wire_real.json"


def canonical(body: dict) -> str:
    return json.dumps(body, sort_keys=True, separators=(",", ":"), ensure_ascii=False)


def load_messages_records(path: Path) -> list[dict]:
    records: list[dict] = []
    with path.open(encoding="utf-8") as handle:
        for line in handle:
            try:
                rec = json.loads(line)
            except json.JSONDecodeError:
                continue
            body = rec.get("body") or {}
            if str(rec.get("path", "")).startswith("/v1/messages") and body.get("tools"):
                records.append(rec)
    return records


def tool_record(tool: dict) -> dict:
    schema = tool.get("input_schema") or {}
    props = schema.get("properties") if isinstance(schema, dict) else None
    return {
        "name": tool.get("name"),
        "description_len": len(tool.get("description") or ""),
        "required": schema.get("required") if isinstance(schema, dict) else None,
        "input_schema_keys": sorted(props) if isinstance(props, dict) else [],
    }


def summarise(rec: dict, headers: dict | None) -> dict:
    body = rec["body"]
    tools = body.get("tools") or []
    names = [t.get("name") for t in tools]
    summary = {
        "path": rec.get("path"),
        "stream_field": body.get("stream"),
        "model": body.get("model"),
        "max_tokens": body.get("max_tokens"),
        "message_count": len(body.get("messages") or []),
        "system_json_chars": len(json.dumps(body.get("system"), ensure_ascii=False))
        if body.get("system") is not None
        else 0,
        "thinking": body.get("thinking"),
        "context_management": body.get("context_management"),
        "body_chars": len(json.dumps(body, ensure_ascii=False)),
        "body_sha256": hashlib.sha256(canonical(body).encode()).hexdigest(),
        "tool_count": len(tools),
        "tool_names": names,
        "ascii_sorted": names == sorted(names),
        "tools": [tool_record(t) for t in tools],
    }
    if headers:
        lowered = {k.lower(): v for k, v in headers.items()}
        summary["headers"] = {
            "content_type": lowered.get("content-type"),
            "user_agent": lowered.get("user-agent"),
            "anthropic_beta": lowered.get("anthropic-beta"),
            "x_app": lowered.get("x-app"),
            "authorization_present": "authorization" in lowered,
        }
    return summary


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--all", type=Path, required=True, help="mock .all JSONL with {path,body}")
    parser.add_argument("--headers", type=Path, default=None, help="last full record (has headers)")
    parser.add_argument("--rust", type=Path, default=None, help="Rust request golden for cross-check")
    parser.add_argument("--out", type=Path, default=DEFAULT_OUT)
    parser.add_argument("--command", default='bun --preload tests/fast100_legacy_stall_probe.ts src/bootstrap-entry.ts -p "hi"')
    args = parser.parse_args()

    records = load_messages_records(args.all)
    if not records:
        print(f"no /v1/messages requests with tools in {args.all}", file=sys.stderr)
        return 2

    head = None
    if args.headers and args.headers.exists():
        head = json.loads(args.headers.read_text(encoding="utf-8"))

    requests = [summarise(rec, head.get("headers") if head else None) for rec in records]

    summary = {
        "schema": "fast100.legacy_wire_real/1",
        "captured_at": datetime.datetime.now().astimezone().isoformat(timespec="seconds"),
        "source": "legacy TypeScript CLI (bun), real request pipeline, loopback mock provider",
        "command": args.command,
        "harness": {
            "preconnect_head": "synthesised locally (FAST100_FAKE_PRECONNECT=1); host cannot reach api.anthropic.com",
            "file_persistence_exports": "test-only Bun.plugin injection of DEFAULT_UPLOAD_CONCURRENCY/FILE_COUNT_LIMIT/OUTPUTS_SUBDIR",
            "auth": "scratch CLAUDE_CONFIG_DIR customApiEndpoint (anthropic, baseURL=loopback, apiKey fixture)",
            "response": "mock 200 (SSE for stream=true, JSON otherwise); request bodies are unmodified legacy output",
        },
        "request_count": len(requests),
        "request": requests[0],
        "repeat_request": requests[-1] if len(requests) > 1 else None,
        "repeat_diff": (
            sorted(
                {
                    k
                    for k in set(requests[0]) | set(requests[-1])
                    if requests[0].get(k) != requests[-1].get(k)
                }
            )
            if len(requests) > 1
            else []
        ),
    }

    if args.rust and args.rust.exists():
        rust = json.loads(args.rust.read_text(encoding="utf-8"))
        rust_body = rust.get("body", rust)
        rust_tools = rust_body.get("tools") or []
        legacy_by_name = {t["name"]: t for t in requests[0]["tools"]}
        rows = []
        for tool in rust_tools:
            legacy = legacy_by_name.get(tool.get("name"))
            rows.append(
                {
                    "name": tool.get("name"),
                    "legacy_description_len": legacy["description_len"] if legacy else None,
                    "rust_description_len": len(tool.get("description") or ""),
                    "delta": (
                        len(tool.get("description") or "") - legacy["description_len"]
                        if legacy
                        else None
                    ),
                }
            )
        summary["rust_cross_check"] = {
            "rust_golden": str(args.rust.relative_to(REPO)) if args.rust.is_relative_to(REPO) else str(args.rust),
            "same_tool_names_in_order": [t.get("name") for t in rust_tools] == requests[0]["tool_names"],
            "tool_count": {"legacy": requests[0]["tool_count"], "rust": len(rust_tools)},
            "tools": rows,
        }

    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text(json.dumps(summary, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print(f"wrote {args.out} ({summary['request_count']} requests, {summary['request']['tool_count']} tools)")
    return 0


if __name__ == "__main__":
    sys.exit(main())