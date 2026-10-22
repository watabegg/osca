#!/usr/bin/env python3
"""PATH wrapper that holds a shared family lock while a build tool runs."""

from __future__ import annotations

import argparse
import fcntl
import os
import signal
import subprocess
import sys
import time
from pathlib import Path
from typing import Any

# Wrapper symlinks live in a different directory from launcher.py.
sys.path.insert(0, str(Path(os.path.realpath(__file__)).parent))
import manager


DEFAULT_CONFIG = Path.home() / ".config/build-cache/config.json"


def _resolve_real_tool(tool_name: str, config: manager.Config, env: dict[str, str]) -> str | None:
    """Return the first executable on PATH outside the wrapper directory."""
    path_value = env.get("PATH", os.defpath)
    wrapper_dir = os.path.normcase(os.path.abspath(config.bin_dir))
    own_path = os.path.realpath(__file__)
    for raw_dir in path_value.split(os.pathsep):
        directory = raw_dir or os.curdir
        absolute_dir = os.path.normcase(os.path.abspath(directory))
        try:
            if absolute_dir == wrapper_dir or os.path.realpath(absolute_dir) == os.path.realpath(wrapper_dir):
                continue
        except OSError:
            continue
        candidate = os.path.join(directory, tool_name)
        if not os.path.isfile(candidate) or not os.access(candidate, os.X_OK):
            continue
        try:
            if os.path.realpath(candidate) == own_path:
                continue
        except OSError:
            continue
        return candidate
    return None


def _lock_shared(config: manager.Config, family: str) -> int:
    fd = manager._family_lock(config, family, fcntl.LOCK_SH, nonblocking=False)
    if fd is None:
        raise RuntimeError(f"could not acquire {family} lock")
    return fd


def _touch_markers(config: manager.Config, family: str, when: float | None = None) -> None:
    timestamp = time.time() if when is None else when
    directory = config.state_dir / "last-use"
    directory.mkdir(parents=True, exist_ok=True)
    for entry in config.entries:
        if entry.family != family or entry.kind not in ("tree", "uv"):
            continue
        marker = directory / entry.name
        flags = os.O_CREAT | os.O_WRONLY | getattr(os, "O_CLOEXEC", 0) | manager.O_NOFOLLOW
        fd = os.open(marker, flags, 0o600)
        try:
            os.utime(fd, (timestamp, timestamp))
        finally:
            os.close(fd)


def _signal_exit_code(code: int) -> int:
    return 128 + -code if code < 0 else code


def _run_child(executable: str, tool_name: str, argv: list[str], env: dict[str, str]) -> int:
    # Supplying executable separately preserves argv[0] as the proxy name
    # (notably cargo/rustc when the candidate is a rustup symlink).
    child: subprocess.Popen[bytes] | None = None
    pending_signals: list[int] = []
    previous: dict[int, Any] = {}

    def forward(signum: int, _frame: Any) -> None:
        if child is None:
            pending_signals.append(signum)
        else:
            try:
                child.send_signal(signum)
            except ProcessLookupError:
                pass

    watched = [signal.SIGINT, signal.SIGTERM, signal.SIGHUP, signal.SIGQUIT]
    for sig in watched:
        previous[sig] = signal.signal(sig, forward)
    try:
        child = subprocess.Popen([tool_name, *argv], executable=executable, env=env,
                                 close_fds=True)
        for sig in pending_signals:
            try:
                child.send_signal(sig)
            except ProcessLookupError:
                pass
        return _signal_exit_code(child.wait())
    except OSError as exc:
        print(f"build-cache launcher: cannot execute {tool_name}: {exc}", file=sys.stderr)
        return 127
    finally:
        for sig, handler in previous.items():
            signal.signal(sig, handler)


def launch(tool_name: str, argv: list[str], *, config_path: Path | str = DEFAULT_CONFIG,
           environ: dict[str, str] | None = None) -> int:
    env_source = os.environ if environ is None else environ
    try:
        config = manager.load_config(config_path)
    except manager.ConfigError as exc:
        print(f"build-cache launcher: {exc}", file=sys.stderr)
        return 1

    if tool_name not in config.tools:
        print(f"build-cache launcher: unknown tool {tool_name}", file=sys.stderr)
        return 127
    executable = _resolve_real_tool(tool_name, config, dict(env_source))
    if executable is None:
        print(f"build-cache launcher: no executable found for {tool_name} on PATH", file=sys.stderr)
        return 127

    # Bypass intentionally preserves the incoming environment and acquires no lock.
    if env_source.get("BUILD_CACHE_BYPASS") == "1":
        return _run_child(executable, tool_name, argv, dict(env_source))

    family = config.tools[tool_name]
    lock_fd = -1
    code = 1
    try:
        lock_fd = _lock_shared(config, family)
        _touch_markers(config, family)
        child_env = dict(env_source)
        child_env.update(config.environment)
        for protected in ("HOME", "CODEX_HOME"):
            if protected in env_source:
                child_env[protected] = env_source[protected]
            else:
                child_env.pop(protected, None)
        code = _run_child(executable, tool_name, argv, child_env)
    except (OSError, RuntimeError) as exc:
        print(f"build-cache launcher: {exc}", file=sys.stderr)
    finally:
        if lock_fd >= 0:
            try:
                _touch_markers(config, family)
            except OSError as exc:
                print(f"build-cache launcher: cannot update last-use marker: {exc}", file=sys.stderr)
            try:
                fcntl.flock(lock_fd, fcntl.LOCK_UN)
            finally:
                os.close(lock_fd)
    return code


def main() -> int:
    # The wrapper name is the requested executable. No flags are consumed here.
    tool_name = Path(sys.argv[0]).name
    return launch(tool_name, sys.argv[1:])


if __name__ == "__main__":
    raise SystemExit(main())
