#!/bin/bash
set -euo pipefail
[[ $1 == --check ]]
git diff --exit-code HEAD -- '*.py'
build-cache jobs --json | python3 -c 'import json,sys; assert {"slots","running","waiting","mode"} <= json.load(sys.stdin).keys()'
cargo --version
go version
