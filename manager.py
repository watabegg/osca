#!/usr/bin/env python3
"""Inspect and safely prune disposable build caches described by config.json."""

from __future__ import annotations

import argparse
import errno
import fcntl
import json
import math
import os
import re
import stat
import subprocess
import sys
import time
from collections import defaultdict
from dataclasses import dataclass
from pathlib import Path, PurePosixPath
from typing import Any


DEFAULT_CONFIG = Path.home() / ".config/build-cache/config.json"
GO_CACHE_FILE = re.compile(r"^[0-9a-fA-F]{64}-[ad]$")
FAMILY_NAME = re.compile(r"^[A-Za-z0-9_.-]+$")
TOOL_NAME = re.compile(r"^[A-Za-z0-9_.+-]+$")
O_NOFOLLOW = getattr(os, "O_NOFOLLOW", 0)
DIR_FLAGS = os.O_RDONLY | getattr(os, "O_DIRECTORY", 0) | O_NOFOLLOW | getattr(os, "O_CLOEXEC", 0)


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
    environment: dict[str, str]
    tools: dict[str, str]
    entries: list[Entry]
    real_sccache: Path
    real_uv: Path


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


def load_config(path: Path | str = DEFAULT_CONFIG) -> Config:
    path = Path(path)
    try:
        raw = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError, UnicodeError) as exc:
        raise ConfigError(f"cannot read config {path}: {exc}") from exc
    if not isinstance(raw, dict):
        raise ConfigError("config must be a JSON object")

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
        not isinstance(key, str) or not key or "=" in key or "\0" in key
        or not isinstance(value, str) or "\0" in value
        for key, value in environment.items()
    ):
        raise ConfigError("environment must map variable names to string values")

    tools = raw.get("tools")
    if not isinstance(tools, dict):
        raise ConfigError("tools must map invoked command names to families")
    for command, family in tools.items():
        if (not isinstance(command, str) or not TOOL_NAME.fullmatch(command) or command in (".", "..")
                or not isinstance(family, str) or not FAMILY_NAME.fullmatch(family)):
            raise ConfigError("tools must contain simple command names and family names")

    raw_entries = raw.get("entries")
    if not isinstance(raw_entries, list):
        raise ConfigError("entries must be a list")
    entries: list[Entry] = []
    names: set[str] = set()
    for item in raw_entries:
        if not isinstance(item, dict):
            raise ConfigError("each entry must be an object")
        name, relative = item.get("name"), item.get("relative")
        family, kind = item.get("family"), item.get("kind")
        if not isinstance(name, str) or not TOOL_NAME.fullmatch(name) or name in (".", "..") or name in names:
            raise ConfigError("entry names must be unique simple names")
        if not isinstance(relative, str) or not relative or "\0" in relative:
            raise ConfigError(f"entry {name}: relative must be a nonempty relative path")
        posix = PurePosixPath(relative)
        if posix.is_absolute() or any(part in ("", ".", "..") for part in relative.split("/")):
            raise ConfigError(f"entry {name}: relative path must stay below root")
        if not isinstance(family, str) or not FAMILY_NAME.fullmatch(family):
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

    return Config(
        path=path, root=root, state_dir=state_dir, bin_dir=bin_dir,
        retention_days=float(number("retention_days")),
        max_bytes=int(number("max_bytes", integer=True)),
        min_age_hours=float(number("min_age_hours")),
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
    except OSError:
        return None
    if not stat.S_ISREG(st.st_mode):
        return None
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
            st = child.stat(follow_symlinks=False)
            rel = "/".join(prefix + (name,))
            add(st, rel, count_size=True)
            if stat.S_ISDIR(st.st_mode) and not _is_env_name(name):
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
                            except OSError as exc:
                                errors.append(f"{entry.name}/{shard.name}/{item.name}: {exc}")
                                continue
                            if not stat.S_ISREG(st.st_mode):
                                continue
                            rel = entry.parts + (shard.name, item.name)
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
                        try:
                            st = child.stat(follow_symlinks=False)
                        except OSError as exc:
                            errors.append(f"{entry.name}/{child.name}: {exc}")
                            continue
                        if not stat.S_ISDIR(st.st_mode) or _is_env_name(child.name):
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
    st = stat_at(parent_fd, name)
    if stat.S_ISDIR(st.st_mode):
        child_fd = os.open(name, DIR_FLAGS, dir_fd=parent_fd)
        try:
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


def _native_clean(config: Config, unit: Unit) -> None:
    cache_path = config.root.joinpath(*unit.parts)
    env = os.environ.copy()
    env.update(config.environment)
    if unit.entry.kind == "uv":
        command = [str(config.real_uv), "cache", "clean", "--cache-dir", str(cache_path)]
        result = subprocess.run(command, env=env, text=True, stdout=subprocess.PIPE,
                                stderr=subprocess.PIPE, close_fds=True)
        if result.returncode:
            detail = (result.stderr or result.stdout).strip()
            raise RuntimeError(f"uv cache clean failed ({result.returncode}): {detail}")
    elif unit.entry.stop_sccache:
        result = subprocess.run([str(config.real_sccache), "--stop-server"], env=env,
                                text=True, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                                close_fds=True)
        if result.returncode:
            detail = f"{result.stdout}\n{result.stderr}".lower()
            not_running = ("not running" in detail or
                           ("couldn't connect to server" in detail and "connection refused" in detail))
            if not not_running:
                message = (result.stderr or result.stdout).strip()
                raise RuntimeError(f"sccache --stop-server failed ({result.returncode}): {message}")


def _output(result: dict[str, Any], as_json: bool) -> None:
    if as_json:
        print(json.dumps(result, sort_keys=False, separators=(",", ":")))
        return
    mode = result["mode"]
    print(f"Build cache {mode}: {_human_bytes(result['total_bytes'])} total")
    if "entries" in result:
        for entry in result["entries"]:
            print(f"  {entry['name']:<24} {_human_bytes(entry['bytes']):>20}  ({entry['kind']}, {entry['family']})")
    if result.get("actions"):
        print(f"  {len(result['actions'])} unit(s) planned/removed; "
              f"{_human_bytes(result['removed_bytes'])} removed")
        for action in result["actions"]:
            print(f"  {action['reason']:<7} {_human_bytes(action['bytes']):>20}  {action['path']}")
    if result.get("skipped_families"):
        print("  skipped families: " + ", ".join(result["skipped_families"]))
    if "policy" in result:
        policy = result["policy"]
        print(f"  policy: retention={policy['retention_days']} days, max={_human_bytes(policy['max_bytes'])}, "
              f"minimum age={policy['min_age_hours']} hours")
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


def _policy(config: Config) -> dict[str, Any]:
    return {"retention_days": config.retention_days, "max_bytes": config.max_bytes,
            "min_age_hours": config.min_age_hours, "effective_min_age_hours": max(24.0, config.min_age_hours)}


def status(config: Config) -> tuple[dict[str, Any], int]:
    result = _base_result("status")
    result["policy"] = _policy(config)
    try:
        root_fd, units, entries, errors, total = _scan(config)
        result["entries"] = entries
        result["total_bytes"] = total
        result["remaining_bytes"] = total
        result["error"] = errors
        if root_fd >= 0:
            os.close(root_fd)
        return result, 1 if errors else 0
    except RuntimeError as exc:
        result["error"] = [str(exc)]
        return result, 1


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
    result["policy"] = _policy(config)
    lock_fds: dict[str, int] = {}
    root_fd = -1
    try:
        root_fd, units, entries, scan_errors, total = _scan(config)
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
                lock_fds[family] = fd

        if apply:
            for family in families:
                if family in skipped:
                    continue
                if _busy_processes(family):
                    skipped.add(family)

        result["skipped_families"] = sorted(skipped)
        eligible = [i for i, unit in enumerate(units)
                    if unit.entry.family not in skipped and not unit.env_excluded
                    and sum(unit.inodes.values()) > 0]
        now = time.time()
        min_cutoff = now - max(24.0, config.min_age_hours) * 3600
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
        for index in sorted((i for i in eligible if i not in selected and units[i].last_use < min_cutoff),
                            key=lambda i: (units[i].last_use, units[i].path)):
            if total - tracker.reclaimable <= config.max_bytes:
                break
            selected.add(index)
            reasons[index] = "cap"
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
            for action, index in zip(result["actions"], ordered):
                unit = units[index]
                if unit.entry.family in skipped:
                    action["status"] = "skipped-family"
                    continue
                try:
                    current = _unit_current(root_fd, unit, config)
                    cutoff = min_cutoff
                    still_old = current is not None and current.last_use < cutoff
                    still_expired = still_old and current.last_use < retention_cutoff
                    if (not _same_snapshot(unit, current) or not still_old
                            or (action["reason"] == "expired" and not still_expired)
                            or (current is not None and current.env_excluded)):
                        action["status"] = "skipped-changed"
                        action["bytes"] = 0
                        continue
                    _native_clean(config, unit)
                    if unit.entry.kind != "uv":
                        _remove_unit(root_fd, unit)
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
            try:
                final_units, final_entries, final_errors = _find_units(config, root_fd)
                result["entries"] = final_entries
                result["remaining_bytes"] = _total_bytes(final_units)
                result["error"].extend(final_errors)
            except OSError as exc:
                result["error"].append(f"cannot rescan cache root: {exc}")
        return result, 1 if result["error"] else 0
    except RuntimeError as exc:
        result["error"].append(str(exc))
        return result, 1
    except OSError as exc:
        result["error"].append(str(exc))
        return result, 1
    finally:
        if root_fd >= 0:
            os.close(root_fd)
        for fd in lock_fds.values():
            try:
                fcntl.flock(fd, fcntl.LOCK_UN)
            finally:
                os.close(fd)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--config", default=str(DEFAULT_CONFIG), help="config JSON path")
    sub = parser.add_subparsers(dest="command", required=True)
    status_parser = sub.add_parser("status", help="show managed cache usage")
    status_parser.add_argument("--json", action="store_true")
    clean_parser = sub.add_parser("clean", help="plan cache cleanup (dry-run by default)")
    clean_parser.add_argument("--apply", action="store_true", help="perform the planned cleanup")
    clean_parser.add_argument("--json", action="store_true")
    args = parser.parse_args(argv)
    mode = "status" if args.command == "status" else ("apply" if args.apply else "dry-run")
    try:
        config = load_config(args.config)
        result, code = status(config) if args.command == "status" else clean(config, apply=args.apply)
    except (ConfigError, OSError, ValueError) as exc:
        result = _base_result(mode)
        result["error"] = [str(exc)]
        code = 1
    _output(result, args.json)
    return code


if __name__ == "__main__":
    raise SystemExit(main())
