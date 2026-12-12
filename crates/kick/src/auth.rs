//! Login na Kick (OAuth 2.1 + PKCE, API oficial) e envio de mensagens no chat. (porte de kickauth.py)
//!
//! A Kick exige um app registrado em kick.com/settings/developer, com Client ID **e**
//! Client Secret (mesmo usando PKCE) e a URL de retorno abaixo. Se o build embute um app
//! (`kick_embedded()`), o login é um botão só; senão o usuário cola o Client ID + Secret do app dele.
//! O navegador volta para um servidor HTTP local, que só escuta em localhost.
//! Docs: https://github.com/KickEngineering/KickDevDocs

use base64::Engine;
use serde_json::{Map, Value, json};
use sha2::Digest;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use telespec_core::config;
use telespec_core::util::{BROWSER_UA, Res, now, rand_u64};

pub const ID_URL: &str = "https://id.kick.com";
pub const API: &str = "https://api.kick.com/public/v1";
pub const REDIRECT_PORT: u16 = 47813;
pub const REDIRECT_URI: &str = "http://localhost:47813/callback";
pub const SCOPES: &str = "user:read chat:write";
const LOGIN_TIMEOUT: f64 = 300.0;

const PAGE: &str = r#"<!doctype html><meta charset="utf-8"><title>TeleSpec</title>
<body style="background:#0e0e10;color:#efeff1;font:16px sans-serif;display:grid;place-items:center;height:90vh">
<div style="text-align:center"><h2>{title}</h2><p>{text}</p></div>"#;

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// Página que o navegador mostra ao voltar do login.
pub fn page(title: &str, text: &str) -> String {
    PAGE.replace("{title}", &esc(title)).replace("{text}", &esc(text))
}

/// App da Kick embutido (client_id, client_secret). O segredo nunca vai para o git: no build ele vem das
/// variáveis TELESPEC_KICK_CLIENT_ID/TELESPEC_KICK_CLIENT_SECRET (ou PALCO_KICK_*, os secrets do CI do
/// Palco), lidas na compilação; fora disso vale `<config>/kick_embutido.json` {"client_id", "client_secret"}.
pub fn embedded_app() -> (String, String) {
    static APP: OnceLock<(String, String)> = OnceLock::new();
    APP.get_or_init(|| {
        let id = option_env!("TELESPEC_KICK_CLIENT_ID").or(option_env!("PALCO_KICK_CLIENT_ID")).unwrap_or("").trim();
        let secret =
            option_env!("TELESPEC_KICK_CLIENT_SECRET").or(option_env!("PALCO_KICK_CLIENT_SECRET")).unwrap_or("").trim();
        if !id.is_empty() && !secret.is_empty() {
            return (id.to_string(), secret.to_string());
        }
        let d = config::load(config::KICK_EMBED);
        let f = |k: &str| match d.get(k) {
            Some(Value::String(s)) => s.trim().to_string(),
            Some(v @ Value::Number(_)) => v.to_string(),
            _ => String::new(),
        };
        (f("client_id"), f("client_secret"))
    })
    .clone()
}

/// O build (ou o kick_embutido.json) traz um app da Kick: login com um botão só (KICK_EMBEDDED).
pub fn kick_embedded() -> bool {
    let (id, secret) = embedded_app();
    !id.is_empty() && !secret.is_empty()
}

/// Usuário logado na Kick.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct KickUser {
    pub id: String,
    pub name: String,
    pub avatar: String,
}

impl KickUser {
    fn from_value(v: Option<&Value>) -> KickUser {
        let f = |k: &str| v.and_then(|u| u.get(k)).and_then(|x| x.as_str()).unwrap_or("").to_string();
        KickUser { id: f("id"), name: f("name"), avatar: f("avatar") }
    }
}

/// Bytes aleatórios do sistema (como o `secrets` do Python).
fn random_bytes(n: usize) -> Vec<u8> {
    let mut b = vec![0u8; n];
    if getrandom::fill(&mut b).is_err() {
        for x in b.iter_mut() {
            *x = rand_u64() as u8;
        }
    }
    b
}

/// `secrets.token_urlsafe(n)`
fn token_urlsafe(n: usize) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(random_bytes(n))
}

/// Desafio PKCE S256 de um verificador.
pub fn pkce_challenge(verifier: &str) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(sha2::Sha256::digest(verifier.as_bytes()))
}

struct State {
    /// {"client_id", "client_secret"}
    app: Map<String, Value>,
    /// access/refresh/expires_at/scope + user
    tokens: Map<String, Value>,
}

/// Login da Kick (estado em Mutex; pode ser usado de qualquer thread).
pub struct KickAuth {
    http: reqwest::blocking::Client,
    st: Mutex<State>,
    /// evita duas renovações do token ao mesmo tempo
    refresh_lock: Mutex<()>,
}

fn save_tokens(t: &Map<String, Value>) {
    if t.is_empty() {
        config::remove(config::KICK_TOKENS);
    } else {
        config::save(config::KICK_TOKENS, &Value::Object(t.clone()));
    }
}

fn get_str(m: &Map<String, Value>, k: &str) -> String {
    m.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string()
}

impl KickAuth {
    /// Carrega o app (kick_app.json ou o embutido) e os tokens (kick_tokens.json).
    pub fn new() -> Arc<KickAuth> {
        let mut app = config::load(config::KICK_APP);
        let mut tokens = config::load(config::KICK_TOKENS);
        if kick_embedded() {
            let (id, secret) = embedded_app();
            let old_id = get_str(&app, "client_id");
            if !old_id.is_empty() && old_id != id && !tokens.is_empty() {
                tokens = Map::new(); // tokens do app antigo não renovam com o embutido: entrar de novo
            }
            app = json!({"client_id": id, "client_secret": secret}).as_object().cloned().unwrap_or_default();
        }
        Arc::new(KickAuth {
            http: reqwest::blocking::Client::builder()
                .user_agent(BROWSER_UA)
                .timeout(Duration::from_secs(15))
                .http1_title_case_headers() // o Cloudflare da Kick barra cabeçalhos em minúsculas (ver api.rs)
                .build()
                .expect("cliente HTTP"),
            st: Mutex::new(State { app, tokens }),
            refresh_lock: Mutex::new(()),
        })
    }

    // ---------- estado

    /// Tem Client ID e Client Secret.
    pub fn has_app(&self) -> bool {
        let st = self.st.lock().unwrap();
        !get_str(&st.app, "client_id").is_empty() && !get_str(&st.app, "client_secret").is_empty()
    }

    /// Client ID do app em uso (o `app.get("client_id")` do Palco).
    pub fn client_id(&self) -> String {
        get_str(&self.st.lock().unwrap().app, "client_id")
    }

    /// Está logado (tem refresh token).
    pub fn logged_in(&self) -> bool {
        !get_str(&self.st.lock().unwrap().tokens, "refresh_token").is_empty()
    }

    /// Usuário logado (vazio se não há).
    pub fn user(&self) -> KickUser {
        KickUser::from_value(self.st.lock().unwrap().tokens.get("user"))
    }

    /// Troca o app do usuário (ignorado quando há app embutido).
    pub fn set_app(&self, client_id: &str, client_secret: &str) {
        if kick_embedded() {
            return;
        }
        let app = json!({"client_id": client_id.trim(), "client_secret": client_secret.trim()});
        config::save(config::KICK_APP, &app);
        self.st.lock().unwrap().app = app.as_object().cloned().unwrap_or_default();
    }

    // ---------- login

    /// Abre o navegador (por `open_url`) para autorizar e espera a volta no servidor local; devolve o usuário.
    pub fn login(&self, cancelled: &dyn Fn() -> bool, open_url: &dyn Fn(&str)) -> Res<KickUser> {
        if !self.has_app() {
            return Err("informe o Client ID e o Client Secret do seu app da Kick".into());
        }
        let verifier = token_urlsafe(64);
        let challenge = pkce_challenge(&verifier);
        let state = token_urlsafe(24);
        let servers = bind_servers()?;
        let url = format!(
            "{ID_URL}/oauth/authorize?{}",
            url::form_urlencoded::Serializer::new(String::new())
                .append_pair("response_type", "code")
                .append_pair("client_id", &self.client_id())
                .append_pair("redirect_uri", REDIRECT_URI)
                .append_pair("scope", SCOPES)
                .append_pair("code_challenge", &challenge)
                .append_pair("code_challenge_method", "S256")
                .append_pair("state", &state)
                .finish()
        );
        open_url(&url);
        let start = now();
        let result = loop {
            if let Some(q) = serve_once(&servers, Duration::from_millis(500)) {
                break Ok(q);
            }
            if cancelled() {
                break Err("login cancelado".to_string());
            }
            if now() - start > LOGIN_TIMEOUT {
                break Err("o login não foi confirmado a tempo".to_string());
            }
        };
        // libera a porta já (um 2º login logo em seguida precisa dela)
        for s in &servers {
            s.unblock();
        }
        drop(servers);
        let result = result?;
        let q = |k: &str| get_str(&result, k);
        if q("state") != state {
            return Err("resposta de login inválida (state diferente)".into());
        }
        if !result.contains_key("code") {
            let e = [q("error_description"), q("error")].into_iter().find(|x| !x.is_empty()).unwrap_or("?".into());
            return Err(format!("a Kick não autorizou: {e}"));
        }
        self.token_request(&[
            ("grant_type", "authorization_code".into()),
            ("code", q("code")),
            ("redirect_uri", REDIRECT_URI.into()),
            ("code_verifier", verifier),
        ])?;
        self.fetch_user()
    }

    fn token_request(&self, data: &[(&str, String)]) -> Res<()> {
        let (cid, secret) = {
            let st = self.st.lock().unwrap();
            (get_str(&st.app, "client_id"), get_str(&st.app, "client_secret"))
        };
        let mut form: Vec<(&str, String)> = data.to_vec();
        form.push(("client_id", cid));
        form.push(("client_secret", secret));
        let refresh = data.iter().any(|(k, v)| *k == "grant_type" && v == "refresh_token");
        let r = self
            .http
            .post(format!("{ID_URL}/oauth/token"))
            .form(&form)
            .send()
            .map_err(|e| format!("a Kick não respondeu ({})", crate::api::net_err(&e)))?;
        let code = r.status().as_u16();
        let text = r.text().unwrap_or_default();
        if code != 200 {
            log::info!("token: {code} {}", text.chars().take(300).collect::<String>());
            if refresh {
                self.logout();
                return Err("o login da Kick expirou; entre de novo".into());
            }
            return Err(format!(
                "a Kick recusou o login ({code}); confira o Client ID, o Secret e a URL de retorno"
            ));
        }
        let tok: Value = serde_json::from_str(&text).map_err(|_| "a Kick devolveu uma resposta inválida".to_string())?;
        let access = tok.get("access_token").and_then(|v| v.as_str()).unwrap_or("");
        if access.is_empty() {
            return Err("a Kick não enviou o token".into());
        }
        let expires_in = tok.get("expires_in").and_then(|v| v.as_f64()).filter(|x| *x > 0.0).unwrap_or(3600.0);
        let mut st = self.st.lock().unwrap();
        let refresh_tok = tok
            .get("refresh_token")
            .and_then(|v| v.as_str())
            .filter(|x| !x.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| get_str(&st.tokens, "refresh_token"));
        st.tokens.insert("access_token".into(), json!(access));
        st.tokens.insert("refresh_token".into(), json!(refresh_tok));
        st.tokens.insert("expires_at".into(), json!(now() + expires_in.trunc() - 60.0));
        st.tokens.insert("scope".into(), json!(tok.get("scope").and_then(|v| v.as_str()).unwrap_or("")));
        save_tokens(&st.tokens);
        Ok(())
    }

    /// Token de acesso válido (renova se venceu).
    pub fn access_token(&self) -> Res<String> {
        if !self.logged_in() {
            return Err("entre com a Kick para conversar".into());
        }
        let _g = self.refresh_lock.lock().unwrap();
        let (expired, rt) = {
            let st = self.st.lock().unwrap();
            let exp = st.tokens.get("expires_at").and_then(|v| v.as_f64()).unwrap_or(0.0);
            (now() >= exp, get_str(&st.tokens, "refresh_token"))
        };
        if expired {
            if rt.is_empty() {
                return Err("entre com a Kick para conversar".into());
            }
            self.token_request(&[("grant_type", "refresh_token".into()), ("refresh_token", rt)])?;
        }
        Ok(get_str(&self.st.lock().unwrap().tokens, "access_token"))
    }

    /// Chamada à API oficial com o token; um 401 renova o token e tenta de novo uma vez.
    fn api(&self, method: reqwest::Method, path: &str, body: Option<&Value>) -> Res<(u16, String)> {
        let mut last = (0, String::new());
        for attempt in 0..2 {
            let tok = self.access_token()?;
            let mut req = self.http.request(method.clone(), format!("{API}{path}")).bearer_auth(tok);
            if let Some(b) = body {
                req = req.json(b);
            }
            let r = req.send().map_err(|e| format!("a Kick não respondeu ({})", crate::api::net_err(&e)))?;
            let code = r.status().as_u16();
            let text = r.text().unwrap_or_default();
            if code == 401 && attempt == 0 {
                self.st.lock().unwrap().tokens.insert("expires_at".into(), json!(0)); // renova e tenta de novo
                last = (code, text);
                continue;
            }
            return Ok((code, text));
        }
        Ok(last)
    }

    /// Lê (e guarda) o usuário logado.
    pub fn fetch_user(&self) -> Res<KickUser> {
        let (code, text) = self.api(reqwest::Method::GET, "/users", None)?;
        if code != 200 {
            return Err(format!("não deu para ler seu usuário da Kick ({code})"));
        }
        let v: Value = serde_json::from_str(&text).unwrap_or_default();
        let d = v.get("data").and_then(|x| x.as_array()).and_then(|a| a.first()).cloned().unwrap_or(json!({}));
        let user = KickUser {
            id: crate::api::id_str(d.get("user_id")),
            name: crate::api::s(&d, "name"),
            avatar: crate::api::s(&d, "profile_picture"),
        };
        let mut st = self.st.lock().unwrap();
        st.tokens.insert("user".into(), json!({"id": user.id, "name": user.name, "avatar": user.avatar}));
        save_tokens(&st.tokens);
        Ok(user)
    }

    /// Sai da conta (apaga kick_tokens.json).
    pub fn logout(&self) {
        let mut st = self.st.lock().unwrap();
        st.tokens = Map::new();
        save_tokens(&st.tokens);
    }

    // ---------- chat

    /// Envia uma mensagem no chat do canal (id do usuário dono do canal); devolve o id da mensagem.
    pub fn send_chat(&self, broadcaster_user_id: &str, content: &str) -> Res<String> {
        let uid: i64 = broadcaster_user_id.trim().parse().map_err(|_| "canal sem id de usuário".to_string())?;
        let body = json!({"type": "user", "broadcaster_user_id": uid, "content": content});
        let (code, text) = self.api(reqwest::Method::POST, "/chat", Some(&body))?;
        let v: Option<Value> = serde_json::from_str(&text).ok();
        let data = v.as_ref().map(|v| crate::api::obj(v, "data")).cloned().unwrap_or_default();
        if code == 200 && data.get("is_sent").and_then(|x| x.as_bool()).unwrap_or(false) {
            return Ok(crate::api::s(&data, "message_id"));
        }
        let msg = v
            .as_ref()
            .and_then(|v| v.get("message"))
            .and_then(|m| m.as_str())
            .filter(|m| !m.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| text.chars().take(200).collect());
        Err(send_error(code, &msg))
    }
}

fn send_error(code: u16, msg: &str) -> String {
    match code {
        403 => format!("a Kick não deixou enviar ({msg}); o chat pode estar só para seguidores/inscritos"),
        429 => "mensagens rápidas demais; espere um pouco".into(),
        _ => format!("a Kick recusou a mensagem ({code}: {msg})"),
    }
}

// ------------------------------------------------------------------ servidor local do retorno

/// "localhost" pode virar 127.0.0.1 ou ::1 no navegador: escuta nos dois (só local).
fn bind_servers() -> Res<Vec<tiny_http::Server>> {
    let mut out = Vec::new();
    for host in ["127.0.0.1", "[::1]"] {
        match tiny_http::Server::http(format!("{host}:{REDIRECT_PORT}")) {
            Ok(s) => out.push(s),
            Err(e) => log::info!("callback em {host}: {e}"),
        }
    }
    if out.is_empty() {
        return Err(format!("a porta {REDIRECT_PORT} está ocupada; feche o que a usa e tente de novo"));
    }
    Ok(out)
}

fn respond(req: tiny_http::Request, code: u16, body: String) {
    let h = tiny_http::Header::from_bytes("Content-Type", "text/html; charset=utf-8").unwrap();
    let _ = req.respond(tiny_http::Response::from_string(body).with_status_code(code).with_header(h));
}

/// Atende os pedidos que chegarem em até `wait`; devolve a query do /callback quando ele vier.
fn serve_once(servers: &[tiny_http::Server], wait: Duration) -> Option<Map<String, Value>> {
    let end = std::time::Instant::now() + wait;
    loop {
        for s in servers {
            let Ok(Some(req)) = s.recv_timeout(Duration::from_millis(50)) else { continue };
            let u = req.url().to_string();
            let (path, query) = u.split_once('?').unwrap_or((&u, ""));
            if path != "/callback" {
                respond(req, 404, page("Não encontrado", ""));
                continue;
            }
            let q = parse_qs(query);
            let ok = q.contains_key("code");
            let body = if ok {
                page("Pronto!", "Login na Kick feito. Pode fechar esta aba e voltar ao TeleSpec.")
            } else {
                let e = [get_str(&q, "error_description"), get_str(&q, "error")]
                    .into_iter()
                    .find(|x| !x.is_empty())
                    .unwrap_or_else(|| "erro desconhecido".into());
                page("Não deu certo", &format!("A Kick não autorizou: {e}"))
            };
            respond(req, 200, body);
            return Some(q);
        }
        if std::time::Instant::now() >= end {
            return None;
        }
    }
}

fn parse_qs(s: &str) -> Map<String, Value> {
    url::form_urlencoded::parse(s.as_bytes()).map(|(k, v)| (k.into_owned(), Value::String(v.into_owned()))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_e_aleatorios() {
        // exemplo da RFC 7636 (apêndice B)
        assert_eq!(
            pkce_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
        assert_eq!(token_urlsafe(64).len(), 86);
        assert_eq!(token_urlsafe(24).len(), 32);
        assert_ne!(token_urlsafe(24), token_urlsafe(24));
    }

    #[test]
    fn mensagens_de_erro() {
        assert!(send_error(403, "x").contains("seguidores/inscritos"));
        assert_eq!(send_error(429, ""), "mensagens rápidas demais; espere um pouco");
        assert_eq!(send_error(500, "oops"), "a Kick recusou a mensagem (500: oops)");
        assert!(page("<b>", "a&b").contains("&lt;b&gt;"));
    }

    #[test]
    fn retorno_do_navegador() {
        // porta própria do teste: sobe o servidor na 47813 só se estiver livre
        let Ok(servers) = bind_servers() else { return };
        let t = std::thread::spawn(|| {
            std::thread::sleep(Duration::from_millis(100));
            let mut s = std::net::TcpStream::connect(("127.0.0.1", REDIRECT_PORT)).unwrap();
            use std::io::{Read, Write};
            s.write_all(b"GET /callback?code=abc&state=xyz HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n").unwrap();
            let mut out = String::new();
            let _ = s.read_to_string(&mut out);
            out
        });
        let mut q = None;
        for _ in 0..20 {
            q = serve_once(&servers, Duration::from_millis(100));
            if q.is_some() {
                break;
            }
        }
        let q = q.expect("callback");
        assert_eq!(get_str(&q, "code"), "abc");
        assert_eq!(get_str(&q, "state"), "xyz");
        assert!(t.join().unwrap().contains("Login na Kick feito"));
    }
}
