"""Gera e assina o manifesto das atualizações automáticas (crates/system/src/updater.rs).

Uso (no CI, job de release): python3 packaging/manifesto.py <tag vX.Y.Z> <pasta com os pacotes> <saída>
Lê a chave privada Ed25519 (32 bytes, base64) de TELESPEC_UPDATE_KEY e precisa do pacote cryptography.
Grava <saída>/telespec-update.json e <saída>/telespec-update.json.sig (assinatura em hex).
"""
import base64
import hashlib
import json
import os
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent

PATTERNS = {
    "windows-installer": "TeleSpec-*-windows-x64-instalador.exe",
    "macos-arm64": "TeleSpec-*-macos-arm64.dmg",
    "appimage-x86_64": "TeleSpec-*-x86_64.AppImage",
    "arch-x86_64": "telespec-*-x86_64.pkg.tar.zst",
    "fedora-x86_64": "telespec-*.x86_64.rpm",
}


def main():
    tag, dist, out = sys.argv[1], Path(sys.argv[2]), Path(sys.argv[3])
    version = tag.lstrip("v")
    # a versão dentro do app TEM que ser a da tag: senão o app se acha velho e se atualiza em loop
    cargo = (ROOT / "Cargo.toml").read_text()
    app_ver = re.search(r'\[workspace\.package\]\s*version = "(.+?)"', cargo).group(1)
    pkg_ver = re.search(r"^pkgver=(.+)$", (ROOT / "packaging/arch/PKGBUILD").read_text(), re.M).group(1)
    rpm_ver = re.search(r"^Version: *(.+)$", (ROOT / "packaging/fedora/telespec.spec").read_text(), re.M).group(1)
    if not (version == app_ver == pkg_ver == rpm_ver):
        sys.exit(f"versões não batem: tag {version}, Cargo.toml {app_ver}, PKGBUILD {pkg_ver}, spec {rpm_ver}")

    files = {}
    for kind, pat in PATTERNS.items():
        found = sorted(dist.rglob(pat))
        if not found and kind == "macos-arm64" and os.environ.get("TELESPEC_SEM_MACOS"):
            print("aviso: sem pacote do macOS nesta versão")
            continue
        if not found and kind == "fedora-x86_64":
            # é compilado à mão (packaging/fedora/build.sh), fora do CI
            print("aviso: sem o RPM do Fedora nesta versão")
            continue
        if len(found) != 1:
            sys.exit(f"{kind}: esperava 1 arquivo {pat}, achei {len(found)}")
        f = found[0]
        h = hashlib.sha256()
        with open(f, "rb") as fh:
            for chunk in iter(lambda: fh.read(1 << 20), b""):
                h.update(chunk)
        files[kind] = {"name": f.name, "sha256": h.hexdigest(), "size": f.stat().st_size}

    body = json.dumps({"version": version, "files": files}, indent=1, sort_keys=True).encode()

    from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey, Ed25519PublicKey
    from cryptography.hazmat.primitives import serialization as ser

    key = Ed25519PrivateKey.from_private_bytes(base64.b64decode(os.environ["TELESPEC_UPDATE_KEY"]))
    sig = key.sign(body)
    # confere com a chave pública gravada no app
    hexkey = re.search(r'PUBLIC_KEY: \[u8; 32\] = hex_key\("([0-9a-f]{64})"\)',
                       (ROOT / "crates/system/src/updater.rs").read_text()).group(1)
    public = bytes.fromhex(hexkey)
    if key.public_key().public_bytes(ser.Encoding.Raw, ser.PublicFormat.Raw) != public:
        sys.exit("a chave TELESPEC_UPDATE_KEY não corresponde à PUBLIC_KEY do updater.rs")
    Ed25519PublicKey.from_public_bytes(public).verify(sig, body)

    out.mkdir(parents=True, exist_ok=True)
    (out / "telespec-update.json").write_bytes(body)
    (out / "telespec-update.json.sig").write_text(sig.hex() + "\n")
    print(body.decode())


if __name__ == "__main__":
    main()
