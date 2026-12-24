#!/usr/bin/env bash
# Checks what the README promises about docker/compose.demo.yml. Needs the image already built.
set -euo pipefail

demo() { docker compose -f docker/compose.demo.yml "$@"; }
fail() { echo "FAIL: $1" >&2; demo logs >&2; exit 1; }
last_on_air() { demo logs engine | grep -o '"on_air":"[a-z]*"' | tail -n 1 || true; }
reconnections() { demo logs engine | grep -c '"state":"reconnecting"' || true; }

wait_for() {
  for _ in $(seq 30); do
    if [[ "$(last_on_air)" == "\"on_air\":\"$1\"" ]]; then return; fi
    sleep 1
  done
  fail "$1 did not go on air"
}

trap 'demo down >/dev/null 2>&1' EXIT
demo up -d --no-build
wait_for live
before=$(reconnections)
demo stop camera
wait_for slate
demo start camera
wait_for live
for name in portuguese english; do
  demo exec -T server timeout 20 ffmpeg -nostdin -v error -i "rtmp://127.0.0.1:1935/live/$name" -t 3 -f null - \
    || fail "$name does not play"
done
[[ "$(reconnections)" == "$before" ]] || fail "a destination dropped with the camera"
echo "PASS: live, slate, live, with both streams up"
