#!/usr/bin/env bash
# Zero-GPL gate: runs inside the production image and proves what can be loaded into the
# engine process. The project itself is GPL-2.0-or-later; its media libraries must not be, so
# that no GPL or nonfree codec comes in unnoticed. Scope: the media process. Ubuntu's own shell tools (bash, coreutils) are
# separate GPL programs merely aggregated in the image.
set -euo pipefail

MANIFEST=/usr/share/doc/broadcast-multiencoder/runtime-manifest.tsv
PLUGIN_DIR="$(dirname "$(find /usr/lib -path '*/gstreamer-1.0/libgstcoreelements.so' | head -1)")"
LIB="$(dirname "$PLUGIN_DIR")"
REQUIRED=(appsink appsrc audiomixer avdec_aac avdec_h264 avdec_h265 avenc_aac compositor flvmux
  h264parse h265parse mpegtsmux openh264enc pngdec rtmp2sink srtsink srtsrc tsdemux)
failures=0
fail() { echo "ZERO-GPL GATE: $*" >&2; failures=1; }

[[ -s "$MANIFEST" ]] || { fail "no reviewed manifest"; exit 1; }

# 1. Every plugin present was reviewed, and everything it links to was reviewed too.
for file in /usr/local/bin/bme-engine /usr/local/bin/bme-control "$PLUGIN_DIR"/*.so "$LIB"/gio/modules/*.so; do
  cut -f1 "$MANIFEST" | grep -qxF "$file" || fail "$file is not in the reviewed manifest"
  while read -r library; do
    case "$library" in /lib/*|/lib64/*) library="/usr$library" ;; esac
    cut -f1 "$MANIFEST" | grep -qxF "$library" || fail "$file loads unreviewed $library"
  done < <(ldd "$file" | grep -oE '(=> )?/[^ ]+ \(0x' | sed -E 's/^=> //; s/ \(0x$//')
  if ldd "$file" | grep -q 'not found'; then fail "$file has unresolved libraries"; fi
done

# 2. No known GPL/nonfree codec library exists anywhere, linked or not. As the unprivileged
# user, find also reports directories it may not read; the build runs this same check as root.
prohibited="$(find / -xdev \( -name 'libx26[45]*' -o -name 'libxvid*' -o -name 'libfdk-aac*' -o -name 'libfaac*' \
  -o -name 'libfaad*' -o -name 'libdca*' -o -name 'liba52*' -o -name 'libmpeg2*' -o -name 'libdvd*' \
  -o -name 'librubberband*' -o -name 'libvidstab*' -o -name 'libpostproc*' -o -name 'libobs*' \
  -o -name 'libgstx26[45]*' -o -name 'libreadline*' \) -print 2>/dev/null || true)"
[[ -z "$prohibited" ]] || fail "prohibited libraries present: $prohibited"

# 3. FFmpeg states its own license from its build configuration.
for library in "$LIB"/libav*.so.*; do
  if grep -aqE -- '--enable-(gpl|nonfree|version3)' "$library"; then fail "$library was built with GPL/nonfree parts"; fi
  grep -aq 'LGPL version 2.1 or later' "$library" || fail "$library does not declare LGPL 2.1"
done

# 4. Every loadable plugin declares a permissive or weak-copyleft license, and none is broken.
export GST_REGISTRY="${GST_REGISTRY:-/tmp/gst-registry.bin}"
for file in "$PLUGIN_DIR"/*.so; do
  license="$(gst-inspect-1.0 "$file" 2>/dev/null | awk '$1 == "License" { print $2; exit }')"
  case "$license" in
    LGPL|MPL*|BSD|MIT*|Apache*) ;;
    *) fail "$file declares license '${license:-none}'" ;;
  esac
done
for element in "${REQUIRED[@]}"; do
  gst-inspect-1.0 "$element" >/dev/null 2>&1 || fail "required element '$element' is missing"
done

[[ "$failures" == 0 ]] || exit 1
echo "ZERO-GPL GATE: ok, $(wc -l < "$MANIFEST") reviewed files"
