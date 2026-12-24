"""Run a command while supervising its same-process-group descendants.

The runner creates a process group in the caller's session, forwards parent
signals to that group, and keeps the child PID unreaped until the group has
been checked.  Keeping the group leader as a zombie reserves its PID while a
descendant may still use the group ID, avoiding accidental signals to a newly
reused process group.

Descendants that deliberately leave the group (for example, a daemon calling
``setsid()``) cannot be discovered or stopped by process-group supervision.
Such daemons need their own lifecycle protocol.  The build-cache sccache daemon
is managed separately by ``manager._native_clean``.

On Linux, ``/proc`` is used to distinguish live group members from the zombie
leader kept as a PID reservation. If group state cannot be verified, the
runner retains the lease and keeps waiting after SIGKILL instead of assuming
that unreadable processes have exited.
"""

from __future__ import annotations

import errno
import io
import json
import locale
import os
import select
import selectors
import signal
import subprocess
import sys
import threading
import time
from typing import Any, Callable


_FORWARDED_SIGNALS = (signal.SIGINT, signal.SIGTERM, signal.SIGHUP, signal.SIGQUIT)
_POLL_INTERVAL = 0.05
_TERM_GRACE = 0.5
_GUARDIAN_HANDSHAKE_TIMEOUT = 5.0


_BOOTSTRAP_CODE = r"""
import json, os, signal, sys
config_fd, gate_fd, status_fd = map(int, sys.argv[1:4])
parts = []
while True:
    chunk = os.read(config_fd, 65536)
    if not chunk:
        break
    parts.append(chunk)
os.close(config_fd)
config = json.loads(b''.join(parts))
start = os.read(gate_fd, 1)
os.close(gate_fd)
if not start:
    os._exit(125)
for name in ('SIGPIPE', 'SIGXFZ', 'SIGXFSZ'):
    sig = getattr(signal, name, None)
    if sig is not None:
        signal.signal(sig, signal.SIG_DFL)
args = config['args']
executable = config['executable']
env = config['env']
if env is None:
    env = os.environ
os.set_inheritable(status_fd, False)
try:
    os.execvpe(executable if executable is not None else args[0], args, env)
except OSError as exc:
    try:
        message = json.dumps({'errno': exc.errno or 5, 'strerror': exc.strerror or str(exc)}).encode()
        os.write(status_fd, message)
    finally:
        os._exit(127)
"""


_GUARDIAN_CODE = r"""
import os, sys, time
control_fd, ack_fd = map(int, sys.argv[1:3])
line = bytearray()
while b'\n' not in line:
    chunk = os.read(control_fd, 4096)
    if not chunk:
        os._exit(0)
    line.extend(chunk)
try:
    pgid_text, expected_start = bytes(line).split(b'\n', 1)[0].decode('ascii').split()
    pgid = int(pgid_text)
    expected_start = int(expected_start)
except Exception:
    os.write(ack_fd, b'E')
    os._exit(0)

def proc_stat(pid):
    with open('/proc/%d/stat' % pid, 'rb') as stream:
        raw = stream.read()
    close = raw.rfind(b')')
    fields = raw[close + 2:].split()
    if close < 0 or len(fields) < 20:
        raise ValueError('malformed /proc stat')
    return fields[0], int(fields[2]), int(fields[19])

try:
    leader = proc_stat(pgid)
except (OSError, ValueError, IndexError):
    leader = None
if leader is None or leader[1] != pgid or leader[2] != expected_start:
    os.write(ack_fd, b'E')
    os._exit(0)
try:
    os.write(ack_fd, b'R')
except OSError:
    os._exit(0)
os.close(ack_fd)

# No filesystem scans while the supervisor is alive. An explicit DONE means
# the runner already stopped the group; bare EOF means it died unexpectedly.
supervisor_died = False
while True:
    message = os.read(control_fd, 4096)
    if not message:
        supervisor_died = True
        break
    if b'DONE' in message:
        os._exit(0)
os.close(control_fd)
if not supervisor_died:
    os._exit(0)

def original_group_gone():
    # A new group can reuse the numeric PGID only after the old group is gone.
    # If its leader PID now has a different start time, do not wait on that
    # unrelated group.
    try:
        leader = proc_stat(pgid)
    except FileNotFoundError:
        leader = None
    except (OSError, ValueError, IndexError):
        try:
            if os.getpgid(pgid) == pgid:
                return False
            leader = None
        except ProcessLookupError:
            leader = None
        except PermissionError:
            try:
                if os.stat('/proc/%d' % pgid).st_uid != os.getuid():
                    leader = None
                else:
                    return False
            except FileNotFoundError:
                leader = None
            except OSError:
                return False
    if leader is not None and leader[1] == pgid and leader[2] != expected_start:
        return True
    try:
        with os.scandir('/proc') as entries:
            pids = [entry.name for entry in entries if entry.name.isdigit()]
    except OSError:
        try:
            os.killpg(pgid, 0)
        except ProcessLookupError:
            return True
        except PermissionError:
            return False
        return False
    unknown = False
    for pid_text in pids:
        pid = int(pid_text)
        try:
            state = proc_stat(pid)
        except FileNotFoundError:
            continue
        except (OSError, ValueError, IndexError):
            try:
                member_pgid = os.getpgid(pid)
            except ProcessLookupError:
                continue
            except PermissionError:
                try:
                    if os.stat('/proc/%d' % pid).st_uid != os.getuid():
                        continue
                except FileNotFoundError:
                    continue
                except PermissionError:
                    # A hidden process from another user cannot share this
                    # session's process group.
                    continue
                except OSError:
                    pass
                unknown = True
                continue
            if member_pgid == pgid:
                return False
            continue
        if state[1] == pgid and state[0] not in (b'Z', b'X'):
            return False
    if unknown:
        return False
    return True

while not original_group_gone():
    time.sleep(0.05)
"""


def _waitid_child_event(pid: int) -> tuple[str, int] | None:
    """Return a consumed stop or an unreaped exit notification for *pid*."""
    waitid = getattr(os, "waitid", None)
    exited_flags = getattr(os, "WEXITED", 0) | getattr(os, "WNOHANG", 0) | getattr(os, "WNOWAIT", 0)
    stopped_flags = getattr(os, "WSTOPPED", 0) | getattr(os, "WNOHANG", 0)
    if waitid is None or not exited_flags or not stopped_flags:
        raise NotImplementedError("process_runner requires waitid(WNOWAIT)")
    try:
        exited = waitid(os.P_PID, pid, exited_flags)
    except InterruptedError:
        return None
    if exited is not None and exited.si_pid != 0:
        return "exited", int(exited.si_status)
    try:
        stopped = waitid(os.P_PID, pid, stopped_flags)
    except InterruptedError:
        return None
    except ChildProcessError:
        # The child may have exited between the WEXITED and WSTOPPED probes;
        # WSTOPPED-only probes report ECHILD for an already-exited child.
        try:
            exited = waitid(os.P_PID, pid, exited_flags)
        except (InterruptedError, ChildProcessError):
            return None
        if exited is not None and exited.si_pid != 0:
            return "exited", int(exited.si_status)
        return None
    if stopped is not None and stopped.si_pid != 0:
        return "stopped", int(stopped.si_status)
    return None


def _proc_start_time(pid: int) -> int:
    """Return Linux /proc starttime for a process, used to identify its PGID."""
    _state, member_pgid, start_time = _read_proc_stat(pid)
    if member_pgid != pid:
        raise OSError(errno.ESRCH, "cannot identify child process group", str(pid))
    return start_time


def _read_proc_stat(pid: int) -> tuple[bytes, int, int]:
    """Parse only numeric/state fields from /proc bytes; comm may be arbitrary."""
    with open(f"/proc/{pid}/stat", "rb") as stat_file:
        stat_line = stat_file.read()
    closing = stat_line.rfind(b")")
    fields = stat_line[closing + 2:].split()
    if closing < 0 or len(fields) < 20:
        raise ValueError(f"malformed /proc/{pid}/stat")
    return fields[0], int(fields[2]), int(fields[19])


def _write_all(fd: int, data: bytes) -> None:
    offset = 0
    while offset < len(data):
        offset += os.write(fd, data[offset:])


def _read_exec_error(fd: int) -> dict[str, Any] | None:
    parts: list[bytes] = []
    while True:
        chunk = os.read(fd, 65536)
        if not chunk:
            break
        parts.append(chunk)
    data = b"".join(parts)
    return json.loads(data) if data else None


def _start_guardian(pass_fds: tuple[int, ...]) -> tuple[subprocess.Popen[bytes], int, int]:
    """Start an out-of-group lease holder and return its control/ack fds."""
    control_read, control_write = os.pipe()
    ack_read, ack_write = os.pipe()
    try:
        inherited = tuple(dict.fromkeys((*pass_fds, control_read, ack_write)))
        guardian = subprocess.Popen(
            [sys.executable, "-c", _GUARDIAN_CODE, str(control_read), str(ack_write)],
            pass_fds=inherited,
            close_fds=True,
            start_new_session=True,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
    except BaseException:
        for fd in (control_read, control_write, ack_read, ack_write):
            try:
                os.close(fd)
            except OSError:
                pass
        raise
    os.close(control_read)
    os.close(ack_write)
    return guardian, control_write, ack_read


def _wait_for_guardian_ack(
    fd: int,
    guardian: subprocess.Popen[bytes],
    deadline: float | None,
    caught_signal: list[int],
) -> bytes | None:
    """Wait for registration ACK, bounded by command timeout and startup cap."""
    handshake_deadline = time.monotonic() + _GUARDIAN_HANDSHAKE_TIMEOUT
    if deadline is not None:
        handshake_deadline = min(handshake_deadline, deadline)
    while True:
        if caught_signal:
            return None
        remaining = handshake_deadline - time.monotonic()
        if remaining <= 0:
            return None
        try:
            readable, _writeable, _errors = select.select([fd], [], [], min(0.05, remaining))
        except InterruptedError:
            continue
        if readable:
            return os.read(fd, 1)
        if guardian.poll() is not None:
            return b""


def _stop_guardian(guardian: subprocess.Popen[bytes]) -> None:
    """Bound guardian shutdown without releasing the caller's lock early."""
    if guardian.poll() is not None:
        return
    try:
        os.kill(guardian.pid, signal.SIGCONT)
        guardian.terminate()
    except ProcessLookupError:
        pass
    try:
        guardian.wait(timeout=_TERM_GRACE)
        return
    except subprocess.TimeoutExpired:
        guardian.kill()
    try:
        guardian.wait(timeout=_TERM_GRACE)
    except subprocess.TimeoutExpired:
        # SIGKILL is pending (for example, in uninterruptible kernel sleep).
        # It can only retain the lease longer, which is safe for cache state.
        pass


def _spawn_gated_child(
    args: list[str],
    *,
    executable: str | None,
    env: dict[str, str] | None,
    pass_fds: tuple[int, ...],
    capture_output: bool,
) -> tuple[subprocess.Popen[bytes], int, int, int]:
    """Spawn a process-group leader that cannot exec the tool before ACK."""
    config_read, config_write = os.pipe()
    gate_read, gate_write = os.pipe()
    status_read, status_write = os.pipe()
    inherited = tuple(dict.fromkeys((*pass_fds, config_read, gate_read, status_write)))
    popen_kwargs: dict[str, Any] = {
        "pass_fds": inherited,
        "close_fds": True,
        "process_group": 0,
    }
    if capture_output:
        popen_kwargs.update(stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    try:
        child = subprocess.Popen(
            [sys.executable, "-c", _BOOTSTRAP_CODE,
             str(config_read), str(gate_read), str(status_write)],
            **popen_kwargs,
        )
    except BaseException:
        for fd in (config_read, config_write, gate_read, gate_write, status_read, status_write):
            try:
                os.close(fd)
            except OSError:
                pass
        raise
    os.close(config_read)
    os.close(gate_read)
    os.close(status_write)
    os.set_blocking(status_read, False)
    return child, config_write, gate_write, status_read


def _group_has_live_members(pgid: int) -> bool | None:
    """Return whether a group has running members, excluding zombies.

    Linux /proc is used because killpg(..., 0) also reports an exited but
    unreaped group leader.  ``None`` means process states could not be
    inspected; callers then use the group signal itself as the stop action.
    """
    try:
        with os.scandir("/proc") as entries:
            proc_entries = [entry.name for entry in entries if entry.name.isdigit()]
    except OSError:
        return None
    if not proc_entries:
        return None

    unknown = False
    for pid_text in proc_entries:
        pid = int(pid_text)
        try:
            state, member_pgid, _start_time = _read_proc_stat(pid)
        except FileNotFoundError:
            # A process can disappear between readdir and open.
            continue
        except (OSError, ValueError, IndexError):
            # Resolve access/parse errors through the kernel when possible.
            # Do not treat an unreadable same-group process as gone.
            try:
                member_pgid = os.getpgid(pid)
            except ProcessLookupError:
                continue
            except PermissionError:
                try:
                    if os.stat(f"/proc/{pid}").st_uid != os.getuid():
                        continue
                except FileNotFoundError:
                    continue
                except PermissionError:
                    # A hidden process from another user cannot share this
                    # session's process group.
                    continue
                except OSError:
                    pass
                unknown = True
                continue
            if member_pgid == pgid:
                return True
            continue
        if member_pgid == pgid and state not in (b"Z", b"X"):
            return True

    return None if unknown else False


def _signal_group(pgid: int, signum: int) -> None:
    try:
        os.killpg(pgid, signum)
    except ProcessLookupError:
        pass


def _decode_output(data: bytes, *, text: bool) -> bytes | str:
    if not text:
        return data
    # Match subprocess text mode: locale encoding, strict errors, universal
    # newline conversion.
    with io.TextIOWrapper(
        io.BytesIO(data), encoding=locale.getpreferredencoding(False),
        errors="strict", newline=None,
    ) as stream:
        return stream.read()


def _drain(selector: selectors.BaseSelector, outputs: dict[str, bytearray], timeout: float) -> None:
    if not selector.get_map():
        if timeout > 0:
            time.sleep(timeout)
        return
    for key, _events in selector.select(timeout):
        try:
            chunk = os.read(key.fd, 65536)
        except BlockingIOError:
            continue
        except OSError as exc:
            if exc.errno not in (errno.EBADF, errno.EIO):
                raise
            chunk = b""
        if chunk:
            outputs[key.data].extend(chunk)
        else:
            try:
                selector.unregister(key.fd)
            except (KeyError, ValueError):
                pass


def _drain_available(selector: selectors.BaseSelector, outputs: dict[str, bytearray]) -> None:
    """Read buffered output without waiting for a writer to close its pipe."""
    for key in list(selector.get_map().values()):
        for _attempt in range(16):
            try:
                chunk = os.read(key.fd, 65536)
            except BlockingIOError:
                break
            except OSError as exc:
                if exc.errno not in (errno.EBADF, errno.EIO):
                    raise
                chunk = b""
            if not chunk:
                try:
                    selector.unregister(key.fd)
                except (KeyError, ValueError):
                    pass
                break
            outputs[key.data].extend(chunk)
            if len(chunk) < 65536:
                break


def _stop_group(
    pgid: int,
    first_signal: int,
    selector: selectors.BaseSelector,
    outputs: dict[str, bytearray],
) -> None:
    """Stop all live members, allowing TERM grace before escalating to KILL."""
    _signal_group(pgid, first_signal)
    deadline = time.monotonic() + _TERM_GRACE
    while time.monotonic() < deadline:
        live = _group_has_live_members(pgid)
        if live is False:
            return
        _drain(selector, outputs, min(_POLL_INTERVAL, max(0.0, deadline - time.monotonic())))

    if first_signal != signal.SIGTERM:
        _signal_group(pgid, signal.SIGTERM)
        deadline = time.monotonic() + _TERM_GRACE
        while time.monotonic() < deadline:
            live = _group_has_live_members(pgid)
            if live is False:
                return
            _drain(selector, outputs, min(_POLL_INTERVAL, max(0.0, deadline - time.monotonic())))

    _signal_group(pgid, signal.SIGKILL)
    # SIGKILL cannot be caught.  Keep checking with sleeps (not a busy loop)
    # until the group has no live members. Unknown /proc states retain the
    # lease: a successful signal alone does not prove that workers have exited.
    while True:
        live = _group_has_live_members(pgid)
        if live is False:
            return
        if live is None:
            _signal_group(pgid, signal.SIGKILL)
            time.sleep(_POLL_INTERVAL)
            continue
        _signal_group(pgid, signal.SIGKILL)
        _drain(selector, outputs, _POLL_INTERVAL)


def _terminal_to_child() -> tuple[int, int, bool] | None:
    """Return TTY identity, this job's pgrp, and initial foreground ownership."""
    try:
        if not os.isatty(0):
            return None
        foreground = os.tcgetpgrp(0)
        job_pgrp = os.getpgrp()
        return 0, job_pgrp, foreground == job_pgrp
    except (OSError, AttributeError):
        return None


def run(
    args: list[str],
    *,
    executable: str | None = None,
    env: dict[str, str] | None = None,
    pass_fds: tuple[int, ...] = (),
    lease_fds: tuple[int, ...] = (),
    before_exec: Callable[[int], None] | None = None,
    timeout: float | None = None,
    capture_output: bool = False,
    text: bool = False,
) -> subprocess.CompletedProcess:
    """Run *args* in an owned process group and supervise it through exit.

    lease_fds stay with the guardian and never reach the tool. before_exec
    runs in the supervisor after registration, while the child is gated.

    The function intentionally accepts the same narrow options needed by the
    cache manager and PATH wrappers.  ``executable`` is passed separately to
    ``Popen``, leaving ``args[0]`` untouched for proxy executables such as
    rustup and mise.  Timeout cleanup terminates the whole group before raising
    :class:`subprocess.TimeoutExpired`; a caught parent cancellation returns a
    completed process with a negative signal return code.

    Signal forwarding is installed when called from Python's main thread.
    Callers that need parent-signal forwarding should invoke this function
    there, as the cache launcher and manager do.
    """
    if os.name != "posix":
        raise NotImplementedError("process_runner requires POSIX process groups")
    child: subprocess.Popen[bytes] | None = None
    guardian: subprocess.Popen[bytes] | None = None
    guardian_control_write = -1
    guardian_ack_read = -1
    config_write = -1
    gate_write = -1
    exec_status_read = -1
    selector = selectors.DefaultSelector()
    outputs: dict[str, bytearray] = {
        "stdout": bytearray(), "stderr": bytearray(), "exec_status": bytearray(),
    }
    previous_handlers: dict[int, Any] = {}
    pending_signals: list[int] = []
    pgid: int | None = None
    can_forward = threading.current_thread() is threading.main_thread()
    tty = _terminal_to_child() if can_forward else None
    tty_changed = False
    old_sigttou: Any = None
    caught_signal: list[int] = []
    finished = False
    timed_out = False
    start = time.monotonic()
    deadline = None if timeout is None else start + max(0.0, timeout)

    def forward(signum: int, _frame: Any) -> None:
        if not caught_signal:
            caught_signal.append(signum)
        if pgid is None:
            pending_signals.append(signum)
        else:
            _signal_group(pgid, signum)

    def give_terminal_to_child() -> None:
        nonlocal tty_changed, old_sigttou
        if tty is None or pgid is None:
            return
        tty_fd, job_pgrp, _initially_foreground = tty
        try:
            if os.tcgetpgrp(tty_fd) != job_pgrp:
                return
        except OSError:
            return
        try:
            os.tcsetpgrp(tty_fd, pgid)
        except OSError:
            tty_changed = False
            return
        tty_changed = True
        if old_sigttou is None:
            try:
                old_sigttou = signal.signal(signal.SIGTTOU, signal.SIG_IGN)
            except ValueError:
                pass
        # A direct child may have stopped with SIGTTIN before this handoff.
        _signal_group(pgid, signal.SIGCONT)

    def suspend_parent_job() -> None:
        nonlocal tty_changed
        if tty is None or pgid is None or not tty_changed:
            return
        tty_fd, job_pgrp, _initially_foreground = tty
        try:
            os.tcsetpgrp(tty_fd, job_pgrp)
        except OSError:
            return
        tty_changed = False
        previous_tstp = signal.signal(signal.SIGTSTP, signal.SIG_DFL)
        try:
            # The shell sees its original foreground job stop and can prompt.
            os.killpg(job_pgrp, signal.SIGTSTP)
        finally:
            # Execution resumes here after the shell's `fg` sends SIGCONT.
            signal.signal(signal.SIGTSTP, previous_tstp)
        try:
            foreground = os.tcgetpgrp(tty_fd)
        except OSError:
            return
        if foreground == job_pgrp:
            give_terminal_to_child()
        else:
            # `bg` resumes the wrapper without granting it the terminal. Let
            # the tool continue in the background; a terminal read will stop
            # its group with SIGTTIN until a later `fg` handoff.
            _signal_group(pgid, signal.SIGCONT)

    if can_forward:
        for sig in _FORWARDED_SIGNALS:
            previous_handlers[sig] = signal.signal(sig, forward)

    try:
        if caught_signal:
            return subprocess.CompletedProcess(args, -caught_signal[0])

        if pass_fds or lease_fds or before_exec:
            guardian, guardian_control_write, guardian_ack_read = _start_guardian(pass_fds + lease_fds)
            if caught_signal:
                return subprocess.CompletedProcess(args, -caught_signal[0])
            child, config_write, gate_write, exec_status_read = _spawn_gated_child(
                args, executable=executable, env=env, pass_fds=pass_fds,
                capture_output=capture_output,
            )
        else:
            popen_kwargs: dict[str, Any] = {
                "executable": executable,
                "env": env,
                "pass_fds": pass_fds,
                "close_fds": True,
                # Keep the caller's session and controlling terminal; only create
                # a process group so the shell's foreground job remains intact.
                "process_group": 0,
            }
            if capture_output:
                popen_kwargs.update(stdout=subprocess.PIPE, stderr=subprocess.PIPE)
            child = subprocess.Popen(args, **popen_kwargs)
        pgid = child.pid

        if tty is not None and tty[2]:
            give_terminal_to_child()

        if capture_output:
            assert child.stdout is not None and child.stderr is not None
            for name, stream in (("stdout", child.stdout), ("stderr", child.stderr)):
                os.set_blocking(stream.fileno(), False)
                selector.register(stream.fileno(), selectors.EVENT_READ, name)

        if exec_status_read >= 0:
            selector.register(exec_status_read, selectors.EVENT_READ, "exec_status")

        for sig in pending_signals:
            _signal_group(pgid, sig)

        if guardian is not None and not caught_signal:
            start_time = _proc_start_time(pgid)
            _write_all(guardian_control_write, f"{pgid} {start_time}\n".encode("ascii"))
            ready = _wait_for_guardian_ack(guardian_ack_read, guardian, deadline, caught_signal)
            os.close(guardian_ack_read)
            guardian_ack_read = -1
            if ready != b"R":
                if caught_signal:
                    pass
                elif deadline is not None and time.monotonic() >= deadline:
                    timed_out = True
                else:
                    raise RuntimeError("process lease guardian rejected the child process group")

        if before_exec and not caught_signal and not timed_out:
            before_exec(pgid)
        if config_write >= 0:
            if not caught_signal and not timed_out:
                payload = json.dumps(
                    {"args": args, "executable": executable, "env": env},
                    ensure_ascii=True,
                ).encode("utf-8")
                _write_all(config_write, payload)
            os.close(config_write)
            config_write = -1
        if gate_write >= 0:
            if not caught_signal and not timed_out:
                _write_all(gate_write, b"1")
            os.close(gate_write)
            gate_write = -1

        child_stopped = False
        while True:
            if caught_signal:
                _stop_group(pgid, caught_signal[0], selector, outputs)
                break

            if child_stopped and tty is not None and not tty_changed:
                tty_fd, job_pgrp, _initially_foreground = tty
                try:
                    foreground = os.tcgetpgrp(tty_fd)
                except OSError:
                    foreground = -1
                if foreground == job_pgrp:
                    give_terminal_to_child()
                    if tty_changed:
                        child_stopped = False

            now = time.monotonic()
            if deadline is not None and now >= deadline:
                timed_out = True
                _stop_group(pgid, signal.SIGTERM, selector, outputs)
                break

            wait = _POLL_INTERVAL
            if deadline is not None:
                wait = min(wait, max(0.0, deadline - now))
            _drain(selector, outputs, wait)

            event = _waitid_child_event(child.pid)
            if event is not None and event[0] == "stopped":
                stop_signal = event[1]
                child_stopped = True
                if stop_signal == signal.SIGTTIN and tty_changed:
                    # Recover the startup race where a direct child read before
                    # the foreground terminal handoff completed.
                    _signal_group(pgid, signal.SIGCONT)
                    child_stopped = False
                elif tty_changed:
                    suspend_parent_job()
                    if tty_changed:
                        child_stopped = False
                continue

            if event is not None and event[0] == "exited":
                # The group leader remains unreaped, reserving its PID until
                # all same-group descendants have stopped.
                if _group_has_live_members(pgid) is not False:
                    _stop_group(pgid, signal.SIGTERM, selector, outputs)
                break

        # Read any bytes already buffered after the owned group has stopped;
        # never wait for an escaped setsid daemon to close inherited pipes.
        _drain_available(selector, outputs)
        for key in list(selector.get_map().values()):
            try:
                selector.unregister(key.fd)
            except (KeyError, ValueError):
                pass
        # The group has been checked and stopped.  Clear the numeric ID before
        # reaping the leader so a later signal cannot hit a recycled group ID.
        pgid = None
        returncode = child.wait()
        finished = True
        if outputs["exec_status"] and not timed_out and not caught_signal:
            error = json.loads(bytes(outputs["exec_status"]))
            raise OSError(
                int(error["errno"]), str(error["strerror"]),
                executable if executable is not None else args[0],
            )
        if caught_signal:
            returncode = -caught_signal[0]
        if timed_out and not caught_signal:
            raise subprocess.TimeoutExpired(
                args, timeout,
                output=bytes(outputs["stdout"]) or None,
                stderr=bytes(outputs["stderr"]) or None,
            )
        stdout = _decode_output(bytes(outputs["stdout"]), text=text) if capture_output else None
        stderr = _decode_output(bytes(outputs["stderr"]), text=text) if capture_output else None
        return subprocess.CompletedProcess(args, returncode, stdout, stderr)
    except BaseException:
        if child is not None and pgid is not None and not finished:
            # Do not unwind to the lock owner while any same-group worker can
            # still mutate cache state.
            _stop_group(pgid, signal.SIGTERM, selector, outputs)
            try:
                child.wait()
                finished = True
            except ChildProcessError:
                pass
        raise
    finally:
        if guardian_control_write >= 0 and (child is None or finished):
            try:
                _write_all(guardian_control_write, b"DONE")
            except OSError:
                pass
        for fd in (config_write, gate_write, exec_status_read, guardian_ack_read,
                   guardian_control_write):
            if fd >= 0:
                try:
                    os.close(fd)
                except OSError:
                    pass
        if guardian is not None:
            try:
                guardian.wait(timeout=_POLL_INTERVAL * 4)
            except subprocess.TimeoutExpired:
                _stop_guardian(guardian)
            except ChildProcessError:
                pass
        if child is not None:
            for stream in (child.stdout, child.stderr):
                if stream is not None and not stream.closed:
                    try:
                        stream.close()
                    except OSError:
                        pass
        if tty_changed and tty is not None:
            tty_fd, job_pgrp, _initially_foreground = tty
            try:
                # This parent is now a background process group; POSIX requires
                # SIGTTOU to be ignored while restoring terminal ownership.
                restore_sigttou = signal.signal(signal.SIGTTOU, signal.SIG_IGN)
                try:
                    os.tcsetpgrp(tty_fd, job_pgrp)
                finally:
                    signal.signal(signal.SIGTTOU, restore_sigttou)
            except (OSError, ValueError):
                pass
        if old_sigttou is not None:
            try:
                signal.signal(signal.SIGTTOU, old_sigttou)
            except ValueError:
                pass
        for sig, handler in previous_handlers.items():
            signal.signal(sig, handler)
        selector.close()
