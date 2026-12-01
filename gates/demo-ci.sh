#!/bin/sh
# Demo gate: shell + exit-code convention (OpenClaw cron-hook compatible).
#   0  = work found  → run
#   10 = nothing new → skip
#   *  = gate broke  → runner policy (fail-open by default)
# The watermark is the runner's last admitted run (overlap already subtracted),
# so this gate keeps no state of its own and a crashed run is re-scanned.
feed="${DEMO_FEED:-$HOME/.hermes/cache/scratch/okdokit-feed.txt}"

[ -f "$feed" ] || { echo "feed missing: $feed" >&2; exit 1; }

mtime=$(python3 -c 'import os,sys; print(int(os.path.getmtime(sys.argv[1])))' "$feed" 2>/dev/null) || {
  echo "cannot stat $feed" >&2; exit 1; }

if [ "$mtime" -le "${GATE_LAST_ADMIT_TS:-0}" ]; then
  exit 10
fi

printf '{"v":1,"decision":"run","reason":"feed updated","context":{"feed":"%s","mtime":%s}}\n' \
  "$feed" "$mtime"
exit 0