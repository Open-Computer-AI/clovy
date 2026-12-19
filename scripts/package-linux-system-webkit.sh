#!/usr/bin/env bash
# Optional AppImage for distributions with a WebRTC-enabled WebKitGTK.
# Use the same executable and frontend as the .deb, without linuxdeploy's
# private GTK, WebKit and GStreamer libraries or their search paths.
set -euo pipefail
if (( $# < 2 )); then
  echo "Usage: $0 Clovy.deb output.AppImage [appimagetool options]" >&2
  exit 2
fi
deb=$1
output=$2
shift 2
case "$(dpkg-deb -f "$deb" Architecture)" in
  amd64) export ARCH=x86_64 ;;
  arm64) export ARCH=aarch64 ;;
  *) echo "Unsupported Clovy architecture" >&2; exit 1 ;;
esac
appdir=$(mktemp -d)
trap 'rm -rf -- "$appdir"' EXIT
dpkg-deb -x "$deb" "$appdir"
test -x "$appdir/usr/bin/mossline-desktop"
test -s "$appdir/usr/lib/Clovy/dist/index.html"
ln -s usr/bin/mossline-desktop "$appdir/AppRun"
ln -s usr/share/applications/Clovy.desktop "$appdir/Clovy.desktop"
cp "$appdir/usr/share/icons/hicolor/1024x1024/apps/mossline-desktop.png" "$appdir/mossline-desktop.png"
chmod 755 "$appdir"
appimagetool "$@" "$appdir" "$output"
