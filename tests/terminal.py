"""Drive a real job-control shell against the compiled preview."""
import os
import pathlib
import pty
import select
import shlex
import signal
import tempfile
import time
import json

root = pathlib.Path(__file__).resolve().parents[1]
cli = shlex.quote(str(root / "target/debug/build-cache"))
with tempfile.TemporaryDirectory() as home:
    cfg = json.loads((root / "config.example.json").read_text())
    for key in ("bin_dir", "root", "state_dir", "real_sccache", "real_uv"):
        cfg[key] = home + "/" + key
    cfg["build_limits"]["mode"] = "off"
    path = pathlib.Path(home, ".config/build-cache/config.json")
    path.parent.mkdir(parents=True)
    path.write_text(json.dumps(cfg))
    pid, fd = pty.fork()
    if pid == 0:
        os.execve("/bin/bash", ["bash", "--noprofile", "--norc", "-i"],
                  {"PS1": "SBC> ", "TERM": "dumb", "HOME": home, "PATH": "/usr/bin:/bin"})

    def expect(marker):
        deadline = time.monotonic() + 5
        data = b""
        while marker not in data:
            if not select.select([fd], [], [], max(0, deadline - time.monotonic()))[0]:
                raise AssertionError((marker, data))
            data += os.read(fd, 4096)
        return data

    try:
        expect(b"SBC> ")
        cmd = f"""{cli} run --kind batch -- bash -c 'echo RE"ADY"; read -r x; echo got-$x'"""
        os.write(fd, (cmd + "\n").encode())
        expect(b"READY")
        os.write(fd, b"\x1a")
        assert b"Stopped" in expect(b"SBC> ")
        os.write(fd, b"bg\n")
        expect(b"SBC> ")
        time.sleep(0.15)
        os.write(fd, b"fg\nhello\n")
        assert b"got-hello" in expect(b"SBC> ")
        os.write(fd, (cmd + "\n").encode())
        expect(b"READY")
        os.write(fd, b"\x03")
        expect(b"SBC> ")
        os.write(fd, b"echo status-$?\n")
        assert b"status-130" in expect(b"SBC> ")
    finally:
        os.kill(pid, signal.SIGKILL)
        os.waitpid(pid, 0)
        os.close(fd)
