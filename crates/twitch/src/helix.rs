//! Login na Twitch (app do Palco, navegador + servidor local) e API oficial Helix.

use telespec_core::config;
use telespec_core::util::{Res, err, http, now, rand_string};
use serde_json::{Map, Value, json};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const SCOPES: &str = "user:read:follows chat:read chat:edit";
const ID_URL: &str = "https://id.twitch.tv/oauth2";
const HELIX: &str = "https://api.twitch.tv/helix";
pub const REDIRECT_PORT: u16 = 17563;
const LOGIN_TIMEOUT: f64 = 600.0;

pub const PAGE: &str = r#"<!doctype html><html lang="pt-br"><head><meta charset="utf-8"><title>TeleSpec</title>
<style>body{background:#0e0e10;color:#efeff1;font-family:-apple-system,system-ui,sans-serif;
display:flex;align-items:center;justify-content:center;height:100vh;margin:0}
.box{background:#18181b;border:1px solid #2f2f35;border-radius:14px;padding:36px 44px;text-align:center;max-width:440px}
h1{font-size:22px;margin:0 0 10px}p{color:#adadb8;font-size:15px;margin:0}</style></head>
<body><div class="box"><h1 id="t">{title}</h1><p id="m">{msg}</p></div>{script}</body></html>"#;

pub fn page(title: &str, msg: &str, script: &str) -> String {
    PAGE.replace("{title}", &html_escape::encode_text(title))
        .replace("{msg}", &html_escape::encode_text(msg))
        .replace("{script}", script)
}

// Fluxo implícito: o token vem no #fragmento, que o navegador não manda ao servidor.
// A página lê o fragmento e envia por POST ao servidor local (só loopback).
const SCRIPT: &str = r#"<script>
(function(){
  var h = location.hash.replace(/^#/, "");
  if (!h) { return; }
  history.replaceState(null, "", "/");
  fetch("/token", {method: "POST", body: h}).then(function(r){ return r.text(); }).then(function(t){
    var ok = t === "ok";
    document.getElementById("t").textContent = ok ? "Pronto! Você entrou na Twitch." : "Não deu certo";
    document.getElementById("m").textContent = ok ? "Pode fechar esta aba e voltar para o TeleSpec." : t;
    if (ok) { setTimeout(function(){ window.close(); }, 1500); }
  }).catch(function(){
    document.getElementById("t").textContent = "Não deu certo";
    document.getElementById("m").textContent = "O TeleSpec não respondeu. Tente entrar de novo pelo app.";
  });
})();
</script>"#;

fn parse_qs(s: &str) -> Map<String, Value> {
    url::form_urlencoded::parse(s.as_bytes()).map(|(k, v)| (k.into_owned(), Value::String(v.into_owned()))).collect()
}

fn qs<'a>(m: &'a Map<String, Value>, k: &str) -> &'a str {
    m.get(k).and_then(|v| v.as_str()).unwrap_or("")
}

/// Servidor HTTP local de um login (127.0.0.1 e ::1), que recebe o retorno do navegador.
pub struct LoopbackServer {
    servers: Vec<Arc<tiny_http::Server>>,
}

impl LoopbackServer {
    pub fn bind(port: u16) -> Res<Self> {
        let mut servers = Vec::new();
        let mut errors = Vec::new();
        for host in ["127.0.0.1", "[::1]"] {
            match tiny_http::Server::http(format!("{host}:{port}")) {
                Ok(s) => servers.push(Arc::new(s)),
                Err(e) => errors.push(e.to_string()),
            }
        }
        if servers.is_empty() {
            return Err(format!(
                "Não consegui abrir a porta {port} para o login ({}). Feche o outro programa que a usa e tente de novo.",
                errors.first().cloned().unwrap_or_default()
            ));
        }
        Ok(LoopbackServer { servers })
    }

    /// Próximo pedido de qualquer um dos servidores (espera até `timeout`).
    pub fn recv(&self, timeout: Duration) -> Option<tiny_http::Request> {
        let end = std::time::Instant::now() + timeout;
        loop {
            for s in &self.servers {
                if let Ok(Some(r)) = s.recv_timeout(Duration::from_millis(50)) {
                    return Some(r);
                }
            }
            if std::time::Instant::now() >= end {
                return None;
            }
        }
    }

    pub fn stop(&self) {
        for s in &self.servers {
            s.unblock();
        }
    }
}

pub fn respond(req: tiny_http::Request, code: u16, body: &str, ctype: &str) {
    let h1 = tiny_http::Header::from_bytes("Content-Type", ctype).unwrap();
    let h2 = tiny_http::Header::from_bytes("Cache-Control", "no-store").unwrap();
    let _ = req.respond(tiny_http::Response::from_string(body).with_status_code(code).with_header(h1).with_header(h2));
}

pub struct Twitch {
    pub client_id: String,
    tokens: Mutex<Map<String, Value>>,
    pub user: Mutex<Option<Value>>,
    refresh_lock: Mutex<()>,
}

impl Twitch {
    pub fn new(client_id: &str) -> Arc<Self> {
        Arc::new(Twitch {
            client_id: if client_id.is_empty() { config::TWITCH_CLIENT_ID.into() } else { client_id.into() },
            tokens: Mutex::new(config::load(config::TOKENS)),
            user: Mutex::new(None),
            refresh_lock: Mutex::new(()),
        })
    }

    pub fn logged_in(&self) -> bool {
        !self.access_token().is_empty()
    }

    pub fn access_token(&self) -> String {
        self.tokens.lock().unwrap().get("access_token").and_then(|v| v.as_str()).unwrap_or_default().to_string()
    }

    pub fn user(&self) -> Option<Value> {
        self.user.lock().unwrap().clone()
    }

    pub fn user_field(&self, k: &str) -> String {
        self.user().and_then(|u| u.get(k).and_then(|v| v.as_str()).map(str::to_string)).unwrap_or_default()
    }

    /// Abre o servidor local e devolve (servidor, state, URL de autorização).
    pub fn start_login(&self) -> Res<(LoopbackServer, String, String)> {
        let srv = LoopbackServer::bind(REDIRECT_PORT)?;
        let state = rand_string(32, b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789-_");
        let url = format!(
            "{ID_URL}/authorize?{}",
            url::form_urlencoded::Serializer::new(String::new())
                .append_pair("response_type", "token")
                .append_pair("client_id", &self.client_id)
                .append_pair("redirect_uri", &format!("http://localhost:{REDIRECT_PORT}"))
                .append_pair("scope", SCOPES)
                .append_pair("state", &state)
                .finish()
        );
        Ok((srv, state, url))
    }

    /// Espera o navegador voltar com o token. Ok(false) = cancelado.
    pub fn wait_login(&self, srv: LoopbackServer, state: &str, cancelled: &dyn Fn() -> bool) -> Res<bool> {
        let deadline = now() + LOGIN_TIMEOUT;
        let mut result: Option<Res<String>> = None;
        while now() < deadline && !cancelled() && result.is_none() {
            let Some(mut req) = srv.recv(Duration::from_millis(400)) else { continue };
            let u = req.url().to_string();
            let (path, query) = u.split_once('?').unwrap_or((&u, ""));
            match (req.method(), path) {
                (tiny_http::Method::Get, "/" | "") => {
                    let q = parse_qs(query);
                    if q.contains_key("error") {
                        let mut msg = "Volte ao TeleSpec e tente de novo.".to_string();
                        if qs(&q, "state") == state {
                            let e = qs(&q, "error");
                            msg = if e == "access_denied" {
                                "Login cancelado na Twitch.".into()
                            } else {
                                let d = qs(&q, "error_description");
                                format!("A Twitch recusou o login: {}", if d.is_empty() { e } else { d })
                            };
                            result = Some(Err(msg.clone()));
                        }
                        respond(req, 200, &page("Login não concluído", &msg, ""), "text/html; charset=utf-8");
                    } else {
                        respond(req, 200, &page("Entrando…", "Só um instante.", SCRIPT), "text/html; charset=utf-8");
                    }
                }
                (tiny_http::Method::Post, "/token") => {
                    let mut body = String::new();
                    let _ = std::io::Read::read_to_string(&mut std::io::Read::take(req.as_reader(), 8192), &mut body);
                    let p = parse_qs(&body);
                    if qs(&p, "state") != state {
                        respond(req, 400, "Sessão de login inválida. Tente entrar de novo pelo TeleSpec.", "text/plain; charset=utf-8");
                    } else if qs(&p, "access_token").is_empty() {
                        respond(req, 400, "A Twitch não enviou o token.", "text/plain; charset=utf-8");
                    } else {
                        result = Some(Ok(qs(&p, "access_token").to_string()));
                        respond(req, 200, "ok", "text/plain; charset=utf-8");
                    }
                }
                _ => respond(req, 404, "", "text/plain"),
            }
        }
        std::thread::sleep(Duration::from_millis(300));
        srv.stop();
        match result {
            Some(Ok(tok)) => {
                self.store(&json!({"access_token": tok}));
                Ok(true)
            }
            Some(Err(e)) => Err(e),
            None if cancelled() => Ok(false),
            None => Err("O login demorou demais. Clique em “Entrar com a Twitch” de novo.".into()),
        }
    }

    fn store(&self, data: &Value) {
        let t = json!({
            "access_token": data["access_token"].as_str().unwrap_or_default(),
            "refresh_token": data["refresh_token"].as_str().unwrap_or_default(),
        });
        config::save(config::TOKENS, &t);
        *self.tokens.lock().unwrap() = t.as_object().cloned().unwrap_or_default();
    }

    pub fn refresh(&self) -> bool {
        let rt = self.tokens.lock().unwrap().get("refresh_token").and_then(|v| v.as_str()).unwrap_or_default().to_string();
        if rt.is_empty() {
            return false;
        }
        let r = http()
            .post(format!("{ID_URL}/token"))
            .form(&[("client_id", self.client_id.as_str()), ("grant_type", "refresh_token"), ("refresh_token", &rt)])
            .send();
        match r {
            Ok(r) if r.status().is_success() => match r.json::<Value>() {
                Ok(v) => {
                    self.store(&v);
                    true
                }
                Err(_) => false,
            },
            _ => false,
        }
    }

    /// Confere o token (renova se expirou) e preenche o usuário.
    pub fn validate(&self) -> Res<bool> {
        if !self.logged_in() {
            return Ok(false);
        }
        let get = || {
            http()
                .get(format!("{ID_URL}/validate"))
                .header("Authorization", format!("OAuth {}", self.access_token()))
                .send()
                .map_err(err)
        };
        let mut r = get()?;
        if r.status().as_u16() == 401 && self.refresh() {
            r = get()?;
        }
        if !r.status().is_success() {
            return Ok(false);
        }
        let v: Value = r.json().map_err(err)?;
        if v["client_id"].as_str() != Some(&self.client_id) {
            // token de outro app (Client ID próprio antigo): entrar de novo
            *self.tokens.lock().unwrap() = Map::new();
            *self.user.lock().unwrap() = None;
            config::remove(config::TOKENS);
            return Ok(false);
        }
        let users = self.get("/users", &[])?;
        let u = users.into_iter().next();
        let ok = u.is_some();
        *self.user.lock().unwrap() = u;
        Ok(ok)
    }

    pub fn logout(&self) {
        let tok = self.access_token();
        if !tok.is_empty() {
            let _ = http()
                .post(format!("{ID_URL}/revoke"))
                .form(&[("client_id", self.client_id.as_str()), ("token", &tok)])
                .send();
        }
        *self.tokens.lock().unwrap() = Map::new();
        *self.user.lock().unwrap() = None;
        config::remove(config::TOKENS);
    }

    fn request(&self, path: &str, params: &[(&str, String)]) -> Res<Value> {
        let send = || {
            http()
                .get(format!("{HELIX}{path}"))
                .query(params)
                .header("Client-Id", &self.client_id)
                .header("Authorization", format!("Bearer {}", self.access_token()))
                .send()
                .map_err(err)
        };
        let mut r = send()?;
        if r.status().as_u16() == 401 {
            let _g = self.refresh_lock.lock().unwrap();
            if self.refresh() {
                r = send()?;
            }
        }
        if !r.status().is_success() {
            return Err(format!("Twitch respondeu {} em {path}", r.status().as_u16()));
        }
        r.json().map_err(err)
    }

    pub fn get(&self, path: &str, params: &[(&str, String)]) -> Res<Vec<Value>> {
        Ok(self.request(path, params)?["data"].as_array().cloned().unwrap_or_default())
    }

    pub fn get_all(&self, path: &str, params: &[(&str, String)], limit: usize) -> Res<Vec<Value>> {
        let mut out = Vec::new();
        let mut p: Vec<(&str, String)> = params.to_vec();
        p.push(("first", "100".into()));
        loop {
            let js = self.request(path, &p)?;
            out.extend(js["data"].as_array().cloned().unwrap_or_default());
            let cursor = js["pagination"]["cursor"].as_str().unwrap_or_default().to_string();
            if cursor.is_empty() || out.len() >= limit {
                break;
            }
            p.retain(|(k, _)| *k != "after");
            p.push(("after", cursor));
        }
        Ok(out)
    }

    pub fn users_by_id(&self, ids: &[String]) -> Res<Map<String, Value>> {
        let mut res = Map::new();
        for chunk in ids.chunks(100) {
            let p: Vec<(&str, String)> = chunk.iter().map(|x| ("id", x.clone())).collect();
            for u in self.get("/users", &p)? {
                res.insert(u["id"].as_str().unwrap_or_default().into(), u);
            }
        }
        Ok(res)
    }

    pub fn users_by_login(&self, logins: &[String]) -> Res<Map<String, Value>> {
        let mut res = Map::new();
        for chunk in logins.chunks(100) {
            let p: Vec<(&str, String)> = chunk.iter().map(|x| ("login", x.clone())).collect();
            for u in self.get("/users", &p)? {
                res.insert(u["login"].as_str().unwrap_or_default().to_lowercase(), u);
            }
        }
        Ok(res)
    }

    fn uid(&self) -> String {
        self.user_field("id")
    }

    pub fn followed_live(&self) -> Res<Vec<Value>> {
        self.get_all("/streams/followed", &[("user_id", self.uid())], 1000)
    }

    pub fn followed_channels(&self) -> Res<Vec<Value>> {
        self.get_all("/channels/followed", &[("user_id", self.uid())], 1000)
    }

    pub fn top_streams(&self, game_id: &str, language: &str) -> Res<Vec<Value>> {
        let mut p = Vec::new();
        if !game_id.is_empty() {
            p.push(("game_id", game_id.to_string()));
        }
        if !language.is_empty() {
            p.push(("language", language.to_string()));
        }
        self.get_all("/streams", &p, 100)
    }

    pub fn top_games(&self) -> Res<Vec<Value>> {
        self.get_all("/games/top", &[], 100)
    }

    pub fn search_channels(&self, q: &str) -> Res<Vec<Value>> {
        self.get("/search/channels", &[("query", q.into()), ("first", "40".into())])
    }

    pub fn search_categories(&self, q: &str) -> Res<Vec<Value>> {
        self.get("/search/categories", &[("query", q.into()), ("first", "40".into())])
    }

    pub fn streams_by_login(&self, logins: &[String]) -> Res<Vec<Value>> {
        let p: Vec<(&str, String)> = logins.iter().take(100).map(|x| ("user_login", x.clone())).collect();
        self.get("/streams", &p)
    }
}
