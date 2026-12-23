#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
APP_VERSION="$(node -p "require('$ROOT_DIR/package.json').version")"
APP_NAME="EdgeDock"
BUNDLE_ID="com.edgedock.studio"
PORT=3456
OUT_DIR="$ROOT_DIR/dist-app"
STAGED=0
RELEASE=0
# --staged: a trial build beside the everyday one. Own folder, name, bundle id, port and data
# file, with its own copy of the page and backend, so it never replaces the running app.
if [[ "${1:-}" == "--staged" ]]; then
  STAGED=1
  APP_NAME="EdgeDock 试用版"
  BUNDLE_ID="com.edgedock.studio.staged"
  PORT=3457
  OUT_DIR="$ROOT_DIR/dist-app/staged"
fi
# --release: the download for other people. Apple-silicon only, page and backend inside the
# app, no tie to this checkout (data in Application Support, port picked by the backend),
# wrapped in a disk image.
if [[ "${1:-}" == "--release" ]]; then
  RELEASE=1
  OUT_DIR="$ROOT_DIR/dist-app/release"
fi
APP_BUNDLE="$OUT_DIR/${APP_NAME}.app"
CONTENTS_DIR="$APP_BUNDLE/Contents"
MACOS_DIR="$CONTENTS_DIR/MacOS"
RES_DIR="$CONTENTS_DIR/Resources"
ICONSET_DIR="$OUT_DIR/AppIcon.iconset"
BACKEND_BIN="$ROOT_DIR/backend/target/release/edgedock"

echo "1. Building frontend bundle and Rust backend..."
cd "$ROOT_DIR"
npx tsc --noEmit
npm run build
npm run build:backend

echo "2. Preparing .app bundle structure..."
rm -rf "$APP_BUNDLE" "$ICONSET_DIR"
mkdir -p "$MACOS_DIR" "$RES_DIR" "$ICONSET_DIR"

echo "3. Generating AppIcon.icns..."
swift "$ROOT_DIR/macos/make-icon.swift" "$ICONSET_DIR"
iconutil -c icns "$ICONSET_DIR" -o "$RES_DIR/AppIcon.icns"
rm -rf "$ICONSET_DIR"

echo "4. Compiling native Swift macOS binary..."
swiftc -O -parse-as-library -target arm64-apple-macos13.0 \
  -framework Cocoa \
  -framework WebKit \
  -framework AVFoundation \
  -framework Speech \
  "$ROOT_DIR/macos/EdgeDockApp.swift" \
  "$ROOT_DIR/macos/VoiceInput.swift" \
  "$ROOT_DIR/macos/UpdateChecker.swift" \
  "$ROOT_DIR/macos/Permissions.swift" \
  -o "$MACOS_DIR/EdgeDockApp"

EXTRA_PLIST=""
DEV_PLIST="  <key>EdgeDockProjectDir</key>
  <string>$ROOT_DIR</string>
  <key>EdgeDockBackendBin</key>
  <string>$BACKEND_BIN</string>
  <key>EdgeDockPort</key>
  <integer>$PORT</integer>"
if [[ "$RELEASE" == 1 ]]; then
  echo "4b. Copying page and backend into the app..."
  cp "$BACKEND_BIN" "$MACOS_DIR/edgedock"
  cp -R "$ROOT_DIR/dist" "$RES_DIR/dist"
  DEV_PLIST=""
fi
if [[ "$STAGED" == 1 ]]; then
  echo "4b. Copying page, backend and a snapshot of the data into the trial build..."
  cp "$BACKEND_BIN" "$MACOS_DIR/edgedock"
  cp -R "$ROOT_DIR/dist" "$RES_DIR/dist"
  STAGED_DATA="$OUT_DIR/data/workspace.json"
  mkdir -p "$OUT_DIR/data"
  [[ -f "$STAGED_DATA" || ! -f "$ROOT_DIR/data/workspace.json" ]] || cp "$ROOT_DIR/data/workspace.json" "$STAGED_DATA"
  EXTRA_PLIST="  <key>EdgeDockDataFile</key>
  <string>$STAGED_DATA</string>"
fi

echo "5. Writing Info.plist..."
cat >"$CONTENTS_DIR/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key>
  <string>zh_CN</string>
  <key>CFBundleDisplayName</key>
  <string>$APP_NAME</string>
  <key>CFBundleExecutable</key>
  <string>EdgeDockApp</string>
  <key>CFBundleIconFile</key>
  <string>AppIcon</string>
  <key>CFBundleIdentifier</key>
  <string>$BUNDLE_ID</string>
  <key>CFBundleInfoDictionaryVersion</key>
  <string>6.0</string>
  <key>CFBundleName</key>
  <string>$APP_NAME</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>$APP_VERSION</string>
  <key>CFBundleVersion</key>
  <string>1</string>
  <key>LSMinimumSystemVersion</key>
  <string>13.0</string>
  <key>NSMicrophoneUsageDescription</key>
  <string>用于在对话框里语音输入：说的话会转成文字填进输入框。</string>
  <key>NSSpeechRecognitionUsageDescription</key>
  <string>Claude 语音连不上时，用苹果的语音识别把你说的话转成文字。</string>
  <key>NSDocumentsFolderUsageDescription</key>
  <string>项目放在「文稿」里时，EdgeDock 才能在项目里叫起 Claude、Codex 和 Antigravity。 / Lets EdgeDock start your AI tools in projects kept in Documents.</string>
  <key>NSDesktopFolderUsageDescription</key>
  <string>项目放在「桌面」时，EdgeDock 才能在项目里叫起 Claude、Codex 和 Antigravity。 / Lets EdgeDock start your AI tools in projects kept on the Desktop.</string>
  <key>NSDownloadsFolderUsageDescription</key>
  <string>项目放在「下载」里时，EdgeDock 才能在项目里叫起 Claude、Codex 和 Antigravity。 / Lets EdgeDock start your AI tools in projects kept in Downloads.</string>
  <key>NSHighResolutionCapable</key>
  <true/>
  <key>NSAppTransportSecurity</key>
  <dict>
    <key>NSAllowsLocalNetworking</key>
    <true/>
  </dict>
$DEV_PLIST
$EXTRA_PLIST
</dict>
</plist>
EOF

echo "6. Ad-hoc signing $APP_BUNDLE..."
codesign --force --deep --sign - "$APP_BUNDLE"

echo "[OK] Built native macOS app: $APP_BUNDLE"

if [[ "$RELEASE" == 1 ]]; then
  VERSION="$(node -p "require('$ROOT_DIR/package.json').version")"
  DMG="$OUT_DIR/EdgeDock-${VERSION}-mac-apple-silicon.dmg"
  STAGE="$OUT_DIR/dmg"
  echo "7. Building disk image $DMG..."
  rm -rf "$STAGE" "$DMG"
  mkdir -p "$STAGE"
  cp -R "$APP_BUNDLE" "$STAGE/"
  ln -s /Applications "$STAGE/Applications"
  cp "$ROOT_DIR/docs/FIRST-OPEN.txt" "$STAGE/第一次打开请看 Read me first.txt"
  hdiutil create -quiet -volname "EdgeDock" -srcfolder "$STAGE" -format UDZO -ov "$DMG"
  rm -rf "$STAGE"
  echo "[OK] Disk image: $DMG"
fi
