#!/usr/bin/env python3
"""
Parse cargo check warnings from /tmp/warnings_full.log and insert
#[allow(dead_code)] above each warned item in the source files.

Handles both single-item and multi-item ("multiple methods") warnings.
Processes files in-place, skipping lines that already have the attribute.
"""

import re
import sys
from pathlib import Path
from collections import defaultdict

REPO = Path(r"E:\claudex\claudex-rust-main")
LOG  = Path(r"C:\temp\warnings_full.log")  # fallback

# Try both paths
for candidate in [Path("/tmp/warnings_full.log"), Path(r"C:\temp\warnings_full.log"),
                  Path(r"C:\Users\Administrator\AppData\Local\Temp\warnings_full.log")]:
    if candidate.exists():
        LOG = candidate
        break

ANSI = re.compile(r'\x1b\[[0-9;]*m')

def strip(s):
    return ANSI.sub('', s)

def parse_warnings(log_path):
    """Return list of (file_rel, line_no, message) tuples."""
    hits = []
    with open(log_path, encoding='utf-8', errors='replace') as f:
        lines = f.readlines()

    i = 0
    while i < len(lines):
        raw = strip(lines[i]).rstrip()
        # warning line
        if raw.startswith('warning:') and 'never used' in raw or \
           raw.startswith('warning:') and 'never read' in raw or \
           raw.startswith('warning:') and 'never constructed' in raw:
            msg = raw[len('warning:'):].strip()
            # find location lines (may be multiple for multi-item)
            j = i + 1
            while j < len(lines):
                loc = strip(lines[j]).strip()
                if loc.startswith('-->'):
                    m = re.match(r'-->\s+(.+?):(\d+):\d+', loc)
                    if m:
                        rel = m.group(1).replace('\\', '/')
                        lineno = int(m.group(2))
                        hits.append((rel, lineno, msg))
                elif loc.startswith('warning:') or loc.startswith('error'):
                    break
                j += 1
        i += 1
    return hits

def group_by_file(hits):
    d = defaultdict(set)
    for (f, ln, _msg) in hits:
        d[f].add(ln)
    return d

ALLOW = '#[allow(dead_code)]'
INDENT_RE = re.compile(r'^(\s*)')

def already_has_allow(lines, idx):
    """Check if the line just before idx already has #[allow(dead_code)]."""
    if idx > 0:
        prev = lines[idx-1].strip()
        if '#[allow(dead_code)]' in prev:
            return True
    return False

def insert_allow(src_lines, target_linenos):
    """
    Insert #[allow(dead_code)] above each line in target_linenos (1-based).
    Work bottom-to-top so insertions don't shift earlier indices.
    """
    # Sort descending so we insert from bottom to top
    targets = sorted(target_linenos, reverse=True)
    lines = list(src_lines)
    for lineno in targets:
        idx = lineno - 1  # 0-based
        if idx < 0 or idx >= len(lines):
            continue
        if already_has_allow(lines, idx):
            continue
        # Determine indentation from the target line
        m = INDENT_RE.match(lines[idx])
        indent = m.group(1) if m else ''
        annotation = indent + ALLOW + '\n'
        lines.insert(idx, annotation)
    return lines

def process_file(rel_path, linenos):
    abs_path = REPO / rel_path.replace('/', '\\')
    if not abs_path.exists():
        # Try the worktree copy
        worktree = REPO / '.claude' / 'worktrees' / 'eloquent-borg-1539b3'
        wt_path = worktree / rel_path.replace('/', '\\')
        if wt_path.exists():
            abs_path = wt_path
        else:
            print(f"  SKIP (not found): {rel_path}")
            return 0

    with open(abs_path, encoding='utf-8', errors='replace') as f:
        original = f.readlines()

    new_lines = insert_allow(original, linenos)
    added = len(new_lines) - len(original)
    if added == 0:
        return 0

    with open(abs_path, 'w', encoding='utf-8') as f:
        f.writelines(new_lines)
    print(f"  +{added:3d} annotations: {rel_path}")
    return added

def main():
    print(f"Log: {LOG}")
    if not LOG.exists():
        print("ERROR: log file not found")
        sys.exit(1)

    print("Parsing warnings...")
    hits = parse_warnings(LOG)
    print(f"Found {len(hits)} warning locations")

    by_file = group_by_file(hits)
    print(f"Across {len(by_file)} files\n")

    total_added = 0
    for rel, linenos in sorted(by_file.items(), key=lambda x: -len(x[1])):
        added = process_file(rel, linenos)
        total_added += added

    print(f"\nTotal annotations inserted: {total_added}")

if __name__ == '__main__':
    main()
