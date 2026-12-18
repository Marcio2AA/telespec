//! Kick: canais, lives, busca e categorias pela API do site (sem login). (porte de kick.py)
//!
//! A API oficial (api.kick.com/public/v1) exige um app registrado e não entrega o link do
//! vídeo nem permite ler o chat sem um servidor de webhooks. Por isso usamos os mesmos
//! endpoints públicos que o site kick.com usa para qualquer visitante. Eles não são
//! documentados e podem mudar.

use regex::Regex;
use serde_json::{Map, Value, json};
use std::sync::OnceLock;
use std::time::Duration;
use telespec_core::Item;
use telespec_core::util::{BROWSER_UA, Res, rand_u64};

pub const SITE: &str = "https://kick.com";
pub const WEB: &str = "https://web.kick.com/api";

/// Chave antiga do Pusher (app_key, cluster): só usada se o site não informar outra.
pub const FALLBACK_PUSHER: (&str, &str) = ("32cbd69e4b950bf97679", "us2");

/// Quantos itens pedir nas listas (o `limit=48` do Palco).
pub const LIMIT: u32 = 48;

/// Imagem de um emote da Kick pelo id.
pub fn emote_url(id: &str) -> String {
    format!("https://files.kick.com/emotes/{id}/fullsize")
}

/// Cliente HTTP da Kick: User-Agent de navegador, `Accept: application/json`, 12 s, segue
/// redirecionamentos e fala HTTP/1.1, como o httpx do Palco (sem http2).
fn client() -> &'static reqwest::blocking::Client {
    static C: OnceLock<reqwest::blocking::Client> = OnceLock::new();
    C.get_or_init(|| {
        let mut h = reqwest::header::HeaderMap::new();
        h.insert(reqwest::header::ACCEPT, reqwest::header::HeaderValue::from_static("application/json"));
        reqwest::blocking::Client::builder()
            .user_agent(BROWSER_UA)
            .default_headers(h)
            .timeout(Duration::from_secs(12))
            .connect_timeout(Duration::from_secs(10))
            .http1_only()
            // o Cloudflare da Kick barra (403 "Request blocked by security policy") pedidos HTTP/1.1
            // com nomes de cabeçalho em minúsculas, que é o padrão do hyper; o httpx manda "User-Agent"
            .http1_title_case_headers()
            .build()
            .expect("cliente HTTP da Kick")
    })
}

/// Nome curto do erro de rede (no Palco era o nome da exceção do httpx, ex.: ConnectTimeout).
pub(crate) fn net_err(e: &reqwest::Error) -> &'static str {
    if e.is_timeout() {
        "tempo esgotado"
    } else if e.is_connect() {
        "falha de conexão"
    } else if e.is_decode() || e.is_body() {
        "resposta cortada"
    } else {
        "erro de rede"
    }
}

fn get(url: &str, params: &[(&str, String)]) -> Res<Value> {
    let r = client()
        .get(url)
        .query(params)
        .send()
        .map_err(|e| format!("Kick não respondeu ({})", net_err(&e)))?;
    let code = r.status().as_u16();
    if code == 404 {
        return Err("Canal não encontrado na Kick".into());
    }
    if code != 200 {
        return Err(format!("Kick respondeu {code}"));
    }
    let text = r.text().map_err(|e| format!("Kick não respondeu ({})", net_err(&e)))?;
    serde_json::from_str(&text).map_err(|_| "Kick devolveu uma resposta inválida (bloqueio do Cloudflare?)".to_string())
}

// ------------------------------------------------------------------ ajudantes de JSON

pub(crate) fn s(v: &Value, k: &str) -> String {
    match v.get(k) {
        Some(Value::String(x)) => x.clone(),
        _ => String::new(),
    }
}

/// `str(x or "")` do Python: número ou texto vira texto; nulo/vazio/0 vira "".
pub(crate) fn id_str(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(x)) => x.clone(),
        Some(Value::Number(n)) if n.as_f64() != Some(0.0) => n.to_string(),
        _ => String::new(),
    }
}

/// `str(x.get(k, ""))`: como `id_str`, mas um 0 vira "0".
fn id_str0(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(x)) => x.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

fn int(v: Option<&Value>) -> i64 {
    match v {
        Some(Value::Number(n)) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)).unwrap_or(0),
        Some(Value::String(x)) => x.trim().parse().unwrap_or(0),
        _ => 0,
    }
}

fn truthy(v: Option<&Value>) -> bool {
    match v {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().unwrap_or(0.0) != 0.0,
        Some(Value::String(x)) => !x.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
        _ => false,
    }
}

/// `d.get(k) or {}` (Null quando não é objeto; `.get()` em Null devolve None).
pub(crate) fn obj<'a>(v: &'a Value, k: &str) -> &'a Value {
    static EMPTY: Value = Value::Null;
    match v.get(k) {
        Some(x @ Value::Object(_)) => x,
        _ => &EMPTY,
    }
}

fn first_nonempty(vals: &[String]) -> String {
    vals.iter().find(|x| !x.is_empty()).cloned().unwrap_or_default()
}

// ------------------------------------------------------------------ canais e lives

/// Dados completos de um canal (inclui playback_url, chatroom e livestream).
pub fn channel(slug: &str) -> Res<Value> {
    get(&format!("{SITE}/api/v2/channels/{slug}"), &[])
}

/// Miniatura atual da live de um canal (pelo id do canal). O #t= muda a cada 5 min para ela não ficar
/// velha no cache; é um fragmento (não vai no pedido) porque a Kick dá 400 com parâmetro desconhecido.
pub fn thumbnail(channel_id: &str) -> String {
    let t = telespec_core::util::now() as i64 / 300;
    format!("{WEB}/v1/channels/{channel_id}/thumbnail.jpeg?height=720#t={t}")
}

/// Canal -> Item da interface (mesmo formato da Twitch); `channelId` e `chatroomId` vão em `extra`.
pub fn channel_info(data: &Value) -> Item {
    let user = obj(data, "user");
    let ls = obj(data, "livestream");
    let cats = ls.get("categories").and_then(|c| c.as_array()).cloned().unwrap_or_default();
    let live = truthy(ls.get("is_live"));
    let slug = s(data, "slug");
    let first = cats.first().filter(|_| live);
    let mut it = Item {
        platform: "kick".into(),
        login: slug.to_lowercase(),
        name: first_nonempty(&[s(user, "username"), slug]),
        user_id: first_nonempty(&[id_str(data.get("user_id")), id_str(user.get("id"))]),
        title: if live { s(ls, "session_title") } else { String::new() },
        game: first.map(|c| s(c, "name")).unwrap_or_default(),
        game_id: first.map(|c| id_str0(c.get("id"))).unwrap_or_default(),
        viewers: if live { int(ls.get("viewer_count")) } else { 0 },
        avatar: s(user, "profile_pic"),
        live,
        ..Default::default()
    };
    it.set_extra("channelId", id_str(data.get("id")));
    it.set_extra("chatroomId", id_str(obj(data, "chatroom").get("id")));
    it
}

fn livestream_item(x: &Value) -> Item {
    let ch = obj(x, "channel");
    let cat = obj(x, "category");
    let slug = s(ch, "slug");
    let mut it = Item {
        platform: "kick".into(),
        login: slug.to_lowercase(),
        name: first_nonempty(&[s(ch, "username"), slug]),
        user_id: String::new(),
        title: s(x, "title"),
        game: s(cat, "name"),
        game_id: id_str0(cat.get("id")),
        viewers: int(x.get("viewer_count")),
        // a Kick recusa parâmetros extras; o cache da miniatura já expira em 60 s
        thumb: s(obj(x, "thumbnail"), "src"),
        avatar: s(ch, "profile_pic"),
        live: true,
        ..Default::default()
    };
    it.set_extra("channelId", id_str(ch.get("id")));
    it
}

/// Lives mais vistas (de uma categoria, se `category_id`; de um idioma ISO 639-1, se `language`).
pub fn top_streams(category_id: &str, language: &str) -> Res<Vec<Item>> {
    let mut params = vec![("limit", LIMIT.to_string()), ("sort", "viewer_count_desc".to_string())];
    if !category_id.is_empty() {
        params.push(("category_id", category_id.to_string()));
    }
    if !language.is_empty() {
        // código ISO 639-1 (pt, en, es…); a Kick filtra por idioma do stream
        params.push(("language", language.to_string()));
    }
    let data = get(&format!("{WEB}/v1/livestreams"), &params)?;
    Ok(parse_top_streams(&data))
}

fn parse_top_streams(data: &Value) -> Vec<Item> {
    obj(data, "data")
        .get("livestreams")
        .and_then(|l| l.as_array())
        .map(|a| a.iter().map(livestream_item).collect())
        .unwrap_or_default()
}

fn category_item(c: &Value) -> Item {
    let banner = obj(c, "banner");
    Item {
        platform: "kick".into(),
        id: id_str0(c.get("id")),
        name: s(c, "name"),
        art: first_nonempty(&[s(banner, "src"), s(banner, "url")]),
        ..Default::default()
    }
}

/// Categorias mais vistas.
pub fn categories() -> Res<Vec<Item>> {
    let data = get(&format!("{SITE}/api/v1/subcategories"), &[("limit", LIMIT.to_string()), ("page", "1".into())])?;
    Ok(parse_categories(&data))
}

fn parse_categories(data: &Value) -> Vec<Item> {
    data.get("data")
        .and_then(|d| d.as_array())
        .map(|a| {
            a.iter()
                .map(|c| {
                    let mut it = category_item(c);
                    it.viewers = int(c.get("viewers"));
                    it
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Resultado da busca: canais e categorias no formato da interface.
#[derive(Clone, Debug, Default)]
pub struct SearchResult {
    pub channels: Vec<Item>,
    pub categories: Vec<Item>,
}

/// Busca canais e categorias; canal sem espectadores conhecidos leva `extra.viewersUnknown = true`.
pub fn search(query: &str) -> Res<SearchResult> {
    let data = get(&format!("{SITE}/api/search"), &[("searched_word", query.to_string())])?;
    Ok(parse_search(&data))
}

fn parse_search(data: &Value) -> SearchResult {
    let mut out = SearchResult::default();
    for c in data.get("channels").and_then(|x| x.as_array()).into_iter().flatten() {
        let user = obj(c, "user");
        let ls = obj(c, "livestream");
        let live = truthy(c.get("isLive")) || truthy(ls.get("is_live"));
        let slug = s(c, "slug");
        let mut it = Item {
            kind: "channel".into(),
            platform: "kick".into(),
            login: slug.to_lowercase(),
            name: first_nonempty(&[s(user, "username"), slug]),
            title: if live { s(ls, "session_title") } else { String::new() },
            game: String::new(),
            avatar: first_nonempty(&[s(user, "profilePic"), s(user, "profile_pic")]),
            live,
            ..Default::default()
        };
        if live && truthy(Some(ls)) {
            it.viewers = int(ls.get("viewer_count"));
        } else {
            // no Palco a chave "viewers" era apagada (número desconhecido)
            it.set_extra("viewersUnknown", true);
        }
        out.channels.push(it);
    }
    for c in data.get("categories").and_then(|x| x.as_array()).into_iter().flatten() {
        let mut it = category_item(c);
        it.kind = "category".into();
        out.categories.push(it);
    }
    out
}

// ------------------------------------------------------------------ vídeo (HLS)

/// Uma qualidade da live (linha #EXT-X-STREAM-INF do master m3u8).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Variant {
    /// "chunked", "720p60", "audio_only"...
    pub group: String,
    /// "1080p60 (source)", "720p60", "audio_only"
    pub name: String,
    /// "1920x1080" ou ""
    pub resolution: String,
    pub framerate: f64,
    pub bandwidth: i64,
    pub codecs: String,
    pub url: String,
}

impl Variant {
    /// Largura × altura (0 para só áudio).
    pub fn pixels(&self) -> i64 {
        self.resolution
            .split_once('x')
            .and_then(|(w, h)| Some(w.parse::<i64>().ok()? * h.parse::<i64>().ok()?))
            .unwrap_or(0)
    }
}

/// Atributos de uma linha `#EXT-X-...:A=1,B="x,y"`.
pub fn parse_attributes(line: &str) -> Map<String, Value> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"([A-Z0-9-]+)=("[^"]*"|[^,]*)"#).unwrap());
    let rest = line.split_once(':').map(|x| x.1).unwrap_or("");
    re.captures_iter(rest)
        .map(|c| (c[1].to_string(), Value::String(c[2].trim_matches('"').to_string())))
        .collect()
}

/// Lista de qualidades de um master m3u8 (mesmo parser do playback.py).
pub fn parse_master(text: &str) -> Vec<Variant> {
    let mut names: Map<String, Value> = Map::new();
    let mut out = Vec::new();
    let text = text.replace('\r', "");
    let lines: Vec<&str> = text.split('\n').collect();
    let at = |a: &Map<String, Value>, k: &str| a.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
    for (i, line) in lines.iter().enumerate() {
        if line.starts_with("#EXT-X-MEDIA:") {
            let a = parse_attributes(line);
            names.insert(at(&a, "GROUP-ID"), json!(at(&a, "NAME")));
        } else if line.starts_with("#EXT-X-STREAM-INF:") && i + 1 < lines.len() {
            let a = parse_attributes(line);
            let group = at(&a, "VIDEO");
            out.push(Variant {
                name: names.get(&group).and_then(|v| v.as_str()).map(str::to_string).unwrap_or_else(|| group.clone()),
                group,
                resolution: at(&a, "RESOLUTION"),
                framerate: at(&a, "FRAME-RATE").parse().unwrap_or(0.0),
                bandwidth: at(&a, "BANDWIDTH").parse().unwrap_or(0),
                codecs: at(&a, "CODECS"),
                url: lines[i + 1].trim().to_string(),
            });
        }
    }
    out
}

/// Qualidades da live pelo playback_url (HLS do AWS IVS; o token expira: peça o canal de novo para reconectar).
pub fn variants(data: &Value) -> Res<Vec<Variant>> {
    let url = s(data, "playback_url");
    if url.is_empty() || !truthy(obj(data, "livestream").get("is_live")) {
        return Err("o canal está offline".into());
    }
    let r = client()
        .get(&url)
        .send()
        .map_err(|e| format!("o vídeo da Kick não respondeu ({})", net_err(&e)))?;
    let code = r.status().as_u16();
    if code != 200 {
        return Err(format!("o vídeo da Kick respondeu {code}"));
    }
    let text = r.text().map_err(|e| format!("o vídeo da Kick não respondeu ({})", net_err(&e)))?;
    let out = parse_master(&text);
    if out.is_empty() {
        return Err("a live não tem nenhuma qualidade disponível".into());
    }
    Ok(out)
}

// ------------------------------------------------------------------ seguidos (sessão do navegador)

/// `%XX` -> bytes, como `urllib.parse.unquote` (sequências inválidas ficam como estão).
fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Some(v) = std::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Aceita o valor do cookie ou a linha inteira de cookies ("a=1; session_token=...").
fn clean_session(raw: &str) -> String {
    let mut raw = raw.trim().trim_matches('"').trim_matches('\'').to_string();
    if let Some((_, rest)) = raw.split_once("session_token=") {
        raw = rest.split(';').next().unwrap_or("").to_string();
    }
    raw.trim().to_string()
}

/// Descreve o formato do valor (para o log) sem revelar o token.
fn session_shape(tok: &str) -> String {
    let dec = percent_decode(tok);
    let kind = if dec.starts_with("eyJpdiI6") { "criptografado" } else { "outro" };
    format!("tamanho {}, tem '|': {}, codificado: {}, tipo: {kind}", dec.chars().count(), dec.contains('|'), dec != tok)
}

type Headers = Vec<(&'static str, String)>;

/// Canais seguidos, pela sessão do navegador (session_token do kick.com como Bearer, igual o site) ou pelo
/// cabeçalho Cookie inteiro. Itens: login, name, avatar e `extra.known_offline`.
pub fn followed(session_token: &str) -> Res<Vec<Item>> {
    followed_pages(session_token, 20)
}

fn followed_pages(session_token: &str, max_pages: usize) -> Res<Vec<Item>> {
    let full = session_token.trim();
    let raw = clean_session(full);
    let dec = percent_decode(&raw);
    let whole_cookie = full.contains('=') && full.contains(';');
    // o site manda o cookie decodificado como Bearer; tenta também o valor cru e o cookie
    let mut tries: Vec<Headers> = vec![vec![("Authorization", format!("Bearer {dec}"))]];
    if raw != dec {
        tries.push(vec![("Authorization", format!("Bearer {raw}"))]);
    }
    tries.push(vec![("Authorization", format!("Bearer {dec}")), ("Cookie", format!("session_token={raw}"))]);
    if whole_cookie {
        // colou o cabeçalho Cookie inteiro (aba Rede do navegador)
        let mut xsrf = String::new();
        if let Some((_, rest)) = full.split_once("XSRF-TOKEN=") {
            xsrf = percent_decode(rest.split(';').next().unwrap_or(""));
        }
        let cookie = full.strip_prefix("Cookie:").unwrap_or(full).trim().to_string();
        let mut h: Headers = vec![("Cookie", cookie), ("Origin", SITE.to_string())];
        if !xsrf.is_empty() {
            h.push(("x-xsrf-token", xsrf));
        }
        tries.insert(0, h);
    }
    let url = format!("{SITE}/api/v2/channels/followed");
    let send = |h: &Headers, cursor: Option<&str>| {
        let mut req = client().get(&url);
        if let Some(c) = cursor {
            req = req.query(&[("cursor", c)]);
        }
        for (k, val) in h {
            req = req.header(*k, val.as_str());
        }
        req.send().map_err(|e| format!("Kick não respondeu ({})", net_err(&e)))
    };
    let mut found: Option<(Headers, String)> = None;
    for v in tries {
        let mut names: Vec<&str> = v.iter().map(|x| x.0).collect();
        names.sort_unstable();
        let has_origin = names.contains(&"Origin");
        let mut h = v;
        h.push(("Referer", format!("{SITE}/")));
        h.push(("x-app-platform", "web".into()));
        let r = send(&h, None)?;
        let code = r.status().as_u16();
        let text = r.text().unwrap_or_default();
        // a lista se renova a cada 2 min: no log normal só as falhas
        let level = if code == 200 { log::Level::Debug } else { log::Level::Info };
        log::log!(
            level,
            "seguidos da Kick: {url} com {} ({}) -> {code} {}",
            names.join("+"),
            if has_origin {
                format!("cabeçalho Cookie inteiro, {} cookies", full.matches('=').count())
            } else {
                session_shape(&raw)
            },
            text.chars().take(120).collect::<String>().replace('\n', " ")
        );
        if code == 200 {
            found = Some((h, text));
            break;
        }
        if code != 401 && code != 403 {
            return Err(format!("Kick respondeu {code} na lista de seguidos"));
        }
    }
    let Some((headers, first)) = found else {
        if whole_cookie {
            return Err("a Kick recusou os cookies (401): recarregue o kick.com logado e copie de novo \
                        o valor da linha Cookie da requisição session (de web.kick.com)"
                .into());
        }
        return Err("a Kick não aceitou esse valor (o session_token do painel Armazenamento vem criptografado). \
                    Use o cabeçalho Cookie: F12 → Rede → recarregue o kick.com → clique na requisição \
                    session (de web.kick.com) → Cabeçalhos da requisição → linha Cookie → copie só o valor"
            .into());
    };

    let invalid = || "Kick devolveu uma resposta inválida na lista de seguidos".to_string();
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut text = first;
    let mut cursor = String::new();
    for page in 0..max_pages {
        if page > 0 {
            let r = send(&headers, Some(&cursor))?;
            if r.status().as_u16() != 200 {
                break;
            }
            text = r.text().map_err(|_| invalid())?;
        }
        let data: Value = serde_json::from_str(&text).map_err(|_| invalid())?;
        let items: Vec<Value> = match &data {
            Value::Object(_) => data.get("channels").and_then(|x| x.as_array()).cloned().unwrap_or_default(),
            Value::Array(a) => a.clone(),
            _ => vec![],
        };
        if page == 0 {
            let shape = match &data {
                Value::Object(m) => format!("{:?}", m.keys().take(8).collect::<Vec<_>>()),
                Value::Array(_) => "list".into(),
                _ => "outro".into(),
            };
            let first = match items.first() {
                Some(Value::Object(m)) => {
                    let mut k: Vec<&String> = m.keys().collect();
                    k.sort();
                    format!("{:?}", k.into_iter().take(20).collect::<Vec<_>>())
                }
                _ => "nenhum".into(),
            };
            log::debug!("seguidos da Kick: formato {shape}; 1º item: {first}");
        }
        out.extend(parse_followed_items(&items, &mut seen));
        cursor = next_cursor(&data);
        if cursor.is_empty() || items.is_empty() {
            break;
        }
    }
    Ok(out)
}

fn next_cursor(data: &Value) -> String {
    let c = data.get("nextCursor").filter(|v| truthy(Some(v))).or_else(|| data.get("next_cursor"));
    match c {
        Some(Value::String(x)) => x.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

fn parse_followed_items(items: &[Value], seen: &mut std::collections::HashSet<String>) -> Vec<Item> {
    let mut out = Vec::new();
    for c in items {
        let slug = first_nonempty(&[s(c, "channel_slug"), s(c, "slug")]).to_lowercase();
        if slug.is_empty() || !seen.insert(slug.clone()) {
            continue;
        }
        let mut it = Item {
            platform: "kick".into(),
            name: first_nonempty(&[s(c, "user_username"), s(c, "username"), slug.clone()]),
            avatar: first_nonempty(&[s(c, "profile_picture"), s(c, "profile_pic")]),
            login: slug,
            ..Default::default()
        };
        // se a lista já diz que está offline, não precisa consultar o canal
        it.set_extra("known_offline", c.get("is_live") == Some(&Value::Bool(false)));
        out.push(it);
    }
    out
}

// ------------------------------------------------------------------ servidor do chat

/// Servidor do Pusher (tempo real) do chat.
#[derive(Clone, Debug, PartialEq)]
pub struct PusherServer {
    pub app_key: String,
    pub cluster: String,
}

impl PusherServer {
    /// A chave antiga, usada quando o site não informa outra.
    pub fn fallback() -> Self {
        PusherServer { app_key: FALLBACK_PUSHER.0.into(), cluster: FALLBACK_PUSHER.1.into() }
    }
    /// Endereço do WebSocket.
    pub fn ws_url(&self) -> String {
        format!(
            "wss://ws-{}.pusher.com/app/{}?protocol=7&client=js&version=8.4.0&flash=false",
            self.cluster, self.app_key
        )
    }
}

/// UUID v4 aleatório (o "client.id" que o site manda).
fn uuid4() -> String {
    let mut bytes = [0u8; 16];
    if getrandom::fill(&mut bytes).is_err() {
        bytes[..8].copy_from_slice(&rand_u64().to_le_bytes());
        bytes[8..].copy_from_slice(&rand_u64().to_le_bytes());
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let h: String = bytes.iter().map(|x| format!("{x:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..])
}

/// Pergunta ao site qual servidor de tempo real usar no chat (como o site faz); se não der, a chave antiga.
pub fn chat_connection(channel_id: &str) -> PusherServer {
    let body = json!({
        "client": {"id": uuid4(), "type": "web"},
        "capabilities": {"accepted_providers": [{"provider": "pusher"}]},
    });
    let r = client()
        .post(format!("{WEB}/v1/realtime/channels/{channel_id}/chat/connection"))
        .json(&body)
        .header("Origin", SITE)
        .header("Referer", format!("{SITE}/"))
        .send();
    match r {
        Ok(r) if r.status().as_u16() == 200 => match r.json::<Value>() {
            Ok(v) => {
                let data = obj(&v, "data");
                if let Some(p) = parse_connection(data) {
                    return p;
                }
                log::info!("conexão do chat: resposta sem pusher: {}", data.to_string().chars().take(300).collect::<String>());
            }
            Err(e) => log::info!("conexão do chat falhou: {e}"),
        },
        Ok(r) => log::info!("conexão do chat: {}", r.status().as_u16()),
        Err(e) => log::info!("conexão do chat falhou: {e}"),
    }
    PusherServer::fallback()
}

/// `{"connections": [{"provider": "pusher", "credentials": {"app_key", "cluster"}}], ...}`
fn parse_connection(data: &Value) -> Option<PusherServer> {
    let list = |k: &str| data.get(k).and_then(|x| x.as_array()).cloned().unwrap_or_default();
    let mut cands = list("connections");
    cands.extend(list("providers"));
    cands.push(data.clone());
    for p in &cands {
        let cred = obj(p, "credentials");
        let (key, cluster) = (s(cred, "app_key"), s(cred, "cluster"));
        if s(p, "provider") == "pusher" && !key.is_empty() && !cluster.is_empty() {
            return Some(PusherServer { app_key: key, cluster });
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn info_do_canal() {
        let d = json!({
            "id": 67262278, "user_id": 68422390, "slug": "Gaules",
            "playback_url": "https://x/master.m3u8",
            "chatroom": {"id": 66996767},
            "user": {"id": 68422390, "username": "Gaules", "profile_pic": "https://a/p.webp"},
            "livestream": {"is_live": true, "session_title": "Tribo", "viewer_count": 12345,
                           "categories": [{"id": 0, "name": "Counter-Strike 2"}]}
        });
        let it = channel_info(&d);
        assert_eq!(it.login, "gaules");
        assert_eq!(it.name, "Gaules");
        assert_eq!(it.user_id, "68422390");
        assert_eq!(it.extra_str("channelId"), "67262278");
        assert_eq!(it.extra_str("chatroomId"), "66996767");
        assert_eq!(it.title, "Tribo");
        assert_eq!(it.game, "Counter-Strike 2");
        assert_eq!(it.game_id, "0");
        assert_eq!(it.viewers, 12345);
        assert!(it.live);
        // offline: sem título/jogo/espectadores
        let it = channel_info(&json!({"slug": "abc", "livestream": null, "user": {}}));
        assert!(!it.live);
        assert_eq!(it.name, "abc");
        assert_eq!(it.title, "");
        assert_eq!(it.extra_str("chatroomId"), "");
        // serializa com as chaves do Palco
        let v = serde_json::to_value(channel_info(&d)).unwrap();
        assert_eq!(v["chatroomId"], "66996767");
        assert_eq!(v["userId"], "68422390");
    }

    #[test]
    fn lives_categorias_busca() {
        let d = json!({"data": {"livestreams": [{
            "title": "oi", "viewer_count": 10, "thumbnail": {"src": "https://t.jpg"},
            "channel": {"id": 5, "slug": "Fulano", "username": "Fulano", "profile_pic": "p"},
            "category": {"id": 15, "name": "Just Chatting"}}]}});
        let l = parse_top_streams(&d);
        assert_eq!(l.len(), 1);
        assert_eq!(l[0].login, "fulano");
        assert_eq!(l[0].thumb, "https://t.jpg");
        assert_eq!(l[0].game_id, "15");
        assert_eq!(l[0].extra_str("channelId"), "5");
        assert!(l[0].live);

        let c = parse_categories(&json!({"data": [{"id": 15, "name": "Just Chatting", "viewers": 99,
            "banner": {"url": "https://b.jpg"}}]}));
        assert_eq!((c[0].id.as_str(), c[0].art.as_str(), c[0].viewers), ("15", "https://b.jpg", 99));

        let r = parse_search(&json!({
            "channels": [
                {"slug": "a", "isLive": true, "user": {"username": "A", "profilePic": "pp"},
                 "livestream": {"session_title": "t", "viewer_count": 7}},
                {"slug": "b", "user": {"username": "B"}, "livestream": null}],
            "categories": [{"id": 1, "name": "Jogo", "banner": {"src": "s"}}]}));
        assert_eq!(r.channels[0].viewers, 7);
        assert_eq!(r.channels[0].avatar, "pp");
        assert_eq!(r.channels[0].kind, "channel");
        assert!(r.channels[1].extra.contains_key("viewersUnknown"));
        assert_eq!(r.categories[0].kind, "category");
        assert_eq!(r.categories[0].art, "s");
    }

    #[test]
    fn master_m3u8() {
        let m = "#EXTM3U\r\n\
#EXT-X-MEDIA:TYPE=VIDEO,GROUP-ID=\"1080p60\",NAME=\"1080p60\",AUTOSELECT=YES,DEFAULT=YES\r\n\
#EXT-X-STREAM-INF:BANDWIDTH=8492000,RESOLUTION=1920x1080,CODECS=\"avc1.64002A,mp4a.40.2\",VIDEO=\"1080p60\",FRAME-RATE=60.000\r\n\
https://x/1080p60.m3u8\r\n\
#EXT-X-MEDIA:TYPE=VIDEO,GROUP-ID=\"160p\",NAME=\"160p\"\n\
#EXT-X-STREAM-INF:BANDWIDTH=230000,RESOLUTION=284x160,CODECS=\"avc1.4D401F,mp4a.40.2\",VIDEO=\"160p\",FRAME-RATE=30.000\n\
https://x/160p.m3u8\n";
        let v = parse_master(m);
        assert_eq!(v.len(), 2);
        assert_eq!(v[0].group, "1080p60");
        assert_eq!(v[0].codecs, "avc1.64002A,mp4a.40.2");
        assert_eq!(v[0].framerate, 60.0);
        assert_eq!(v[0].bandwidth, 8492000);
        assert_eq!(v[0].pixels(), 1920 * 1080);
        assert_eq!(v[1].url, "https://x/160p.m3u8");
    }

    #[test]
    fn sessao_e_seguidos() {
        assert_eq!(clean_session(" \"abc%7Cdef\" "), "abc%7Cdef");
        assert_eq!(clean_session("a=1; session_token=XYZ; b=2"), "XYZ");
        assert_eq!(percent_decode("abc%7Cdef%zz%"), "abc|def%zz%");
        assert!(session_shape("eyJpdiI6x").contains("criptografado"));
        let mut seen = Default::default();
        let l = parse_followed_items(
            &[
                json!({"channel_slug": "Foo", "user_username": "Foo", "profile_picture": "p", "is_live": false}),
                json!({"slug": "foo"}),
                json!({"slug": "bar", "is_live": true}),
            ],
            &mut seen,
        );
        assert_eq!(l.len(), 2);
        assert_eq!(l[0].extra["known_offline"], true);
        assert_eq!(l[1].extra["known_offline"], false);
        assert_eq!(next_cursor(&json!({"nextCursor": null, "next_cursor": "9"})), "9");
    }

    #[test]
    fn conexao_do_chat() {
        let d = json!({"connections": [{"provider": "pusher", "credentials": {"app_key": "k", "cluster": "us2"}}]});
        assert_eq!(parse_connection(&d), Some(PusherServer { app_key: "k".into(), cluster: "us2".into() }));
        assert_eq!(parse_connection(&json!({"x": 1})), None);
        assert!(PusherServer::fallback().ws_url().starts_with("wss://ws-us2.pusher.com/app/32cbd69e4b950bf97679?protocol=7"));
        let u = uuid4();
        assert_eq!(u.len(), 36);
        assert_eq!(&u[14..15], "4");
    }

    #[test]
    #[ignore]
    fn rede_top_streams_categorias_canal() {
        let l = top_streams("", "pt").expect("top_streams");
        assert!(!l.is_empty(), "nenhuma live");
        eprintln!("top pt: {} lives; 1ª: {} ({} espectadores)", l.len(), l[0].login, l[0].viewers);
        let c = categories().expect("categories");
        assert!(!c.is_empty());
        eprintln!("categorias: {}; 1ª: {} ({})", c.len(), c[0].name, c[0].id);
        let l2 = top_streams(&c[0].id, "").expect("top_streams da categoria");
        eprintln!("na categoria {}: {} lives", c[0].name, l2.len());
        let d = channel(&l[0].login).expect("channel");
        let it = channel_info(&d);
        eprintln!("canal {}: live={} chatroom={} user={}", it.name, it.live, it.extra_str("chatroomId"), it.user_id);
        assert!(!it.extra_str("chatroomId").is_empty());
        if it.live {
            let v = variants(&d).expect("variants");
            eprintln!("qualidades: {:?}", v.iter().map(|x| x.name.as_str()).collect::<Vec<_>>());
        }
        let s = search("gaules").expect("search");
        eprintln!("busca: {} canais, {} categorias", s.channels.len(), s.categories.len());
        let p = chat_connection(&it.extra_str("channelId"));
        eprintln!("pusher: {p:?}");
        assert!(channel("este-canal-nao-existe-xyz-123").unwrap_err().contains("não encontrado"));
    }
}
