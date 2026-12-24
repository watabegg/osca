"""Classify finite builds without parsing or rewriting project scripts."""
from dataclasses import dataclass


@dataclass(frozen=True)
class Limits:
    mode: str = "off"
    slots: int = 2
    wait_seconds: int = 300
    cargo_jobs: int = 4
    test_threads: int = 4
    go_procs: int = 2
    cpu_percent: int = 800

    @classmethod
    def parse(cls, data):
        ranges = {"slots": 64, "wait_seconds": 86400, "cargo_jobs": 1024,
                  "test_threads": 1024, "go_procs": 1024, "cpu_percent": 102400}
        if not isinstance(data, dict) or data.keys() - ranges.keys() - {"mode"}:
            raise ValueError("invalid build_limits keys")
        if data.get("mode", "off") not in ("off", "observe", "enforce"):
            raise ValueError("invalid build_limits.mode")
        for key, high in ranges.items():
            value = data.get(key, getattr(cls, key))
            if type(value) is not int or not 1 <= value <= high:
                raise ValueError(f"build_limits.{key} must be an integer in 1..{high}")
        return cls(**data)


def classify(tool, argv):
    args = list(argv)
    if any(x in ("--watch", "--watchAll", "--help", "-h", "--version")
           or x.startswith(("--watch=", "--watchAll=")) for x in args):
        return None
    node = tool in ("npm", "pnpm")
    if tool == "cargo" and args and args[0].startswith("+"):
        args.pop(0)
    values = {"cargo": {"--color", "--config", "-C"}, "go": {"-C"},
              "golangci-lint": {"--config", "-c"}}.get(tool, set())
    if node:
        values = {"--prefix", "--workspace", "-w", "--filter", "-C", "--dir"}
        if tool == "pnpm":
            values.discard("-w")
    while args and args[0].startswith("-"):
        flag = args.pop(0)
        if flag.partition("=")[0] in values:
            if "=" not in flag:
                if not args:
                    return None
                args.pop(0)
        elif node and flag in ("--silent", "-s", "--workspaces", "--if-present",
                                "--recursive", "-r", "-w", "--workspace-root"):
            continue
        elif tool == "cargo" and flag in ("--quiet", "-q", "-v", "-vv", "--locked",
                                          "--offline", "--frozen"):
            continue
        else:
            return None
    if not args:
        return None
    cmd = args.pop(0)
    if node:
        if cmd in ("run", "run-script"):
            cmd = args[0] if args else ""
            return cmd if cmd in ("build", "test", "lint", "typecheck") else None
        if tool == "pnpm" and cmd in ("build", "lint", "typecheck"):
            return cmd
        return cmd if cmd in ("ci", "install", "i", "test", "t") else None
    commands = {"cargo": ("build", "b", "test", "t", "check", "c", "clippy", "bench", "install"),
                "go": ("build", "test", "install", "vet"), "golangci-lint": ("run",)}
    return cmd if cmd in commands.get(tool, ()) else None


def tune(tool, env, limits):
    if tool == "cargo":
        env.setdefault("CARGO_BUILD_JOBS", str(limits.cargo_jobs))
        env.setdefault("RUST_TEST_THREADS", str(limits.test_threads))
    elif tool in ("go", "golangci-lint"):
        env.setdefault("GOMAXPROCS", str(limits.go_procs))
