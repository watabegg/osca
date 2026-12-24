"""Explicit real user-manager smoke test. No installed slice or cache is changed."""
import os
import secrets
import subprocess
import sys
import time
import unittest

import build_scope as scope


class Live(unittest.TestCase):
    def test_shared_slice(self):
        if os.getenv("SBC_LIVE") != "1":
            self.skipTest("set SBC_LIVE=1 to create a transient user slice")
        name = f"sbcprobe{secrets.token_hex(5)}.slice"
        scope.start_unit(name, "1", "CPUQuotaPerSecUSec", "t", "500000")
        self.addCleanup(subprocess.run, ["systemctl", "--user", "stop", name], check=True)
        path = scope.slice_path(name) / "cpu.stat"

        def stats():
            return {k: int(v) for k, v in (s.split() for s in path.read_text().splitlines())}

        workers = []
        try:
            for _ in range(2):
                worker = subprocess.Popen([sys.executable, "-c",
                    "import sys,time; sys.stdin.read(1); end=time.monotonic()+3\n"
                    "while time.monotonic()<end: pass"], stdin=subprocess.PIPE)
                workers.append(worker)
                self.assertIsNone(scope.attach(worker.pid, 50, name))
            before = stats()
            start = time.monotonic()
            for worker in workers:
                worker.stdin.write(b"x")
                worker.stdin.close()
            for worker in workers:
                self.assertEqual(worker.wait(timeout=6), 0)
            after = stats()
            rate = (after["usage_usec"] - before["usage_usec"]) / 1e6 / (time.monotonic() - start)
            print(f"shared CPU: {rate:.3f}")
            self.assertTrue(0.35 <= rate <= 0.65)
            self.assertGreater(after["nr_throttled"], before["nr_throttled"])
        finally:
            for worker in workers:
                worker.kill()
                worker.wait()
                worker.stdin.close()
