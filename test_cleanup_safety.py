"""Destructive-operation regressions, restricted to disposable directories."""
import contextlib
import errno
import fcntl
import io
import json
import os
import signal
from pathlib import Path
import subprocess
import sys
import time
import unittest
from unittest import mock

import manager
from test_cache_manager import CacheFixture, OLD, age_tree, make_executable


class CleanupSafetyTests(CacheFixture):
    def tree(self, kind="tree", family="python"):
        root = self.root / "cache"
        root.mkdir()
        (root / "artifact").write_bytes(b"old" * 4096)
        age_tree(root, OLD)
        config = self.config([{"name": "cache", "relative": "cache", "family": family, "kind": kind}])
        return root, config

    def test_config_rejects_unknown_safety_options_and_protected_locations(self):
        self.config([])
        original = json.loads(self.config_path.read_text())
        cases = [dict(root="/"), dict(root=str(Path.home())),
                 dict(state_dir=str(self.root / "state")),
                 dict(bin_dir=str(self.root / "wrappers")),
                 dict(real_uv=str(self.root / "uv")),
                 dict(unrecognized=True),
                 dict(entries=[{"name": "rust", "relative": "rust", "kind": "tree",
                                "family": "rust", "stop_scache": True}])]
        for changes in cases:
            with self.subTest(changes=changes):
                self.config_path.write_text(json.dumps(original | changes))
                with self.assertRaises(manager.ConfigError):
                    manager.load_config(self.config_path)

    def test_marker_permission_failure_does_not_delete_old_tree(self):
        root, config = self.tree()
        original = Path.lstat

        def lstat(path, *args, **kwargs):
            if path == config.state_dir / "last-use" / "cache":
                raise PermissionError(errno.EACCES, "test inaccessible marker")
            return original(path, *args, **kwargs)

        with mock.patch.object(Path, "lstat", lstat):
            result, code = manager.clean(config, apply=True)
        self.assertEqual(code, 1)
        self.assertTrue(result["error"])
        self.assertTrue((root / "artifact").exists())
        self.assertFalse(result["actions"])

    def test_replaced_directory_between_validation_and_capture_is_preserved(self):
        root, config = self.tree()
        original = manager._delete_captured_unit
        old = self.root / "old-cache"

        def replace_then_delete(*args):
            root.rename(old)
            root.mkdir()
            (root / "new-data").write_text("keep")
            return original(*args)

        with mock.patch.object(manager, "_delete_captured_unit", replace_then_delete):
            result, code = manager.clean(config, apply=True)
        self.assertEqual(code, 0, result["error"])
        self.assertEqual(result["actions"][0]["status"], "skipped-changed")
        self.assertEqual((root / "new-data").read_text(), "keep")
        self.assertTrue((old / "artifact").exists())

    def test_public_path_replacement_after_capture_cannot_redirect_uv(self):
        root, config = self.tree("uv")
        outside = self.base / "outside"
        outside.mkdir()
        (outside / "sentinel").write_text("keep")
        make_executable(self.fake_uv,
            "#!/usr/bin/env python3\nimport pathlib, sys\n"
            "root = pathlib.Path(sys.argv[-1])\n"
            "for item in root.iterdir(): item.unlink()\n")
        original = manager._native_clean

        def replace_public(config, unit, **kwargs):
            root.symlink_to(outside, target_is_directory=True)
            return original(config, unit, **kwargs)

        with mock.patch.object(manager, "_native_clean", replace_public):
            result, code = manager.clean(config, apply=True)
        self.assertEqual(code, 0, result["error"])
        self.assertEqual((outside / "sentinel").read_text(), "keep")
        self.assertTrue(root.is_symlink())

    def test_failed_clean_restores_data_without_overwriting_new_public_cache(self):
        root, config = self.tree("uv")

        def failed_clean(*args, **kwargs):
            root.mkdir()
            (root / "new").write_text("new-data")
            raise RuntimeError("test native failure")

        with mock.patch.object(manager, "_native_clean", failed_clean):
            result, code = manager.clean(config, apply=True)
        self.assertEqual(code, 1)
        self.assertEqual((root / "new").read_text(), "new-data")
        recovery = list(self.root.glob(".build-cache-clean-*/item/artifact"))
        self.assertEqual(len(recovery), 1)
        self.assertIn("preserved captured data", str(result["error"]))

    def test_native_timeout_restores_tree(self):
        root, config = self.tree("uv")
        make_executable(self.fake_uv, "#!/usr/bin/env python3\nimport time\ntime.sleep(30)\n")
        with mock.patch.object(manager, "NATIVE_TIMEOUT", 0.15):
            result, code = manager.clean(config, apply=True)
        self.assertEqual(code, 1)
        self.assertTrue((root / "artifact").exists())
        self.assertTrue(result["error"])

    def test_cancelling_manager_stops_native_cleaner_before_unlock_and_restore(self):
        root, config = self.tree("uv")
        ready = self.base / "ready"
        wrote = self.base / "orphaned-write"
        make_executable(self.fake_uv,
            f"#!{sys.executable}\nimport pathlib, time\n"
            f"pathlib.Path({str(ready)!r}).touch()\n"
            "time.sleep(0.8)\n"
            f"pathlib.Path({str(wrote)!r}).touch()\n")
        child = subprocess.Popen([sys.executable, str(Path(manager.__file__)), "--config",
                                  str(config.path), "clean", "--apply", "--json"],
                                 stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        try:
            deadline = time.monotonic() + 5
            while not ready.exists() and time.monotonic() < deadline and child.poll() is None:
                time.sleep(0.01)
            self.assertTrue(ready.exists())
            child.send_signal(signal.SIGTERM)
            stdout, stderr = child.communicate(timeout=5)
            self.assertEqual(child.returncode, 143, (stdout, stderr))
            self.assertTrue((root / "artifact").exists())
            probe = manager._family_lock(config, "python", fcntl.LOCK_SH, nonblocking=True)
            self.assertIsNotNone(probe)
            os.close(probe)
            time.sleep(0.9)
            self.assertFalse(wrote.exists())
        finally:
            if child.poll() is None:
                child.kill()
            child.communicate()

    def test_replaced_go_file_is_not_unlinked(self):
        shard = self.root / "go" / "ab"
        shard.mkdir(parents=True)
        target = shard / ("a" * 64 + "-d")
        target.write_bytes(b"old" * 4096)
        os.utime(target, (OLD, OLD))
        config = self.config([{"name": "go", "relative": "go", "family": "test", "kind": "go"}])
        original = manager._delete_captured_unit

        def replace_then_delete(*args):
            target.rename(shard / "old-file")
            target.write_bytes(b"new-data")
            return original(*args)

        with mock.patch.object(manager, "_delete_captured_unit", replace_then_delete):
            result, code = manager.clean(config, apply=True)
        self.assertEqual(code, 0, result["error"])
        self.assertEqual(target.read_bytes(), b"new-data")
        self.assertEqual(result["actions"][0]["status"], "skipped-changed")

    def test_changed_go_executable_is_restored_after_capture(self):
        target = self.root / "go" / "ab" / ("ab" * 32 + "-d")
        target.mkdir(parents=True)
        program = target / "program"
        program.write_bytes(b"old")
        age_tree(target, OLD)
        config = self.config([dict(name="go", relative="go", family="go", kind="go")])
        capture = manager._delete_captured_unit

        def change_child(*args):
            program.write_bytes(b"new executable")
            return capture(*args)

        with mock.patch.object(manager, "_delete_captured_unit", change_child):
            result, code = manager.clean(config, apply=True)
        self.assertEqual(code, 0, result["error"])
        self.assertEqual(result["actions"][0]["status"], "skipped-changed")
        self.assertEqual(result["removed_bytes"], 0)
        self.assertEqual(program.read_bytes(), b"new executable")

    def test_clean_holds_only_current_family_lock(self):
        root, config = self.tree("uv")
        other = self.root / "node"
        other.mkdir()
        (other / "artifact").write_bytes(b"x" * 4096)
        age_tree(other, OLD)
        config.entries.append(manager.Entry("node", "node", ("node",), "node", "tree"))
        original = manager._native_clean
        make_executable(self.fake_uv, "#!/bin/sh\nexit 0\n")

        def check_lock(config, unit, **kwargs):
            if unit.entry.family == "python":
                other_fd = manager._family_lock(config, "node", fcntl.LOCK_SH, nonblocking=True)
                self.assertIsNotNone(other_fd)
                os.close(other_fd)
                own_fd = manager._family_lock(config, "python", fcntl.LOCK_SH, nonblocking=True)
                self.assertIsNone(own_fd)
            return original(config, unit, **kwargs)

        with mock.patch.object(manager, "_native_clean", check_lock):
            result, code = manager.clean(config, apply=True)
        self.assertEqual(code, 0, result["error"])

    def test_dry_run_shows_planned_bytes_and_apply_distinguishes_skipped(self):
        _root, config = self.tree()
        result, code = manager.clean(config, apply=False)
        self.assertEqual(code, 0)
        output = io.StringIO()
        with contextlib.redirect_stdout(output):
            manager._output(result, False)
        self.assertIn(f"{result['planned_bytes']:,} bytes planned", output.getvalue())
        self.assertNotIn("0 bytes removed", output.getvalue())
        result["mode"] = "apply"
        result["actions"][0].update(status="skipped-changed", bytes=0)
        output = io.StringIO()
        with contextlib.redirect_stdout(output):
            manager._output(result, False)
        self.assertIn("1 skipped-changed", output.getvalue())


if __name__ == "__main__":
    unittest.main()
