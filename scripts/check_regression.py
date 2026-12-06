#!/usr/bin/env python3
"""Compare named Criterion baselines; missing or invalid samples fail the check."""

import argparse
import json
import math
from pathlib import Path
import sys

CRITERION_DIR = Path("target/criterion")
REGRESSION_REPORT = Path("regression-report.md")


def load_criterion_results(baseline: str, root: Path = None) -> dict[str, float]:
    root = Path(root) if root is not None else CRITERION_DIR
    if not baseline or Path(baseline).name != baseline or baseline in (".", ".."):
        raise ValueError("baseline must be a directory name")
    results = {}
    for estimates in sorted(root.rglob("estimates.json")):
        if estimates.parent.name != baseline:
            continue
        benchmark = estimates.parent.parent.relative_to(root).as_posix()
        if benchmark == ".":
            continue
        try:
            data = json.loads(estimates.read_text(encoding="utf-8"))
            mean = data["mean"]["point_estimate"]
        except (OSError, ValueError, KeyError, TypeError) as error:
            raise ValueError(f"invalid Criterion estimate {estimates}: {error}") from error
        if type(mean) not in (int, float) or not math.isfinite(mean) or mean <= 0:
            raise ValueError(f"invalid mean for {benchmark}: {mean!r}")
        results[benchmark] = float(mean)
    if not results:
        raise ValueError(f"no Criterion samples for baseline {baseline!r} under {root}")
    return results


def calculate_regression(baseline_results: dict[str, float], current_results: dict[str, float]):
    missing = sorted(baseline_results.keys() - current_results.keys())
    if missing:
        raise ValueError("current baseline is missing benchmarks: " + ", ".join(missing))
    changes = [(name, (current_results[name] - previous) / previous * 100)
               for name, previous in baseline_results.items()]
    return sorted(changes, key=lambda item: item[1], reverse=True)


def generate_report(baseline: str, current: str, threshold: float, changes) -> str:
    critical = [(name, percent) for name, percent in changes if percent > threshold]
    lines = ["## Performance regression analysis", "",
             f"Comparison: `{baseline}` -> `{current}`; threshold: {threshold:g}%", "",
             "FAILED: regression exceeded threshold." if critical else "PASSED: all compared samples are within threshold.",
             "", "| Benchmark | Change |", "| --- | ---: |"]
    lines.extend(f"| {name} | {percent:+.2f}% |" for name, percent in changes)
    return "\n".join(lines) + "\n"


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("baseline")
    parser.add_argument("current")
    parser.add_argument("threshold_percent", type=float)
    parser.add_argument("--criterion-dir", type=Path, default=CRITERION_DIR)
    parser.add_argument("--report", type=Path, default=REGRESSION_REPORT)
    args = parser.parse_args(argv)
    try:
        if not math.isfinite(args.threshold_percent) or args.threshold_percent < 0:
            raise ValueError("threshold must be a finite, nonnegative percentage")
        previous = load_criterion_results(args.baseline, args.criterion_dir)
        current = load_criterion_results(args.current, args.criterion_dir)
        changes = calculate_regression(previous, current)
        report = generate_report(args.baseline, args.current, args.threshold_percent, changes)
        args.report.parent.mkdir(parents=True, exist_ok=True)
        args.report.write_text(report, encoding="utf-8")
        print(report)
        return int(any(percent > args.threshold_percent for _, percent in changes))
    except (OSError, ValueError) as error:
        print(f"Performance comparison failed: {error}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
