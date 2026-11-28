"""Hermetic prompt editor: only touches the generated file passed by a test."""
import json
import pathlib
import sys


mode, audit, path = sys.argv[1:]
target = pathlib.Path(path)
original = target.read_text(encoding="utf-8")
pathlib.Path(audit).write_text(
    json.dumps({"path": path, "original": original}), encoding="utf-8"
)
if mode == "fail":
    target.write_text("discard this failed edit", encoding="utf-8")
    sys.exit(7)
if mode == "delete":
    target.unlink()
elif mode == "unchanged":
    pass
elif mode == "empty":
    target.write_text("", encoding="utf-8")
elif mode == "double-newline":
    target.write_bytes("edited\n\n".encode("utf-8"))
else:
    target.write_bytes(("edited: " + original + "\n").encode("utf-8"))
