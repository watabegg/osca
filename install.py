#!/usr/bin/env python3
"""Install the local cache policy without changing project files."""

from __future__ import annotations

import json
import os
from pathlib import Path
import re
import shlex
import stat
import subprocess
import tempfile
import tomllib
import uuid
from dataclasses import dataclass

try:
    from . import manager, tool_resolution
except ImportError:  # Running this file directly from a checkout.
    import manager
    import tool_resolution


ENV_KEY = re.compile(r"^[A-Za-z_][A-Za-z0-9_]*$")
PROTECTED_ENVIRONMENT_KEYS = {"HOME", "CODEX_HOME"}
REGISTRY_NAME = "managed-environment.json"
SHELL_NAME = "shell.sh"


def _historical_managed_keys() -> set[str]:
    """Return keys owned by releases predating the durable registry."""
    example = Path(__file__).with_name("config.example.json")
    try:
        value = json.loads(example.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError, UnicodeError) as exc:
        raise RuntimeError(f"cannot read historical cache environment keys: {exc}") from exc
    environment = value.get("environment") if isinstance(value, dict) else None
    if not isinstance(environment, dict):
        raise RuntimeError("config.example.json has no environment mapping")
    return {
        key for key in environment
        if isinstance(key, str) and ENV_KEY.fullmatch(key)
        and key not in PROTECTED_ENVIRONMENT_KEYS
    }


def _read_registry(state_dir: Path) -> dict[str, object] | None:
    registry = Path(state_dir) / REGISTRY_NAME
    try:
        data = json.loads(registry.read_text(encoding="utf-8"))
    except FileNotFoundError:
        return None
    except (OSError, json.JSONDecodeError, UnicodeError) as exc:
        raise RuntimeError(f"cannot read managed environment registry {registry}: {exc}") from exc
    if (not isinstance(data, dict) or isinstance(data.get("version"), bool)
            or data.get("version") != 1):
        raise RuntimeError(f"invalid managed environment registry: {registry}")
    recorded = data.get("managed_keys")
    current = data.get("environment")
    if (not isinstance(recorded, list)
            or any(not isinstance(key, str) or not ENV_KEY.fullmatch(key) for key in recorded)
            or not isinstance(current, dict)
            or any(not isinstance(key, str) or not ENV_KEY.fullmatch(key)
                   or not isinstance(value, str) for key, value in current.items())):
        raise RuntimeError(f"invalid managed environment registry: {registry}")
    pending = data.get("pending")
    if pending is not None and (
        not isinstance(pending, dict)
        or not isinstance(pending.get("managed_keys"), list)
        or any(not isinstance(key, str) or not ENV_KEY.fullmatch(key)
               for key in pending["managed_keys"])
    ):
        raise RuntimeError(f"invalid managed environment registry: {registry}")
    return data


def managed_environment_keys(state_dir: Path) -> set[str]:
    """Return prior, active, and pending owned environment names."""
    keys = _historical_managed_keys()
    data = _read_registry(state_dir)
    if data is not None:
        keys.update(data["managed_keys"])
        keys.update(data["environment"])
        pending = data.get("pending")
        if isinstance(pending, dict):
            keys.update(pending["managed_keys"])
    keys.difference_update(PROTECTED_ENVIRONMENT_KEYS)
    return keys


@dataclass(frozen=True)
class _TomlItem:
    kind: str
    table: tuple[str, ...]
    keys: tuple[str, ...]
    start: int
    end: int
    value_start: int = 0
    value_end: int = 0
    comment_start: int | None = None


def _toml_key_path(source: str) -> tuple[str, ...]:
    """Split a dotted TOML key path and decode each component with tomllib."""
    parts: list[str] = []
    start = 0
    quote: str | None = None
    escaped = False
    for index, char in enumerate(source):
        if quote is not None:
            if quote == '"' and escaped:
                escaped = False
            elif quote == '"' and char == "\\":
                escaped = True
            elif char == quote:
                quote = None
        elif char in ('"', "'"):
            quote = char
        elif char == ".":
            parts.append(source[start:index].strip())
            start = index + 1
    parts.append(source[start:].strip())
    if not parts or any(not part for part in parts):
        raise ValueError(f"invalid TOML key path: {source!r}")
    decoded: list[str] = []
    for part in parts:
        try:
            parsed = tomllib.loads(part + " = 0")
        except tomllib.TOMLDecodeError as exc:
            raise ValueError(f"invalid TOML key component {part!r}: {exc}") from exc
        if len(parsed) != 1:
            raise ValueError(f"invalid TOML key component: {part!r}")
        decoded.append(next(iter(parsed)))
    return tuple(decoded)


def _toml_key_text(key: str) -> str:
    if re.fullmatch(r"[A-Za-z0-9_-]+", key):
        return key
    return json.dumps(key, ensure_ascii=False)


def _find_toml_equals(text: str, start: int, end: int) -> int:
    quote: str | None = None
    escaped = False
    for index in range(start, end):
        char = text[index]
        if quote is not None:
            if quote == '"' and escaped:
                escaped = False
            elif quote == '"' and char == "\\":
                escaped = True
            elif char == quote:
                quote = None
        elif char in ('"', "'"):
            quote = char
        elif char == "=":
            return index
    raise ValueError("could not locate TOML assignment delimiter")


def _scan_toml_value(text: str, start: int) -> tuple[int, int, int | None]:
    """Return value end, statement end, and a trailing comment position."""
    stack: list[str] = []
    quote: str | None = None
    triple = False
    index = start
    while index < len(text):
        char = text[index]
        if quote is not None:
            if quote == '"' and char == "\\":
                index += 2
                continue
            if triple:
                if text.startswith(quote * 3, index):
                    end = index + 3
                    while end < len(text) and text[end] == quote:
                        end += 1
                    quote = None
                    triple = False
                    index = end
                    continue
            elif char == quote:
                quote = None
            index += 1
            continue

        if char in ('"', "'"):
            triple = text.startswith(char * 3, index)
            quote = char
            index += 3 if triple else 1
            continue
        if char == "#":
            newline = text.find("\n", index)
            line_end = len(text) if newline < 0 else newline
            if not stack:
                value_end = index
                while value_end > start and text[value_end - 1] in " \t\r":
                    value_end -= 1
                return value_end, line_end + (newline >= 0), index
            index = line_end + (newline >= 0)
            continue
        if char == "[":
            stack.append(char)
        elif char == "{":
            stack.append(char)
        elif char in "]}" and stack:
            stack.pop()
        elif char == "\n" and not stack:
            value_end = index
            while value_end > start and text[value_end - 1] in " \t\r":
                value_end -= 1
            return value_end, index + 1, None
        index += 1

    value_end = len(text)
    while value_end > start and text[value_end - 1] in " \t\r\n":
        value_end -= 1
    return value_end, len(text), None


def _scan_toml_header(text: str, start: int, line_end: int) -> tuple[tuple[str, ...], int]:
    is_array = text.startswith("[[", start)
    opening_size = 2 if is_array else 1
    quote: str | None = None
    escaped = False
    index = start + opening_size
    while index < line_end:
        char = text[index]
        if quote is not None:
            if quote == '"' and escaped:
                escaped = False
            elif quote == '"' and char == "\\":
                escaped = True
            elif char == quote:
                quote = None
        elif char in ('"', "'"):
            quote = char
        elif char == "]":
            if is_array:
                if index + 1 < line_end and text[index + 1] == "]":
                    return _toml_key_path(text[start + opening_size:index]), index + 2
            else:
                return _toml_key_path(text[start + opening_size:index]), index + 1
        index += 1
    raise ValueError("could not locate TOML table header end")


def _toml_items(text: str) -> list[_TomlItem]:
    # tomllib is authoritative for syntax; this scanner only records spans.
    tomllib.loads(text)
    items: list[_TomlItem] = []
    table: tuple[str, ...] = ()
    position = 0
    while position < len(text):
        newline = text.find("\n", position)
        line_end = len(text) if newline < 0 else newline
        first = position
        while first < line_end and text[first] in " \t\r":
            first += 1
        if first >= line_end or text[first] == "#":
            position = line_end + (newline >= 0)
            continue
        if text[first] == "[":
            table, _ = _scan_toml_header(text, first, line_end)
            end = line_end + (newline >= 0)
            items.append(_TomlItem("table", table, (), position, end))
            position = end
            continue

        equals = _find_toml_equals(text, first, line_end)
        keys = _toml_key_path(text[first:equals])
        value_start = equals + 1
        while value_start < len(text) and text[value_start] in " \t":
            value_start += 1
        value_end, statement_end, comment_start = _scan_toml_value(text, value_start)
        items.append(_TomlItem(
            "assignment", table, keys, position, statement_end,
            value_start, value_end, comment_start,
        ))
        position = statement_end
    return items


def _removed_toml_statement(text: str, item: _TomlItem) -> str:
    if item.comment_start is None:
        return ""
    line_end = text.find("\n", item.comment_start)
    if line_end < 0:
        line_end = len(text)
        newline = ""
    else:
        line_end += 1
        newline = "\n"
    indent_match = re.match(r"[ \t]*", text[item.start:item.value_start])
    indent = indent_match.group(0) if indent_match else ""
    comment = text[item.comment_start:line_end].rstrip("\r\n")
    return indent + comment + newline


def _toml_value_text(value: object) -> str:
    if isinstance(value, str):
        return json.dumps(value, ensure_ascii=False)
    if isinstance(value, bool):
        return "true" if value else "false"
    if isinstance(value, int):
        return str(value)
    if isinstance(value, float):
        if value != value:
            return "nan"
        if value == float("inf"):
            return "inf"
        if value == float("-inf"):
            return "-inf"
        return repr(value)
    if isinstance(value, list):
        return "[" + ", ".join(_toml_value_text(item) for item in value) + "]"
    if isinstance(value, dict):
        return "{ " + ", ".join(
            _toml_key_text(str(key)) + " = " + _toml_value_text(item)
            for key, item in value.items()
        ) + " }"
    raise TypeError(f"unsupported TOML value: {value!r}")


def replace_table_values(
    text: str,
    section: str,
    values: dict[str, object],
    *,
    remove_keys: set[str] | None = None,
) -> str:
    """Set/remove TOML keys by parsed statement span, preserving unrelated text."""
    section_path = _toml_key_path(section)
    removals = (remove_keys or set()) - set(values)
    items = _toml_items(text)
    edits: list[tuple[int, int, str]] = []
    present: set[str] = set()
    for item in items:
        if item.kind != "assignment":
            continue
        full_path = item.table + item.keys
        if len(full_path) != len(section_path) + 1 or full_path[:-1] != section_path:
            continue
        key = full_path[-1]
        if key in values:
            present.add(key)
            edits.append((item.value_start, item.value_end, _toml_value_text(values[key])))
        elif key in removals:
            edits.append((item.start, item.end, _removed_toml_statement(text, item)))

    for start, end, replacement in sorted(edits, reverse=True):
        text = text[:start] + replacement + text[end:]

    missing_values = {key: value for key, value in values.items() if key not in present}
    if not missing_values:
        tomllib.loads(text)
        return text

    section_items = _toml_items(text)
    headers = [item for item in section_items
               if item.kind == "table" and item.table == section_path]
    new_lines = [
        _toml_key_text(key) + " = " + _toml_value_text(value)
        for key, value in missing_values.items()
    ]
    if headers:
        header = headers[-1]
        following = [item.start for item in section_items
                     if item.kind == "table" and item.start >= header.end]
        section_end = min(following, default=len(text))
        assignments = [item for item in section_items
                       if item.kind == "assignment" and item.table == section_path
                       and header.end <= item.start < section_end]
        insert_at = max((item.end for item in assignments), default=header.end)
        insertion = "\n".join(new_lines) + "\n"
        if insert_at > 0 and text[insert_at - 1] != "\n":
            insertion = "\n" + insertion
        text = text[:insert_at] + insertion + text[insert_at:]
    else:
        header_text = "[" + ".".join(_toml_key_text(part) for part in section_path) + "]"
        prefix = text.rstrip()
        text = (prefix + "\n\n" if prefix else "") + header_text + "\n"
        text += "\n".join(new_lines) + "\n"

    tomllib.loads(text)
    return text


def _marked_block_text(
    text: str,
    block: str,
    *,
    before: str | None = None,
    marker: str = "shared-build-cache",
) -> str:
    start, end = "# BEGIN " + marker, "# END " + marker
    new = start + "\n" + block.rstrip() + "\n" + end + "\n"
    pattern = re.compile(
        r"(?m)^" + re.escape(start) + r"\n[\s\S]*?^" + re.escape(end) + r"(?:\n|$)"
    )
    if pattern.search(text):
        return pattern.sub(lambda _match: new, text)
    if before and before in text:
        return text.replace(before, new + "\n" + before, 1)
    return text.rstrip() + "\n\n" + new


def _read_text(path: Path) -> str:
    try:
        return path.read_text(encoding="utf-8")
    except FileNotFoundError:
        return ""


def _remove_or_replace_lines(text: str, values: dict[str, str], remove_keys: set[str]) -> str:
    """Update Go's KEY=value format and keep every unowned line intact."""
    keys = set(values) | set(remove_keys)
    output: list[str] = []
    written: set[str] = set()
    newline = "\r\n" if "\r\n" in text else "\n"
    line_re = re.compile(r"^([A-Za-z_][A-Za-z0-9_]*)=")
    for line in text.splitlines(keepends=True):
        match = line_re.match(line)
        key = match.group(1) if match else None
        if key not in keys:
            output.append(line)
            continue
        if key in values and key not in written:
            output.append(f"{key}={values[key]}{newline}")
            written.add(key)
    for key, value in values.items():
        if key not in written:
            if output and not output[-1].endswith(("\n", "\r")):
                output.append(newline)
            output.append(f"{key}={value}{newline}")
    return "".join(output).lstrip("\n")


def _obsolete_launcher_wrappers(
    bin_dir: Path,
    *,
    current_tool_names: set[str],
    launcher_path: Path,
) -> list[Path]:
    """Find only direct symlinks owned by this launcher and no longer configured."""
    if not bin_dir.exists():
        return []
    launcher = launcher_path.resolve()
    try:
        candidates = sorted(bin_dir.iterdir(), key=lambda path: path.name)
    except OSError as exc:
        raise RuntimeError(f"cannot inspect wrapper directory {bin_dir}: {exc}") from exc
    owned: list[Path] = []
    for path in candidates:
        if path.name in current_tool_names or not path.is_symlink():
            continue
        try:
            if path.resolve() == launcher:
                owned.append(path)
        except OSError as exc:
            raise RuntimeError(f"cannot resolve wrapper {path}: {exc}") from exc
    return owned


def _filter_environmentd(text: str, owned_keys: set[str]) -> str:
    owned = owned_keys | {"BASH_ENV", "PATH"}
    kept: list[str] = []
    for line in text.splitlines():
        stripped = line.strip()
        match = re.match(r"^([A-Za-z_][A-Za-z0-9_]*)=", stripped)
        if match and match.group(1) in owned:
            continue
        kept.append(line)
    return "\n".join(kept).strip()


def _generated_shell(
    existing: str,
    *,
    environment: dict[str, str],
    removed_keys: set[str],
    managed_keys: set[str],
    shell_path: Path,
    wrapper_dir: Path,
) -> str:
    start = "# BEGIN shared-build-cache managed environment"
    end = "# END shared-build-cache managed environment"
    lines = existing.splitlines()
    extras: list[str] = []
    index = 0
    while index < len(lines):
        line = lines[index]
        if line.strip() == start:
            end_index = next(
                (position for position in range(index + 1, len(lines))
                 if lines[position].strip() == end),
                None,
            )
            if end_index is not None:
                index = end_index + 1
                continue
        if line == "# Generated from ~/.config/build-cache/config.json by install.py":
            index += 1
            continue
        if (line.strip() == 'case "$PATH" in' and index + 3 < len(lines)
                and lines[index + 1].strip().endswith(":*) ;;")
                and lines[index + 2].strip().startswith("*) export PATH=")
                and lines[index + 3].strip() == "esac"):
            index += 4
            continue
        export_match = re.match(r"^\s*export\s+([A-Za-z_][A-Za-z0-9_]*)=", line)
        unset_match = re.fullmatch(r"\s*unset\s+([A-Za-z_][A-Za-z0-9_]*)\s*", line)
        if ((export_match and export_match.group(1) in managed_keys | {"BASH_ENV"})
                or (unset_match and unset_match.group(1) in managed_keys)):
            index += 1
            continue
        extras.append(line)
        index += 1

    block = [start]
    block.extend(f"unset {key}" for key in sorted(removed_keys))
    block.extend(
        "export " + key + "=" + shlex.quote(value)
        for key, value in environment.items()
    )
    block.append("export BASH_ENV=" + shlex.quote(str(shell_path)))
    block.extend((
        'case "$PATH" in',
        "  " + shlex.quote(str(wrapper_dir)) + ":*) ;;",
        "  *) export PATH=" + shlex.quote(str(wrapper_dir)) + ':"$PATH" ;;',
        "esac",
        end,
    ))
    preserved = "\n".join(extras).strip()
    prefix = "# Generated from ~/.config/build-cache/config.json by install.py\n"
    if preserved:
        prefix += preserved + "\n\n"
    return prefix + "\n".join(block) + "\n"


def _cargo_incremental(value: str) -> bool:
    normalized = value.strip().lower()
    if normalized in {"1", "true", "yes", "on"}:
        return True
    if normalized in {"0", "false", "no", "off"}:
        return False
    raise ValueError(f"CARGO_INCREMENTAL must be a boolean value, got {value!r}")


def _save(
    path: Path,
    content: str,
    *,
    backup_dir: Path,
    manifest: dict[str, str | None],
    mode: int | None = None,
) -> None:
    resolved = path.expanduser().resolve()
    before = resolved.read_bytes() if resolved.exists() else None
    data = content.encode("utf-8")
    if before == data:
        return
    _record_backup(resolved, backup_dir=backup_dir, manifest=manifest)
    resolved.parent.mkdir(parents=True, exist_ok=True)
    _atomic_write_bytes(resolved, data, mode=mode)


def _write_stream(stream, data: bytes, target: Path) -> None:
    """Write all bytes; kept separate so a short-write failure is injectable."""
    view = memoryview(data)
    while view:
        written = stream.write(view)
        if written is None or written <= 0:
            raise OSError(f"short write while updating {target}")
        view = view[written:]


def _fsync_directory(directory: Path) -> None:
    fd = os.open(directory, os.O_RDONLY | getattr(os, "O_DIRECTORY", 0))
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def _atomic_write_bytes(
    path: Path,
    data: bytes,
    *,
    mode: int | None = None,
    preserve_existing_mode: bool = True,
) -> None:
    """Write a complete same-directory temp file, then atomically replace path."""
    try:
        previous_mode = stat.S_IMODE(path.stat().st_mode) if preserve_existing_mode else None
    except FileNotFoundError:
        previous_mode = None
    path.parent.mkdir(parents=True, exist_ok=True)
    temporary = path.parent / f".{path.name}.{uuid.uuid4().hex}.tmp"
    fd = os.open(temporary, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o666)
    try:
        final_mode = previous_mode if previous_mode is not None else mode
        if final_mode is not None:
            os.fchmod(fd, final_mode)
        with os.fdopen(fd, "wb") as stream:
            fd = -1
            _write_stream(stream, data, path)
            stream.flush()
            os.fsync(stream.fileno())
        os.replace(temporary, path)
        _fsync_directory(path.parent)
    finally:
        if fd >= 0:
            os.close(fd)
        temporary.unlink(missing_ok=True)


def _record_backup(
    path: Path,
    *,
    backup_dir: Path,
    manifest: dict[str, str | None],
) -> None:
    key = str(path)
    if key in manifest:
        return
    try:
        before = path.read_bytes()
    except FileNotFoundError:
        manifest[key] = None
    else:
        target = backup_dir / str(len(manifest))
        _atomic_write_bytes(target, before, mode=0o600)
        manifest[key] = str(target)
    _write_backup_manifest(backup_dir, manifest)


def _write_registry(
    state_dir: Path,
    *,
    previously_managed: set[str],
    current_environment: dict[str, str],
) -> None:
    state_dir.mkdir(parents=True, exist_ok=True)
    path = state_dir / REGISTRY_NAME
    payload = {
        "version": 1,
        "managed_keys": sorted(previously_managed | set(current_environment)),
        "environment": current_environment,
    }
    data = (json.dumps(payload, ensure_ascii=False, indent=2) + "\n").encode("utf-8")
    _atomic_write_bytes(path, data, mode=0o600, preserve_existing_mode=False)


def _write_pending_registry(
    state_dir: Path,
    *,
    previously_managed: set[str],
    current_environment: dict[str, str],
) -> None:
    """Durably record ownership before settings can be partially applied."""
    state_dir.mkdir(parents=True, exist_ok=True)
    previous = _read_registry(state_dir)
    successful_keys = set(previous["managed_keys"]) if previous is not None else set()
    successful_environment = (
        previous["environment"] if previous is not None else {}
    )
    pending_keys = previously_managed | set(current_environment)
    if previous is not None and isinstance(previous.get("pending"), dict):
        pending_keys.update(previous["pending"]["managed_keys"])
    payload = {
        "version": 1,
        "managed_keys": sorted(successful_keys),
        "environment": successful_environment,
        "pending": {"managed_keys": sorted(pending_keys)},
    }
    data = (json.dumps(payload, ensure_ascii=False, indent=2) + "\n").encode("utf-8")
    _atomic_write_bytes(
        state_dir / REGISTRY_NAME,
        data,
        mode=0o600,
        preserve_existing_mode=False,
    )


def _new_backup_dir(state_dir: Path) -> Path:
    parent = state_dir / "backups"
    parent.mkdir(parents=True, exist_ok=True)
    backup = Path(tempfile.mkdtemp(prefix="install-", dir=parent))
    backup.chmod(0o700)
    return backup


def _write_backup_manifest(backup_dir: Path, manifest: dict[str, str | None]) -> None:
    path = backup_dir / "manifest.json"
    _atomic_write_bytes(
        path,
        (json.dumps(manifest, indent=2) + "\n").encode("utf-8"),
        mode=0o600,
    )


def _run_systemctl(*args: str) -> None:
    subprocess.run(["systemctl", "--user", *args], check=True)


def _config_environment(config: manager.Config) -> dict[str, str]:
    env: dict[str, str] = {}
    for key, value in config.environment.items():
        if key in PROTECTED_ENVIRONMENT_KEYS:
            continue
        if not ENV_KEY.fullmatch(key):
            raise manager.ConfigError(f"environment variable name is not portable: {key!r}")
        if "\n" in value or "\r" in value:
            raise manager.ConfigError(f"environment value for {key} contains a newline")
        env[key] = value
    return env


def slice_unit(home, limits):
    path = home / ".config/systemd/user/sbcbuild.slice"
    marker = "# Managed by shared-build-cache\n"
    if path.is_symlink() or (path.exists() and not path.read_text().startswith(marker)):
        raise ValueError("existing unrelated sbcbuild.slice")
    return path, marker + f"[Slice]\nCPUQuota={limits.cpu_percent}%\n", 0o644


def install_slice(config, home):
    path, content, mode = slice_unit(home, config.build_limits)
    backup = _new_backup_dir(config.state_dir)
    manifest = {}
    _save(path, content, backup_dir=backup, manifest=manifest, mode=mode)
    _write_backup_manifest(backup, manifest)
    _run_systemctl("daemon-reload")
    return backup


def install(
    *,
    config_path: Path | str | None = None,
    home_dir: Path | None = None,
    runtime_dir: Path | None = None,
    environ: dict[str, str] | None = None,
) -> Path:
    """Apply the configured environment and return this run's backup directory."""
    home = Path.home() if home_dir is None else Path(home_dir)
    config_file = (Path(config_path) if config_path is not None
                   else home / ".config/build-cache/config.json")

    # Configuration validation and all command lookups are read-only. Nothing
    # is backed up or written until both succeed.
    config = manager.load_config(config_file)
    env = _config_environment(config)
    previous_keys = managed_environment_keys(config.state_dir)
    current_keys = set(env)
    removed_keys = previous_keys - current_keys
    runtime = (home / ".local/share/build-cache") if runtime_dir is None else Path(runtime_dir)
    base = runtime.resolve()
    launcher_path = base / "launcher.py"
    binary_pairs = [
        (config.bin_dir / name, launcher_path)
        for name in config.tools
    ] + [(home / ".local/bin/build-cache", base / "manager.py")]
    for path, expected in binary_pairs:
        if (path.exists() or path.is_symlink()) and path.resolve() != expected.resolve():
            raise SystemExit(f"Refusing to replace unrelated command: {path}")

    source_env = dict(os.environ if environ is None else environ)
    resolved_tools: dict[str, str | None] = {}
    for name in config.tools:
        resolved_tools[name] = tool_resolution.resolve_tool(
            name,
            wrapper_dir=config.bin_dir,
            environ=source_env,
            launcher_path=launcher_path,
        )

    required_runtime_files = (
        "manager.py",
        "launcher.py",
        "process_runner.py",
        "tool_resolution.py",
        "install.py",
        "config.example.json",
    )
    for name in required_runtime_files:
        if not (base / name).is_file():
            raise SystemExit(f"Missing {name}; not activating incomplete install")
    obsolete_wrappers = _obsolete_launcher_wrappers(
        config.bin_dir,
        current_tool_names=set(config.tools),
        launcher_path=launcher_path,
    )

    config_dir = home / ".config/build-cache"
    shell_path = config_dir / SHELL_NAME
    shell = _generated_shell(
        _read_text(shell_path),
        environment=env,
        removed_keys=removed_keys,
        managed_keys=previous_keys | current_keys,
        shell_path=shell_path,
        wrapper_dir=config.bin_dir,
    )

    source_line = '[ ! -r "$HOME/.config/build-cache/shell.sh" ] || . "$HOME/.config/build-cache/shell.sh"'
    bashrc = _marked_block_text(
        _read_text(home / ".bashrc"), source_line,
        before="# Interactive shell setup below.",
    )
    bashrc = _marked_block_text(
        bashrc, source_line, marker="shared-build-cache-interactive-path"
    )
    profile = _marked_block_text(_read_text(home / ".profile"), source_line)

    agent_env = dict(env)
    agent_env["BASH_ENV"] = str(shell_path)
    codex_path = home / ".codex/config.toml"
    codex_text = _read_text(codex_path)
    codex_text = replace_table_values(
        codex_text,
        "shell_environment_policy.set",
        agent_env,
        remove_keys=removed_keys,
    )
    parsed_codex = tomllib.loads(codex_text)
    roots = parsed_codex.get("sandbox_workspace_write", {}).get("writable_roots", [])
    if not isinstance(roots, list) or any(not isinstance(item, str) for item in roots):
        raise ValueError("sandbox_workspace_write.writable_roots must be a string array")
    for path in (str(config.root), str(config.state_dir)):
        if path not in roots:
            roots.append(path)
    codex_text = replace_table_values(
        codex_text,
        "sandbox_workspace_write",
        {"writable_roots": roots},
    )
    tomllib.loads(codex_text)

    claude_path = home / ".claude/settings.json"
    claude_settings = json.loads(claude_path.read_text(encoding="utf-8"))
    if not isinstance(claude_settings, dict):
        raise ValueError("Claude settings must be a JSON object")
    claude_env = claude_settings.setdefault("env", {})
    if not isinstance(claude_env, dict):
        raise ValueError("Claude settings env must be a JSON object")
    for key in removed_keys:
        claude_env.pop(key, None)
    claude_env.update(agent_env)
    claude_text = json.dumps(claude_settings, ensure_ascii=False, indent=2) + "\n"

    cargo_path = home / ".cargo/config.toml"
    cargo_text = _read_text(cargo_path)
    cargo_build: dict[str, object] = {}
    cargo_supported = {
        "CARGO_BUILD_BUILD_DIR": "build-dir",
        "RUSTC_WRAPPER": "rustc-wrapper",
        "CARGO_INCREMENTAL": "incremental",
    }
    for env_key, cargo_key in cargo_supported.items():
        if env_key not in env:
            continue
        cargo_build[cargo_key] = (
            _cargo_incremental(env[env_key])
            if env_key == "CARGO_INCREMENTAL" else env[env_key]
        )
    old_cargo_build = {
        cargo_supported[key] for key in previous_keys if key in cargo_supported
    }
    cargo_text = replace_table_values(
        cargo_text,
        "build",
        cargo_build,
        remove_keys=old_cargo_build - set(cargo_build),
    )
    cargo_env = {
        key: env[key]
        for key in ("SCCACHE_DIR", "SCCACHE_CACHE_SIZE")
        if key in env
    }
    old_cargo_env = {
        key for key in previous_keys if key in ("SCCACHE_DIR", "SCCACHE_CACHE_SIZE")
    }
    cargo_text = replace_table_values(
        cargo_text,
        "env",
        cargo_env,
        remove_keys=old_cargo_env - set(cargo_env),
    )
    tomllib.loads(cargo_text)

    go_path = home / ".config/go/env"
    go_supported = ("GOCACHE", "GOTMPDIR", "GOMODCACHE")
    go_values = {key: env[key] for key in go_supported if key in env}
    go_removed = previous_keys & set(go_supported) - set(go_values)
    go_text = _remove_or_replace_lines(
        _read_text(go_path), go_values, go_removed
    )

    environmentd_path = home / ".config/environment.d/60-build-cache.conf"
    environmentd_lines = _filter_environmentd(
        _read_text(environmentd_path), previous_keys | current_keys
    )
    generated_environmentd = "\n".join(
        f"{key}={value}" for key, value in agent_env.items()
    )
    generated_environmentd += "\nPATH=" + str(config.bin_dir) + ":${PATH}\n"
    environmentd_text = (
        (environmentd_lines + "\n" if environmentd_lines else "")
        + generated_environmentd
    )

    systemd_service = """[Unit]
Description=Prune shared build caches (7 days unused, 40 GiB target)

[Service]
Type=oneshot
ExecStart=/usr/bin/python3 %h/.local/share/build-cache/manager.py clean --apply --json --summary --wait-for-go 1800
Nice=15
IOSchedulingClass=idle
TimeoutStartSec=40min
"""
    systemd_timer = """[Unit]
Description=Shared build cache cleanup every three hours

[Timer]
OnCalendar=*-*-* 00/3:00:00
Persistent=true
RandomizedDelaySec=5min

[Install]
WantedBy=timers.target
"""
    rules = """- Go / Rust / npm / uv 等のキャッシュは `~/.cache/build-cache/` の共通設定を使う。通常は PATH 上のツールを呼び、タスク固有の GOCACHE・GOTMPDIR・Cargo build-dir を作らない。
- キャッシュの使用量は `build-cache status`、削除予定は `build-cache clean` で確認する。自動掃除は7日未使用・合計40GiB目安。プロジェクトの成果物や依存ソースは対象外。
- 隔離キャッシュが再現実験に必要な場合だけ `BUILD_CACHE_BYPASS=1` と明示的な保存先を使い、実験後に自分の一時キャッシュを削除する。キャッシュ問題の調査でも共有設定を恒久的に外さない。
- 詳細: `/home/watabegg/.local/share/build-cache/README.md`。既存プロセスへの設定反映にはシェル／Agentの再起動が必要。""".replace(
        "/home/watabegg", str(home)
    )
    agents_path = home / ".codex/AGENTS.md"

    plan: list[tuple[Path, str, int | None]] = [
        (shell_path, shell, 0o644),
        (home / ".bashrc", bashrc, None),
        (home / ".profile", profile, None),
        (codex_path, codex_text, None),
        (claude_path, claude_text, None),
        (cargo_path, cargo_text, None),
        (go_path, go_text, None),
        (environmentd_path, environmentd_text, None),
        (home / ".config/systemd/user/build-cache-clean.service", systemd_service, None),
        (home / ".config/systemd/user/build-cache-clean.timer", systemd_timer, None),
        (agents_path, _marked_block_text(_read_text(agents_path), rules), None),
    ]

    if config.build_limits.mode == "enforce":
        plan.append(slice_unit(home, config.build_limits))

    backup_dir = _new_backup_dir(config.state_dir)
    manifest: dict[str, str | None] = {}
    _record_backup(
        config.state_dir / REGISTRY_NAME,
        backup_dir=backup_dir,
        manifest=manifest,
    )
    _write_pending_registry(
        config.state_dir,
        previously_managed=previous_keys,
        current_environment=env,
    )
    for name in ("manager.py", "launcher.py"):
        (base / name).chmod(0o755)
    for path, content, mode in plan:
        _save(path, content, backup_dir=backup_dir, manifest=manifest, mode=mode)
    _write_backup_manifest(backup_dir, manifest)

    for name, executable in resolved_tools.items():
        wrapper = config.bin_dir / name
        if executable is None:
            if wrapper.is_symlink() and wrapper.resolve() == launcher_path.resolve():
                wrapper.unlink()
            continue
        if wrapper.is_symlink() and wrapper.resolve() == launcher_path.resolve():
            continue
        if wrapper.exists() or wrapper.is_symlink():
            raise SystemExit(f"Refusing to replace existing launcher: {wrapper}")
        wrapper.parent.mkdir(parents=True, exist_ok=True)
        wrapper.symlink_to(launcher_path)

    for wrapper in obsolete_wrappers:
        if wrapper.is_symlink() and wrapper.resolve() == launcher_path.resolve():
            wrapper.unlink()

    command = home / ".local/bin/build-cache"
    if not command.exists() and not command.is_symlink():
        command.parent.mkdir(parents=True, exist_ok=True)
        command.symlink_to(base / "manager.py")
    elif command.resolve() != (base / "manager.py").resolve():
        raise SystemExit("Existing unrelated build-cache command")

    _run_systemctl("daemon-reload")
    if removed_keys:
        _run_systemctl("unset-environment", *sorted(removed_keys))
    _run_systemctl("set-environment", *[key + "=" + value for key, value in agent_env.items()])
    _run_systemctl("enable", "--now", "build-cache-clean.timer")

    _write_registry(
        config.state_dir,
        previously_managed=previous_keys,
        current_environment=env,
    )
    return backup_dir


def main() -> int:
    import argparse
    parser = argparse.ArgumentParser()
    parser.add_argument("--slice-only", action="store_true")
    args = parser.parse_args()
    backup = install_slice(manager.load_config(), Path.home()) if args.slice_only else install()
    print("Installed cache policy. Backups:", backup)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
