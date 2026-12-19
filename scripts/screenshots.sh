#!/usr/bin/env bash
# Re-render the README screenshots from built-in deterministic demo fixtures.
# Usage: scripts/screenshots.sh   (requires a debug build: cargo build)
set -euo pipefail
cd "$(dirname "$0")/.."
BIN="${MIRA_BIN:-target/debug/mira}"
OUT="${MIRA_SHOTS:-/tmp/mira-shots}"
mkdir -p "$OUT"
shoot() {
  local state="$1" name="$2"
  rm -f "$OUT/$name.png"
  ( MIRA_SHOT="$OUT/$name.png" MIRA_SHOT_STATE="$state" MIRA_SHOT_DELAY_MS=1100 \
      "$BIN" --name "林墨的 MacBook Pro" --data-dir /tmp/mira-shot-data \
      --download-dir /tmp/mira-shot-downloads > "$OUT/$name.log" 2>&1 & )
  for _ in $(seq 1 60); do [ -s "$OUT/$name.png" ] && break; sleep 0.2; done
  [ -s "$OUT/$name.png" ] || { echo "failed: $state"; cat "$OUT/$name.log"; return 1; }
  sleep 0.3
}
for s in transfer-empty transfer-files transfer-active transfer-done transfer-waiting \
         transfer-incoming screen-idle screen-sharing screen-waiting screen-watching \
         screen-menu screen-view-request connect-dialog settings; do
  shoot "$s" "$s"
done
echo "Screenshots rendered to $OUT"
