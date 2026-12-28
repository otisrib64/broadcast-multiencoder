#!/usr/bin/env bash
# Builds the stand-in for Blackmagic's driver: tests/decklink/build.sh <output folder>
#
# The interface comes from GStreamer's copy of the DeckLink SDK headers, the ones its plugin was
# built with. They are downloaded instead of kept here because they carry Blackmagic's own license.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
out=${1:?output folder}
base=https://raw.githubusercontent.com/GStreamer/gstreamer/1.28.2/subprojects/gst-plugins-bad/sys/decklink/linux

mkdir -p "$out/headers"
while read -r _ name; do
  [ -f "$out/headers/$name" ] || curl -fsSL --max-time 60 --retry 3 -o "$out/headers/$name" "$base/$name"
done < "$here/headers.sha256"
(cd "$out/headers" && sha256sum --check --quiet "$here/headers.sha256")
g++ -std=c++17 -O2 -fPIC -shared -pthread -Wall -Wextra -Wno-unused-parameter -isystem "$out/headers" \
  -o "$out/libDeckLinkAPI.so" "$here/fake_driver.cpp"
