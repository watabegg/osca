#!/bin/bash
# Pin one complete generation. No directory traversal of the developer checkout.
set -euo pipefail
cd "$(dirname "$0")/.."
base="$HOME/.local/share"
live="$base/build-cache"
mkdir -p "$base/sbc-releases"
exec 9>"$base/sbc-releases/switch.lock"
flock -n -x 9 || exit 75
case ${1:-} in
pin)
  id=$(git rev-parse HEAD)
  dir="$base/sbc-releases/$id"
  if [[ ! -d "$dir" ]]; then
    stage=$(mktemp -d "$base/sbc-releases/.stage.XXXXXX")
    trap 'rm -rf -- "$stage"' EXIT
    git archive HEAD bootstrap.py build_policy.py build_queue.py build_scope.py install.py launcher.py manager.py process_runner.py tool_resolution.py config.example.json README.md | tar -xC "$stage"
    mkdir "$stage/bin" "$stage/wrappers"
    cp bin/sccache "$stage/bin/"
    for file in wrappers/*; do
      [[ -L "$file" ]] || exit 1
      ln -s ../launcher.py "$stage/$file"
    done
    (cd "$stage"; sha256sum *.py *.json bin/sccache > checksums)
    mv -T "$stage" "$dir"
  fi
  echo "$id"
  exit 0;;
activate)
  [[ "$2" =~ ^[a-zA-Z0-9_-]+$ ]] || exit 2
  dir="$base/sbc-releases/$2"
  [[ -d "$dir" && ! -L "$dir" ]]
  (cd "$dir"; sha256sum --status -c checksums; ./manager.py --help >/dev/null)
  [[ ! -e "$live" || -L "$live" ]] || exit 1
  ln -s "$dir" "$base/.sbc-switch-$$"
  mv -Tf "$base/.sbc-switch-$$" "$live";;
*) echo 'release.sh pin | activate ID' >&2; exit 2;;
esac
