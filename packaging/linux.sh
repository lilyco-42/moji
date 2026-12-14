#!/usr/bin/env bash
set -euo pipefail
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
out="Moji-$version-linux-x86_64.AppImage"
tools=${APPIMAGE_TOOLS:-$PWD/target/appimage-tools}
mkdir -p "$tools"
fetch(){
  if [[ ! -f "$tools/$1" ]]; then
    curl --retry 3 -fsSL "https://github.com/AppImage/$2/releases/download/continuous/$1" -o "$tools/$1"
  fi
  echo "$3  $tools/$1" | sha256sum -c -
}
fetch appimagetool-x86_64.AppImage appimagetool e8c1169c4af66c3184d7ee110713d4be04befe671fa358e2c1591ee840553b03
fetch runtime-x86_64 type2-runtime 617aa77314d57c8b8e4fae9c3f0b35af7b30d5529cb69e98f64f92510ed98a46
chmod +x "$tools/appimagetool-x86_64.AppImage"
mkdir -p target
app=$(mktemp -d "$PWD/target/Moji.AppDir.XXXXXX")
trap 'rm -rf "$app"' EXIT
install -m755 "${MOJI_BIN:-target/release/moji-lilyco}" "$app/AppRun"
cp -R frontend/dist "$app/dist"
cat > "$app/moji.desktop" <<'DESKTOP'
[Desktop Entry]
Type=Application
Name=Moji
Name[zh_CN]=墨页
Exec=AppRun
Icon=moji
Categories=Office;Viewer;
Terminal=false
DESKTOP
cp packaging/moji.svg "$app/"
rsvg-convert -w 256 -h 256 packaging/moji.svg -o "$app/moji.png"
chmod -R a+rX "$app"
ARCH=x86_64 VERSION="$version" "$tools/appimagetool-x86_64.AppImage" --appimage-extract-and-run --runtime-file "$tools/runtime-x86_64" "$app" "$out"
