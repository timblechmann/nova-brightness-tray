#!/usr/bin/env bash
set -euo pipefail

NAME="NovaBrightness"
APP_DIR="target/${NAME}.app"
APP_NAME="nova-brightness-tray"

cd "$(dirname "$0")/.."

echo "==> Building release binary..."
cargo build --release

echo "==> Creating .app bundle..."
mkdir -p "${APP_DIR}/Contents/MacOS" "${APP_DIR}/Contents/Resources"

cat > "${APP_DIR}/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleExecutable</key>
    <string>${APP_NAME}</string>
    <key>CFBundleIdentifier</key>
    <string>com.nova.brightness-tray</string>
    <key>CFBundleName</key>
    <string>${NAME}</string>
    <key>CFBundleDisplayName</key>
    <string>Nova Brightness</string>
    <key>CFBundleVersion</key>
    <string>0.1.0</string>
    <key>CFBundleShortVersionString</key>
    <string>0.1.0</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>CFBundleIconFile</key>
    <string>AppIcon</string>
    <key>LSMinimumSystemVersion</key>
    <string>11.0</string>
    <key>LSUIElement</key>
    <true/>
</dict>
</plist>
EOF

cp "target/release/${APP_NAME}" "${APP_DIR}/Contents/MacOS/"
cp scripts/AppIcon.icns "${APP_DIR}/Contents/Resources/" 2>/dev/null || true

echo "==> Bundle created: ${APP_DIR}"
echo "==> Run: open ${APP_DIR}"
