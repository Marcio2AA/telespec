//! Emotes de terceiros (7TV, BetterTTV, FrankerFaceZ): globais + do canal. (porte de emotes.py)
//!
//! Prioridade quando o mesmo nome existe em mais de um lugar (igual ao Chatterino):
//! canal > global, e 7TV > BTTV > FFZ.

use crate::chat::{EMOTE_HEIGHT, Part};
use crate::util::http;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};

#[derive(Clone, Debug, PartialEq)]
pub struct Emote {
    pub name: String,
    pub url: String,
    /// 0 = proporcional à altura
    pub width: i32,
    pub height: i32,
    pub zero_width: bool,
}

impl Emote {
    /// Parte de mensagem (imagem) deste emote.
    pub fn part(&self) -> Part {
        let mut p = Part::emote(&self.name, &self.url, self.width, self.height);
        p.zero_width = self.zero_width;
        p
    }
}

/// Mapa nome -> emote (trocado inteiro, nunca modificado no lugar).
pub type EmoteMap = Arc<HashMap<String, Emote>>;

fn get(url: &str) -> Option<Value> {
    match http().get(url).send() {
        Ok(r) if r.status().is_success() => match r.json::<Value>() {
            Ok(v) => Some(v),
            Err(e) => {
                log::debug!("{url} falhou: {e}");
                None
            }
        },
        Ok(r) => {
            log::debug!("{url} -> {}", r.status().as_u16());
            None
        }
        Err(e) => {
            log::debug!("{url} falhou: {e}");
            None
        }
    }
}

/// Tamanho de exibição: altura fixa (EMOTE_HEIGHT), largura proporcional (0 se desconhecida).
fn scale(w: i64, h: i64) -> (i32, i32) {
    if w == 0 || h == 0 {
        return (0, EMOTE_HEIGHT);
    }
    (((w as f64) * EMOTE_HEIGHT as f64 / h as f64).round_ties_even() as i32, EMOTE_HEIGHT)
}

fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(|x| x.as_str()).unwrap_or("")
}

fn arr(v: Option<&Value>) -> &[Value] {
    v.and_then(|x| x.as_array()).map(|a| a.as_slice()).unwrap_or(&[])
}

// ---------------------------------------------------------------- 7TV

/// Converte a lista de emotes de um emote-set da 7TV.
pub fn seventv_list(emotes: &[Value]) -> Vec<Emote> {
    let mut out = Vec::new();
    for e in emotes {
        let host = &e["data"]["host"];
        let files: HashMap<&str, &Value> = arr(host.get("files")).iter().map(|f| (s(f, "name"), f)).collect();
        let Some(f) = files.get("2x.webp").or_else(|| files.get("1x.webp")) else { continue };
        let base_url = s(host, "url");
        let name = s(e, "name");
        if base_url.is_empty() || name.is_empty() {
            continue;
        }
        // tamanho de exibição = o do arquivo 1x
        let base = files.get("1x.webp").unwrap_or(f);
        let (w, h) = scale(base["width"].as_i64().unwrap_or(0), base["height"].as_i64().unwrap_or(0));
        out.push(Emote {
            name: name.into(),
            url: format!("https:{base_url}/{}", s(f, "name")),
            width: w,
            height: h,
            zero_width: e["flags"].as_i64().unwrap_or(0) & 1 != 0,
        });
    }
    out
}

/// Emotes globais da 7TV.
pub fn seventv_global() -> Vec<Emote> {
    let v = get("https://7tv.io/v3/emote-sets/global").unwrap_or(Value::Null);
    seventv_list(arr(v.get("emotes")))
}

/// Emotes da 7TV do canal (`platform` = "twitch" ou "kick").
pub fn seventv_channel(user_id: &str, platform: &str) -> Vec<Emote> {
    let v = get(&format!("https://7tv.io/v3/users/{platform}/{user_id}")).unwrap_or(Value::Null);
    seventv_list(arr(v.get("emote_set").and_then(|x| x.get("emotes"))))
}

// ---------------------------------------------------------------- BTTV

/// Converte uma lista de emotes da BTTV.
pub fn bttv_list(emotes: &[Value]) -> Vec<Emote> {
    let (w, h) = scale(0, 0);
    emotes
        .iter()
        .filter(|e| !s(e, "code").is_empty() && !s(e, "id").is_empty())
        .map(|e| Emote {
            name: s(e, "code").into(),
            url: format!("https://cdn.betterttv.net/emote/{}/2x.webp", s(e, "id")),
            width: w,
            height: h,
            zero_width: false,
        })
        .collect()
}

/// Emotes globais da BTTV.
pub fn bttv_global() -> Vec<Emote> {
    let v = get("https://api.betterttv.net/3/cached/emotes/global").unwrap_or(Value::Null);
    bttv_list(arr(Some(&v)))
}

/// Emotes da BTTV do canal da Twitch (próprios + compartilhados).
pub fn bttv_channel(user_id: &str) -> Vec<Emote> {
    let v = get(&format!("https://api.betterttv.net/3/cached/users/twitch/{user_id}")).unwrap_or(Value::Null);
    let mut all: Vec<Value> = arr(v.get("channelEmotes")).to_vec();
    all.extend_from_slice(arr(v.get("sharedEmotes")));
    bttv_list(&all)
}

// ---------------------------------------------------------------- FFZ (via cache da BTTV)

/// Converte uma lista de emotes da FFZ (formato do cache da BTTV).
pub fn ffz_list(emotes: &[Value]) -> Vec<Emote> {
    let (w, h) = scale(0, 0);
    let mut out = Vec::new();
    for e in emotes {
        let imgs = &e["images"];
        let url = Some(s(imgs, "2x")).filter(|u| !u.is_empty()).unwrap_or_else(|| s(imgs, "1x"));
        if !s(e, "code").is_empty() && !url.is_empty() {
            out.push(Emote { name: s(e, "code").into(), url: url.into(), width: w, height: h, zero_width: false });
        }
    }
    out
}

/// Emotes globais da FFZ.
pub fn ffz_global() -> Vec<Emote> {
    let v = get("https://api.betterttv.net/3/cached/frankerfacez/emotes/global").unwrap_or(Value::Null);
    ffz_list(arr(Some(&v)))
}

/// Emotes da FFZ do canal da Twitch.
pub fn ffz_channel(user_id: &str) -> Vec<Emote> {
    let v = get(&format!("https://api.betterttv.net/3/cached/frankerfacez/users/twitch/{user_id}"))
        .unwrap_or(Value::Null);
    ffz_list(arr(Some(&v)))
}

// ---------------------------------------------------------------- loja

/// Junta listas; o último sobrescreve: passe em ordem crescente de prioridade.
pub fn merge(lists: Vec<Vec<Emote>>) -> HashMap<String, Emote> {
    let mut out = HashMap::new();
    for lst in lists {
        for e in lst {
            out.insert(e.name.clone(), e);
        }
    }
    out
}

/// Emotes globais: baixados uma vez e compartilhados por todos os chats abertos.
struct Global {
    map: Option<EmoteMap>,
    started: bool,
    stores: Vec<Weak<StoreInner>>,
}

static GLOBAL: Mutex<Global> = Mutex::new(Global { map: None, started: false, stores: Vec::new() });

fn global_map() -> EmoteMap {
    GLOBAL.lock().unwrap().map.clone().unwrap_or_default()
}

fn load_global() {
    let g = Arc::new(merge(vec![ffz_global(), bttv_global(), seventv_global()]));
    let n = g.len();
    let stores: Vec<Arc<StoreInner>> = {
        let mut gl = GLOBAL.lock().unwrap();
        gl.map = Some(g);
        gl.stores.retain(|w| w.strong_count() > 0);
        gl.stores.iter().filter_map(|w| w.upgrade()).collect()
    };
    for s in stores {
        s.rebuild();
    }
    log::info!("emotes globais: {n}");
}

fn ensure_global() {
    {
        let mut gl = GLOBAL.lock().unwrap();
        if gl.started {
            return;
        }
        gl.started = true;
    }
    let _ = std::thread::Builder::new().name("emotes-global".into()).spawn(load_global);
}

struct Chan {
    id: String,
    map: HashMap<String, Emote>,
}

struct StoreInner {
    chan: Mutex<Chan>,
    map: Mutex<EmoteMap>,
}

impl StoreInner {
    fn rebuild(&self) {
        let chan = self.chan.lock().unwrap();
        let mut m: HashMap<String, Emote> = (*global_map()).clone();
        m.extend(chan.map.iter().map(|(k, v)| (k.clone(), v.clone())));
        *self.map.lock().unwrap() = Arc::new(m);
    }
}

/// Mapa nome -> Emote de UM canal (globais + do canal). Carrega em threads; a leitura pega
/// o mapa atual (trocado inteiro, nunca modificado no lugar). Clonar compartilha a mesma loja.
#[derive(Clone)]
pub struct EmoteStore(Arc<StoreInner>);

impl Default for EmoteStore {
    fn default() -> Self {
        Self::new()
    }
}

impl EmoteStore {
    /// Loja nova, já com os globais (começa a baixá-los na primeira vez).
    pub fn new() -> Self {
        let inner = Arc::new(StoreInner {
            chan: Mutex::new(Chan { id: String::new(), map: HashMap::new() }),
            map: Mutex::new(global_map()),
        });
        GLOBAL.lock().unwrap().stores.push(Arc::downgrade(&inner));
        ensure_global();
        EmoteStore(inner)
    }

    /// Mapa atual nome -> emote.
    pub fn map(&self) -> EmoteMap {
        self.0.map.lock().unwrap().clone()
    }

    /// Emote com esse nome (exato), se houver.
    pub fn get(&self, name: &str) -> Option<Emote> {
        self.0.map.lock().unwrap().get(name).cloned()
    }

    /// Troca o canal (user id na plataforma). platform "kick": só 7TV (BTTV e FFZ são só da
    /// Twitch). `on_loaded` é chamado (na thread de carga) quando os emotes do canal chegam.
    pub fn set_channel(&self, user_id: &str, platform: &str, on_loaded: Option<Box<dyn FnOnce() + Send>>) {
        {
            let mut c = self.0.chan.lock().unwrap();
            c.id = user_id.to_string();
            c.map = HashMap::new();
        }
        self.0.rebuild();
        if user_id.is_empty() {
            return;
        }
        let inner = self.0.clone();
        let (uid, platform) = (user_id.to_string(), platform.to_string());
        let _ = std::thread::Builder::new().name("emotes-channel".into()).spawn(move || {
            let ch = if platform == "kick" {
                merge(vec![seventv_channel(&uid, "kick")])
            } else {
                merge(vec![ffz_channel(&uid), bttv_channel(&uid), seventv_channel(&uid, "twitch")])
            };
            let n = ch.len();
            {
                let mut c = inner.chan.lock().unwrap();
                if c.id != uid {
                    return; // já trocou de canal
                }
                c.map = ch;
            }
            inner.rebuild();
            log::info!("emotes do canal {uid}: {n}");
            if let Some(f) = on_loaded {
                f();
            }
        });
    }
}

/// Divide um trecho de texto em partes (como o `words` do message_parts do Palco): cada palavra
/// leva o espaço que vem depois ("palavra "); palavra que é emote vira imagem (+ " " se tinha
/// espaço); espaços soltos são grudados no texto anterior. Links ficam marcados.
pub fn text_parts(chunk: &str, emotes: &HashMap<String, Emote>, parts: &mut Vec<Part>) {
    for w in split_words(chunk) {
        let core = w.trim_end();
        if let Some(e) = emotes.get(core).filter(|_| !core.is_empty()) {
            parts.push(e.part());
            if w != core {
                parts.push(Part::text(" "));
            }
        } else if w.trim().is_empty() && parts.last().is_some_and(|p| !p.emote) {
            parts.last_mut().unwrap().text.push_str(w);
        } else {
            let mut p = Part::text(w);
            p.link = core.starts_with("http://") || core.starts_with("https://");
            parts.push(p);
        }
    }
}

/// Equivale a `re.findall(r"\S+\s*|\s+", chunk)`.
fn split_words(chunk: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut chars = chunk.char_indices().peekable();
    while let Some(&(start, c)) = chars.peek() {
        if !c.is_whitespace() {
            while chars.peek().is_some_and(|(_, c)| !c.is_whitespace()) {
                chars.next();
            }
        }
        while chars.peek().is_some_and(|(_, c)| c.is_whitespace()) {
            chars.next();
        }
        let end = chars.peek().map(|&(j, _)| j).unwrap_or(chunk.len());
        out.push(&chunk[start..end]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn palavras() {
        assert_eq!(split_words("oi  tudo bem "), vec!["oi  ", "tudo ", "bem "]);
        assert_eq!(split_words("  a"), vec!["  ", "a"]);
        assert!(split_words("").is_empty());
    }

    #[test]
    fn partes_com_emote() {
        let mut m = HashMap::new();
        m.insert("KEKW".to_string(), Emote { name: "KEKW".into(), url: "u".into(), width: 0, height: 28, zero_width: false });
        let mut p = Vec::new();
        text_parts("ri KEKW muito https://x.y", &m, &mut p);
        let t: Vec<(bool, &str)> = p.iter().map(|x| (x.emote, x.text.as_str())).collect();
        assert_eq!(t, vec![(false, "ri "), (true, "KEKW"), (false, " "), (false, "muito "), (false, "https://x.y")]);
        assert!(p[4].link);
    }

    #[test]
    fn listas() {
        let stv = json!([{"name": "x", "flags": 1, "data": {"host": {"url": "//cdn.7tv.app/emote/1",
            "files": [{"name": "1x.webp", "width": 56, "height": 32}, {"name": "2x.webp", "width": 112, "height": 64}]}}}]);
        let e = &seventv_list(stv.as_array().unwrap())[0];
        assert_eq!(e.url, "https://cdn.7tv.app/emote/1/2x.webp");
        assert_eq!((e.width, e.height, e.zero_width), (49, 28, true));
        let b = bttv_list(json!([{"code": "a", "id": "9"}, {"code": "b"}]).as_array().unwrap());
        assert_eq!(b.len(), 1);
        let f = ffz_list(json!([{"code": "c", "images": {"1x": "u1", "2x": null}}]).as_array().unwrap());
        assert_eq!(f[0].url, "u1");
    }
}
