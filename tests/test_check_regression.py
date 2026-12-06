"""Exercise the CI comparison script against Criterion-shaped saved baselines."""
import importlib.util
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

SCRIPT = Path(__file__).resolve().parents[1] / "scripts/check_regression.py"
spec = importlib.util.spec_from_file_location("regression", SCRIPT)
regression = importlib.util.module_from_spec(spec)
spec.loader.exec_module(regression)


class RegressionTests(unittest.TestCase):
    def setUp(self):
        self.scratch = tempfile.TemporaryDirectory()
        self.addCleanup(self.scratch.cleanup)
        self.root = Path(self.scratch.name)

    def sample(self, benchmark, baseline, mean):
        path = self.root / benchmark / baseline / "estimates.json"
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(json.dumps({"mean": {"point_estimate": mean}}), encoding="utf-8")

    def run_check(self, threshold="10"):
        return subprocess.run([sys.executable, str(SCRIPT), "main", "pr", threshold,
            "--criterion-dir", str(self.root), "--report", str(self.root / "report.md")],
            capture_output=True, text=True)

    def test_reads_nested_benchmarks_and_fails_real_regressions(self):
        self.sample("api/parser/short", "main", 100)
        self.sample("api/parser/short", "pr", 130)
        result = self.run_check()
        self.assertEqual(result.returncode, 1, result.stderr)
        report = (self.root / "report.md").read_text(encoding="utf-8")
        self.assertIn("api/parser/short", report)
        self.assertIn("+30.00%", report)

    def test_improvement_and_small_changes_pass(self):
        for name, mean in [("improved", 80), ("small", 105), ("at_threshold", 110)]:
            self.sample(name, "main", 100)
            self.sample(name, "pr", mean)
        self.assertEqual(self.run_check().returncode, 0)

    def test_missing_baseline_does_not_pass(self):
        self.sample("one", "pr", 100)
        self.assertEqual(self.run_check().returncode, 2)

    def test_missing_current_benchmark_does_not_pass(self):
        self.sample("one", "main", 100)
        self.sample("two", "main", 100)
        self.sample("one", "pr", 100)
        self.assertEqual(self.run_check().returncode, 2)

    def test_invalid_numbers_and_thresholds_are_errors(self):
        self.sample("one", "main", 100)
        for mean in [0, -1, True, "100", float("nan"), float("inf")]:
            with self.subTest(mean=mean):
                self.sample("one", "pr", mean)
                self.assertEqual(self.run_check().returncode, 2)
        self.sample("one", "pr", 100)
        for threshold in ["nan", "inf", "-1"]:
            self.assertEqual(self.run_check(threshold).returncode, 2)

    def test_malformed_estimate_and_unsafe_baseline_are_errors(self):
        self.sample("one", "main", 100)
        self.sample("one", "pr", 100)
        (self.root / "one/pr/estimates.json").write_text("broken", encoding="utf-8")
        self.assertEqual(self.run_check().returncode, 2)
        with self.assertRaises(ValueError):
            regression.load_criterion_results("../main", self.root)


if __name__ == "__main__":
    unittest.main()
