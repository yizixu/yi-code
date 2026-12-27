#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")"
version=${1:?请指定版本号}
bin=${2:?请指定二进制目录}
stage=${3:?请指定打包临时目录}
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+(-beta\.[0-9]+)?$ ]] || { echo '版本号格式无效' >&2; exit 1; }
bundle_version=${version%%-*}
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
  <key>CFBundleVersion</key><string>$bundle_version</string>
  <key>CFBundleShortVersionString</key><string>$bundle_version</string>
  <key>LSMinimumSystemVersion</key><string>14.0</string>
  <key>NSHighResolutionCapable</key><true/>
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
image="$stage/yi-code-$version-macos-intel.dmg"
hdiutil create -quiet -volname yi-code -srcfolder "$stage/disk" -fs HFS+ -format UDZO "$image"
hdiutil verify -quiet "$image"
