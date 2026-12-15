#!/usr/bin/env bash
# Monta a pasta do gerador de PO token do YouTube (bgutil) que vai dentro dos pacotes:
#   <destino>/plugins/bgutil/yt_dlp_plugins   plugin do yt-dlp
#   <destino>/server/{src,node_modules,...}   servidor (só JavaScript/WASM, igual em todo SO)
#   <destino>/deno                            deno da plataforma, que roda o servidor
# Uso: packaging/bgutil/preparar.sh <destino> <alvo do deno>
#   alvos: x86_64-unknown-linux-gnu | aarch64-apple-darwin | x86_64-apple-darwin | x86_64-pc-windows-msvc
# (o Windows usa packaging/windows/build.ps1, que faz o mesmo em PowerShell)
set -euo pipefail
DEST=$(mkdir -p "$1" && cd "$1" && pwd)
ALVO=$2
BGUTIL=2.0.2
SHA256=1f2ae9ec39405b8e80397dfc2551f58deed09d8dff4b2b8fbc314df8e091c0a1
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT

curl -fsSL -o "$TMP/bgutil.tar.gz" "https://github.com/Brainicism/bgutil-ytdlp-pot-provider/archive/$BGUTIL/bgutil-$BGUTIL.tar.gz"
echo "$SHA256  $TMP/bgutil.tar.gz" | { sha256sum -c - 2>/dev/null || shasum -a 256 -c -; }
mkdir -p "$TMP/src" && tar -xzf "$TMP/bgutil.tar.gz" -C "$TMP/src" --strip-components=1

curl -fsSL -o "$TMP/deno.zip" "https://github.com/denoland/deno/releases/latest/download/deno-$ALVO.zip"
unzip -q -o "$TMP/deno.zip" deno -d "$DEST"
chmod +x "$DEST/deno"
"$DEST/deno" --version | head -1

rm -rf "$DEST/plugins" "$DEST/server"
mkdir -p "$DEST/plugins/bgutil" "$DEST/server"
cp -r "$TMP/src/plugin/yt_dlp_plugins" "$DEST/plugins/bgutil/"
cp -r "$TMP/src/server/src" "$TMP/src/server/package.json" "$DEST/server/"
cp "$TMP/src/LICENSE" "$DEST/LICENSE-bgutil"
# só dependências de produção e sem o canvas (módulo nativo que o servidor não usa)
python3 - "$DEST/server/package.json" <<'PY'
import json, sys
p = json.load(open(sys.argv[1]))
p.pop('devDependencies', None)
p['dependencies'].pop('canvas', None)
json.dump(p, open(sys.argv[1], 'w'))
PY
echo '{}' > "$DEST/server/deno.json"
(cd "$DEST/server" && DENO_DIR="$TMP/deno-cache" "$DEST/deno" install)
du -sh "$DEST"
