"""Minimal ConPTY driver: run a child on a real Windows pseudo-console.

Both fds given to the child are the ConPTY's, so `is_terminal()` (Rust) and
`isatty()` are true for stdin AND stdout. This is what lets a `claudex -p` run
reach the `can_prompt` arm in `rust/main.rs:11065` that the prompt-tool dispatch
lives behind.

Usage: pty_run.py <out-console-bytes> <exitcode-file> -- <argv...>
Env is inherited. Not a pytest; driven by the Rust test.
"""
import ctypes
import os
import sys
import time
from ctypes import wintypes

k32 = ctypes.WinDLL("kernel32", use_last_error=True)

# --- structs ---
class COORD(ctypes.Structure):
    _fields_ = [("X", ctypes.c_short), ("Y", ctypes.c_short)]

class STARTUPINFOW(ctypes.Structure):
    _fields_ = [
        ("cb", wintypes.DWORD),
        ("lpReserved", wintypes.LPWSTR),
        ("lpDesktop", wintypes.LPWSTR),
        ("lpTitle", wintypes.LPWSTR),
        ("dwX", wintypes.DWORD), ("dwY", wintypes.DWORD),
        ("dwXSize", wintypes.DWORD), ("dwYSize", wintypes.DWORD),
        ("dwXCountChars", wintypes.DWORD), ("dwYCountChars", wintypes.DWORD),
        ("dwFillAttribute", wintypes.DWORD), ("dwFlags", wintypes.DWORD),
        ("wShowWindow", wintypes.WORD), ("cbReserved2", wintypes.WORD),
        ("lpReserved2", ctypes.c_void_p),
        ("hStdInput", wintypes.HANDLE), ("hStdOutput", wintypes.HANDLE),
        ("hStdError", wintypes.HANDLE),
    ]

class STARTUPINFOEXW(ctypes.Structure):
    _fields_ = [("StartupInfo", STARTUPINFOW),
                ("lpAttributeList", ctypes.c_void_p)]

class PROCESS_INFORMATION(ctypes.Structure):
    _fields_ = [("hProcess", wintypes.HANDLE), ("hThread", wintypes.HANDLE),
                ("dwProcessId", wintypes.DWORD), ("dwThreadId", wintypes.DWORD)]

PSEUDOCONSOLE_INHERIT_CURSOR = 0x1
HANDLE_FLAG_INHERIT = 0x1
EXTENDED_STARTUPINFO_PRESENT = 0x00080000
CREATE_UNICODE_ENVIRONMENT = 0x00000400
WAIT_TIMEOUT = 0x102
WAIT_OBJECT_0 = 0x0

k32.CreatePseudoConsole.argtypes = [COORD, wintypes.HANDLE, wintypes.HANDLE, wintypes.DWORD, ctypes.POINTER(wintypes.HANDLE)]
k32.CreatePseudoConsole.restype = ctypes.c_long
k32.ResizePseudoConsole.argtypes = [wintypes.HANDLE, COORD]
k32.ResizePseudoConsole.restype = ctypes.c_long
k32.ClosePseudoConsole.argtypes = [wintypes.HANDLE]
k32.CreatePipe.argtypes = [ctypes.POINTER(wintypes.HANDLE), ctypes.POINTER(wintypes.HANDLE), ctypes.c_void_p, wintypes.DWORD]
k32.CreatePipe.restype = wintypes.BOOL
k32.SetHandleInformation.argtypes = [wintypes.HANDLE, wintypes.DWORD, wintypes.DWORD]
k32.SetHandleInformation.restype = wintypes.BOOL
k32.InitializeProcThreadAttributeList.argtypes = [ctypes.c_void_p, wintypes.DWORD, wintypes.DWORD, ctypes.POINTER(ctypes.c_size_t)]
k32.InitializeProcThreadAttributeList.restype = wintypes.BOOL
k32.UpdateProcThreadAttribute.argtypes = [ctypes.c_void_p, wintypes.DWORD, ctypes.c_size_t, ctypes.c_void_p, ctypes.c_size_t, ctypes.c_void_p, ctypes.c_void_p]
k32.UpdateProcThreadAttribute.restype = wintypes.BOOL
k32.CreateProcessW.argtypes = [wintypes.LPCWSTR, wintypes.LPWSTR, ctypes.c_void_p, ctypes.c_void_p, wintypes.BOOL, wintypes.DWORD, ctypes.c_void_p, wintypes.LPCWSTR, ctypes.c_void_p, ctypes.POINTER(PROCESS_INFORMATION)]
k32.CreateProcessW.restype = wintypes.BOOL
k32.WaitForSingleObject.argtypes = [wintypes.HANDLE, wintypes.DWORD]
k32.WaitForSingleObject.restype = wintypes.DWORD
k32.GetExitCodeProcess.argtypes = [wintypes.HANDLE, ctypes.POINTER(wintypes.DWORD)]
k32.GetExitCodeProcess.restype = wintypes.BOOL
k32.ReadFile.argtypes = [wintypes.HANDLE, ctypes.c_void_p, wintypes.DWORD, ctypes.POINTER(wintypes.DWORD), ctypes.c_void_p]
k32.ReadFile.restype = wintypes.BOOL
k32.WriteFile.argtypes = [wintypes.HANDLE, ctypes.c_void_p, wintypes.DWORD, ctypes.POINTER(wintypes.DWORD), ctypes.c_void_p]
k32.WriteFile.restype = wintypes.BOOL
k32.CloseHandle.argtypes = [wintypes.HANDLE]
k32.TerminateProcess.argtypes = [wintypes.HANDLE, wintypes.UINT]
k32.TerminateProcess.restype = wintypes.BOOL


class AttrList:
    def __init__(self, hpc):
        size = ctypes.c_size_t(0)
        k32.InitializeProcThreadAttributeList(None, 1, 0, ctypes.byref(size))
        self.buf = ctypes.create_string_buffer(size.value)
        self.ptr = ctypes.cast(self.buf, ctypes.c_void_p)
        if not k32.InitializeProcThreadAttributeList(self.ptr, 1, 0, ctypes.byref(size)):
            raise OSError(ctypes.get_last_error(), "InitializeProcThreadAttributeList")
        self.size = size.value
        # PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE = 0x00020016
        # TUI_PTY_PROBE.md (2026-11-16): the HPCON must be passed BY VALUE, not
        # by address. With `&hpcon` the console attaches and every sample of the
        # output pipe reports avail=0 ...
        # for `cmd /c echo` too. `lpValue = hpcon` is the hard gate; the flag
        # shape below is the second half.
        ok = k32.UpdateProcThreadAttribute(self.ptr, 0, 0x00020016,
                                           hpc, ctypes.sizeof(wintypes.HANDLE),
                                           None, None)
        if not ok:
            raise OSError(ctypes.get_last_error(), "UpdateProcThreadAttribute")


def _quote_arg(arg):
    """MSVCRT command-line quoting, so each argv survives CreateProcessW."""
    if arg == "":
        return '""'
    if not any(c in arg for c in ' \t\n\v"'):
        return arg
    out = ['"']
    backslashes = 0
    for ch in arg:
        if ch == "\\":
            backslashes += 1
        elif ch == '"':
            out.append("\\" * (backslashes * 2 + 1))
            out.append('"')
            backslashes = 0
        else:
            out.append("\\" * backslashes)
            out.append(ch)
            backslashes = 0
    out.append("\\" * (backslashes * 2))
    out.append('"')
    return "".join(out)


def _attempt(argv, out_path, exit_path, timeout_s, cwd, cols=120, rows=30, feed=None, kill_on_timeout=False):
    in_r = wintypes.HANDLE(); in_w = wintypes.HANDLE()
    out_r = wintypes.HANDLE(); out_w = wintypes.HANDLE()
    k32.CreatePipe(ctypes.byref(in_r), ctypes.byref(in_w), None, 0)
    k32.CreatePipe(ctypes.byref(out_r), ctypes.byref(out_w), None, 0)
    # ConPTY keeps its own handles; do not let them be inherited.
    k32.SetHandleInformation(in_w, HANDLE_FLAG_INHERIT, 0)
    k32.SetHandleInformation(out_r, HANDLE_FLAG_INHERIT, 0)

    hpc = wintypes.HANDLE()
    hr = k32.CreatePseudoConsole(COORD(cols, rows), in_r, out_w, 0, ctypes.byref(hpc))
    if hr != 0:
        raise OSError("CreatePseudoConsole HRESULT=%#x" % (hr & 0xFFFFFFFF))
    k32.CloseHandle(in_r)
    k32.CloseHandle(out_w)

    si = STARTUPINFOEXW()
    si.StartupInfo.cb = ctypes.sizeof(STARTUPINFOEXW)
    # Third defect in the r120 driver: dwFlags was 0. The probe requires
    # STARTF_USESTDHANDLES with NULL hStd* handles so the child uses the
    # pseudo-console, not inherited pipe handles.
    STARTF_USESTDHANDLES = 0x00000100
    si.StartupInfo.dwFlags = STARTF_USESTDHANDLES
    attrs = AttrList(hpc)
    si.lpAttributeList = attrs.ptr

    cmdline = ctypes.create_unicode_buffer(" ".join(_quote_arg(a) for a in argv))
    pi = PROCESS_INFORMATION()
    # lpApplicationName = None (PATH search) is the form that attaches to the
    # pseudo console; a fully-qualified image path is less reliable here.
    ok = k32.CreateProcessW(None, cmdline, None, None, False,
                            EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT,
                            None, cwd, ctypes.byref(si), ctypes.byref(pi))
    if not ok:
        raise OSError(ctypes.get_last_error(), "CreateProcessW")

    # Drain the console output on a thread while the child runs.
    chunks = bytearray()
    import threading
    def drain():
        buf = ctypes.create_string_buffer(4096)
        read = wintypes.DWORD(0)
        while True:
            got = k32.ReadFile(out_r, buf, 4096, ctypes.byref(read), None)
            if not got or read.value == 0:
                break
            chunks.extend(buf.raw[:read.value])
    t = threading.Thread(target=drain, daemon=True)
    t.start()

    # Timed keystrokes: feed entries are (seconds_since_spawn, bytes). A separate
    # thread keeps the console drain and the wait independent, so a slow write
    # cannot stall output collection.
    if feed:
        def feeder():
            start = time.monotonic()
            for at, data in sorted(feed, key=lambda item: item[0]):
                delay = at - (time.monotonic() - start)
                if delay > 0:
                    time.sleep(delay)
                written = wintypes.DWORD(0)
                k32.WriteFile(in_w, data, len(data), ctypes.byref(written), None)
        threading.Thread(target=feeder, daemon=True).start()

    status = k32.WaitForSingleObject(pi.hProcess, int(timeout_s) * 1000)
    code = wintypes.DWORD(0)
    if status == WAIT_TIMEOUT:
        # best effort: let it keep going but report timeout. Callers that drive
        # an interactive TUI pass kill_on_timeout so the child does not outlive
        # the capture.
        if kill_on_timeout:
            k32.TerminateProcess(pi.hProcess, 124)
            k32.WaitForSingleObject(pi.hProcess, 5000)
        code.value = 124
    else:
        k32.GetExitCodeProcess(pi.hProcess, ctypes.byref(code))
    k32.CloseHandle(pi.hThread)
    k32.CloseHandle(pi.hProcess)
    k32.ClosePseudoConsole(hpc)
    k32.CloseHandle(in_w)
    t.join(timeout=5)
    k32.CloseHandle(out_r)

    with open(out_path, "wb") as fh:
        fh.write(bytes(chunks))
    with open(exit_path, "w") as fh:
        fh.write(str(code.value))
    return code.value


# STATUS_DLL_INIT_FAILED: on this host the FIRST CreateProcessW after a fresh
# interpreter start reliably returns this, and every CreateProcessW after it
# succeeds. So a retry loop MUST live inside one interpreter process — spawning
# a fresh `pty_run.py` per attempt makes every attempt a "first" and it never
# succeeds.
STATUS_DLL_INIT_FAILED = 0xC0000142


def run(argv, out_path, exit_path, timeout_s=120, cwd=None, cols=120, rows=30,
        feed=None, kill_on_timeout=False):
    code = _attempt(argv, out_path, exit_path, timeout_s, cwd, cols, rows, feed,
                    kill_on_timeout)
    for _ in range(8):
        if code != STATUS_DLL_INIT_FAILED:
            break
        code = _attempt(argv, out_path, exit_path, timeout_s, cwd, cols, rows,
                        feed, kill_on_timeout)
    return code


if __name__ == "__main__":
    out_path = sys.argv[1]
    exit_path = sys.argv[2]
    rest = sys.argv[3:]
    if rest and rest[0] == "--":
        rest = rest[1:]
    run(rest, out_path, exit_path)
