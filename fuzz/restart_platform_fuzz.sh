#!/bin/bash
# Stop platform fuzz jobs, install corpus seeds, rebuild if needed, and restart all entrypoints.
set -euo pipefail

cd "$(dirname "$0")"
export PATH="${HOME}/.wfuzz/bin:${HOME}/.cargo/bin:${PATH}"
export RUSTUP_TOOLCHAIN=nightly

BIN_DIR="wfuzz-fuzz-targets/x86_64-unknown-linux-gnu/release"

pkill -f wfuzz-fuzz-code-rust 2>/dev/null || true
pkill -f 'wfuzz-fuzz-targets/x86_64-unknown-linux-gnu/release/' 2>/dev/null || true
sleep 2

./seed_corpus.sh

# Prefer a light merge: full `wfuzz build` walks every historical crash under
# wfuzz-test-*/ and can stall for a long time once the corpus grows.
ensure_entrypoints() {
  if [ -x synth_entrypoints_json.py ]; then
    python3 synth_entrypoints_json.py
  fi
  if [ -f entrypoints.json ]; then
    wfuzz entrypoints-merge -w wfuzz.json -e entrypoints.json
    python3 extract_entrypoints_list.py wfuzz.json entrypoints_list.txt
    return 0
  fi
  return 1
}

missing_bins=0
if [ -f entrypoints_list.txt ]; then
  while read -r ep; do
    [ -n "$ep" ] || continue
    if [ ! -x "${BIN_DIR}/${ep}" ]; then
      missing_bins=1
      break
    fi
  done < entrypoints_list.txt
else
  missing_bins=1
fi

if [ "${FORCE_FULL_BUILD:-0}" = "1" ] || [ "$missing_bins" = "1" ]; then
  echo "==> full fuzz_build (FORCE_FULL_BUILD=${FORCE_FULL_BUILD:-0} missing_bins=${missing_bins})"
  echo "    note: output goes to /tmp/wfuzz-build.log (may be slow if many old crashes exist)"
  ./fuzz_build.sh >/tmp/wfuzz-build.log 2>&1
  tail -8 /tmp/wfuzz-build.log
else
  echo "==> binaries present; skipping full wfuzz build (set FORCE_FULL_BUILD=1 to force)"
  ensure_entrypoints || {
    echo "warn: light merge failed; falling back to fuzz_build.sh" >&2
    ./fuzz_build.sh >/tmp/wfuzz-build.log 2>&1
    tail -8 /tmp/wfuzz-build.log
  }
fi

mkdir -p platform-runs
mapfile -t entrypoints < entrypoints_list.txt

# Avoid `ls -td wfuzz-test-*` — with tens of thousands of historical dirs on
# NFS it can stall for minutes per entrypoint and leave the platform looking
# "未启动" while restart is stuck mid-list.
find_test_dir_for_ep() {
  local ep="$1"
  local since_epoch="$2"
  python3 - <<'PY' "$ep" "$since_epoch"
import json, os, sys, time
ep, since = sys.argv[1], float(sys.argv[2])
best = None
best_mtime = -1.0
# Only consider recently touched test dirs (started after `since`).
root = "."
try:
    names = os.listdir(root)
except OSError:
    names = []
for name in names:
    if not name.startswith("wfuzz-test-"):
        continue
    path = os.path.join(root, name)
    try:
        mtime = os.path.getmtime(path)
    except OSError:
        continue
    if mtime + 5 < since:
        continue
    cfg = os.path.join(path, "1", "fuzzers-config.json")
    if not os.path.isfile(cfg):
        continue
    try:
        env = json.load(open(cfg)).get("env", {})
    except Exception:
        continue
    if env.get("WFUZZ_TEST_ENTRYPOINT") != ep:
        continue
    if mtime >= best_mtime:
        best, best_mtime = path, mtime
if best:
    print(best)
PY
}

declare -A test_dir_for

for ep in "${entrypoints[@]}"; do
  [ -n "$ep" ] || continue
  log="platform-runs/${ep}.log"
  : > "$log"
  start_epoch=$(date +%s)
  nohup env WFUZZ_TEST_ENTRYPOINT="$ep" wfuzz fuzz >>"$log" 2>&1 &
  echo "started $ep pid=$!"
  sleep 2

  latest=""
  for _ in $(seq 1 40); do
    latest=$(find_test_dir_for_ep "$ep" "$start_epoch" || true)
    if [ -n "$latest" ]; then
      break
    fi
    sleep 1
  done

  if [ -z "$latest" ]; then
    echo "warn: could not locate wfuzz-test dir for $ep (fuzz may still be running; seeds not copied)" >&2
    continue
  fi

  test_dir_for[$ep]="$latest"
  mkdir -p "$latest/1/input"
  if [ -d "corpus/$ep" ]; then
    # Prefer python bulk copy — `cp corpus/*` can hang on flaky mounts.
    python3 - <<PY "$latest/1/input" "corpus/$ep"
import os, shutil, sys
dst, src = sys.argv[1], sys.argv[2]
os.makedirs(dst, exist_ok=True)
n = 0
for name in os.listdir(src):
    s = os.path.join(src, name)
    if not os.path.isfile(s):
        continue
    d = os.path.join(dst, name)
    tmp = d + ".tmp"
    try:
        shutil.copyfile(s, tmp)
        os.replace(tmp, d)
        n += 1
    except OSError as e:
        print(f"warn copy {s}: {e}", file=sys.stderr)
print(n)
PY
  fi
  echo "  -> $latest"
done

echo ""
echo "restarted ${#entrypoints[@]} entrypoints with corpus seeds"
proj=$(python3 -c "import json;print(json.load(open('wfuzz.json'))['project'])")
echo "note: if platform UI still shows 未启动, open project '${proj}' and click 启动 (local wfuzz fuzz alone may not flip project status)"
