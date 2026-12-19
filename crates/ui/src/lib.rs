//! Interface do TeleSpec (Slint): todo o código gerado de ui/main.slint.
slint::include_modules!();

use slint::fontique_012::fontique::{Blob, Collection, GenericFamily};
use std::sync::Arc;

/// Símbolos da interface (⌕ ▦ ⚙ ⤢…), recortados da DejaVu e da Noto por fonts/gerar.py.
const ICONS: [&[u8]; 2] = [include_bytes!("../fonts/icones-dejavu.ttf"), include_bytes!("../fonts/icones-noto.ttf")];
/// Emojis dos botões em preto e branco, para sistemas sem fonte de emoji.
const ICONS_EMOJI: &[u8] = include_bytes!("../fonts/icones-emoji.ttf");

/// Registra as fontes de ícones como reserva das do sistema. Chamar depois de escolher o backend e
/// antes de criar a janela.
///
/// No Windows e no macOS o fontique só procura fonte reserva por escrita (latim, árabe…), e símbolos
/// não são de nenhuma: sem isto viram quadradinhos. No Linux dependeria das fontes instaladas.
pub fn install_icon_fonts() {
    let mut fonts = slint::fontique_012::shared_collection();
    append(&mut fonts, GenericFamily::SansSerif, &ICONS);
    append(&mut fonts, GenericFamily::Emoji, &[ICONS_EMOJI]);
}

/// Põe as fontes no FIM da família: as registradas pelo app passariam na frente das do sistema
/// (e o emoji preto e branco, na frente do colorido), por isso a lista do sistema é repetida antes.
fn append(fonts: &mut Collection, generic: GenericFamily, data: &[&'static [u8]]) {
    let mut ids: Vec<_> = fonts.generic_families(generic).collect();
    for d in data {
        ids.extend(fonts.register_fonts(Blob::new(Arc::new(*d)), None).into_iter().map(|(id, _)| id));
    }
    fonts.set_generic_families(generic, ids.into_iter());
}

#[cfg(test)]
mod tests {
    use super::*;
    use slint::fontique_012::fontique::{CollectionOptions, QueryStatus, SourceCache};

    /// Todo símbolo usado nas telas (.slint) existe nas fontes embutidas.
    #[test]
    fn icones_cobertos() {
        // sem fontes do sistema: só valem as embutidas
        let mut fonts = Collection::new(CollectionOptions { shared: false, system_fonts: false });
        append(&mut fonts, GenericFamily::SansSerif, &ICONS);
        append(&mut fonts, GenericFamily::Emoji, &[ICONS_EMOJI]);
        let mut cache = SourceCache::default();
        let mut missing = std::collections::BTreeSet::new();
        let mut seen = 0;
        for f in std::fs::read_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/ui")).unwrap() {
            let path = f.unwrap().path();
            if path.extension().is_none_or(|e| e != "slint") {
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap();
            let code = text.lines().filter(|l| !l.trim_start().starts_with("//"));
            for c in code.flat_map(str::chars).filter(|c| matches!(*c as u32, 0x2039 | 0x203a | 0x2190..=0x2bff | 0xff00.. )) {
                seen += 1;
                let mut found = false;
                let mut q = fonts.query(&mut cache);
                q.set_families([GenericFamily::SansSerif, GenericFamily::Emoji]);
                q.matches_with(|font| {
                    found = font.charmap().and_then(|m| m.map(c)).is_some_and(|g| g != 0);
                    if found { QueryStatus::Stop } else { QueryStatus::Continue }
                });
                if !found {
                    missing.insert(c);
                }
            }
        }
        assert!(seen > 30, "a busca de símbolos não leu as telas ({seen})");
        assert!(missing.is_empty(), "acrescente em fonts/gerar.py: {missing:?}");
    }
}
