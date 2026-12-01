#!/usr/bin/env python3
"""Demo gate: admit the job only when the inbox holds files newer than the last admission.

The watermark comes from the runner (GATE_LAST_ADMIT_TS) and already subtracts an
overlap window, so a crashed run's items are re-scanned instead of silently lost.
"""

import json
import os
import sys
import time
from pathlib import Path

inbox = Path(os.environ.get("DEMO_INBOX", str(Path.home() / ".hermes/cache/scratch/okdokit-inbox")))
since = float(os.environ.get("GATE_LAST_ADMIT_TS") or 0)

if not inbox.is_dir():
    print(json.dumps({"v": 1, "decision": "skip", "reason": f"no inbox at {inbox}"}))
    sys.exit(0)

files = sorted(
    (p for p in inbox.iterdir() if p.is_file() and p.stat().st_mtime > since),
    key=lambda p: p.stat().st_mtime,
)

if not files:
    print(json.dumps({"v": 1, "decision": "skip", "reason": "inbox: nothing new"}))
    sys.exit(0)

print(json.dumps({
    "v": 1,
    "decision": "run",
    "reason": f"{len(files)} new file(s) since watermark",
    "context": {
        "inbox": str(inbox),
        "new_files": [p.name for p in files],
        "newest_at": time.strftime("%Y-%m-%d %H:%M", time.localtime(files[-1].stat().st_mtime)),
    },
}))