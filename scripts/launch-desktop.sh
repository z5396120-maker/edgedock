#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
APP_URL="http://127.0.0.1:3456/"
HEALTH_URL="http://127.0.0.1:3456/api/state"

if ! curl -sf "$HEALTH_URL" >/dev/null 2>&1; then
  echo "Starting VibePlan Studio backend..."
  cd "$ROOT_DIR"
  mkdir -p "$ROOT_DIR/data"
  BACKEND_BIN="$ROOT_DIR/backend/target/release/vibeplan"
  if [ ! -x "$BACKEND_BIN" ]; then
    npm run build:backend
  fi
  VIBEPLAN_ROOT="$ROOT_DIR" nohup "$BACKEND_BIN" serve >>"$ROOT_DIR/data/vibeplan-studio.log" 2>&1 &

  for _ in $(seq 1 10); do
    if curl -sf "$HEALTH_URL" >/dev/null 2>&1; then
      break
    fi
    sleep 0.5
  done

  if ! curl -sf "$HEALTH_URL" >/dev/null 2>&1; then
    echo "Error: VibePlan Studio backend failed to start. Check $ROOT_DIR/data/vibeplan-studio.log" >&2
    exit 1
  fi
fi

CHROME_BIN="/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"
EDGE_BIN="/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge"

if [ -x "$CHROME_BIN" ]; then
  "$CHROME_BIN" --app="$APP_URL" >/dev/null 2>&1 &
elif [ -x "$EDGE_BIN" ]; then
  "$EDGE_BIN" --app="$APP_URL" >/dev/null 2>&1 &
else
  open "$APP_URL"
fi
