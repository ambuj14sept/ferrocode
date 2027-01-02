#!/usr/bin/env bash
# Tauri removes the intermediate .app after a DMG-only build. Inspect the
# packaged app on the read-only volume, including the helper it will launch.
set -euo pipefail

if [[ $# != 3 || ( "$1" != beta && "$1" != stable ) ]]; then
  echo "Usage: $0 beta|stable ARCH IMAGE.dmg" >&2
  exit 2
fi
channel=$1
case "$2" in
  arm64|aarch64-apple-darwin) arch=arm64 ;;
  x86_64|x86_64-apple-darwin) arch=x86_64 ;;
  *) echo "Unsupported Mac architecture: $2" >&2; exit 2 ;;
esac
image=$3
if [[ ! -s "$image" ]]; then
  echo "Missing or empty disk image: $image" >&2
  exit 1
fi

hdiutil verify "$image"
work=$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/ferrocode-dmg.XXXXXXXX")
volume="$work/volume"
mounted=false
cleanup() {
  if [[ "$mounted" == true ]]; then
    hdiutil detach "$volume"
  fi
  if [[ -d "$volume" ]]; then rmdir "$volume"; fi
  rmdir "$work"
}
trap cleanup EXIT
hdiutil attach "$image" -readonly -nobrowse -mountpoint "$volume"
mounted=true

app="$volume/Ferrocode.app"
for binary in ferrocoded ferrocode-desktop; do
  path="$app/Contents/MacOS/$binary"
  if [[ ! -x "$path" ]]; then
    echo "Missing executable in $image: $binary" >&2
    exit 1
  fi
  if ! lipo "$path" -verify_arch "$arch"; then
    echo "Expected $arch in $binary from $image" >&2
    exit 1
  fi
done
plutil -extract CFBundleURLTypes.0.CFBundleURLSchemes.0 raw "$app/Contents/Info.plist" | grep -x ferrocode
codesign --verify --deep --strict --verbose=2 "$app"
if [[ "$channel" == stable ]]; then
  spctl -a -t exec -vv "$app"
  xcrun stapler validate "$app"
fi
