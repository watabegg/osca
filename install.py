#!/usr/bin/env python3
"""Install the local cache policy without changing project files."""
import datetime
import json
import os
from pathlib import Path
import re
import shlex
import shutil
import subprocess
import tomllib

HOME_DIR = Path.home()
BASE = (HOME_DIR / '.local/share/build-cache').resolve()
CONFIG_DIR = HOME_DIR / '.config/build-cache'
CONFIG = json.loads((CONFIG_DIR / 'config.json').read_text())
STAMP = datetime.datetime.now().strftime('%Y%m%dT%H%M%S')
BACKUP = Path(CONFIG['state_dir']) / 'backups' / STAMP
BACKUP.mkdir(parents=True, mode=0o700, exist_ok=True)
BACKUP.chmod(0o700)
manifest = {}

# Refuse unrelated executables before changing any active settings.
for path, expected in [(Path(CONFIG['bin_dir']) / name, BASE / 'launcher.py')
                       for name in CONFIG['tools']] + [(HOME_DIR / '.local/bin/build-cache', BASE / 'manager.py')]:
    if (path.exists() or path.is_symlink()) and path.resolve() != expected:
        raise SystemExit(f'Refusing to replace unrelated command: {path}')


def save(path, content, mode=None):
    path = Path(path).expanduser()
    # Shared Codex/Claude instruction files may be symlinks.
    path = path.resolve()
    before = path.read_bytes() if path.exists() else None
    data = content.encode()
    if before == data:
        return
    if str(path) not in manifest:
        if before is not None:
            target = BACKUP / str(len(manifest))
            target.write_bytes(before)
            target.chmod(0o600)
            manifest[str(path)] = str(target)
        else:
            manifest[str(path)] = None
    (BACKUP / 'manifest.json').write_text(json.dumps(manifest, indent=2) + '\n')
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(data)
    if mode is not None:
        path.chmod(mode)


def replace_table_values(text, section, values):
    pattern = re.compile(r'(?m)^\[' + re.escape(section) + r'\]\s*\n([\s\S]*?)(?=^\[|\Z)')
    match = pattern.search(text)
    body = match.group(1) if match else ''
    for key, value in values.items():
        line = f'{key} = {json.dumps(value, ensure_ascii=False)}\n'
        key_pattern = re.compile(r'(?m)^' + re.escape(key) + r'\s*=.*\n?')
        if key_pattern.search(body):
            body = key_pattern.sub(lambda _: line, body)
        else:
            body = (body.rstrip() + '\n' if body.strip() else '') + line
    replacement = '[' + section + ']\n' + body.rstrip() + '\n\n'
    return (text[:match.start()] + replacement + text[match.end():] if match
            else (text.rstrip() + '\n\n' if text.strip() else '') + replacement)


def marked_block(path, block, before=None, marker='shared-build-cache'):
    path = Path(path)
    text = path.read_text() if path.exists() else ''
    start, end = '# BEGIN ' + marker, '# END ' + marker
    new = start + '\n' + block.rstrip() + '\n' + end + '\n'
    pattern = re.compile(r'(?m)^' + re.escape(start) + r'\n[\s\S]*?^' + re.escape(end) + r'(?:\n|$)')
    if pattern.search(text):
        text = pattern.sub(lambda _: new, text)
    elif before and before in text:
        text = text.replace(before, new + '\n' + before, 1)
    else:
        text = text.rstrip() + '\n\n' + new
    save(path, text)


for name in ('manager.py', 'launcher.py'):
    if not (BASE / name).is_file():
        raise SystemExit(f'Missing {name}; not activating incomplete install')
    (BASE / name).chmod(0o755)

env = CONFIG['environment']
shell = '# Generated from ~/.config/build-cache/config.json by install.py\n'
shell += '\n'.join('export ' + key + '=' + shlex.quote(value) for key, value in env.items()) + '\n'
shell += 'export BASH_ENV=' + shlex.quote(str(CONFIG_DIR / 'shell.sh')) + '\n'
shell += 'case "$PATH" in\n'
shell += '  ' + shlex.quote(CONFIG['bin_dir']) + ':*) ;;\n'
shell += '  *) export PATH=' + shlex.quote(CONFIG['bin_dir']) + ':"$PATH" ;;\n'
shell += 'esac\n'
save(CONFIG_DIR / 'shell.sh', shell, 0o644)
source_line = '[ ! -r "$HOME/.config/build-cache/shell.sh" ] || . "$HOME/.config/build-cache/shell.sh"'
marked_block(HOME_DIR / '.bashrc', source_line, before='# Interactive shell setup below.')
marked_block(HOME_DIR / '.bashrc', source_line, marker='shared-build-cache-interactive-path')
marked_block(HOME_DIR / '.profile', source_line)

# Non-interactive Agent shells do not necessarily source .bashrc.
agent_env = dict(env, BASH_ENV=str(CONFIG_DIR / 'shell.sh'))
codex = HOME_DIR / '.codex/config.toml'
text = replace_table_values(codex.read_text(), 'shell_environment_policy.set', agent_env)
parsed = tomllib.loads(text)
roots = parsed.get('sandbox_workspace_write', {}).get('writable_roots', [])
for path in (CONFIG['root'], CONFIG['state_dir']):
    if path not in roots:
        roots.append(path)
text = replace_table_values(text, 'sandbox_workspace_write', {'writable_roots': roots})
tomllib.loads(text)
save(codex, text)

claude = HOME_DIR / '.claude/settings.json'
settings = json.loads(claude.read_text())
settings.setdefault('env', {}).update(agent_env)
save(claude, json.dumps(settings, ensure_ascii=False, indent=2) + '\n')

# Native defaults also cover programs started without a shell. Environment
# overrides remain possible for intentionally isolated build reproductions.
cargo = HOME_DIR / '.cargo/config.toml'
text = cargo.read_text() if cargo.exists() else ''
text = replace_table_values(text, 'build', {
    'build-dir': env['CARGO_BUILD_BUILD_DIR'],
    'rustc-wrapper': env['RUSTC_WRAPPER'],
    'incremental': False,
})
text = replace_table_values(text, 'env', {k: env[k] for k in ('SCCACHE_DIR', 'SCCACHE_CACHE_SIZE')})
tomllib.loads(text)
save(cargo, text)

go_env_file = HOME_DIR / '.config/go/env'
old_go_env = go_env_file.read_text() if go_env_file.exists() else ''
new_go_env = old_go_env
for key in ('GOCACHE', 'GOTMPDIR', 'GOMODCACHE'):
    pattern = re.compile(r'(?m)^' + key + '=.*\n?')
    line = key + '=' + env[key] + '\n'
    new_go_env = pattern.sub(lambda _: line, new_go_env) if pattern.search(new_go_env) else new_go_env.rstrip() + '\n' + line
save(go_env_file, new_go_env.lstrip('\n'))

systemd_env = '\n'.join(key + '=' + value for key, value in agent_env.items()) + '\n'
systemd_env += 'PATH=' + CONFIG['bin_dir'] + ':${PATH}\n'
save(HOME_DIR / '.config/environment.d/60-build-cache.conf', systemd_env)

real_path = os.pathsep.join(p for p in os.environ.get('PATH', '').split(os.pathsep)
                           if Path(p or '.').resolve() != Path(CONFIG['bin_dir']).resolve())
for name in CONFIG['tools']:
    path = Path(CONFIG['bin_dir']) / name
    # Do not make `command -v` advertise tools that are not installed.
    if shutil.which(name, path=real_path) is None:
        if path.is_symlink() and path.resolve() == BASE / 'launcher.py':
            path.unlink()
        continue
    if path.is_symlink() and path.resolve() == BASE / 'launcher.py':
        continue
    if path.exists() or path.is_symlink():
        raise SystemExit(f'Refusing to replace existing launcher: {path}')
    path.symlink_to(BASE / 'launcher.py')
command = HOME_DIR / '.local/bin/build-cache'
if not command.exists() and not command.is_symlink():
    command.symlink_to(BASE / 'manager.py')
elif command.resolve() != BASE / 'manager.py':
    raise SystemExit('Existing unrelated build-cache command')

service = '''[Unit]
Description=Prune shared build caches (7 days unused, 40 GiB target)

[Service]
Type=oneshot
ExecStart=/usr/bin/python3 %h/.local/share/build-cache/manager.py clean --apply --json
Nice=15
IOSchedulingClass=idle
TimeoutStartSec=10min
'''
timer = '''[Unit]
Description=Daily shared build cache cleanup

[Timer]
OnCalendar=daily
Persistent=true
RandomizedDelaySec=30min

[Install]
WantedBy=timers.target
'''
save(HOME_DIR / '.config/systemd/user/build-cache-clean.service', service)
save(HOME_DIR / '.config/systemd/user/build-cache-clean.timer', timer)

rules = '''- Go / Rust / npm / uv 等のキャッシュは `~/.cache/build-cache/` の共通設定を使う。通常は PATH 上のツールを呼び、タスク固有の GOCACHE・GOTMPDIR・Cargo build-dir を作らない。
- キャッシュの使用量は `build-cache status`、削除予定は `build-cache clean` で確認する。自動掃除は7日未使用・合計40GiB目安。プロジェクトの成果物や依存ソースは対象外。
- 隔離キャッシュが再現実験に必要な場合だけ `BUILD_CACHE_BYPASS=1` と明示的な保存先を使い、実験後に自分の一時キャッシュを削除する。キャッシュ問題の調査でも共有設定を恒久的に外さない。
- 詳細: `/home/watabegg/.local/share/build-cache/README.md`。既存プロセスへの設定反映にはシェル／Agentの再起動が必要。'''
rules = rules.replace('/home/watabegg', str(HOME_DIR))
marked_block(HOME_DIR / '.codex/AGENTS.md', rules)
(BACKUP / 'manifest.json').write_text(json.dumps(manifest, indent=2) + '\n')
subprocess.run(['systemctl', '--user', 'daemon-reload'], check=True)
# Import only cache-related settings; never dump or import unrelated secrets.
subprocess.run(['systemctl', '--user', 'set-environment', *[k + '=' + v for k, v in agent_env.items()]], check=True)
subprocess.run(['systemctl', '--user', 'enable', '--now', 'build-cache-clean.timer'], check=True)
print('Installed cache policy. Backups:', BACKUP)
