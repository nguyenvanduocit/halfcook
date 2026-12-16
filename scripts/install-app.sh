#!/usr/bin/env bash
# Build cove, bundle it as a macOS app and sign it. Two apps install side by side:
#
#   scripts/install-app.sh release   # /Applications/cove.app      the app you use every day
#   scripts/install-app.sh dev       # /Applications/cove Dev.app  the build you are working on (profile dev-app:
#                                    # lightly optimized, quick to rebuild)
#
#   SIGN_IDENTITY="Developer ID Application: Your Name (TEAMID)" scripts/install-app.sh release
#
# Each app has its own name, bundle identifier, icon and Tailscale node (COVE_CHANNEL in its Info.plist), so
# both run side by side; they share the client's state directory, so they see the same hosts.
#
# macOS notifications (UNUserNotificationCenter) serve only a bundled, signed app, and tie the
# person's permission to the bundle identifier and signature: sign with a stable identity so the
# permission survives reinstalls. Without SIGN_IDENTITY the app is signed ad hoc.
set -euo pipefail

CHANNEL="${1:-}"
case "$CHANNEL" in
  release) NAME="cove";     BUNDLE_ID="dev.cove.app";     ICON_SVG="crates/cove/assets/icon.svg";     PROFILE="release" ;;
  dev)     NAME="cove Dev"; BUNDLE_ID="dev.cove.app.dev"; ICON_SVG="crates/cove/assets/icon-dev.svg"; PROFILE="dev-app" ;;
  *) echo "usage: $0 release|dev" >&2; exit 2 ;;
esac

cd "$(dirname "$0")/.."
APP="/Applications/$NAME.app"
VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)"
IDENTITY="${SIGN_IDENTITY:--}"

command -v rsvg-convert >/dev/null || { echo "rsvg-convert is missing: brew install librsvg" >&2; exit 1; }

scripts/cargo build --profile "$PROFILE" -p cove

STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE"' EXIT
BUNDLE="$STAGE/$NAME.app"
mkdir -p "$BUNDLE/Contents/MacOS" "$BUNDLE/Contents/Resources"
cp "target/$PROFILE/cove" "$BUNDLE/Contents/MacOS/cove"

# The app icon: render the channel's SVG at every size macOS asks for.
ICONSET="$STAGE/cove.iconset"
mkdir -p "$ICONSET"
for size in 16 32 128 256 512; do
  rsvg-convert -w "$size" -h "$size" "$ICON_SVG" -o "$ICONSET/icon_${size}x${size}.png"
  rsvg-convert -w "$((size * 2))" -h "$((size * 2))" "$ICON_SVG" -o "$ICONSET/icon_${size}x${size}@2x.png"
done
iconutil -c icns "$ICONSET" -o "$BUNDLE/Contents/Resources/cove.icns"

cat > "$BUNDLE/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleIdentifier</key><string>$BUNDLE_ID</string>
  <key>CFBundleName</key><string>$NAME</string>
  <key>CFBundleDisplayName</key><string>$NAME</string>
  <key>CFBundleExecutable</key><string>cove</string>
  <key>CFBundleIconFile</key><string>cove</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
  <key>CFBundleShortVersionString</key><string>$VERSION</string>
  <key>CFBundleVersion</key><string>$VERSION</string>
  <key>LSMinimumSystemVersion</key><string>14.0</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>LSEnvironment</key><dict><key>COVE_CHANNEL</key><string>$CHANNEL</string></dict>
</dict>
</plist>
PLIST
plutil -lint "$BUNDLE/Contents/Info.plist" >/dev/null

codesign --force --options runtime --timestamp=none --sign "$IDENTITY" "$BUNDLE"
codesign --verify --strict "$BUNDLE"

# Replace the installed app only after the new bundle is built and signed.
pkill -xf "$APP/Contents/MacOS/cove" 2>/dev/null || true
rm -rf "$APP"
mv "$BUNDLE" "$APP"

echo "Installed $APP $VERSION ($CHANNEL, signed: $IDENTITY)"
