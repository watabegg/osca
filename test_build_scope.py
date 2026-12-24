import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import build_scope as scope
from build_policy import Limits
from install import slice_unit
from process_runner import run


class Scope(unittest.TestCase):
    def test_existing_scope(self):
        with patch.object(scope, "group", return_value=Path("/sbcbuild.slice/job")), \
                patch.object(scope, "cpu_max", return_value="800000 100000"), \
                patch.object(scope, "start_unit") as start:
            self.assertIsNone(scope.attach(1, 800))
            self.assertEqual(scope.attach(1, 400), "quota-mismatch")
            start.assert_not_called()

    def test_denied_runs_once(self):
        calls = []
        with patch.object(scope, "start_unit", side_effect=PermissionError()), \
                patch.object(scope, "group", return_value=Path("/outside")):
            result = run(["/bin/echo", "once"], capture_output=True,
                         before_exec=lambda pid: calls.append(scope.attach(pid, 800)))
        self.assertEqual(calls, ["scope-unavailable"])
        self.assertEqual(result.stdout, b"once\n")

    def test_slice_conflict(self):
        with tempfile.TemporaryDirectory() as tmp:
            path, text, _ = slice_unit(Path(tmp), Limits())
            self.assertIn("CPUQuota=800%", text)
            path.parent.mkdir(parents=True)
            path.write_text("[Slice]")
            with self.assertRaises(ValueError):
                slice_unit(Path(tmp), Limits())
