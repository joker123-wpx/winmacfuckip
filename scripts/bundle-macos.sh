#!/usr/bin/env bash
# Build Mira for macOS and wrap it in a double-clickable .app + zip.
set -euo pipefail
cd "$(dirname "$0")/.."
VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)"
ARCH="$(uname -m)"
cargo build --release
APP="dist/Mira.app"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp target/release/mira "$APP/Contents/MacOS/mira"
cp assets/icon.icns "$APP/Contents/Resources/AppIcon.icns"
cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>Mira</string>
  <key>CFBundleDisplayName</key><string>Mira</string>
  <key>CFBundleIdentifier</key><string>app.mira.desktop</string>
  <key>CFBundleVersion</key><string>${VERSION}</string>
  <key>CFBundleShortVersionString</key><string>${VERSION}</string>
  <key>CFBundleExecutable</key><string>mira</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleIconFile</key><string>AppIcon</string>
  <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
  <key>LSMinimumSystemVersion</key><string>11.0</string>
  <key>LSApplicationCategoryType</key><string>public.app-category.productivity</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSLocalNetworkUsageDescription</key><string>Mira 使用本地网络发现附近设备、点对点传输文件并共享屏幕。</string>
  <key>NSHumanReadableCopyright</key><string>Copyright © 2026 Mira contributors. Apache-2.0.</string>
</dict>
</plist>
PLIST
# Ad-hoc signature: enough for local use and TCC permission prompts. A
# Developer ID signature + notarization is required for distribution to other Macs.
codesign --force --deep --sign - "$APP" >/dev/null 2>&1 || true
(cd dist && ditto -c -k --sequesterRsrc --keepParent Mira.app "Mira-${VERSION}-macOS-${ARCH}.zip")
ls -lh "dist/Mira-${VERSION}-macOS-${ARCH}.zip"
