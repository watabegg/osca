"""Exercise the real launcher, guardian and queue with tiny fake tools."""
import json
import os
import signal
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path

from build_queue import scan, transaction

HERE = Path(__file__).resolve().parent


class Integration(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.config = self.root / "config.json"
        self.data = json.loads((HERE / "config.example.json").read_text())
        self.data.update(root=str(self.root / "cache"), state_dir=str(self.root / "state"),
                         bin_dir=str(self.root / "wrappers"))
        self.data["environment"] = {}
        self.mode("enforce")
        for name in ("npm", "go", "cargo"):
            tool = self.root / name
            tool.write_text("""#!/bin/sh
set -eu
if test "$1" = build; then
    "$PYTHON" -c "$ENTRY" cargo test
fi
echo "$1" >> "$TRACE"
while test -e "$HOLD"; do sleep 0.05; done
""")
            tool.chmod(0o700)

    def mode(self, mode):
        self.data["build_limits"]["mode"] = mode
        self.config.write_text(json.dumps(self.data))

    def start(self, tool, cmd, hold=True):
        marker = self.root / (tool + ".hold")
        if hold:
            marker.touch()
        entry = ("import launcher,sys,os; "
                 "sys.exit(launcher.launch(sys.argv[1],sys.argv[2:],config_path=os.environ['CONFIG']))")
        env = dict(os.environ, PATH=f"{self.root}:/usr/bin:/bin", CONFIG=str(self.config),
                   PYTHON=sys.executable, ENTRY=entry, HOLD=str(marker), TRACE=str(self.root / "trace"))
        for key in ("SBC_BUILD_TICKET", "BUILD_CACHE_BYPASS", "BUILD_CACHE_LIMITS", "BUILD_CACHE_LAUNCH_DEPTH"):
            env.pop(key, None)
        if not os.getenv("SBC_TEST_INSTALLED"):
            entry = "import build_scope; build_scope.attach=lambda *a: None; " + entry
            env["ENTRY"] = entry
        p = subprocess.Popen([sys.executable, "-B", "-c", entry, tool, cmd], cwd=HERE, env=env,
                             stderr=subprocess.PIPE, text=True, start_new_session=True)

        def cleanup():
            marker.unlink(missing_ok=True)
            if p.poll() is None:
                p.terminate()
                p.wait(timeout=5)
            p.stderr.close()
        self.addCleanup(cleanup)
        return p

    def wait_for(self, running, waiting, started):
        directory = self.root / "state/build-jobs"
        for _ in range(160):
            with transaction(directory):
                jobs = list(scan(directory).values())
            trace = self.root / "trace"
            counts = (sum(j["state"] == "running" for j in jobs), len(jobs),
                      len(trace.read_text().splitlines()) if trace.exists() else 0)
            if counts == (running, running + waiting, started):
                return jobs
            time.sleep(.05)
        self.fail(str((counts, jobs)))

    def test_mixed(self):
        first = self.start("npm", "build")
        second = self.start("go", "test")
        jobs = self.wait_for(2, 0, 2)
        self.assertTrue(all(j["scope"] == "ok" for j in jobs))
        third = self.start("cargo", "test")
        self.wait_for(2, 1, 2)
        cancelled = self.start("go", "test")
        self.wait_for(2, 2, 2)
        cancelled.send_signal(signal.SIGINT)
        self.assertEqual(cancelled.wait(timeout=4), 130)
        self.wait_for(2, 1, 2)
        (self.root / "go.hold").unlink()
        self.assertEqual(second.wait(timeout=5), 0)
        self.wait_for(2, 0, 3)
        self.mode("off")
        (self.root / "npm.hold").unlink()
        (self.root / "cargo.hold").unlink()
        self.assertEqual(first.wait(timeout=5), 0)
        self.assertEqual(third.wait(timeout=5), 0)
        self.wait_for(0, 0, 4)
        self.assertEqual(self.start("go", "test", False).wait(timeout=4), 0)
        self.wait_for(0, 0, 5)

    def test_killed_launcher_keeps_slot_until_worker_exits(self):
        launcher = self.start("go", "test")
        self.wait_for(1, 0, 1)
        launcher.kill()
        launcher.wait(timeout=5)
        self.wait_for(1, 0, 1)
        (self.root / "go.hold").unlink()
        self.wait_for(0, 0, 1)

    def test_observe(self):
        self.mode("observe")
        for name in ("go", "npm", "cargo"):
            p = self.start(name, "test", False)
            self.assertEqual(p.wait(timeout=5), 0)
            self.assertIn(f"observed {name} test", p.stderr.read())
        self.wait_for(0, 0, 3)
