#!/usr/bin/env python3
"""fast100 V1 lane — 80/120-column TUI snapshots for the Rust CLI.

Scope
-----
Three high-value screens, captured through a real Windows pseudo-console:

    main     the assembled main view, nothing typed
    model    `/model` picker
    config   `/config` dialog

Each screen is captured at 80x24 and 120x30 and written as *screen text* (the
final visible grid after replaying the ANSI stream), to
`tests/golden/fast100/tui_<screen>_<cols>x<rows>.txt`.

This is a skeleton, deliberately: it produces comparable text a reviewer can
diff by eye or with `diff`, and it records the raw console bytes alongside so
a later lane can tighten the renderer without recapturing. It does not try to
assert cursor position or colour, which need a fuller VT model than the grid
below.

PTY runs are serial by construction (the loop is single-threaded), because two
concurrent ConPTY children on this host fight over the console.

Usage
-----
    export TEMP=E:/agent/tmp/r43 TMP=E:/agent/tmp/r43
    python tests/fast100_tui_snapshots.py \
        --bin C:/Users/Administrator/Desktop/codeness-standalone-20261116/codeness.exe

    # one screen / one size while iterating
    python tests/fast100_tui_snapshots.py --bin ... --screen model --cols 80

    # verify a fresh capture against the checked-in goldens (non-zero on drift)
    python tests/fast100_tui_snapshots.py --bin ... --check

Raw bytes go to `target/fast100-tui/<screen>_<cols>x<rows>.bin` unless
`--raw-dir` says otherwise. The child is killed at the deadline; an exit code
of 124 in the snapshot header is the expected, non-failing outcome for an
interactive screen.

`--check` compares only the visible screen grid (everything after the `---`
header separator). The header carries host-specific paths, the exit code and
byte counts, which are useful evidence but are not stable across machines; the
grid is the golden frame. A failed capture is left under
`<raw-dir>/actual/` for inspection.
"""
from __future__ import annotations

import argparse
import codecs
import difflib
import faulthandler
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import threading
import time
import unicodedata
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import pty_run  # noqa: E402  (same-directory ConPTY driver)

if os.environ.get("FAST100_PTY_TRACE"):
    # Diagnostic hook: dump Python stacks while a ConPTY capture is wedged.
    faulthandler.dump_traceback_later(float(os.environ["FAST100_PTY_TRACE"]), repeat=True)

REPO = Path(__file__).resolve().parents[1]
GOLDEN = REPO / "tests" / "golden" / "fast100"
HEADER_SEPARATOR = "---\n"

# A capture must name a model: the screen environment points the client at the
# local mock server, which is not a first-party endpoint, so the "native model
# default" branch of config resolution is intentionally closed. Without this the
# child exits before the TUI paints ("No model configured for this compatible
# provider"). Pin the Balance tier's deployment so every frame is comparable.
DEFAULT_MODEL = "claude-sonnet-4-6"

# Default capture matrix. `main` and `help` are the surfaces the status/footer
# work touched, so they cover the four audited widths plus a short frame. The
# dialogs stay at the two historical sizes to keep the check under two minutes.
DEFAULT_SIZES = {
    "main": [(40, 24), (60, 24), (80, 24), (120, 30), (40, 12)],
    "help": [(40, 24), (60, 24), (80, 24), (120, 30), (40, 12)],
    "model": [(80, 24), (120, 30)],
    "config": [(80, 24), (120, 30)],
}


def stable_frame(text: str, scratch: Path) -> str:
    """Replace the run's absolute scratch home so the grid is portable.

    The welcome header paints `current_dir()`. The capture uses a deterministic
    scratch directory under TEMP, but its absolute prefix still differs between
    machines and would otherwise be baked into the golden body (the header is
    already excluded by `_screen_body`). A middle-ellipsized path such as
    `E:\\…\\fast100-tui-main-40x24\\cwd` no longer contains the full prefix, so
    that form is normalized from the stable directory leaf.
    """
    text = text.replace(str(scratch), "<home>")
    leaf = re.escape(scratch.name)
    return re.sub(rf"[A-Za-z]:\\…\\{leaf}", "<home>", text)


def _screen_body(text: str) -> str:
    """Return the visible grid after the header, LF-normalized.

    The header records host paths, exit codes and byte counts; comparing it
    would make the golden machine-specific. Everything after the first `---`
    separator is the frame a reviewer checks.
    """
    normalized = text.replace("\r\n", "\n")
    _head, separator, body = normalized.partition(HEADER_SEPARATOR)
    return body if separator else normalized

RESPONSE = json.dumps({
    "id": "msg_fixture",
    "type": "message",
    "role": "assistant",
    "model": "fixture-model",
    "content": [{"type": "text", "text": "ok"}],
    "stop_reason": "end_turn",
    "stop_sequence": None,
    "usage": {"input_tokens": 7, "output_tokens": 3},
}).encode()


class _Handler(BaseHTTPRequestHandler):
    """Answers startup pings so the TUI does not paint a network error."""

    def do_POST(self):  # noqa: N802
        length = int(self.headers.get("Content-Length", "0"))
        if length:
            self.rfile.read(length)
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(RESPONSE)))
        self.end_headers()
        self.wfile.write(RESPONSE)

    def do_HEAD(self):  # noqa: N802
        self.send_response(204)
        self.send_header("Content-Length", "0")
        self.end_headers()

    def log_message(self, *args):
        pass


def start_mock() -> tuple[HTTPServer, int]:
    server = HTTPServer(("127.0.0.1", 0), _Handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return server, server.server_address[1]


def cell_width(ch: str) -> int:
    if unicodedata.combining(ch):
        return 0
    return 2 if unicodedata.east_asian_width(ch) in ("W", "F") else 1


class Screen:
    """Small VT100 grid replayer: enough for Ink's relative-move painting.

    Handles CR/LF/BS, CSI cursor moves, erase-in-line/display, scroll, and
    ignores SGR/OSC/DEC-private modes. Alt-screen entry (`?1049h`) clears the
    grid, which matches what a terminal shows after the switch.
    """

    def __init__(self, cols: int, rows: int) -> None:
        self.cols = cols
        self.rows = rows
        self.grid = [[" "] * cols for _ in range(rows)]
        self.x = 0
        self.y = 0
        self._pending = ""
        self._decoder = codecs.getincrementaldecoder("utf-8")("replace")

    # -- grid helpers -------------------------------------------------------
    def _put(self, ch: str) -> None:
        width = cell_width(ch)
        if width == 0:
            return
        if self.x >= self.cols:
            self.x = 0
            self._newline()
        self.grid[self.y][self.x] = ch
        if width == 2 and self.x + 1 < self.cols:
            self.grid[self.y][self.x + 1] = ""
        self.x += width

    def _newline(self) -> None:
        self.y += 1
        if self.y >= self.rows:
            self.grid.pop(0)
            self.grid.append([" "] * self.cols)
            self.y = self.rows - 1

    def _erase_line(self, mode: int) -> None:
        if mode == 0:
            for x in range(self.x, self.cols):
                self.grid[self.y][x] = " "
        elif mode == 1:
            for x in range(0, min(self.x + 1, self.cols)):
                self.grid[self.y][x] = " "
        else:
            self.grid[self.y] = [" "] * self.cols

    def _erase_display(self, mode: int) -> None:
        if mode == 0:
            self._erase_line(0)
            for y in range(self.y + 1, self.rows):
                self.grid[y] = [" "] * self.cols
        elif mode == 1:
            self._erase_line(1)
            for y in range(0, self.y):
                self.grid[y] = [" "] * self.cols
        else:
            self.grid = [[" "] * self.cols for _ in range(self.rows)]
            if mode == 3:
                self.x = self.y = 0

    def _scroll_up(self, count: int) -> None:
        for _ in range(max(1, count)):
            self.grid.pop(0)
            self.grid.append([" "] * self.cols)

    def _scroll_down(self, count: int) -> None:
        for _ in range(max(1, count)):
            self.grid.pop()
            self.grid.insert(0, [" "] * self.cols)

    def _csi(self, params: str, final: str) -> None:
        private = params.startswith("?")
        body = params.lstrip("?")
        nums = [int(part) if part else 0 for part in body.split(";")] if body else []
        first = nums[0] if nums else 0

        if private:
            # 1049h/l: alternate screen; both directions leave a usable grid.
            if body == "1049" and final in "hl":
                self.grid = [[" "] * self.cols for _ in range(self.rows)]
                self.x = self.y = 0
            return

        if final == "A":
            self.y = max(0, self.y - max(1, first))
        elif final == "B":
            self.y = min(self.rows - 1, self.y + max(1, first))
        elif final == "C":
            self.x = min(self.cols - 1, self.x + max(1, first))
        elif final == "D":
            self.x = max(0, self.x - max(1, first))
        elif final == "E":
            self.y = min(self.rows - 1, self.y + max(1, first))
            self.x = 0
        elif final == "F":
            self.y = max(0, self.y - max(1, first))
            self.x = 0
        elif final == "G":
            self.x = min(self.cols - 1, max(0, max(1, first) - 1))
        elif final in ("H", "f"):
            row = max(1, nums[0] if nums else 1)
            col = max(1, nums[1] if len(nums) > 1 and nums[1] else 1)
            self.y = min(self.rows - 1, row - 1)
            self.x = min(self.cols - 1, col - 1)
        elif final == "d":
            self.y = min(self.rows - 1, max(1, first) - 1)
        elif final == "J":
            self._erase_display(first)
        elif final == "K":
            self._erase_line(first)
        elif final == "S":
            self._scroll_up(first)
        elif final == "T":
            self._scroll_down(first)
        # m (SGR), h/l, q (cursor style), r (scroll region) are visual only.

    def feed(self, data: bytes) -> None:
        text = self._pending + self._decoder.decode(data)
        self._pending = ""
        i = 0
        length = len(text)
        while i < length:
            ch = text[i]
            if ch == "\x1b":
                consumed = self._escape(text, i)
                if consumed == 0:
                    # Incomplete sequence: keep for the next chunk.
                    self._pending = text[i:]
                    return
                i += consumed
                continue
            if ch == "\r":
                self.x = 0
            elif ch == "\n":
                self._newline()
            elif ch == "\b":
                self.x = max(0, self.x - 1)
            elif ch == "\t":
                self.x = min(self.cols - 1, (self.x // 8 + 1) * 8)
            elif ch == "\x07":
                pass
            else:
                self._put(ch)
            i += 1

    def _escape(self, text: str, i: int) -> int:
        """Return the number of characters consumed, or 0 when incomplete."""
        if i + 1 >= len(text):
            return 0
        kind = text[i + 1]
        if kind == "[":
            j = i + 2
            while j < len(text) and not ("\x40" <= text[j] <= "\x7e"):
                j += 1
            if j >= len(text):
                return 0
            self._csi(text[i + 2:j], text[j])
            return j - i + 1
        if kind == "]":
            j = i + 2
            while j < len(text):
                if text[j] == "\x07":
                    return j - i + 1
                if text[j] == "\x1b" and j + 1 < len(text) and text[j + 1] == "\\":
                    return j - i + 2
                j += 1
            return 0
        if kind in "()":  # charset designation
            return 3 if i + 2 < len(text) else 0
        if kind == "c":  # full reset
            self.__init__(self.cols, self.rows)
            return 2
        if kind in "78":  # save/restore cursor: not modelled
            return 2
        return 2

    def render(self) -> str:
        lines = ["".join(row).rstrip() for row in self.grid]
        while lines and not lines[-1]:
            lines.pop()
        return "\n".join(lines)


SCREENS = {
    # A fresh config home starts on the workspace-trust dialog, so the first
    # keystroke accepts it. The settle window must outlast the last keystroke
    # plus the repaint; snapshots are taken at the deadline.
    "main": [(2.5, b"\r")],
    "help": [(2.5, b"\r"), (4.5, b"?")],
    "model": [(2.5, b"\r"), (4.5, b"/model"), (5.0, b"\r")],
    "config": [(2.5, b"\r"), (4.5, b"/config"), (5.0, b"\r")],
}


def run_screen(
    binary: Path,
    screen: str,
    cols: int,
    rows: int,
    settle: float,
    raw_dir: Path,
    model: str,
) -> dict:
    server, port = start_mock()
    # A stable scratch name keeps the absolute project path printed in the
    # welcome header identical between a generate run and a later check. The
    # directory is reset so no trust marker or settings survive into the frame.
    scratch = Path(tempfile.gettempdir()) / f"fast100-tui-{screen}-{cols}x{rows}"
    shutil.rmtree(scratch, ignore_errors=True)
    cwd = scratch / "cwd"
    config = scratch / "config"
    cwd.mkdir(parents=True, exist_ok=True)
    config.mkdir(parents=True, exist_ok=True)

    env_backup = os.environ.copy()
    os.environ.update({
        "HOME": str(scratch),
        "USERPROFILE": str(scratch),
        "CLAUDE_CONFIG_DIR": str(config),
        "DOGE_CONFIG_DIR": str(config),
        "ANTHROPIC_BASE_URL": f"http://127.0.0.1:{port}",
        "CODENESS_BASE_URL": f"http://127.0.0.1:{port}",
        "ANTHROPIC_API_KEY": "test-key",
        "CODENESS_API_KEY": "test-key",
        "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC": "1",
        "CLAUDE_CODE_GIT_BASH_PATH": r"E:\app\Git\bin\bash.exe",
        "NO_PROXY": "127.0.0.1,localhost",
        "no_proxy": "127.0.0.1,localhost",
        "TERM": "xterm-256color",
    })

    out_path = raw_dir / f"{screen}_{cols}x{rows}.bin"
    exit_path = raw_dir / f"{screen}_{cols}x{rows}.exit"
    argv = [str(binary), "--model", model]
    started = time.monotonic()
    try:
        code = pty_run.run(
            argv,
            str(out_path),
            str(exit_path),
            timeout_s=settle + 6,
            cwd=str(cwd),
            cols=cols,
            rows=rows,
            feed=SCREENS[screen],
            kill_on_timeout=True,
        )
    finally:
        os.environ.clear()
        os.environ.update(env_backup)
        server.shutdown()
        server.server_close()

    raw = out_path.read_bytes() if out_path.exists() else b""
    grid = Screen(cols, rows)
    grid.feed(raw)
    text = stable_frame(grid.render(), scratch)
    return {
        "screen": screen,
        "cols": cols,
        "rows": rows,
        "exit": code,
        "elapsed_s": round(time.monotonic() - started, 2),
        "raw_bytes": len(raw),
        "text": text,
        "raw_path": str(out_path),
    }


def main() -> int:
    for stream in (sys.stdout, sys.stderr):
        # The ConPTY replay is UTF-8, but a default Windows console stream is
        # GBK. The unified diff contains `❯`/box glyphs, so an un-reconfigured
        # stream used to abort the whole check with UnicodeEncodeError instead
        # of reporting the frame.
        stream.reconfigure(encoding="utf-8", errors="replace")
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--bin", type=Path, required=True)
    parser.add_argument(
        "--model",
        default=DEFAULT_MODEL,
        help="deployment passed with --model so the mock endpoint has one",
    )
    parser.add_argument("--screen", choices=[*SCREENS, "all"], default="all")
    parser.add_argument(
        "--cols", type=int, choices=[40, 60, 80, 120], default=0, help="0 = 80 and 120"
    )
    parser.add_argument("--rows", type=int, default=0, help="0 = 24 for 80 cols, 30 for 120")
    parser.add_argument("--settle", type=float, default=4.0, help="seconds before the snapshot deadline")
    parser.add_argument("--raw-dir", type=Path, default=REPO / "target" / "fast100-tui")
    parser.add_argument("--out-dir", type=Path, default=GOLDEN)
    parser.add_argument(
        "--check",
        action="store_true",
        help="compare captured grids with the goldens instead of overwriting them",
    )
    args = parser.parse_args()

    if not args.bin.exists():
        print(f"binary not found: {args.bin}", file=sys.stderr)
        return 2
    args.raw_dir.mkdir(parents=True, exist_ok=True)
    args.out_dir.mkdir(parents=True, exist_ok=True)

    screens = list(SCREENS) if args.screen == "all" else [args.screen]
    results = []
    failures: list[str] = []
    actual_dir = args.raw_dir / "actual"
    if args.check:
        actual_dir.mkdir(parents=True, exist_ok=True)

    for screen in screens:  # serial: never two ConPTY children at once
        if args.cols or args.rows:
            widths = [args.cols] if args.cols else [80, 120]
            sizes = [(cols, args.rows or (24 if cols <= 80 else 30)) for cols in widths]
        else:
            sizes = DEFAULT_SIZES.get(screen, [(80, 24), (120, 30)])
        for cols, rows in sizes:
            print(f"[{screen} {cols}x{rows}] capturing ...", flush=True)
            result = run_screen(
                args.bin, screen, cols, rows, args.settle, args.raw_dir, args.model
            )
            header = (
                "# fast100 TUI snapshot\n"
                f"screen: {screen}\n"
                f"size: {cols}x{rows}\n"
                f"binary: {args.bin}\n"
                f"exit: {result['exit']} (124 = deadline kill, expected for an interactive screen)\n"
                f"raw_bytes: {result['raw_bytes']}\n"
                f"raw: {result['raw_path']}\n"
                "---\n"
            )
            target = args.out_dir / f"tui_{screen}_{cols}x{rows}.txt"
            if args.check:
                captured = header + result["text"] + "\n"
                (actual_dir / target.name).write_text(captured, encoding="utf-8")
                if not target.exists():
                    failures.append(target.name)
                    print(f"    FAIL {target.name}: golden missing", flush=True)
                    continue
                golden_body = _screen_body(target.read_text(encoding="utf-8"))
                actual_body = result["text"].replace("\r\n", "\n") + "\n"
                if golden_body == actual_body:
                    print(f"    PASS {target.name}", flush=True)
                else:
                    failures.append(target.name)
                    print(f"    FAIL {target.name}", flush=True)
                    diff = difflib.unified_diff(
                        golden_body.splitlines(keepends=True),
                        actual_body.splitlines(keepends=True),
                        fromfile=f"golden/{target.name}",
                        tofile=f"actual/{target.name}",
                    )
                    sys.stdout.writelines(diff)
                    print(f"    actual capture -> {actual_dir / target.name}", flush=True)
            else:
                target.write_text(header + result["text"] + "\n", encoding="utf-8")
                result.pop("text")
                results.append(result)
                print(f"    exit={result['exit']} bytes={result['raw_bytes']} -> {target}", flush=True)

    if args.check:
        if failures:
            print(f"snapshot check failed: {len(failures)} mismatched screen(s)", file=sys.stderr)
            return 1
        print("snapshot check passed")
        return 0

    manifest = args.out_dir / "tui_snapshots.json"
    manifest.write_text(json.dumps({"binary": str(args.bin), "screens": results}, indent=2) + "\n",
                        encoding="utf-8")
    print(f"manifest -> {manifest}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
