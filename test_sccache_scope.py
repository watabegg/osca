import unittest
from unittest.mock import patch, Mock
from types import SimpleNamespace
from pathlib import Path
from build_scope import server_state
from manager import stop_sccache


class Server(unittest.TestCase):
    def test_listener(self):
        with patch.object(Path, "read_text", return_value="header\n0 0100007F:1082 0 0A 0 0 0 0 0 42"), \
                patch.object(Path, "glob", return_value=[Path("/proc/self")]), \
                patch.object(Path, "read_bytes", return_value=b"sccache\n"), \
                patch.object(Path, "iterdir", return_value=[Path("/fd")]), \
                patch("os.readlink", return_value="socket:[42]"), \
                patch("build_scope.group", return_value=Path("/session.scope")) as group:
            self.assertEqual(server_state({}), "outside")
            group.return_value = Path("/sbcbuild.slice/a.scope")
            self.assertEqual(server_state({}), "inside")
            self.assertEqual(server_state({"SCCACHE_SERVER_PORT": "9999"}), "idle")
            self.assertEqual(server_state({"SCCACHE_SERVER_UDS": "/tmp/a"}), "unknown")

    def test_cleanup_preserves_lock(self):
        result = Mock(returncode=1, stdout="", stderr="not running")
        with patch("process_runner.run", return_value=result) as run:
            stop_sccache(SimpleNamespace(real_sccache="sccache"), {}, (42,))
            self.assertEqual(run.call_args.kwargs["pass_fds"], (42,))
            result.stderr = "failed"
            with self.assertRaises(RuntimeError):
                stop_sccache(SimpleNamespace(real_sccache="sccache"), {}, (42,))
