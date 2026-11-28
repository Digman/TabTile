#!/bin/bash
# 构建集成测试驱动与测试宿主：
#   target/TabTileITest.app    tabtile-itest（bundle id io.github.jason213.tabtile.itest，LSUIElement），需要辅助功能授权
#   target/TabTileTestHost.app 测试宿主（bundle id io.github.jason213.tabtile.testhost，普通应用）
# TabTileITest.app 的 Contents/MacOS 里同时放图标辅助进程 tabtile-iconhelper（平台层从可执行文件同目录启动它）。
# 两者都用项目自建证书签名，重建后辅助功能授权仍保留。
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"
source scripts/app.env
APP_VERSION="$(app_version)"

cargo build -q -p tabtile-itest -p tabtile-iconhelper
APP=target/TabTileITest.app
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS"
cp target/debug/tabtile-itest "$APP/Contents/MacOS/tabtile-itest"
cp target/debug/tabtile-iconhelper "$APP/Contents/MacOS/tabtile-iconhelper"
cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleIdentifier</key><string>io.github.jason213.tabtile.itest</string>
  <key>CFBundleName</key><string>TabTileITest</string>
  <key>CFBundleExecutable</key><string>tabtile-itest</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$APP_VERSION</string>
  <key>CFBundleVersion</key><string>1</string>
  <key>LSMinimumSystemVersion</key><string>14.0</string>
  <key>LSUIElement</key><true/>
</dict>
</plist>
PLIST
codesign --force -s "$SIGN_IDENTITY" "$APP/Contents/MacOS/tabtile-iconhelper"
codesign --force -s "$SIGN_IDENTITY" "$APP"

HOST=target/TabTileTestHost.app
rm -rf "$HOST"
mkdir -p "$HOST/Contents/MacOS"
# swiftc 用完整路径：部分环境的 PATH 里 `cc` 不是系统编译器
/usr/bin/swiftc -O -o "$HOST/Contents/MacOS/TabTileTestHost" tools/mac-test-host/main.swift
cat > "$HOST/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleIdentifier</key><string>io.github.jason213.tabtile.testhost</string>
  <key>CFBundleName</key><string>TabTileTestHost</string>
  <key>CFBundleExecutable</key><string>TabTileTestHost</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$APP_VERSION</string>
  <key>CFBundleVersion</key><string>1</string>
  <key>LSMinimumSystemVersion</key><string>14.0</string>
  <key>NSPrincipalClass</key><string>NSApplication</string>
</dict>
</plist>
PLIST
codesign --force -s "$SIGN_IDENTITY" "$HOST"
echo "bundles: $APP $HOST"
