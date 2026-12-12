//! Obtém o HLS de uma live: token de reprodução via GQL (cliente web) + usher.
//!
//! A API oficial (Helix) não entrega a URL do vídeo; para isso todo player (navegador,
//! streamlink, etc.) usa o PlaybackAccessToken da GQL. Aqui usamos o mesmo pedido que o
//! script vaft do TwitchAdSolutions usa, sem login (anônimo).

use regex::Regex;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;
use telespec_core::config::Config;
use telespec_core::util::{BROWSER_UA, Res, err, rand_range, rand_string};

pub const GQL_URL: &str = "https://gql.twitch.tv/gql";
pub const GQL_CLIENT_ID: &str = "kimne78kx3ncx6brgo4mv6wki5h1ko";
pub const PAT_HASH: &str = "ed230aa1e33e07eebb8928504583da78a5173989fadfb1ac94be06a04f3cdbe9";
pub const USER_AGENT: &str = BROWSER_UA;

const ID_ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";

/// ID de dispositivo fixo entre execuções, como o cookie do navegador. A Twitch limita a
/// frequência de anúncios por dispositivo: após um anúncio, sessões novas vêm limpas.
fn load_device_id() -> String {
    let mut cfg = Config::load();
    let mut did = cfg.str("device_id");
    if did.chars().count() != 32 {
        did = rand_string(32, ID_ALPHABET);
        cfg.set("device_id", json!(did));
        cfg.save();
    }
    did
}

/// ID de dispositivo mandado à GQL (X-Device-Id). TELESPEC_FRESH_DEVICE=1 (depuração): ID novo
/// sem salvar, para simular a 1ª entrada.
pub fn device_id() -> &'static str {
    static ID: OnceLock<String> = OnceLock::new();
    ID.get_or_init(|| {
        if std::env::var_os("TELESPEC_FRESH_DEVICE").is_some_and(|v| !v.is_empty()) {
            rand_string(32, ID_ALPHABET)
        } else {
            load_device_id()
        }
    })
}

/// Cliente HTTP do vídeo (10 s, segue redirecionamentos), também usado pelo proxy anti-AD.
pub fn http() -> &'static reqwest::blocking::Client {
    static C: OnceLock<reqwest::blocking::Client> = OnceLock::new();
    C.get_or_init(|| {
        reqwest::blocking::Client::builder()
            .user_agent(USER_AGENT)
            .timeout(Duration::from_secs(10))
            .build()
            .expect("cliente HTTP")
    })
}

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
    /// Largura × altura (0 sem resolução).
    pub fn pixels(&self) -> i64 {
        let Some((w, h)) = self.resolution.split_once('x') else { return 0 };
        w.trim().parse::<i64>().unwrap_or(0) * h.trim().parse::<i64>().unwrap_or(0)
    }
}

// ---------------------------------------------------------------- login web (opcional)
// Cookie "auth-token" do twitch.tv. A GQL só aceita tokens do cliente web, por isso o token do
// app (Helix) não serve aqui. Com ele os tokens de vídeo saem como no navegador logado:
// reservas sem preroll, e sem anúncio nenhum para quem tem sub/Turbo.
static WEB_TOKEN: Mutex<String> = Mutex::new(String::new());
static WEB_TOKEN_INVALID: AtomicBool = AtomicBool::new(false);

/// Usa (ou, com "", deixa de usar) o token web nos pedidos de token de vídeo.
pub fn set_web_token(token: &str) {
    let mut t = token.trim();
    if t.len() >= 6 && t.is_char_boundary(6) && t[..6].eq_ignore_ascii_case("oauth ") {
        t = t[6..].trim();
    }
    *WEB_TOKEN.lock().unwrap() = t.to_string();
    WEB_TOKEN_INVALID.store(false, Ordering::SeqCst);
}

/// O token web atual ("" = anônimo).
pub fn web_token() -> String {
    WEB_TOKEN.lock().unwrap().clone()
}

/// A Twitch recusou o token web (401): os pedidos seguem anônimos até um set_web_token novo.
pub fn web_token_invalid() -> bool {
    WEB_TOKEN_INVALID.load(Ordering::SeqCst)
}

/// Retorna o login dono do token web, ou erro.
pub fn check_web_token(token: &str) -> Res<String> {
    let t = token.trim();
    let t = t.strip_prefix("OAuth ").unwrap_or(t);
    let t = t.strip_prefix("oauth ").unwrap_or(t).trim();
    let r = http()
        .post(GQL_URL)
        .json(&json!({"query": "{currentUser{login}}"}))
        .header("Client-ID", GQL_CLIENT_ID)
        .header("Authorization", format!("OAuth {t}"))
        .send()
        .map_err(err)?;
    if r.status().as_u16() == 401 {
        return Err("a Twitch recusou esse token (copie o valor do cookie auth-token de novo)".into());
    }
    let v: Value = raise_for_status(r)?.json().map_err(err)?;
    match v["data"]["currentUser"]["login"].as_str() {
        Some(u) if !u.is_empty() => Ok(u.to_string()),
        _ => Err("token sem usuário".into()),
    }
}

fn raise_for_status(r: reqwest::blocking::Response) -> Res<reqwest::blocking::Response> {
    let st = r.status();
    if st.is_success() {
        return Ok(r);
    }
    let mut u = r.url().clone();
    u.set_query(None);
    Err(format!("a Twitch respondeu {} em {u}", st.as_u16()))
}

/// Token de reprodução (value, signature) da live de `login` para o `player_type` dado.
pub fn access_token(login: &str, player_type: &str) -> Res<(String, String)> {
    let body = json!({
        "operationName": "PlaybackAccessToken",
        "variables": {
            "isLive": true,
            "login": login,
            "isVod": false,
            "vodID": "",
            "playerType": player_type,
            "platform": if player_type == "autoplay" { "android" } else { "web" },
        },
        "extensions": {"persistedQuery": {"version": 1, "sha256Hash": PAT_HASH}},
    });
    let send = |auth: Option<&str>| {
        let mut rq = http()
            .post(GQL_URL)
            .json(&body)
            .header("Client-ID", GQL_CLIENT_ID)
            .header("X-Device-Id", device_id());
        if let Some(t) = auth {
            rq = rq.header("Authorization", format!("OAuth {t}"));
        }
        rq.send().map_err(err)
    };
    let tok = web_token();
    let auth = (!tok.is_empty() && !web_token_invalid()).then_some(tok.as_str());
    let mut r = send(auth)?;
    if r.status().as_u16() == 401 && auth.is_some() {
        // token web expirou/revogado: segue anônimo e avisa a interface
        WEB_TOKEN_INVALID.store(true, Ordering::SeqCst);
        r = send(None)?;
    }
    let data: Value = raise_for_status(r)?.json().map_err(err)?;
    let t = &data["data"]["streamPlaybackAccessToken"];
    if !t.is_object() {
        return Err(format!("sem token de reprodução para {login}: {data}"));
    }
    Ok((t["value"].as_str().unwrap_or_default().into(), t["signature"].as_str().unwrap_or_default().into()))
}

/// Baixa a playlist mestre (lista de qualidades) de um canal.
pub fn master_playlist(login: &str, player_type: &str) -> Res<String> {
    let (token, sig) = access_token(login, player_type)?;
    let p = rand_range(0, 9_999_999).to_string();
    let params = [
        ("allow_source", "true"),
        ("allow_audio_only", "true"),
        ("fast_bread", "true"),
        ("playlist_include_framerate", "true"),
        ("player_backend", "mediaplayer"),
        ("supported_codecs", "h264"),
        ("cdm", "wv"),
        ("p", p.as_str()),
        ("player_version", "1.38.0"),
        ("sig", sig.as_str()),
        ("token", token.as_str()),
    ];
    let q = url::form_urlencoded::Serializer::new(String::new()).extend_pairs(params).finish();
    let url = format!("https://usher.ttvnw.net/api/channel/hls/{}.m3u8?{q}", login.to_lowercase());
    let r = http().get(&url).send().map_err(err)?;
    match r.status().as_u16() {
        404 => return Err(format!("{login} não está ao vivo")),
        403 => return Err(format!("acesso negado à live de {login} (talvez só para subs)")),
        _ => {}
    }
    raise_for_status(r)?.text().map_err(err)
}

/// Atributos de uma linha de tag HLS (`#TAG:A=1,B="x"`) → {A: 1, B: x}.
pub fn parse_attributes(line: &str) -> HashMap<String, String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"([A-Z0-9-]+)=("[^"]*"|[^,]*)"#).unwrap());
    let rest = line.split_once(':').map(|x| x.1).unwrap_or("");
    re.captures_iter(rest).map(|c| (c[1].to_string(), c[2].trim_matches('"').to_string())).collect()
}

/// Lista de qualidades de uma playlist mestre.
pub fn parse_master(text: &str) -> Vec<Variant> {
    let mut names: HashMap<String, String> = HashMap::new();
    let mut variants = Vec::new();
    let text = text.replace('\r', "");
    let lines: Vec<&str> = text.split('\n').collect();
    for (i, line) in lines.iter().enumerate() {
        if line.starts_with("#EXT-X-MEDIA:") {
            let a = parse_attributes(line);
            names.insert(a.get("GROUP-ID").cloned().unwrap_or_default(), a.get("NAME").cloned().unwrap_or_default());
        } else if line.starts_with("#EXT-X-STREAM-INF:") && i + 1 < lines.len() {
            let a = parse_attributes(line);
            let g = |k: &str| a.get(k).cloned().unwrap_or_default();
            let group = g("VIDEO");
            variants.push(Variant {
                name: names.get(&group).cloned().unwrap_or_else(|| group.clone()),
                resolution: g("RESOLUTION"),
                framerate: g("FRAME-RATE").parse().unwrap_or(0.0),
                bandwidth: g("BANDWIDTH").parse().unwrap_or(0),
                codecs: g("CODECS"),
                url: lines[i + 1].trim().to_string(),
                group,
            });
        }
    }
    variants
}

/// Acha no outro master a variante equivalente (mesmo grupo, senão a resolução mais próxima).
pub fn match_variant(variants: &[Variant], want: &Variant) -> Option<Variant> {
    if let Some(v) = variants.iter().find(|v| v.group == want.group) {
        return Some(v.clone());
    }
    if want.resolution.is_empty() {
        return variants.iter().find(|v| v.resolution.is_empty()).cloned();
    }
    let mut best: Option<(&Variant, i64, f64)> = None;
    for v in variants.iter().filter(|v| !v.resolution.is_empty()) {
        let (dp, df) = ((v.pixels() - want.pixels()).abs(), (v.framerate - want.framerate).abs());
        if best.is_none_or(|(_, bp, bf)| (dp, df) < (bp, bf)) {
            best = Some((v, dp, df));
        }
    }
    best.map(|b| b.0.clone())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub const MASTER: &str = "#EXTM3U\r\n\
#EXT-X-TWITCH-INFO:NODE=\"video-edge-1\",MANIFEST-NODE-TYPE=\"weaver_cluster\",SERVER-TIME=\"1700000000.00\"\r\n\
#EXT-X-MEDIA:TYPE=VIDEO,GROUP-ID=\"chunked\",NAME=\"1080p60 (source)\",AUTOSELECT=YES,DEFAULT=YES\r\n\
#EXT-X-STREAM-INF:BANDWIDTH=8000000,RESOLUTION=1920x1080,CODECS=\"avc1.64002A,mp4a.40.2\",VIDEO=\"chunked\",FRAME-RATE=60.000\r\n\
https://video-weaver.example/v1/playlist/AAA.m3u8\r\n\
#EXT-X-MEDIA:TYPE=VIDEO,GROUP-ID=\"720p60\",NAME=\"720p60\",AUTOSELECT=YES,DEFAULT=YES\r\n\
#EXT-X-STREAM-INF:BANDWIDTH=3422999,RESOLUTION=1280x720,CODECS=\"avc1.4D401F,mp4a.40.2\",VIDEO=\"720p60\",FRAME-RATE=60.000\r\n\
https://video-weaver.example/v1/playlist/BBB.m3u8\r\n\
#EXT-X-MEDIA:TYPE=VIDEO,GROUP-ID=\"360p30\",NAME=\"360p\",AUTOSELECT=YES,DEFAULT=YES\r\n\
#EXT-X-STREAM-INF:BANDWIDTH=630000,RESOLUTION=640x360,CODECS=\"avc1.4D401E,mp4a.40.2\",VIDEO=\"360p30\",FRAME-RATE=30.000\r\n\
https://video-weaver.example/v1/playlist/CCC.m3u8\r\n\
#EXT-X-MEDIA:TYPE=VIDEO,GROUP-ID=\"audio_only\",NAME=\"audio_only\",AUTOSELECT=NO,DEFAULT=NO\r\n\
#EXT-X-STREAM-INF:BANDWIDTH=160000,CODECS=\"mp4a.40.2\",VIDEO=\"audio_only\"\r\n\
https://video-weaver.example/v1/playlist/DDD.m3u8\r\n";

    #[test]
    fn atributos() {
        let a = parse_attributes(r#"#EXT-X-STREAM-INF:BANDWIDTH=630000,CODECS="avc1.4D401E,mp4a.40.2",VIDEO="360p30""#);
        assert_eq!(a["BANDWIDTH"], "630000");
        assert_eq!(a["CODECS"], "avc1.4D401E,mp4a.40.2");
        assert_eq!(a["VIDEO"], "360p30");
    }

    #[test]
    fn master() {
        let v = parse_master(MASTER);
        assert_eq!(v.len(), 4);
        assert_eq!(v[0].group, "chunked");
        assert_eq!(v[0].name, "1080p60 (source)");
        assert_eq!(v[0].resolution, "1920x1080");
        assert_eq!(v[0].framerate, 60.0);
        assert_eq!(v[0].bandwidth, 8_000_000);
        assert_eq!(v[0].codecs, "avc1.64002A,mp4a.40.2");
        assert_eq!(v[0].url, "https://video-weaver.example/v1/playlist/AAA.m3u8");
        assert_eq!(v[0].pixels(), 1920 * 1080);
        assert_eq!(v[2].name, "360p");
        assert_eq!(v[3].group, "audio_only");
        assert_eq!(v[3].pixels(), 0);
    }

    #[test]
    fn variante_equivalente() {
        let v = parse_master(MASTER);
        // mesmo grupo
        assert_eq!(match_variant(&v, &v[1]).unwrap().url, v[1].url);
        // grupo diferente: resolução mais próxima
        let want = Variant { group: "480p30".into(), resolution: "852x480".into(), framerate: 30.0, ..Default::default() };
        assert_eq!(match_variant(&v, &want).unwrap().group, "360p30");
        // só áudio
        let audio = Variant { group: "x".into(), ..Default::default() };
        assert_eq!(match_variant(&v, &audio).unwrap().group, "audio_only");
        assert!(match_variant(&[], &want).is_none());
    }

    #[test]
    fn token_web() {
        set_web_token("  OAuth abc ");
        assert_eq!(web_token(), "abc");
        assert!(!web_token_invalid());
        set_web_token("");
        assert_eq!(web_token(), "");
    }

    /// Canal ao vivo qualquer (pela GQL).
    pub fn live_login() -> String {
        let r: Value = http()
            .post(GQL_URL)
            .header("Client-ID", GQL_CLIENT_ID)
            .json(&json!({"query": "query{streams(first:3){edges{node{broadcaster{login}}}}}"}))
            .send()
            .unwrap()
            .json()
            .unwrap();
        r["data"]["streams"]["edges"][0]["node"]["broadcaster"]["login"].as_str().unwrap().to_string()
    }

    #[test]
    #[ignore]
    fn master_ao_vivo() {
        // SAFETY: teste isolado; não grava o config.json do usuário
        unsafe { std::env::set_var("TELESPEC_FRESH_DEVICE", "1") };
        let login = live_login();
        let text = master_playlist(&login, "popout").unwrap();
        let v = parse_master(&text);
        println!("{login}: {:?}", v.iter().map(|x| &x.name).collect::<Vec<_>>());
        assert!(!v.is_empty());
        assert!(v.iter().all(|x| x.url.starts_with("https://")));
        let media = http().get(&v[0].url).send().unwrap().text().unwrap();
        let (_, segs) = crate::adproxy::parse_media(&media);
        assert!(!segs.is_empty());
    }
}
