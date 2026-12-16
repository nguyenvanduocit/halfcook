#!/usr/bin/env bash
# Build cove, bundle it as a macOS app and sign it. Three apps install side by side:
#
#   scripts/install-app.sh release   # /Applications/cove.app        the app you use every day
#   scripts/install-app.sh dev       # /Applications/cove Dev A.app  or cove Dev B.app, whichever is not running
#   scripts/install-app.sh dev-a     # /Applications/cove Dev A.app  (dev-b: cove Dev B.app)
#
#   SIGN_IDENTITY="Developer ID Application: Your Name (TEAMID)" scripts/install-app.sh release
#
# The two dev apps take turns: an agent working in one installs the build into the other, so it never closes the
# window it runs in. Both use profile dev-app (lightly optimized, quick to rebuild), and both start with
# GUI_DEVTOOLS=1: the window listens on $TMPDIR/gui-devtools-<pid>.sock for devtools commands, so an agent can
# inspect and drive the running app (`printf 'tree\n' | nc -U <socket>`). They build gui and shadcn from
# ../shadcn-rs (or COVE_SHADCN_PATH); release builds the revision pinned in Cargo.toml.
#
# Each app has its own name, bundle identifier, icon and Tailscale node (COVE_CHANNEL in its Info.plist), so
# all of them run side by side; they share the client's state directory, so they see the same hosts.
#
# macOS notifications (UNUserNotificationCenter) serve only a bundled, signed app, and tie the
# person's permission to the bundle identifier and signature: sign with a stable identity so the
# permission survives reinstalls. Without SIGN_IDENTITY the app is signed ad hoc.
set -euo pipefail

running() { pgrep -xf "/Applications/$1.app/Contents/MacOS/cove" >/dev/null; }

CHANNEL="${1:-}"
if [ "$CHANNEL" = dev ]; then
  if ! running "cove Dev A"; then CHANNEL=dev-a
  elif ! running "cove Dev B"; then CHANNEL=dev-b
  else echo "cove Dev A and cove Dev B are both running: quit the one to replace, or name it (dev-a|dev-b)" >&2; exit 1
  fi
fi
case "$CHANNEL" in
  release) NAME="cove";       BUNDLE_ID="dev.cove.app";       ICON_SVG="crates/cove/assets/icon.svg";     PROFILE="release"; DEVTOOLS="" ;;
  dev-a)   NAME="cove Dev A"; BUNDLE_ID="dev.cove.app.dev-a"; ICON_SVG="crates/cove/assets/icon-dev-a.svg"; PROFILE="dev-app"; DEVTOOLS="<key>GUI_DEVTOOLS</key><string>1</string>" ;;
  dev-b)   NAME="cove Dev B"; BUNDLE_ID="dev.cove.app.dev-b"; ICON_SVG="crates/cove/assets/icon-dev-b.svg"; PROFILE="dev-app"; DEVTOOLS="<key>GUI_DEVTOOLS</key><string>1</string>" ;;
  *) echo "usage: $0 release|dev|dev-a|dev-b" >&2; exit 2 ;;
esac

cd "$(dirname "$0")/.."
APP="/Applications/$NAME.app"

# The dev apps build the UI library from the local checkout next to cove (scripts/cargo patches gui and shadcn
# to COVE_SHADCN_PATH), so a change in ../shadcn-rs shows in them without moving the pin. Release builds the
# pinned revision in Cargo.toml.
if [ "$PROFILE" = dev-app ]; then
  export COVE_SHADCN_PATH="${COVE_SHADCN_PATH:-../shadcn-rs}"
  [ -d "$COVE_SHADCN_PATH" ] || { echo "no shadcn-rs checkout at $COVE_SHADCN_PATH: clone it there or set COVE_SHADCN_PATH" >&2; exit 1; }
  echo "UI library: $COVE_SHADCN_PATH ($(git -C "$COVE_SHADCN_PATH" log -1 --format=%h))"
else
  unset COVE_SHADCN_PATH
fi
VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)"
IDENTITY="${SIGN_IDENTITY:--}"

command -v rsvg-convert >/dev/null || { echo "rsvg-convert is missing: brew install librsvg" >&2; exit 1; }

STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE"' EXIT

# --timings keeps one report per build in target/cargo-timings/cargo-timing-<time>.html; build-report summarizes
# it against earlier builds and records it in .build-history.jsonl. A failed report never stops the install.
scripts/cargo build --profile "$PROFILE" -p cove --timings 2>&1 | tee "$STAGE/build.log"
REPORT="$(sed -n 's/.*Timing report saved to \(.*\.html\).*/\1/p' "$STAGE/build.log" | tail -1)"
scripts/build-report "${REPORT#"$PWD/"}" || echo "build report skipped" >&2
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
  <key>LSEnvironment</key><dict><key>COVE_CHANNEL</key><string>$CHANNEL</string>$DEVTOOLS</dict>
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
