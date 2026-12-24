#!/bin/bash
set -euo pipefail
if [[ $1 == --queue ]]; then
 exec cargo test --locked --test linux -- overhead:: --ignored --nocapture --test-threads=1
fi
[[ $1 == --check ]]
exec cargo test --locked --test linux -- startup:: --ignored --nocapture --test-threads=1
