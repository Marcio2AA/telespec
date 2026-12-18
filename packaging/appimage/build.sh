#!/usr/bin/env bash
# Gera TeleSpec-<versão>-x86_64.AppImage. Pensado para rodar no Ubuntu 24.04 (GitHub Actions);
# o resultado roda em distros com glibc >= 2.39 (2024 em diante).
#   binário Rust + libmpv do Ubuntu com as dependências copiadas pelo linuxdeploy + yt-dlp + bgutil
#   (plugin do PO token + servidor + deno, em usr/bin/bgutil).
#   GL/EGL, libdrm, libgbm, libva, wayland, X11 e áudio ficam de fora: vêm do sistema, para
#   casar com o driver de vídeo e o compositor de quem roda.
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
VERSION=$(sed -n '/^\[workspace.package\]/,/^\[/s/^version = "\(.*\)"/\1/p' "$ROOT/Cargo.toml")
WORK=${WORK:-$ROOT/build/appimage}
APPDIR=$WORK/AppDir
OUT=${OUT:-$ROOT/build/TeleSpec-$VERSION-x86_64.AppImage}
export APPIMAGE_EXTRACT_AND_RUN=1  # as ferramentas AppImage rodam sem FUSE

echo "== compilando $VERSION"
(cd "$ROOT" && cargo build --release --locked)

rm -rf "$WORK"
mkdir -p "$APPDIR/usr/bin" "$APPDIR/usr/lib" "$WORK/tools"
cd "$WORK"
curl -fsSL -o tools/linuxdeploy https://github.com/linuxdeploy/linuxdeploy/releases/download/continuous/linuxdeploy-x86_64.AppImage
curl -fsSL -o tools/appimagetool https://github.com/AppImage/appimagetool/releases/download/continuous/appimagetool-x86_64.AppImage
chmod +x tools/*

install -m755 "$ROOT/target/release/telespec" "$APPDIR/usr/bin/telespec"
echo "== yt-dlp (versão autônoma, já com o Python dentro)"
curl -fsSL -o "$APPDIR/usr/bin/yt-dlp" https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp_linux
chmod +x "$APPDIR/usr/bin/yt-dlp"
"$APPDIR/usr/bin/yt-dlp" --version

echo "== bgutil (PO token do YouTube: AV1 acima de 1080p)"
"$ROOT/packaging/bgutil/preparar.sh" "$APPDIR/usr/bin/bgutil" x86_64-unknown-linux-gnu

echo "== libmpv + dependências"
./tools/linuxdeploy --appdir "$APPDIR" --executable "$APPDIR/usr/bin/telespec" \
  --exclude-library 'libGL*' --exclude-library 'libEGL*' --exclude-library 'libOpenGL*' \
  --exclude-library 'libdrm*' --exclude-library 'libgbm*' --exclude-library 'libva*' \
  --exclude-library 'libvdpau*' --exclude-library 'libwayland-*' --exclude-library 'libxcb*' \
  --exclude-library 'libX11*' --exclude-library 'libxkbcommon*' --exclude-library 'libasound*' \
  --exclude-library 'libpulse*' --exclude-library 'libpipewire*'
# o libmpv do Ubuntu pede estas diretamente, e nem toda distro as tem instaladas
for l in libjack.so.0 libusb-1.0.so.0 libzstd.so.1; do
  [ -e "$APPDIR/usr/lib/$l" ] || cp -L "/usr/lib/x86_64-linux-gnu/$l" "$APPDIR/usr/lib/"
done
# libva/libvdpau: reserva usada só quando o sistema não tem as dele
mkdir -p "$APPDIR/usr/lib/fallback"
for l in libva.so.2 libva-drm.so.2 libva-x11.so.2 libva-wayland.so.2 libvdpau.so.1; do
  cp -L "/usr/lib/x86_64-linux-gnu/$l" "$APPDIR/usr/lib/fallback/"
done
# O linuxdeploy só põe RUNPATH no que ele mesmo copia, e o RUNPATH do binário não vale para as
# dependências das bibliotecas: sem isto a libjack procura a libdb só no sistema (o Fedora não a tem).
for l in libjack.so.0 libusb-1.0.so.0 libzstd.so.1; do
  patchelf --set-rpath '$ORIGIN' "$APPDIR/usr/lib/$l"
done
for f in "$APPDIR"/usr/lib/fallback/*; do patchelf --set-rpath '$ORIGIN:$ORIGIN/..' "$f"; done
echo "== conferindo: biblioteca embutida que precisa de outra embutida tem de ter RUNPATH"
ruim=0
for f in "$APPDIR"/usr/lib/*.so* "$APPDIR"/usr/lib/fallback/*; do
  dyn=$(readelf -d "$f")
  case $dyn in *'$ORIGIN'*) continue ;; esac
  for n in $(sed -n 's/.*(NEEDED).*\[\(.*\)\]/\1/p' <<<"$dyn"); do
    if [ -e "$APPDIR/usr/lib/$n" ]; then echo "sem RUNPATH: ${f#"$APPDIR"/} -> $n"; ruim=1; fi
  done
done
[ "$ruim" = 0 ] || exit 1
readelf -d "$APPDIR/usr/bin/telespec" | grep -E "RUNPATH|RPATH"
ls "$APPDIR/usr/lib" | head -100

echo "== AppRun, .desktop, ícone"
cat > "$APPDIR/AppRun" <<'RUN'
#!/bin/sh
HERE="$(dirname "$(readlink -f "$0")")"
# as bibliotecas embutidas vêm pelo RUNPATH do binário; só a reserva de libva/libvdpau
# entra pelo LD_LIBRARY_PATH, e só quando o sistema não tem as dele
has_sys() { for d in /usr/lib64 /usr/lib /usr/lib/x86_64-linux-gnu /lib/x86_64-linux-gnu; do
              [ -e "$d/$1" ] && return 0; done; return 1; }
if ! { has_sys libva-drm.so.2 && has_sys libvdpau.so.1; }; then
  export LD_LIBRARY_PATH="$HERE/usr/lib/fallback${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
  # só a libva de reserva (do Ubuntu) precisa saber onde ficam os drivers; a do sistema já sabe, e
  # forçar a lista escondia o driver com H.264 do RPM Fusion (dri-freeworld) no Fedora
  if [ -z "${LIBVA_DRIVERS_PATH:-}" ]; then
    export LIBVA_DRIVERS_PATH="/usr/lib64/dri-nonfree:/usr/lib64/dri-freeworld:/usr/lib64/dri:/usr/lib/x86_64-linux-gnu/dri:/usr/lib/dri:/run/opengl-driver/lib/dri"
  fi
fi
exec "$HERE/usr/bin/telespec" "$@"
RUN
chmod +x "$APPDIR/AppRun"
rm -f "$APPDIR"/*.desktop "$APPDIR"/*.svg "$APPDIR"/*.png "$APPDIR/.DirIcon"
cp "$ROOT/packaging/telespec.desktop" "$ROOT/packaging/telespec.svg" "$APPDIR/"
rsvg-convert -w 256 -h 256 "$ROOT/packaging/telespec.svg" -o "$APPDIR/.DirIcon"
mkdir -p "$APPDIR/usr/share/applications" "$APPDIR/usr/share/icons/hicolor/scalable/apps"
cp "$ROOT/packaging/telespec.desktop" "$APPDIR/usr/share/applications/"
cp "$ROOT/packaging/telespec.svg" "$APPDIR/usr/share/icons/hicolor/scalable/apps/"

echo "== empacotando"
du -sh "$APPDIR"
ARCH=x86_64 ./tools/appimagetool --no-appstream "$APPDIR" "$OUT"
ls -la "$OUT"
