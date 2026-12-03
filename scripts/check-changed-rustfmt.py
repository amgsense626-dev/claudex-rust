#!/usr/bin/env python3
"""Check formatting only for Rust files changed by the current CI change."""

from __future__ import annotations

import argparse
import subprocess
import sys
from pathlib import Path


def run(command: list[str], *, check: bool = True) -> subprocess.CompletedProcess:
    return subprocess.run(command, text=True, capture_output=True, check=check)


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("base", nargs="?")
    parser.add_argument("--head", default="HEAD")
    args = parser.parse_args()

    root = Path(__file__).resolve().parent.parent
    base = args.base
    if not base or set(base) == {"0"}:
        try:
            base = run(["git", "-C", str(root), "rev-parse", f"{args.head}^"]).stdout.strip()
        except subprocess.CalledProcessError:
            print("No comparison commit is available; skipping changed-file rustfmt check.")
            return 0

    try:
        diff = run(
            [
                "git",
                "-C",
                str(root),
                "diff",
                "--name-only",
                "--diff-filter=ACMR",
                base,
                args.head,
            ]
        )
    except subprocess.CalledProcessError as error:
        print(error.stderr, file=sys.stderr)
        return 1

    files = [
        str(root / line)
        for line in diff.stdout.splitlines()
        if line.endswith(".rs") and (root / line).is_file()
    ]
    if not files:
        print("No changed Rust files; rustfmt check skipped.")
        return 0

    result = subprocess.run(
        ["rustfmt", "--edition", "2024", "--check", *files],
        cwd=root,
        text=True,
        capture_output=True,
    )
    if result.returncode != 0:
        sys.stdout.write(result.stdout)
        sys.stderr.write(result.stderr)
        print(
            "Changed Rust files are not rustfmt-clean. Run rustfmt on those files only.",
            file=sys.stderr,
        )
        return result.returncode
    print(f"Changed Rust files are rustfmt-clean ({len(files)} file(s)).")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
