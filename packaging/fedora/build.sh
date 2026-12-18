#!/usr/bin/env bash
# Gera o RPM do Fedora em build/, num contêiner da versão pedida (o CI chama com DENTRO=1, já num).
#   packaging/fedora/build.sh [versão do Fedora]     (padrão: 45)
# Compila o que está na pasta, com ou sem commit. O cargo fica em cache no volume "telespec-cargo".
# TELESPEC_KICK_CLIENT_ID/SECRET no ambiente entram no binário; sem elas, o login da Kick só
# funciona com <config>/kick_embutido.json.
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
FEDORA=${1:-45}
if [ "${DENTRO:-}" != 1 ]; then
  mkdir -p "$ROOT/build"
  [ -n "${TELESPEC_KICK_CLIENT_ID:-}" ] || echo "aviso: sem a credencial da Kick; este RPM é só para teste"
  exec podman run --rm --security-opt label=disable -e DENTRO=1 -e SAIDA=/saida \
    -e TELESPEC_KICK_CLIENT_ID -e TELESPEC_KICK_CLIENT_SECRET \
    -v "$ROOT:/src:ro" -v "$ROOT/build:/saida" -v telespec-cargo:/root/.cargo \
    "registry.fedoraproject.org/fedora:$FEDORA" bash /src/packaging/fedora/build.sh
fi
SPEC=$ROOT/packaging/fedora/telespec.spec
VER=$(sed -n 's/^Version: *//p' "$SPEC")
dnf install -y -q rpm-build dnf5-plugins
dnf builddep -y -q "$SPEC"
SAIDA=${SAIDA:-$ROOT/build}
TOP=/root/rpmbuild
mkdir -p "$TOP/SOURCES" "$SAIDA"
tar -C "$ROOT" --exclude=./target --exclude=./build --exclude=./.git --transform "s,^\.,telespec-$VER," \
  -czf "$TOP/SOURCES/telespec-$VER.tar.gz" .
rpmbuild -bb --define "_topdir $TOP" "$SPEC"
cp "$TOP"/RPMS/x86_64/telespec-"$VER"-*.x86_64.rpm "$SAIDA/"
ls -la "$SAIDA"/*.rpm
