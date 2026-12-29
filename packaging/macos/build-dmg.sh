#!/bin/bash
# Uso: build-dmg.sh VERSAO BINARIO [BINARIO...]
# Com mais de um binário (Apple Silicon e Intel), gera um aplicativo universal.
set -euo pipefail
cd "$(dirname "$0")/../.."
version=$1; shift
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
app="$stage/Redesk.app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources" dist
lipo -create "$@" -output "$app/Contents/MacOS/redesk"
cp assets/icon.icns "$app/Contents/Resources/icon.icns"
sed "s/@VERSION@/$version/g" packaging/macos/Info.plist > "$app/Contents/Info.plist"
plutil -lint "$app/Contents/Info.plist"
# Assinatura local: sem ela o Apple Silicon se recusa a abrir o aplicativo.
codesign --force --sign "${CODESIGN_IDENTITY:--}" --identifier io.github.redesk "$app"
codesign --verify --strict "$app"
ln -s /Applications "$stage/Applications"
hdiutil create -quiet -volname Redesk -srcfolder "$stage" -ov -format UDZO "dist/Redesk-$version-macos.dmg"
echo "dist/Redesk-$version-macos.dmg"
