#!/usr/bin/env bash
# Build cove-host, install it and restart the running host:
#
#   scripts/install-host.sh      # installs ~/.cargo/bin/cove-host (COVE_HOST_BIN names another path)
#
# The new program goes into a new file in the same folder, which is then moved over the installed one. Copying
# onto the installed file rewrites that file in place, and macOS then kills every start of it
# (launchctl print: last exit reason = OS_REASON_CODESIGNING), because the kernel keeps the signature it checked
# for that file.
set -euo pipefail

cd "$(dirname "$0")/.."
DEST="${COVE_HOST_BIN:-$HOME/.cargo/bin/cove-host}"

scripts/cargo build --release -p cove-host

mkdir -p "$(dirname "$DEST")"
NEW="$(mktemp "$(dirname "$DEST")/.cove-host.XXXXXX")"
trap 'rm -f "$NEW"' EXIT
cp target/release/cove-host "$NEW"
chmod 755 "$NEW"
if [ "$(uname)" = Darwin ]; then
  codesign --verify --strict "$NEW"
fi
"$NEW" --help >/dev/null

mv -f "$NEW" "$DEST"
"$DEST" reload
echo "Installed $DEST"
