#!/bin/bash
set -euo pipefail
cargo build --locked
base=$(mktemp -d)
trap 'rm -rf "$base"' EXIT
mkdir "$base/tools"
for n in sccache uv go; do printf '#!/bin/sh\necho stub\n' > "$base/tools/$n"; chmod +x "$base/tools/$n"; done
function isolated() {
 env -i HOME="$base" PATH="$base/tools" "$@"
}
isolated "$PWD/target/debug/build-cache" install --apply
cli=$base/.local/bin/build-cache
isolated "$cli" jobs --json
isolated "$cli" clean --json --apply
isolated "$base/.local/share/build-cache/wrappers/go" version | grep -qx stub
first=$(readlink "$base/.local/share/build-cache")
isolated "$cli" install --apply
live=$base/.local/share/build-cache
second=$(readlink "$live")
[[ "$first" != "$second" ]]
check_generation() {
  [[ $(readlink -f "$cli") == "$1/build-cache" ]]
  [[ $(readlink -f "$live/wrappers/go") == "$1/build-cache" ]]
  isolated "$cli" doctor --json | grep -Fq "\"executable\":\"$1/build-cache\""
  isolated "$live/wrappers/go" version | grep -qx stub
}
check_generation "$second"
# A failed validation must leave both the CLI and wrappers on the last good version.
cp "$base/.cargo/config.toml" "$base/original.toml"
printf 'invalid = [' > "$base/.cargo/config.toml"
if isolated "$cli" install --apply; then exit 1; fi
mv "$base/original.toml" "$base/.cargo/config.toml"
check_generation "$second"
for generation in "$first" "$second"; do
  ln -s "$generation" "$base/switch"
  mv -Tf "$base/switch" "$live"
  check_generation "$generation"
  isolated "$cli" status --json
done

# Rehearse the two different CLI targets with no jobs in flight. Only the
# disposable HOME above is switched. Both releases read exactly the same config.
config=$base/.config/build-cache/config.json
cp "$config" "$base/config.before"
legacy=$(HOME="$base" bash scripts/release.sh pin)
check_legacy() {
  HOME="$base" bash scripts/release.sh activate "$legacy"
  ln -sfnT "$live/manager.py" "$cli"
  [[ $(readlink -f "$cli") == "$base/.local/share/sbc-releases/$legacy/manager.py" ]]
  env -i HOME="$base" PATH="$base/tools:/usr/bin:/bin" "$cli" jobs --json
  env -i HOME="$base" PATH="$base/tools:/usr/bin:/bin" "$live/wrappers/go" version | grep -qx stub
  cmp "$config" "$base/config.before"
}
check_legacy
ln -s "$second" "$base/switch"
mv -Tf "$base/switch" "$live"
ln -sfnT "$live/build-cache" "$cli"
check_generation "$second"
cmp "$config" "$base/config.before"
check_legacy
