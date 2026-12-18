//! YouTube: busca, "Em alta", quem está ao vivo e o vídeo das lives — tudo sem login e sem cota.
//!
//! Usa a mesma API interna que o site youtube.com usa para qualquer visitante ("innertube",
//! /youtubei/v1/...), o feed RSS público de cada canal e o programa yt-dlp para achar os links
//! do vídeo. Nada disso é documentado e pode mudar; a conta (inscrições, inscrever-se) fica em
//! auth.rs.
//!
//! O vídeo ao vivo:
//! * até 1080p o YouTube também entrega HLS, mas 1440p e 4K só existem em DASH (VP9), em
//!   segmentos numerados (&sq=N). O yt-dlp com `--live-from-start` lista esses formatos; o
//!   dash.rs transforma em uma playlist HLS local que o mpv toca (os segmentos vêm direto do
//!   YouTube). Assim todas as qualidades usam o mesmo caminho.
//! * se a live não tiver DASH, cai no HLS do próprio YouTube (escolha de qualidade pelo
//!   hls-bitrate do mpv).

use crate::auth::YouTubeWeb;
use regex::Regex;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex, OnceLock, RwLock};
use std::time::Duration;
use telespec_core::Item;
use telespec_core::util::{Res, now};

pub const SITE: &str = "https://www.youtube.com";
pub const WEB_VERSION: &str = "2.20261201.00.00";
pub const UA: &str = "Mozilla/5.0 (X11; Linux x86_64; rv:140.0) Gecko/20100101 Firefox/140.0";
/// página "Ao vivo" do YouTube
pub const LIVE_DESTINATION: &str = "UC4R8DWoMoI7CAwX8_LjQHig";
/// filtro da busca: só ao vivo
pub const FILTER_LIVE: &str = "EgJAAQ==";
/// filtro da busca: só canais
pub const FILTER_CHANNELS: &str = "EgIQAg==";
/// Marca no fim da URL do master HLS do YouTube: "#palco-hls-bitrate=N" (o player passa ao mpv).
pub const HLS_BITRATE_MARK: &str = "#palco-hls-bitrate=";

/// Idioma do filtro de navegação (ISO 639-1) -> (hl, gl) do YouTube; o YouTube não filtra lives
/// por idioma, mas a região muda o que aparece em "Ao vivo" e na busca.
pub fn region(language: &str) -> (&'static str, &'static str) {
    match language {
        "en" => ("en", "US"),
        "es" => ("es", "ES"),
        "fr" => ("fr", "FR"),
        "de" => ("de", "DE"),
        "it" => ("it", "IT"),
        "ru" => ("ru", "RU"),
        "tr" => ("tr", "TR"),
        "ar" => ("ar", "SA"),
        "pl" => ("pl", "PL"),
        "nl" => ("nl", "NL"),
        "ja" => ("ja", "JP"),
        "ko" => ("ko", "KR"),
        "zh" => ("zh-TW", "TW"),
        _ => ("pt", "BR"),
    }
}

/// "Categorias" do YouTube: não há lista oficial de jogos/categorias de lives; cada uma é
/// uma busca só de lives.
pub const CATEGORIES: [(&str, &str); 16] = [
    ("Jogos", "jogos ao vivo"),
    ("Música", "música ao vivo"),
    ("Notícias", "notícias ao vivo"),
    ("Esportes", "esportes ao vivo"),
    ("Minecraft", "minecraft"),
    ("GTA", "gta"),
    ("Fortnite", "fortnite"),
    ("League of Legends", "league of legends"),
    ("Valorant", "valorant"),
    ("Counter-Strike", "counter strike"),
    ("Free Fire", "free fire"),
    ("Futebol", "futebol"),
    ("Podcasts", "podcast ao vivo"),
    ("Lo-fi / Relaxar", "lofi"),
    ("Natureza / 4K", "4k ao vivo"),
    ("Ciência e espaço", "nasa ao vivo"),
];

/// Uma qualidade do vídeo (mesmos campos da Twitch). Urls internas: "ytdash:<v>:<a>" (live em
/// DASH, ver dash.rs), "ytvod:<v>:<a>" (vídeo gravado) ou o master HLS + HLS_BITRATE_MARK.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Variant {
    pub group: String,
    pub name: String,
    pub resolution: String,
    pub framerate: f64,
    pub bandwidth: i64,
    pub codecs: String,
    pub url: String,
}

fn client() -> &'static reqwest::blocking::Client {
    static C: OnceLock<reqwest::blocking::Client> = OnceLock::new();
    C.get_or_init(|| {
        let mut h = reqwest::header::HeaderMap::new();
        h.insert("Accept-Language", "pt-BR,pt;q=0.9".parse().unwrap());
        h.insert("Cookie", "CONSENT=YES+1".parse().unwrap());
        reqwest::blocking::Client::builder()
            .user_agent(UA)
            .default_headers(h)
            .timeout(Duration::from_secs(15))
            .build()
            .expect("cliente HTTP do YouTube")
    })
}

/// Tipo do erro de rede, curto (no lugar do nome da exceção do httpx no Palco).
pub fn net_kind(e: &reqwest::Error) -> &'static str {
    if e.is_timeout() {
        "tempo esgotado"
    } else if e.is_connect() {
        "falha na conexão"
    } else if e.is_decode() || e.is_body() {
        "resposta incompleta"
    } else {
        "erro de rede"
    }
}

// ---------------------------------------------------------------- utilidades de JSON

/// Verdade "à Python": null, false, 0, "", [] e {} são falsos.
pub fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().unwrap_or(0.0) != 0.0,
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(m) => !m.is_empty(),
    }
}

/// `a or b` do Python.
pub fn or<'a>(a: &'a Value, b: &'a Value) -> &'a Value {
    if truthy(a) { a } else { b }
}

/// Texto de um valor (string; número vira texto; o resto "").
pub fn vs(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    }
}

/// Número de um valor (`x or 0`).
pub fn num(v: &Value) -> f64 {
    match v {
        Value::Number(n) => n.as_f64().unwrap_or(0.0),
        Value::Bool(true) => 1.0,
        Value::String(s) => s.parse().unwrap_or(0.0),
        _ => 0.0,
    }
}

static NULL: Value = Value::Null;

/// Todos os valores de `key` em qualquer nível (as respostas do YouTube são bem aninhadas),
/// na mesma ordem do gerador `walk` do Palco.
pub fn walk<'a>(o: &'a Value, key: &str) -> Vec<&'a Value> {
    fn go<'a>(o: &'a Value, key: &str, out: &mut Vec<&'a Value>) {
        match o {
            Value::Object(m) => {
                for (k, v) in m {
                    if k == key {
                        out.push(v);
                    }
                    go(v, key, out);
                }
            }
            Value::Array(a) => {
                for v in a {
                    go(v, key, out);
                }
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    go(o, key, &mut out);
    out
}

/// Primeiro valor de `key` em qualquer nível (Null se não houver).
pub fn first<'a>(o: &'a Value, key: &str) -> &'a Value {
    walk(o, key).into_iter().next().unwrap_or(&NULL)
}

/// Texto de um campo do YouTube: string, {"simpleText"}, {"content"} ou {"runs": [{"text"}]}.
pub fn text(o: &Value) -> String {
    if !truthy(o) {
        return String::new();
    }
    if let Value::String(s) = o {
        return s.clone();
    }
    if let Some(v) = o.get("simpleText") {
        return vs(v);
    }
    if let Some(v) = o.get("content") {
        return vs(v);
    }
    o["runs"].as_array().map(|a| a.iter().map(|r| vs(&r["text"])).collect()).unwrap_or_default()
}

fn digits(s: &str) -> i64 {
    let d: String = s.chars().filter(|c| c.is_ascii_digit()).collect();
    if d.is_empty() { 0 } else { d.parse().unwrap_or(i64::MAX) }
}

/// "11 mil assistindo" / "1,2 mi" / "245 assistindo" -> número (abreviações do YouTube em pt).
pub fn count(s: &str) -> i64 {
    static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(\d+(?:[.,]\d+)?)\s*(mil|mi|bi)?\b").unwrap());
    let Some(m) = RE.captures(s) else { return 0 };
    let Some(unit) = m.get(2) else {
        return s.split_whitespace().next().map(digits).unwrap_or(0);
    };
    let g1 = &m[1];
    let n: f64 = if g1.contains(',') {
        g1.replace('.', "").replace(',', ".").parse().unwrap_or(0.0)
    } else {
        g1.parse().unwrap_or(0.0)
    };
    let mult = match unit.as_str() {
        "mil" => 1e3,
        "mi" => 1e6,
        _ => 1e9,
    };
    (n * mult) as i64
}

/// Maior miniatura (pela largura) de uma lista de thumbnails.
pub fn best_thumb(thumbs: &Value) -> String {
    let Some(a) = thumbs.as_array() else { return String::new() };
    let mut best: Option<&Value> = None;
    for t in a {
        if best.is_none_or(|b| num(&t["width"]) > num(&b["width"])) {
            best = Some(t);
        }
    }
    let url = best.map(|t| vs(&t["url"])).unwrap_or_default();
    if url.starts_with("//") { format!("https:{url}") } else { url }
}

/// Miniatura de uma live (o ?t= muda a cada 5 min para ela não ficar velha no cache).
pub fn live_thumb(video_id: &str) -> String {
    format!("https://i.ytimg.com/vi/{video_id}/mqdefault_live.jpg?t={}", (now() / 300.0) as i64)
}

/// `max(items, key=...)` do Python: o primeiro dos maiores.
fn max_first<'a, K: PartialOrd>(items: impl IntoIterator<Item = &'a Value>, key: impl Fn(&Value) -> K) -> Option<&'a Value> {
    let mut best: Option<(&Value, K)> = None;
    for f in items {
        let k = key(f);
        if best.as_ref().is_none_or(|(_, bk)| k > *bk) {
            best = Some((f, k));
        }
    }
    best.map(|(f, _)| f)
}

/// O codec está presente (não é null nem "none")?
fn has_codec(f: &Value, k: &str) -> bool {
    match &f[k] {
        Value::Null => false,
        Value::String(s) => s != "none",
        _ => true,
    }
}

/// Mapa paralelo (como o ThreadPoolExecutor.map do Palco), mantendo a ordem.
pub(crate) fn pmap<T: Sync, R: Send>(items: &[T], workers: usize, f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let n = items.len();
    if n == 0 {
        return Vec::new();
    }
    let next = AtomicUsize::new(0);
    let out: Vec<Mutex<Option<R>>> = (0..n).map(|_| Mutex::new(None)).collect();
    std::thread::scope(|s| {
        for _ in 0..workers.clamp(1, n) {
            s.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::SeqCst);
                    if i >= n {
                        break;
                    }
                    let r = f(&items[i]);
                    *out[i].lock().unwrap() = Some(r);
                }
            });
        }
    });
    out.into_iter().map(|m| m.into_inner().unwrap().expect("resultado")).collect()
}

fn yt_item() -> Item {
    Item { platform: "youtube".into(), ..Default::default() }
}

// ---------------------------------------------------------------- innertube

/// Contexto do cliente WEB do site.
pub fn context(hl: &str, gl: &str) -> Value {
    json!({"client": {"clientName": "WEB", "clientVersion": WEB_VERSION, "hl": hl, "gl": gl}})
}

/// Junta as chaves de `body` em `data` ({"context": ..., **body}).
pub(crate) fn merge(data: &mut Value, body: Value) {
    if let (Value::Object(d), Value::Object(b)) = (data, body) {
        d.extend(b);
    }
}

/// Pedido à API interna do site como visitante (sem login).
pub fn innertube(endpoint: &str, body: Value, language: &str) -> Res<Value> {
    let (hl, gl) = region(language);
    let mut data = json!({"context": context(hl, gl)});
    merge(&mut data, body);
    let r = client()
        .post(format!("{SITE}/youtubei/v1/{endpoint}?prettyPrint=false"))
        .header("X-Youtube-Client-Name", "1")
        .header("X-Youtube-Client-Version", WEB_VERSION)
        .header("Origin", SITE)
        .json(&data)
        .send()
        .map_err(|e| format!("o YouTube não respondeu ({})", net_kind(&e)))?;
    if r.status().as_u16() != 200 {
        return Err(format!("o YouTube respondeu {}", r.status().as_u16()));
    }
    r.json::<Value>().map_err(|_| "o YouTube devolveu uma resposta inválida".to_string())
}

/// videoRenderer (busca, página Ao vivo) -> item da interface.
fn video_item(v: &Value) -> Option<Item> {
    let vid = vs(&v["videoId"]);
    let owner_text = or(&v["ownerText"], &v["longBylineText"]);
    let owner = owner_text["runs"].as_array().and_then(|a| a.first()).unwrap_or(&NULL);
    let cid = vs(&owner["navigationEndpoint"]["browseEndpoint"]["browseId"]);
    if vid.is_empty() || cid.is_empty() {
        return None;
    }
    let overlays = serde_json::to_string(or(&v["thumbnailOverlays"], &json!([]))).unwrap_or_default();
    let badges = serde_json::to_string(or(&v["badges"], &json!([]))).unwrap_or_default() + &overlays;
    // (o json.dumps do Python põe espaço depois de ":"; o serde_json não)
    let live = badges.contains("BADGE_STYLE_TYPE_LIVE_NOW") || badges.contains(r#""style":"LIVE""#) || overlays.contains("LIVE");
    let avatar = best_thumb(&v["channelThumbnailSupportedRenderers"]["channelThumbnailWithLinkRenderer"]["thumbnail"]["thumbnails"]);
    Some(Item {
        login: cid.clone(),
        name: vs(&owner["text"]),
        user_id: cid,
        thumb: if live { live_thumb(&vid) } else { best_thumb(&v["thumbnail"]["thumbnails"]) },
        video_id: vid,
        title: text(&v["title"]),
        viewers: digits(&text(&v["viewCountText"])),
        avatar,
        live,
        ..yt_item()
    })
}

fn lives(data: &Value) -> Vec<Item> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for v in walk(data, "videoRenderer") {
        if let Some(it) = video_item(v)
            && it.live
            && seen.insert(it.video_id.clone())
        {
            out.push(it);
        }
    }
    out
}

// ---------------------------------------------------------------- navegação

/// Em alta (página "Ao vivo" do YouTube) ou as lives de uma "categoria" (busca).
pub fn top_streams(query: &str, language: &str) -> Res<Vec<Item>> {
    let data = if !query.is_empty() {
        innertube("search", json!({"query": query, "params": FILTER_LIVE}), language)?
    } else {
        innertube("browse", json!({"browseId": LIVE_DESTINATION}), language)?
    };
    let mut l = lives(&data);
    l.sort_by_key(|x| std::cmp::Reverse(x.viewers));
    Ok(l)
}

/// As categorias fixas, com a miniatura da live mais assistida de cada uma como capa.
pub fn categories(language: &str) -> Vec<Item> {
    pmap(&CATEGORIES, 8, |(name, q)| {
        let mut art = String::new();
        match top_streams(q, language) {
            Ok(l) => {
                if let Some(x) = l.first() {
                    art = format!("https://i.ytimg.com/vi/{}/hqdefault_live.jpg", x.video_id);
                }
            }
            Err(e) => log::info!("categoria {name}: {e}"),
        }
        Item { id: format!("q:{q}"), name: name.to_string(), art, ..yt_item() }
    })
}

/// Resultado da busca: canais, lives e vídeos.
#[derive(Clone, Debug, Default)]
pub struct SearchResult {
    pub channels: Vec<Item>,
    pub lives: Vec<Item>,
    pub videos: Vec<Item>,
}

/// Busca: canais (kind "channel"), lives (kind "channel") e vídeos (kind "video").
pub fn search(query: &str, language: &str) -> Res<SearchResult> {
    let chans = || -> Res<Vec<Item>> {
        let data = innertube("search", json!({"query": query, "params": FILTER_CHANNELS}), language)?;
        let mut out = Vec::new();
        for c in walk(&data, "channelRenderer") {
            let cid = vs(&c["channelId"]);
            if cid.is_empty() {
                continue;
            }
            let sub = text(&c["subscriberCountText"]);
            out.push(Item {
                kind: "channel".into(),
                login: cid.clone(),
                user_id: cid,
                name: text(&c["title"]),
                title: if sub.is_empty() { text(&c["videoCountText"]) } else { sub },
                avatar: best_thumb(&c["thumbnail"]["thumbnails"]),
                live: false,
                ..yt_item()
            });
        }
        Ok(out)
    };
    let vids = || -> Vec<Item> {
        let data = match innertube("search", json!({"query": query}), language) {
            Ok(d) => d,
            Err(e) => {
                log::info!("busca de vídeos: {e}");
                return Vec::new();
            }
        };
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        for v in walk(&data, "videoRenderer") {
            let Some(it) = video_item(v) else { continue };
            if it.live || !seen.insert(it.video_id.clone()) {
                continue;
            }
            let meta: Vec<String> =
                [text(&v["viewCountText"]), text(&v["publishedTimeText"])].into_iter().filter(|x| !x.is_empty()).collect();
            out.push(Item {
                kind: "video".into(),
                vod: true,
                short: false,
                upcoming: false,
                viewers: 0,
                duration: text(&v["lengthText"]),
                meta: meta.join(" • "),
                ..it
            });
        }
        out.truncate(24);
        out
    };
    let (channels, videos, lives) = std::thread::scope(|s| {
        let fc = s.spawn(chans);
        let fv = s.spawn(vids);
        let lives = top_streams(query, language)
            .map(|l| l.into_iter().map(|x| Item { kind: "channel".into(), ..x }).collect::<Vec<_>>());
        (fc.join().unwrap_or_else(|_| Err("erro interno".into())), fv.join().unwrap_or_default(), lives)
    });
    let lives = lives?;
    let mut channels = channels?;
    for c in channels.iter_mut() {
        // canal que está ao vivo: usa os dados da live
        if let Some(x) = lives.iter().find(|x| x.login == c.login) {
            *c = x.clone();
        }
    }
    let chan_ids: HashSet<String> = channels.iter().map(|c| c.login.clone()).collect();
    let lives = lives.into_iter().filter(|x| !chan_ids.contains(&x.login)).collect();
    Ok(SearchResult { channels, lives, videos })
}

// ---------------------------------------------------------------- ao vivo dos inscritos

/// o feed de cada canal é relido no máx. a cada 10 min
const RSS_TTL: f64 = 600.0;
type RssEntry = (f64, Vec<(String, f64)>);
static RSS_CACHE: LazyLock<Mutex<HashMap<String, RssEntry>>> = LazyLock::new(Default::default);

/// "2026-12-10T12:00:00" (UTC) -> epoch.
fn iso_to_epoch(s: &str) -> Option<f64> {
    let b = s.get(..19)?;
    let n = |r: std::ops::Range<usize>| b.get(r).and_then(|x| x.parse::<i64>().ok());
    let (y, mo, d, h, mi, se) = (n(0..4)?, n(5..7)?, n(8..10)?, n(11..13)?, n(14..16)?, n(17..19)?);
    // dias desde 1970-01-01 (algoritmo de Howard Hinnant)
    let y2 = if mo <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let doy = (153 * (if mo > 2 { mo - 3 } else { mo + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    Some((days * 86400 + h * 3600 + mi * 60 + se) as f64)
}

/// Vídeos mais recentes do canal (id, publicado em epoch), pelo feed RSS público (~3 KB).
pub fn rss(channel_id: &str) -> Vec<(String, f64)> {
    let t = now();
    let hit = RSS_CACHE.lock().unwrap().get(channel_id).cloned();
    if let Some((at, v)) = &hit
        && t - at < RSS_TTL
    {
        return v.clone();
    }
    let got = (|| -> Res<Vec<(String, f64)>> {
        let r = client()
            .get(format!("{SITE}/feeds/videos.xml"))
            .query(&[("channel_id", channel_id)])
            .send()
            .map_err(|e| net_kind(&e).to_string())?;
        if r.status().as_u16() != 200 {
            return Err(format!("RSS {}", r.status().as_u16()));
        }
        let body = r.text().map_err(|e| net_kind(&e).to_string())?;
        static ENTRY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)<entry>(.*?)</entry>").unwrap());
        static VID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<yt:videoId>([^<]*)</yt:videoId>").unwrap());
        static PUB: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<published>([^<]*)</published>").unwrap());
        if !body.contains("<feed") {
            return Err("XML inválido".into());
        }
        let mut out = Vec::new();
        for e in ENTRY.captures_iter(&body) {
            let vid = VID.captures(&e[1]).map(|c| c[1].trim().to_string()).unwrap_or_default();
            let ts = PUB.captures(&e[1]).and_then(|c| iso_to_epoch(c[1].trim())).unwrap_or(0.0);
            if !vid.is_empty() {
                out.push((vid, ts));
            }
        }
        Ok(out)
    })();
    let out = match got {
        Ok(v) => v,
        Err(e) => {
            log::info!("RSS de {channel_id}: {e}");
            hit.map(|h| h.1).unwrap_or_default()
        }
    };
    RSS_CACHE.lock().unwrap().insert(channel_id.to_string(), (t, out.clone()));
    out
}

/// vídeos comuns e lives encerradas: nunca mais ficam ao vivo
static FINAL: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Default::default);
/// canal -> live longa (24h) achada na aba "Ao vivo"; conferida sempre
static PINNED: LazyLock<Mutex<HashMap<String, String>>> = LazyLock::new(Default::default);
/// canal -> quando a aba "Ao vivo" foi lida pela última vez
static SCANNED: LazyLock<Mutex<HashMap<String, f64>>> = LazyLock::new(Default::default);
/// abas "Ao vivo" lidas por atualização (~40 KB cada), em rodízio
pub const SCAN_PER_PASS: usize = 12;
pub const STREAMS_TAB: &str = "EgdzdHJlYW1z8gYECgJ6AA==";

fn is_final(vid: &str) -> bool {
    FINAL.lock().unwrap().contains(vid)
}

// sessão do navegador (auth::YouTubeWeb), dada pelo app: via de reserva quando o YouTube
// barra o acesso anônimo ("Sign in to confirm you're not a bot")
static SESSION: RwLock<Option<Arc<YouTubeWeb>>> = RwLock::new(None);

/// Dá a sessão do navegador (via de reserva contra o anti-robô do YouTube).
pub fn set_session(web: Arc<YouTubeWeb>) {
    *SESSION.write().unwrap() = Some(web);
}

fn session() -> Option<Arc<YouTubeWeb>> {
    SESSION.read().unwrap().clone()
}

/// Lives no ar agora pela aba "Ao vivo" do canal: pega as lives longas (24h, rádios,
/// câmeras) que começaram há tanto tempo que já saíram do RSS.
pub fn streams_tab_live(channel_id: &str) -> Res<Vec<String>> {
    SCANNED.lock().unwrap().insert(channel_id.to_string(), now());
    let d = innertube("browse", json!({"browseId": channel_id, "params": STREAMS_TAB}), "")?;
    let tab = walk(&d, "tabRenderer").into_iter().find(|t| truthy(&t["selected"])).unwrap_or(&d);
    let mut out = Vec::new();
    for lv in walk(tab, "lockupViewModel") {
        let img = serde_json::to_string(or(&lv["contentImage"], &json!({}))).unwrap_or_default();
        if img.contains("BADGE_STYLE_LIVE") && truthy(&lv["contentId"]) {
            out.push(vs(&lv["contentId"]));
        }
    }
    for v in walk(tab, "videoRenderer") {
        if let Some(it) = video_item(v)
            && it.live
        {
            out.push(it.video_id);
        }
    }
    Ok(out)
}

/// Vídeo para onde o link youtube.com/channel/<id>/live leva ("" = nenhum).
pub fn channel_live_video(channel_id: &str) -> Res<String> {
    let d = innertube("navigation/resolve_url", json!({"url": format!("{SITE}/channel/{channel_id}/live")}), "")?;
    Ok(vs(&d["endpoint"]["watchEndpoint"]["videoId"]))
}

/// Estado de um vídeo (resultado de `video_status`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct VideoStatus {
    pub video_id: String,
    pub live: bool,
    pub title: String,
    pub channel_id: String,
    pub name: String,
    pub viewers: i64,
    pub concurrent: i64,
    pub started: String,
}

struct RawStatus {
    st: VideoStatus,
    is_final: bool,
}

#[allow(clippy::too_many_arguments)]
fn status(video_id: &str, live: bool, title: String, cid: String, name: String, viewers: i64, started: String, is_final: bool) -> RawStatus {
    RawStatus {
        st: VideoStatus {
            video_id: video_id.to_string(),
            live,
            title,
            channel_id: cid,
            name,
            viewers,
            concurrent: viewers,
            started,
        },
        is_final,
    }
}

/// Estado de um vídeo: ao vivo?, título, espectadores, canal.
///
/// O YouTube muda e barra as consultas de tempos em tempos (ex.: o "player" anônimo passou a
/// responder "Faça login para confirmar que você não é um bot"). Por isso há várias vias,
/// tentadas em ordem até uma responder: "player" anônimo (~6 KB) -> "updated_metadata"
/// (~5 KB) -> "player" com a sessão do navegador. Só dá erro se nenhuma souber.
/// need_channel: o canal (ID e nome) é obrigatório; se faltar, vem de "next" (~400 KB).
pub fn video_status(video_id: &str, need_channel: bool) -> Res<VideoStatus> {
    let mut errors: Vec<String> = Vec::new();
    type Via = fn(&str) -> Res<Option<RawStatus>>;
    let vias: [(&str, Via); 3] =
        [("player", status_player), ("metadata", status_metadata), ("player logado", status_player_session)];
    for (name, f) in vias {
        let raw = match f(video_id) {
            Err(e) => {
                errors.push(format!("{name}: {e}"));
                continue;
            }
            Ok(None) => {
                errors.push(format!("{name}: sem dados"));
                continue;
            }
            Ok(Some(r)) => r,
        };
        if !errors.is_empty() {
            // "player" anônimo sem dados é o normal hoje e se repete por canal a cada 2 min
            let level = if errors == ["player: sem dados"] { log::Level::Debug } else { log::Level::Info };
            log::log!(level, "estado de {video_id} veio de {name} ({})", errors.join("; "));
        }
        let mut st = raw.st;
        if !st.live && raw.is_final {
            FINAL.lock().unwrap().insert(video_id.to_string());
        }
        if need_channel
            && st.channel_id.is_empty()
            && let Some((cid, name)) = channel_from_next(video_id)
        {
            st.channel_id = cid;
            st.name = name;
        }
        return Ok(st);
    }
    Err(format!("não deu para saber o estado do vídeo ({})", errors.join("; ")))
}

fn from_player(video_id: &str, d: &Value) -> Option<RawStatus> {
    let vd = &d["videoDetails"];
    if !truthy(vd) {
        return None;
    }
    let mf = &d["microformat"]["playerMicroformatRenderer"];
    let upcoming = truthy(&vd["isUpcoming"]);
    let live = truthy(&vd["isLive"]) && !upcoming;
    let mut viewers = 0;
    if live {
        // o viewCount do player é o total de visualizações; quem está assistindo vem daqui
        match live_viewers(video_id) {
            Ok(n) => viewers = n,
            Err(e) => log::info!("espectadores de {video_id}: {e}"),
        }
    }
    Some(status(
        video_id,
        live,
        vs(&vd["title"]),
        vs(&vd["channelId"]),
        vs(&vd["author"]),
        viewers,
        vs(&mf["liveBroadcastDetails"]["startTimestamp"]),
        !live && !upcoming,
    ))
}

fn status_player(video_id: &str) -> Res<Option<RawStatus>> {
    Ok(from_player(video_id, &innertube("player", json!({"videoId": video_id}), "")?))
}

fn status_player_session(video_id: &str) -> Res<Option<RawStatus>> {
    let Some(web) = session().filter(|w| w.active()) else { return Ok(None) };
    Ok(from_player(video_id, &web.call("player", json!({"videoId": video_id}))?))
}

fn status_metadata(video_id: &str) -> Res<Option<RawStatus>> {
    let d = innertube("updated_metadata", json!({"videoId": video_id}), "")?;
    let vc = first(&d, "videoViewCountRenderer");
    let title = walk(&d, "updateTitleAction").first().map(|a| text(&a["title"])).unwrap_or_default();
    if !truthy(vc) && title.is_empty() {
        return Ok(None);
    }
    let date = walk(&d, "updateDateTextAction").first().map(|a| text(&a["dateText"])).unwrap_or_default();
    let live = truthy(&vc["isLive"]);
    let viewers = if live {
        let n = digits(&vs(&vc["originalViewCount"]));
        if n != 0 { n } else { digits(&text(&vc["viewCount"])) }
    } else {
        0
    };
    static WAIT: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)aguardando|waiting|programad|estreia|scheduled|premiere").unwrap());
    let waiting = WAIT.is_match(&format!("{} {date}", text(&vc["viewCount"])));
    let fin = !title.is_empty() && !live && !waiting;
    Ok(Some(status(video_id, live, title, String::new(), String::new(), viewers, String::new(), fin)))
}

fn channel_from_next(video_id: &str) -> Option<(String, String)> {
    let n = match innertube("next", json!({"videoId": video_id}), "") {
        Ok(n) => n,
        Err(e) => {
            log::info!("canal de {video_id}: {e}");
            return None;
        }
    };
    let o = first(&n, "videoOwnerRenderer");
    let cid = vs(&o["navigationEndpoint"]["browseEndpoint"]["browseId"]);
    if cid.is_empty() { None } else { Some((cid, text(&o["title"]))) }
}

/// Quantas pessoas assistem agora (o número "X assistindo agora" do site, ~5 KB).
pub fn live_viewers(video_id: &str) -> Res<i64> {
    let d = innertube("updated_metadata", json!({"videoId": video_id}), "")?;
    for vc in walk(&d, "videoViewCountRenderer") {
        let mut n = digits(&vs(&vc["originalViewCount"]));
        if n == 0 {
            n = digits(&text(&vc["viewCount"]));
        }
        if n != 0 {
            return Ok(n);
        }
    }
    Ok(0)
}

/// Inscrições [{login: channelId, name, avatar}] -> (ao vivo, offline). Sem cota.
///
/// Para cada canal: os vídeos recentes pelo RSS (cache de 10 min); os candidatos (os 2 mais
/// novos e os publicados nas últimas 36 h, no máx. 4) têm o estado conferido pela API interna.
/// Vídeo comum ou live encerrada fica em cache e não é conferido de novo.
///
/// live_hint: canais que o próprio YouTube diz estarem ao vivo (menu lateral, com a sessão do
/// navegador). Aí só eles são conferidos: bem mais rápido e sem varrer os outros.
pub fn subscriptions_live(channels: &[Item], live_hint: Option<&HashSet<String>>) -> (Vec<Item>, Vec<Item>) {
    let t = now();
    if let Some(hint) = live_hint {
        return live_from_hint(channels, hint);
    }
    let cands = |ch: &Item| -> Vec<String> {
        let vids = rss(&ch.login);
        let mut out: Vec<String> = vids
            .iter()
            .enumerate()
            .filter(|(i, (v, ts))| (*i < 2 || t - ts < 36.0 * 3600.0) && !is_final(v))
            .map(|(_, (v, _))| v.clone())
            .take(4)
            .collect();
        if let Some(pin) = PINNED.lock().unwrap().get(&ch.login)
            && !out.contains(pin)
        {
            out.push(pin.clone());
        }
        out
    };
    let per_channel = pmap(channels, 16, cands);
    let todo: Vec<(Item, String)> = channels
        .iter()
        .zip(per_channel)
        .flat_map(|(ch, vs)| vs.into_iter().map(move |v| (ch.clone(), v)))
        .collect();
    let check = |pair: &(Item, String)| -> Option<VideoStatus> {
        match video_status(&pair.1, false) {
            Ok(st) => Some(st),
            Err(e) => {
                log::info!("estado de {}: {e}", pair.1);
                None
            }
        }
    };
    let mut results: Vec<((Item, String), Option<VideoStatus>)> =
        todo.iter().cloned().zip(pmap(&todo, 16, check)).collect();
    let found: HashSet<String> =
        results.iter().filter(|(_, st)| st.as_ref().is_some_and(|s| s.live)).map(|((ch, _), _)| ch.login.clone()).collect();
    {
        // a live longa acabou
        let fin = FINAL.lock().unwrap();
        PINNED.lock().unwrap().retain(|_, pin| !fin.contains(pin));
    }
    // rodízio pela aba "Ao vivo" dos canais que o RSS não mostrou ao vivo
    let mut rest: Vec<&Item> = channels.iter().filter(|c| !found.contains(&c.login)).collect();
    {
        let sc = SCANNED.lock().unwrap();
        rest.sort_by(|a, b| {
            let x = sc.get(&a.login).copied().unwrap_or(0.0);
            let y = sc.get(&b.login).copied().unwrap_or(0.0);
            x.partial_cmp(&y).unwrap_or(std::cmp::Ordering::Equal)
        });
    }
    let to_scan: Vec<&Item> = rest.iter().take(SCAN_PER_PASS).copied().collect();
    let scanned = pmap(&to_scan, 16, |ch| match streams_tab_live(&ch.login) {
        Ok(v) => v,
        Err(e) => {
            log::info!("aba Ao vivo de {}: {e}", ch.login);
            Vec::new()
        }
    });
    let mut extra: Vec<(Item, String)> = Vec::new();
    for (ch, vids) in to_scan.iter().zip(scanned) {
        if let Some(v) = vids.first() {
            PINNED.lock().unwrap().insert(ch.login.clone(), v.clone());
            extra.push(((*ch).clone(), v.clone()));
        }
    }
    results.extend(extra.iter().cloned().zip(pmap(&extra, 16, check)));
    log::info!(
        "inscrições: {} canais, {} vídeos conferidos, {} abas lidas",
        channels.len(),
        todo.len() + extra.len(),
        rest.len().min(SCAN_PER_PASS)
    );
    let mut live: Vec<Item> = Vec::new();
    let mut live_ids: HashSet<String> = HashSet::new();
    for ((ch, vid), st) in &results {
        if let Some(st) = st
            && st.live
            && live_ids.insert(ch.login.clone())
        {
            live.push(live_item(ch, vid, st));
        }
    }
    live.sort_by_key(|x| std::cmp::Reverse(x.viewers));
    (live, offline(channels, &live_ids))
}

/// Item de live de um canal (canal + vídeo + estado).
pub fn live_item(ch: &Item, vid: &str, st: &VideoStatus) -> Item {
    Item {
        login: ch.login.clone(),
        user_id: ch.login.clone(),
        name: if ch.name.is_empty() { st.name.clone() } else { ch.name.clone() },
        avatar: ch.avatar.clone(),
        video_id: vid.to_string(),
        title: st.title.clone(),
        viewers: if st.concurrent != 0 { st.concurrent } else { st.viewers },
        thumb: live_thumb(vid),
        live: true,
        ..yt_item()
    }
}

fn offline(channels: &[Item], live_ids: &HashSet<String>) -> Vec<Item> {
    let mut out: Vec<Item> = channels
        .iter()
        .filter(|c| !live_ids.contains(&c.login))
        .map(|c| Item {
            login: c.login.clone(),
            user_id: c.login.clone(),
            name: if c.name.is_empty() { c.login.clone() } else { c.name.clone() },
            avatar: c.avatar.clone(),
            live: false,
            ..yt_item()
        })
        .collect();
    out.sort_by_key(|x| x.name.to_lowercase());
    out
}

fn live_from_hint(channels: &[Item], hint: &HashSet<String>) -> (Vec<Item>, Vec<Item>) {
    let by_id: HashMap<&str, &Item> = channels.iter().map(|c| (c.login.as_str(), c)).collect();
    let todo: Vec<Item> = hint
        .iter()
        .map(|cid| by_id.get(cid.as_str()).map(|c| (*c).clone()).unwrap_or_else(|| Item { login: cid.clone(), ..Default::default() }))
        .collect();
    let one = |ch: &Item| -> Option<Item> {
        // o próprio YouTube disse que o canal está ao vivo: só some da lista se a conferência
        // disser com certeza que não está; se ela falhar (o YouTube mudou algo), aparece assim
        // mesmo, com o que se sabe (tocar usa /channel/<id>/live, que acha a live sozinho)
        let cid = &ch.login;
        let pin = PINNED.lock().unwrap().get(cid).cloned();
        let mut vids: Vec<String> = match pin {
            Some(p) if !is_final(&p) => vec![p],
            _ => Vec::new(),
        };
        if vids.is_empty() {
            match streams_tab_live(cid) {
                Ok(v) => vids = v,
                Err(e) => log::info!("aba Ao vivo de {cid}: {e}"),
            }
        }
        if vids.is_empty() {
            // nem toda live aparece na aba "Ao vivo": o link /live do canal leva a ela
            match channel_live_video(cid) {
                Ok(v) if !v.is_empty() => vids = vec![v],
                Ok(_) => {}
                Err(e) => log::info!("link /live de {cid}: {e}"),
            }
        }
        let mut known_off = !vids.is_empty();
        for vid in vids.iter().take(2) {
            match video_status(vid, false) {
                Err(e) => {
                    log::info!("live de {cid}: {e}");
                    known_off = false;
                }
                Ok(st) if st.live => {
                    PINNED.lock().unwrap().insert(cid.clone(), vid.clone());
                    return Some(live_item(ch, vid, &st));
                }
                Ok(_) => {}
            }
        }
        if known_off {
            return None;
        }
        let vid = vids.first().cloned().unwrap_or_default();
        Some(Item {
            login: cid.clone(),
            user_id: cid.clone(),
            name: if ch.name.is_empty() { cid.clone() } else { ch.name.clone() },
            avatar: ch.avatar.clone(),
            thumb: if vid.is_empty() { String::new() } else { live_thumb(&vid) },
            video_id: vid,
            viewers: 0,
            live: true,
            ..yt_item()
        })
    };
    let mut live: Vec<Item> = pmap(&todo, 8, one).into_iter().flatten().collect();
    log::info!("inscrições: {} canais, {} ao vivo pelo menu do YouTube", channels.len(), live.len());
    live.sort_by_key(|x| std::cmp::Reverse(x.viewers));
    let ids: HashSet<String> = live.iter().map(|x| x.login.clone()).collect();
    let off = offline(channels, &ids);
    (live, off)
}

/// Nome e avatar de um canal (para favoritos/inscrições sem esses dados).
pub fn channel_basic(channel_id: &str) -> Res<Item> {
    let d = innertube("browse", json!({"browseId": channel_id}), "")?;
    let md = &d["metadata"]["channelMetadataRenderer"];
    Ok(Item {
        login: channel_id.to_string(),
        name: vs(&md["title"]),
        avatar: best_thumb(&md["avatar"]["thumbnails"]),
        ..yt_item()
    })
}

// ---------------------------------------------------------------- página do canal

/// Abas do canal: params do browse (iguais aos links /videos, /shorts e /streams do site).
pub const CHANNEL_TABS: [(&str, &str); 3] =
    [("videos", "EgZ2aWRlb3PyBgQKAjoA"), ("shorts", "EgZzaG9ydHPyBgUKA5oBAA=="), ("streams", STREAMS_TAB)];

/// Params do browse de uma aba do canal (None se a aba não existe).
pub fn channel_tab(tab: &str) -> Option<&'static str> {
    CHANNEL_TABS.iter().find(|(k, _)| *k == tab).map(|(_, v)| *v)
}

/// "1:02:03" / "49:40" -> segundos.
fn dur_secs(s: &str) -> i64 {
    static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\d+(:\d{1,2}){1,2}$").unwrap());
    if !RE.is_match(s) {
        return 0;
    }
    s.split(':').fold(0, |n, p| n * 60 + p.parse::<i64>().unwrap_or(0))
}

fn vod_base(ch: &Item) -> Item {
    Item {
        kind: "video".into(),
        login: ch.login.clone(),
        user_id: ch.login.clone(),
        name: ch.name.clone(),
        avatar: ch.avatar.clone(),
        viewers: 0,
        ..yt_item()
    }
}

fn metadata_parts(rows_container: &Value) -> Vec<String> {
    let mut parts = Vec::new();
    for rows in walk(rows_container, "metadataRows") {
        for r in rows.as_array().into_iter().flatten() {
            for p in r["metadataParts"].as_array().into_iter().flatten() {
                parts.push(text(&p["text"]));
            }
        }
    }
    parts
}

/// lockupViewModel (abas Vídeos / Ao vivo do canal) -> item da interface.
fn lockup_item(lv: &Value, ch: &Item) -> Option<Item> {
    let vid = vs(&lv["contentId"]);
    let ct = &lv["contentType"];
    if vid.is_empty() || !(ct.is_null() || ct.as_str() == Some("LOCKUP_CONTENT_TYPE_VIDEO")) {
        return None;
    }
    let img = &lv["contentImage"];
    let raw = serde_json::to_string(or(img, &json!({}))).unwrap_or_default();
    let live = raw.contains("BADGE_STYLE_LIVE") || raw.contains("\"LIVE\"");
    let mut upcoming = raw.contains("UPCOMING");
    let (mut duration, mut badge) = (String::new(), String::new());
    for b in walk(img, "thumbnailBadgeViewModel") {
        let t = vs(&b["text"]);
        let style = match &b["badgeStyle"] {
            Value::String(s) => s.clone(),
            v => v.to_string(),
        };
        if dur_secs(&t) != 0 {
            duration = t;
        } else if !t.is_empty() && !style.contains("LIVE") {
            badge = t; // "Em breve", "Estreia"…
        }
    }
    upcoming = upcoming || (!live && duration.is_empty() && !badge.is_empty());
    if upcoming {
        duration = if badge.is_empty() { "Em breve".into() } else { badge };
    }
    let md = &lv["metadata"]["lockupMetadataViewModel"];
    let parts: Vec<String> = metadata_parts(md).into_iter().filter(|p| !p.is_empty()).collect();
    let thumbs = first(img, "sources");
    Some(Item {
        title: text(&md["title"]),
        thumb: if live { live_thumb(&vid) } else { best_thumb(thumbs) },
        video_id: vid,
        duration,
        meta: parts.join(" • "),
        live,
        upcoming,
        vod: !live && !upcoming,
        short: false,
        ..vod_base(ch)
    })
}

/// shortsLockupViewModel (aba Shorts) -> item da interface.
fn short_item(sv: &Value, ch: &Item) -> Option<Item> {
    let ep = first(&sv["onTap"], "reelWatchEndpoint");
    let mut vid = vs(&ep["videoId"]);
    if vid.is_empty() {
        vid = vs(&sv["entityId"]).replace("shorts-shelf-item-", "");
    }
    if vid.is_empty() {
        return None;
    }
    let om = &sv["overlayMetadata"];
    let views: Vec<String> =
        om["secondRow"]["metadataParts"].as_array().into_iter().flatten().map(|p| text(&p["text"])).collect();
    let thumbs = first(&sv["thumbnailViewModel"], "sources");
    Some(Item {
        video_id: vid,
        title: text(&om["primaryText"]),
        thumb: best_thumb(thumbs),
        duration: String::new(),
        meta: views.join(" "),
        live: false,
        upcoming: false,
        vod: true,
        short: true,
        ..vod_base(ch)
    })
}

/// Cabeçalho do canal: login, name, avatar e, em `extra`, handle, banner, description, stats.
fn channel_header(d: &Value, channel_id: &str) -> Item {
    let md = &d["metadata"]["channelMetadataRenderer"];
    let hdr = first(&d["header"], "pageHeaderViewModel");
    let rows = metadata_parts(&hdr["metadata"]);
    let handle = rows.iter().find(|x| x.starts_with('@')).cloned().unwrap_or_default();
    let banner = best_thumb(first(&hdr["banner"], "sources"));
    let ext = vs(&md["externalId"]);
    let mut it = Item {
        login: if ext.is_empty() { channel_id.to_string() } else { ext },
        name: vs(&md["title"]),
        avatar: best_thumb(&md["avatar"]["thumbnails"]),
        ..yt_item()
    };
    it.set_extra("handle", handle);
    it.set_extra("banner", banner);
    it.set_extra("description", vs(&md["description"]));
    let stats: Vec<&str> = rows.iter().filter(|x| !x.is_empty() && !x.starts_with('@')).map(|s| s.as_str()).collect();
    it.set_extra("stats", stats.join(" • "));
    it
}

fn continuation_token(container: &Value) -> String {
    let mut tok = String::new();
    for c in walk(container, "continuationItemRenderer") {
        let t = vs(first(c, "token"));
        if !t.is_empty() {
            tok = t;
        }
    }
    tok
}

fn tab_items(container: &Value, ch: &Item) -> (Vec<Item>, String) {
    let mut items = Vec::new();
    for lv in walk(container, "lockupViewModel") {
        if let Some(it) = lockup_item(lv, ch) {
            items.push(it);
        }
    }
    for sv in walk(container, "shortsLockupViewModel") {
        if let Some(it) = short_item(sv, ch) {
            items.push(it);
        }
    }
    for v in walk(container, "videoRenderer") {
        // formato antigo, se o YouTube voltar a usar
        if let Some(it) = video_item(v) {
            let meta: Vec<String> =
                [text(&v["viewCountText"]), text(&v["publishedTimeText"])].into_iter().filter(|x| !x.is_empty()).collect();
            items.push(Item {
                kind: "video".into(),
                vod: !it.live,
                short: false,
                duration: text(&v["lengthText"]),
                upcoming: false,
                meta: meta.join(" • "),
                ..it
            });
        }
    }
    (items, continuation_token(container))
}

// ---------------------------------------------------------------- Início e Histórico (conta)

/// Feeds da conta: "home" (Início), "history" (Histórico) e "later" (Assistir mais tarde).
pub const FEEDS: [(&str, &str); 3] = [("home", "FEwhat_to_watch"), ("history", "FEhistory"), ("later", "VLWL")];

/// playlistVideoRenderer (formato antigo das playlists, como a "Assistir mais tarde").
fn playlist_item(v: &Value) -> Option<Item> {
    let vid = vs(&v["videoId"]);
    if vid.is_empty() {
        return None;
    }
    let owner = v["shortBylineText"]["runs"].as_array().and_then(|a| a.first()).unwrap_or(&NULL);
    let cid = vs(&owner["navigationEndpoint"]["browseEndpoint"]["browseId"]);
    if cid.is_empty() {
        return None;
    }
    let ch = Item { login: cid, name: vs(&owner["text"]), ..Default::default() };
    Some(Item {
        title: text(&v["title"]),
        thumb: best_thumb(&v["thumbnail"]["thumbnails"]),
        video_id: vid,
        duration: text(&v["lengthText"]),
        meta: text(&v["videoInfo"]),
        live: false,
        vod: true,
        ..vod_base(&ch)
    })
}

/// lockupViewModel do Início/Histórico: o canal vem nos metadados de cada vídeo.
fn feed_item(lv: &Value) -> Option<Item> {
    let md = &lv["metadata"]["lockupMetadataViewModel"];
    let cid = walk(md, "browseEndpoint")
        .into_iter()
        .map(|b| vs(&b["browseId"]))
        .find(|b| b.starts_with("UC"))
        .unwrap_or_default();
    let parts: Vec<String> = metadata_parts(&md["metadata"]).into_iter().filter(|p| !p.is_empty()).collect();
    let name = parts.first().cloned().unwrap_or_default();
    let avatar = best_thumb(first(&md["image"], "sources"));
    let ch = Item { login: cid.clone(), name, avatar, ..Default::default() };
    let mut it = lockup_item(lv, &ch)?;
    if cid.is_empty() {
        return None;
    }
    let rest = &parts[1.min(parts.len())..];
    it.meta = rest.join(" • ");
    if it.live {
        it.viewers = rest.iter().map(|p| count(p)).find(|n| *n != 0).unwrap_or(0);
    }
    Some(it)
}

/// Uma página do Início/Histórico.
#[derive(Clone, Debug, Default)]
pub struct Feed {
    pub items: Vec<Item>,
    pub shorts: Vec<Item>,
    pub continuation: String,
}

/// Início ou Histórico da conta escolhida (precisa da sessão do navegador). Os shorts vêm à
/// parte (a interface mostra numa fileira) e sem o canal: o id do vídeo faz as vezes de "login".
pub fn feed(web: &YouTubeWeb, which: &str, continuation: &str) -> Res<Feed> {
    feed1(web, which, continuation, true)
}

fn feed1(web: &YouTubeWeb, which: &str, continuation: &str, retry: bool) -> Res<Feed> {
    let body = if !continuation.is_empty() {
        json!({"continuation": continuation})
    } else {
        let id = FEEDS.iter().find(|(k, _)| *k == which).map(|(_, v)| *v).ok_or_else(|| format!("feed desconhecido: {which}"))?;
        json!({"browseId": id})
    };
    let d = web.call("browse", body)?;
    let container = if !continuation.is_empty() { or(&d["onResponseReceivedActions"], &d) } else { or(&d["contents"], &d) };
    let mut items = Vec::new();
    let mut seen = HashSet::new();
    for lv in walk(container, "lockupViewModel") {
        if let Some(it) = feed_item(lv)
            && seen.insert(it.video_id.clone())
        {
            items.push(it);
        }
    }
    for v in walk(container, "playlistVideoRenderer") {
        if let Some(it) = playlist_item(v)
            && seen.insert(it.video_id.clone())
        {
            items.push(it);
        }
    }
    let mut shorts = Vec::new();
    for sv in walk(container, "shortsLockupViewModel") {
        if let Some(it) = short_item(sv, &Item::default())
            && seen.insert(it.video_id.clone())
        {
            shorts.push(Item { login: it.video_id.clone(), user_id: it.video_id.clone(), ..it });
        }
    }
    let tok = continuation_token(container);
    if items.is_empty() && shorts.is_empty() && continuation.is_empty() && retry && web.refresh_from_browser() {
        // cookies velhos às vezes ainda respondem 200, mas como visitante (Início vazio)
        return feed1(web, which, continuation, false);
    }
    Ok(Feed { items, shorts, continuation: tok })
}

/// @handle, link do canal ou id "UC…" -> id do canal ("" se não achar).
pub fn resolve_channel(r: &str) -> Res<String> {
    static ID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^UC[\w-]{22}$").unwrap());
    static LINK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"youtube\.com/channel/(UC[\w-]{22})").unwrap());
    static ANY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(youtube\.com|youtu\.be)/").unwrap());
    let r = r.trim();
    if ID.is_match(r) {
        return Ok(r.to_string());
    }
    if let Some(m) = LINK.captures(r) {
        return Ok(m[1].to_string());
    }
    let url = if r.starts_with('@') {
        format!("{SITE}/{r}")
    } else if ANY.is_match(r) {
        if r.starts_with("http") { r.to_string() } else { format!("https://{r}") }
    } else {
        return Ok(String::new());
    };
    let d = innertube("navigation/resolve_url", json!({"url": url}), "")?;
    Ok(walk(&d, "browseEndpoint").into_iter().map(|b| vs(&b["browseId"])).find(|b| b.starts_with("UC")).unwrap_or_default())
}

/// Link de vídeo/short/live (watch?v=, youtu.be/, /shorts/, /live/) -> id do vídeo.
pub fn video_id_from(r: &str) -> String {
    static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?:v=|youtu\.be/|/shorts/|/live/|/embed/)([\w-]{11})").unwrap());
    RE.captures(r).map(|m| m[1].to_string()).unwrap_or_default()
}

/// Uma aba da página do canal.
#[derive(Clone, Debug, Default)]
pub struct ChannelPage {
    /// cabeçalho (None na continuação)
    pub channel: Option<Item>,
    /// abas que o canal tem ("videos", "shorts", "streams")
    pub tabs: Vec<String>,
    pub items: Vec<Item>,
    /// token para "Carregar mais"
    pub continuation: String,
}

/// Uma aba do canal (com continuation, só items/continuation).
pub fn channel_page(channel_id: &str, tab: &str, continuation: &str) -> Res<ChannelPage> {
    if !continuation.is_empty() {
        let d = innertube("browse", json!({"continuation": continuation}), "")?;
        let ch = Item { login: channel_id.to_string(), ..Default::default() };
        let (items, tok) = tab_items(or(&d["onResponseReceivedActions"], &d), &ch);
        return Ok(ChannelPage { items, continuation: tok, ..Default::default() });
    }
    let params = channel_tab(tab).unwrap_or(CHANNEL_TABS[0].1);
    let d = innertube("browse", json!({"browseId": channel_id, "params": params}), "")?;
    let ch = channel_header(&d, channel_id);
    let mut tabs = Vec::new();
    let mut sel = None;
    for t in walk(&d, "tabRenderer") {
        let url = vs(&t["endpoint"]["commandMetadata"]["webCommandMetadata"]["url"]);
        let name = url.rsplit('/').next().unwrap_or("").to_string();
        if channel_tab(&name).is_some() {
            tabs.push(name);
            if truthy(&t["selected"]) {
                sel = Some(t);
            }
        }
    }
    // o canal não tem a aba pedida: o YouTube devolve a "Início" -> lista vazia
    let (items, tok) = sel.map(|s| tab_items(s, &ch)).unwrap_or_default();
    Ok(ChannelPage { channel: Some(ch), tabs, items, continuation: tok })
}

/// Aba "Pesquisar" de um canal (params do browse, iguais aos do link /search do site).
const CHANNEL_SEARCH: &str = "EgZzZWFyY2jyBgQKAloA";

/// Busca por assunto dentro de um canal (com continuation, a página seguinte).
pub fn channel_search(channel_id: &str, query: &str, continuation: &str) -> Res<ChannelPage> {
    let body = if continuation.is_empty() {
        json!({"browseId": channel_id, "params": CHANNEL_SEARCH, "query": query})
    } else {
        json!({"continuation": continuation})
    };
    let d = innertube("browse", body, "")?;
    let ch = Item { login: channel_id.to_string(), ..Default::default() };
    let container = if continuation.is_empty() { &d["contents"] } else { &d["onResponseReceivedActions"] };
    let (items, tok) = tab_items(container, &ch);
    Ok(ChannelPage { items, continuation: tok, ..Default::default() })
}

/// Curtidas de um vídeo e (com a sessão do navegador) a sua avaliação.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct VideoInfo {
    pub likes: String,
    /// LIKE / DISLIKE / INDIFFERENT / "" (sem sessão)
    pub status: String,
    pub date: String,
    pub views: String,
}

/// Curtidas e (com a sessão do navegador) se você curtiu.
pub fn video_info(video_id: &str, web: Option<&YouTubeWeb>) -> Res<VideoInfo> {
    let d = match web {
        Some(w) => w.call("next", json!({"videoId": video_id}))?,
        None => innertube("next", json!({"videoId": video_id}), "")?,
    };
    let mut likes = String::new();
    if let Some(b) = walk(&d, "likeButtonViewModel").first() {
        let t = vs(&first(b, "buttonViewModel")["title"]);
        if !t.is_empty() {
            likes = t;
        }
    }
    let status = walk(&d, "likeStatusEntity").first().map(|e| vs(&e["likeStatus"])).unwrap_or_default();
    let (mut date, mut views) = (String::new(), String::new());
    for v in walk(&d, "videoPrimaryInfoRenderer") {
        date = text(&v["dateText"]);
        views = text(&v["viewCount"]["videoViewCountRenderer"]["viewCount"]);
    }
    Ok(VideoInfo {
        likes: if likes.chars().any(|c| c.is_ascii_digit()) { likes } else { String::new() },
        status: if web.is_some() { status } else { String::new() },
        date,
        views,
    })
}

// ---------------------------------------------------------------- vídeo (yt-dlp)

// cookies da sessão do navegador (auth::YouTubeWeb), dados pelo app: o YouTube às vezes
// barra o acesso anônimo de um IP ("Sign in to confirm you're not a bot") e aí só com login
fn session_cookies() -> BTreeMap<String, String> {
    session().filter(|w| w.active()).map(|w| w.cookies()).unwrap_or_default()
}

fn bot_check(msg: &str) -> bool {
    let low = msg.to_lowercase();
    low.contains("not a bot") || low.contains("sign in to confirm") || low.contains("não é um bot") || low.contains("não é um robô")
}

fn bot_message(cookies: bool) -> String {
    if cookies {
        "o YouTube barrou o vídeo mesmo com a sessão do navegador (anti-robô)".into()
    } else {
        "o YouTube pediu login para confirmar que não é um robô: importe a sessão do YouTube do navegador".into()
    }
}

/// o YouTube barrou o acesso anônimo: usa a sessão direto até aqui
static ANON_BLOCKED_UNTIL: Mutex<f64> = Mutex::new(0.0);

// ---------------------------------------------------------------- PO token (bgutil) e AV1

/// Pasta do gerador de PO token (plugin do yt-dlp + servidor em deno): TELESPEC_BGUTIL, ~/.local/share/telespec/bgutil
/// /usr/lib/telespec/bgutil (pacote do Arch) ou a pasta `bgutil` junto do executável (AppImage e
/// Windows) / em Contents/Resources (macOS), que levam o próprio `deno`. Sem ela tudo funciona como antes (só sem AV1 acima de 1080p).
fn pot_dir() -> Option<std::path::PathBuf> {
    let mut c: Vec<std::path::PathBuf> = Vec::new();
    c.extend(std::env::var_os("TELESPEC_BGUTIL").map(std::path::PathBuf::from));
    c.extend(std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".local/share/telespec/bgutil")));
    c.push("/usr/lib/telespec/bgutil".into()); // pacote do Arch
    if let Some(exe) = std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.to_path_buf())) {
        c.push(exe.join("bgutil"));
        c.push(exe.join("../Resources/bgutil"));
    }
    c.into_iter().find(|d| d.join("plugins").is_dir() && d.join("server/src/main.ts").is_file() && d.join("server/node_modules").is_dir())
}

/// O deno que vem na pasta do bgutil (pacotes com tudo dentro); None = só o do sistema.
fn bundled_deno() -> Option<std::path::PathBuf> {
    let p = pot_dir()?.join(if cfg!(windows) { "deno.exe" } else { "deno" });
    p.is_file().then_some(p)
}

static POT_SERVER: Mutex<Option<std::process::Child>> = Mutex::new(None);

fn pot_ping() -> bool {
    use std::io::{Read, Write};
    let Ok(mut c) = std::net::TcpStream::connect_timeout(&"127.0.0.1:4416".parse().unwrap(), Duration::from_millis(300)) else {
        return false;
    };
    let _ = c.set_read_timeout(Some(Duration::from_secs(2)));
    let _ = c.write_all(b"GET /ping HTTP/1.0\r\n\r\n");
    let mut b = String::new();
    let _ = c.read_to_string(&mut b);
    b.contains("server_uptime")
}

/// Sobe o servidor de PO token (uma vez) e diz se há PO token disponível.
fn pot_active() -> bool {
    static STATE: Mutex<Option<bool>> = Mutex::new(None);
    let mut st = STATE.lock().unwrap();
    if let Some(v) = *st {
        return v;
    }
    let ok = (|| {
        let d = pot_dir()?;
        if pot_ping() {
            return Some(true);
        }
        // o deno que vem na pasta (pacotes com tudo dentro) ou o do sistema
        let deno = bundled_deno().unwrap_or_else(|| "deno".into());
        let mut cmd = std::process::Command::new(deno);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        let child = cmd
            .args(["run", "--no-lock", "--allow-env", "--allow-net", "--allow-ffi=.", "--allow-read=.", "../src/main.ts"])
            .current_dir(d.join("server/node_modules"))
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .ok()?;
        *POT_SERVER.lock().unwrap() = Some(child);
        for _ in 0..40 {
            std::thread::sleep(Duration::from_millis(250));
            if pot_ping() {
                log::info!("servidor de PO token no ar");
                return Some(true);
            }
        }
        log::warn!("servidor de PO token não respondeu: AV1 acima de 1080p desligado");
        pot_stop();
        None
    })()
    .unwrap_or(false);
    *st = Some(ok);
    ok
}

/// Para o servidor de PO token, se foi o app que subiu.
pub fn pot_stop() {
    if let Some(mut c) = POT_SERVER.lock().unwrap().take() {
        let _ = c.kill();
        let _ = c.wait();
    }
}

/// A GPU decodifica AV1? TELESPEC_AV1=1/0 força; senão pergunta ao `vainfo` (Linux), uma vez.
fn gpu_av1() -> bool {
    static V: LazyLock<bool> = LazyLock::new(|| match std::env::var("TELESPEC_AV1").as_deref() {
        Ok("1") => true,
        Ok("0") => false,
        _ => {
            cfg!(target_os = "linux")
                && std::process::Command::new("vainfo")
                    .output()
                    .map(|o| String::from_utf8_lossy(&o.stdout).lines().any(|l| l.contains("VAProfileAV1Profile0") && l.contains("VAEntrypointVLD")))
                    .unwrap_or(false)
        }
    });
    *V
}

/// Acima de 1080p usa AV1 (links https com PO token) em vez do VP9 do HLS: precisa de GPU com
/// AV1 e do gerador de PO token instalado.
fn prefer_av1() -> bool {
    gpu_av1() && pot_active()
}

fn ydl_extract(url: &str, live_from_start: bool, process: bool) -> Res<Value> {
    let blocked = now() < *ANON_BLOCKED_UNTIL.lock().unwrap();
    if !(!session_cookies().is_empty() && blocked) {
        match ydl_extract1(url, live_from_start, process, false) {
            Ok(v) => return Ok(v),
            Err(e) => {
                if !(bot_check(&e) && !session_cookies().is_empty()) {
                    return Err(e);
                }
            }
        }
        log::info!("YouTube pediu login (anti-robô): usando a sessão do navegador pelos próximos 30 min");
        *ANON_BLOCKED_UNTIL.lock().unwrap() = now() + 1800.0;
    }
    ydl_extract1(url, live_from_start, process, true)
}

/// Arquivo de cookies no formato do Netscape (o que o yt-dlp lê), só do usuário (0600).
fn cookie_file(cookies: &BTreeMap<String, String>) -> Res<std::path::PathBuf> {
    use std::io::Write;
    let exp = now() as i64 + 3600 * 24 * 365;
    let mut text = String::from("# Netscape HTTP Cookie File\n");
    for (k, v) in cookies {
        text.push_str(&format!(".youtube.com\tTRUE\t/\tTRUE\t{exp}\t{k}\t{v}\n"));
    }
    for _ in 0..5 {
        let name = format!("telespec-yt-{}.txt", telespec_core::util::rand_string(12, b"abcdefghijklmnopqrstuvwxyz0123456789"));
        let path = std::env::temp_dir().join(name);
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        if let Ok(mut f) = opts.open(&path) {
            f.write_all(text.as_bytes()).map_err(|e| format!("não deu para gravar os cookies: {e}"))?;
            return Ok(path);
        }
    }
    Err("não deu para criar o arquivo de cookies".into())
}

/// Caminho do yt-dlp: TELESPEC_YTDLP, o que vem junto do app (pacotes do Windows, macOS e
/// AppImage levam o yt-dlp ao lado do executável; o RPM, em /usr/lib/telespec) ou o do PATH.
pub fn ytdlp_bin() -> String {
    if let Some(p) = std::env::var("TELESPEC_YTDLP").ok().filter(|s| !s.is_empty()) {
        return p;
    }
    let exe = std::env::current_exe().unwrap_or_default();
    ytdlp_bundled(&exe).map_or_else(|| "yt-dlp".into(), |p| p.to_string_lossy().into_owned())
}

/// O yt-dlp que veio com o app. No RPM (<prefixo>/bin/telespec) o de <prefixo>/lib/telespec vem antes
/// do vizinho do executável, que ali é o /usr/bin/yt-dlp do Fedora, sem o yt-dlp-ejs.
fn ytdlp_bundled(exe: &std::path::Path) -> Option<std::path::PathBuf> {
    let dir = exe.parent()?;
    let name = if cfg!(windows) { "yt-dlp.exe" } else { "yt-dlp" };
    [dir.join("../lib/telespec").join(name), dir.join(name)].into_iter().find(|p| p.is_file())
}

fn ydl_extract1(url: &str, live_from_start: bool, process: bool, cookies: bool) -> Res<Value> {
    let mut cmd = std::process::Command::new(ytdlp_bin());
    cmd.args(["--dump-single-json", "--skip-download", "--no-playlist", "--ignore-config"]);
    cmd.args(["--socket-timeout", "15"]);
    if pot_active()
        && let Some(d) = pot_dir()
    {
        cmd.arg("--plugin-dirs").arg(d.join("plugins"));
    }
    // com a sessão do navegador os links só saem resolvendo um desafio em JavaScript: sem dizer
    // onde está o deno do pacote (fora do PATH), o yt-dlp não devolve nenhum formato
    if let Some(deno) = bundled_deno() {
        let mut a = std::ffi::OsString::from("deno:");
        a.push(deno);
        cmd.arg("--js-runtimes").arg(a);
    }
    if live_from_start {
        cmd.arg("--live-from-start");
    }
    if !process {
        // o Palco usava extract_info(process=False): sem escolha de formato, então "nenhum
        // formato" não é erro aqui (quem decide é o resolve)
        cmd.arg("--ignore-no-formats-error");
    }
    let mut cfile = None;
    if cookies {
        let p = cookie_file(&session_cookies())?;
        cmd.arg("--cookies").arg(&p);
        cfile = Some(p);
    }
    cmd.arg("--").arg(url);
    cmd.stdin(std::process::Stdio::null());
    let out = cmd.output();
    if let Some(p) = cfile {
        let _ = std::fs::remove_file(p);
    }
    let out = match out {
        Ok(o) => o,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err("o yt-dlp não está instalado (é ele que acha o vídeo do YouTube)".into());
        }
        Err(e) => return Err(format!("não deu para rodar o yt-dlp: {e}")),
    };
    let stderr = String::from_utf8_lossy(&out.stderr);
    for line in stderr.lines() {
        if (line.starts_with("ERROR") || line.starts_with("WARNING")) && !(line.contains("JavaScript runtime") && !cookies) {
            log::info!("yt-dlp: {line}");
        }
    }
    if out.status.success() {
        let s = String::from_utf8_lossy(&out.stdout);
        let s = s.trim();
        if s.is_empty() {
            return Ok(json!({}));
        }
        let v: Value = serde_json::from_str(s).map_err(|_| "o yt-dlp devolveu uma resposta inválida".to_string())?;
        // com --ignore-no-formats-error o anti-robô vira "sucesso sem nenhum formato" e o motivo só
        // aparece como aviso: devolve o erro para o ydl_extract tentar com a sessão do navegador
        if v["_type"].as_str() != Some("url") && v["formats"].as_array().is_none_or(|f| f.is_empty()) && bot_check(&stderr) {
            return Err(bot_message(cookies));
        }
        return Ok(v);
    }
    let errs: Vec<&str> = stderr.lines().filter(|l| l.starts_with("ERROR")).collect();
    let raw = if errs.is_empty() { stderr.trim().lines().last().unwrap_or("erro desconhecido").to_string() } else { errs.join(" ") };
    let msg = raw.replace("ERROR: ", "");
    let low = msg.to_lowercase();
    if low.contains("not currently live") || low.contains("is offline") || (low.contains("does not exist") && url.contains("/live")) {
        return Err("o canal não está ao vivo agora".into());
    }
    if low.contains("will begin") || low.contains("premieres in") || low.contains("upcoming") {
        return Err("a live ainda não começou".into());
    }
    if bot_check(&msg) {
        return Err(bot_message(cookies));
    }
    static PREFIX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\[youtube[^\]]*\]\s*\S+:\s*").unwrap());
    let clean: String = PREFIX.replace(&msg, "").chars().take(200).collect();
    Err(format!("o YouTube não entregou o vídeo: {clean}"))
}

/// Resultado de `resolve` (live).
#[derive(Clone, Debug, Default)]
pub struct LiveRes {
    pub video_id: String,
    pub title: String,
    pub name: String,
    pub channel_id: String,
    pub viewers: i64,
    /// formatos DASH do yt-dlp (http_dash_segments_generator)
    pub dash: Vec<Value>,
    /// master HLS do YouTube ("" = não tem)
    pub hls: String,
    /// avatar do canal (o app preenche com channel_basic quando falta)
    pub avatar: String,
}

fn first_hls_manifest(formats: &Value) -> String {
    formats
        .as_array()
        .into_iter()
        .flatten()
        .find(|f| vs(&f["protocol"]).starts_with("m3u8") && truthy(&f["manifest_url"]))
        .map(|f| vs(&f["manifest_url"]))
        .unwrap_or_default()
}

/// Live de um canal/vídeo (info: login = canal, videoId opcional) -> formatos DASH/HLS.
pub fn resolve(info: &Item) -> Res<LiveRes> {
    let vid = info.video_id.clone();
    let url = if !vid.is_empty() { format!("{SITE}/watch?v={vid}") } else { format!("{SITE}/channel/{}/live", info.login) };
    let mut data = ydl_extract(&url, true, false)?;
    if data["_type"].as_str() == Some("url") && truthy(&data["url"]) {
        // /channel/X/live redireciona para o vídeo
        let u = vs(&data["url"]);
        data = ydl_extract(&u, true, false)?;
    }
    let ls = &data["live_status"];
    let is_live = data.get("is_live").map(truthy).unwrap_or(true);
    if !(ls.is_null() || ls.as_str() == Some("is_live")) || !is_live {
        return Err(if ls.as_str() == Some("is_upcoming") {
            "a live ainda não começou".into()
        } else if !vid.is_empty() {
            "esta live já terminou".into()
        } else {
            "o canal não está ao vivo agora".into()
        });
    }
    let formats = &data["formats"];
    let dash: Vec<Value> = formats
        .as_array()
        .into_iter()
        .flatten()
        .filter(|f| f["protocol"].as_str() == Some("http_dash_segments_generator") && truthy(&f["url"]))
        .map(strip_format)
        .collect();
    let mut hls = first_hls_manifest(formats);
    if dash.is_empty() && hls.is_empty() {
        // algumas lives só têm HLS e ele some com live_from_start: pede de novo sem
        let data2 = ydl_extract(&format!("{SITE}/watch?v={}", vs(&data["id"])), false, false)?;
        hls = first_hls_manifest(&data2["formats"]);
    }
    if dash.is_empty() && hls.is_empty() {
        return Err("o YouTube não entregou nenhuma qualidade para esta live".into());
    }
    let id = vs(&data["id"]);
    let chan = vs(&data["channel"]);
    let cid = vs(&data["channel_id"]);
    Ok(LiveRes {
        video_id: if id.is_empty() { vid } else { id },
        title: vs(&data["title"]),
        name: if chan.is_empty() { vs(&data["uploader"]) } else { chan },
        channel_id: if data.get("channel_id").is_some() { cid } else { info.login.clone() },
        viewers: num(&data["concurrent_view_count"]) as i64,
        dash,
        hls,
        avatar: String::new(),
    })
}

/// Tira do formato o que é pesado e não é usado (lista de fragmentos, cabeçalhos).
fn strip_format(f: &Value) -> Value {
    let mut m: Map<String, Value> = f.as_object().cloned().unwrap_or_default();
    m.remove("fragments");
    m.remove("http_headers");
    m.remove("downloader_options");
    Value::Object(m)
}

fn label(height: i64, fps: f64) -> String {
    if fps > 30.0 { format!("{height}p{}", fps.round() as i64) } else { format!("{height}p") }
}

fn h_of(f: &Value) -> i64 {
    num(&f["height"]) as i64
}

/// Qualidades da live, da maior para a menor. A url de cada uma é interna:
/// "ytdash:<itag vídeo>:<itag áudio>" (dash.rs monta a playlist) ou o master HLS do
/// YouTube + "#palco-hls-bitrate=N" (o player passa ao mpv).
pub fn variants(res: &LiveRes) -> Res<Vec<Variant>> {
    let mut out: Vec<Variant> = Vec::new();
    let dash = &res.dash;
    if !dash.is_empty() {
        let audios = dash.iter().filter(|f| f["vcodec"].as_str() == Some("none") && has_codec(f, "acodec"));
        let audio = max_first(audios, |f| (f["ext"].as_str() == Some("m4a"), num(&f["abr"])));
        let videos = dash.iter().filter(|f| has_codec(f, "vcodec") && truthy(&f["height"]));
        let mut by_label: Vec<(String, &Value)> = Vec::new();
        let score = |f: &Value| (vs(&f["vcodec"]).starts_with("avc1"), num(&f["tbr"]));
        for f in videos {
            let lab = label(h_of(f), num(&f["fps"]));
            // até 1080p prefere H.264 (decodifica na GPU em qualquer PC); acima só existe VP9/AV1
            match by_label.iter_mut().find(|(l, _)| *l == lab) {
                None => by_label.push((lab, f)),
                Some(cur) => {
                    if score(f) > score(cur.1) {
                        cur.1 = f;
                    }
                }
            }
        }
        let mut vsorted: Vec<&Value> = by_label.into_iter().map(|(_, f)| f).collect();
        vsorted.sort_by(|a, b| (h_of(b), num(&b["fps"])).partial_cmp(&(h_of(a), num(&a["fps"]))).unwrap_or(std::cmp::Ordering::Equal));
        let a_id = audio.map(|a| vs(&a["format_id"])).unwrap_or_default();
        for (i, f) in vsorted.iter().enumerate() {
            let lab = label(h_of(f), num(&f["fps"]));
            out.push(Variant {
                group: if i == 0 { "chunked".into() } else { lab.clone() },
                name: lab.clone() + if i == 0 { " (fonte)" } else { "" },
                resolution: format!("{}x{}", num(&f["width"]) as i64, h_of(f)),
                framerate: num(&f["fps"]),
                bandwidth: (num(&f["tbr"]) * 1000.0) as i64,
                codecs: vs(&f["vcodec"]),
                url: format!("ytdash:{}:{a_id}", vs(&f["format_id"])),
            });
        }
        if let Some(a) = audio {
            let abr = num(&a["abr"]);
            out.push(Variant {
                group: "audio_only".into(),
                name: "audio_only".into(),
                bandwidth: ((if abr != 0.0 { abr } else { 128.0 }) * 1000.0) as i64,
                codecs: vs(&a["acodec"]),
                url: format!("ytdash::{a_id}"),
                ..Default::default()
            });
        }
        if !out.is_empty() {
            return Ok(out);
        }
    }
    let master = &res.hls;
    if master.is_empty() {
        return Err("o YouTube não entregou nenhuma qualidade para esta live".into());
    }
    let body = client()
        .get(master)
        .send()
        .and_then(|r| r.error_for_status())
        .and_then(|r| r.text())
        .map_err(|e| format!("o vídeo do YouTube não respondeu ({})", net_kind(&e)))?;
    static BW: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"BANDWIDTH=(\d+)").unwrap());
    static RES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"RESOLUTION=(\d+)x(\d+)").unwrap());
    static FR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"FRAME-RATE=([\d.]+)").unwrap());
    // (altura, fps, banda, largura)
    let mut best: Vec<(String, (i64, f64, i64, i64))> = Vec::new();
    for line in body.lines() {
        if !line.starts_with("#EXT-X-STREAM-INF:") {
            continue;
        }
        let bw = BW.captures(line).and_then(|c| c[1].parse().ok()).unwrap_or(0);
        let fps = FR.captures(line).and_then(|c| c[1].parse().ok()).unwrap_or(0.0);
        let Some(m) = RES.captures(line) else { continue };
        let (w, h): (i64, i64) = (m[1].parse().unwrap_or(0), m[2].parse().unwrap_or(0));
        let lab = label(h, fps);
        match best.iter_mut().find(|(l, _)| *l == lab) {
            None => best.push((lab, (h, fps, bw, w))),
            Some(cur) => {
                if bw > cur.1.2 {
                    cur.1 = (h, fps, bw, w);
                }
            }
        }
    }
    let mut rows: Vec<(i64, f64, i64, i64)> = best.into_iter().map(|(_, r)| r).collect();
    rows.sort_by(|a, b| b.partial_cmp(a).unwrap_or(std::cmp::Ordering::Equal));
    for (i, (h, fps, bw, w)) in rows.into_iter().enumerate() {
        let lab = label(h, fps);
        out.push(Variant {
            group: if i == 0 { "chunked".into() } else { lab.clone() },
            name: lab.clone() + if i == 0 { " (fonte)" } else { "" },
            resolution: format!("{w}x{h}"),
            framerate: fps,
            bandwidth: bw,
            codecs: String::new(),
            url: format!("{master}{HLS_BITRATE_MARK}{bw}"),
        });
    }
    if out.is_empty() {
        return Err("o YouTube não entregou nenhuma qualidade para esta live".into());
    }
    Ok(out)
}

// ---------------------------------------------------------------- vídeos gravados e shorts

/// Resultado de `resolve_vod` (vídeo gravado ou short).
#[derive(Clone, Debug, Default)]
pub struct VodRes {
    pub video_id: String,
    pub title: String,
    pub name: String,
    pub channel_id: String,
    /// segundos
    pub duration: i64,
    pub viewers: i64,
    /// format_id -> url (todos os formatos com link)
    pub formats: BTreeMap<String, String>,
    /// formatos de vídeo (os do HLS ou, se não houver, os https)
    pub videos: Vec<Value>,
    /// format_id do áudio (HLS de preferência)
    pub audio: String,
    /// format_id do áudio de reserva (https)
    pub audio_alt: String,
    /// vídeo HLS -> link direto (https) da mesma altura e fps, de reserva
    pub video_alt: BTreeMap<String, String>,
    /// avatar do canal (o app preenche)
    pub avatar: String,
}

/// O "vídeo" aberto é uma live no ar (o app abre como live).
#[derive(Clone, Debug, PartialEq)]
pub struct LiveNow {
    pub video_id: String,
}

/// Vídeo gravado ou, se for uma live no ar, LiveNow.
#[derive(Clone, Debug)]
pub enum VodOrLive {
    Vod(Box<VodRes>),
    LiveNow(LiveNow),
}

/// Vídeo/short (não ao vivo) -> formatos. Se for uma live no ar, devolve VodOrLive::LiveNow.
pub fn resolve_vod(video_id: &str) -> Res<VodOrLive> {
    let data = ydl_extract(&format!("{SITE}/watch?v={video_id}"), false, true)?;
    match data["live_status"].as_str() {
        Some("is_live") => return Ok(VodOrLive::LiveNow(LiveNow { video_id: video_id.to_string() })),
        Some("is_upcoming") => return Err("este vídeo ainda não estreou".into()),
        _ => {}
    }
    let allf: Vec<&Value> = data["formats"].as_array().into_iter().flatten().filter(|f| truthy(&f["url"])).collect();
    let fs: Vec<&Value> = allf.iter().copied().filter(|f| f["protocol"].as_str() == Some("https")).collect();
    let hls: Vec<&Value> = allf.iter().copied().filter(|f| vs(&f["protocol"]).starts_with("m3u8")).collect();
    let audios = fs.iter().copied().filter(|f| {
        f["vcodec"].as_str() == Some("none") && has_codec(f, "acodec") && !vs(&f["format_id"]).contains("drc")
    });
    // áudio original (vídeos dublados têm uma faixa por idioma), opus > aac, maior bitrate
    let https_audio =
        max_first(audios, |f| (num(&f["language_preference"]), f["acodec"].as_str() == Some("opus"), num(&f["abr"])));
    // áudio pelo HLS (233 = 48k, 234 = 128k AAC), o mesmo caminho do vídeo: o link direto (https)
    // do áudio às vezes leva 403 do YouTube e o vídeo tocava mudo. O https fica de reserva
    let ah = hls.iter().copied().filter(|f| f["vcodec"].as_str() == Some("none"));
    let hls_audio =
        max_first(ah, |f| (num(&f["language_preference"]), vs(&f["format_id"]).starts_with("234"), num(&f["tbr"])));
    let audio = hls_audio.or(https_audio);
    let alt = if hls_audio.is_some() { https_audio } else { None };
    // vídeo: o HLS (m3u8) primeiro — os links diretos (https) de vídeo passaram a dar 403 sem o
    // "PO token" do navegador
    let is_video = |f: &&Value| has_codec(f, "vcodec") && truthy(&f["height"]);
    let mut videos: Vec<&Value> = hls.iter().copied().filter(is_video).collect();
    if videos.is_empty() {
        videos = fs.iter().copied().filter(is_video).collect();
    }
    if videos.is_empty() {
        return Err("o YouTube não entregou nenhuma qualidade para este vídeo".into());
    }
    // reserva de cada vídeo HLS: o link direto (https) da mesma altura e fps. Em alguns vídeos
    // (ex.: enviados há pouco) o manifesto HLS dá 404 sempre, enquanto o https funciona
    let vrank = |c: &str| match c {
        "avc1" => 2,
        "vp09" | "vp9" => 1,
        _ => 0,
    };
    let codec0 = |f: &Value| vs(&f["vcodec"]).split('.').next().unwrap_or("").to_string();
    let hv: Vec<&Value> =
        fs.iter().copied().filter(|f| has_codec(f, "vcodec") && !has_codec(f, "acodec") && truthy(&f["height"])).collect();
    let mut video_alt = BTreeMap::new();
    for f in &videos {
        if !vs(&f["protocol"]).starts_with("m3u8") {
            continue;
        }
        let same = hv.iter().copied().filter(|g| h_of(g) == h_of(f) && (num(&g["fps"]) - num(&f["fps"])).abs() < 2.0);
        let codec = codec0(f);
        if let Some(best) = max_first(same, |g| (codec0(g) == codec, vrank(&codec0(g)), num(&g["tbr"]))) {
            video_alt.insert(vs(&f["format_id"]), vs(&best["format_id"]));
        }
    }
    // acima de 1080p: AV1 (https, com PO token) no lugar do VP9 do HLS, que fica de reserva
    if prefer_av1() {
        let mut extra: Vec<&Value> = Vec::new();
        for f in &videos {
            if h_of(f) <= 1080 || !vs(&f["protocol"]).starts_with("m3u8") {
                continue;
            }
            let same = hv.iter().copied().filter(|g| {
                codec0(g) == "av01" && h_of(g) == h_of(f) && (num(&g["fps"]) - num(&f["fps"])).abs() < 2.0
            });
            if let Some(av1) = max_first(same, |g| num(&g["tbr"])) {
                video_alt.insert(vs(&av1["format_id"]), vs(&f["format_id"]));
                extra.push(av1);
            }
        }
        // os links com PO token só passam a responder uns 2-3 s depois de extraídos: espera o
        // primeiro; se não responder, fica no VP9 do HLS
        if let Some(first) = extra.first() {
            let url = vs(&first["url"]);
            let t0 = std::time::Instant::now();
            let ready = (0..16).any(|i| {
                if i > 0 {
                    std::thread::sleep(Duration::from_millis(500));
                }
                probe1(&url)
            });
            log::info!("AV1 {}p: link com PO token {} após {} ms", h_of(first), if ready { "respondeu" } else { "não respondeu" }, t0.elapsed().as_millis());
            if ready {
                videos.extend(extra);
            } else {
                for f in &extra {
                    video_alt.remove(&vs(&f["format_id"]));
                }
            }
        }
    }
    let id = vs(&data["id"]);
    let chan = vs(&data["channel"]);
    Ok(VodOrLive::Vod(Box::new(VodRes {
        video_id: if id.is_empty() { video_id.to_string() } else { id },
        title: vs(&data["title"]),
        name: if chan.is_empty() { vs(&data["uploader"]) } else { chan },
        channel_id: vs(&data["channel_id"]),
        duration: num(&data["duration"]) as i64,
        viewers: 0,
        formats: allf.iter().map(|f| (vs(&f["format_id"]), vs(&f["url"]))).collect(),
        videos: videos.into_iter().map(strip_format).collect(),
        audio: audio.map(|a| vs(&a["format_id"])).unwrap_or_default(),
        audio_alt: alt.map(|a| vs(&a["format_id"])).unwrap_or_default(),
        video_alt,
        avatar: String::new(),
    })))
}

/// O link do vídeo/áudio responde? Manifesto HLS: 200 com #EXTM3U; https: 1º byte (200/206).
/// O YouTube recusa em rajadas (403/404 seguidos e depois ok): insiste algumas vezes.
pub fn probe(url: &str, tries: u32) -> bool {
    for i in 0..tries {
        if probe1(url) {
            return true;
        }
        if i + 1 < tries {
            std::thread::sleep(Duration::from_millis(400));
        }
    }
    false
}

fn probe1(url: &str) -> bool {
    let t = Duration::from_secs(8);
    if url.contains("/manifest/") || url.contains(".m3u8") {
        match client().get(url).timeout(t).send() {
            Ok(r) => r.status().as_u16() == 200 && r.text().map(|s| s.trim_start().starts_with("#EXTM3U")).unwrap_or(false),
            Err(_) => false,
        }
    } else {
        // só o cabeçalho: a resposta é largada sem ler o corpo
        match client().get(url).header("Range", "bytes=0-0").timeout(t).send() {
            Ok(r) => matches!(r.status().as_u16(), 200 | 206),
            Err(_) => false,
        }
    }
}

/// Qualidades do vídeo gravado; url interna "ytvod:<itag vídeo>:<itag áudio>".
pub fn vod_variants(res: &VodRes) -> Vec<Variant> {
    let rank = |c: &str| -> f64 {
        match c {
            "avc1" => 2.0,
            "vp09" | "vp9" => 1.0,
            _ => 0.0,
        }
    };
    const STD: [i64; 9] = [144, 240, 360, 480, 720, 1080, 1440, 2160, 4320];
    let w_or_h = |f: &Value| {
        let w = num(&f["width"]) as i64;
        if w != 0 { w } else { h_of(f) }
    };
    let short_side = |f: &Value| h_of(f).min(w_or_h(f));
    let mut vids: Vec<&Value> = res.videos.iter().filter(|f| !has_codec(f, "acodec")).collect();
    if vids.is_empty() {
        vids = res.videos.iter().collect();
    }
    // shorts trazem variantes estranhas (608x1080): fica só com as alturas de sempre, se houver
    let std_only: Vec<&Value> = vids.iter().copied().filter(|f| STD.contains(&short_side(f))).collect();
    if !std_only.is_empty() {
        vids = std_only;
    }
    let mut by_label: Vec<(String, (f64, f64), i64, &Value)> = Vec::new();
    for f in vids {
        let h = short_side(f); // short em pé: 1080x1920 é "1080p"
        let lab = label(h, num(&f["fps"]));
        let codec = vs(&f["vcodec"]).split('.').next().unwrap_or("").to_string();
        // até 1080p prefere H.264 (decodifica na GPU em qualquer PC); acima AV1 (só aparece com PO token e GPU com AV1), senão VP9
        // (com PO token o AV1 https vem na lista e ganha do VP9; sem ele o AV1 nem aparece)
        let s0 = if h <= 1080 { rank(&codec) } else if codec == "av01" { 2.0 } else { 1.0 };
        let score = (s0, num(&f["tbr"]));
        match by_label.iter_mut().find(|x| x.0 == lab) {
            None => by_label.push((lab, score, h, f)),
            Some(cur) => {
                if score > cur.1 {
                    cur.1 = score;
                    cur.2 = h;
                    cur.3 = f;
                }
            }
        }
    }
    by_label.sort_by(|a, b| (b.2, num(&b.3["fps"])).partial_cmp(&(a.2, num(&a.3["fps"]))).unwrap_or(std::cmp::Ordering::Equal));
    let a_id = res.audio.clone();
    let mut out = Vec::new();
    for (i, (_, _, h, f)) in by_label.into_iter().enumerate() {
        let lab = label(h, num(&f["fps"]));
        out.push(Variant {
            group: if i == 0 { "chunked".into() } else { lab.clone() },
            name: lab.clone() + if i == 0 { " (fonte)" } else { "" },
            resolution: format!("{}x{}", num(&f["width"]) as i64, h_of(f)),
            framerate: num(&f["fps"]),
            bandwidth: (num(&f["tbr"]) * 1000.0) as i64,
            codecs: vs(&f["vcodec"]),
            url: format!("ytvod:{}:{a_id}", vs(&f["format_id"])),
        });
    }
    if !a_id.is_empty() {
        out.push(Variant { group: "audio_only".into(), name: "audio_only".into(), url: format!("ytvod::{a_id}"), ..Default::default() });
    }
    out
}

#[cfg(test)]
mod tests;
