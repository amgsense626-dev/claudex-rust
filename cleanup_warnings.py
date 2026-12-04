#!/usr/bin/env python3
"""
Parse cargo check warnings and generate cleanup patches.
Focuses on dead_code warnings (unused functions, methods, items).
"""

import re
import sys
from pathlib import Path
from collections import defaultdict

def parse_warnings(log_file):
    """Parse warnings from cargo check output."""
    warnings = []
    current_warning = None

    with open(log_file, 'r', encoding='utf-8', errors='replace') as f:
        for line in f:
            # Strip ANSI codes
            line = re.sub(r'\x1b\[[0-9;]*m', '', line)

            # Match warning lines
            if line.startswith('warning:'):
                if current_warning:
                    warnings.append(current_warning)
                current_warning = {
                    'message': line.strip()[9:],  # Skip "warning: "
                    'file': None,
                    'line': None,
                    'kind': None
                }
            elif current_warning and line.strip().startswith('-->'):
                # Extract file and line: --> rust\file.rs:123:45
                match = re.search(r'--> (.+):(\d+):', line)
                if match:
                    current_warning['file'] = match.group(1).replace('\\', '/')
                    current_warning['line'] = int(match.group(2))

        if current_warning:
            warnings.append(current_warning)

    return warnings

def group_by_file(warnings):
    """Group warnings by file."""
    by_file = defaultdict(list)
    for w in warnings:
        if w['file']:
            by_file[w['file']].append(w)
    return dict(sorted(by_file.items(), key=lambda x: -len(x[1])))

def main():
    log_file = '/tmp/warnings_full.log'

    print("Parsing warnings...")
    warnings = parse_warnings(log_file)
    print(f"Found {len(warnings)} warnings")

    by_file = group_by_file(warnings)
    print(f"\nTop 20 files by warning count:")
    for i, (file, warns) in enumerate(list(by_file.items())[:20], 1):
        print(f"{i:2}. {len(warns):4} warnings - {file}")

    # Save detailed breakdown
    with open('warnings_by_file.txt', 'w') as f:
        for file, warns in by_file.items():
            f.write(f"\n{'='*80}\n")
            f.write(f"{file} ({len(warns)} warnings)\n")
            f.write(f"{'='*80}\n")
            for w in warns[:50]:  # First 50 per file
                f.write(f"  Line {w['line']:5}: {w['message']}\n")

    print("\nDetailed breakdown saved to warnings_by_file.txt")

if __name__ == '__main__':
    main()
