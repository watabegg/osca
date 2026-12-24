#!/usr/bin/env python3
"""Focused resolver and setup tests using only temporary homes and fake commands."""

from __future__ import annotations

import json
import os
import shutil
import sys
import tempfile
import tomllib
import unittest
import errno
from pathlib import Path
from unittest import mock


HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import bootstrap  # noqa: E402
import install  # noqa: E402
import manager  # noqa: E402
import tool_resolution  # noqa: E402


def make_executable(path: Path, content: str) -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(content, encoding="utf-8")
    path.chmod(0o755)
    return path


def fake_mise(
    path: Path,
    *,
    which_code: int = 0,
    which_output: str = "",
    which_error: str = "",
    fallback: bool = True,
    log_path: Path | None = None,
    delay_seconds: float = 0,
) -> Path:
    log = "None" if log_path is None else repr(str(log_path))
    source = f"#!{sys.executable}\n" + (
        "import json, os, sys, time\n"
        f"log_path = {log}\n"
        "if log_path is not None:\n"
        "    with open(log_path, 'a', encoding='utf-8') as stream:\n"
        "        stream.write(json.dumps({'args': sys.argv[1:], 'path': os.environ.get('PATH')}) + '\\n')\n"
        f"time.sleep({delay_seconds!r})\n"
        "args = sys.argv[1:]\n"
        "if args[:1] == ['which']:\n"
        f"    sys.stdout.write({which_output!r})\n"
        f"    sys.stderr.write({which_error!r})\n"
        f"    raise SystemExit({which_code})\n"
        "if args == ['settings', 'get', 'not_found_system_fallback']:\n"
        f"    print({str(fallback).lower()!r})\n"
        "    raise SystemExit(0)\n"
        "raise SystemExit(91)\n"
    )
    return make_executable(path, source)


class ToolResolutionTests(unittest.TestCase):
    def setUp(self) -> None:
        self.temp = tempfile.TemporaryDirectory(prefix="tool-resolution-test-")
        self.base = Path(self.temp.name)
        self.wrapper = self.base / "wrappers"
        self.wrapper.mkdir()
        self.launcher = make_executable(self.base / "launcher.py", "#!/bin/sh\nexit 0\n")
        self.system = self.base / "system-bin"
        self.system.mkdir()

    def tearDown(self) -> None:
        self.temp.cleanup()

    def _shim_path(self, name: str, mise: Path, *, alias_directory: bool = False) -> Path:
        actual = self.base / "mise-store" / "custom-bin"
        actual.mkdir(parents=True, exist_ok=True)
        (actual / name).symlink_to(mise)
        if not alias_directory:
            return actual
        alias = self.base / "path-alias"
        alias.symlink_to(actual, target_is_directory=True)
        return alias

    def _resolve(self, name: str, path_parts: list[Path], **kwargs) -> str | None:
        return tool_resolution.resolve_tool(
            name,
            wrapper_dir=self.wrapper,
            environ={"PATH": os.pathsep.join(map(str, path_parts)), **kwargs},
            launcher_path=self.launcher,
        )

    def test_selected_mise_tool_wins_and_mise_receives_path_without_wrappers(self) -> None:
        selected = make_executable(self.system / "node-selected", "#!/bin/sh\nexit 0\n")
        log = self.base / "mise-calls.jsonl"
        mise = fake_mise(
            self.base / "mise",
            which_output=str(selected) + "\n",
            log_path=log,
            fallback=False,
        )
        shims = self._shim_path("node", mise)

        result = self._resolve("node", [self.wrapper, shims, self.system])

        self.assertEqual(result, str(selected))
        calls = [json.loads(line) for line in log.read_text(encoding="utf-8").splitlines()]
        self.assertEqual(calls[0]["args"], ["which", "node"])
        self.assertNotIn(str(self.wrapper), calls[0]["path"].split(os.pathsep))

    def test_alias_directory_mise_shim_allows_system_pnpm_fallback(self) -> None:
        pnpm = make_executable(self.system / "pnpm", "#!/bin/sh\nexit 0\n")
        log = self.base / "mise-calls.jsonl"
        mise = fake_mise(
            self.base / "mise",
            which_code=1,
            which_error=("mise ERROR pnpm is a mise bin however it is not currently active. "
                         "Use `mise use` to activate it in this directory.\n"),
            fallback=True,
            log_path=log,
        )
        alias_shims = self._shim_path("pnpm", mise, alias_directory=True)

        result = self._resolve("pnpm", [alias_shims, self.system])

        self.assertEqual(result, str(pnpm))
        calls = [json.loads(line)["args"] for line in log.read_text(encoding="utf-8").splitlines()]
        self.assertEqual(calls, [
            ["which", "pnpm"],
            ["settings", "get", "not_found_system_fallback"],
        ])

    def test_disabled_mise_system_fallback_is_an_error(self) -> None:
        make_executable(self.system / "node", "#!/bin/sh\nexit 0\n")
        mise = fake_mise(
            self.base / "mise",
            which_code=1,
            which_error="No version is set for shim: node\n",
            fallback=False,
        )
        shims = self._shim_path("node", mise)

        with self.assertRaisesRegex(tool_resolution.ToolResolutionError, "fallback disabled"):
            self._resolve("node", [shims, self.system])

    def test_mise_configuration_error_does_not_fall_through(self) -> None:
        log = self.base / "mise-calls.jsonl"
        make_executable(self.system / "node", "#!/bin/sh\nexit 0\n")
        mise = fake_mise(
            self.base / "mise",
            which_code=2,
            which_error="mise ERROR invalid config file\n",
            fallback=True,
            log_path=log,
        )
        shims = self._shim_path("node", mise)

        with self.assertRaisesRegex(tool_resolution.ToolResolutionError, "invalid config"):
            self._resolve("node", [shims, self.system])
        self.assertEqual(
            [json.loads(line)["args"] for line in log.read_text(encoding="utf-8").splitlines()],
            [["which", "node"]],
        )

    def test_untrusted_mise_config_does_not_fall_through(self) -> None:
        make_executable(self.system / "node", "#!/bin/sh\nexit 0\n")
        mise = fake_mise(
            self.base / "mise",
            which_code=1,
            which_error="mise ERROR config file is not trusted; run mise trust\n",
        )
        shims = self._shim_path("node", mise)

        with self.assertRaisesRegex(tool_resolution.ToolResolutionError, "not trusted"):
            self._resolve("node", [shims, self.system])

    def test_missing_selected_mise_version_does_not_fall_through(self) -> None:
        make_executable(self.system / "cargo", "#!/bin/sh\nexit 0\n")
        mise = fake_mise(
            self.base / "mise",
            which_code=1,
            which_error="Tool not installed for shim: cargo\n",
            fallback=True,
        )
        shims = self._shim_path("cargo", mise)

        with self.assertRaisesRegex(tool_resolution.ToolResolutionError, "Tool not installed"):
            self._resolve("cargo", [shims, self.system])

    def test_mise_lookup_timeout_is_reported(self) -> None:
        mise = fake_mise(self.base / "mise", delay_seconds=0.2)
        shims = self._shim_path("node", mise)
        with mock.patch.object(tool_resolution, "LOOKUP_TIMEOUT", 0.01):
            with self.assertRaisesRegex(tool_resolution.ToolResolutionError, "timed out"):
                self._resolve("node", [shims])

    def test_wrapper_directory_and_launcher_alias_are_excluded(self) -> None:
        system_node = make_executable(self.system / "node", "#!/bin/sh\nexit 0\n")
        (self.wrapper / "node").symlink_to(self.launcher)
        aliases = self.base / "other-bin"
        aliases.mkdir()
        (aliases / "node").symlink_to(self.launcher)

        result = self._resolve("node", [self.wrapper, aliases, self.system])

        self.assertEqual(result, str(system_node))

    def test_absent_command_is_none_and_normal_path_tool_is_absolute(self) -> None:
        self.assertIsNone(self._resolve("missing", [self.system]))
        tool = make_executable(self.system / "pnpm", "#!/bin/sh\nexit 0\n")
        self.assertEqual(self._resolve("pnpm", [self.system]), str(tool))


class SetupTests(unittest.TestCase):
    def setUp(self) -> None:
        self.temp = tempfile.TemporaryDirectory(prefix="build-cache-setup-test-")
        self.base = Path(self.temp.name)
        self.home = self.base / "home"
        self.home.mkdir()
        self.runtime = self.base / "runtime"
        self.runtime.mkdir()
        for name in (
            "manager.py",
            "build_policy.py",
            "build_queue.py",
            "build_scope.py",
            "launcher.py",
            "process_runner.py",
            "tool_resolution.py",
            "install.py",
            "config.example.json",
        ):
            shutil.copyfile(HERE / name, self.runtime / name)
            (self.runtime / name).chmod(0o644)
        self.root = self.base / "cache-root"
        self.state = self.base / "state"
        self.bin_dir = self.base / "wrappers"
        self.config_path = self.home / ".config/build-cache/config.json"
        self.config_path.parent.mkdir(parents=True)
        self.real_tools = self.base / "tools"
        self.real_tools.mkdir()
        self.pnpm = make_executable(self.real_tools / "pnpm", "#!/bin/sh\nexit 0\n")
        self.write_config({
            "GOMODCACHE": str(self.base / "gomod"),
            "CARGO_BUILD_BUILD_DIR": str(self.base / "cargo"),
            "NEW_CACHE": str(self.base / "new-cache"),
        })
        (self.home / ".codex").mkdir()
        (self.home / ".codex/config.toml").write_text(
            "[shell_environment_policy.set]\n"
            'GOCACHE = "/old/go"\n'
            'CARGO_INCREMENTAL = "0"\n'
            'KEEP_CODEX = "keep"\n'
            "\n[sandbox_workspace_write]\n"
            'writable_roots = ["/existing"]\n',
            encoding="utf-8",
        )
        (self.home / ".claude").mkdir()
        (self.home / ".claude/settings.json").write_text(
            json.dumps({"env": {"GOCACHE": "/old/go", "KEEP_CLAUDE": "keep"}}),
            encoding="utf-8",
        )
        (self.home / ".cargo").mkdir()
        (self.home / ".cargo/config.toml").write_text(
            "[build]\n"
            'build-dir = "/old/cargo"\n'
            'rustc-wrapper = "/old/sccache"\n'
            "incremental = false\n"
            "jobs = 8\n"
            "\n[env]\n"
            'SCCACHE_DIR = "/old/sccache-cache"\n'
            'KEEP_CARGO = "keep"\n',
            encoding="utf-8",
        )
        (self.home / ".config/go").mkdir(parents=True)
        (self.home / ".config/go/env").write_text(
            f"GOCACHE={self.base / 'old-go'}\nGOTMPDIR={self.base / 'old-tmp'}\n"
            "KEEP_GO=keep\nGOPROXY=https://proxy.golang.org",
            encoding="utf-8",
        )
        (self.home / ".config/environment.d").mkdir(parents=True)
        (self.home / ".config/environment.d/60-build-cache.conf").write_text(
            "GOCACHE=/old/go\nKEEP_ENVIRONMENTD=keep\nPATH=/old/path\n",
            encoding="utf-8",
        )
        (self.home / ".bashrc").write_text("# Interactive shell setup below.\n", encoding="utf-8")
        (self.home / ".profile").write_text("# User profile\n", encoding="utf-8")

    def tearDown(self) -> None:
        self.temp.cleanup()

    def write_config(self, environment: dict[str, str]) -> None:
        data = {
            "root": str(self.root),
            "state_dir": str(self.state),
            "bin_dir": str(self.bin_dir),
            "retention_days": 7,
            "max_bytes": 1024,
            "min_age_hours": 1,
            "environment": environment,
            "tools": {"pnpm": "node"},
            "entries": [],
            "real_sccache": str(self.base / "sccache"),
            "real_uv": str(self.base / "uv"),
        }
        self.config_path.write_text(json.dumps(data), encoding="utf-8")

    def test_install_is_import_safe_and_updates_owned_keys_only(self) -> None:
        calls: list[tuple[str, ...]] = []
        (self.home / ".codex/config.toml").write_text(
            '[ "shell_environment_policy" . "set" ]\n'
            '"GOCACHE" = """\n/old/go\n""" # old cache comment\n'
            '"CARGO_INCREMENTAL" = """\n0\n"""\n'
            '"KEEP_CODEX" = "keep"\n'
            '\n[ "sandbox_workspace_write" ]\n'
            'writable_roots = [\n'
            '  "/existing",\n'
            '  "/another",\n'
            '] # keep roots comment\n'
            'network_access = true # keep network comment\n',
            encoding="utf-8",
        )
        shell_path = self.home / ".config/build-cache/shell.sh"
        shell_path.write_text(
            "# Generated from ~/.config/build-cache/config.json by install.py\n"
            "export GOCACHE=/old/go\n"
            "export USER_DEFINED=preserve\n"
            "export BASH_ENV=/old/shell.sh\n",
            encoding="utf-8",
        )
        with mock.patch.object(install.tool_resolution, "resolve_tool", return_value=str(self.pnpm)), \
             mock.patch.object(install, "_run_systemctl", side_effect=lambda *args: calls.append(args)):
            first_backup = install.install(
                config_path=self.config_path,
                home_dir=self.home,
                runtime_dir=self.runtime,
                environ={"PATH": str(self.real_tools)},
            )
            second_backup = install.install(
                config_path=self.config_path,
                home_dir=self.home,
                runtime_dir=self.runtime,
                environ={"PATH": str(self.real_tools)},
            )

        self.assertNotEqual(first_backup, second_backup)
        timer = (self.home / ".config/systemd/user/build-cache-clean.timer").read_text()
        self.assertIn("OnCalendar=*-*-* 00/3:00:00", timer)
        service = (self.home / ".config/systemd/user/build-cache-clean.service").read_text()
        self.assertIn("--summary --wait-for-go 1800", service)
        self.assertEqual(first_backup.stat().st_mode & 0o777, 0o700)
        self.assertEqual(second_backup.stat().st_mode & 0o777, 0o700)
        self.assertTrue((first_backup / "manifest.json").is_file())
        self.assertTrue((second_backup / "manifest.json").is_file())
        shell = (self.home / ".config/build-cache/shell.sh").read_text(encoding="utf-8")
        self.assertIn("unset GOCACHE", shell)
        self.assertIn("unset CARGO_INCREMENTAL", shell)
        self.assertIn("export USER_DEFINED=preserve", shell)
        self.assertNotIn("export GOCACHE=/old/go", shell)
        self.assertIn("export GOMODCACHE=", shell)
        self.assertNotIn("unset GOMODCACHE", shell)

        codex = tomllib.loads((self.home / ".codex/config.toml").read_text(encoding="utf-8"))
        codex_env = codex["shell_environment_policy"]["set"]
        self.assertNotIn("GOCACHE", codex_env)
        self.assertNotIn("CARGO_INCREMENTAL", codex_env)
        self.assertEqual(codex_env["KEEP_CODEX"], "keep")
        writable_roots = codex["sandbox_workspace_write"]["writable_roots"]
        self.assertEqual(writable_roots[:2], ["/existing", "/another"])
        self.assertEqual(codex["sandbox_workspace_write"]["network_access"], True)
        codex_text = (self.home / ".codex/config.toml").read_text(encoding="utf-8")
        self.assertNotIn('"GOCACHE" = """', codex_text)
        self.assertIn("# old cache comment", codex_text)
        self.assertIn("# keep roots comment", codex_text)
        self.assertIn("# keep network comment", codex_text)

        claude = json.loads((self.home / ".claude/settings.json").read_text(encoding="utf-8"))
        self.assertNotIn("GOCACHE", claude["env"])
        self.assertEqual(claude["env"]["KEEP_CLAUDE"], "keep")
        cargo = tomllib.loads((self.home / ".cargo/config.toml").read_text(encoding="utf-8"))
        self.assertEqual(cargo["build"]["build-dir"], str(self.base / "cargo"))
        self.assertNotIn("rustc-wrapper", cargo["build"])
        self.assertNotIn("incremental", cargo["build"])
        self.assertEqual(cargo["build"]["jobs"], 8)
        self.assertNotIn("SCCACHE_DIR", cargo["env"])
        self.assertEqual(cargo["env"]["KEEP_CARGO"], "keep")
        go_env = (self.home / ".config/go/env").read_text(encoding="utf-8")
        self.assertNotIn("GOCACHE=", go_env)
        self.assertNotIn("GOTMPDIR=", go_env)
        self.assertIn("KEEP_GO=keep", go_env)
        self.assertIn(f"GOMODCACHE={self.base / 'gomod'}", go_env)
        self.assertEqual(
            go_env.splitlines()[-2:],
            ["GOPROXY=https://proxy.golang.org", f"GOMODCACHE={self.base / 'gomod'}"],
        )
        environmentd = (self.home / ".config/environment.d/60-build-cache.conf").read_text(
            encoding="utf-8"
        )
        self.assertNotIn("GOCACHE=", environmentd)
        self.assertIn("KEEP_ENVIRONMENTD=keep", environmentd)
        self.assertIn("NEW_CACHE=", environmentd)
        self.assertTrue(any(call[0] == "unset-environment" for call in calls))

        registry = json.loads((self.state / install.REGISTRY_NAME).read_text(encoding="utf-8"))
        self.assertIn("GOCACHE", registry["managed_keys"])
        self.assertIn("NEW_CACHE", registry["managed_keys"])
        self.assertEqual(registry["environment"]["NEW_CACHE"], str(self.base / "new-cache"))
        managed = install.managed_environment_keys(self.state)
        self.assertIn("NEW_CACHE", managed)
        self.assertNotIn("KEEP_CLAUDE", managed)
        self.assertNotIn("HOME", managed)
        self.assertNotIn("CODEX_HOME", managed)

    def test_removed_tool_wrapper_returns_to_real_path_and_preserves_unrelated_entries(self) -> None:
        self.bin_dir.mkdir()
        unrelated_executable = make_executable(
            self.bin_dir / "unrelated-command", "#!/bin/sh\nexit 0\n"
        )
        unrelated_contents = unrelated_executable.read_bytes()
        unrelated_link = self.bin_dir / "unrelated-link"
        unrelated_link.symlink_to(self.pnpm)
        pnpm_wrapper = self.bin_dir / "pnpm"

        with mock.patch.object(
            install.tool_resolution, "resolve_tool", return_value=str(self.pnpm)
        ), mock.patch.object(install, "_run_systemctl"):
            install.install(
                config_path=self.config_path,
                home_dir=self.home,
                runtime_dir=self.runtime,
                environ={"PATH": str(self.real_tools)},
            )
            self.assertTrue(pnpm_wrapper.is_symlink())
            self.assertEqual(pnpm_wrapper.resolve(), (self.runtime / "launcher.py").resolve())

            data = json.loads(self.config_path.read_text(encoding="utf-8"))
            data["tools"] = {}
            self.config_path.write_text(json.dumps(data), encoding="utf-8")
            install.install(
                config_path=self.config_path,
                home_dir=self.home,
                runtime_dir=self.runtime,
                environ={"PATH": str(self.real_tools)},
            )
            self.assertFalse(pnpm_wrapper.is_symlink())
            self.assertEqual(
                shutil.which("pnpm", path=os.pathsep.join((str(self.bin_dir), str(self.real_tools)))),
                str(self.pnpm),
            )
            self.assertEqual(unrelated_executable.read_bytes(), unrelated_contents)
            self.assertTrue(unrelated_link.is_symlink())
            self.assertEqual(unrelated_link.resolve(), self.pnpm.resolve())

            install.install(
                config_path=self.config_path,
                home_dir=self.home,
                runtime_dir=self.runtime,
                environ={"PATH": str(self.real_tools)},
            )

        self.assertFalse(pnpm_wrapper.is_symlink())
        self.assertEqual(unrelated_executable.read_bytes(), unrelated_contents)
        self.assertTrue(unrelated_link.is_symlink())

    def test_resolution_failure_happens_before_install_writes(self) -> None:
        with mock.patch.object(
            install.tool_resolution,
            "resolve_tool",
            side_effect=tool_resolution.ToolResolutionError("mise config is invalid"),
        ), mock.patch.object(install, "_run_systemctl") as systemctl:
            with self.assertRaisesRegex(tool_resolution.ToolResolutionError, "invalid"):
                install.install(
                    config_path=self.config_path,
                    home_dir=self.home,
                    runtime_dir=self.runtime,
                    environ={"PATH": str(self.real_tools)},
                )
        systemctl.assert_not_called()
        self.assertFalse((self.home / ".config/build-cache/shell.sh").exists())
        self.assertFalse((self.state / "backups").exists())

    def test_mise_selection_errors_abort_install_preflight(self) -> None:
        shims = self.base / "mise-shims"
        shims.mkdir()
        cases = (
            (
                "selected version missing",
                "Tool not installed for shim: pnpm\\n",
                True,
                "Tool not installed",
            ),
            (
                "system fallback disabled",
                "No version is set for shim: pnpm\\n",
                False,
                "fallback disabled",
            ),
        )
        for name, diagnostic, fallback, expected in cases:
            with self.subTest(name=name):
                mise = fake_mise(
                    self.base / "mise",
                    which_code=1,
                    which_error=diagnostic.replace("\\n", "\n"),
                    fallback=fallback,
                )
                shim = shims / "pnpm"
                shim.unlink(missing_ok=True)
                shim.symlink_to(mise)
                with mock.patch.object(install, "_run_systemctl") as systemctl:
                    with self.assertRaisesRegex(tool_resolution.ToolResolutionError, expected):
                        install.install(
                            config_path=self.config_path,
                            home_dir=self.home,
                            runtime_dir=self.runtime,
                            environ={"PATH": os.pathsep.join((str(shims), str(self.real_tools)))},
                        )
                systemctl.assert_not_called()
                self.assertFalse((self.home / ".config/build-cache/shell.sh").exists())
                self.assertFalse((self.state / "backups").exists())

    def test_pending_registry_cleans_new_keys_after_partial_install_failure(self) -> None:
        self.write_config({
            "GOMODCACHE": str(self.base / "gomod"),
            "CARGO_BUILD_BUILD_DIR": str(self.base / "cargo"),
            "NEW_CACHE": str(self.base / "new-cache"),
            "CARGO_TARGET_DIR": str(self.base / "partial-target"),
        })
        calls: list[tuple[str, ...]] = []

        def fail_enable(*args: str) -> None:
            calls.append(args)
            if args[0] == "enable":
                raise RuntimeError("mock systemd failure")

        with mock.patch.object(install.tool_resolution, "resolve_tool", return_value=str(self.pnpm)), \
             mock.patch.object(install, "_run_systemctl", side_effect=fail_enable):
            with self.assertRaisesRegex(RuntimeError, "mock systemd failure"):
                install.install(
                    config_path=self.config_path,
                    home_dir=self.home,
                    runtime_dir=self.runtime,
                    environ={"PATH": str(self.real_tools)},
                )

        self.assertEqual(calls[-1], ("enable", "--now", "build-cache-clean.timer"))
        registry_path = self.state / install.REGISTRY_NAME
        failed_registry = json.loads(registry_path.read_text(encoding="utf-8"))
        self.assertEqual(failed_registry["environment"], {})
        self.assertIn("CARGO_TARGET_DIR", failed_registry["pending"]["managed_keys"])
        self.assertIn("CARGO_TARGET_DIR", install.managed_environment_keys(self.state))
        partial_codex = tomllib.loads(
            (self.home / ".codex/config.toml").read_text(encoding="utf-8")
        )
        partial_claude = json.loads(
            (self.home / ".claude/settings.json").read_text(encoding="utf-8")
        )
        self.assertIn(
            "CARGO_TARGET_DIR", partial_codex["shell_environment_policy"]["set"]
        )
        self.assertIn("CARGO_TARGET_DIR", partial_claude["env"])

        self.write_config({
            "GOMODCACHE": str(self.base / "gomod"),
            "CARGO_BUILD_BUILD_DIR": str(self.base / "cargo"),
            "NEW_CACHE": str(self.base / "new-cache"),
        })
        successful_calls: list[tuple[str, ...]] = []
        with mock.patch.object(
            install.tool_resolution, "resolve_tool", return_value=str(self.pnpm)
        ), mock.patch.object(
            install, "_run_systemctl", side_effect=lambda *args: successful_calls.append(args)
        ):
            install.install(
                config_path=self.config_path,
                home_dir=self.home,
                runtime_dir=self.runtime,
                environ={"PATH": str(self.real_tools)},
            )

        final_registry = json.loads(registry_path.read_text(encoding="utf-8"))
        self.assertNotIn("pending", final_registry)
        self.assertNotIn("CARGO_TARGET_DIR", final_registry["environment"])
        self.assertIn("CARGO_TARGET_DIR", final_registry["managed_keys"])
        final_codex = tomllib.loads(
            (self.home / ".codex/config.toml").read_text(encoding="utf-8")
        )
        final_claude = json.loads(
            (self.home / ".claude/settings.json").read_text(encoding="utf-8")
        )
        self.assertNotIn("CARGO_TARGET_DIR", final_codex["shell_environment_policy"]["set"])
        self.assertNotIn("CARGO_TARGET_DIR", final_claude["env"])
        self.assertIn("unset CARGO_TARGET_DIR", (self.home / ".config/build-cache/shell.sh").read_text())
        self.assertTrue(any(call[0] == "unset-environment" and
                            "CARGO_TARGET_DIR" in call for call in successful_calls))
        self.assertGreaterEqual(len(list((self.state / "backups").iterdir())), 2)

    def test_active_setting_is_atomic_on_partial_write_failure(self) -> None:
        codex_path = self.home / ".codex/config.toml"
        codex_path.chmod(0o640)
        before = codex_path.read_bytes()
        original_write = install._write_stream

        def fail_after_partial(stream, data: bytes, target: Path) -> None:
            if target == codex_path.resolve():
                stream.write(data[:max(1, len(data) // 2)])
                stream.flush()
                raise OSError(errno.ENOSPC, "injected out-of-space write")
            original_write(stream, data, target)

        with mock.patch.object(install.tool_resolution, "resolve_tool", return_value=str(self.pnpm)), \
             mock.patch.object(install, "_run_systemctl") as systemctl, \
             mock.patch.object(install, "_write_stream", side_effect=fail_after_partial):
            with self.assertRaises(OSError) as raised:
                install.install(
                    config_path=self.config_path,
                    home_dir=self.home,
                    runtime_dir=self.runtime,
                    environ={"PATH": str(self.real_tools)},
                )

        self.assertEqual(raised.exception.errno, errno.ENOSPC)
        self.assertEqual(codex_path.read_bytes(), before)
        self.assertEqual(codex_path.stat().st_mode & 0o777, 0o640)
        self.assertFalse(list(codex_path.parent.glob(f".{codex_path.name}.*.tmp")))
        systemctl.assert_not_called()
        backups = list((self.state / "backups").iterdir())
        self.assertEqual(len(backups), 1)
        manifest = json.loads((backups[0] / "manifest.json").read_text(encoding="utf-8"))
        saved_codex = Path(manifest[str(codex_path.resolve())])
        self.assertEqual(saved_codex.read_bytes(), before)


class TomlEditorTests(unittest.TestCase):
    def test_add_key_after_final_assignment_without_newline(self) -> None:
        source = "[build]\njobs = 8"

        updated = install.replace_table_values(
            source,
            "build",
            {"incremental": False},
        )

        self.assertEqual(
            tomllib.loads(updated),
            {"build": {"jobs": 8, "incremental": False}},
        )
        self.assertIn("jobs = 8\nincremental = false\n", updated)


class BootstrapTests(unittest.TestCase):
    def setUp(self) -> None:
        self.temp = tempfile.TemporaryDirectory(prefix="build-cache-bootstrap-test-")
        self.base = Path(self.temp.name)
        self.home = self.base / "home"
        self.repo = self.base / "repo"
        self.home.mkdir()
        self.repo.mkdir()
        make_executable(self.repo / "launcher.py", "#!/bin/sh\nexit 0\n")
        make_executable(self.repo / "bin/sccache", "#!/bin/sh\nexit 0\n")
        self.uv = make_executable(self.base / "uv", "#!/bin/sh\nexit 0\n")
        self.example = {
            "root": "/home/watabegg/.cache/build-cache",
            "state_dir": "/home/watabegg/.local/state/build-cache",
            "bin_dir": "/home/watabegg/.local/share/build-cache/wrappers",
            "retention_days": 7,
            "max_bytes": 1024,
            "min_age_hours": 1,
            "environment": {"GOCACHE": "/home/watabegg/.cache/build-cache/go"},
            "tools": {"go": "go"},
            "entries": [{
                "name": "go-cache", "relative": "go/build", "family": "go", "kind": "go"
            }],
            "real_sccache": "/home/watabegg/.local/share/build-cache/bin/sccache",
            "real_uv": "/home/watabegg/.local/share/mise/installs/uv/0.13.4/bin/uv",
        }
        (self.repo / "config.example.json").write_text(
            json.dumps(self.example), encoding="utf-8"
        )

    def tearDown(self) -> None:
        self.temp.cleanup()

    def test_bootstrap_validates_candidate_then_runs_only_with_temp_home(self) -> None:
        called: list[Path] = []
        with mock.patch.object(
            bootstrap.tool_resolution, "resolve_tool", return_value=str(self.uv)
        ):
            bootstrap.bootstrap(
                repo=self.repo,
                home=self.home,
                environ={"PATH": str(self.base)},
                installer=lambda repo: called.append(repo),
            )

        config_file = self.home / ".config/build-cache/config.json"
        config = manager.load_config(config_file)
        self.assertEqual(config.real_uv, self.uv)
        self.assertEqual((self.home / ".local/share/build-cache").resolve(), self.repo.resolve())
        self.assertEqual(called, [self.repo])
        self.assertTrue((config.root).is_dir())

    def test_invalid_generated_candidate_has_no_bootstrap_side_effects(self) -> None:
        self.example["entries"] = [{
            "name": "bad", "relative": "../outside", "family": "go", "kind": "tree"
        }]
        (self.repo / "config.example.json").write_text(json.dumps(self.example), encoding="utf-8")
        with mock.patch.object(
            bootstrap.tool_resolution, "resolve_tool", return_value=str(self.uv)
        ):
            with self.assertRaises(manager.ConfigError):
                bootstrap.bootstrap(
                    repo=self.repo,
                    home=self.home,
                    environ={"PATH": str(self.base)},
                    installer=lambda _repo: self.fail("installer must not run"),
                )
        self.assertFalse((self.home / ".local/share/build-cache").exists())
        self.assertFalse((self.home / ".config/build-cache/config.json").exists())
        self.assertFalse((self.home / ".cache/build-cache").exists())

    def test_existing_config_cannot_use_mise_or_launcher_as_real_uv(self) -> None:
        config_file = self.home / ".config/build-cache/config.json"
        config_file.parent.mkdir(parents=True)
        config_data = {
            "root": str(self.base / "cache-root"),
            "state_dir": str(self.base / "state"),
            "bin_dir": str(self.base / "wrappers"),
            "retention_days": 7,
            "max_bytes": 1024,
            "min_age_hours": 1,
            "environment": {},
            "tools": {},
            "entries": [],
            "real_sccache": str(self.base / "sccache"),
        }
        invalid_real_uvs = [
            make_executable(self.base / "mise", "#!/bin/sh\nexit 0\n"),
            self.repo / "launcher.py",
        ]
        for invalid_real_uv in invalid_real_uvs:
            with self.subTest(real_uv=invalid_real_uv):
                config_data["real_uv"] = str(invalid_real_uv)
                config_file.write_text(json.dumps(config_data), encoding="utf-8")
                with self.assertRaisesRegex(manager.ConfigError, "not mise"):
                    bootstrap.bootstrap(
                        repo=self.repo,
                        home=self.home,
                        environ={"PATH": str(self.base)},
                        installer=lambda _repo: self.fail("installer must not run"),
                    )
                self.assertFalse((self.home / ".local/share/build-cache").exists())

    def test_generated_config_path_cannot_be_inside_cache_root(self) -> None:
        self.example["root"] = str(self.home)
        self.example["state_dir"] = str(self.base / "separate-state")
        self.example["bin_dir"] = str(self.base / "separate-wrappers")
        self.example["real_sccache"] = str(self.base / "separate-sccache")
        self.example["real_uv"] = str(self.uv)
        (self.repo / "config.example.json").write_text(json.dumps(self.example), encoding="utf-8")
        with mock.patch.object(
            bootstrap.tool_resolution, "resolve_tool", return_value=str(self.uv)
        ):
            with self.assertRaisesRegex(manager.ConfigError, "config"):
                bootstrap.bootstrap(
                    repo=self.repo,
                    home=self.home,
                    environ={"PATH": str(self.base)},
                    installer=lambda _repo: self.fail("installer must not run"),
                )
        self.assertFalse((self.home / ".local/share/build-cache").exists())
        self.assertFalse((self.home / ".config/build-cache/config.json").exists())


if __name__ == "__main__":
    unittest.main()
