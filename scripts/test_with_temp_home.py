"""Run trusted Windows Cargo tests with disposable user and application directories."""

import ctypes
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile


BUILD_ENV = (
    "PATH", "PATHEXT", "SystemRoot", "WINDIR", "SystemDrive", "ComSpec",
    "ProgramFiles", "ProgramFiles(x86)", "ProgramW6432", "PROCESSOR_ARCHITECTURE",
    "INCLUDE", "LIB", "LIBPATH", "VSINSTALLDIR", "VCINSTALLDIR", "VCToolsInstallDir",
    "WindowsSdkDir", "WindowsSDKVersion", "UniversalCRTSdkDir", "UCRTVersion",
    "VSCMD_ARG_HOST_ARCH", "VSCMD_ARG_TGT_ARCH", "RUSTUP_TOOLCHAIN", "CARGO_TARGET_DIR",
)
SEM_FAILCRITICALERRORS = 0x0001
SEM_NOGPFAULTERRORBOX = 0x0002


def run_tests(args):
    # Cargo and its test processes inherit this mode even if a DLL fails to
    # initialize before their own error handling starts.
    kernel = ctypes.windll.kernel32
    kernel.SetErrorMode(kernel.GetErrorMode() | SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX)
    parent = os.environ
    env = {key: parent[key] for key in BUILD_ENV if key in parent}
    cargo = shutil.which("cargo.exe", path=env.get("PATH", ""))
    if not cargo:
        raise OSError("cargo.exe not found on PATH")
    profile = Path(parent["USERPROFILE"])
    cache = Path(parent.get("CARGO_HOME") or profile / ".cargo").absolute()
    env["RUSTUP_HOME"] = str(Path(parent.get("RUSTUP_HOME") or profile / ".rustup").absolute())
    env.update(
        CARGO_NET_OFFLINE="true", CARGO_CACHE_AUTO_CLEAN_FREQUENCY="never", RUSTUP_AUTO_INSTALL="0",
        GIT_CONFIG_NOSYSTEM="1", GIT_TERMINAL_PROMPT="0", GCM_INTERACTIVE="never",
        HTTP_PROXY="http://127.0.0.1:1", HTTPS_PROXY="http://127.0.0.1:1",
        ALL_PROXY="http://127.0.0.1:1", NO_PROXY="localhost,127.0.0.1,::1",
    )
    with tempfile.TemporaryDirectory(prefix="claudex-test-") as run:
        root = Path(run)
        for key in (
            "HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "XDG_CONFIG_HOME", "XDG_DATA_HOME",
            "XDG_CACHE_HOME", "CLAUDEX_CONFIG_DIR", "CLAUDE_CONFIG_DIR", "CLAUDEX_TEST_ROOT",
            "TEMP", "TMP", "CARGO_HOME",
        ):
            dest = root / key.lower()
            dest.mkdir()
            env[key] = str(dest)
        env["TMPDIR"] = env["TEMP"]
        env["HOMEDRIVE"], env["HOMEPATH"] = os.path.splitdrive(env["USERPROFILE"])
        env["GIT_CONFIG_GLOBAL"] = str(Path(env["HOME"]) / ".gitconfig")

        # A junction works without Developer Mode. Link dependency caches only, never the
        # Cargo home itself (which can contain credentials, config and credential helpers).
        cmd = str(Path(env["SystemRoot"]) / "System32" / "cmd.exe")
        for name in ("registry", "git"):
            source = cache / name
            if source.is_dir():
                link_env = dict(env, CACHE_DIR=str(source), LINK_DIR=str(Path(env["CARGO_HOME"]) / name))
                subprocess.run(
                    f'"{cmd}" /D /V:OFF /C mklink /J "%LINK_DIR%" "%CACHE_DIR%"',
                    executable=cmd, env=link_env, stdout=subprocess.DEVNULL, check=True,
                )
        return subprocess.run([cargo, "test", "--locked", "--offline", *args], env=env).returncode


def main(args):
    if args in (["-h"], ["--help"]):
        print("Usage: py -3 -I scripts\\test_with_temp_home.py [cargo test arguments] [-- harness arguments]")
        print("Runs cargo test --locked --offline from the current directory in a disposable Windows home.")
        return 0
    if os.name != "nt":
        print("test_with_temp_home: Windows only", file=sys.stderr)
        return 2
    try:
        return run_tests(args)
    except (OSError, KeyError, subprocess.CalledProcessError) as error:
        print(f"test_with_temp_home: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
