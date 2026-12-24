#!/bin/bash
set -euo pipefail
home=$(mktemp -d)
trap 'rm -rf "$home"' EXIT
export HOME=$home
id=$(bash scripts/release.sh pin)
bash scripts/release.sh activate "$id"
cd "$home/.local/share"
cp -a "sbc-releases/$id" sbc-releases/broken
echo invalid >> sbc-releases/broken/launcher.py
cd - >/dev/null
if bash scripts/release.sh activate broken; then exit 1; fi
[[ $(readlink "$home/.local/share/build-cache") == */"$id" ]]
bash scripts/release.sh activate "$id"
