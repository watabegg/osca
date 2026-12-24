#!/usr/bin/env python3
"""Focused safety and launcher tests; all cache data lives in TemporaryDirectory."""

from __future__ import annotations

import fcntl
import json
import os
import signal
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from unittest import mock
from pathlib import Path


HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import manager  # noqa: E402
import launcher  # noqa: E402


OLD = time.time() - 10 * 86400


def make_executable(path: Path, source: str) -> Path:
    path.write_text(source, encoding="utf-8")
    path.chmod(0o755)
    return path


def age_tree(path: Path, when: float) -> None:
    if path.is_dir() and not path.is_symlink():
        for child in path.iterdir():
            age_tree(child, when)
        os.utime(path, (when, when), follow_symlinks=False)
    else:
        os.utime(path, (when, when), follow_symlinks=False)


class CacheFixture(unittest.TestCase):
    def setUp(self) -> None:
        # Host builds cannot use these disposable caches. Keep their process
        # names from nondeterministically suppressing fixture cleanup.
        busy_probe = mock.patch.object(manager, "_busy_processes", return_value=[])
        busy_probe.start()
        self.addCleanup(busy_probe.stop)
        self.temp = tempfile.TemporaryDirectory(prefix="build-cache-test-")
        self.base = Path(self.temp.name)
        self.root = self.base / "cache-root"
        self.state = self.base / "state"
        self.bin_dir = self.base / "wrappers"
        self.root.mkdir()
        self.bin_dir.mkdir()
        self.state.mkdir()
        self.fake_sccache = make_executable(self.base / "sccache", "#!/bin/sh\nexit 0\n")
        self.fake_uv = make_executable(self.base / "uv", "#!/bin/sh\nexit 0\n")
        self.config_path = self.base / "config.json"

    def tearDown(self) -> None:
        self.temp.cleanup()

    def config(self, entries: list[dict[str, object]], *, max_bytes: int = 0,
               retention_days: int = 7, min_age_hours: int = 24,
               environment: dict[str, str] | None = None) -> manager.Config:
        value = {
            "root": str(self.root),
            "state_dir": str(self.state),
            "bin_dir": str(self.bin_dir),
            "retention_days": retention_days,
            "max_bytes": max_bytes,
            "min_age_hours": min_age_hours,
            "environment": environment or {},
            "tools": {"go": "go", "cargo": "rust", "npm": "node"},
            "entries": entries,
            "real_sccache": str(self.fake_sccache),
            "real_uv": str(self.fake_uv),
        }
        self.config_path.write_text(json.dumps(value), encoding="utf-8")
        return manager.load_config(self.config_path)


class ManagerTests(CacheFixture):
    def test_scheduled_wait_probes_without_blocking_and_times_out(self):
        config = self.config([dict(name="go", relative="build", family="go", kind="go")])
        shared = manager._family_lock(config, "go", fcntl.LOCK_SH, nonblocking=False)
        try:
            with mock.patch.object(time, "monotonic", side_effect=[0, 0, 0, 10]), \
                 mock.patch.object(time, "sleep") as sleep:
                manager._wait_for_go(config, 10)
                sleep.assert_called_once_with(10)
        finally:
            os.close(shared)
        with mock.patch.object(time, "sleep") as sleep:
            manager._wait_for_go(config, 10)
            sleep.assert_not_called()
        os.close(manager._family_lock(config, "go", fcntl.LOCK_SH, nonblocking=True))

    def test_go_executable_directories_count_and_use_newest_child(self):
        shard = self.root / "build" / "ab"
        old, fresh, unknown = (shard / ("ab" + c * 62 + suffix)
                               for c, suffix in (("a", "-d"), ("b", "-d"), ("c", "-a")))
        for directory in (old, fresh, unknown):
            directory.mkdir(parents=True)
            (directory / "program").write_bytes(b"x" * 8192)
            age_tree(directory, OLD)
        os.utime(fresh / "program")
        config = self.config([dict(name="go", relative="build", family="go", kind="go")])
        before, code = manager.status(config)
        self.assertEqual(code, 0)
        self.assertGreaterEqual(before["total_bytes"], 16384)
        result, code = manager.clean(config, apply=True)
        self.assertEqual(code, 0, result["error"])
        self.assertFalse(old.exists())
        self.assertTrue((fresh / "program").exists())
        self.assertTrue((unknown / "program").exists())
        self.assertEqual(result["removed_bytes"], before["total_bytes"] - result["remaining_bytes"])

    def test_low_space_relaxes_only_go_build_cap_and_respects_lock(self):
        build = self.root / "build"
        entries = [dict(name=name, relative=name, family="go", kind="go")
                   for name in ("build", "lint")]
        config = self.config(entries, environment={"GOCACHE": str(build)})
        old = build / "ab" / ("ab" * 32 + "-d")
        fresh = build / "ab" / ("ab" * 32 + "-a")
        lint = self.root / "lint" / "ab" / old.name
        for path, hours in ((old, 8), (fresh, 5), (lint, 10)):
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(b"x" * 8192)
            age_tree(path, time.time() - hours * 3600)
        self.assertFalse(manager.clean(config, apply=False)[0]["actions"])
        config.low_space_threshold_bytes = 40 * 2**30
        with mock.patch.object(os, "fstatvfs", return_value=mock.Mock(f_bavail=40, f_frsize=2**30)) as fs:
            self.assertFalse(manager.clean(config, apply=False)[0]["actions"])
            fs.return_value.f_bavail = 39
            config.max_bytes = 2**30
            self.assertFalse(manager.clean(config, apply=False)[0]["actions"])
            config.max_bytes = 0
            shared = manager._family_lock(config, "go", fcntl.LOCK_SH, nonblocking=False)
            try:
                self.assertFalse(manager.clean(config, apply=True)[0]["actions"])
            finally:
                os.close(shared)
            plan, _ = manager.clean(config, apply=False)
            self.assertEqual([a["reason"] for a in plan["actions"]], ["pressure"])
            result, code = manager.clean(config, apply=True)
        self.assertEqual(code, 0, result["error"])
        self.assertEqual(result["removed_bytes"], plan["planned_bytes"])
        self.assertFalse(old.exists())
        self.assertTrue(fresh.exists() and lint.exists())

    def test_dry_run_preserves_files_and_plans_expired_cap_and_recent_units(self) -> None:
        entry = {"name": "cargo-build", "relative": "rust-build", "family": "rust",
                 "kind": "children", "depth": 2}
        base = self.root / "rust-build"
        old = base / "01" / "expired"
        middle = base / "02" / "cap"
        fresh = base / "03" / "fresh"
        for directory in (old, middle, fresh):
            directory.mkdir(parents=True)
            (directory / "artifact").write_bytes(b"x" * 16384)
        age_tree(old, OLD)
        age_tree(middle, time.time() - 2 * 86400)
        age_tree(fresh, time.time() - 2 * 3600)

        config = self.config([entry], max_bytes=0, retention_days=7)
        result, code = manager.clean(config, apply=False)

        self.assertEqual(code, 0)
        self.assertEqual([a["reason"] for a in result["actions"]], ["expired", "cap"])
        self.assertEqual([Path(a["path"]).name for a in result["actions"]], ["expired", "cap"])
        self.assertTrue((old / "artifact").exists())
        self.assertTrue((middle / "artifact").exists())
        self.assertTrue((fresh / "artifact").exists())
        self.assertGreater(result["remaining_bytes"], 0)  # The newest 24 hours stay protected.

    def test_go_only_removes_digest_cache_files(self) -> None:
        go_cache = self.root / "go-build"
        shard = go_cache / "ab"
        shard.mkdir(parents=True)
        known = shard / ("a" * 64 + "-a")
        known.write_bytes(b"g" * 8192)
        fuzz = shard / ("b" * 64 + "-d-fuzzcache")
        fuzz.write_bytes(b"fuzz")
        unknown = shard / "compiler-input"
        unknown.write_bytes(b"keep")
        os.utime(known, (OLD, OLD))

        config = self.config([{"name": "go-build", "relative": "go-build",
                               "family": "go", "kind": "go"}])
        result, code = manager.clean(config, apply=True)

        self.assertEqual(code, 0, result["error"])
        self.assertFalse(known.exists())
        self.assertTrue(fuzz.exists())
        self.assertTrue(unknown.exists())

    def test_environment_file_excludes_its_whole_unit(self) -> None:
        unit = self.root / "build" / "workspace"
        unit.mkdir(parents=True)
        # Exercise the exclusion without creating or reading an environment file.
        secret = unit / "protected-fixture"
        secret.write_text("must remain", encoding="utf-8")
        artifact = unit / "object.o"
        artifact.write_bytes(b"object" * 2000)
        age_tree(unit, OLD)
        config = self.config([{"name": "build", "relative": "build",
                               "family": "rust", "kind": "children"}])

        original = manager._is_env_name
        with mock.patch.object(manager, "_is_env_name", side_effect=lambda n: n == secret.name or original(n)):
            result, code = manager.clean(config, apply=True)

        self.assertEqual(code, 0, result["error"])
        self.assertEqual(result["actions"], [])
        self.assertTrue(secret.exists())
        self.assertTrue(artifact.exists())

    def test_child_symlink_is_unlinked_without_touching_outside_target(self) -> None:
        outside = self.base / "outside"
        outside.mkdir()
        sentinel = outside / "keep"
        sentinel.write_text("outside", encoding="utf-8")
        tree = self.root / "sccache"
        tree.mkdir()
        (tree / "cache-link").symlink_to(outside, target_is_directory=True)
        (tree / "old-item").write_bytes(b"cache" * 1000)
        age_tree(tree, OLD)
        config = self.config([{"name": "sccache", "relative": "sccache",
                               "family": "rust", "kind": "tree", "stop_sccache": True}])

        result, code = manager.clean(config, apply=True)

        self.assertEqual(code, 0, result["error"])
        self.assertFalse((tree / "cache-link").exists())
        self.assertEqual(sentinel.read_text(encoding="utf-8"), "outside")
        self.assertTrue(tree.is_dir())  # Whole-tree entries keep their configured root.

    def test_root_symlink_is_rejected_for_cleanup(self) -> None:
        actual = self.root
        linked = self.base / "root-link"
        linked.symlink_to(actual, target_is_directory=True)
        self.root = linked
        cache = actual / "tree"
        cache.mkdir()
        sentinel = cache / "keep"
        sentinel.write_bytes(b"keep")
        age_tree(cache, OLD)
        config = self.config([{"name": "tree", "relative": "tree",
                               "family": "rust", "kind": "tree"}])

        result, code = manager.clean(config, apply=True)

        self.assertEqual(code, 1)
        self.assertTrue(sentinel.exists())
        self.assertTrue(result["error"])

    def test_locked_family_is_skipped_without_planning_its_bytes(self) -> None:
        unit = self.root / "build" / "old"
        unit.mkdir(parents=True)
        item = unit / "x.o"
        item.write_bytes(b"old" * 2048)
        age_tree(unit, OLD)
        config = self.config([{"name": "build", "relative": "build",
                               "family": "rust", "kind": "children"}])
        shared = manager._family_lock(config, "rust", fcntl.LOCK_SH, nonblocking=False)
        try:
            result, code = manager.clean(config, apply=True)
        finally:
            assert shared is not None
            fcntl.flock(shared, fcntl.LOCK_UN)
            os.close(shared)

        self.assertEqual(code, 0)
        self.assertEqual(result["skipped_families"], ["rust"])
        self.assertEqual(result["planned_bytes"], 0)
        self.assertEqual(result["actions"], [])
        self.assertTrue(item.exists())

    def test_uv_entry_uses_native_cache_clean(self) -> None:
        uv = self.root / "uv-cache"
        uv.mkdir()
        (uv / "artifact").write_bytes(b"wheel" * 2048)
        age_tree(uv, OLD)
        log = self.base / "uv-args.json"
        self.fake_uv = make_executable(
            self.base / "uv",
            "#!/usr/bin/env python3\n"
            "import json, pathlib, sys\n"
            f"pathlib.Path({str(log)!r}).write_text(json.dumps(sys.argv[1:]))\n"
            "root = pathlib.Path(sys.argv[-1])\n"
            "for item in root.iterdir():\n"
            "    item.unlink() if item.is_file() or item.is_symlink() else __import__('shutil').rmtree(item)\n"
        )
        config = self.config([{"name": "uv-cache", "relative": "uv-cache",
                               "family": "python", "kind": "uv"}])

        result, code = manager.clean(config, apply=True)

        self.assertEqual(code, 0, result["error"])
        arguments = json.loads(log.read_text(encoding="utf-8"))
        self.assertEqual(arguments[:3], ["cache", "clean", "--cache-dir"])
        self.assertTrue(arguments[3].startswith("/proc/self/fd/"))
        self.assertTrue(uv.is_dir())
        self.assertFalse((uv / "artifact").exists())

    def test_sccache_idle_server_output_counts_as_stopped(self) -> None:
        tree = self.root / "sccache"
        tree.mkdir()
        item = tree / "old"
        item.write_bytes(b"cache" * 2048)
        age_tree(tree, OLD)
        self.fake_sccache = make_executable(
            self.base / "sccache",
            "#!/usr/bin/env python3\n"
            "import sys\n"
            "sys.stderr.write(\"sccache: error: couldn't connect to server\\n\")\n"
            "sys.stderr.write(\"sccache: caused by: Connection refused (os error 111)\\n\")\n"
            "raise SystemExit(2)\n",
        )
        config = self.config([{"name": "sccache", "relative": "sccache",
                               "family": "rust", "kind": "tree", "stop_sccache": True}])

        result, code = manager.clean(config, apply=True)

        self.assertEqual(code, 0, result["error"])
        self.assertFalse(item.exists())

    def test_ten_thousand_go_units_plan_in_one_linear_scan(self) -> None:
        shard = self.root / "go-build" / "aa"
        shard.mkdir(parents=True)
        for number in range(10_000):
            file_path = shard / (f"{number:064x}-a")
            file_path.write_bytes(b"x")
            os.utime(file_path, (OLD, OLD))
        config = self.config([{"name": "go-build", "relative": "go-build",
                               "family": "go", "kind": "go"}], max_bytes=1)

        started = time.monotonic()
        result, code = manager.clean(config, apply=False)
        elapsed = time.monotonic() - started

        self.assertEqual(code, 0, result["error"])
        self.assertEqual(len(result["actions"]), 10_000)
        self.assertGreater(result["planned_bytes"], 0)
        self.assertLess(elapsed, 20, f"10k-unit planner took {elapsed:.2f}s")


class LauncherTests(CacheFixture):
    def test_lookup_cannot_reenter_launcher_with_unchanged_depth(self):
        self._wrapper_config()
        for bypass in ("0", "1"):
            depths = []

            def lookup(name, config, env):
                depths.append(env[launcher.DEPTH_ENV])
                if len(depths) == 1:  # Simulate a mise hook dispatching the wrapper again.
                    nested = launcher.launch(name, [], config_path=config.path, environ=env)
                    self.assertEqual(nested, 126)
                return None

            env = {launcher.DEPTH_ENV: str(launcher.MAX_LAUNCH_DEPTH - 1),
                   "BUILD_CACHE_BYPASS": bypass}
            with self.subTest(bypass=bypass), mock.patch.object(launcher, "_resolve_real_tool", lookup), \
                 mock.patch.object(launcher, "_run_child") as run, mock.patch("sys.stderr"):
                self.assertEqual(launcher.launch("go", [], config_path=self.config_path, environ=env), 127)
                self.assertEqual(depths, [str(launcher.MAX_LAUNCH_DEPTH)])
                run.assert_not_called()

    def test_postgres_npx_only_holds_its_own_cache_lock(self):
        config = self.config([dict(name="npx-mcp", relative="node/npx-mcp",
                                   family="npx-mcp", kind="tree"),
                              dict(name="npm", relative="node/npm", family="node", kind="tree")],
                             environment={"npm_config_cache": str(self.root / "node/npm")})
        config.tools["npx"] = "node"

        def probe(executable, name, args, env, *, lock_fd, ticket=None):
            self.assertIsNone(ticket)
            self.assertEqual(env["npm_config_cache"], str(self.root / "node" / expected))
            self.assertIsNone(manager._family_lock(config, locked, fcntl.LOCK_EX, nonblocking=True))
            other = "node" if locked == "npx-mcp" else "npx-mcp"
            os.close(manager._family_lock(config, other, fcntl.LOCK_EX, nonblocking=True))
            return 0

        with mock.patch.object(manager, "load_config", return_value=config), \
             mock.patch.object(launcher, "_resolve_real_tool", return_value="/test/npx"), \
             mock.patch.object(launcher, "_run_child", side_effect=probe):
            for package, expected, locked in (("@modelcontextprotocol/server-postgres@0.6.2", "npx-mcp", "npx-mcp"),
                                              ("@modelcontextprotocol/server-postgres-other", "npm", "node")):
                self.assertEqual(launcher.launch("npx", ["-y", package], environ={}), 0)

    def _wrapper_config(self) -> tuple[manager.Config, Path, Path, Path]:
        tools = self.base / "real-tools"
        tools.mkdir()
        real_go = make_executable(
            tools / "go",
            "#!/usr/bin/env python3\n"
            "import json, os, sys, time\n"
            "open(os.environ['RESULT_LOG'], 'w').write(json.dumps({'args': sys.argv[1:], 'configured': os.getenv('CACHE_TEST'), 'path': sys.argv[0]}))\n"
            "time.sleep(float(os.getenv('TOOL_DELAY', '0')))\n"
            "raise SystemExit(int(os.getenv('TOOL_EXIT', '23')))\n",
        )
        alias = self.bin_dir / "go"
        alias.symlink_to(HERE / "launcher.py")
        config = self.config(
            [{"name": "go-tree", "relative": "go-tree", "family": "go", "kind": "tree"}],
            environment={"CACHE_TEST": "from-config"},
        )
        return config, tools, real_go, alias

    def test_launcher_preserves_arguments_exit_and_config_environment(self) -> None:
        config, tools, _real_go, _alias = self._wrapper_config()
        env = os.environ.copy()
        env["PATH"] = os.pathsep.join([str(self.bin_dir), str(tools), os.defpath])
        env["TOOL_EXIT"] = "23"
        log = self.base / "launcher-result.json"
        env["RESULT_LOG"] = str(log)

        code = launcher.launch("go", ["build", "--", "a b"],
                               config_path=self.config_path, environ=env)

        self.assertEqual(code, 23)
        payload = json.loads(log.read_text(encoding="utf-8"))
        self.assertEqual(payload["args"], ["build", "--", "a b"])
        self.assertEqual(payload["configured"], "from-config")
        marker = self.state / "last-use" / "go-tree"
        self.assertTrue(marker.is_file())
        self.assertGreater(marker.stat().st_mtime, OLD)

    def test_inactive_mise_shim_falls_through_without_recursive_launch(self) -> None:
        config, tools, real_go, _alias = self._wrapper_config()
        shims = self.base / "shims"
        shims.mkdir()
        mise = make_executable(self.base / "mise", "#!/bin/sh\n"
                              "if [ \"$1\" = settings ]; then echo true; exit 0; fi\n"
                              "echo 'No version is set for shim: go' >&2\nexit 1\n")
        (shims / "go").symlink_to(mise)
        env = {"PATH": os.pathsep.join([str(self.bin_dir), str(shims), str(tools), os.defpath])}
        self.assertEqual(launcher._resolve_real_tool("go", config, env), str(real_go))

    def test_active_mise_resolves_selected_tool_with_wrappers_removed(self) -> None:
        config, tools, real_go, _alias = self._wrapper_config()
        shims = self.base / "shims"
        shims.mkdir()
        mise = make_executable(
            self.base / "mise", "#!/usr/bin/env python3\n"
            "import os, sys\n"
            f"assert {str(self.bin_dir)!r} not in os.environ['PATH'].split(os.pathsep)\n"
            "assert sys.argv[1:] == ['which', 'go']\n"
            f"print({str(real_go)!r})\n",
        )
        (shims / "go").symlink_to(mise)
        env = {"PATH": os.pathsep.join([str(self.bin_dir), str(shims), os.defpath])}
        self.assertEqual(launcher._resolve_real_tool("go", config, env), str(real_go))

    def test_recursive_dispatch_stops_even_when_cache_is_bypassed(self) -> None:
        _config, tools, real_go, _alias = self._wrapper_config()
        log = self.base / "dispatches"
        make_executable(real_go,
            "#!/usr/bin/env python3\n"
            "import sys\n"
            f"sys.path.insert(0, {str(HERE)!r})\n"
            "import launcher\n"
            f"with open({str(log)!r}, 'a') as out: out.write('spawn\\n')\n"
            f"raise SystemExit(launcher.launch('go', [], config_path={str(self.config_path)!r}))\n")
        for bypass in ("0", "1"):
            with self.subTest(bypass=bypass):
                log.unlink(missing_ok=True)
                env = dict(os.environ)
                env["PATH"] = os.pathsep.join([str(self.bin_dir), str(tools), os.defpath])
                env[launcher.DEPTH_ENV] = "0"
                env["BUILD_CACHE_BYPASS"] = bypass
                result = subprocess.run([str(real_go)], env=env, capture_output=True,
                                        text=True, timeout=10)
                self.assertEqual(result.returncode, 126, result.stderr)
                self.assertIn("recursive tool dispatch detected", result.stderr)
                self.assertEqual(len(log.read_text().splitlines()), launcher.MAX_LAUNCH_DEPTH + 1)

    def test_shared_lock_is_held_only_while_real_tool_runs(self) -> None:
        config, tools, _real_go, _alias = self._wrapper_config()
        lock_path = self.state / "locks" / "go.lock"
        env = os.environ.copy()
        env["PATH"] = os.pathsep.join([str(self.bin_dir), str(tools), os.defpath])
        env["TOOL_EXIT"] = "0"
        env["TOOL_DELAY"] = "0.6"
        env["RESULT_LOG"] = str(self.base / "slow-result.json")
        observed = threading.Event()
        finished = threading.Event()

        def probe_lock() -> None:
            deadline = time.monotonic() + 5
            while time.monotonic() < deadline and not finished.is_set():
                if not lock_path.exists():
                    time.sleep(0.005)
                    continue
                fd = os.open(lock_path, os.O_RDWR)
                try:
                    try:
                        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
                    except BlockingIOError:
                        observed.set()
                    else:
                        fcntl.flock(fd, fcntl.LOCK_UN)
                finally:
                    os.close(fd)
                time.sleep(0.005)

        probe = threading.Thread(target=probe_lock)
        probe.start()
        try:
            code = launcher.launch("go", ["slow"], config_path=self.config_path, environ=env)
        finally:
            finished.set()
            probe.join(timeout=2)

        self.assertEqual(code, 0)
        self.assertTrue(observed.is_set(), "exclusive lock probe never saw launcher's shared lock")
        fd = os.open(lock_path, os.O_RDWR)
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            fcntl.flock(fd, fcntl.LOCK_UN)
        finally:
            os.close(fd)

    def test_signal_is_forwarded_and_reported_as_shell_exit_status(self) -> None:
        _config, tools, _real_go, _alias = self._wrapper_config()
        env = os.environ.copy()
        env["PATH"] = os.pathsep.join([str(self.bin_dir), str(tools), os.defpath])
        env["TOOL_EXIT"] = "0"
        env["TOOL_DELAY"] = "3"
        env["RESULT_LOG"] = str(self.base / "signal-result.json")

        def interrupt_launcher() -> None:
            time.sleep(0.25)
            os.kill(os.getpid(), signal.SIGTERM)

        sender = threading.Thread(target=interrupt_launcher)
        sender.start()
        code = launcher.launch("go", ["sleep"], config_path=self.config_path, environ=env)
        sender.join(timeout=2)

        self.assertEqual(code, 128 + signal.SIGTERM)


if __name__ == "__main__":
    unittest.main()
