#!/bin/sh
# Build Docket.app (release) in target/Docket.app ($CARGO_TARGET_DIR/Docket.app if set).
# Install it with:  ditto target/Docket.app /Applications/Docket.app
# Signed with the certificate "Docket Code Signing" when it is in your keychain
# (see scripts/make-signing-cert.sh), so the Keychain's "Always Allow" survives
# updates; otherwise ad hoc. DOCKET_SIGN_KEYCHAIN: look for it in another keychain.
# The icon (assets/icon/Docket.icns) is made from assets/icon/docket.svg; see the README.
set -e
cd "$(dirname "$0")/.."
cargo build --release
T="${CARGO_TARGET_DIR:-target}"
APP="$T/Docket.app"
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$T/release/docket" "$APP/Contents/MacOS/docket"
cp assets/icon/Docket.icns "$APP/Contents/Resources/Docket.icns"
cat > "$APP/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>Docket</string>
  <key>CFBundleDisplayName</key><string>Docket</string>
  <key>CFBundleIdentifier</key><string>local.docket.Docket</string>
  <key>CFBundleExecutable</key><string>docket</string>
  <key>CFBundleIconFile</key><string>Docket</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$VERSION</string>
  <key>CFBundleVersion</key><string>$VERSION</string>
  <key>LSMinimumSystemVersion</key><string>12.0</string>
  <key>LSApplicationCategoryType</key><string>public.app-category.productivity</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSCalendarsFullAccessUsageDescription</key><string>Docket shows your calendar events next to review and decision deadlines. It only reads them, on this Mac.</string>
  <key>NSCalendarsUsageDescription</key><string>Docket shows your calendar events next to review and decision deadlines. It only reads them, on this Mac.</string>
  <key>NSAppTransportSecurity</key><dict><key>NSAllowsLocalNetworking</key><true/></dict>
</dict>
</plist>
EOF
ID="Docket Code Signing"
KC="${DOCKET_SIGN_KEYCHAIN:-}"
if security find-certificate -c "$ID" ${KC:+"$KC"} >/dev/null 2>&1; then
  codesign --force --sign "$ID" ${KC:+--keychain "$KC"} "$APP"
else
  # Ad-hoc signature (no certificate): runs, but macOS asks again for the Keychain after each update.
  echo "note: no “${ID}” certificate (scripts/make-signing-cert.sh): signed ad hoc" >&2
  codesign --force --sign - "$APP"
fi
echo "$APP"
