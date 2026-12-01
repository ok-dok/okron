#!/usr/bin/env python3
"""Demo gate that always breaks — used to verify the fail-open / fail-closed policy."""

import sys

print("simulated collector failure: credentials expired", file=sys.stderr)
sys.exit(3)