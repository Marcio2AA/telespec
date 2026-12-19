//! Chat da Twitch via IRC sobre WebSocket (leitura e envio). Uma conexão com vários canais
//! (um por live aberta), numa thread com reconexão automática.

use crate::playback::{GQL_CLIENT_ID, GQL_URL};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::ErrorKind;
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::time::{Duration, Instant};
use telespec_core::chat::{ChatClient, ChatEvent, ChatLine, ChatSink, Part};
use telespec_core::emotes::{Emote, EmoteStore, text_parts};
use telespec_core::util::{Res, err, http, now, rand_range};
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Message, WebSocket};

pub const IRC_URL: &str = "wss://irc-ws.chat.twitch.tv:443";
const IRC_HOST: &str = "irc-ws.chat.twitch.tv:443";
pub const EMOTE_URL: &str = "https://static-cdn.jtvnw.net/emoticons/v2/{}/default/dark/2.0";
pub const DEFAULT_COLORS: [&str; 10] =
    ["#FF4A80", "#FF7070", "#FA8E4B", "#FEE440", "#5FFF77", "#00F5D4", "#00B5FF", "#A0A0FF", "#C59BFF", "#FF7BEA"];
/// espera antes de reconectar
const RECONNECT_DELAY: f64 = 3.0;
/// ao trocar a única live aberta o chat fica sem canais por um instante: espera um pouco
/// antes de desconectar, para não reconectar logo em seguida
const IDLE_CLOSE: f64 = 5.0;

type Ws = WebSocket<MaybeTlsStream<TcpStream>>;

// ---------------------------------------------------------------- IRC

fn unescape_tag(v: &str) -> String {
    v.replace("\\s", " ").replace("\\:", ";").replace("\\\\", "\\").replace("\\r", "").replace("\\n", "")
}

/// Mensagem IRC já separada.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct IrcMessage {
    pub tags: HashMap<String, String>,
    pub prefix: String,
    pub cmd: String,
    pub params: Vec<String>,
}

impl IrcMessage {
    /// Valor da tag ("" se não houver).
    pub fn tag(&self, k: &str) -> &str {
        self.tags.get(k).map(String::as_str).unwrap_or("")
    }
}

/// Separa uma linha IRC: tags (@a=b;c=d), prefixo (:nick!user@host), comando e parâmetros.
pub fn parse_irc(line: &str) -> IrcMessage {
    let mut m = IrcMessage::default();
    let mut line = line;
    if let Some(rest) = line.strip_prefix('@') {
        let (raw, r) = rest.split_once(' ').unwrap_or((rest, ""));
        for kv in raw.split(';') {
            let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
            m.tags.insert(k.to_string(), unescape_tag(v));
        }
        line = r;
    }
    if let Some(rest) = line.strip_prefix(':') {
        let (p, r) = rest.split_once(' ').unwrap_or((rest, ""));
        m.prefix = p.to_string();
        line = r;
    }
    let (head, trailing) = match line.split_once(" :") {
        Some((h, t)) => (h, Some(t)),
        None => (line, None),
    };
    let mut parts = head.split_whitespace();
    m.cmd = parts.next().unwrap_or("").to_string();
    m.params = parts.map(str::to_string).collect();
    if let Some(t) = trailing {
        m.params.push(t.to_string());
    }
    m
}

// ---------------------------------------------------------------- cores

fn rgb_to_hls(r: f64, g: f64, b: f64) -> (f64, f64, f64) {
    let (maxc, minc) = (r.max(g).max(b), r.min(g).min(b));
    let (sumc, rangec) = (maxc + minc, maxc - minc);
    let l = sumc / 2.0;
    if minc == maxc {
        return (0.0, l, 0.0);
    }
    let s = if l <= 0.5 { rangec / sumc } else { rangec / (2.0 - sumc) };
    let (rc, gc, bc) = ((maxc - r) / rangec, (maxc - g) / rangec, (maxc - b) / rangec);
    let h = if r == maxc {
        bc - gc
    } else if g == maxc {
        2.0 + rc - bc
    } else {
        4.0 + gc - rc
    };
    ((h / 6.0).rem_euclid(1.0), l, s)
}

fn hls_to_rgb(h: f64, l: f64, s: f64) -> (f64, f64, f64) {
    if s == 0.0 {
        return (l, l, l);
    }
    let m2 = if l <= 0.5 { l * (1.0 + s) } else { l + s - l * s };
    let m1 = 2.0 * l - m2;
    let v = |hue: f64| {
        let hue = hue.rem_euclid(1.0);
        if hue < 1.0 / 6.0 {
            m1 + (m2 - m1) * hue * 6.0
        } else if hue < 0.5 {
            m2
        } else if hue < 2.0 / 3.0 {
            m1 + (m2 - m1) * (2.0 / 3.0 - hue) * 6.0
        } else {
            m1
        }
    };
    (v(h + 1.0 / 3.0), v(h), v(h - 1.0 / 3.0))
}

/// Clareia cores de nome escuras demais para o fundo escuro (como o site da Twitch faz).
pub fn readable_color(hex_color: &str) -> String {
    let ch = |i: usize| hex_color.get(i..i + 2).and_then(|x| u8::from_str_radix(x, 16).ok());
    let (Some(r), Some(g), Some(b)) = (ch(1), ch(3), ch(5)) else { return hex_color.to_string() };
    let (mut r, mut g, mut b) = (r as f64 / 255.0, g as f64 / 255.0, b as f64 / 255.0);
    let (h, mut l, s) = rgb_to_hls(r, g, b);
    let lum = |r: f64, g: f64, b: f64| 0.2126 * r + 0.7152 * g + 0.0722 * b;
    if lum(r, g, b) >= 0.45 {
        return hex_color.to_string();
    }
    while l < 0.95 && lum(r, g, b) < 0.45 {
        // clareia até ficar legível
        l += 0.03;
        (r, g, b) = hls_to_rgb(h, l, s);
    }
    let c = |x: f64| (x * 255.0).round_ties_even().clamp(0.0, 255.0) as u8;
    format!("#{:02X}{:02X}{:02X}", c(r), c(g), c(b))
}

/// Cor fixa (por login) para quem não escolheu cor.
pub fn default_color(login: &str) -> &'static str {
    let h = login.bytes().fold(5381u32, |a, b| a.wrapping_mul(33) ^ b as u32);
    DEFAULT_COLORS[h as usize % DEFAULT_COLORS.len()]
}

// ---------------------------------------------------------------- mensagens

/// Posições dos emotes nativos da tag `emotes` ("25:0-4,12-16/1902:6-10"): (início, fim, id),
/// em índices de code points, ordenadas.
pub fn emote_ranges(emotes_tag: &str) -> Vec<(usize, usize, String)> {
    let mut ranges = Vec::new();
    if !emotes_tag.is_empty() {
        for part in emotes_tag.split('/') {
            let (eid, pos) = part.split_once(':').unwrap_or((part, ""));
            for p in pos.split(',') {
                let (a, b) = p.split_once('-').unwrap_or((p, ""));
                let digits = |x: &str| !x.is_empty() && x.bytes().all(|c| c.is_ascii_digit());
                if digits(a) && digits(b)
                    && let (Ok(a), Ok(b)) = (a.parse(), b.parse()) {
                        ranges.push((a, b, eid.to_string()));
                    }
            }
        }
    }
    ranges.sort();
    ranges
}

/// Divide a mensagem em partes para o FlexboxLayout: texto ("palavra ") e emotes (Twitch pelas
/// posições da tag; 7TV/BTTV/FFZ por palavra). Emotes animados (GIF/WebP) se mexem na interface.
pub fn message_parts(text: &str, emotes_tag: &str, third_party: &HashMap<String, Emote>) -> Vec<Part> {
    let chars: Vec<char> = text.chars().collect();
    let slice = |a: usize, b: usize| -> String { chars[a.min(chars.len())..b.min(chars.len()).max(a.min(chars.len()))].iter().collect() };
    let mut parts = Vec::new();
    let mut i = 0usize;
    for (a, b, eid) in emote_ranges(emotes_tag) {
        if a < i {
            continue;
        }
        text_parts(&slice(i, a), third_party, &mut parts);
        parts.push(Part::emote(slice(a, b + 1), EMOTE_URL.replace("{}", &eid), 28, 28));
        i = b + 1;
    }
    text_parts(&slice(i, chars.len()), third_party, &mut parts);
    parts
}

// ---------------------------------------------------------------- insígnias

type Badges = Arc<HashMap<String, String>>;

fn parse_badges(list: &Value) -> HashMap<String, String> {
    list.as_array()
        .map(|a| {
            a.iter()
                .filter_map(|b| {
                    let (s, v, u) = (b["setID"].as_str()?, b["version"].as_str()?, b["imageURL"].as_str()?);
                    Some((format!("{s}/{v}"), u.to_string()))
                })
                .collect()
        })
        .unwrap_or_default()
}

fn gql(query: &str) -> Res<Value> {
    let r = http().post(GQL_URL).header("Client-ID", GQL_CLIENT_ID).json(&json!({"query": query})).send().map_err(err)?;
    if !r.status().is_success() {
        return Err(format!("a Twitch respondeu {}", r.status().as_u16()));
    }
    r.json().map_err(err)
}

/// Insígnias globais ("set/versão" -> URL), baixadas uma vez em segundo plano.
fn global_badges() -> Badges {
    static G: Mutex<(Option<Badges>, bool)> = Mutex::new((None, false));
    let mut g = G.lock().unwrap();
    if !g.1 {
        g.1 = true;
        std::thread::spawn(|| {
            match gql("query{badges{setID version imageURL(size:DOUBLE)}}") {
                Ok(v) => {
                    let b = parse_badges(&v["data"]["badges"]);
                    log::debug!("insígnias globais: {}", b.len());
                    G.lock().unwrap().0 = Some(Arc::new(b));
                }
                Err(e) => {
                    log::debug!("insígnias globais: {e}");
                    G.lock().unwrap().1 = false; // tenta de novo na próxima mensagem
                }
            }
        });
    }
    g.0.clone().unwrap_or_default()
}

fn channel_badges(room_id: &str) -> HashMap<String, String> {
    if room_id.is_empty() || !room_id.bytes().all(|c| c.is_ascii_digit()) {
        return HashMap::new();
    }
    match gql(&format!("query{{user(id:\"{room_id}\"){{broadcastBadges{{setID version imageURL(size:DOUBLE)}}}}}}")) {
        Ok(v) => parse_badges(&v["data"]["user"]["broadcastBadges"]),
        Err(e) => {
            log::debug!("insígnias do canal {room_id}: {e}");
            HashMap::new()
        }
    }
}

/// URLs das insígnias da tag `badges` ("broadcaster/1,subscriber/12"): do canal, senão globais.
pub fn badge_urls(tag: &str, channel: &HashMap<String, String>, global: &HashMap<String, String>) -> Vec<String> {
    tag.split(',').filter(|b| !b.is_empty()).filter_map(|b| channel.get(b).or_else(|| global.get(b)).cloned()).collect()
}

// ---------------------------------------------------------------- cliente

/// Estado de um canal dentro da conexão IRC: emotes, room-id e insígnias.
struct Channel {
    login: String,
    refs: u32,
    emotes: EmoteStore,
    room_id: String,
    badges: Badges,
    /// já mostrou alguma linha (o "Bem-vindo" só aparece no chat vazio)
    had_lines: bool,
}

#[derive(Default)]
struct State {
    channels: HashMap<String, Channel>,
    token: String,
    nick: String,
    me_name: String,
    me_color: String,
    connected: bool,
    auth_failures: u32,
    out: Option<mpsc::Sender<String>>,
    /// fecha a conexão atual (reconecta depois, se ainda houver canais)
    restart: bool,
    /// entrou num canal com a conexão caída: conecta já, sem esperar
    connect_now: bool,
    empty_since: Option<f64>,
}

/// Uma conexão IRC com vários canais (um por live aberta).
pub struct TwitchChat {
    sink: ChatSink,
    st: Mutex<State>,
    cv: Condvar,
    me: Weak<TwitchChat>,
    /// raids dos canais abertos (Hermes), avisadas pelo mesmo sink
    raids: Arc<crate::raids::RaidWatch>,
}

fn line(room: &str, l: ChatLine) -> ChatEvent {
    ChatEvent::Line { room: room.to_string(), line: l }
}

fn system(text: impl Into<String>) -> ChatLine {
    ChatLine { system: true, text: text.into(), ..Default::default() }
}

impl TwitchChat {
    /// Cria o cliente (anônimo) e a thread da conexão; só conecta quando entrar num canal.
    pub fn new(sink: ChatSink) -> Arc<TwitchChat> {
        let raids = crate::raids::RaidWatch::new(sink.clone());
        let c = Arc::new_cyclic(|me| TwitchChat {
            raids,
            sink,
            st: Mutex::new(State { me_color: "#9146FF".into(), ..Default::default() }),
            cv: Condvar::new(),
            me: me.clone(),
        });
        let w = c.clone();
        let _ = std::thread::Builder::new().name("twitch-chat".into()).spawn(move || w.worker());
        c
    }

    /// Identidade para enviar mensagens (token do app com chat:edit); "" volta ao anônimo.
    /// Se mudou, reconecta com a nova identidade.
    pub fn set_identity(&self, token: &str, login: &str, display: &str) {
        {
            let mut st = self.st.lock().unwrap();
            let changed = (token, login) != (st.token.as_str(), st.nick.as_str());
            st.token = token.to_string();
            st.nick = login.to_string();
            st.me_name = if display.is_empty() { login.to_string() } else { display.to_string() };
            if changed && st.out.is_some() {
                st.restart = true; // reconecta com a nova identidade
            }
        }
        (self.sink)(ChatEvent::ConnectedChanged);
    }

    fn emit(&self, evs: Vec<ChatEvent>) {
        for e in evs {
            (self.sink)(e);
        }
    }

    // ---------- conexão ----------
    fn worker(self: Arc<Self>) {
        loop {
            {
                let mut st = self.st.lock().unwrap();
                while st.channels.is_empty() {
                    st = self.cv.wait(st).unwrap();
                }
                st.restart = false;
                st.connect_now = false;
            }
            match connect() {
                Ok(ws) => self.run(ws),
                Err(e) => log::info!("chat da Twitch: {e}"),
            }
            let was = {
                let mut st = self.st.lock().unwrap();
                st.out = None;
                std::mem::replace(&mut st.connected, false)
            };
            if was {
                (self.sink)(ChatEvent::ConnectedChanged);
            }
            // espera um pouco antes de reconectar (ou já, se entrou num canal novo)
            let deadline = Instant::now() + Duration::from_secs_f64(RECONNECT_DELAY);
            let mut st = self.st.lock().unwrap();
            while !st.channels.is_empty() && !st.connect_now {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    break;
                }
                st = self.cv.wait_timeout(st, left).unwrap().0;
            }
        }
    }

    fn run(&self, mut ws: Ws) {
        let (tx, rx) = mpsc::channel::<String>();
        let mut first = vec!["CAP REQ :twitch.tv/tags twitch.tv/commands".to_string()];
        {
            let mut st = self.st.lock().unwrap();
            if st.token.is_empty() {
                first.push(format!("NICK justinfan{}", rand_range(10000, 99999)));
            } else {
                first.push(format!("PASS oauth:{}", st.token));
                first.push(format!("NICK {}", st.nick));
            }
            if !st.channels.is_empty() {
                let mut chans: Vec<String> = st.channels.keys().map(|c| format!("#{c}")).collect();
                chans.sort();
                first.push(format!("JOIN {}", chans.join(",")));
            }
            st.out = Some(tx);
            st.connected = true;
        }
        (self.sink)(ChatEvent::ConnectedChanged);
        for m in first {
            if ws.send(Message::text(m)).is_err() {
                return;
            }
        }
        let mut last_rx = Instant::now();
        let mut pinged = false;
        loop {
            while let Ok(m) = rx.try_recv() {
                if let Err(e) = ws.send(Message::text(m)) {
                    log::info!("chat da Twitch: envio falhou: {e}");
                    return;
                }
            }
            {
                let st = self.st.lock().unwrap();
                let idle = st.channels.is_empty() && st.empty_since.is_some_and(|t| now() - t >= IDLE_CLOSE);
                if st.restart || idle {
                    break;
                }
            }
            match ws.read() {
                Ok(Message::Text(t)) => {
                    last_rx = Instant::now();
                    pinged = false;
                    let (replies, close) = self.on_text(t.as_str());
                    for r in replies {
                        let _ = ws.send(Message::text(r));
                    }
                    if close {
                        break;
                    }
                }
                Ok(Message::Close(_)) => return,
                Ok(_) => last_rx = Instant::now(),
                Err(tungstenite::Error::Io(e)) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
                Err(e) => {
                    log::info!("chat da Twitch caiu: {e}");
                    return;
                }
            }
            // a Twitch manda PING a cada ~5 min; sem nada por muito tempo, testa a conexão
            let quiet = last_rx.elapsed();
            if quiet > Duration::from_secs(400) {
                log::info!("chat da Twitch sem resposta, reconectando");
                return;
            }
            if quiet > Duration::from_secs(330) && !pinged {
                pinged = true;
                let _ = ws.send(Message::text("PING :tmi.twitch.tv"));
            }
        }
        let _ = ws.close(None);
        let _ = ws.flush();
    }

    fn chan_key(st: &State, params: &[String]) -> Option<String> {
        let c = params.first()?.strip_prefix('#')?.to_lowercase();
        st.channels.contains_key(&c).then_some(c)
    }

    /// Trata um quadro do servidor; devolve (respostas a enviar, fechar a conexão).
    fn on_text(&self, data: &str) -> (Vec<String>, bool) {
        let mut replies = Vec::new();
        let mut close = false;
        let mut evs = Vec::new();
        let mut st = self.st.lock().unwrap();
        for raw in data.split("\r\n") {
            if raw.is_empty() {
                continue;
            }
            let m = parse_irc(raw);
            let p = &m.params;
            match m.cmd.as_str() {
                "PING" => {
                    replies.push("PONG :tmi.twitch.tv".into());
                    continue;
                }
                "RECONNECT" => {
                    close = true;
                    continue;
                }
                _ => {}
            }
            let key = Self::chan_key(&st, p);
            match (m.cmd.as_str(), key) {
                ("PRIVMSG", Some(k)) if p.len() >= 2 => {
                    let ch = st.channels.get_mut(&k).unwrap();
                    ch.had_lines = true;
                    evs.push(line(&k, privmsg_line(ch, &m, &p[1])));
                }
                ("USERNOTICE", Some(k)) => {
                    let ch = st.channels.get_mut(&k).unwrap();
                    let sys = m.tag("system-msg").to_string();
                    if !sys.is_empty() {
                        ch.had_lines = true;
                        evs.push(line(&k, system(sys)));
                    }
                    if p.len() >= 2 {
                        // mensagem que o usuário escreveu junto (sub, anúncio...)
                        let user = if m.tag("display-name").is_empty() { m.tag("login") } else { m.tag("display-name") };
                        ch.had_lines = true;
                        evs.push(line(
                            &k,
                            ChatLine {
                                name: user.to_string(),
                                text: p[1].clone(),
                                system: true,
                                login: m.tag("login").to_string(),
                                id: m.tag("id").to_string(),
                                parts: message_parts(&p[1], m.tag("emotes"), &ch.emotes.map()),
                                badges: badge_urls(m.tag("badges"), &ch.badges, &global_badges()),
                                ..Default::default()
                            },
                        ));
                    }
                }
                ("CLEARMSG", Some(k)) => {
                    evs.push(ChatEvent::Deleted { room: k, msg_id: m.tag("target-msg-id").into(), login: String::new() });
                }
                ("CLEARCHAT", Some(k)) => {
                    if p.len() >= 2 {
                        evs.push(ChatEvent::Deleted { room: k, msg_id: String::new(), login: p[1].to_lowercase() });
                    } else {
                        evs.push(ChatEvent::Clear { room: k.clone() });
                        evs.push(line(&k, system("O chat foi limpo por um moderador.")));
                    }
                }
                ("USERSTATE", _) => {
                    let c = if m.tag("color").is_empty() { st.me_color.clone() } else { m.tag("color").to_string() };
                    st.me_color = readable_color(&c);
                    if !m.tag("display-name").is_empty() {
                        st.me_name = m.tag("display-name").to_string();
                    }
                }
                ("GLOBALUSERSTATE", _) => st.auth_failures = 0,
                ("NOTICE", key) if !p.is_empty() => {
                    let text = p.last().unwrap();
                    let low = text.to_lowercase();
                    if low.contains("authentication failed") || low.contains("improperly formatted auth") {
                        st.auth_failures += 1;
                        if st.auth_failures <= 2 {
                            evs.push(ChatEvent::AuthFailed);
                        } else {
                            // desiste de logar e fica só lendo
                            st.token.clear();
                            close = true;
                            evs.push(ChatEvent::ConnectedChanged);
                        }
                        continue;
                    }
                    let targets: Vec<String> = match key {
                        Some(k) => vec![k],
                        None if p[0].starts_with('#') => vec![],
                        None => st.channels.keys().cloned().collect(),
                    };
                    for t in targets {
                        if let Some(ch) = st.channels.get_mut(&t) {
                            ch.had_lines = true;
                        }
                        evs.push(line(&t, system(text.clone())));
                    }
                }
                ("ROOMSTATE", Some(k)) => {
                    let ch = st.channels.get_mut(&k).unwrap();
                    let rid = m.tag("room-id").to_string();
                    if !rid.is_empty() && rid != ch.room_id {
                        ch.room_id = rid.clone();
                        ch.emotes.set_channel(&rid, "twitch", None); // 7TV/BTTV/FFZ do canal
                        let me = self.me.clone();
                        std::thread::spawn(move || {
                            let b = Arc::new(channel_badges(&rid));
                            if let Some(me) = me.upgrade() {
                                let mut st = me.st.lock().unwrap();
                                if let Some(ch) = st.channels.get_mut(&k)
                                    && ch.room_id == rid {
                                        ch.badges = b;
                                    }
                            }
                        });
                    }
                    if !ch.had_lines {
                        ch.had_lines = true;
                        evs.push(line(&ch.login, system(format!("Bem-vindo ao chat de {}!", ch.login))));
                    }
                }
                _ => {}
            }
        }
        drop(st);
        self.emit(evs);
        (replies, close)
    }
}

fn privmsg_line(ch: &Channel, m: &IrcMessage, text: &str) -> ChatLine {
    let mut text = text;
    let action = text.starts_with("\x01ACTION ") && text.ends_with('\x01') && text.len() >= 9;
    if action {
        text = &text[8..text.len() - 1];
    }
    let login = m.prefix.split('!').next().unwrap_or("").to_string();
    let name = if m.tag("display-name").is_empty() { login.clone() } else { m.tag("display-name").to_string() };
    let color = readable_color(if m.tag("color").is_empty() { default_color(&login) } else { m.tag("color") });
    ChatLine {
        name,
        color,
        text: text.to_string(),
        system: false,
        id: m.tag("id").to_string(),
        parts: message_parts(text, m.tag("emotes"), &ch.emotes.map()),
        italic: action,
        reply: !m.tag("reply-parent-msg-id").is_empty(),
        badges: badge_urls(m.tag("badges"), &ch.badges, &global_badges()),
        login,
    }
}

fn connect() -> Res<Ws> {
    let addrs: Vec<_> = IRC_HOST.to_socket_addrs().map_err(|e| format!("não achei o servidor do chat: {e}"))?.collect();
    let mut last = String::from("sem endereço");
    for a in addrs {
        match TcpStream::connect_timeout(&a, Duration::from_secs(10)) {
            Ok(tcp) => {
                let _ = tcp.set_read_timeout(Some(Duration::from_secs(10)));
                let _ = tcp.set_write_timeout(Some(Duration::from_secs(10)));
                let raw = tcp.try_clone().map_err(err)?;
                let (ws, _) = tungstenite::client_tls(IRC_URL, tcp).map_err(|e| format!("falha ao conectar ao chat: {e}"))?;
                // leitura com prazo curto: a mesma thread também envia
                let _ = raw.set_read_timeout(Some(Duration::from_millis(200)));
                return Ok(ws);
            }
            Err(e) => last = e.to_string(),
        }
    }
    Err(format!("falha ao conectar ao chat: {last}"))
}

impl ChatClient for TwitchChat {
    fn join(&self, room: &str) {
        let c = room.to_lowercase();
        let mut st = self.st.lock().unwrap();
        if let Some(ch) = st.channels.get_mut(&c) {
            ch.refs += 1;
            return;
        }
        st.empty_since = None;
        self.raids.watch(&c);
        st.channels.insert(
            c.clone(),
            Channel {
                login: c.clone(),
                refs: 1,
                emotes: EmoteStore::new(),
                room_id: String::new(),
                badges: Badges::default(),
                had_lines: false,
            },
        );
        global_badges();
        if let (true, Some(out)) = (st.connected, st.out.as_ref()) {
            let _ = out.send(format!("JOIN #{c}"));
        } else {
            st.connect_now = true;
            self.cv.notify_all();
        }
    }

    fn part(&self, room: &str) {
        let c = room.to_lowercase();
        let mut st = self.st.lock().unwrap();
        let Some(ch) = st.channels.get_mut(&c) else { return };
        ch.refs = ch.refs.saturating_sub(1);
        if ch.refs > 0 {
            return;
        }
        st.channels.remove(&c);
        self.raids.unwatch(&c);
        if let (true, Some(out)) = (st.connected, st.out.as_ref()) {
            let _ = out.send(format!("PART #{c}"));
        }
        if st.channels.is_empty() {
            st.empty_since = Some(now());
        }
    }

    fn leave(&self) {
        let mut st = self.st.lock().unwrap();
        let chans: Vec<String> = st.channels.drain().map(|x| x.0).collect();
        for c in &chans {
            self.raids.unwatch(c);
        }
        if let (true, Some(out)) = (st.connected, st.out.as_ref()) {
            for c in &chans {
                let _ = out.send(format!("PART #{c}"));
            }
        }
        if !chans.is_empty() {
            st.empty_since = Some(now());
        }
    }

    fn send(&self, room: &str, text: &str) {
        let text = text.trim();
        let c = room.to_lowercase();
        let ev = {
            let st = self.st.lock().unwrap();
            let Some(ch) = st.channels.get(&c) else { return };
            if text.is_empty() {
                return;
            }
            match st.out.as_ref() {
                Some(out) if st.connected && !st.token.is_empty() => {
                    if out.send(format!("PRIVMSG #{} :{text}", ch.login)).is_err() {
                        ChatEvent::SendFailed { room: c.clone(), error: "o chat da Twitch desconectou".into() }
                    } else {
                        // a Twitch não devolve a própria mensagem: eco local
                        line(
                            &c,
                            ChatLine {
                                name: st.me_name.clone(),
                                color: st.me_color.clone(),
                                text: text.to_string(),
                                login: st.nick.clone(),
                                parts: message_parts(text, "", &ch.emotes.map()),
                                ..Default::default()
                            },
                        )
                    }
                }
                _ => ChatEvent::SendFailed {
                    room: c.clone(),
                    error: if st.token.is_empty() {
                        "entre com a Twitch para enviar mensagens".into()
                    } else {
                        "o chat da Twitch está desconectado".into()
                    },
                },
            }
        };
        (self.sink)(ev);
    }

    fn connected(&self) -> bool {
        self.st.lock().unwrap().connected
    }

    fn can_send(&self) -> bool {
        let st = self.st.lock().unwrap();
        st.connected && !st.token.is_empty()
    }

    fn notice(&self, room: &str, text: &str) {
        let c = room.to_lowercase();
        if let Some(ch) = self.st.lock().unwrap().channels.get_mut(&c) {
            ch.had_lines = true;
        }
        (self.sink)(line(&c, system(text)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn irc_privmsg() {
        let raw = "@badge-info=subscriber/8;badges=subscriber/6,premium/1;color=#1E90FF;display-name=Fulano;emotes=25:0-4;id=abc-123;reply-parent-msg-id=xyz;room-id=12345;system-msg=Fulano\\sse\\sinscreveu\\:\\s1\\\\2 :fulano!fulano@fulano.tmi.twitch.tv PRIVMSG #canal :Kappa oi : tudo";
        let m = parse_irc(raw);
        assert_eq!(m.cmd, "PRIVMSG");
        assert_eq!(m.prefix, "fulano!fulano@fulano.tmi.twitch.tv");
        assert_eq!(m.params, vec!["#canal", "Kappa oi : tudo"]);
        assert_eq!(m.tag("display-name"), "Fulano");
        assert_eq!(m.tag("badges"), "subscriber/6,premium/1");
        assert_eq!(m.tag("system-msg"), "Fulano se inscreveu; 1\\2");
        assert_eq!(m.tag("emotes"), "25:0-4");
        assert_eq!(m.tag("nada"), "");
    }

    #[test]
    fn irc_simples() {
        assert_eq!(parse_irc("PING :tmi.twitch.tv"), IrcMessage {
            cmd: "PING".into(),
            params: vec!["tmi.twitch.tv".into()],
            ..Default::default()
        });
        let m = parse_irc(":tmi.twitch.tv CLEARCHAT #canal :fulano");
        assert_eq!((m.cmd.as_str(), m.params.len()), ("CLEARCHAT", 2));
        let m = parse_irc("@room-id=1;slow=0 :tmi.twitch.tv ROOMSTATE #canal");
        assert_eq!(m.params, vec!["#canal"]);
        assert_eq!(m.tag("slow"), "0");
        let m = parse_irc("@msg-id=x :tmi.twitch.tv NOTICE * :Login authentication failed");
        assert_eq!(m.params, vec!["*", "Login authentication failed"]);
    }

    #[test]
    fn posicoes_dos_emotes() {
        assert_eq!(emote_ranges("25:0-4,12-16/1902:6-10"), vec![
            (0, 4, "25".to_string()),
            (6, 10, "1902".to_string()),
            (12, 16, "25".to_string())
        ]);
        assert!(emote_ranges("").is_empty());
        assert!(emote_ranges("25:x-4").is_empty());
    }

    #[test]
    fn partes_em_code_points() {
        // "é" e o emoji contam como 1 posição cada (code points), não bytes
        let text = "olá 😀 Kappa fim";
        let p = message_parts(text, "25:6-10", &HashMap::new());
        let t: Vec<(bool, &str)> = p.iter().map(|x| (x.emote, x.text.as_str())).collect();
        assert_eq!(t, vec![(false, "olá "), (false, "😀 "), (true, "Kappa"), (false, " "), (false, "fim")]);
        assert_eq!(p[2].url, "https://static-cdn.jtvnw.net/emoticons/v2/25/default/dark/2.0");
        assert_eq!((p[2].w, p[2].h), (28, 28));
    }

    #[test]
    fn partes_mistas() {
        let mut m = HashMap::new();
        m.insert("catJAM".to_string(), Emote { name: "catJAM".into(), url: "https://7tv/x".into(), width: 28, height: 28, zero_width: false });
        // sobreposição é ignorada; posição além do fim é cortada
        let p = message_parts("Kappa catJAM Kappa", "25:0-4,2-3,13-30", &m);
        let t: Vec<(bool, &str)> = p.iter().map(|x| (x.emote, x.text.as_str())).collect();
        assert_eq!(t, vec![(true, "Kappa"), (false, " "), (true, "catJAM"), (false, " "), (true, "Kappa")]);
    }

    #[test]
    fn cores() {
        assert_eq!(readable_color("#FFFFFF"), "#FFFFFF");
        assert_eq!(readable_color("#00F5D4"), "#00F5D4");
        let c = readable_color("#0000FF");
        assert_ne!(c, "#0000FF");
        assert!(c.starts_with('#') && c.len() == 7);
        assert_eq!(readable_color("lixo"), "lixo");
        assert!(DEFAULT_COLORS.contains(&default_color("fulano")));
    }

    #[test]
    fn insignias() {
        let v = json!([{"setID": "subscriber", "version": "6", "imageURL": "u6"}, {"setID": "premium", "version": "1", "imageURL": "p"}]);
        let g = parse_badges(&v);
        let mut c = HashMap::new();
        c.insert("subscriber/6".to_string(), "canal6".to_string());
        assert_eq!(badge_urls("subscriber/6,premium/1,x/1", &c, &g), vec!["canal6", "p"]);
        assert!(badge_urls("", &c, &g).is_empty());
    }

    #[test]
    #[ignore]
    fn chat_ao_vivo() {
        let login = crate::playback::tests::live_login();
        let (tx, rx) = mpsc::channel::<ChatLine>();
        let tx = Mutex::new(tx);
        let chat = TwitchChat::new(Arc::new(move |e| {
            if let ChatEvent::Line { line, .. } = e {
                let _ = tx.lock().unwrap().send(line);
            }
        }));
        chat.join(&login);
        let first = rx.recv_timeout(Duration::from_secs(20)).expect("sem mensagens");
        assert!(first.system);
        println!("{}", first.text);
        // algumas mensagens de verdade (partes, cor, insígnias)
        for _ in 0..3 {
            let l = rx.recv_timeout(Duration::from_secs(30)).expect("sem mensagens do chat");
            println!("{} {} {:?} {:?}", l.name, l.color, l.badges, l.parts.iter().map(|p| (p.emote, &p.text)).collect::<Vec<_>>());
            assert!(!l.parts.is_empty() || l.system);
        }
        assert!(chat.connected());
        assert!(!chat.can_send());
        chat.leave();
    }
}
