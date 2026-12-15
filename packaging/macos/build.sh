#!/usr/bin/env bash
# Monta o TeleSpec para macOS (Apple Silicon): TeleSpec.app dentro de um .dmg.
# Uso (num Mac com Homebrew e Rust, na raiz do repositório): packaging/macos/build.sh
# O libmpv vem do Homebrew; o dylibbundler copia ele e as dependências para dentro do .app.
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
cd "$ROOT"
VER=$(sed -n '/^\[workspace.package\]/,/^\[/s/^version = "\(.*\)"/\1/p' Cargo.toml)
ARCH=$(uname -m)
BUILD="$ROOT/build"
mkdir -p "$BUILD"

brew list mpv >/dev/null 2>&1 || brew install mpv
brew list dylibbundler >/dev/null 2>&1 || brew install dylibbundler
brew list librsvg >/dev/null 2>&1 || brew install librsvg
echo "libmpv: $(brew list --versions mpv)"

cargo build --release --locked

APP="$BUILD/dist/TeleSpec.app"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources" "$APP/Contents/Frameworks"
cp target/release/telespec "$APP/Contents/MacOS/TeleSpec"
curl -fsSL -o "$APP/Contents/MacOS/yt-dlp" https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp_macos
chmod +x "$APP/Contents/MacOS/yt-dlp"
"$APP/Contents/MacOS/yt-dlp" --version

# bgutil (PO token do YouTube: AV1 acima de 1080p): plugin + servidor + deno em Resources/bgutil
case "$ARCH" in arm64) DENO_ALVO=aarch64-apple-darwin ;; *) DENO_ALVO=x86_64-apple-darwin ;; esac
packaging/bgutil/preparar.sh "$APP/Contents/Resources/bgutil" "$DENO_ALVO"
# assinatura ad-hoc do deno (o Apple Silicon recusa executável sem assinatura)
codesign --force --sign - "$APP/Contents/Resources/bgutil/deno"

# Ícone: SVG -> PNGs -> .icns
ICONSET="$BUILD/telespec.iconset"
rm -rf "$ICONSET"; mkdir -p "$ICONSET"
for size in 16 32 128 256 512; do
  rsvg-convert -w $size -h $size packaging/telespec.svg -o "$ICONSET/icon_${size}x${size}.png"
  rsvg-convert -w $((size*2)) -h $((size*2)) packaging/telespec.svg -o "$ICONSET/icon_${size}x${size}@2x.png"
done
iconutil -c icns "$ICONSET" -o "$APP/Contents/Resources/telespec.icns"

cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>TeleSpec</string>
  <key>CFBundleDisplayName</key><string>TeleSpec</string>
  <key>CFBundleIdentifier</key><string>io.github.marcio2aa.telespec</string>
  <key>CFBundleExecutable</key><string>TeleSpec</string>
  <key>CFBundleIconFile</key><string>telespec</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$VER</string>
  <key>CFBundleVersion</key><string>$VER</string>
  <key>LSMinimumSystemVersion</key><string>$(sw_vers -productVersion | cut -d. -f1).0</string>
  <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
PLIST

# libmpv e dependências para dentro do .app
dylibbundler -od -b -x "$APP/Contents/MacOS/TeleSpec" -d "$APP/Contents/Frameworks" \
  -p @executable_path/../Frameworks/ -s "$(brew --prefix)/lib"
# o dyld do macOS 15 recusa binário com o mesmo LC_RPATH repetido: deixa uma cópia de cada
dedup_rpath() {
  otool -l "$1" | awk '/cmd LC_RPATH/{getline; getline; print $2}' | sort | uniq -d | while read -r rp; do
    while [ "$(otool -l "$1" | awk '/cmd LC_RPATH/{getline; getline; print $2}' | grep -cxF "$rp")" -gt 1 ]; do
      install_name_tool -delete_rpath "$rp" "$1"
    done
  done
}
for f in "$APP/Contents/MacOS/TeleSpec" "$APP"/Contents/Frameworks/*.dylib; do dedup_rpath "$f"; done
echo "LC_RPATH do TeleSpec:"; otool -l "$APP/Contents/MacOS/TeleSpec" | awk '/cmd LC_RPATH/{getline; getline; print "  " $2}'
codesign --force --deep --sign - "$APP"
codesign --verify --deep --strict "$APP" && echo "assinatura ad-hoc ok"

# Nenhuma dependência pode apontar para fora do .app (Homebrew não existe no Mac do usuário)
LEAKS=$( { otool -L "$APP/Contents/MacOS/TeleSpec"; find "$APP/Contents/Frameworks" -name "*.dylib" -print0 | xargs -0 otool -L; } \
    2>/dev/null | grep -E "^\s+/(opt/homebrew|usr/local)/" | sort -u || true)
if [ -n "$LEAKS" ]; then echo "dependências fora do .app:"; echo "$LEAKS"; exit 1; fi
echo "tamanho do .app: $(du -sh "$APP" | cut -f1)"

STAGE="$BUILD/dmg"
rm -rf "$STAGE"; mkdir -p "$STAGE"
cp -R "$APP" "$STAGE/"
ln -s /Applications "$STAGE/Applications"
DMG="$BUILD/TeleSpec-$VER-macos-$ARCH.dmg"
rm -f "$DMG"
hdiutil create -volname "TeleSpec $VER" -srcfolder "$STAGE" -ov -format UDZO "$DMG"
ls -lh "$DMG"
