#!/usr/bin/env bash
# Teste de fumaça do AppImage no CI: abre o app num X virtual tocando uma live, tira um print
# e falha se o app não abrir, entrar em pânico ou o vídeo não tocar.
set -euo pipefail
APPIMAGE=$(readlink -f "$1")
OUTDIR=$(readlink -f "${2:-build}")
HERE=$(dirname "$(readlink -f "$0")")
CH=$(python3 -I "$HERE/../canal_teste.py" twitch)
[ -n "$CH" ] || CH="kick:$(python3 -I "$HERE/../canal_teste.py" kick)"
echo "canal de teste: $CH"
export APPIMAGE_EXTRACT_AND_RUN=1 TELESPEC_NO_UPDATE=1 TELESPEC_PLAY="$CH" \
       TELESPEC_SHOT="$OUTDIR/appimage-smoke.png" TELESPEC_SHOT_DELAY=40000 \
       TELESPEC_LOG="$OUTDIR/appimage-smoke.log" XDG_CONFIG_HOME="$OUTDIR/cfg" XDG_CACHE_HOME="$OUTDIR/cache" \
       WINIT_UNIX_BACKEND=x11 WAYLAND_DISPLAY=
timeout 120 xvfb-run -a -s "-screen 0 1440x860x24" "$APPIMAGE" > "$OUTDIR/appimage-smoke.out" 2>&1 || true
cat "$OUTDIR/appimage-smoke.out" | tail -30
grep -E "vídeo|decodifica|erro|print" "$OUTDIR/appimage-smoke.log" | head -40 || true
test -s "$OUTDIR/appimage-smoke.png" || { echo "sem print: o app não chegou a abrir"; tail -50 "$OUTDIR/appimage-smoke.log" || true; exit 1; }
if grep -q "panicked" "$OUTDIR/appimage-smoke.out" "$OUTDIR/appimage-smoke.log"; then echo "pânico no app"; exit 1; fi
grep -q "vídeo [0-9][0-9]*p, decodificação" "$OUTDIR/appimage-smoke.log" || { echo "o vídeo não chegou a tocar"; exit 1; }
echo "OK"
