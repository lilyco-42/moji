#!/usr/bin/env bash
set -euo pipefail
export MOJI_HOME="$RUNNER_TEMP/moji-test" GDK_BACKEND=x11
./Moji-*-linux-x86_64.AppImage --appimage-extract-and-run >"$RUNNER_TEMP/gui.log" 2>&1 &
pid=$!
trap 'kill "$pid" 2>/dev/null || true' EXIT
for _ in {1..30}; do
  if xdotool search --onlyvisible --name '墨页' >/dev/null; then
    port=$(sed -nE 's|.*127.0.0.1:([0-9]+).*|\1|p' "$RUNNER_TEMP/gui.log" |head -1)
    test -n "$port"
    curl -fsS "http://127.0.0.1:$port/" | grep -qi '<html'
    exit 0
  fi
  sleep 1
done
cat "$RUNNER_TEMP/gui.log"
exit 1
