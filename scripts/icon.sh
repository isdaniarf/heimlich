#!/bin/sh
set -eu

root="$(cd "$(dirname "$0")/.." && pwd)"
assets="$root/assets"
work="$(mktemp -d)"
iconset="$work/Heimlich.iconset"
mkdir "$iconset"

render() {
    rsvg-convert -w "$2" -h "$2" "$assets/$1" -o "$iconset/$3"
}

render icon-16.svg 16 icon_16x16.png
render icon-32.svg 32 icon_16x16@2x.png
render icon-32.svg 32 icon_32x32.png
render icon.svg 64 icon_32x32@2x.png
render icon.svg 128 icon_128x128.png
render icon.svg 256 icon_128x128@2x.png
render icon.svg 256 icon_256x256.png
render icon.svg 512 icon_256x256@2x.png
render icon.svg 512 icon_512x512.png
render icon.svg 1024 icon_512x512@2x.png

iconutil -c icns "$iconset" -o "$assets/Heimlich.icns"
rm -rf "$work"
echo "$assets/Heimlich.icns"
