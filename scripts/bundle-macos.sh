#!/usr/bin/env bash
# Build OpenLiveDAW.app and a .dmg / .zip for the Mac this script runs on.
#
# Usage: scripts/bundle-macos.sh [--skip-build] [--out DIR]
#
#   --skip-build   package the binaries already in target/release
#   --out DIR      output directory (default: dist)
#
# The app is ad-hoc signed, which is enough to run it on the machine that built it
# and, after the user allows it in System Settings > Privacy & Security, on others.
# Set MACOS_SIGN_IDENTITY to a "Developer ID Application: ..." identity to sign with
# the hardened runtime instead. Notarisation is not done here; with a Developer ID:
#   xcrun notarytool submit dist/OpenLiveDAW-*.dmg --keychain-profile PROFILE --wait
#   xcrun stapler staple dist/OpenLiveDAW-*.dmg
set -euo pipefail

if [[ "$(uname -s)" != "Darwin" ]]; then
  echo "bundle-macos.sh must be run on macOS" >&2
  exit 1
fi

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

OUT="dist"
SKIP_BUILD=0
while [[ $# -gt 0 ]]; do
  case "$1" in
    --out) OUT="$2"; shift 2 ;;
    --skip-build) SKIP_BUILD=1; shift ;;
    -h|--help) sed -n '2,14p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *) echo "unknown option: $1" >&2; exit 2 ;;
  esac
done

# Version from [workspace.package] in the root manifest.
VERSION="$(awk '
  /^\[workspace\.package\]/ { inside = 1; next }
  /^\[/ { inside = 0 }
  inside && /^version[[:space:]]*=/ { gsub(/[^0-9A-Za-z.+-]/, "", $3); print $3; exit }
' Cargo.toml)"
if [[ -z "$VERSION" ]]; then
  echo "could not read the version from Cargo.toml" >&2
  exit 1
fi
BUILD="$(git rev-list --count HEAD 2>/dev/null || echo 1)"
ARCH="$(uname -m)"

if [[ "$SKIP_BUILD" -eq 0 ]]; then
  cargo build --release -p oldaw-app
  if [[ -d crates/oldaw-cli ]]; then
    cargo build --release -p oldaw-cli
  fi
fi

BIN="target/release/openlivedaw"
if [[ ! -x "$BIN" ]]; then
  echo "missing $BIN (build failed or --skip-build without a build)" >&2
  exit 1
fi

# Assemble the bundle in a fresh temporary directory, then move it into place, so
# nothing outside that directory is ever deleted by this script.
WORK="$(mktemp -d)"
trap 'rm -rf "${WORK:?}"' EXIT
APP="$WORK/OpenLiveDAW.app"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$BIN" "$APP/Contents/MacOS/openlivedaw"
if [[ -x target/release/oldaw ]]; then
  cp target/release/oldaw "$APP/Contents/MacOS/oldaw"
fi

sed -e "s/@VERSION@/$VERSION/g" -e "s/@BUILD@/$BUILD/g" \
  packaging/macos/Info.plist > "$APP/Contents/Info.plist"
plutil -lint "$APP/Contents/Info.plist"

# Icon: iconutil wants these exact file names inside a .iconset folder.
ICONSET="$WORK/OpenLiveDAW.iconset"
mkdir -p "$ICONSET"
for size in 16 32 128 256 512; do
  double=$((size * 2))
  sips -z "$size" "$size" packaging/macos/icon-1024.png \
    --out "$ICONSET/icon_${size}x${size}.png" >/dev/null
  sips -z "$double" "$double" packaging/macos/icon-1024.png \
    --out "$ICONSET/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns "$ICONSET" -o "$APP/Contents/Resources/OpenLiveDAW.icns"

if [[ -n "${MACOS_SIGN_IDENTITY:-}" ]]; then
  codesign --force --deep --options runtime \
    --entitlements packaging/macos/entitlements.plist \
    --sign "$MACOS_SIGN_IDENTITY" "$APP"
else
  codesign --force --deep --sign - "$APP"
fi
codesign --verify --deep --strict "$APP"

NAME="OpenLiveDAW-$VERSION-macos-$ARCH"
STAGE="$WORK/dmg"
mkdir -p "$STAGE" "$OUT"
cp -R "$APP" "$STAGE/"
ln -s /Applications "$STAGE/Applications"
# -ov overwrites an existing image; ditto replaces an existing archive.
hdiutil create -volname "OpenLiveDAW" -srcfolder "$STAGE" -ov -format UDZO \
  "$OUT/$NAME.dmg" >/dev/null
ditto -c -k --keepParent "$APP" "$OUT/$NAME.zip"

# Leave a copy of the app next to the archives for local use (ditto merges into an
# existing bundle of the same name).
ditto "$APP" "$OUT/OpenLiveDAW.app"

echo "Built:"
ls -lh "$OUT/$NAME.dmg" "$OUT/$NAME.zip"
