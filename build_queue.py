"""A locked ticket is a live job. Its open file description also leases the slot."""
import fcntl
import json
import os
import secrets
import sys
import time
from contextlib import contextmanager

TOKEN = "SBC_BUILD_TICKET"


@contextmanager
def transaction(root):
    root.mkdir(mode=0o700, parents=True, exist_ok=True)
    directory = os.open(root, os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        fcntl.flock(directory, fcntl.LOCK_EX)
        yield
    finally:
        os.close(directory)


def scan(root):
    """Called under the directory lock. Never unlink a ticket with a live lease."""
    jobs = {}
    for path in root.glob("*.job"):
        fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
        try:
            try:
                fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError:
                record = json.loads(os.read(fd, 4096))
                jobs[path.stem] = record
            else:
                path.unlink()
        finally:
            os.close(fd)
    return jobs


class Ticket:
    def __init__(self, root, tool, command, cpu_percent):
        self.cpu_percent = cpu_percent
        self.root = root
        self.key = secrets.token_hex(16)
        self.path = root / (self.key + ".job")
        self.fd = os.open(self.path, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600)
        self.record = dict(tool=tool, command=command, pid=os.getpid(), queued=time.monotonic(),
                           state="waiting")
        try:
            fcntl.flock(self.fd, fcntl.LOCK_EX)
            self.write()
        except BaseException:
            os.close(self.fd)
            raise

    def write(self):
        payload = json.dumps(self.record).encode()
        if os.pwrite(self.fd, payload, 0) != len(payload):
            raise OSError("short build ticket write")
        os.ftruncate(self.fd, len(payload))

    def update(self, **fields):
        with transaction(self.root):
            self.record.update(fields)
            self.write()

    def close(self):
        os.close(self.fd)
        with transaction(self.root):
            scan(self.root)


def acquire(config, tool, command, parent=None):
    limits = config.build_limits
    root = config.state_dir / "build-jobs"
    ticket = None
    notified = False
    try:
        while True:
            with transaction(root):
                jobs = scan(root)
                if ticket is None:
                    if jobs.get(parent, {}).get("state") == "running":
                        return None
                    ticket = Ticket(root, tool, command, limits.cpu_percent)
                    jobs[ticket.key] = ticket.record
                now = time.monotonic()
                if now - ticket.record["queued"] >= limits.wait_seconds:
                    raise TimeoutError("build queue wait expired")
                waiting = sorted((job["queued"], job["pid"], key) for key, job in jobs.items()
                                 if job["state"] == "waiting")
                active = len(jobs) - len(waiting)
                if any(key == ticket.key for _, _, key in waiting[:max(0, limits.slots - active)]):
                    ticket.record.update(state="running", started=now)
                    ticket.write()
                    return ticket
            if not notified:
                print(f"build-cache: waiting for slot ({tool} {command})", file=sys.stderr)
                notified = True
            time.sleep(0.15)
    except BaseException:
        if ticket is not None:
            ticket.close()
        raise


def snapshot(config):
    from build_scope import cpu_max, server_state, matches_quota

    limits = config.build_limits
    result = dict(mode=limits.mode, slots=limits.slots, running=[], waiting=[],
                  cpu_max=cpu_max(), cpu_percent=limits.cpu_percent,
                  sccache=server_state({**os.environ, **config.environment}), degraded=[])
    root = config.state_dir / "build-jobs"
    with transaction(root):
        records = sorted(scan(root).values(), key=lambda r: r["queued"])
    now = time.monotonic()
    for record in records:
        item = {k: record[k] for k in ("pid", "tool", "command")}
        item["wait_seconds"] = round(record.get("started", now) - record["queued"], 2)
        if "started" in record:
            item["elapsed_seconds"] = round(now - record["started"], 2)
            item["scope"] = record.get("scope", "pending")
            if item["scope"] not in ("ok", "pending"):
                result["degraded"].append(item["scope"])
        result[record["state"]].append(item)
    if limits.mode == "enforce" and result["sccache"] in ("outside", "unknown"):
        result["degraded"].append("sccache-" + result["sccache"])
    if (limits.mode == "enforce" and result["cpu_max"]
            and not matches_quota(result["cpu_max"], limits.cpu_percent)):
        result["degraded"].append("quota-mismatch")
    return result


def display(data):
    print(f"{data['mode']}  slots {len(data['running'])}/{data['slots']}  "
          f"waiting {len(data['waiting'])}  CPU {data['cpu_percent']}% "
          f"(cpu.max: {data['cpu_max'] or 'inactive'})  sccache {data['sccache']}")
    for state in ("running", "waiting"):
        for job in data[state]:
            print(f"{state:8} {job['pid']:7}  {job['tool']} {job['command']}  "
                  f"wait {job['wait_seconds']}s  "
                  + (f"run {job['elapsed_seconds']}s  {job['scope']}" if state == "running" else ""))
    for reason in sorted(set(data["degraded"])):
        print(f"warning: {reason}")
