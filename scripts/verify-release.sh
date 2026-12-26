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
isolated "$PWD/target/debug/osca" install --apply
cli=$base/.local/bin/osca
[[ ! -L "$base/.local/bin/build-cache" && ! -e "$base/.local/bin/build-cache" ]]
isolated "$cli" jobs --json
isolated "$cli" clean --json --apply
isolated "$base/.local/share/build-cache/wrappers/go" version | grep -qx stub
first=$(readlink "$base/.local/share/build-cache")
isolated "$cli" install --apply
live=$base/.local/share/build-cache
second=$(readlink "$live")
[[ "$first" != "$second" ]]
check_generation() {
  [[ $(readlink -f "$cli") == "$1/osca" ]]
  [[ $(readlink -f "$live/wrappers/go") == "$1/osca" ]]
  isolated "$cli" doctor --json | grep -Fq "\"executable\":\"$1/osca\""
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
