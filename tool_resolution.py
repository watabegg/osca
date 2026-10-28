#!/usr/bin/env python3
"""Resolve wrapped commands without losing mise or proxy-command semantics."""

from __future__ import annotations

import os
import re
import stat
import subprocess
from pathlib import Path


LOOKUP_TIMEOUT = 10.0
_TRUE_VALUES = {"1", "true", "yes", "on"}
_FALSE_VALUES = {"0", "false", "no", "off"}


class ToolResolutionError(RuntimeError):
    """A command lookup failed or its configuration does not allow fallback."""


def _absolute(path: str | os.PathLike[str]) -> str:
    return os.path.abspath(os.fspath(path))


def _realpath(path: str | os.PathLike[str]) -> str:
    try:
        return os.path.normcase(os.path.realpath(os.fspath(path)))
    except (OSError, ValueError) as exc:
        raise ToolResolutionError(f"cannot resolve path {path}: {exc}") from exc


def is_mise_binary(path: str | os.PathLike[str]) -> bool:
    """Recognize mise by its resolved executable name, independent of its directory."""
    unresolved = Path(path)
    return unresolved.name == "mise" or Path(_realpath(path)).name == "mise"


def is_dispatcher_path(
    path: str | os.PathLike[str],
    *,
    wrapper_dir: Path | None = None,
    launcher_path: Path | None = None,
) -> bool:
    """Return whether a path resolves to mise or this installation's launcher."""
    resolved = _realpath(path)
    if is_mise_binary(path):
        return True
    if launcher_path is not None and resolved == _realpath(launcher_path):
        return True
    if wrapper_dir is not None:
        wrappers = _realpath(wrapper_dir)
        try:
            if os.path.commonpath((resolved, wrappers)) == wrappers:
                return True
        except ValueError:
            pass
    return False


def _candidate_exists(candidate: str) -> bool:
    try:
        metadata = os.stat(candidate)
    except (FileNotFoundError, NotADirectoryError):
        return False
    except (OSError, ValueError) as exc:
        raise ToolResolutionError(f"cannot inspect executable {candidate}: {exc}") from exc
    if not stat.S_ISREG(metadata.st_mode):
        return False
    try:
        return os.access(candidate, os.X_OK)
    except OSError as exc:
        raise ToolResolutionError(f"cannot check executable {candidate}: {exc}") from exc


def _is_inactive_mise_message(output: str, tool_name: str) -> bool:
    expected = re.compile(
        rf"No version is set for shim:\s*['\"]?{re.escape(tool_name)}['\"]?\s*$"
    )
    current_mise = re.compile(
        rf"mise ERROR {re.escape(tool_name)} is a mise bin however it is not currently active\."
        rf"(?:\s+Use `?mise use`? to activate it in this directory\.)?\s*$"
    )
    return any(
        expected.search(line.strip()) or current_mise.fullmatch(line.strip())
        for line in output.splitlines()
    )


def _run_mise(
    mise_binary: str,
    args: list[str],
    *,
    env: dict[str, str],
    tool_name: str,
) -> subprocess.CompletedProcess[str]:
    try:
        return subprocess.run(
            [mise_binary, *args],
            env=env,
            capture_output=True,
            text=True,
            errors="replace",
            timeout=LOOKUP_TIMEOUT,
            check=False,
        )
    except subprocess.TimeoutExpired as exc:
        raise ToolResolutionError(
            f"mise lookup for {tool_name} timed out after {LOOKUP_TIMEOUT:g}s"
        ) from exc
    except (OSError, subprocess.SubprocessError, ValueError) as exc:
        raise ToolResolutionError(f"cannot query mise for {tool_name}: {exc}") from exc


def _system_fallback_allowed(
    mise_binary: str,
    *,
    env: dict[str, str],
    tool_name: str,
) -> bool:
    override = env.get("MISE_NOT_FOUND_SYSTEM_FALLBACK")
    if override is not None:
        value = override.strip().lower()
        if value in _TRUE_VALUES:
            return True
        if value in _FALSE_VALUES:
            return False
        raise ToolResolutionError(
            f"mise has invalid MISE_NOT_FOUND_SYSTEM_FALLBACK value {override!r}"
        )

    result = _run_mise(
        mise_binary,
        ["settings", "get", "not_found_system_fallback"],
        env=env,
        tool_name=tool_name,
    )
    if result.returncode != 0:
        detail = (result.stderr or result.stdout).strip()
        raise ToolResolutionError(
            f"cannot determine mise system-fallback setting for {tool_name}"
            + (f": {detail}" if detail else "")
        )
    value = result.stdout.strip().lower()
    if value in _TRUE_VALUES:
        return True
    if value in _FALSE_VALUES:
        return False
    raise ToolResolutionError(
        f"mise returned an invalid system-fallback setting for {tool_name}: "
        f"{result.stdout.strip()!r}"
    )


def _path_without_wrappers(
    path_value: str,
    *,
    tool_name: str,
    wrapper_real: str,
    launcher_real: str,
) -> str:
    kept: list[str] = []
    for raw_dir in path_value.split(os.pathsep):
        directory = raw_dir or os.curdir
        absolute_dir = _absolute(directory)
        if _realpath(absolute_dir) == wrapper_real:
            continue
        candidate = os.path.join(absolute_dir, tool_name)
        if _candidate_exists(candidate) and _realpath(candidate) == launcher_real:
            continue
        kept.append(raw_dir)
    return os.pathsep.join(kept)


def _resolve_mise_shim(
    tool_name: str,
    mise_binary: str,
    *,
    path_value: str,
    env: dict[str, str],
    wrapper_real: str,
    launcher_real: str,
) -> str | None:
    lookup_env = dict(env)
    lookup_env["PATH"] = _path_without_wrappers(
        path_value,
        tool_name=tool_name,
        wrapper_real=wrapper_real,
        launcher_real=launcher_real,
    )
    result = _run_mise(mise_binary, ["which", tool_name], env=lookup_env,
                       tool_name=tool_name)
    if result.returncode == 0:
        output = result.stdout.strip()
        if not output or "\n" in output or "\r" in output:
            raise ToolResolutionError(
                f"mise returned an invalid executable path for {tool_name}: {output!r}"
            )
        if not os.path.isabs(output):
            raise ToolResolutionError(
                f"mise returned a non-absolute executable path for {tool_name}: {output!r}"
            )
        executable = _absolute(output)
        if not _candidate_exists(executable):
            raise ToolResolutionError(
                f"mise selected a missing or non-executable {tool_name}: {executable}"
            )
        if is_dispatcher_path(executable, launcher_path=Path(launcher_real)):
            raise ToolResolutionError(
                f"mise selected a dispatcher instead of {tool_name}: {executable}"
            )
        return executable

    detail = "\n".join(part for part in (result.stdout.strip(), result.stderr.strip()) if part)
    if not _is_inactive_mise_message(detail, tool_name):
        raise ToolResolutionError(
            f"mise could not resolve {tool_name}"
            + (f": {detail}" if detail else f" (exit {result.returncode})")
        )
    if not _system_fallback_allowed(mise_binary, env=lookup_env, tool_name=tool_name):
        raise ToolResolutionError(
            f"mise has system fallback disabled for {tool_name}; refusing a different executable"
        )
    return None


def resolve_tool(
    tool_name: str,
    *,
    wrapper_dir: Path,
    environ: dict[str, str],
    launcher_path: Path | None = None,
) -> str | None:
    """Return the first usable absolute executable path, or ``None`` if absent.

    Mise shims are queried directly so an active selection remains authoritative.
    A system command is considered only when mise reports that no version is
    selected and the effective `not_found_system_fallback` setting allows it.
    """
    if (not isinstance(tool_name, str) or not tool_name or tool_name in (".", "..")
            or os.path.basename(tool_name) != tool_name or "\0" in tool_name):
        raise ToolResolutionError(f"invalid command name: {tool_name!r}")

    path_value = environ.get("PATH", os.defpath)
    wrapper_real = _realpath(wrapper_dir)
    if launcher_path is None:
        launcher_path = Path(__file__).with_name("launcher.py")
    launcher_real = _realpath(launcher_path)

    for raw_dir in path_value.split(os.pathsep):
        directory = raw_dir or os.curdir
        absolute_dir = _absolute(directory)
        if _realpath(absolute_dir) == wrapper_real:
            continue
        candidate = os.path.join(absolute_dir, tool_name)
        if not _candidate_exists(candidate):
            continue
        candidate_real = _realpath(candidate)
        if candidate_real == launcher_real:
            continue

        # On Unix, mise shims are symlinks to the mise executable. Checking the
        # resolved binary name also handles aliases to a differently named shim
        # directory and shims stored outside a directory literally named shims.
        if tool_name != "mise" and Path(candidate_real).name == "mise":
            selected = _resolve_mise_shim(
                tool_name,
                candidate_real,
                path_value=path_value,
                env=dict(environ),
                wrapper_real=wrapper_real,
                launcher_real=launcher_real,
            )
            if selected is not None:
                return selected
            continue

        return candidate
    return None
