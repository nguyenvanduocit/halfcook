#!/usr/bin/env bash
# Build the cove app for iOS and install it: `device` (default) on the paired iPhone, `sim` on the booted Simulator.
#   scripts/install-ios.sh [device|sim]
# IOS_DEVICE names the device for devicectl (default: the first paired iPhone). IOS_PROFILE is a provisioning
# profile covering IOS_BUNDLE_ID and that device (default: the team's wildcard development profile).
# COVE_IOS_TEAM is the Apple Developer Team ID that signs the app.
# Any of these can live in .env at the repo root (KEY=value lines, see .env.example); the environment wins over it.
# COVE_SHADCN_PATH builds gui and shadcn from a local shadcn-rs checkout, as scripts/cargo does.
set -euo pipefail
cd "$(dirname "$0")/.."
if [[ -f .env ]]; then
    while IFS='=' read -r key value; do
        if [[ $key =~ ^[A-Z_][A-Z0-9_]*$ && -z ${!key+set} ]]; then export "$key=$value"; fi
    done <.env
fi

dest="${1:-device}"
bundle_id="${IOS_BUNDLE_ID:-dev.cove.ios}"
team="${COVE_IOS_TEAM:?set COVE_IOS_TEAM to your Apple Developer Team ID}"
case "$dest" in
    device) target=aarch64-apple-ios; platform=iPhoneOS ;;
    sim) target=aarch64-apple-ios-sim; platform=iPhoneSimulator ;;
    *) echo "usage: $0 [device|sim]" >&2; exit 2 ;;
esac

# One minimum iOS for rustc's link and the C code build scripts compile (aws-lc): with none, rustc links for
# iOS 10 and the C objects for the SDK's own version, and the link misses `___chkstk_darwin`.
export IPHONEOS_DEPLOYMENT_TARGET=17.0
scripts/cargo build -p cove --profile dev-app --target "$target"
bin="target/$target/dev-app/cove"

app="target/ios/$dest/Cove.app"
rm -rf "$app"
mkdir -p "$app"
cp "$bin" "$app/cove"
cat >"$app/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleIdentifier</key><string>$bundle_id</string>
    <key>CFBundleExecutable</key><string>cove</string>
    <key>CFBundleName</key><string>cove</string>
    <key>CFBundleDisplayName</key><string>Cove</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleShortVersionString</key><string>0.1.0</string>
    <key>CFBundleVersion</key><string>$(date +%s)</string>
    <key>CFBundleSupportedPlatforms</key><array><string>$platform</string></array>
    <key>MinimumOSVersion</key><string>$IPHONEOS_DEPLOYMENT_TARGET</string>
    <key>LSRequiresIPhoneOS</key><true/>
    <key>UIDeviceFamily</key><array><integer>1</integer><integer>2</integer></array>
    <key>UIRequiredDeviceCapabilities</key><array><string>arm64</string></array>
    <key>UILaunchScreen</key><dict/>
    <key>UISupportedInterfaceOrientations</key>
    <array>
        <string>UIInterfaceOrientationPortrait</string>
        <string>UIInterfaceOrientationLandscapeLeft</string>
        <string>UIInterfaceOrientationLandscapeRight</string>
    </array>
    <key>NSLocalNetworkUsageDescription</key>
    <string>Cove reaches your hosts directly over the local network when they are on it.</string>
</dict>
</plist>
PLIST

if [[ $dest == sim ]]; then
    codesign --force --sign - "$app"
    xcrun simctl bootstatus booted >/dev/null 2>&1 || {
        echo "Boot a Simulator first (open -a Simulator)" >&2
        exit 1
    }
    xcrun simctl install booted "$app"
    xcrun simctl launch booted "$bundle_id"
    exit 0
fi

profile="${IOS_PROFILE:-$HOME/Library/Developer/Xcode/UserData/Provisioning Profiles/4d948c22-c1a3-4229-b60b-dc020fc5a8d3.mobileprovision}"
cp "$profile" "$app/embedded.mobileprovision"
# The signing certificate is the one the profile names.
decoded="$(mktemp)"
entitlements="$(mktemp)"
trap 'rm -f "$decoded" "$entitlements"' EXIT
security cms -D -i "$profile" >"$decoded"
identity="$(python3 -c 'import plistlib,hashlib,sys; print(hashlib.sha1(plistlib.load(open(sys.argv[1],"rb"))["DeveloperCertificates"][0]).hexdigest().upper())' "$decoded")"
cat >"$entitlements" <<ENT
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>application-identifier</key><string>$team.$bundle_id</string>
    <key>com.apple.developer.team-identifier</key><string>$team</string>
    <key>get-task-allow</key><true/>
</dict>
</plist>
ENT
codesign --force --sign "$identity" --entitlements "$entitlements" "$app"

device="${IOS_DEVICE:-$(xcrun devicectl list devices 2>/dev/null | awk '/iPhone/ && (/available \(paired\)/ || / connected /) {print $3; exit}')}"
if [[ -z $device ]]; then
    echo "No paired iPhone is available; connect it or set IOS_DEVICE" >&2
    exit 1
fi
xcrun devicectl device install app --device "$device" "$app"
xcrun devicectl device process launch --device "$device" "$bundle_id"
