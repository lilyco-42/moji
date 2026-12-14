#!/usr/bin/env bash
set -euo pipefail
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
out="Moji-$version-macos-arm64.dmg"
app=staging/Moji.app/Contents
mkdir -p "$app/MacOS" "$app/Resources"
cp target/release/moji-lilyco "$app/MacOS/"
cp -R frontend/dist "$app/Resources/"
ln -s ../Resources/dist "$app/MacOS/dist"
cat > "$app/Info.plist" <<PLIST
<plist version="1.0"><dict>
<key>CFBundleExecutable</key><string>moji-lilyco</string>
<key>CFBundleIdentifier</key><string>top.lilyco42.moji</string>
<key>CFBundleName</key><string>Moji</string>
<key>CFBundleVersion</key><string>$version</string>
<key>CFBundleShortVersionString</key><string>$version</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>NSHighResolutionCapable</key><true/>
</dict></plist>
PLIST
plutil -lint "$app/Info.plist"
codesign --force --sign - staging/Moji.app
ln -s /Applications staging/Applications
hdiutil create -volname Moji -srcfolder staging -format UDZO "$out"
hdiutil verify "$out"
