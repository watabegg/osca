#!/usr/bin/env bash
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd -P)
bin=$root/target/preview
export SBC_PREVIEW_PRESSURE=${SBC_PREVIEW_PRESSURE:-observe}
if [[ ${1:-} != prepare && ! -x "$bin/osca" ]]; then
  echo "Run $root/scripts/preview.sh prepare first" >&2
  exit 2
fi
case ${1:-} in
  prepare)
    (cd "$root" && cargo build --locked)
    mkdir -p "$bin"
    if [[ -L "$bin/build-cache" ]]; then
      case $(readlink "$bin/build-cache") in
        ../debug/osca|../debug/build-cache) rm "$bin/build-cache" ;;
      esac
    fi
    for tool in osca cargo go golangci-lint npm npx pnpm turbo uv uvx pip pip3; do
      ln -sfnT ../debug/osca "$bin/$tool"
    done
    exit 0 ;;
  jobs|stats|simulate|explain|doctor|status|run|--help) ;;
  --) shift; (( $# )) || exit 2
      case $1 in cargo|go|golangci-lint|npm|npx|pnpm|turbo|uv|uvx|pip|pip3) ;;
        *) echo 'Specify a wrapped tool, or use run --kind batch|watch -- COMMAND' >&2; exit 2 ;;
      esac
      export PATH="$bin:$PATH"
      tool=$1; shift
      exec "$bin/$tool" "$@" ;;
  *) echo 'preview.sh prepare | jobs | doctor | stats | status | -- TOOL ... | run --kind batch|watch -- COMMAND' >&2; exit 2 ;;
esac
export PATH="$bin:$PATH"
exec "$bin/osca" "$@"
