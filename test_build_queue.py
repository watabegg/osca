import os
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from build_policy import Limits
from build_queue import acquire, scan, transaction


class Queue(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.cfg = SimpleNamespace(state_dir=Path(tmp.name), build_limits=Limits(wait_seconds=1))

    def test_two_slots_nested_timeout(self):
        a = acquire(self.cfg, "go", "test")
        b = acquire(self.cfg, "npm", "test")
        self.assertIsNone(acquire(self.cfg, "cargo", "build", b.key))
        with self.assertRaises(TimeoutError):
            acquire(self.cfg, "cargo", "build", "stale")
        a.close()
        c = acquire(self.cfg, "cargo", "build", a.key)
        b.close()
        c.close()
        self.assertFalse(list(c.root.iterdir()))

    def test_guardian_lease_and_abandoned_job(self):
        a = acquire(self.cfg, "npm", "test")
        fd = os.dup(a.fd)
        a.close()
        with transaction(a.root):
            self.assertIn(a.key, scan(a.root))
            os.close(fd)
            self.assertFalse(scan(a.root))

    def test_no_symlinks(self):
        (self.cfg.state_dir / "build-jobs").symlink_to(self.cfg.state_dir)
        with self.assertRaises(OSError):
            acquire(self.cfg, "go", "build")
