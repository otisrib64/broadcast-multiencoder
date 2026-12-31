#!/usr/bin/env bash
# Copies the engine, allowlisted GStreamer plugins, and their exact library closure to $1.
# Runs in the `runtime-collector` stage of docker/Dockerfile.engine, which builds the
# production image without Ubuntu's GPL-enabled FFmpeg. Writes runtime-manifest.tsv and
# package copyright notices under /usr/share/doc/broadcast-multiencoder.
# Fails closed: a library whose package is not in runtime-licenses.tsv stops the build.
set -euo pipefail

ROOT="$1"
HERE="$(cd "$(dirname "$0")" && pwd)"
LICENSES="$HERE/runtime-licenses.tsv"
LIB="$(dirname "$(find /usr/lib -name libgstreamer-1.0.so.0 | head -1)")"
FFMPEG=/opt/ffmpeg
DOC=/usr/share/doc/broadcast-multiencoder
# Prefer the LGPL FFmpeg rebuilt in /opt/ffmpeg when resolving shared library dependencies with ldd.
export LD_LIBRARY_PATH="$FFMPEG/lib"

# Explicit allowlist of GStreamer plugin .so basenames copied into the production image.
PLUGINS=(
  app audioconvert audiomixer audioparsers audioresample compositor coreelements decklink deinterlace
  flv libav mpegtsdemux mpegtsmux mpg123 nvcodec openh264 png rtmp2 srt videoconvertscale
  videofilter videoparsersbad videorate
)

roots=(/usr/local/bin/bme-engine /usr/local/bin/bme-control /usr/bin/gst-inspect-1.0
  "$LIB/gstreamer1.0/gstreamer-1.0/gst-plugin-scanner" "$LIB/gio/modules/libgiognutls.so")
for plugin in "${PLUGINS[@]}"; do
  roots+=("$LIB/gstreamer-1.0/libgst$plugin.so")
done

# usrmerge: ldd may answer /lib/..., dpkg and the image use /usr/lib/...
canonical() { case "$1" in /lib/*|/lib64/*) echo "/usr$1" ;; *) echo "$1" ;; esac; }

# Resolve the owning package name for a shared object (synthetic names for LGPL FFmpeg and this repo).
owner_of() {
  local real package
  real="$(canonical "$(realpath "$1")")"
  case "$real" in
    "$FFMPEG"/*) echo ffmpeg-lgpl; return ;;
    /usr/local/bin/bme-*) echo broadcast-multiencoder; return ;;
  esac
  package="$(dpkg-query -S "$real" 2>/dev/null || dpkg-query -S "${real#/usr}" 2>/dev/null || true)"
  echo "${package%%:*}"
}

# Resolve the package version string written into runtime-manifest.tsv.
version_of() {
  case "$1" in
    ffmpeg-lgpl) cat "$FFMPEG/share/version" ;;
    broadcast-multiencoder) echo "-" ;;
    *) dpkg-query -W -f='${Version}' "$1" ;;
  esac
}

# Collect the transitive ldd closure of every binary and allowlisted plugin; fail on unresolved libs.
closure="$(mktemp)"
printf '%s\n' "${roots[@]}" > "$closure"
for file in "${roots[@]}"; do
  [[ -e "$file" ]] || { echo "ERROR: missing $file" >&2; exit 1; }
  resolved="$(ldd "$file")"
  if grep -q 'not found' <<<"$resolved"; then
    echo "ERROR: unresolved library in $file:" >&2
    grep 'not found' <<<"$resolved" >&2
    exit 1
  fi
  grep -oE '(=> )?/[^ ]+ \(0x' <<<"$resolved" | sed -E 's/^=> //; s/ \(0x$//' >> "$closure"
done

mkdir -p "$ROOT$DOC/copyright"
manifest="$ROOT$DOC/runtime-manifest.tsv"
rejected=0
while read -r file; do
  package="$(owner_of "$file")"
  license="$(awk -F'\t' -v p="$package" '$1 == p { print $2 }' "$LICENSES")"
  # Only GCC runtime libs are permitted under the GCC Runtime Library Exception; only our binaries under GPL-2.0+.
  case "$license" in
    BSD-2-Clause|BSD-3-Clause|LGPL-2.0-or-later|LGPL-2.1-only|LGPL-2.1-or-later|MIT|MPL-2.0|Zlib|libpng-2.0|LicenseRef-public-domain) ;;
    "LGPL-3.0-or-later OR GPL-2.0-or-later") ;;
    "GPL-3.0-or-later WITH GCC-exception-3.1") [[ "$package" =~ ^(libstdc[+][+]6|libatomic1|libgcc-s1)$ ]] || license="" ;;
    GPL-2.0-or-later) [[ "$package" == broadcast-multiencoder ]] || license="" ;;
    *) license="" ;;
  esac
  if [[ -z "$license" ]]; then
    echo "ERROR: '$package' ($file) has no allowed license in runtime-licenses.tsv" >&2
    rejected=1
    continue
  fi
  target="$(canonical "$file")"
  # Place rebuilt LGPL libav* libraries in the standard lib dir so the dynamic linker finds them without LD_LIBRARY_PATH.
  [[ "$package" == ffmpeg-lgpl ]] && target="$LIB/$(basename "$file")"
  printf '%s\t%s\t%s\t%s\n' "$target" "$package" "$(version_of "$package")" "$license" >> "$manifest"
  grep -qx "$package" /base-packages.txt && continue
  install -D "$file" "$ROOT$target"
  notice="/usr/share/doc/$package/copyright"
  [[ -e "$notice" ]] && cp -L "$notice" "$ROOT$DOC/copyright/$package"
done < <(sort -u "$closure")
[[ "$rejected" == 0 ]] || exit 1

cp "$FFMPEG/share/COPYING.LGPLv2.1" "$ROOT$DOC/copyright/ffmpeg-lgpl"
install -D /etc/ssl/certs/ca-certificates.crt "$ROOT/etc/ssl/certs/ca-certificates.crt"
sort -u -o "$manifest" "$manifest"
echo "collected $(wc -l < "$manifest") files from $(cut -f2 "$manifest" | sort -u | wc -l) packages"
