#!/usr/bin/env python3
"""Inspect and safely prune disposable build caches described by config.json."""

from __future__ import annotations

import argparse
import ctypes
import errno
import fcntl
import json
import math
import os
import re
import stat
import sys
import time
import uuid
from collections import defaultdict
from dataclasses import dataclass, replace
from pathlib import Path, PurePosixPath
from typing import Any

from build_policy import Limits


DEFAULT_CONFIG = Path.home() / ".config/build-cache/config.json"
GO_CACHE_FILE = re.compile(r"^[0-9a-fA-F]{64}-[ad]$")
FAMILY_NAME = re.compile(r"^[A-Za-z0-9_.-]+$")
TOOL_NAME = re.compile(r"^[A-Za-z0-9_.+-]+$")
O_NOFOLLOW = getattr(os, "O_NOFOLLOW", 0)
DIR_FLAGS = os.O_RDONLY | getattr(os, "O_DIRECTORY", 0) | O_NOFOLLOW | getattr(os, "O_CLOEXEC", 0)
NATIVE_TIMEOUT = 60.0
LOW_SPACE_GO_HOURS = 6


class ConfigError(ValueError):
    pass


@dataclass(frozen=True)
class Entry:
    name: str
    relative: str
    parts: tuple[str, ...]
    family: str
    kind: str
    stop_sccache: bool = False
    depth: int = 1


@dataclass
class Config:
    path: Path
    root: Path
    state_dir: Path
    bin_dir: Path
    retention_days: float
    max_bytes: int
    min_age_hours: float
    low_space_threshold_bytes: int
    environment: dict[str, str]
    tools: dict[str, str]
    entries: list[Entry]
    real_sccache: Path
    real_uv: Path
    build_limits: Limits = Limits()


@dataclass
class Unit:
    entry: Entry
    parts: tuple[str, ...]
    identity: tuple[int, int]
    inodes: dict[tuple[int, int], int]
    last_use: float
    fingerprint: tuple[tuple[Any, ...], ...]
    env_excluded: bool = False

    @property
    def path(self) -> str:
        return "/".join(self.parts)


def _is_env_name(name: str) -> bool:
    return name == ".env" or name.startswith(".env.")


def _absolute_path(value: Any, key: str) -> Path:
    if not isinstance(value, str) or not value or "\0" in value:
        raise ConfigError(f"{key} must be an absolute path")
    path = Path(value)
    if not path.is_absolute():
        raise ConfigError(f"{key} must be an absolute path")
    return Path(os.path.normpath(path))


def load_config(path: Path | str = DEFAULT_CONFIG, *, data: dict[str, Any] | None = None) -> Config:
    path = Path(path)
    if data is None:
        try:
            raw = json.loads(path.read_text(encoding="utf-8"))
        except (OSError, json.JSONDecodeError, UnicodeError) as exc:
            raise ConfigError(f"cannot read config {path}: {exc}") from exc
    else:
        raw = data
    if not isinstance(raw, dict):
        raise ConfigError("config must be a JSON object")
    unknown = set(raw) - {"root", "state_dir", "bin_dir", "real_sccache", "real_uv",
                          "retention_days", "max_bytes", "min_age_hours", "environment",
                          "tools", "entries", "low_space_threshold_bytes", "build_limits"}
    if unknown:
        raise ConfigError(f"unknown config keys: {', '.join(sorted(unknown))}")

    root = _absolute_path(raw.get("root"), "root")
    state_dir = _absolute_path(raw.get("state_dir"), "state_dir")
    bin_dir = _absolute_path(raw.get("bin_dir"), "bin_dir")
    real_sccache = _absolute_path(raw.get("real_sccache"), "real_sccache")
    real_uv = _absolute_path(raw.get("real_uv"), "real_uv")

    def number(name: str, *, integer: bool = False) -> float | int:
        value = raw.get(name)
        if isinstance(value, bool) or not isinstance(value, (int, float)):
            raise ConfigError(f"{name} must be a number")
        if not math.isfinite(value) or value < 0 or (integer and not isinstance(value, int)):
            raise ConfigError(f"{name} must be a nonnegative {'integer' if integer else 'number'}")
        return value

    environment = raw.get("environment")
    if not isinstance(environment, dict) or any(
        not isinstance(key, str) or not re.fullmatch(r"[A-Za-z_][A-Za-z0-9_]*", key)
        or not isinstance(value, str) or "\0" in value
        for key, value in environment.items()
    ):
        raise ConfigError("environment must map variable names to string values")
    if {"HOME", "CODEX_HOME", "BUILD_CACHE_LAUNCH_DEPTH"} & environment.keys():
        raise ConfigError("environment cannot override HOME, CODEX_HOME or launcher depth")

    tools = raw.get("tools")
    if not isinstance(tools, dict):
        raise ConfigError("tools must map invoked command names to families")
    for command, family in tools.items():
        if (not isinstance(command, str) or not TOOL_NAME.fullmatch(command) or command in (".", "..")
                or not isinstance(family, str) or not FAMILY_NAME.fullmatch(family)
                or family in (".", "..")):
            raise ConfigError("tools must contain simple command names and family names")

    raw_entries = raw.get("entries")
    if not isinstance(raw_entries, list):
        raise ConfigError("entries must be a list")
    entries: list[Entry] = []
    names: set[str] = set()
    for item in raw_entries:
        if not isinstance(item, dict):
            raise ConfigError("each entry must be an object")
        unknown = set(item) - {"name", "relative", "family", "kind", "stop_sccache", "depth"}
        if unknown:
            raise ConfigError(f"unknown entry keys: {', '.join(sorted(unknown))}")
        name, relative = item.get("name"), item.get("relative")
        family, kind = item.get("family"), item.get("kind")
        if not isinstance(name, str) or not TOOL_NAME.fullmatch(name) or name in (".", "..") or name in names:
            raise ConfigError("entry names must be unique simple names")
        if not isinstance(relative, str) or not relative or "\0" in relative:
            raise ConfigError(f"entry {name}: relative must be a nonempty relative path")
        posix = PurePosixPath(relative)
        if posix.is_absolute() or any(part in ("", ".", "..") for part in relative.split("/")):
            raise ConfigError(f"entry {name}: relative path must stay below root")
        if (not isinstance(family, str) or not FAMILY_NAME.fullmatch(family)
                or family in (".", "..")):
            raise ConfigError(f"entry {name}: invalid family")
        if kind not in ("go", "children", "tree", "uv"):
            raise ConfigError(f"entry {name}: kind must be go, children, tree, or uv")
        stop = item.get("stop_sccache", False)
        if not isinstance(stop, bool):
            raise ConfigError(f"entry {name}: stop_sccache must be boolean")
        if stop and (kind != "tree" or family != "rust"):
            raise ConfigError(f"entry {name}: stop_sccache requires a rust tree entry")
        depth = item.get("depth", 1)
        if isinstance(depth, bool) or not isinstance(depth, int) or depth < 1 or depth > 8:
            raise ConfigError(f"entry {name}: depth must be an integer from 1 to 8")
        if depth != 1 and kind != "children":
            raise ConfigError(f"entry {name}: depth is valid only for children entries")
        names.add(name)
        entries.append(Entry(name, relative, tuple(relative.split("/")), family, kind, stop, depth))

    # Overlapping configured roots can make a single file look like multiple
    # independently deletable units. Reject that ambiguity before scanning.
    for i, left in enumerate(entries):
        for right in entries[i + 1:]:
            common = min(len(left.parts), len(right.parts))
            if left.parts[:common] == right.parts[:common]:
                raise ConfigError(f"entries {left.name} and {right.name} overlap")

    # A typo must not turn the cleaner into a home/configuration remover.
    # Dedicated roots outside ~/.cache remain supported (including test roots).
    resolved_root = root.resolve()
    home = Path.home().resolve()
    broad_roots = {Path(p) for p in ("/", "/home", "/root", "/tmp", "/var", "/var/tmp",
                                     "/usr", "/etc", "/opt", "/run", "/mnt", "/media")}
    if resolved_root in broad_roots or resolved_root == home or resolved_root in home.parents:
        raise ConfigError("root must be a dedicated cache directory, not a system/home directory")
    protected = {"state_dir": state_dir, "bin_dir": bin_dir, "config": path.absolute(),
                 "real_uv": real_uv, "real_sccache": real_sccache,
                 "implementation": Path(__file__).resolve().parent}
    for key, protected_path in protected.items():
        if protected_path.resolve().is_relative_to(resolved_root):
            raise ConfigError(f"{key} must be outside the cache root")
    for entry in entries:
        target = (root / entry.relative).resolve()
        if not target.is_relative_to(resolved_root) or target == resolved_root:
            raise ConfigError(f"entry {entry.name}: resolved path must stay below root")
        for key, protected_path in protected.items():
            if protected_path.resolve().is_relative_to(target):
                raise ConfigError(f"entry {entry.name} overlaps {key}")

    try:
        limits = Limits.parse(raw.get("build_limits", {}))
    except ValueError as exc:
        raise ConfigError(str(exc)) from exc
    return Config(
        build_limits=limits,
        path=path, root=root, state_dir=state_dir, bin_dir=bin_dir,
        retention_days=float(number("retention_days")),
        max_bytes=int(number("max_bytes", integer=True)),
        min_age_hours=float(number("min_age_hours")),
        low_space_threshold_bytes=(int(number("low_space_threshold_bytes", integer=True))
                                   if "low_space_threshold_bytes" in raw else 0),
        environment=dict(environment), tools=dict(tools), entries=entries,
        real_sccache=real_sccache, real_uv=real_uv,
    )


def open_absolute_dir_nofollow(path: Path) -> int:
    """Open an absolute directory one component at a time, rejecting symlinks."""
    if not path.is_absolute():
        raise OSError(errno.EINVAL, "expected absolute path", str(path))
    fd = os.open("/", DIR_FLAGS)
    try:
        for component in path.parts[1:]:
            if component in ("", ".", ".."):
                continue
            next_fd = os.open(component, DIR_FLAGS, dir_fd=fd)
            os.close(fd)
            fd = next_fd
        return fd
    except Exception:
        os.close(fd)
        raise


def open_dir_chain(root_fd: int, parts: tuple[str, ...]) -> int:
    fd = os.dup(root_fd)
    try:
        for component in parts:
            next_fd = os.open(component, DIR_FLAGS, dir_fd=fd)
            os.close(fd)
            fd = next_fd
        return fd
    except Exception:
        os.close(fd)
        raise


def stat_at(parent_fd: int, name: str) -> os.stat_result:
    return os.stat(name, dir_fd=parent_fd, follow_symlinks=False)


def inode_key(st: os.stat_result) -> tuple[int, int]:
    return st.st_dev, st.st_ino


def allocated_bytes(st: os.stat_result) -> int:
    return int(getattr(st, "st_blocks", 0)) * 512


def _record(st: os.stat_result, relative: str) -> tuple[Any, ...]:
    is_dir = stat.S_ISDIR(st.st_mode)
    return (relative, st.st_dev, st.st_ino, st.st_mode, st.st_size,
            st.st_mtime_ns, 0 if is_dir else st.st_atime_ns, allocated_bytes(st))


def _marker_time(config: Config, entry: Entry) -> float | None:
    marker = config.state_dir / "last-use" / entry.name
    try:
        st = marker.lstat()
    except FileNotFoundError:
        return None
    if not stat.S_ISREG(st.st_mode):
        raise OSError(errno.EINVAL, "last-use marker is not a regular file", str(marker))
    return st.st_mtime


def _walk_unit(root_fd: int, entry: Entry, parts: tuple[str, ...], *, include_root: bool,
               root_stat: os.stat_result) -> Unit:
    inodes: dict[tuple[int, int], int] = {}
    records: list[tuple[Any, ...]] = []
    last_use = 0.0
    env_excluded = any(_is_env_name(component) for component in parts)

    def add(st: os.stat_result, relative: str, *, count_size: bool) -> None:
        nonlocal last_use
        records.append(_record(st, relative))
        if count_size:
            inodes[inode_key(st)] = allocated_bytes(st)
        last_use = max(last_use, st.st_mtime)
        if not stat.S_ISDIR(st.st_mode):
            last_use = max(last_use, st.st_atime)

    if include_root:
        add(root_stat, ".", count_size=True)
    else:
        records.append(_record(root_stat, "."))
        last_use = max(last_use, root_stat.st_mtime)

    def visit(fd: int, prefix: tuple[str, ...]) -> None:
        nonlocal env_excluded
        with os.scandir(fd) as scan:
            children = sorted(scan, key=lambda item: item.name)
        for child in children:
            name = child.name
            if _is_env_name(name):
                env_excluded = True
                continue
            st = child.stat(follow_symlinks=False)
            rel = "/".join(prefix + (name,))
            add(st, rel, count_size=True)
            if stat.S_ISDIR(st.st_mode):
                child_fd = os.open(name, DIR_FLAGS, dir_fd=fd)
                try:
                    visit(child_fd, prefix + (name,))
                finally:
                    os.close(child_fd)

    unit_fd = open_dir_chain(root_fd, parts)
    try:
        opened_stat = os.fstat(unit_fd)
        if inode_key(opened_stat) != inode_key(root_stat):
            raise OSError(errno.ESTALE, "cache unit changed while scanning", "/".join(parts))
        visit(unit_fd, ())
    finally:
        os.close(unit_fd)
    return Unit(entry, parts, inode_key(root_stat), inodes, last_use,
                tuple(sorted(records)), env_excluded)


def _find_units(config: Config, root_fd: int) -> tuple[list[Unit], list[dict[str, Any]], list[str]]:
    units: list[Unit] = []
    entry_stats: list[dict[str, Any]] = []
    errors: list[str] = []
    for entry in config.entries:
        entry_inode_sizes: dict[tuple[int, int], int] = {}
        if any(_is_env_name(part) for part in entry.parts):
            entry_stats.append({"name": entry.name, "family": entry.family,
                                "kind": entry.kind, "bytes": 0})
            continue
        try:
            entry_fd = open_dir_chain(root_fd, entry.parts)
            entry_st = os.fstat(entry_fd)
        except FileNotFoundError:
            entry_stats.append({"name": entry.name, "family": entry.family,
                                "kind": entry.kind, "bytes": 0})
            continue
        except OSError as exc:
            if exc.errno in (errno.ENOENT, errno.ENOTDIR):
                entry_stats.append({"name": entry.name, "family": entry.family,
                                    "kind": entry.kind, "bytes": 0})
                continue
            errors.append(f"{entry.name}: cannot scan entry: {exc}")
            entry_stats.append({"name": entry.name, "family": entry.family,
                                "kind": entry.kind, "bytes": 0})
            continue
        try:
            if entry.kind == "go":
                try:
                    with os.scandir(entry_fd) as scan:
                        shard_dirs = sorted(scan, key=lambda item: item.name)
                except OSError as exc:
                    errors.append(f"{entry.name}: cannot list Go cache: {exc}")
                    shard_dirs = []
                for shard in shard_dirs:
                    if not re.fullmatch(r"[0-9a-fA-F]{2}", shard.name):
                        continue
                    try:
                        shard_st = shard.stat(follow_symlinks=False)
                        if not stat.S_ISDIR(shard_st.st_mode):
                            continue
                        shard_fd = os.open(shard.name, DIR_FLAGS, dir_fd=entry_fd)
                    except OSError as exc:
                        if exc.errno not in (errno.ENOENT, errno.ELOOP, errno.ENOTDIR):
                            errors.append(f"{entry.name}/{shard.name}: {exc}")
                        continue
                    try:
                        with os.scandir(shard_fd) as scan:
                            shard_files = sorted(scan, key=lambda child: child.name)
                        for item in shard_files:
                            if not GO_CACHE_FILE.fullmatch(item.name):
                                continue
                            try:
                                st = item.stat(follow_symlinks=False)
                            except FileNotFoundError:
                                continue
                            except OSError as exc:
                                errors.append(f"{entry.name}/{shard.name}/{item.name}: {exc}")
                                continue
                            rel = entry.parts + (shard.name, item.name)
                            if stat.S_ISDIR(st.st_mode) and item.name.endswith("-d"):
                                # Go stores cached executables inside digest directories.
                                # Use the same capture and revalidation as other directory units.
                                try:
                                    unit = _walk_unit(root_fd, replace(entry, kind="children"), rel,
                                                      include_root=True, root_stat=st)
                                except FileNotFoundError:
                                    continue
                                units.append(unit)
                                entry_inode_sizes.update(unit.inodes)
                                continue
                            if not stat.S_ISREG(st.st_mode):
                                continue
                            unit = Unit(entry, rel, inode_key(st), {inode_key(st): allocated_bytes(st)},
                                        st.st_mtime, ((".", st.st_dev, st.st_ino, st.st_mode,
                                                      st.st_size, st.st_mtime_ns, 0,
                                                      allocated_bytes(st)),))
                            units.append(unit)
                            entry_inode_sizes.update(unit.inodes)
                    finally:
                        os.close(shard_fd)
            elif entry.kind == "children":
                def collect_children(parent_fd: int, prefix: tuple[str, ...], remaining: int) -> None:
                    with os.scandir(parent_fd) as scan:
                        children = sorted(scan, key=lambda item: item.name)
                    for child in children:
                        if _is_env_name(child.name):
                            continue
                        try:
                            st = child.stat(follow_symlinks=False)
                        except FileNotFoundError:
                            continue
                        except OSError as exc:
                            errors.append(f"{entry.name}/{child.name}: {exc}")
                            continue
                        if (not stat.S_ISDIR(st.st_mode)
                                or child.name.startswith(".build-cache-clean-")):
                            continue
                        parts = prefix + (child.name,)
                        if remaining > 1:
                            try:
                                child_fd = os.open(child.name, DIR_FLAGS, dir_fd=parent_fd)
                                try:
                                    collect_children(child_fd, parts, remaining - 1)
                                finally:
                                    os.close(child_fd)
                            except OSError as exc:
                                errors.append(f"{entry.name}/{child.name}: {exc}")
                            continue
                        try:
                            unit = _walk_unit(root_fd, entry, parts, include_root=True, root_stat=st)
                        except FileNotFoundError:
                            # A concurrent build can finish and remove its temporary tree.
                            continue
                        except OSError as exc:
                            errors.append(f"{entry.name}/{child.name}: {exc}")
                            continue
                        units.append(unit)
                        entry_inode_sizes.update(unit.inodes)

                collect_children(entry_fd, entry.parts, entry.depth)
            else:  # tree and uv are single whole-tree units
                unit = _walk_unit(root_fd, entry, entry.parts, include_root=False, root_stat=entry_st)
                if any(_is_env_name(part) for part in entry.parts):
                    unit.env_excluded = True
                marker = _marker_time(config, entry)
                if marker is not None:
                    unit.last_use = max(unit.last_use, marker)
                units.append(unit)
                entry_inode_sizes.update(unit.inodes)
        except OSError as exc:
            errors.append(f"{entry.name}: cannot scan: {exc}")
        finally:
            os.close(entry_fd)
        entry_stats.append({"name": entry.name, "family": entry.family,
                            "kind": entry.kind, "bytes": sum(entry_inode_sizes.values())})
    return units, entry_stats, errors


def _total_bytes(units: list[Unit]) -> int:
    unique: dict[tuple[int, int], int] = {}
    for unit in units:
        unique.update(unit.inodes)
    return sum(unique.values())


def _family_lock(config: Config, family: str, mode: int, *, nonblocking: bool) -> int | None:
    lock_dir = config.state_dir / "locks"
    lock_dir.mkdir(parents=True, exist_ok=True)
    path = lock_dir / f"{family}.lock"
    flags = os.O_CREAT | os.O_RDWR | getattr(os, "O_CLOEXEC", 0) | O_NOFOLLOW
    fd = os.open(path, flags, 0o600)
    try:
        flags = mode | (fcntl.LOCK_NB if nonblocking else 0)
        try:
            fcntl.flock(fd, flags)
        except BlockingIOError:
            os.close(fd)
            return None
        return fd
    except Exception:
        os.close(fd)
        raise


def _busy_processes(family: str) -> list[int]:
    names = {"go": {"go", "compile", "link"}, "rust": {"cargo", "rustc"}}
    expected = names.get(family, set())
    if not expected or not Path("/proc").is_dir():
        return []
    own_uid = os.getuid()
    found: list[int] = []
    for item in Path("/proc").iterdir():
        if not item.name.isdigit() or int(item.name) == os.getpid():
            continue
        try:
            if item.stat().st_uid != own_uid:
                continue
            comm = (item / "comm").read_text(errors="replace").strip()
            exe = Path(os.readlink(item / "exe")).name
            if comm in expected or exe in expected:
                found.append(int(item.name))
        except (OSError, PermissionError):
            continue
    return found


def _unit_current(root_fd: int, unit: Unit, config: Config) -> Unit | None:
    entry = unit.entry
    if entry.kind == "go":
        parent_fd = open_dir_chain(root_fd, unit.parts[:-1])
        try:
            st = stat_at(parent_fd, unit.parts[-1])
        finally:
            os.close(parent_fd)
        if not stat.S_ISREG(st.st_mode):
            return None
        return Unit(entry, unit.parts, inode_key(st), {inode_key(st): allocated_bytes(st)}, st.st_mtime,
                    ((".", st.st_dev, st.st_ino, st.st_mode, st.st_size,
                      st.st_mtime_ns, 0, allocated_bytes(st)),))
    if entry.kind == "children":
        parent_fd = open_dir_chain(root_fd, unit.parts[:-1])
        try:
            st = stat_at(parent_fd, unit.parts[-1])
        finally:
            os.close(parent_fd)
        if not stat.S_ISDIR(st.st_mode):
            return None
        current = _walk_unit(root_fd, entry, unit.parts, include_root=True, root_stat=st)
    else:
        parent_fd = open_dir_chain(root_fd, unit.parts[:-1])
        try:
            st = stat_at(parent_fd, unit.parts[-1])
        finally:
            os.close(parent_fd)
        if not stat.S_ISDIR(st.st_mode):
            return None
        current = _walk_unit(root_fd, entry, unit.parts, include_root=False, root_stat=st)
        if any(_is_env_name(part) for part in unit.parts):
            current.env_excluded = True
        marker = _marker_time(config, entry)
        if marker is not None:
            current.last_use = max(current.last_use, marker)
    return current


def _same_snapshot(old: Unit, current: Unit | None) -> bool:
    return (current is not None and current.identity == old.identity
            and current.fingerprint == old.fingerprint
            and current.last_use == old.last_use
            and current.env_excluded == old.env_excluded)


def _remove_at(parent_fd: int, name: str) -> None:
    if _is_env_name(name):
        raise OSError(errno.EPERM, "environment files are excluded from cleanup", name)
    st = stat_at(parent_fd, name)
    if stat.S_ISDIR(st.st_mode):
        child_fd = os.open(name, DIR_FLAGS, dir_fd=parent_fd)
        try:
            if inode_key(os.fstat(child_fd)) != inode_key(st):
                raise OSError(errno.ESTALE, "directory changed during removal", name)
            with os.scandir(child_fd) as scan:
                names = sorted(item.name for item in scan)
            for child_name in names:
                _remove_at(child_fd, child_name)
        finally:
            os.close(child_fd)
        os.rmdir(name, dir_fd=parent_fd)
    else:
        os.unlink(name, dir_fd=parent_fd)


def _remove_unit(root_fd: int, unit: Unit) -> None:
    if unit.entry.kind == "tree":
        tree_fd = open_dir_chain(root_fd, unit.parts)
        try:
            with os.scandir(tree_fd) as scan:
                names = sorted(item.name for item in scan)
            for name in names:
                _remove_at(tree_fd, name)
        finally:
            os.close(tree_fd)
        return
    if unit.entry.kind == "uv":
        raise RuntimeError("uv cache removal must use the native uv command")
    parent_fd = open_dir_chain(root_fd, unit.parts[:-1])
    try:
        _remove_at(parent_fd, unit.parts[-1])
    finally:
        os.close(parent_fd)


def _native_clean(config: Config, unit: Unit, *, directory_fd: int | None = None,
                  lock_fd: int | None = None) -> None:
    # Avoid re-reading the launcher registry once per Go object under the lock.
    if unit.entry.kind != "uv" and not unit.entry.stop_sccache:
        return
    from process_runner import run
    from install import managed_environment_keys

    env = os.environ.copy()
    for key in managed_environment_keys(config.state_dir) - config.environment.keys():
        if key not in ("HOME", "CODEX_HOME", "BASH_ENV"):
            env.pop(key, None)
    env.update(config.environment)
    inherited = tuple(fd for fd in (directory_fd, lock_fd) if fd is not None)
    if unit.entry.kind == "uv":
        if directory_fd is None:
            raise RuntimeError("native uv cleanup requires a pinned cache directory")
        cache_path = f"/proc/self/fd/{directory_fd}"
        command = [str(config.real_uv), "cache", "clean", "--cache-dir", str(cache_path)]
        result = run(command, env=env, text=True, capture_output=True,
                     pass_fds=inherited, timeout=NATIVE_TIMEOUT)
        if result.returncode < 0:
            raise CleanupCancelled(-result.returncode)
        if result.returncode:
            detail = (result.stderr or result.stdout).strip()
            raise RuntimeError(f"uv cache clean failed ({result.returncode}): {detail}")
    elif unit.entry.stop_sccache:
        stop_sccache(config, env, inherited)


def stop_sccache(config, env, inherited):
    """Caller holds the exclusive Rust family lock during cleanup or migration."""
    from process_runner import run
    result = run([str(config.real_sccache), "--stop-server"], env=env,
                 text=True, capture_output=True, pass_fds=inherited, timeout=NATIVE_TIMEOUT)
    if result.returncode < 0:
        raise CleanupCancelled(-result.returncode)
    if result.returncode:
        detail = f"{result.stdout}\n{result.stderr}".lower()
        not_running = ("not running" in detail or
                       ("couldn't connect to server" in detail and "connection refused" in detail))
        if not not_running:
            message = (result.stderr or result.stdout).strip()
            raise RuntimeError(f"sccache --stop-server failed ({result.returncode}): {message}")


class CleanupCancelled(BaseException):
    def __init__(self, signum: int):
        self.signum = signum


def _rename_noreplace(source_fd: int, source: str, target_fd: int, target: str) -> None:
    """Atomically move a captured object without overwriting a concurrent writer."""
    libc = ctypes.CDLL(None, use_errno=True)
    rename = libc.renameat2  # Ubuntu/Linux is the supported runtime.
    rename.argtypes = (ctypes.c_int, ctypes.c_char_p, ctypes.c_int, ctypes.c_char_p, ctypes.c_uint)
    rename.restype = ctypes.c_int
    if rename(source_fd, os.fsencode(source), target_fd, os.fsencode(target), 1) != 0:
        code = ctypes.get_errno()
        raise OSError(code, os.strerror(code), target)


def _delete_captured_unit(root_fd: int, unit: Unit, config: Config, lock_fd: int) -> bool:
    """Capture by rename, then validate identity before touching any contents.

    Cleaners operate only inside a private staging directory through pinned fds.
    The public cache path can be replaced without redirecting deletion. On a
    failed validation/clean, restore without clobbering a newly created cache.
    """
    parent_fd = open_dir_chain(root_fd, unit.parts[:-1])
    stage_name = ".build-cache-clean-" + uuid.uuid4().hex
    stage_fd = -1
    directory_fd = -1
    captured = False
    cleaned = False
    source = unit.parts[-1]
    try:
        os.mkdir(stage_name, mode=0o700, dir_fd=parent_fd)
        stage_fd = os.open(stage_name, DIR_FLAGS, dir_fd=parent_fd)
        _rename_noreplace(parent_fd, source, stage_fd, "item")
        captured = True
        local = replace(unit, parts=("item",))
        current = _unit_current(stage_fd, local, config)
        if not _same_snapshot(unit, current):
            return False
        if unit.entry.kind != "go":
            directory_fd = os.open("item", DIR_FLAGS, dir_fd=stage_fd)
            if inode_key(os.fstat(directory_fd)) != unit.identity:
                return False
        # Stop sccache before deleting its captured tree; uv uses the pinned fd.
        _native_clean(config, local, directory_fd=directory_fd, lock_fd=lock_fd)
        if unit.entry.kind != "uv":
            _remove_unit(stage_fd, local)
        cleaned = True
        return True
    finally:
        if directory_fd >= 0:
            os.close(directory_fd)
        try:
            if captured:
                try:
                    stat_at(stage_fd, "item")
                except FileNotFoundError:
                    pass
                else:
                    try:
                        _rename_noreplace(stage_fd, "item", parent_fd, source)
                    except FileExistsError:
                        if cleaned:
                            # Only native-clean metadata or the emptied tree remains.
                            _remove_at(stage_fd, "item")
                        else:
                            recovery = config.root.joinpath(*unit.parts[:-1], stage_name, "item")
                            raise RuntimeError(f"cache path was replaced; preserved captured data at {recovery}")
        finally:
            if stage_fd >= 0:
                os.close(stage_fd)
            try:
                os.rmdir(stage_name, dir_fd=parent_fd)
            except (FileNotFoundError, OSError):
                # Never recursively remove a failed capture/recovery directory.
                pass
            os.close(parent_fd)


def _output(result: dict[str, Any], as_json: bool) -> None:
    if as_json:
        print(json.dumps(result, sort_keys=False, separators=(",", ":")))
        return
    mode = result["mode"]
    print(f"Build cache {mode}: {_human_bytes(result['total_bytes'])} total")
    if "entries" in result:
        for entry in result["entries"]:
            print(f"  {entry['name']:<24} {_human_bytes(entry['bytes']):>20}  ({entry['kind']}, {entry['family']})")
    if "action_counts" in result:
        print(f"  {_human_bytes(result['planned_bytes'])} planned, "
              f"{_human_bytes(result['removed_bytes'])} removed")
    if result.get("actions"):
        if mode == "dry-run":
            print(f"  {len(result['actions'])} unit(s) planned; "
                  f"{_human_bytes(result['planned_bytes'])} planned")
        else:
            counts: dict[str, int] = defaultdict(int)
            for action in result["actions"]:
                counts[action["status"]] += 1
            print("  " + ", ".join(f"{count} {status}" for status, count in sorted(counts.items()))
                  + f"; {_human_bytes(result['removed_bytes'])} removed")
        for action in result["actions"]:
            print(f"  {action['status']:<16} {action['reason']:<7} "
                  f"{_human_bytes(action['bytes']):>20}  {action['path']}")
    if result.get("skipped_families"):
        print("  skipped families: " + ", ".join(result["skipped_families"]))
    if "policy" in result:
        policy = result["policy"]
        print(f"  policy: retention={policy['retention_days']} days, max={_human_bytes(policy['max_bytes'])}, "
              f"minimum age={policy['effective_min_age_hours']} hours")
        if policy["low_space"]:
            print(f"  low disk space: Go build minimum age for cap={LOW_SPACE_GO_HOURS} hours")
    for error in result.get("error", []):
        print(f"  error: {error}", file=sys.stderr)


def _human_bytes(value: int) -> str:
    gib = 1024 ** 3
    mib = 1024 ** 2
    if value >= gib:
        return f"{value:,} bytes ({value / gib:.2f} GiB)"
    if value >= mib:
        return f"{value:,} bytes ({value / mib:.2f} MiB)"
    return f"{value:,} bytes"


def _base_result(mode: str) -> dict[str, Any]:
    return {"mode": mode, "total_bytes": 0, "planned_bytes": 0, "removed_bytes": 0,
            "skipped_families": [], "remaining_bytes": 0, "actions": [], "error": []}


def _scan(config: Config) -> tuple[int, list[Unit], list[dict[str, Any]], list[str], int]:
    try:
        root_fd = open_absolute_dir_nofollow(config.root)
    except FileNotFoundError:
        empty_entries = [{"name": e.name, "family": e.family, "kind": e.kind, "bytes": 0}
                         for e in config.entries]
        return -1, [], empty_entries, [], 0
    except OSError as exc:
        raise RuntimeError(f"cache root is unavailable or contains a symlink: {exc}") from exc
    units, entries, errors = _find_units(config, root_fd)
    total = _total_bytes(units)
    return root_fd, units, entries, errors, total


def _policy(config: Config, root_fd: int, total: int) -> dict[str, Any]:
    low_space = False
    if root_fd >= 0 and config.low_space_threshold_bytes and total > config.max_bytes:
        fs = os.fstatvfs(root_fd)
        low_space = fs.f_bavail * fs.f_frsize < config.low_space_threshold_bytes
    return {"retention_days": config.retention_days, "max_bytes": config.max_bytes,
            "low_space_threshold_bytes": config.low_space_threshold_bytes,
            "low_space": low_space, "low_space_go_hours": LOW_SPACE_GO_HOURS,
            "min_age_hours": config.min_age_hours, "effective_min_age_hours": max(24.0, config.min_age_hours)}


def status(config: Config) -> tuple[dict[str, Any], int]:
    result = _base_result("status")
    root_fd = -1
    try:
        root_fd, units, entries, errors, total = _scan(config)
        result["policy"] = _policy(config, root_fd, total)
        result["entries"] = entries
        result["total_bytes"] = total
        result["remaining_bytes"] = total
        result["error"] = errors
        return result, 1 if errors else 0
    except (RuntimeError, OSError) as exc:
        result["error"] = [str(exc)]
        return result, 1
    finally:
        if root_fd >= 0:
            os.close(root_fd)


class _ReclaimTracker:
    """Incrementally estimate bytes freed when every managed hardlink is selected."""

    def __init__(self, units: list[Unit]):
        self.units = units
        self.owner_counts: dict[tuple[int, int], int] = defaultdict(int)
        self.inode_sizes: dict[tuple[int, int], int] = {}
        for unit in units:
            for inode, size in unit.inodes.items():
                self.owner_counts[inode] += 1
                self.inode_sizes[inode] = size
        self.selected_counts: dict[tuple[int, int], int] = defaultdict(int)
        self.reclaimable = 0

    def select(self, index: int) -> int:
        marginal = 0
        for inode in self.units[index].inodes:
            self.selected_counts[inode] += 1
            if self.selected_counts[inode] == self.owner_counts[inode]:
                size = self.inode_sizes[inode]
                self.reclaimable += size
                marginal += size
        return marginal


def _action_path(config: Config, unit: Unit) -> str:
    return str(config.root.joinpath(*unit.parts))


def clean(config: Config, *, apply: bool) -> tuple[dict[str, Any], int]:
    result = _base_result("apply" if apply else "dry-run")
    root_fd = -1
    try:
        root_fd, units, entries, scan_errors, total = _scan(config)
        result["policy"] = _policy(config, root_fd, total)
        result["entries"] = entries
        result["total_bytes"] = total
        result["remaining_bytes"] = total
        result["error"] = list(scan_errors)
        if root_fd < 0:
            result["error"] = scan_errors
            return result, 1 if scan_errors else 0

        families = sorted({entry.family for entry in config.entries})
        skipped: set[str] = set()
        for family in families:
            try:
                fd = _family_lock(config, family, fcntl.LOCK_EX, nonblocking=True)
            except OSError as exc:
                result["error"].append(f"cannot lock family {family}: {exc}")
                skipped.add(family)
                continue
            if fd is None:
                skipped.add(family)
            else:
                os.close(fd)

        for family in families:
            if family not in skipped and _busy_processes(family):
                skipped.add(family)

        result["skipped_families"] = sorted(skipped)
        eligible = [i for i, unit in enumerate(units)
                    if unit.entry.family not in skipped and not unit.env_excluded
                    and sum(unit.inodes.values()) > 0]
        now = time.time()
        min_cutoff = now - result["policy"]["effective_min_age_hours"] * 3600
        go_cutoff = now - LOW_SPACE_GO_HOURS * 3600
        go_build = {entry.name for entry in config.entries
                    if entry.kind == "go" and entry.family == "go"
                    and str(config.root / entry.relative) == config.environment.get("GOCACHE")}

        def cap_cutoff(unit: Unit) -> float:
            if result["policy"]["low_space"] and unit.entry.name in go_build:
                return go_cutoff
            return min_cutoff

        retention_cutoff = now - config.retention_days * 86400
        expired = [i for i in eligible if units[i].last_use < min_cutoff
                   and units[i].last_use < retention_cutoff]
        expired.sort(key=lambda i: (units[i].last_use, units[i].path))
        selected: set[int] = set()
        reasons: dict[int, str] = {}
        marginal_bytes: dict[int, int] = {}
        ordered: list[int] = []
        tracker = _ReclaimTracker(units)
        for index in expired:
            selected.add(index)
            reasons[index] = "expired"
            marginal_bytes[index] = tracker.select(index)
            ordered.append(index)
        for index in sorted((i for i in eligible
                             if i not in selected and units[i].last_use < cap_cutoff(units[i])),
                            key=lambda i: (units[i].last_use, units[i].path)):
            if total - tracker.reclaimable <= config.max_bytes:
                break
            selected.add(index)
            reasons[index] = "cap" if units[index].last_use < min_cutoff else "pressure"
            marginal_bytes[index] = tracker.select(index)
            ordered.append(index)
        planned = tracker.reclaimable
        result["planned_bytes"] = planned
        result["remaining_bytes"] = max(0, total - planned)
        for index in ordered:
            result["actions"].append({"name": units[index].entry.name,
                                      "path": _action_path(config, units[index]),
                                      "bytes": marginal_bytes[index],
                                      "reason": reasons[index], "status": "planned"})

        if apply and ordered:
            owner_counts = tracker.owner_counts
            removed_links: dict[tuple[int, int], int] = defaultdict(int)
            physically_freed: set[tuple[int, int]] = set()
            grouped: dict[str, list[tuple[dict[str, Any], int]]] = {}
            for action, index in zip(result["actions"], ordered):
                grouped.setdefault(units[index].entry.family, []).append((action, index))
            for family, batch in grouped.items():
                family_fd = _family_lock(config, family, fcntl.LOCK_EX, nonblocking=True)
                if family_fd is None:
                    skipped.add(family)
                    for action, _index in batch:
                        action.update(status="skipped-family", bytes=0)
                    continue
                try:
                    if _busy_processes(family):
                        skipped.add(family)
                    for action, index in batch:
                        unit = units[index]
                        if unit.entry.family in skipped:
                            action.update(status="skipped-family", bytes=0)
                            continue
                        try:
                            current = _unit_current(root_fd, unit, config)
                            cutoff = cap_cutoff(unit) if action["reason"] == "pressure" else min_cutoff
                            still_old = current is not None and current.last_use < cutoff
                            still_expired = still_old and current.last_use < retention_cutoff
                            if (not _same_snapshot(unit, current) or not still_old
                                    or (action["reason"] == "expired" and not still_expired)
                                    or (current is not None and current.env_excluded)):
                                action["status"] = "skipped-changed"
                                action["bytes"] = 0
                                continue
                            if not _delete_captured_unit(root_fd, unit, config, family_fd):
                                action["status"] = "skipped-changed"
                                action["bytes"] = 0
                                continue
                            actual = 0
                            for inode, size in unit.inodes.items():
                                removed_links[inode] += 1
                                if (removed_links[inode] == owner_counts[inode]
                                        and inode not in physically_freed):
                                    physically_freed.add(inode)
                                    actual += size
                            action["bytes"] = actual
                            action["status"] = "removed"
                            result["removed_bytes"] += action["bytes"]
                        except FileNotFoundError:
                            action["status"] = "skipped-changed"
                            action["bytes"] = 0
                        except Exception as exc:
                            action["status"] = "error"
                            action["bytes"] = 0
                            result["error"].append(f"{action['name']} {action['path']}: {exc}")
                finally:
                    # A native child's inherited lease remains valid if this
                    # process is killed. Never explicitly unlock that lease.
                    os.close(family_fd)
            result["skipped_families"] = sorted(skipped)
            try:
                final_units, final_entries, final_errors = _find_units(config, root_fd)
                result["entries"] = final_entries
                result["remaining_bytes"] = _total_bytes(final_units)
                result["error"].extend(final_errors)
            except OSError as exc:
                result["error"].append(f"cannot rescan cache root: {exc}")
        return result, 1 if result["error"] else 0
    except CleanupCancelled as exc:
        result["error"].append(f"cleanup cancelled by signal {exc.signum}")
        return result, 128 + exc.signum
    except RuntimeError as exc:
        result["error"].append(str(exc))
        return result, 1
    except OSError as exc:
        result["error"].append(str(exc))
        return result, 1
    finally:
        if root_fd >= 0:
            os.close(root_fd)


def _wait_for_go(config: Config, seconds: int) -> None:
    """Let scheduled cleanup catch an idle window without queueing ahead of builds."""
    if not any(entry.family == "go" for entry in config.entries):
        return
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        probe = _family_lock(config, "go", fcntl.LOCK_EX, nonblocking=True)
        if probe is not None:
            os.close(probe)
            if not _busy_processes("go"):
                return
        time.sleep(max(0, min(15, deadline - time.monotonic())))


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--config", default=str(DEFAULT_CONFIG), help="config JSON path")
    sub = parser.add_subparsers(dest="command", required=True)
    jobs_parser = sub.add_parser("jobs", help="show build slots and CPU quota")
    jobs_parser.add_argument("--json", action="store_true")
    status_parser = sub.add_parser("status", help="show managed cache usage")
    status_parser.add_argument("--json", action="store_true")
    clean_parser = sub.add_parser("clean", help="plan cache cleanup (dry-run by default)")
    clean_parser.add_argument("--apply", action="store_true", help="perform the planned cleanup")
    clean_parser.add_argument("--wait-for-go", type=int, default=0, metavar="SECONDS",
                              help="wait up to SECONDS for idle Go tools before scanning")
    clean_parser.add_argument("--summary", action="store_true", help="omit individual file paths")
    clean_parser.add_argument("--json", action="store_true")
    args = parser.parse_args(argv)
    mode = args.command if args.command in ("status", "jobs") else ("apply" if args.apply else "dry-run")
    try:
        config = load_config(args.config)
        if args.command == "jobs":
            from build_queue import snapshot, display
            data = snapshot(config)
            if args.json:
                print(json.dumps(data))
            else:
                display(data)
            return 0
        if args.command == "clean" and args.wait_for_go:
            _wait_for_go(config, args.wait_for_go)
        result, code = status(config) if args.command == "status" else clean(config, apply=args.apply)
        if args.command == "clean" and args.summary:
            counts: dict[str, int] = defaultdict(int)
            for action in result.pop("actions"):
                counts[action["status"]] += 1
            result["action_counts"] = dict(counts)
    except (ConfigError, OSError, ValueError) as exc:
        result = _base_result(mode)
        result["error"] = [str(exc)]
        code = 1
    _output(result, args.json)
    return code


if __name__ == "__main__":
    raise SystemExit(main())
