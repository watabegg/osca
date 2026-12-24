from contextlib import redirect_stdout
import io
import json
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch
from build_queue import acquire
import manager


class Jobs(unittest.TestCase):
    def test_private_snapshot(self):
        with tempfile.TemporaryDirectory() as tmp:
            cfg = manager.load_config("config.example.json")
            cfg.state_dir = Path(tmp)
            ticket = acquire(cfg, "go", "test")
            try:
                ticket.update(scope="scope-unavailable")
                buf = io.StringIO()
                with patch.object(manager, "load_config", return_value=cfg), redirect_stdout(buf):
                    self.assertEqual(manager.main(["jobs", "--json"]), 0)
                self.assertNotIn(ticket.key, buf.getvalue())
                data = json.loads(buf.getvalue())
                self.assertEqual(data["running"][0]["tool"], "go")
                self.assertIn("scope-unavailable", data["degraded"])
            finally:
                ticket.close()
