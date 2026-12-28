#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BIN_DIR="${PREFIX:-$HOME/.local/bin}"

echo "==> Building okron (release)..."
cargo build --release --manifest-path "$REPO_ROOT/Cargo.toml"

mkdir -p "$BIN_DIR"
TMP_BIN="$BIN_DIR/.okron.$$.tmp"
cp "$REPO_ROOT/target/release/okron" "$TMP_BIN"
chmod 0755 "$TMP_BIN"
mv -f "$TMP_BIN" "$BIN_DIR/okron"

# Remove stale legacy `okcron` symlink if it points to `okron` (never touch `okdo`).
if [ -L "$BIN_DIR/okcron" ] && [ "$(readlink "$BIN_DIR/okcron")" = "okron" ]; then
  rm -f "$BIN_DIR/okcron"
  echo "==> Removed legacy alias: $BIN_DIR/okcron"
fi

echo "==> Installed binary : $BIN_DIR/okron ($("$BIN_DIR/okron" --version))"

echo "==> Installing shell completions..."
if ! "$BIN_DIR/okron" completions --install; then
  echo "warning: automatic shell completion install skipped; run 'okron completions --help' manually." >&2
fi
