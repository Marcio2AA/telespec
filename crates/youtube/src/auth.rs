//! Conta do YouTube: inscrições, inscrever-se/cancelar e enviar mensagens no chat.
//!
//! Dois jeitos, e o usuário pode usar os dois:
//!
//! 1. **Conta Google pelo app do próprio usuário (OAuth, API oficial).** Cada pessoa cria um
//!    Client ID grátis no Google Cloud (tipo "App para computador") e cola aqui; a cota diária
//!    (10 mil unidades) é só dela. O login é no navegador padrão (o Google bloqueia login em
//!    janela embutida) e volta sozinho para um servidor local em 127.0.0.1. Custos: lista de
//!    inscrições 1 unidade a cada 50 canais; inscrever/cancelar 50; mensagem no chat 20.
//! 2. **Sessão do navegador.** Os cookies do youtube.com logado no navegador padrão
//!    (lidos pelo app, ver `YouTubeWeb::set_cookie_source`), usados na mesma API interna do
//!    site, assinados com SAPISIDHASH. Não gasta cota nem precisa de Client ID; vale enquanto a
//!    sessão do navegador valer.
//!
//! Tokens e cookies ficam só neste PC (<config>/youtube_*.json, permissão 600).

use crate::api::{SITE, UA, WEB_VERSION, best_thumb, first, merge, net_kind, text, truthy, vs, walk};
use base64::Engine;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha1::{Digest, Sha1};
use sha2::Sha256;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;
use telespec_core::config;
use telespec_core::util::{Res, now};
use telespec_core::Item;

const AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const REVOKE_URL: &str = "https://oauth2.googleapis.com/revoke";
const API: &str = "https://www.googleapis.com/youtube/v3";
const SCOPE: &str = "https://www.googleapis.com/auth/youtube";
const LOGIN_TIMEOUT: f64 = 300.0;

/// Client ID + Secret do usuário
pub const APP_FILE: &str = "youtube_app.json";
pub const TOKENS_FILE: &str = "youtube_tokens.json";
/// cookies do youtube.com (sessão do navegador)
pub const WEB_FILE: &str = "youtube_web.json";

/// o Google deixa até 10 contas logadas ao mesmo tempo no navegador
pub const MAX_ACCOUNTS: i64 = 10;
/// cookies de login do Google usados pelo youtube.com
pub const WEB_COOKIES: [&str; 16] = [
    "SID", "HSID", "SSID", "APISID", "SAPISID", "__Secure-1PSID", "__Secure-3PSID", "__Secure-1PAPISID",
    "__Secure-3PAPISID", "__Secure-1PSIDTS", "__Secure-3PSIDTS", "__Secure-1PSIDCC", "__Secure-3PSIDCC", "SIDCC",
    "LOGIN_INFO", "PREF",
];

const PAGE: &str = r#"<!doctype html><meta charset="utf-8"><title>TeleSpec</title>
<body style="background:#0e0e10;color:#efeff1;font:16px sans-serif;display:grid;place-items:center;height:90vh">
<div style="text-align:center"><h2>{title}</h2><p>{text}</p></div>"#;

/// Quem está logado (OAuth: id, name, avatar; sessão do navegador: name, avatar).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct User {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub id: String,
    pub name: String,
    pub avatar: String,
}

fn save_or_remove(name: &str, data: &Map<String, Value>) {
    if data.is_empty() {
        config::remove(name);
    } else {
        config::save(name, &Value::Object(data.clone()));
    }
}

fn map_str(m: &Map<String, Value>, k: &str) -> String {
    vs(m.get(k).unwrap_or(&Value::Null))
}

fn random_bytes(n: usize) -> Vec<u8> {
    use std::io::Read;
    let mut buf = vec![0u8; n];
    if std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut buf)).is_err() {
        for b in buf.iter_mut() {
            *b = telespec_core::util::rand_u64() as u8;
        }
    }
    buf
}

/// Como o secrets.token_urlsafe do Python.
fn token_urlsafe(n: usize) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(random_bytes(n))
}

fn plain_client() -> reqwest::blocking::Client {
    reqwest::blocking::Client::builder().timeout(Duration::from_secs(15)).build().expect("cliente HTTP")
}

/// Resposta já lida da API oficial.
pub struct ApiResp {
    pub status: u16,
    pub body: String,
}

impl ApiResp {
    pub fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or(Value::Null)
    }
}

// ================================================================ OAuth (app do usuário)

struct AuthState {
    /// {"client_id", "client_secret"}
    app: Map<String, Value>,
    /// access/refresh/expires_at + user
    tokens: Map<String, Value>,
}

/// Conta Google pelo app (Client ID) do próprio usuário: API oficial do YouTube.
pub struct YouTubeAuth {
    http: reqwest::blocking::Client,
    st: Mutex<AuthState>,
    chat_ids: Mutex<HashMap<String, String>>,
}

impl YouTubeAuth {
    /// Lê o app e os tokens salvos.
    pub fn new() -> Arc<Self> {
        Arc::new(YouTubeAuth {
            http: plain_client(),
            st: Mutex::new(AuthState { app: config::load(APP_FILE), tokens: config::load(TOKENS_FILE) }),
            chat_ids: Mutex::new(HashMap::new()),
        })
    }

    /// Tem Client ID e Secret.
    pub fn has_app(&self) -> bool {
        let s = self.st.lock().unwrap();
        !map_str(&s.app, "client_id").is_empty() && !map_str(&s.app, "client_secret").is_empty()
    }

    /// Client ID salvo.
    pub fn client_id(&self) -> String {
        map_str(&self.st.lock().unwrap().app, "client_id")
    }

    /// Client Secret salvo.
    pub fn client_secret(&self) -> String {
        map_str(&self.st.lock().unwrap().app, "client_secret")
    }

    /// Entrou (tem refresh_token).
    pub fn logged_in(&self) -> bool {
        !self.refresh_token().is_empty()
    }

    /// Refresh token atual ("" = não entrou).
    pub fn refresh_token(&self) -> String {
        map_str(&self.st.lock().unwrap().tokens, "refresh_token")
    }

    /// Usuário da conta (vazio se não entrou).
    pub fn user(&self) -> User {
        self.st.lock().unwrap().tokens.get("user").and_then(|u| serde_json::from_value(u.clone()).ok()).unwrap_or_default()
    }

    /// Troca o app (Client ID/Secret); outro Client ID desfaz o login.
    pub fn set_app(&self, client_id: &str, client_secret: &str) {
        let (client_id, client_secret) = (client_id.trim(), client_secret.trim());
        if client_id != self.client_id() {
            self.logout(true); // tokens de outro app não renovam com este
        }
        let mut s = self.st.lock().unwrap();
        s.app = if client_id.is_empty() {
            Map::new()
        } else {
            json!({"client_id": client_id, "client_secret": client_secret}).as_object().cloned().unwrap_or_default()
        };
        save_or_remove(APP_FILE, &s.app);
    }

    // ---------- login

    /// Login no navegador (PKCE + servidor local); devolve o usuário. `open_url` abre o link.
    pub fn login(&self, cancelled: &dyn Fn() -> bool, open_url: Option<&dyn Fn(&str)>) -> Res<User> {
        if !self.has_app() {
            return Err("informe o Client ID e o Client Secret do seu app do Google".into());
        }
        let verifier = token_urlsafe(64);
        let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let state = token_urlsafe(24);
        // porta livre qualquer (o Google aceita)
        let srv = tiny_http::Server::http("127.0.0.1:0").map_err(|e| format!("não deu para abrir o servidor local do login: {e}"))?;
        let port = srv.server_addr().to_ip().map(|a| a.port()).unwrap_or(0);
        let redirect = format!("http://127.0.0.1:{port}");
        let url = format!(
            "{AUTH_URL}?{}",
            url::form_urlencoded::Serializer::new(String::new())
                .append_pair("client_id", &self.client_id())
                .append_pair("redirect_uri", &redirect)
                .append_pair("response_type", "code")
                .append_pair("scope", SCOPE)
                .append_pair("code_challenge", &challenge)
                .append_pair("code_challenge_method", "S256")
                .append_pair("state", &state)
                .append_pair("access_type", "offline")
                .append_pair("prompt", "select_account consent")
                .finish()
        );
        if let Some(f) = open_url {
            f(&url);
        }
        let start = now();
        let result: HashMap<String, String> = loop {
            if cancelled() {
                return Err("login cancelado".into());
            }
            if now() - start > LOGIN_TIMEOUT {
                return Err("o login não foi confirmado a tempo".into());
            }
            let Ok(Some(req)) = srv.recv_timeout(Duration::from_millis(500)) else { continue };
            let u = req.url().to_string();
            let query = u.split_once('?').map(|x| x.1).unwrap_or("");
            let q: HashMap<String, String> =
                url::form_urlencoded::parse(query.as_bytes()).map(|(k, v)| (k.into_owned(), v.into_owned())).collect();
            if !q.contains_key("code") && !q.contains_key("error") {
                let _ = req.respond(tiny_http::Response::empty(404));
                continue;
            }
            let ok = q.contains_key("code");
            let err = q.get("error_description").or(q.get("error")).filter(|s| !s.is_empty()).cloned().unwrap_or("?".into());
            let body = PAGE
                .replace("{title}", if ok { "Pronto!" } else { "Não deu certo" })
                .replace(
                    "{text}",
                    &if ok {
                        "Conta do YouTube conectada. Pode fechar esta aba e voltar ao TeleSpec.".to_string()
                    } else {
                        format!("O Google não autorizou: {}", html_escape::encode_text(&err))
                    },
                );
            let h = tiny_http::Header::from_bytes("Content-Type", "text/html; charset=utf-8").unwrap();
            let _ = req.respond(tiny_http::Response::from_string(body).with_header(h));
            break q;
        };
        drop(srv);
        if result.get("state") != Some(&state) {
            return Err("resposta de login inválida (state diferente)".into());
        }
        let Some(code) = result.get("code") else {
            return Err(format!("o Google não autorizou: {}", result.get("error").cloned().unwrap_or("?".into())));
        };
        self.token(&[
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", &redirect),
            ("code_verifier", &verifier),
        ])?;
        self.fetch_user()
    }

    fn token(&self, data: &[(&str, &str)]) -> Res<()> {
        let (cid, secret) = (self.client_id(), self.client_secret());
        let mut form: Vec<(&str, &str)> = data.to_vec();
        form.push(("client_id", &cid));
        form.push(("client_secret", &secret));
        let refresh = data.iter().any(|(k, v)| *k == "grant_type" && *v == "refresh_token");
        let r = self.http.post(TOKEN_URL).form(&form).send().map_err(|e| format!("o Google não respondeu ({})", net_kind(&e)))?;
        let status = r.status().as_u16();
        let body = r.text().unwrap_or_default();
        if status != 200 {
            log::info!("token: {status} {}", body.chars().take(300).collect::<String>());
            if refresh {
                self.logout(false);
                return Err("o login do YouTube expirou; entre de novo".into());
            }
            return Err(format!("o Google recusou o login ({status}); confira o Client ID e o Secret"));
        }
        let tok: Value = serde_json::from_str(&body).map_err(|_| "o Google devolveu uma resposta inválida".to_string())?;
        let mut s = self.st.lock().unwrap();
        let rt = {
            let new = vs(&tok["refresh_token"]);
            if new.is_empty() { map_str(&s.tokens, "refresh_token") } else { new }
        };
        let exp = tok["expires_in"].as_f64().filter(|x| *x != 0.0).unwrap_or(3600.0);
        s.tokens.insert("access_token".into(), tok["access_token"].clone());
        s.tokens.insert("refresh_token".into(), json!(rt));
        s.tokens.insert("expires_at".into(), json!(now() + exp - 60.0));
        save_or_remove(TOKENS_FILE, &s.tokens);
        Ok(())
    }

    /// Token de acesso válido (renova se expirou).
    pub fn access_token(&self) -> Res<String> {
        if !self.logged_in() {
            return Err("entre com a conta do YouTube".into());
        }
        let (exp, rt) = {
            let s = self.st.lock().unwrap();
            (s.tokens.get("expires_at").and_then(|v| v.as_f64()).unwrap_or(0.0), map_str(&s.tokens, "refresh_token"))
        };
        if now() >= exp {
            self.token(&[("grant_type", "refresh_token"), ("refresh_token", &rt)])?;
        }
        Ok(map_str(&self.st.lock().unwrap().tokens, "access_token"))
    }

    /// Pedido à API oficial (com 1 nova tentativa se o token for recusado).
    pub fn api(&self, method: reqwest::Method, path: &str, query: &[(&str, &str)], body: Option<&Value>) -> Res<ApiResp> {
        let mut resp = None;
        for attempt in 0..2 {
            let mut req = self
                .http
                .request(method.clone(), format!("{API}{path}"))
                .query(query)
                .header("Authorization", format!("Bearer {}", self.access_token()?));
            if let Some(b) = body {
                req = req.json(b);
            }
            let r = req.send().map_err(|e| format!("o YouTube não respondeu ({})", net_kind(&e)))?;
            let status = r.status().as_u16();
            let text = r.text().unwrap_or_default();
            if status == 401 && attempt == 0 {
                self.st.lock().unwrap().tokens.insert("expires_at".into(), json!(0));
                continue;
            }
            resp = Some(ApiResp { status, body: text });
            break;
        }
        let r = resp.ok_or("o YouTube recusou o login")?;
        if r.status == 403 {
            let reason = vs(&r.json()["error"]["errors"][0]["reason"]);
            if reason == "quotaExceeded" || reason == "dailyLimitExceeded" {
                return Err("a cota diária do seu app do Google acabou (volta à meia-noite do Pacífico). Use a sessão do navegador enquanto isso.".into());
            }
            if reason == "accessNotConfigured" {
                return Err("ative a “YouTube Data API v3” no seu projeto do Google Cloud".into());
            }
        }
        Ok(r)
    }

    /// Lê o canal da conta (nome e foto) e guarda.
    pub fn fetch_user(&self) -> Res<User> {
        let r = self.api(reqwest::Method::GET, "/channels", &[("part", "snippet"), ("mine", "true")], None)?;
        if r.status != 200 {
            return Err(format!("não deu para ler sua conta do YouTube ({})", r.status));
        }
        let j = r.json();
        let it = &j["items"][0];
        let sn = &it["snippet"];
        let name = vs(&sn["title"]);
        let thumbs: Vec<Value> = sn["thumbnails"].as_object().map(|m| m.values().cloned().collect()).unwrap_or_default();
        let user = User {
            id: vs(&it["id"]),
            name: if name.is_empty() { "Conta do YouTube".into() } else { name },
            avatar: best_thumb(&Value::Array(thumbs)),
        };
        let mut s = self.st.lock().unwrap();
        s.tokens.insert("user".into(), serde_json::to_value(&user).unwrap_or_default());
        save_or_remove(TOKENS_FILE, &s.tokens);
        Ok(user)
    }

    /// Sai (e, com revoke, desfaz a autorização no Google).
    pub fn logout(&self, revoke: bool) {
        let tok = self.refresh_token();
        {
            let mut s = self.st.lock().unwrap();
            s.tokens = Map::new();
            save_or_remove(TOKENS_FILE, &s.tokens);
        }
        if revoke && !tok.is_empty() {
            self.revoke(&tok);
        }
    }

    /// Desfaz a autorização no Google (some de myaccount.google.com/permissions).
    pub fn revoke(&self, token: &str) {
        let _ = self.http.post(REVOKE_URL).form(&[("token", token)]).send();
    }

    // ---------- inscrições

    /// Inscrições da conta (até 2000), com subId em `extra`.
    pub fn subscriptions(&self) -> Res<Vec<Item>> {
        let mut out = Vec::new();
        let mut page = String::new();
        for _ in 0..40 {
            let mut q = vec![("part", "snippet"), ("mine", "true"), ("maxResults", "50"), ("order", "alphabetical")];
            if !page.is_empty() {
                q.push(("pageToken", &page));
            }
            let r = self.api(reqwest::Method::GET, "/subscriptions", &q, None)?;
            if r.status != 200 {
                return Err(format!("o YouTube recusou a lista de inscrições ({})", r.status));
            }
            let d = r.json();
            for it in d["items"].as_array().into_iter().flatten() {
                let sn = &it["snippet"];
                let cid = vs(&sn["resourceId"]["channelId"]);
                if cid.is_empty() {
                    continue;
                }
                let thumbs: Vec<Value> = sn["thumbnails"].as_object().map(|m| m.values().cloned().collect()).unwrap_or_default();
                let mut item = Item { login: cid, name: vs(&sn["title"]), avatar: best_thumb(&Value::Array(thumbs)), ..Default::default() };
                item.set_extra("subId", vs(&it["id"]));
                out.push(item);
            }
            page = vs(&d["nextPageToken"]);
            if page.is_empty() {
                break;
            }
        }
        Ok(out)
    }

    /// Inscreve-se; devolve o id da inscrição ("" se já era inscrito).
    pub fn subscribe(&self, channel_id: &str) -> Res<String> {
        let body = json!({"snippet": {"resourceId": {"kind": "youtube#channel", "channelId": channel_id}}});
        let r = self.api(reqwest::Method::POST, "/subscriptions", &[("part", "snippet")], Some(&body))?;
        if r.status == 200 || r.status == 201 {
            return Ok(vs(&r.json()["id"]));
        }
        if r.status == 400 && r.body.contains("subscriptionDuplicate") {
            return Ok(String::new());
        }
        Err(format!("o YouTube recusou a inscrição ({})", r.status))
    }

    /// Cancela a inscrição (pelo id da inscrição).
    pub fn unsubscribe(&self, sub_id: &str) -> Res<()> {
        let r = self.api(reqwest::Method::DELETE, "/subscriptions", &[("id", sub_id)], None)?;
        if ![200, 204, 404].contains(&r.status) {
            return Err(format!("o YouTube recusou cancelar a inscrição ({})", r.status));
        }
        Ok(())
    }

    // ---------- gostei / não gostei

    /// "like", "dislike" ou "none".
    pub fn get_rating(&self, video_id: &str) -> Res<String> {
        let r = self.api(reqwest::Method::GET, "/videos/getRating", &[("id", video_id)], None)?;
        if r.status != 200 {
            return Err(format!("o YouTube não informou sua avaliação ({})", r.status));
        }
        let v = vs(&r.json()["items"][0]["rating"]);
        Ok(if v.is_empty() { "none".into() } else { v })
    }

    /// Avalia o vídeo: "like", "dislike" ou "none".
    pub fn rate(&self, video_id: &str, rating: &str) -> Res<()> {
        let r = self.api(reqwest::Method::POST, "/videos/rate", &[("id", video_id), ("rating", rating)], None)?;
        if r.status != 200 && r.status != 204 {
            return Err(format!("o YouTube recusou a avaliação ({})", r.status));
        }
        Ok(())
    }

    // ---------- chat

    /// Envia mensagem no chat da live (API oficial: 20 unidades da cota).
    pub fn send_chat(&self, video_id: &str, message: &str) -> Res<()> {
        let cached = self.chat_ids.lock().unwrap().get(video_id).cloned();
        let chat_id = match cached {
            Some(c) => c,
            None => {
                let r = self.api(reqwest::Method::GET, "/videos", &[("part", "liveStreamingDetails"), ("id", video_id)], None)?;
                let c = if r.status == 200 { vs(&r.json()["items"][0]["liveStreamingDetails"]["activeLiveChatId"]) } else { String::new() };
                if c.is_empty() {
                    return Err("esta live não tem chat aberto".into());
                }
                self.chat_ids.lock().unwrap().insert(video_id.to_string(), c.clone());
                c
            }
        };
        let body = json!({"snippet": {"liveChatId": chat_id, "type": "textMessageEvent",
                                      "textMessageDetails": {"messageText": message}}});
        let r = self.api(reqwest::Method::POST, "/liveChat/messages", &[("part", "snippet")], Some(&body))?;
        if r.status != 200 && r.status != 201 {
            let msg = vs(&r.json()["error"]["message"]);
            return Err(format!("o YouTube recusou a mensagem ({}{})", r.status, if msg.is_empty() { String::new() } else { format!(": {msg}") }));
        }
        Ok(())
    }
}

// ================================================================ sessão do navegador

/// Um canal de uma conta Google (o pessoal ou um de marca).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Channel {
    pub name: String,
    pub handle: String,
    pub avatar: String,
    /// "" = canal principal
    pub page_id: String,
    pub authuser: i64,
    pub has_channel: bool,
    pub selected: bool,
}

/// Uma conta Google logada no navegador, com os seus canais.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Account {
    pub authuser: i64,
    pub name: String,
    pub email: String,
    pub channels: Vec<Channel>,
}

#[derive(Default)]
struct WebState {
    cookies: BTreeMap<String, String>,
    user: User,
    /// canal escolhido entre os da conta Google (contas de marca); "" = o canal principal
    page_id: String,
    /// conta Google entre as logadas no navegador: os cookies são os mesmos para todas,
    /// quem escolhe é o índice "authuser" (0 = a primeira); o e-mail serve para achar a
    /// conta de novo se a ordem mudar (sair de uma conta no navegador renumera as outras)
    authuser: i64,
    email: String,
}

/// Fonte dos cookies do youtube.com no navegador padrão (o app liga ao leitor de cookies).
pub type CookieSource = Box<dyn Fn() -> Res<BTreeMap<String, String>> + Send + Sync>;

/// A API interna do youtube.com com os cookies da sessão do navegador.
pub struct YouTubeWeb {
    http: reqwest::blocking::Client,
    st: Mutex<WebState>,
    refresh_lock: Mutex<f64>,
    source: Mutex<Option<CookieSource>>,
}

fn filter_cookies(c: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    c.iter().filter(|(k, _)| WEB_COOKIES.contains(&k.as_str())).map(|(k, v)| (k.clone(), v.clone())).collect()
}

impl YouTubeWeb {
    /// Lê a sessão salva.
    pub fn new() -> Arc<Self> {
        let d = config::load(WEB_FILE);
        let cookies: BTreeMap<String, String> = d
            .get("cookies")
            .and_then(|c| c.as_object())
            .map(|m| m.iter().map(|(k, v)| (k.clone(), vs(v))).collect())
            .unwrap_or_default();
        let st = WebState {
            cookies,
            user: d.get("user").and_then(|u| serde_json::from_value(u.clone()).ok()).unwrap_or_default(),
            page_id: map_str(&d, "page_id"),
            authuser: d.get("authuser").and_then(|v| v.as_i64()).unwrap_or(0),
            email: map_str(&d, "email"),
        };
        let mut h = reqwest::header::HeaderMap::new();
        h.insert("Accept-Language", "pt-BR,pt;q=0.9".parse().unwrap());
        Arc::new(YouTubeWeb {
            http: reqwest::blocking::Client::builder()
                .user_agent(UA)
                .default_headers(h)
                .timeout(Duration::from_secs(15))
                .build()
                .expect("cliente HTTP"),
            st: Mutex::new(st),
            refresh_lock: Mutex::new(0.0),
            source: Mutex::new(None),
        })
    }

    /// Liga a leitura dos cookies do navegador (usada para renovar a sessão sozinha).
    pub fn set_cookie_source(&self, f: CookieSource) {
        *self.source.lock().unwrap() = Some(f);
    }

    /// Tem cookies de login.
    pub fn active(&self) -> bool {
        let s = self.st.lock().unwrap();
        s.cookies.get("SAPISID").is_some_and(|v| !v.is_empty()) || s.cookies.get("__Secure-3PAPISID").is_some_and(|v| !v.is_empty())
    }

    /// Cookies atuais.
    pub fn cookies(&self) -> BTreeMap<String, String> {
        self.st.lock().unwrap().cookies.clone()
    }

    /// Troca os cookies sem filtrar nem salvar (para conferir antes; ver `check`).
    pub fn set_cookies_unsaved(&self, cookies: BTreeMap<String, String>) {
        self.st.lock().unwrap().cookies = cookies;
    }

    /// Usuário da sessão.
    pub fn user(&self) -> User {
        self.st.lock().unwrap().user.clone()
    }

    /// Canal de marca escolhido ("" = principal).
    pub fn page_id(&self) -> String {
        self.st.lock().unwrap().page_id.clone()
    }

    /// Conta Google escolhida (índice authuser).
    pub fn authuser(&self) -> i64 {
        self.st.lock().unwrap().authuser
    }

    /// E-mail da conta escolhida.
    pub fn email(&self) -> String {
        self.st.lock().unwrap().email.clone()
    }

    /// Guarda os cookies (só os de login) e, se dado, o usuário.
    pub fn set_cookies(&self, cookies: &BTreeMap<String, String>, user: Option<User>) {
        let mut s = self.st.lock().unwrap();
        s.cookies = filter_cookies(cookies);
        if let Some(u) = user {
            s.user = u;
        }
        Self::persist(&s);
    }

    fn persist(s: &WebState) {
        if s.cookies.is_empty() {
            config::remove(WEB_FILE);
            return;
        }
        config::save(
            WEB_FILE,
            &json!({"cookies": s.cookies, "user": s.user, "page_id": s.page_id, "authuser": s.authuser, "email": s.email}),
        );
    }

    /// Esquece a sessão.
    pub fn clear(&self) {
        *self.st.lock().unwrap() = WebState::default();
        config::remove(WEB_FILE);
    }

    fn headers(&self, authuser: Option<i64>, page_id: Option<&str>) -> Vec<(String, String)> {
        let s = self.st.lock().unwrap();
        let authuser = authuser.unwrap_or(s.authuser);
        let page_id = page_id.map(str::to_string).unwrap_or_else(|| s.page_id.clone());
        let ts = now() as i64;
        let origin = SITE;
        let get = |k: &str| s.cookies.get(k).filter(|v| !v.is_empty()).cloned();
        let sapisid = get("SAPISID").or_else(|| get("__Secure-3PAPISID"));
        let mut auth = Vec::new();
        for (prefix, val) in
            [("SAPISIDHASH", sapisid), ("SAPISID1PHASH", get("__Secure-1PAPISID")), ("SAPISID3PHASH", get("__Secure-3PAPISID"))]
        {
            if let Some(val) = val {
                let h = hex::encode(Sha1::digest(format!("{ts} {val} {origin}").as_bytes()));
                auth.push(format!("{prefix} {ts}_{h}"));
            }
        }
        let cookie = s.cookies.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("; ");
        let mut h = vec![
            ("Cookie".to_string(), cookie),
            ("Authorization".into(), auth.join(" ")),
            ("X-Origin".into(), origin.into()),
            ("Origin".into(), origin.into()),
            ("Referer".into(), format!("{origin}/")),
            ("X-Goog-AuthUser".into(), authuser.to_string()),
            ("X-Youtube-Client-Name".into(), "1".into()),
            ("X-Youtube-Client-Version".into(), WEB_VERSION.into()),
        ];
        if !page_id.is_empty() {
            // age como o canal de marca escolhido (como "Mudar de conta" no site)
            h.push(("X-Goog-PageId".into(), page_id));
        }
        h
    }

    /// Relê os cookies do youtube.com no navegador padrão (o Google troca o SID de vez em
    /// quando e a cópia salva para de valer). true se vieram cookies diferentes. No máx. 1 vez
    /// por minuto.
    pub fn refresh_from_browser(&self) -> bool {
        let mut at = self.refresh_lock.lock().unwrap();
        if now() - *at < 60.0 {
            return false;
        }
        *at = now();
        let got = match self.source.lock().unwrap().as_ref() {
            Some(f) => f(),
            None => Err("leitor de cookies não ligado".into()),
        };
        let yt = match got {
            Ok(c) => c,
            Err(e) => {
                // navegador sem os cookies, chaveiro trancado…
                log::info!("YouTube: não deu para reler a sessão do navegador: {e}");
                return false;
            }
        };
        let new = filter_cookies(&yt);
        let has = new.get("SAPISID").is_some_and(|v| !v.is_empty()) || new.get("__Secure-3PAPISID").is_some_and(|v| !v.is_empty());
        if !has || new == self.cookies() {
            return false;
        }
        log::info!("YouTube: sessão do navegador renovada (cookies relidos)");
        self.set_cookies(&new, None);
        true
    }

    /// Pedido à API interna com a sessão (conta e canal escolhidos).
    pub fn call(&self, endpoint: &str, body: Value) -> Res<Value> {
        self.call_with(endpoint, body, None, None, None)
    }

    /// Como `call`; ctx/authuser/page_id: None = os escolhidos (para consultar outra conta sem trocar).
    pub fn call_with(&self, endpoint: &str, body: Value, ctx: Option<&Value>, authuser: Option<i64>, page_id: Option<&str>) -> Res<Value> {
        self.call1(endpoint, body, ctx, authuser, page_id, true)
    }

    fn call1(&self, endpoint: &str, body: Value, ctx: Option<&Value>, authuser: Option<i64>, page_id: Option<&str>, retry: bool) -> Res<Value> {
        if !self.active() {
            return Err("importe a sessão do YouTube do navegador".into());
        }
        let page_id = page_id.map(str::to_string).unwrap_or_else(|| self.page_id());
        let mut c = ctx.filter(|c| truthy(c)).cloned().unwrap_or_else(|| {
            json!({"client": {"clientName": "WEB", "clientVersion": WEB_VERSION, "hl": "pt", "gl": "BR"}})
        });
        if !page_id.is_empty() {
            let mut user = c.get("user").and_then(|u| u.as_object()).cloned().unwrap_or_default();
            user.insert("onBehalfOfUser".into(), json!(page_id));
            c["user"] = Value::Object(user);
        }
        let mut data = json!({"context": c});
        merge(&mut data, body.clone());
        let mut req = self.http.post(format!("{SITE}/youtubei/v1/{endpoint}?prettyPrint=false")).json(&data);
        for (k, v) in self.headers(authuser, Some(&page_id)) {
            req = req.header(k, v);
        }
        let r = req.send().map_err(|e| format!("o YouTube não respondeu ({})", net_kind(&e)))?;
        let status = r.status().as_u16();
        if status == 401 || status == 403 {
            if retry && self.refresh_from_browser() {
                // o navegador renovou o login: usa os cookies novos
                return self.call1(endpoint, body, ctx, authuser, Some(&page_id), false);
            }
            return Err("a sessão do YouTube do navegador expirou: entre no youtube.com no navegador e importe de novo".into());
        }
        if status != 200 {
            return Err(format!("o YouTube respondeu {status}"));
        }
        r.json::<Value>().map_err(|_| "o YouTube devolveu uma resposta inválida".to_string())
    }

    /// Nome e foto da conta/canal ativo (e salva a sessão).
    pub fn fetch_user(&self) -> Res<User> {
        let d = self.call("account/account_menu", json!({}))?;
        let hdr = first(&d, "activeAccountHeaderRenderer");
        if hdr.is_null() {
            return Err("a sessão do navegador não está logada no YouTube".into());
        }
        let mut name = text(&hdr["channelHandle"]);
        if name.is_empty() {
            name = text(&hdr["accountName"]);
        }
        let user = User {
            id: String::new(),
            name: if name.is_empty() { "Conta do YouTube".into() } else { name },
            avatar: best_thumb(&hdr["accountPhoto"]["thumbnails"]),
        };
        let cookies = self.cookies();
        self.set_cookies(&cookies, Some(user.clone()));
        Ok(user)
    }

    fn set_choice(&self, authuser: i64, page_id: &str) {
        let mut s = self.st.lock().unwrap();
        s.authuser = authuser;
        s.page_id = page_id.to_string();
    }

    /// Confere a sessão (ao abrir e ao importar de novo). Se a conta escolhida não está
    /// mais no navegador com o mesmo número, procura pelo e-mail; se ela saiu, volta para a
    /// primeira conta, no canal principal.
    pub fn check(&self) -> Res<User> {
        match self.fetch_user() {
            Ok(u) => return Ok(u),
            Err(e) => {
                if self.authuser() == 0 && self.page_id().is_empty() {
                    return Err(e);
                }
            }
        }
        let old = (self.authuser(), self.page_id());
        self.set_choice(0, "");
        let accs = match self.accounts() {
            Ok(a) => a,
            Err(e) => {
                self.set_choice(old.0, &old.1);
                return Err(e);
            }
        };
        let email = self.email();
        let acc = accs.iter().find(|a| !email.is_empty() && a.email == email);
        if let Some(acc) = acc {
            self.set_choice(acc.authuser, "");
            if acc.authuser != old.0 && !old.1.is_empty() {
                // só mudou de número: tenta o mesmo canal
                self.set_choice(acc.authuser, &old.1);
                if let Ok(u) = self.fetch_user() {
                    return Ok(u);
                }
            }
            self.set_choice(acc.authuser, "");
        } else {
            let mut s = self.st.lock().unwrap();
            s.authuser = 0;
            s.email.clear();
        }
        self.fetch_user()
    }

    /// (authuser, pageId) de um item da lista de contas/canais do site.
    fn identity(a: &Value) -> (i64, String) {
        static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[?&]authuser=(\d+)").unwrap());
        let (mut page, mut auth) = (String::new(), 0);
        for t in a["serviceEndpoint"]["selectActiveIdentityEndpoint"]["supportedTokens"].as_array().into_iter().flatten() {
            if let Some(p) = t["pageIdToken"].get("pageId") {
                page = vs(p);
            }
            let url = vs(&t["accountSigninToken"]["signinUrl"]);
            if let Some(m) = RE.captures(&url) {
                auth = m[1].parse().unwrap_or(0);
            }
        }
        (auth, page)
    }

    fn item(&self, a: &Value, auth: i64, page: &str) -> Channel {
        let (cur_auth, cur_page) = (self.authuser(), self.page_id());
        Channel {
            name: text(&a["accountName"]),
            handle: text(&a["channelHandle"]),
            avatar: best_thumb(&a["accountPhoto"]["thumbnails"]),
            page_id: page.to_string(),
            authuser: auth,
            has_channel: a.get("hasChannel").map(truthy).unwrap_or(true),
            selected: auth == cur_auth && page == cur_page,
        }
    }

    /// Contas Google logadas no navegador, cada uma com os seus canais (o pessoal e os de
    /// marca), como "Mudar de conta" do site.
    pub fn accounts(&self) -> Res<Vec<Account>> {
        // menu "Mudar de conta": o YouTube só devolve a seção da conta que pede (authuser),
        // então pergunta como cada uma (0, 1, 2…) até vir vazio: é onde acabam as contas
        let mut accs: BTreeMap<i64, Account> = BTreeMap::new();
        let mut emails: HashSet<String> = HashSet::new();
        for n in 0..MAX_ACCOUNTS {
            let d = match self.call_with("account/accounts_list", json!({}), None, Some(n), Some("")) {
                Ok(d) => d,
                Err(e) => {
                    if n == 0 {
                        return Err(e);
                    }
                    break;
                }
            };
            let mut new = false;
            for sec in walk(&d, "accountSectionListRenderer") {
                let hdr = &sec["header"]["googleAccountHeaderRenderer"];
                let email = text(&hdr["email"]);
                if !email.is_empty() && emails.contains(&email) {
                    // devolveu uma conta já vista: acabou
                    continue;
                }
                let mut items = walk(sec, "accountItem");
                items.extend(walk(sec, "accountItemRenderer"));
                for a in items {
                    let (auth, page) = Self::identity(a);
                    if auth != n && email.is_empty() {
                        continue;
                    }
                    let ch = self.item(a, auth, &page);
                    let acc = accs.entry(auth).or_insert_with(|| Account {
                        authuser: auth,
                        name: text(&hdr["name"]),
                        email: email.clone(),
                        channels: Vec::new(),
                    });
                    if !acc.channels.iter().any(|c| c.page_id == page) {
                        acc.channels.push(ch);
                    }
                    new = true;
                }
                if !email.is_empty() {
                    emails.insert(email);
                }
            }
            if !new {
                break;
            }
        }
        if accs.is_empty() {
            // formato desconhecido: fica só com a conta escolhida
            let a = self.authuser();
            accs.insert(a, Account { authuser: a, name: String::new(), email: self.email(), channels: Vec::new() });
        }
        // o menu pode trazer só parte dos canais de cada conta: a lista completa vem da página
        // "Mudar de canal" (/channel_switcher), pedida como cada conta
        let auths: Vec<i64> = accs.keys().copied().collect();
        for auth in auths {
            let body = json!({"requestType": "ACCOUNTS_LIST_REQUEST_TYPE_CHANNEL_SWITCHER", "callCircumstance": "SWITCHING_USERS_FULL"});
            let d = match self.call_with("account/accounts_list", body, None, Some(auth), Some("")) {
                Ok(d) => d,
                Err(e) => {
                    log::info!("canais da conta {auth}: {e}");
                    continue;
                }
            };
            for a in walk(&d, "accountItemRenderer") {
                let (_, page) = Self::identity(a);
                let ch = self.item(a, auth, &page);
                let acc = accs.get_mut(&auth).unwrap();
                if !acc.channels.iter().any(|c| c.page_id == page) {
                    acc.channels.push(ch);
                }
            }
        }
        let mut out: Vec<Account> = accs.into_values().collect();
        if self.email().is_empty() {
            // sessão de antes da escolha de conta: guarda o e-mail da atual
            let a = self.authuser();
            if let Some(cur) = out.iter().find(|x| x.authuser == a && !x.email.is_empty()) {
                let mut s = self.st.lock().unwrap();
                s.email = cur.email.clone();
                Self::persist(&s);
            }
        }
        // a ordem das contas mudou no navegador desde a escolha: acha a conta pelo e-mail
        let (email, a) = (self.email(), self.authuser());
        if !email.is_empty()
            && !out.iter().any(|x| x.email == email && x.authuser == a)
            && let Some(moved) = out.iter().find(|x| x.email == email).map(|x| x.authuser)
        {
            let page = {
                let mut s = self.st.lock().unwrap();
                s.authuser = moved;
                Self::persist(&s);
                s.page_id.clone()
            };
            for acc in out.iter_mut() {
                for c in acc.channels.iter_mut() {
                    c.selected = c.authuser == moved && c.page_id == page;
                }
            }
        }
        Ok(out)
    }

    /// Todos os canais de todas as contas, numa lista só.
    pub fn channels(&self) -> Res<Vec<Channel>> {
        Ok(self.accounts()?.into_iter().flat_map(|a| a.channels).collect())
    }

    /// Troca a conta Google (authuser) e o canal usado (pageId do canal de marca,
    /// "" = principal) e confere a conta.
    pub fn set_channel(&self, page_id: &str, authuser: Option<i64>, email: Option<&str>) -> Res<User> {
        let old = {
            let mut s = self.st.lock().unwrap();
            let old = (s.page_id.clone(), s.authuser, s.email.clone());
            s.page_id = page_id.to_string();
            if let Some(a) = authuser {
                s.authuser = a;
            }
            if let Some(e) = email {
                s.email = e.to_string();
            }
            old
        };
        match self.fetch_user() {
            Ok(u) => Ok(u),
            Err(e) => {
                let mut s = self.st.lock().unwrap();
                (s.page_id, s.authuser, s.email) = old;
                Err(e)
            }
        }
    }

    /// Lista completa de inscrições (página "Inscrições > Gerenciar" do site).
    pub fn subscriptions(&self) -> Res<Vec<Item>> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        let mut d = self.call("browse", json!({"browseId": "FEchannels"}))?;
        for _ in 0..60 {
            for c in walk(&d, "channelRenderer") {
                let cid = vs(&c["channelId"]);
                if !cid.is_empty() && seen.insert(cid.clone()) {
                    out.push(Item { login: cid, name: text(&c["title"]), avatar: best_thumb(&c["thumbnail"]["thumbnails"]), ..Default::default() });
                }
            }
            let tok = walk(&d, "continuationItemRenderer")
                .first()
                .map(|x| vs(&x["continuationEndpoint"]["continuationCommand"]["token"]))
                .unwrap_or_default();
            if tok.is_empty() {
                break;
            }
            d = self.call("browse", json!({"continuation": tok}))?;
        }
        if out.is_empty() && walk(&d, "contents").is_empty() {
            return Err("o YouTube não devolveu a lista de inscrições".into());
        }
        Ok(out)
    }

    /// Inscrições ao vivo agora, pelo menu lateral do site (1 pedido, ~50 KB): o YouTube
    /// marca com "liveBroadcasting" os canais inscritos que estão transmitindo.
    pub fn live_now(&self) -> Res<HashSet<String>> {
        let d = self.call("guide", json!({}))?;
        let mut out = HashSet::new();
        for e in walk(&d, "guideEntryRenderer") {
            let cid = vs(&e["navigationEndpoint"]["browseEndpoint"]["browseId"]);
            if cid.starts_with("UC") && truthy(&e["badges"]["liveBroadcasting"]) {
                out.insert(cid);
            }
        }
        Ok(out)
    }

    /// Inscreve-se no canal.
    pub fn subscribe(&self, channel_id: &str) -> Res<()> {
        self.call("subscription/subscribe", json!({"channelIds": [channel_id]})).map(|_| ())
    }

    /// Cancela a inscrição no canal.
    pub fn unsubscribe(&self, channel_id: &str) -> Res<()> {
        self.call("subscription/unsubscribe", json!({"channelIds": [channel_id]})).map(|_| ())
    }

    /// rating: "like", "dislike" ou "none" (tira a avaliação), como os botões do site.
    pub fn rate(&self, video_id: &str, rating: &str) -> Res<()> {
        let ep = match rating {
            "like" => "like/like",
            "dislike" => "like/dislike",
            _ => "like/removelike",
        };
        self.call(ep, json!({"target": {"videoId": video_id}})).map(|_| ())
    }

    /// Põe (add) ou tira um vídeo da "Assistir mais tarde" (playlist WL da conta).
    pub fn watch_later(&self, video_id: &str, add: bool) -> Res<()> {
        let action = if add {
            json!({"action": "ACTION_ADD_VIDEO", "addedVideoId": video_id})
        } else {
            json!({"action": "ACTION_REMOVE_VIDEO_BY_VIDEO_ID", "removedVideoId": video_id})
        };
        let d = self.call("browse/edit_playlist", json!({"playlistId": "WL", "actions": [action]}))?;
        match d["status"].as_str() {
            Some("STATUS_SUCCEEDED") => Ok(()),
            _ => Err("o YouTube recusou a mudança na \"Assistir mais tarde\"".into()),
        }
    }

    // ---------- chat

    /// Página do chat (/live_chat) logada: traz o parâmetro para enviar mensagens.
    pub fn chat_page(&self, video_id: &str) -> Res<String> {
        let mut params = vec![("is_popout", "1".to_string()), ("v", video_id.to_string())];
        let a = self.authuser();
        if a != 0 {
            // nas páginas a conta vai na URL, como o site faz
            params.push(("authuser", a.to_string()));
        }
        let mut req = self.http.get(format!("{SITE}/live_chat")).query(&params);
        for (k, v) in self.headers(None, None) {
            if k == "Cookie" || k == "X-Goog-PageId" || k == "X-Goog-AuthUser" {
                req = req.header(k, v);
            }
        }
        let r = req.send().map_err(|e| format!("o YouTube não respondeu ({})", net_kind(&e)))?;
        r.text().map_err(|e| format!("o YouTube não respondeu ({})", net_kind(&e)))
    }

    /// Envia mensagem no chat pela sessão (params da página do chat, ctx do ytcfg).
    pub fn send_chat(&self, params: &str, ctx: &Value, message: &str) -> Res<()> {
        let id = hex::encode(random_bytes(12));
        let d = self.call_with(
            "live_chat/send_message",
            json!({"params": params, "clientMessageId": id, "richMessage": {"textSegments": [{"text": message}]}}),
            Some(ctx),
            None,
            None,
        )?;
        let mut err = first(&d, "liveChatViewerEngagementMessageRenderer");
        if !truthy(err) {
            err = first(&d, "errorMessage");
        }
        if truthy(err) && first(&d, "liveChatTextMessageRenderer").is_null() {
            let m = if err.is_object() { text(&err["message"]) } else { vs(err) };
            return Err(format!("o YouTube recusou a mensagem: {}", m.chars().take(150).collect::<String>()));
        }
        Ok(())
    }
}

/// Parâmetro de envio do chat (só aparece na página do chat de quem está logado).
pub fn send_params_from_page(page: &str) -> String {
    static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#""sendLiveChatMessageEndpoint":\{"params":"([^"]+)""#).unwrap());
    RE.captures(page).map(|m| m[1].to_string()).unwrap_or_default()
}

/// JSON de uma variável da página (ex.: ytInitialData); {} se não achar.
pub fn json_from_page(page: &str, var: &str) -> Value {
    let v = regex::escape(var);
    let re1 = Regex::new(&format!(r"(?s){v}\s*=\s*(\{{.+?\}});\s*</script>")).unwrap();
    let re2 = Regex::new(&format!(r#"(?s)window\["{v}"\]\s*=\s*(\{{.+?\}});"#)).unwrap();
    let m = re1.captures(page).or_else(|| re2.captures(page));
    m.and_then(|m| serde_json::from_str(&m[1]).ok()).unwrap_or_else(|| json!({}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pagina_do_chat() {
        let page = r#"<script>window["ytInitialData"] = {"contents":{"liveChatRenderer":{"x":1}}};</script>
            ... "sendLiveChatMessageEndpoint":{"params":"Q2lrcU13b1lWVU0"} ..."#;
        assert_eq!(json_from_page(page, "ytInitialData")["contents"]["liveChatRenderer"]["x"], 1);
        assert_eq!(send_params_from_page(page), "Q2lrcU13b1lWVU0");
        let page2 = r#"<script>var ytInitialData = {"a":{"b":"};"}};</script>"#;
        assert_eq!(json_from_page(page2, "ytInitialData")["a"]["b"], "};");
        assert_eq!(json_from_page("nada", "ytInitialData"), json!({}));
    }

    #[test]
    fn identidade() {
        let a = json!({"serviceEndpoint": {"selectActiveIdentityEndpoint": {"supportedTokens": [
            {"pageIdToken": {"pageId": "123"}},
            {"accountSigninToken": {"signinUrl": "https://www.youtube.com/signin?authuser=2&next=x"}}]}}});
        assert_eq!(YouTubeWeb::identity(&a), (2, "123".to_string()));
    }

    #[test]
    fn pkce() {
        let v = token_urlsafe(64);
        assert_eq!(v.len(), 86);
        assert!(v.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'));
    }
}
