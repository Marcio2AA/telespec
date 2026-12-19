#!/usr/bin/env python3
"""Gera as fontes de ícones embutidas no TeleSpec (só os símbolos que a interface usa).

Fora do Linux o Slint não acha sozinho uma fonte do sistema para símbolos (⌕ ▦ ⚙ ⤢…), e no Linux
depende do que está instalado. Ao usar um símbolo novo numa tela, acrescente-o aqui e rode de novo;
o teste `icones_cobertos` (crates/ui/src/lib.rs) acusa os que faltarem.

Requisitos: python fonttools, ttf-dejavu e noto-fonts em /usr/share/fonts.
"""
import tempfile
from pathlib import Path

from fontTools import merge, subset
from fontTools.ttLib import TTFont
from fontTools.ttLib.tables._c_m_a_p import CmapSubtable

AQUI = Path(__file__).parent
FONTES = Path("/usr/share/fonts")
DEJAVU = "TTF/DejaVuSans.ttf"
SYM = "noto/NotoSansSymbols-Regular.ttf"
SYM2 = "noto/NotoSansSymbols2-Regular.ttf"
MATH = "noto/NotoSansMath-Regular.ttf"

# arquivo de saída -> (nome da família, {fonte: {símbolo na tela: símbolo na fonte}})
SAIDAS = {
    "icones-dejavu.ttf": ("TeleSpec Icones", {
        DEJAVU: {c: c for c in "‹›←→↓↗↪↺⊞⌂▦▶▾◧◷★☆☰♥⚙✓✕❚⟳"} | {"＋": "+"},
    }),
    "icones-noto.ttf": ("TeleSpec Icones Noto", {
        SYM: {"⌕": "⌕"},
        SYM2: {c: c for c in "👁🛡"},
        MATH: {c: c for c in "⤡⤢"},
    }),
    # em preto e branco: só para sistemas sem fonte de emoji
    "icones-emoji.ttf": ("TeleSpec Icones Emoji", {
        SYM2: {c: c for c in "👍👎📊🔇🔊"} | {"💬": "🗨"},
        MATH: {"🌐": "⊕"},
    }),
}


def recorte(fonte, mapa, destino):
    f = TTFont(FONTES / fonte)
    op = subset.Options(layout_features=[], hinting=False, name_IDs=[0, 1, 2, 13, 14], notdef_outline=True)
    op.drop_tables += ["MATH", "GPOS", "GSUB", "GDEF", "kern", "FFTM", "vhea", "vmtx"]
    s = subset.Subsetter(op)
    s.populate(text="".join(mapa.values()))
    s.subset(f)
    f["OS/2"].version = 4  # o merge exige os mesmos campos em todas
    for campo in ("usLowerOpticalPointSize", "usUpperOpticalPointSize"):
        f["OS/2"].__dict__.pop(campo, None)
    for campo in ("sxHeight", "sCapHeight", "usDefaultChar", "usBreakChar", "usMaxContext"):
        f["OS/2"].__dict__.setdefault(campo, 0)
    cmap = f.getBestCmap()
    novo = {ord(tela): cmap[ord(orig)] for tela, orig in mapa.items()}
    tabelas = []
    for formato, enc in ((4, 1), (12, 10)):
        t = CmapSubtable.newSubtable(formato)
        t.platformID, t.platEncID, t.language = 3, enc, 0
        t.cmap = {k: v for k, v in novo.items() if k <= 0xFFFF or formato == 12}
        tabelas.append(t)
    f["cmap"].tables = tabelas
    f.save(destino)


for saida, (familia, partes) in SAIDAS.items():
    with tempfile.TemporaryDirectory() as tmp:
        arqs = []
        for i, (fonte, mapa) in enumerate(partes.items()):
            arqs.append(f"{tmp}/{i}.ttf")
            recorte(fonte, mapa, arqs[-1])
        f = merge.Merger().merge(arqs) if len(arqs) > 1 else TTFont(arqs[0])
    nomes = f["name"]
    for ident, texto in ((1, familia), (2, "Regular"), (4, familia), (6, familia.replace(" ", ""))):
        nomes.setName(texto, ident, 3, 1, 0x409)
        nomes.removeNames(nameID=ident, platformID=1)
    f.save(AQUI / saida)
    falta = {c for m in partes.values() for c in m if ord(c) not in TTFont(AQUI / saida).getBestCmap()}
    assert not falta, f"{saida}: faltou {falta}"
    print(saida, (AQUI / saida).stat().st_size, "bytes")
