#!/usr/bin/env python3
"""Set up this personal cache policy from a home-directory checkout."""

from __future__ import annotations

import argparse
import hashlib
import io
import json
import os
from pathlib import Path
import platform
import subprocess
import sys
import tarfile
import urllib.request

try:
    from . import manager, tool_resolution
except ImportError:  # Running this file directly from a checkout.
    import manager
    import tool_resolution


SCCACHE_VERSION = "v0.18.0"
SCCACHE_SHA256 = "45f1447fbe231e3037bde351ef70677dd212216c8d62ae7ca409fecc4d6acc89"
SCCACHE_URL = (
    "https://github.com/mozilla/sccache/releases/download/"
    f"{SCCACHE_VERSION}/sccache-{SCCACHE_VERSION}-x86_64-unknown-linux-musl.tar.gz"
)


def _rebase(value: object, home: Path) -> object:
    if isinstance(value, str):
        return value.replace("/home/watabegg/", str(home) + "/")
    if isinstance(value, dict):
        return {key: _rebase(item, home) for key, item in value.items()}
    if isinstance(value, list):
        return [_rebase(item, home) for item in value]
    return value


def _validate_real_uv(config: manager.Config, *, launcher_path: Path) -> None:
    if tool_resolution.is_dispatcher_path(
        config.real_uv,
        wrapper_dir=config.bin_dir,
        launcher_path=launcher_path,
    ):
        raise manager.ConfigError(
            f"real_uv must name the uv executable, not mise or a build-cache wrapper: "
            f"{config.real_uv}"
        )


def prepare_config(
    *,
    repo: Path,
    home: Path,
    environ: dict[str, str],
) -> tuple[manager.Config, dict[str, object] | None]:
    """Load an existing config or validate a generated candidate without setup writes."""
    config_file = home / ".config/build-cache/config.json"
    launcher_path = repo / "launcher.py"
    if config_file.exists():
        config = manager.load_config(config_file)
        _validate_real_uv(config, launcher_path=launcher_path)
        return config, None

    try:
        example = json.loads((repo / "config.example.json").read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError, UnicodeError) as exc:
        raise manager.ConfigError(f"cannot read example config: {exc}") from exc
    candidate = _rebase(example, home)
    if not isinstance(candidate, dict):
        raise manager.ConfigError("example config must be a JSON object")

    # Validate against the eventual config path (including path-overlap checks)
    # without creating that file.
    config = manager.load_config(config_file, data=candidate)

    uv = tool_resolution.resolve_tool(
        "uv",
        wrapper_dir=config.bin_dir,
        environ=environ,
        launcher_path=launcher_path,
    )
    if uv is None:
        raise SystemExit("Install uv before bootstrapping this policy")
    candidate["real_uv"] = uv

    config = manager.load_config(config_file, data=candidate)
    _validate_real_uv(config, launcher_path=launcher_path)
    return config, candidate


def _run_installer(repo: Path) -> None:
    subprocess.run([sys.executable, str(repo / "install.py")], check=True)


def bootstrap(
    *,
    repo: Path | None = None,
    home: Path | None = None,
    environ: dict[str, str] | None = None,
    installer=None,
) -> None:
    checkout = Path(__file__).resolve().parent if repo is None else Path(repo)
    home_dir = Path.home() if home is None else Path(home)
    source_env = dict(os.environ if environ is None else environ)

    # Resolve and validate the complete config before creating runtime links,
    # cache directories, downloaded binaries, or settings files.
    config, generated = prepare_config(
        repo=checkout,
        home=home_dir,
        environ=source_env,
    )

    runtime = home_dir / ".local/share/build-cache"
    if runtime.exists() or runtime.is_symlink():
        if runtime.resolve() != checkout.resolve():
            raise SystemExit(
                f"{runtime} already points elsewhere; preserve it and resolve the conflict first"
            )

    config_file = home_dir / ".config/build-cache/config.json"
    if generated is not None:
        config_file.parent.mkdir(parents=True, exist_ok=True)
        config_file.write_text(
            json.dumps(generated, ensure_ascii=False, indent=2) + "\n",
            encoding="utf-8",
        )
    if not runtime.exists() and not runtime.is_symlink():
        runtime.parent.mkdir(parents=True, exist_ok=True)
        runtime.symlink_to(checkout, target_is_directory=True)

    for entry in config.entries:
        (config.root / entry.relative).mkdir(parents=True, exist_ok=True)
    for directory in (config.bin_dir, config.state_dir):
        directory.mkdir(parents=True, exist_ok=True)

    binary = config.real_sccache
    if not binary.exists():
        if platform.system() != "Linux" or platform.machine() != "x86_64":
            raise SystemExit("This bootstrap bundles an x86_64 Linux sccache download only")
        archive = urllib.request.urlopen(SCCACHE_URL, timeout=60).read()
        if hashlib.sha256(archive).hexdigest() != SCCACHE_SHA256:
            raise SystemExit("sccache archive checksum mismatch")
        with tarfile.open(fileobj=io.BytesIO(archive), mode="r:gz") as package:
            member = next(
                item for item in package.getmembers()
                if item.isfile() and item.name.endswith("/sccache")
            )
            binary.parent.mkdir(parents=True, exist_ok=True)
            binary.write_bytes(package.extractfile(member).read())
            binary.chmod(0o755)

    (installer or _run_installer)(checkout)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.parse_args()
    bootstrap()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
