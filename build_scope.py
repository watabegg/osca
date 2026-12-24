"""Place a gated child in a shared user slice without replacing its supervisor."""
import os
import secrets
import subprocess
import sys
import time
from pathlib import Path

SLICE = "sbcbuild.slice"
CGROUP = Path("/sys/fs/cgroup")


def group(pid):
    for line in Path(f"/proc/{pid}/cgroup").read_text().splitlines():
        if line.startswith("0::"):
            return Path(line[3:])
    raise OSError("no unified hierarchy")


def slice_path(name=SLICE):
    return CGROUP / "user.slice" / f"user-{os.getuid()}.slice" / f"user@{os.getuid()}.service" / name


def cpu_max(name=SLICE):
    try:
        return (slice_path(name) / "cpu.max").read_text().strip()
    except OSError:
        return None


def matches_quota(value, percent):
    maximum, period = (value or "max 0").split()
    return maximum != "max" and int(maximum) * 100 == percent * int(period)


def start_unit(unit, *properties):
    subprocess.run(["/usr/bin/busctl", "--user", "call", "org.freedesktop.systemd1",
                    "/org/freedesktop/systemd1", "org.freedesktop.systemd1.Manager",
                    "StartTransientUnit", "ssa(sv)a(sa(sv))", unit, "fail", *properties, "0"],
                   timeout=2, check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)


def attach(pid, percent, name=SLICE):
    try:
        if name not in group(pid).parts:
            unit = f"sbc-{pid}-{secrets.token_hex(4)}.scope"
            start_unit(unit, "2", "Slice", "s", name, "PIDs", "au", "1", str(pid))
            end = time.monotonic() + 1
            while name not in group(pid).parts:
                if time.monotonic() >= end:
                    return "scope-timeout"
                time.sleep(0.01)
        if not matches_quota(cpu_max(name), percent):
            return "quota-mismatch"
    except (OSError, ValueError, subprocess.SubprocessError):
        return "scope-unavailable"
    return None


def prepare(pid, ticket, percent):
    reason = attach(pid, percent)
    ticket.update(scope=reason or "ok")
    if reason:
        print(f"build-cache: {reason}, CPU quota unverified", file=sys.stderr)


def server_state(env):
    """Match the listening socket, not transient clients with the same name."""
    if env.get("SCCACHE_SERVER_UDS"):
        return "unknown"
    try:
        port = int(env.get("SCCACHE_SERVER_PORT", "4226"))
        address = f"0100007F:{port:04X}"
        rows = (line.split() for line in Path("/proc/net/tcp").read_text().splitlines()[1:])
        inode = next((r[9] for r in rows if r[1] == address and r[3] == "0A"), None)
        if not inode:
            return "idle"
        for proc in Path("/proc").glob("[0-9]*"):
            try:
                if (proc / "comm").read_bytes().strip() != b"sccache" or proc.stat().st_uid != os.getuid():
                    continue
                for fd in (proc / "fd").iterdir():
                    if os.readlink(fd) == f"socket:[{inode}]":
                        return "inside" if SLICE in group(proc.name).parts else "outside"
            except OSError:
                continue
    except (OSError, ValueError, IndexError):
        pass
    return "unknown"
