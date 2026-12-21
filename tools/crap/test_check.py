import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest


class CrapGateTest(unittest.TestCase):
    def run_gate(self, entries, limit=3, base_limit=None):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            report = root / "report.json"
            report.write_text(json.dumps({"entries": entries}), encoding="utf-8")
            baseline = root / "baseline.json"
            baseline.write_text(json.dumps({"threshold": 8, "max_warnings": {"rust": limit}}),
                                encoding="utf-8")
            command = [sys.executable, str(Path(__file__).with_name("check.py")), str(report),
                       "--baseline", str(baseline)]
            if base_limit is not None:
                base = root / "base.json"
                base.write_text(json.dumps({"threshold": 8, "max_warnings": {"rust": base_limit}}),
                                encoding="utf-8")
                command.extend(["--base-baseline", str(base)])
            return subprocess.run(command, capture_output=True, text=True, check=False)

    def test_exact_threshold_and_budget_pass(self):
        self.assertEqual(self.run_gate([entry(8)] + [entry(9)] * 3).returncode, 0)

    def test_excess_warnings_fail(self):
        result = self.run_gate([entry(9)] * 4)
        self.assertEqual(result.returncode, 1)
        self.assertIn("CRAP warnings: 4", result.stdout)

    def test_budget_increase_fails(self):
        result = self.run_gate([entry(0)], limit=4, base_limit=3)
        self.assertEqual(result.returncode, 1)
        self.assertIn("cannot increase", result.stderr)

    def test_empty_or_invalid_report_fails(self):
        for entries in ([], [entry(None)], [entry(float("nan"))]):
            with self.subTest(entries=entries):
                self.assertEqual(self.run_gate(entries).returncode, 1)


def entry(score):
    return {"file": "src/lib.rs", "line": 1, "function": "route", "crap": score}


if __name__ == "__main__":
    unittest.main()
