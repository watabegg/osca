"""Process-runner tests; child files and lock fds stay in TemporaryDirectory."""

from __future__ import annotations

import fcntl
import json
import os
import pty
import select
import shlex
import signal
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from pathlib import Path


HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import process_runner  # noqa: E402


class ProcessRunnerTests(unittest.TestCase):
    def setUp(self) -> None:
        self.temp = tempfile.TemporaryDirectory(prefix="build-cache-process-test-")
        self.addCleanup(self.temp.cleanup)
        self.base = Path(self.temp.name)

    def _wait_for(self, path: Path, process: subprocess.Popen[bytes] | None = None) -> None:
        deadline = time.monotonic() + 5
        while time.monotonic() < deadline:
            if path.exists():
                return
            if process is not None and process.poll() is not None:
                self.fail(f"helper exited early with status {process.returncode}")
            time.sleep(0.01)
        self.fail(f"timed out waiting for {path.name}")

    def _helper(self, name: str, body: str) -> Path:
        path = self.base / name
        path.write_text(body, encoding="utf-8")
        return path

    def _stop_helper(self, process: subprocess.Popen[bytes]) -> None:
        if process.poll() is None:
            process.terminate()
            try:
                process.wait(timeout=2)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait(timeout=2)

    def _pty_until(
        self,
        fd: int,
        buffer: bytearray,
        needle: bytes,
        timeout: float = 5,
        *,
        after: int = 0,
    ) -> None:
        deadline = time.monotonic() + timeout
        while buffer.find(needle, after) < 0 and time.monotonic() < deadline:
            ready, _write, _error = select.select([fd], [], [], 0.05)
            if not ready:
                continue
            try:
                chunk = os.read(fd, 4096)
            except OSError:
                break
            if not chunk:
                break
            buffer.extend(chunk)
        self.assertGreaterEqual(buffer.find(needle, after), 0, bytes(buffer).decode(errors="replace"))

    def test_arguments_environment_and_proxy_argv0(self) -> None:
        code = (
            "import json,os,sys; "
            "first=open('/proc/self/cmdline','rb').read().split(b'\\0',1)[0].decode(); "
            "print(json.dumps({'first': first, 'args': sys.argv[1:], "
            "'value': os.environ['RUNNER_TEST_VALUE'], 'cwd': os.getcwd()}))"
        )
        args = ["cargo-proxy", "-c", code, "one argument"]
        inherited_fd = os.open(self.base / "proxy-fd", os.O_CREAT | os.O_RDWR, 0o600)
        try:
            result = process_runner.run(
                args,
                executable=sys.executable,
                env={"RUNNER_TEST_VALUE": "passed", "PATH": os.environ.get("PATH", "")},
                pass_fds=(inherited_fd,),
                capture_output=True,
                text=True,
            )
        finally:
            os.close(inherited_fd)

        self.assertEqual(result.returncode, 0)
        self.assertEqual(result.args, args)
        payload = json.loads(result.stdout)
        self.assertEqual(payload["first"], "cargo-proxy")
        self.assertEqual(payload["args"], ["one argument"])
        self.assertEqual(payload["value"], "passed")
        self.assertEqual(payload["cwd"], os.getcwd())
        self.assertEqual(result.stderr, "")

    def test_bootstrap_restores_sigpipe_and_propagates_exec_error(self) -> None:
        inherited_fd = os.open(self.base / "signal-fd", os.O_CREAT | os.O_RDWR, 0o600)
        try:
            result = process_runner.run(
                ["sh", "-c", "kill -PIPE $$; echo survived"],
                executable="/bin/sh",
                pass_fds=(inherited_fd,),
            )
            self.assertEqual(result.returncode, -signal.SIGPIPE)
            with self.assertRaises(FileNotFoundError):
                process_runner.run(
                    ["build-cache-no-such-executable"], pass_fds=(inherited_fd,),
                )
        finally:
            os.close(inherited_fd)

    def test_child_exit_waits_for_and_stops_remaining_group_worker(self) -> None:
        marker = self.base / "late-mutation"
        child = (
            "import pathlib,subprocess,sys; "
            "subprocess.Popen([sys.executable,'-c',"
            + repr(f"import pathlib,time; time.sleep(0.45); pathlib.Path({str(marker)!r}).write_text('late')")
            + "])"
        )
        started = time.monotonic()
        result = process_runner.run([sys.executable, "-c", child])
        elapsed = time.monotonic() - started

        self.assertEqual(result.returncode, 0)
        self.assertLess(elapsed, 1.5, "group cleanup should stop the worker promptly")
        time.sleep(0.55)
        self.assertFalse(marker.exists())

    def test_group_scan_handles_non_ascii_and_invalid_utf8_comm(self) -> None:
        names = ("ビルド", b"\xff\xfeinvalid")
        for index, comm in enumerate(names):
            with self.subTest(comm=comm):
                lock_path = self.base / f"comm-lock-{index}"
                ready = self.base / f"comm-ready-{index}"
                late = self.base / f"comm-late-{index}"
                fd = os.open(lock_path, os.O_CREAT | os.O_RDWR, 0o600)
                fd_state = [fd]
                worker_pid: list[int] = []
                worker_start: list[str] = []

                def cleanup_worker(
                    pid_holder: list[int] = worker_pid,
                    start_holder: list[str] = worker_start,
                ) -> None:
                    if not pid_holder:
                        return
                    pid = pid_holder[0]
                    try:
                        with open(f"/proc/{pid}/stat", "rb") as stat_file:
                            fields = stat_file.read().split(b")", 1)[1].split()
                        if (fields[0] not in (b"Z", b"X")
                                and str(int(fields[19])) == start_holder[0]):
                            os.kill(pid, signal.SIGKILL)
                    except (FileNotFoundError, ProcessLookupError, ValueError, IndexError):
                        pass

                self.addCleanup(cleanup_worker)
                self.addCleanup(lambda state=fd_state: os.close(state[0]) if state[0] >= 0 else None)
                fcntl.flock(fd, fcntl.LOCK_SH | fcntl.LOCK_NB)
                comm_bytes = comm.encode("utf-8") if isinstance(comm, str) else comm
                worker = (
                    "import ctypes,os,pathlib,time; "
                    f"ctypes.CDLL(None).prctl(15,{comm_bytes!r},0,0,0); "
                    "stat=pathlib.Path('/proc/self/stat').read_bytes(); "
                    "fields=stat[stat.rfind(b')')+2:].split(); "
                    f"pathlib.Path({str(ready)!r}).write_text(f'{{os.getpid()}} {{int(fields[19])}}'); "
                    "time.sleep(1.2); "
                    f"pathlib.Path({str(late)!r}).write_text('late')"
                )
                leader = (
                    "import pathlib,subprocess,sys,time; "
                    f"subprocess.Popen([sys.executable,'-B','-c',{worker!r}]); "
                    f"ready=pathlib.Path({str(ready)!r}); deadline=time.monotonic()+3\n"
                    "while not ready.exists() and time.monotonic()<deadline: time.sleep(0.01)\n"
                    "if not ready.exists(): raise SystemExit(4)\n"
                )
                result = process_runner.run(
                    [sys.executable, "-B", "-c", leader], pass_fds=(fd,), timeout=5,
                )
                self.assertEqual(result.returncode, 0)
                self.assertTrue(ready.exists())
                pid_text, start_text = ready.read_text(encoding="ascii").split()
                worker_pid.append(int(pid_text))
                worker_start.append(start_text)

                deadline = time.monotonic() + 2
                state = None
                while time.monotonic() < deadline:
                    try:
                        with open(f"/proc/{worker_pid[0]}/stat", "rb") as stat_file:
                            fields = stat_file.read().split(b")", 1)[1].split()
                        state = fields[0]
                    except FileNotFoundError:
                        state = None
                        break
                    if state in (b"Z", b"X"):
                        break
                    time.sleep(0.01)
                self.assertIn(state, (None, b"Z", b"X"), f"worker remained in state {state!r}")

                os.close(fd)
                fd_state[0] = -1
                observer = os.open(lock_path, os.O_RDWR)
                try:
                    fcntl.flock(observer, fcntl.LOCK_EX | fcntl.LOCK_NB)
                finally:
                    os.close(observer)
                self.assertFalse(late.exists())

    def test_parent_sigterm_is_forwarded_and_return_code_is_signal(self) -> None:
        ready = self.base / "ready"
        late = self.base / "late-mutation"
        result_path = self.base / "returncode"
        grandchild = (
            f"import pathlib,time; time.sleep(0.5); "
            f"pathlib.Path({str(late)!r}).write_text('late')"
        )
        child = (
            "import pathlib,signal,subprocess,sys,time; "
            "signal.signal(signal.SIGTERM,lambda _sig,_frame: sys.exit(0)); "
            f"subprocess.Popen([sys.executable,'-c',{grandchild!r}]); "
            f"pathlib.Path({str(ready)!r}).write_text('ready'); time.sleep(10)"
        )
        helper = self._helper(
            "signal-helper.py",
            "import pathlib,sys\n"
            f"sys.path.insert(0, {str(HERE)!r})\n"
            "import process_runner\n"
            f"result=process_runner.run([sys.executable,'-c',{child!r}])\n"
            f"pathlib.Path({str(result_path)!r}).write_text(str(result.returncode))\n",
        )
        runner = subprocess.Popen([sys.executable, str(helper)], start_new_session=True)
        self.addCleanup(self._stop_helper, runner)
        self._wait_for(ready, runner)
        runner.send_signal(signal.SIGTERM)

        self.assertEqual(runner.wait(timeout=4), 0)
        self.assertEqual(result_path.read_text(encoding="utf-8"), str(-signal.SIGTERM))
        time.sleep(0.6)
        self.assertFalse(late.exists())

    def test_noncooperating_group_is_escalated_to_sigkill(self) -> None:
        ready = self.base / "ready"
        late = self.base / "late-mutation"
        result_path = self.base / "returncode"
        grandchild = (
            "import pathlib,signal,time; signal.signal(signal.SIGTERM,signal.SIG_IGN); "
            f"pathlib.Path({str(ready)!r}).write_text('ready'); time.sleep(10); "
            f"pathlib.Path({str(late)!r}).write_text('late')"
        )
        child = (
            "import signal,subprocess,sys,time; signal.signal(signal.SIGTERM,signal.SIG_IGN); "
            f"subprocess.Popen([sys.executable,'-c',{grandchild!r}]); "
            "time.sleep(10)"
        )
        helper = self._helper(
            "kill-helper.py",
            "import pathlib,sys\n"
            f"sys.path.insert(0, {str(HERE)!r})\n"
            "import process_runner\n"
            f"result=process_runner.run([sys.executable,'-c',{child!r}])\n"
            f"pathlib.Path({str(result_path)!r}).write_text(str(result.returncode))\n",
        )
        runner = subprocess.Popen([sys.executable, str(helper)], start_new_session=True)
        self.addCleanup(self._stop_helper, runner)
        self._wait_for(ready, runner)

        started = time.monotonic()
        runner.send_signal(signal.SIGTERM)
        self.assertEqual(runner.wait(timeout=4), 0)
        self.assertLess(time.monotonic() - started, 3)
        self.assertEqual(result_path.read_text(encoding="utf-8"), str(-signal.SIGTERM))
        time.sleep(0.6)
        self.assertFalse(late.exists())

    def test_timeout_cleans_group_and_preserves_captured_output(self) -> None:
        marker = self.base / "late-mutation"
        grandchild = (
            f"import pathlib,time; time.sleep(0.5); "
            f"pathlib.Path({str(marker)!r}).write_text('late'); print('late',flush=True)"
        )
        child = (
            "import subprocess,sys,time; print('started',flush=True); "
            f"subprocess.Popen([sys.executable,'-c',{grandchild!r}]); time.sleep(10)"
        )

        with self.assertRaises(subprocess.TimeoutExpired) as raised:
            process_runner.run(
                [sys.executable, "-c", child], timeout=0.25,
                capture_output=True, text=True,
            )

        self.assertIsInstance(raised.exception.output, bytes)
        self.assertIn(b"started", raised.exception.output or b"")
        time.sleep(0.6)
        self.assertFalse(marker.exists())

    def test_tty_child_gets_foreground_and_can_read_input(self) -> None:
        result_path = self.base / "pty-result"
        pgrp_path = self.base / "pty-child-pgrp"
        command = (
            "import os,pathlib,sys; "
            "stat=pathlib.Path('/proc/self/stat').read_bytes(); "
            "fields=stat[stat.rfind(b')')+2:].split(); "
            f"pathlib.Path({str(pgrp_path)!r}).write_text(f'{{os.getpid()}} {{int(fields[19])}}'); "
            f"pathlib.Path({str(result_path)!r}).write_text('started'); "
            "print('READY',flush=True); value=sys.stdin.readline().strip(); "
            "print('GOT:'+value,flush=True)"
        )
        pid, master_fd = pty.fork()
        if pid == 0:
            try:
                result = process_runner.run([sys.executable, "-c", command])
                os._exit(0 if result.returncode == 0 else 1)
            except BaseException:
                os._exit(98)
        self.assertGreater(pid, 0, "pty.fork child branch should not run in the test process")
        status_holder: list[int] = []

        def cleanup() -> None:
            if not status_holder:
                try:
                    os.kill(pid, signal.SIGTERM)
                except ProcessLookupError:
                    pass
                deadline = time.monotonic() + 1
                while time.monotonic() < deadline:
                    try:
                        waited, status = os.waitpid(pid, os.WNOHANG)
                    except ChildProcessError:
                        break
                    if waited:
                        status_holder.append(status)
                        break
                    time.sleep(0.01)
                if not status_holder:
                    try:
                        pgrp_text = pgrp_path.read_text(encoding="ascii").split()
                        pgrp, expected_start = int(pgrp_text[0]), pgrp_text[1]
                        with open(f"/proc/{pgrp}/stat", "rb") as stat_file:
                            stat = stat_file.read()
                        fields = stat[stat.rfind(b")") + 2:].split()
                        if (fields[0] not in (b"Z", b"X") and int(fields[2]) == pgrp
                                and str(int(fields[19])) == expected_start):
                            # The command uses process_group=0, so this group
                            # cannot include the main unittest process.
                            os.killpg(pgrp, signal.SIGKILL)
                    except (FileNotFoundError, ProcessLookupError, ValueError, IndexError):
                        pass
                    try:
                        os.kill(pid, signal.SIGKILL)
                    except ProcessLookupError:
                        pass
                    try:
                        _waited, status = os.waitpid(pid, 0)
                        status_holder.append(status)
                    except ChildProcessError:
                        pass
            try:
                os.close(master_fd)
            except OSError:
                pass

        self.addCleanup(cleanup)
        os.write(master_fd, b"hello from pty\n")
        buffer = bytearray()
        self._pty_until(master_fd, buffer, b"READY")
        self._pty_until(master_fd, buffer, b"GOT:hello from pty")

        deadline = time.monotonic() + 5
        while time.monotonic() < deadline:
            waited, status = os.waitpid(pid, os.WNOHANG)
            if waited:
                status_holder.append(status)
                break
            time.sleep(0.01)
        self.assertTrue(status_holder, "PTY runner did not exit")
        self.assertEqual(os.waitstatus_to_exitcode(status_holder[0]), 0, buffer.decode(errors="replace"))
        self.assertTrue(result_path.exists())

    @unittest.skipUnless(Path("/bin/bash").is_file(), "interactive bash is required")
    def test_shell_ctrl_z_returns_prompt_and_fg_resumes_child(self) -> None:
        wrapper_pgrp = self.base / "wrapper-pgrp"
        child_pgrp = self.base / "child-pgrp"
        continue_count = self.base / "child-continues"
        done = self.base / "job-done"
        child_code = (
            "import os,pathlib,signal,sys\n"
            "stat=pathlib.Path('/proc/self/stat').read_bytes()\n"
            "fields=stat[stat.rfind(b')')+2:].split()\n"
            f"pathlib.Path({str(child_pgrp)!r}).write_text(f'{{os.getpgrp()}} {{int(fields[19])}}')\n"
            "count=0\n"
            "def continued(_sig,_frame):\n"
            "    global count\n"
            "    count += 1\n"
            f"    pathlib.Path({str(continue_count)!r}).write_text(str(count))\n"
            "    print('TOOL_CONTINUED',flush=True)\n"
            "signal.signal(signal.SIGCONT,continued)\n"
            "print('TOOL_READY',flush=True)\n"
            "line=sys.stdin.readline().strip()\n"
            "print('TOOL_DONE:'+line,flush=True)\n"
        )
        helper = self._helper(
            "interactive-helper.py",
            "import os,pathlib,sys\n"
            f"stat=pathlib.Path('/proc/self/stat').read_bytes(); fields=stat[stat.rfind(b')')+2:].split()\n"
            f"pathlib.Path({str(wrapper_pgrp)!r}).write_text(f'{{os.getpgrp()}} {{int(fields[19])}}')\n"
            f"sys.path.insert(0, {str(HERE)!r})\n"
            "import process_runner\n"
            f"result=process_runner.run([sys.executable,'-c',{child_code!r}])\n"
            f"pathlib.Path({str(done)!r}).write_text(str(result.returncode))\n",
        )
        pid, master_fd = pty.fork()
        if pid == 0:
            child_env = os.environ.copy()
            child_env.update({"PS1": "TESTPROMPT> ", "TERM": "dumb", "PROMPT_COMMAND": ""})
            os.execvpe("/bin/bash", ["bash", "--noprofile", "--norc", "-i"], child_env)
        self.assertGreater(pid, 0)
        status_holder: list[int] = []
        buffer = bytearray()

        def kill_group_from_stamp(path: Path) -> None:
            try:
                pid_text, start_time = path.read_text(encoding="ascii").split()
                pgid = int(pid_text)
                with open(f"/proc/{pgid}/stat", "rb") as stat_file:
                    stat = stat_file.read()
                fields = stat[stat.rfind(b")") + 2:].split()
                if (pgid != os.getpgrp() and fields[0] not in (b"Z", b"X")
                        and int(fields[2]) == pgid and str(int(fields[19])) == start_time):
                    os.killpg(pgid, signal.SIGKILL)
            except (FileNotFoundError, ProcessLookupError, ValueError, IndexError):
                pass

        def cleanup() -> None:
            if not status_holder:
                kill_group_from_stamp(child_pgrp)
                kill_group_from_stamp(wrapper_pgrp)
                try:
                    os.kill(pid, signal.SIGTERM)
                except ProcessLookupError:
                    pass
                deadline = time.monotonic() + 1
                while time.monotonic() < deadline:
                    try:
                        waited, status = os.waitpid(pid, os.WNOHANG)
                    except ChildProcessError:
                        break
                    if waited:
                        status_holder.append(status)
                        break
                    time.sleep(0.01)
                if not status_holder:
                    try:
                        os.kill(pid, signal.SIGKILL)
                    except ProcessLookupError:
                        pass
                    try:
                        _waited, status = os.waitpid(pid, 0)
                        status_holder.append(status)
                    except ChildProcessError:
                        pass
            try:
                os.close(master_fd)
            except OSError:
                pass

        self.addCleanup(cleanup)
        self._pty_until(master_fd, buffer, b"TESTPROMPT> ")
        start = len(buffer)
        os.write(master_fd, f"{shlex.quote(sys.executable)} {shlex.quote(str(helper))}\n".encode())
        self._pty_until(master_fd, buffer, b"TOOL_READY", after=start)
        start = len(buffer)
        os.write(master_fd, b"\x1a")
        self._pty_until(master_fd, buffer, b"TESTPROMPT> ", after=start)
        self.assertIn(b"Stopped", buffer[start:])

        start = len(buffer)
        before_bg_continues = int(continue_count.read_text(encoding="ascii")) if continue_count.exists() else 0
        os.write(master_fd, b"bg\n")
        self._pty_until(master_fd, buffer, b"TESTPROMPT> ", after=start)
        deadline = time.monotonic() + 3
        while time.monotonic() < deadline:
            if continue_count.exists() and int(continue_count.read_text(encoding="ascii")) > before_bg_continues:
                break
            time.sleep(0.01)
        self.assertGreater(
            int(continue_count.read_text(encoding="ascii")), before_bg_continues,
            "bg should continue the tool in the background without taking the TTY",
        )

        start = len(buffer)
        os.write(master_fd, b"fg\ncontinued from fg\n")
        self._pty_until(master_fd, buffer, b"TOOL_DONE:continued from fg", after=start)
        self._pty_until(master_fd, buffer, b"TESTPROMPT> ", after=start)
        self.assertTrue(done.exists(), bytes(buffer).decode(errors="replace"))
        self.assertEqual(done.read_text(encoding="ascii"), "0")

        os.write(master_fd, b"exit\n")
        deadline = time.monotonic() + 5
        while time.monotonic() < deadline:
            waited, status = os.waitpid(pid, os.WNOHANG)
            if waited:
                status_holder.append(status)
                break
            time.sleep(0.01)
        self.assertTrue(status_holder, "interactive shell did not exit")
        self.assertEqual(os.waitstatus_to_exitcode(status_holder[0]), 0)

    @unittest.skipUnless(Path("/bin/bash").is_file(), "interactive bash is required")
    def test_background_started_job_can_fg_and_read_input(self) -> None:
        wrapper_pgrp = self.base / "background-wrapper-pgrp"
        child_pgrp = self.base / "background-child-pgrp"
        done = self.base / "background-job-done"
        child_code = (
            "import os,pathlib,sys\n"
            "stat=pathlib.Path('/proc/self/stat').read_bytes()\n"
            "fields=stat[stat.rfind(b')')+2:].split()\n"
            f"pathlib.Path({str(child_pgrp)!r}).write_text(f'{{os.getpgrp()}} {{int(fields[19])}}')\n"
            "print('BACKGROUND_READY',flush=True)\n"
            "line=sys.stdin.readline().strip()\n"
            "print('BACKGROUND_GOT:'+line,flush=True)\n"
        )
        helper = self._helper(
            "background-helper.py",
            "import os,pathlib,sys\n"
            "stat=pathlib.Path('/proc/self/stat').read_bytes(); fields=stat[stat.rfind(b')')+2:].split()\n"
            f"pathlib.Path({str(wrapper_pgrp)!r}).write_text(f'{{os.getpgrp()}} {{int(fields[19])}}')\n"
            f"sys.path.insert(0, {str(HERE)!r})\n"
            "import process_runner\n"
            f"result=process_runner.run([sys.executable,'-B','-c',{child_code!r}],timeout=4)\n"
            f"pathlib.Path({str(done)!r}).write_text(str(result.returncode))\n",
        )
        pid, master_fd = pty.fork()
        if pid == 0:
            child_env = os.environ.copy()
            child_env.update({
                "PS1": "BACKGROUND_PROMPT> ", "TERM": "dumb", "BASH_ENV": "/dev/null",
                "PROMPT_COMMAND": "",
            })
            os.execvpe("/bin/bash", ["bash", "--noprofile", "--norc", "-i"], child_env)
        self.assertGreater(pid, 0)
        status_holder: list[int] = []
        buffer = bytearray()

        def kill_group_from_stamp(path: Path) -> None:
            try:
                pid_text, start_time = path.read_text(encoding="ascii").split()
                pgid = int(pid_text)
                with open(f"/proc/{pgid}/stat", "rb") as stat_file:
                    fields = stat_file.read().split(b")", 1)[1].split()
                if (pgid != os.getpgrp() and fields[0] not in (b"Z", b"X")
                        and int(fields[2]) == pgid and str(int(fields[19])) == start_time):
                    os.killpg(pgid, signal.SIGKILL)
            except (FileNotFoundError, ProcessLookupError, ValueError, IndexError):
                pass

        def cleanup() -> None:
            if not status_holder:
                kill_group_from_stamp(child_pgrp)
                kill_group_from_stamp(wrapper_pgrp)
                try:
                    os.kill(pid, signal.SIGTERM)
                except ProcessLookupError:
                    pass
                deadline = time.monotonic() + 1
                while time.monotonic() < deadline:
                    try:
                        waited, status = os.waitpid(pid, os.WNOHANG)
                    except ChildProcessError:
                        break
                    if waited:
                        status_holder.append(status)
                        break
                    time.sleep(0.01)
                if not status_holder:
                    try:
                        os.kill(pid, signal.SIGKILL)
                    except ProcessLookupError:
                        pass
                    try:
                        _waited, status = os.waitpid(pid, 0)
                        status_holder.append(status)
                    except ChildProcessError:
                        pass
            try:
                os.close(master_fd)
            except OSError:
                pass

        self.addCleanup(cleanup)
        self._pty_until(master_fd, buffer, b"BACKGROUND_PROMPT> ")
        start = len(buffer)
        command = f"{shlex.quote(sys.executable)} -B {shlex.quote(str(helper))} &\n"
        os.write(master_fd, command.encode())
        self._pty_until(master_fd, buffer, b"BACKGROUND_READY", after=start)
        start = len(buffer)
        os.write(master_fd, b"fg\nhello\n")
        self._pty_until(master_fd, buffer, b"BACKGROUND_GOT:hello", after=start, timeout=5)
        self._pty_until(master_fd, buffer, b"BACKGROUND_PROMPT> ", after=start)
        self.assertEqual(done.read_text(encoding="ascii"), "0")

        os.write(master_fd, b"exit\n")
        deadline = time.monotonic() + 5
        while time.monotonic() < deadline:
            waited, status = os.waitpid(pid, os.WNOHANG)
            if waited:
                status_holder.append(status)
                break
            time.sleep(0.01)
        self.assertTrue(status_holder, "interactive shell did not exit")
        self.assertEqual(os.waitstatus_to_exitcode(status_holder[0]), 0)

    def test_passed_lock_fd_keeps_lease_after_supervisor_sigkill(self) -> None:
        lock_path = self.base / "family.lock"
        lock_path.touch()
        ready = self.base / "sigkill-ready"
        late = self.base / "sigkill-late-write"
        child_pid_path = self.base / "sigkill-child-pid"
        worker_ready = self.base / "sigkill-worker-ready"
        comm = "ビルド".encode("utf-8")
        grandchild = (
            "import ctypes,os,pathlib,time; "
            f"ctypes.CDLL(None).prctl(15,{comm!r},0,0,0); "
            "stat=pathlib.Path('/proc/self/stat').read_bytes(); "
            "fields=stat[stat.rfind(b')')+2:].split(); "
            f"pathlib.Path({str(worker_ready)!r}).write_text(f'{{os.getpid()}} {{int(fields[19])}}'); "
            "time.sleep(1.35); "
            f"pathlib.Path({str(late)!r}).write_text('late')"
        )
        child = (
            "import os,pathlib,subprocess,sys,time; "
            f"grandchild=subprocess.Popen([sys.executable,'-c',{grandchild!r}]); "
            f"worker_ready=pathlib.Path({str(worker_ready)!r}); "
            "deadline=time.monotonic()+3\n"
            "while not worker_ready.exists() and time.monotonic()<deadline: time.sleep(0.01)\n"
            "if not worker_ready.exists(): raise SystemExit(4)\n"
            f"pathlib.Path({str(child_pid_path)!r}).write_text(worker_ready.read_text()); "
            f"pathlib.Path({str(ready)!r}).write_text('ready'); time.sleep(0.35)"
        )
        helper = self._helper(
            "lease-helper.py",
            "import fcntl,os,pathlib,sys\n"
            f"sys.path.insert(0, {str(HERE)!r})\n"
            "import process_runner\n"
            f"fd=os.open({str(lock_path)!r},os.O_RDWR)\n"
            "fcntl.flock(fd,fcntl.LOCK_EX)\n"
            f"process_runner.run([sys.executable,'-c',{child!r}],pass_fds=(fd,))\n",
        )
        supervisor = subprocess.Popen([sys.executable, str(helper)], start_new_session=True)
        self.addCleanup(self._stop_helper, supervisor)
        child_pid_holder = [0]
        child_start_holder = [""]

        def cleanup_child() -> None:
            child_pid = child_pid_holder[0]
            if child_pid <= 0:
                return
            try:
                with open(f"/proc/{child_pid}/stat", "rb") as stat_file:
                    stat = stat_file.read()
                fields = stat[stat.rfind(b")") + 2:].split()
                if (fields and fields[0] not in (b"Z", b"X")
                        and str(int(fields[19])) == child_start_holder[0]):
                    os.kill(child_pid, signal.SIGKILL)
            except (FileNotFoundError, ProcessLookupError, ValueError, IndexError):
                pass

        self.addCleanup(cleanup_child)
        self._wait_for(ready, supervisor)
        child_pid_text = child_pid_path.read_text(encoding="ascii").split()
        child_pid_holder[0] = int(child_pid_text[0])
        child_start_holder[0] = child_pid_text[1]
        supervisor.kill()
        supervisor.wait(timeout=3)

        observer = os.open(lock_path, os.O_RDWR)
        try:
            with self.assertRaises(BlockingIOError):
                fcntl.flock(observer, fcntl.LOCK_EX | fcntl.LOCK_NB)
            # The direct child has exited by now; the worker does not inherit
            # the lock fd, so only the out-of-group guardian can retain it.
            time.sleep(0.55)
            with self.assertRaises(BlockingIOError):
                fcntl.flock(observer, fcntl.LOCK_EX | fcntl.LOCK_NB)
            self._wait_for(late)
            deadline = time.monotonic() + 3
            while True:
                try:
                    fcntl.flock(observer, fcntl.LOCK_EX | fcntl.LOCK_NB)
                    break
                except BlockingIOError:
                    if time.monotonic() >= deadline:
                        self.fail("child retained the family lock after exiting")
                    time.sleep(0.01)
        finally:
            os.close(observer)

    def test_passed_lock_fd_keeps_flock_until_child_exits(self) -> None:
        lock_path = self.base / "family.lock"
        fd = os.open(lock_path, os.O_CREAT | os.O_RDWR, 0o600)
        fd_state = [fd]
        self.addCleanup(lambda: os.close(fd_state[0]) if fd_state[0] >= 0 else None)
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        ready = self.base / "lock-ready"
        child = (
            "import pathlib,time; "
            f"pathlib.Path({str(ready)!r}).write_text('ready'); time.sleep(0.6)"
        )
        result_holder: list[subprocess.CompletedProcess] = []
        errors: list[BaseException] = []

        def invoke() -> None:
            try:
                result_holder.append(process_runner.run(
                    [sys.executable, "-c", child], pass_fds=(fd_state[0],),
                ))
            except BaseException as exc:  # surfaced in the test thread below
                errors.append(exc)

        worker = threading.Thread(target=invoke)
        worker.start()
        self.addCleanup(worker.join, 3)
        self._wait_for(ready)
        os.close(fd)
        fd_state[0] = -1
        contender = os.open(lock_path, os.O_RDWR)
        try:
            with self.assertRaises(BlockingIOError):
                fcntl.flock(contender, fcntl.LOCK_EX | fcntl.LOCK_NB)
            worker.join(timeout=3)
            self.assertFalse(worker.is_alive())
            self.assertEqual(errors, [])
            self.assertEqual(result_holder[0].returncode, 0)
            fcntl.flock(contender, fcntl.LOCK_EX | fcntl.LOCK_NB)
        finally:
            os.close(contender)


if __name__ == "__main__":
    unittest.main()
