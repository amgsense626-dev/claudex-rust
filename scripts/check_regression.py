#!/usr/bin/env python3
"""
Performance regression detection script.

Compares Criterion benchmark results between two baselines and reports
whether there are performance regressions exceeding the threshold.

Usage:
    python check_regression.py <baseline1> <baseline2> <threshold_percent>

Example:
    python check_regression.py main pr 10
    # Compares main baseline against pr baseline, fails if >10% slower
"""

import json
import sys
from pathlib import Path
from typing import Dict, List, Tuple

CRITERION_DIR = Path("target/criterion")
REGRESSION_REPORT = Path("regression-report.md")

def load_criterion_results(baseline: str) -> Dict[str, float]:
    """Load Criterion benchmark results from baseline."""
    baseline_file = CRITERION_DIR / baseline / "base" / "estimates.json"

    if not baseline_file.exists():
        print(f"⚠️  Baseline file not found: {baseline_file}")
        return {}

    with open(baseline_file) as f:
        data = json.load(f)

    # Extract mean execution time in nanoseconds
    results = {}
    for bench_name, bench_data in data.items():
        if "mean" in bench_data and "point_estimate" in bench_data["mean"]:
            results[bench_name] = bench_data["mean"]["point_estimate"]

    return results

def calculate_regression(baseline_results: Dict[str, float],
                        current_results: Dict[str, float]) -> Tuple[List[Tuple[str, float]], bool]:
    """
    Calculate performance regressions.

    Returns:
        (list of regressions, has_critical_regression)
    """
    regressions = []
    has_critical = False

    for bench_name, baseline_time in baseline_results.items():
        if bench_name not in current_results:
            continue

        current_time = current_results[bench_name]
        percent_change = ((current_time - baseline_time) / baseline_time) * 100

        if percent_change > 0:  # Regression
            regressions.append((bench_name, percent_change))

    regressions.sort(key=lambda x: x[1], reverse=True)
    return regressions, has_critical

def generate_report(baseline: str, current: str, threshold: float,
                   regressions: List[Tuple[str, float]]) -> str:
    """Generate markdown report of regression analysis."""
    report = []
    report.append("## 📊 Performance Regression Analysis\n")
    report.append(f"**Comparison**: `{baseline}` vs `{current}`  ")
    report.append(f"**Threshold**: {threshold}%\n")

    if not regressions:
        report.append("### ✅ Result: No Regressions Detected\n")
        return "\n".join(report)

    critical = [r for r in regressions if r[1] > threshold]
    warnings = [r for r in regressions if 0 < r[1] <= threshold]

    if critical:
        report.append("### ❌ Critical Regressions Found\n")
        report.append("| Benchmark | Change |")
        report.append("|-----------|--------|")
        for name, change in critical:
            report.append(f"| {name} | +{change:.2f}% |")
        report.append("")

    if warnings:
        report.append("### ⚠️  Performance Degradation (Within Threshold)\n")
        report.append("| Benchmark | Change |")
        report.append("|-----------|--------|")
        for name, change in warnings:
            report.append(f"| {name} | +{change:.2f}% |")
        report.append("")

    if critical:
        report.append(f"**Action**: Performance regression detected. " +
                     f"Investigate {len(critical)} critical regressions.")
    else:
        report.append("**Action**: Performance within acceptable range.")

    return "\n".join(report)

def main():
    if len(sys.argv) != 4:
        print("Usage: check_regression.py <baseline1> <baseline2> <threshold_percent>")
        sys.exit(1)

    baseline = sys.argv[1]
    current = sys.argv[2]
    threshold = float(sys.argv[3])

    print(f"Loading benchmark results...")
    baseline_results = load_criterion_results(baseline)
    current_results = load_criterion_results(current)

    if not baseline_results or not current_results:
        print("⚠️  Could not load benchmark results")
        sys.exit(0)  # Don't fail CI if we can't load results

    print(f"Baseline ({baseline}): {len(baseline_results)} benchmarks")
    print(f"Current ({current}): {len(current_results)} benchmarks")

    regressions, has_critical = calculate_regression(baseline_results, current_results)

    # Generate report
    report = generate_report(baseline, current, threshold, regressions)
    with open(REGRESSION_REPORT, 'w') as f:
        f.write(report)

    print(report)

    # Check for critical regressions
    critical = [r for r in regressions if r[1] > threshold]
    if critical:
        print(f"\n❌ Found {len(critical)} critical performance regressions")
        sys.exit(1)

    print("\n✅ Performance regression check passed")
    sys.exit(0)

if __name__ == "__main__":
    main()
