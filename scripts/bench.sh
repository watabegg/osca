#!/bin/bash
set -euo pipefail
if [[ $1 == --queue ]]; then
 exec cargo test --locked --test overhead -- --ignored --nocapture --test-threads=1
fi
[[ $1 == --check ]]
cargo build --locked
python3 -B - <<'PY'
import os,tempfile,subprocess,time,statistics,pathlib,shutil
with tempfile.TemporaryDirectory() as d:
 for name,arg in [('cargo','--version'),('go','version')]:
  direct=shutil.which(name,path=':'.join(p for p in os.get_exec_path() if 'build-cache/wrappers' not in p))
  wrap=pathlib.Path(d)/name
  wrap.symlink_to(pathlib.Path('target/debug/build-cache').resolve())
  def test(exe):
   t=time.monotonic_ns()
   out=subprocess.check_output([exe,arg])
   return (time.monotonic_ns()-t)/1e6,out
  samples=[]
  for i in range(31):
   a,b=test(direct);c,e=test(wrap)
   assert b==e
   if i:samples.append(c-a)
  med=statistics.median(samples);p95=sorted(samples)[28]
  print(name,'median',med,'p95',p95)
  assert med<=10 and p95<=25
PY
