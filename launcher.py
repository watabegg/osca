#!/usr/bin/env python3
"""PATH wrapper that holds a shared family lock while a build tool runs."""

from __future__ import annotations

import fcntl
import os
import sys
import time
from pathlib import Path

# Wrapper symlinks live in a different directory from launcher.py.
sys.path.insert(0, str(Path(os.path.realpath(__file__)).parent))
import manager
import build_policy
import build_queue
import build_scope
from process_runner import run
from tool_resolution import resolve_tool, ToolResolutionError
from install import managed_environment_keys


DEFAULT_CONFIG = Path.home() / ".config/build-cache/config.json"
DEPTH_ENV = "BUILD_CACHE_LAUNCH_DEPTH"
MAX_LAUNCH_DEPTH = 16
POSTGRES_SERVER = "@modelcontextprotocol/server-postgres"


def _resolve_real_tool(tool_name: str, config: manager.Config, env: dict[str, str]) -> str | None:
    return resolve_tool(tool_name, wrapper_dir=config.bin_dir, environ=env,
                        launcher_path=Path(__file__))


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


def _run_child(executable: str, tool_name: str, argv: list[str], env: dict[str, str],
               *, lock_fd: int | None = None, ticket=None) -> int:
    env = dict(env)
    env[DEPTH_ENV] = str(int(env.get(DEPTH_ENV, "0")) + 1)
    try:
        result = run([tool_name, *argv], executable=executable, env=env,
                     before_exec=(lambda pid: build_scope.prepare(pid, ticket, ticket.cpu_percent)) if ticket else None,
                     lease_fds=() if ticket is None else (ticket.fd,),
                     pass_fds=() if lock_fd is None else (lock_fd,))
        return _signal_exit_code(result.returncode)
    except OSError as exc:
        print(f"build-cache launcher: cannot execute {tool_name}: {exc}", file=sys.stderr)
        return 127


def launch(tool_name: str, argv: list[str], *, config_path: Path | str = DEFAULT_CONFIG,
           environ: dict[str, str] | None = None) -> int:
    env_source = os.environ if environ is None else environ
    try:
        depth = int(env_source.get(DEPTH_ENV, "0"))
    except ValueError:
        depth = -1
    if not 0 <= depth < MAX_LAUNCH_DEPTH:
        print(f"build-cache launcher: recursive tool dispatch detected for {tool_name} "
              f"({DEPTH_ENV}={env_source.get(DEPTH_ENV)!r}); refusing to spawn", file=sys.stderr)
        return 126
    try:
        config = manager.load_config(config_path)
    except manager.ConfigError as exc:
        print(f"build-cache launcher: {exc}", file=sys.stderr)
        return 1

    if tool_name not in config.tools:
        print(f"build-cache launcher: unknown tool {tool_name}", file=sys.stderr)
        return 127
    try:
        # A mise lookup can itself run hooks before the real tool is launched.
        # Give lookup subprocesses the same depth as the eventual child.
        lookup_env = dict(env_source)
        lookup_env[DEPTH_ENV] = str(depth + 1)
        executable = _resolve_real_tool(tool_name, config, lookup_env)
    except ToolResolutionError as exc:
        print(f"build-cache launcher: {exc}", file=sys.stderr)
        return 127
    if executable is None:
        print(f"build-cache launcher: no executable found for {tool_name} on PATH", file=sys.stderr)
        return 127

    # Bypass intentionally preserves the incoming environment and acquires no lock.
    if env_source.get("BUILD_CACHE_BYPASS") == "1":
        return _run_child(executable, tool_name, argv, dict(env_source))

    family = config.tools[tool_name]
    # Long-running MCP servers must keep a lease on their installed packages
    # without preventing cleanup of ordinary npm and Turbo caches.
    mcp_cache = None
    if (tool_name == "npx" and len(argv) >= 2 and argv[0] in ("-y", "--yes")
            and (argv[1] == POSTGRES_SERVER or argv[1].startswith(POSTGRES_SERVER + "@"))):
        for entry in config.entries:
            if entry.name == "npx-mcp" and entry.family == "npx-mcp" and entry.kind == "tree":
                family = entry.family
                mcp_cache = str(config.root / entry.relative)
                break
    lock_fd = -1
    code = 1
    ticket = None
    mode = config.build_limits.mode
    command = build_policy.classify(tool_name, argv) if mode != "off" else None
    limited = command and mode == "enforce" and env_source.get("BUILD_CACHE_LIMITS") != "off"
    try:
        if command and mode == "observe":
            print(f"build-cache: observed {tool_name} {command}", file=sys.stderr)
        if limited:
            ticket = build_queue.acquire(config, tool_name, command, env_source.get(build_queue.TOKEN))
        lock_fd = _lock_shared(config, family)
        _touch_markers(config, family)
        child_env = dict(env_source)
        for key in managed_environment_keys(config.state_dir) - config.environment.keys():
            if key not in ("HOME", "CODEX_HOME", "BASH_ENV"):
                child_env.pop(key, None)
        child_env.update(config.environment)
        if mcp_cache is not None:
            child_env.pop("NPM_CONFIG_CACHE", None)
            child_env["npm_config_cache"] = mcp_cache
        # Configuration must not reset the inherited recursion guard.
        child_env[DEPTH_ENV] = str(depth)
        for protected in ("HOME", "CODEX_HOME"):
            if protected in env_source:
                child_env[protected] = env_source[protected]
            else:
                child_env.pop(protected, None)
        if limited:
            build_policy.tune(tool_name, child_env, config.build_limits)
            if family == "rust" and build_scope.server_state(child_env) == "outside":
                print("build-cache: sccache server outside CPU quota", file=sys.stderr)
            if ticket:
                child_env[build_queue.TOKEN] = ticket.key
        code = _run_child(executable, tool_name, argv, child_env, lock_fd=lock_fd, ticket=ticket)
    except TimeoutError as exc:
        print(f"build-cache launcher: {exc}", file=sys.stderr)
        return 75
    except KeyboardInterrupt:
        return 130
    except (OSError, RuntimeError) as exc:
        print(f"build-cache launcher: {exc}", file=sys.stderr)
    finally:
        if lock_fd >= 0:
            try:
                _touch_markers(config, family)
            except OSError as exc:
                print(f"build-cache launcher: cannot update last-use marker: {exc}", file=sys.stderr)
            # Closing our lease does not unlock a descriptor inherited by a
            # still-running child if this launcher was forcibly terminated.
            os.close(lock_fd)
        if ticket:
            ticket.close()
    return code


def main() -> int:
    # The wrapper name is the requested executable. No flags are consumed here.
    tool_name = Path(sys.argv[0]).name
    return launch(tool_name, sys.argv[1:])


if __name__ == "__main__":
    raise SystemExit(main())
