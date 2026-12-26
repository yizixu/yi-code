#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")"
version=${1:?请指定版本号}
site=${2:?请指定官网地址}
key=${3:?请指定 Ed25519 发布公钥}
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]
[[ $site =~ ^http://[0-9.]+:8080$ ]]
[[ $key =~ ^[A-Za-z0-9+/]{43}=$ ]]
[[ $(uname -m) == x86_64 ]] || { echo '请在 Intel Mac 上构建' >&2; exit 1; }
export MACOSX_DEPLOYMENT_TARGET=14.0 YI_CODE_MAC_VERSION="$version" YI_CODE_SITE_URL="$site" YI_CODE_SITE_KEY="$key"
(cd .. && cargo build --release --locked --bins)
bin=../target/release
mkdir -p .build
stage=$(mktemp -d "$PWD/.build/package.XXXXXXXX")
trap 'rm -rf "$stage"' EXIT
app="$stage/disk/yi-code.app"
resources="$app/Contents/Resources"
mkdir -p "$resources" "$app/Contents/MacOS" "$stage/AppIcon.iconset"
cp "$bin/yi-code" "$bin/yi" "$app/Contents/MacOS/"
cat > "$app/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleIdentifier</key><string>com.yizixu.yi-code</string>
  <key>CFBundleName</key><string>yi-code</string>
  <key>CFBundleExecutable</key><string>yi-code</string>
  <key>CFBundleIconFile</key><string>AppIcon</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleVersion</key><string>$version</string>
  <key>CFBundleShortVersionString</key><string>$version</string>
  <key>LSMinimumSystemVersion</key><string>14.0</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSLocalNetworkUsageDescription</key><string>从局域网官网检查和下载 yi-code 更新。</string>
  <key>NSAppTransportSecurity</key><dict><key>NSAllowsLocalNetworking</key><true/></dict>
</dict></plist>
EOF
plutil -lint "$app/Contents/Info.plist"
for size in 16 32 128 256 512; do
    base="$stage/AppIcon.iconset/icon_${size}x${size}"
    sips -s format png -z "$size" "$size" ../assets/yi-code-logo.svg --out "$base.png" >/dev/null
    sips -s format png -z "$((size*2))" "$((size*2))" ../assets/yi-code-logo.svg --out "${base}@2x.png" >/dev/null
done
iconutil -c icns "$stage/AppIcon.iconset" -o "$resources/AppIcon.icns"
codesign --force --sign - "$app/Contents/MacOS/yi"
codesign --force --sign - "$app"
codesign --verify --strict --deep "$app"
ln -s /Applications "$stage/disk/Applications"
image=".build/yi-code-$version-macos-intel.dmg"
hdiutil create -quiet -volname yi-code -srcfolder "$stage/disk" -fs HFS+ -format UDZO "$stage/yi-code.dmg"
hdiutil verify -quiet "$stage/yi-code.dmg"
mv "$stage/yi-code.dmg" "$image"
shasum -a 256 "$image"
