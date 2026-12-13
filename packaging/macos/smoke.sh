#!/usr/bin/env bash
# Teste de fumaça no CI do macOS: abre o .app tocando uma live, tira um print e falha se o app
# não abrir, entrar em pânico ou o vídeo não tocar.
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
BUILD="$ROOT/build"
CH=$(python3 -I "$ROOT/packaging/canal_teste.py" twitch)
[ -n "$CH" ] || CH="kick:$(python3 -I "$ROOT/packaging/canal_teste.py" kick)"
echo "canal de teste: $CH"
export TELESPEC_NO_UPDATE=1 TELESPEC_PLAY="$CH" TELESPEC_SHOT="$BUILD/macos-smoke.png" TELESPEC_SHOT_DELAY=40000 \
       TELESPEC_LOG="$BUILD/macos-smoke.log" XDG_CONFIG_HOME="$BUILD/cfg" XDG_CACHE_HOME="$BUILD/cache"
"$BUILD/dist/TeleSpec.app/Contents/MacOS/TeleSpec" > "$BUILD/macos-smoke.out" 2>&1 &
PID=$!
for _ in $(seq 1 120); do kill -0 $PID 2>/dev/null || break; sleep 1; done
kill $PID 2>/dev/null || true
tail -30 "$BUILD/macos-smoke.out"
grep -E "vídeo|decodifica|OpenGL|erro|print" "$BUILD/macos-smoke.log" | head -40 || true
test -s "$BUILD/macos-smoke.png" || { echo "sem print: o app não chegou a abrir"; tail -50 "$BUILD/macos-smoke.log" || true; exit 1; }
if grep -q "panicked" "$BUILD/macos-smoke.out" "$BUILD/macos-smoke.log"; then echo "pânico no app"; exit 1; fi
grep -q "vídeo [0-9][0-9]*p, decodificação" "$BUILD/macos-smoke.log" || { echo "o vídeo não chegou a tocar"; exit 1; }
echo "OK"
