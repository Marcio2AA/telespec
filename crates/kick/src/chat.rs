//! Chat da Kick: leitura pelo WebSocket do Pusher (uma conexão, vários canais) e envio pela API
//! oficial, com o login do usuário (auth.rs). (porte do KickChat/KickRoom de kick.py)

use crate::api::{PusherServer, chat_connection, emote_url, id_str};
use crate::auth::KickAuth;
use regex::Regex;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};
use telespec_core::chat::{ChatClient, ChatEvent, ChatLine, ChatSink, Part, readable_color};
use telespec_core::emotes::{Emote, EmoteStore, text_parts};

/// Cores dos nomes sem cor definida (as mesmas do chat do Palco).
const DEFAULT_COLORS: [&str; 10] =
    ["#FF4A80", "#FF7070", "#FA8E4B", "#FEE440", "#5FFF77", "#00F5D4", "#00B5FF", "#A0A0FF", "#C59BFF", "#FF7BEA"];
/// Espera antes de reconectar.
const RECONNECT: Duration = Duration::from_secs(3);
/// Sem salas abertas por este tempo, fecha a conexão.
const IDLE_CLOSE: Duration = Duration::from_secs(5);
/// Sem nada do servidor por este tempo, manda um pusher:ping...
const PING_AFTER: Duration = Duration::from_secs(120);
/// ...e por este, considera a conexão morta e reconecta.
const DEAD_AFTER: Duration = Duration::from_secs(150);

fn emote_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\[emote:(\d+):([^\]]*)\]").unwrap())
}

/// Texto da Kick ([emote:ID:nome] no meio) -> partes (emotes da Kick + 7TV/globais de `third_party`).
pub fn message_parts(text: &str, third_party: &HashMap<String, Emote>) -> Vec<Part> {
    let mut parts = Vec::new();
    let mut i = 0;
    for m in emote_re().captures_iter(text) {
        let all = m.get(0).unwrap();
        if all.start() > i {
            text_parts(&text[i..all.start()], third_party, &mut parts);
        }
        parts.push(Part::emote(&m[2], emote_url(&m[1]), 28, 28));
        i = all.end();
    }
    if i < text.len() {
        text_parts(&text[i..], third_party, &mut parts);
    }
    parts
}

/// Texto puro da mensagem (emotes viram o nome).
fn plain_text(text: &str) -> String {
    emote_re().replace_all(text, "$2").into_owned()
}

fn room_of_channel(channel: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"^chatrooms\.(\d+)\.v2$").unwrap());
    re.captures(channel).map(|c| c[1].to_string())
}

/// Tópico do canal (`channel.<id>`): é por ele que vem o host/raid para outro canal.
fn channel_of_topic(channel: &str) -> Option<String> {
    let id = channel.strip_prefix("channel.")?;
    (!id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())).then(|| id.to_string())
}

fn chat_topic(chatroom_id: &str) -> String {
    format!("chatrooms.{chatroom_id}.v2")
}

fn channel_topic(channel_id: &str) -> String {
    format!("channel.{channel_id}")
}

/// Host/raid (`ChatMoveToSupportedChannelEvent`): (slug, nome) do canal de destino.
/// O site ignora quando o destino é o próprio canal.
pub fn host_target(data: &Value, own_slug: &str) -> Option<(String, String)> {
    let h = data.get("hosted")?;
    let slug = h.get("slug").and_then(|v| v.as_str()).unwrap_or("").to_lowercase();
    if slug.is_empty() || slug == own_slug.to_lowercase() {
        return None;
    }
    let name = h.get("username").and_then(|v| v.as_str()).filter(|x| !x.is_empty()).unwrap_or(&slug).to_string();
    Some((slug, name))
}

fn default_color(login: &str) -> &'static str {
    let h = login.bytes().fold(0xcbf29ce484222325u64, |a, b| (a ^ b as u64).wrapping_mul(0x100000001b3));
    DEFAULT_COLORS[(h % DEFAULT_COLORS.len() as u64) as usize]
}

fn system_line(text: &str) -> ChatLine {
    ChatLine { text: text.into(), system: true, parts: vec![Part::text(text)], ..Default::default() }
}

struct Room {
    slug: String,
    emotes: EmoteStore,
    chatroom_id: String,
    channel_id: String,
    /// do dono do canal: o envio pela API oficial usa este id
    user_id: String,
    subscribed: bool,
    /// `channel.<id>` assinado (host/raid); vazio = não
    channel_sub: String,
    /// quantas vezes a sala foi aberta
    refs: u32,
    /// só tem o aviso "Conectando…" (é trocado pelo "Bem-vindo")
    fresh: bool,
}

#[derive(Default)]
struct St {
    rooms: HashMap<String, Room>,
    server: Option<PusherServer>,
    connected: bool,
    /// fila de saída do WebSocket da conexão atual
    tx: Option<Sender<String>>,
    /// a thread da conexão está rodando
    running: bool,
}

/// Cliente do chat da Kick (implementa `ChatClient`).
pub struct KickChat {
    sink: ChatSink,
    auth: Arc<KickAuth>,
    st: Mutex<St>,
    me: Weak<KickChat>,
}

fn sub_msg(event: &str, topic: &str) -> String {
    let mut data = json!({"channel": topic});
    if event == "pusher:subscribe" {
        data["auth"] = json!("");
    }
    json!({"event": event, "data": data}).to_string()
}

impl KickChat {
    /// Cria o cliente; ele avisa tudo por `sink` (de qualquer thread).
    pub fn new(sink: ChatSink, auth: Arc<KickAuth>) -> Arc<KickChat> {
        Arc::new_cyclic(|me| KickChat { sink, auth, st: Mutex::new(St::default()), me: me.clone() })
    }

    /// O login da Kick mudou: o app relê `can_send()`.
    pub fn auth_changed(&self) {
        (self.sink)(ChatEvent::ConnectedChanged);
    }

    /// Chamado quando os dados do canal chegam: guarda os ids e assina a sala do chat.
    pub fn set_room(&self, slug: &str, chatroom_id: &str, channel_id: &str, user_id: &str) {
        let mut st = self.st.lock().unwrap();
        let connected = st.connected;
        let tx = st.tx.clone();
        let Some(room) = st.rooms.get_mut(&slug.to_lowercase()) else { return };
        if chatroom_id.is_empty() {
            return;
        }
        if room.subscribed && room.chatroom_id != chatroom_id {
            if let Some(tx) = &tx {
                let _ = tx.send(sub_msg("pusher:unsubscribe", &chat_topic(&room.chatroom_id)));
            }
            room.subscribed = false;
        }
        if !room.channel_sub.is_empty() && room.channel_sub != channel_id {
            if let Some(tx) = &tx {
                let _ = tx.send(sub_msg("pusher:unsubscribe", &channel_topic(&room.channel_sub)));
            }
            room.channel_sub.clear();
        }
        let new_user = room.user_id != user_id;
        room.chatroom_id = chatroom_id.into();
        room.channel_id = channel_id.into();
        room.user_id = user_id.into();
        if !user_id.is_empty() && new_user {
            room.emotes.set_channel(user_id, "kick", None);
        }
        if connected {
            if let Some(tx) = &tx {
                Self::subscribe(room, tx);
            }
            return;
        }
        if !st.running {
            st.running = true;
            self.spawn();
        }
    }

    fn subscribe(room: &mut Room, tx: &Sender<String>) {
        if !room.chatroom_id.is_empty() && !room.subscribed {
            let _ = tx.send(sub_msg("pusher:subscribe", &chat_topic(&room.chatroom_id)));
            room.subscribed = true;
        }
        if !room.channel_id.is_empty() && room.channel_sub.is_empty() {
            let _ = tx.send(sub_msg("pusher:subscribe", &channel_topic(&room.channel_id)));
            room.channel_sub = room.channel_id.clone();
        }
    }

    fn emit_line(&self, slug: &str, line: ChatLine) {
        if let Some(r) = self.st.lock().unwrap().rooms.get_mut(slug) {
            r.fresh = false;
        }
        (self.sink)(ChatEvent::Line { room: slug.into(), line });
    }

    fn system(&self, slug: &str, text: &str) {
        self.emit_line(slug, system_line(text));
    }

    fn queue(&self, msg: String) {
        if let Some(tx) = &self.st.lock().unwrap().tx {
            let _ = tx.send(msg);
        }
    }

    fn remove_room(&self, slug: &str, force: bool) {
        let mut st = self.st.lock().unwrap();
        let Some(room) = st.rooms.get_mut(slug) else { return };
        if !force && room.refs > 1 {
            room.refs -= 1;
            return;
        }
        let room = st.rooms.remove(slug).unwrap();
        if st.connected {
            if let Some(tx) = &st.tx {
                if room.subscribed {
                    let _ = tx.send(sub_msg("pusher:unsubscribe", &chat_topic(&room.chatroom_id)));
                }
                if !room.channel_sub.is_empty() {
                    let _ = tx.send(sub_msg("pusher:unsubscribe", &channel_topic(&room.channel_sub)));
                }
            }
        }
        // sem salas, a thread fecha a conexão depois de IDLE_CLOSE
    }

    // ---------- conexão (uma thread com reconexão)

    fn spawn(&self) {
        let Some(me) = self.me.upgrade() else { return };
        let r = std::thread::Builder::new().name("kick-chat".into()).spawn(move || me.run());
        if r.is_err() {
            self.st.lock().unwrap().running = false;
        }
    }

    fn run(&self) {
        loop {
            let (channel_id, server) = {
                let mut st = self.st.lock().unwrap();
                let first = st.rooms.values().find(|r| !r.chatroom_id.is_empty()).map(|r| r.channel_id.clone());
                let Some(cid) = first else {
                    st.running = false;
                    return;
                };
                (cid, st.server.clone())
            };
            let server = match server {
                Some(s) => s,
                None => {
                    let s = chat_connection(&channel_id);
                    log::info!("chat da Kick: pusher {} ({})", s.app_key, s.cluster);
                    self.st.lock().unwrap().server = Some(s.clone());
                    s
                }
            };
            let (tx, rx) = channel();
            self.st.lock().unwrap().tx = Some(tx);
            if let Err(e) = self.session(&server, rx) {
                log::info!("chat da Kick: {e}");
            }
            // desconectou
            let again = {
                let mut st = self.st.lock().unwrap();
                st.tx = None;
                let was = st.connected;
                st.connected = false;
                for r in st.rooms.values_mut() {
                    r.subscribed = false;
                    r.channel_sub.clear();
                }
                if !was && !st.rooms.is_empty() {
                    st.server = None; // nem chegou a conectar: a chave pode ter mudado; pergunta de novo
                }
                if st.rooms.is_empty() {
                    st.running = false;
                }
                !st.rooms.is_empty()
            };
            (self.sink)(ChatEvent::ConnectedChanged);
            if !again {
                return;
            }
            std::thread::sleep(RECONNECT);
        }
    }

    /// Uma conexão do WebSocket, até cair (ou fechar por falta de salas).
    fn session(&self, server: &PusherServer, rx: Receiver<String>) -> Result<(), String> {
        let url = server.ws_url();
        let host = format!("ws-{}.pusher.com", server.cluster);
        let addr = (host.as_str(), 443)
            .to_socket_addrs()
            .map_err(|e| format!("DNS: {e}"))?
            .next()
            .ok_or("DNS sem endereço")?;
        let stream = TcpStream::connect_timeout(&addr, Duration::from_secs(10)).map_err(|e| e.to_string())?;
        let sock = stream.try_clone().map_err(|e| e.to_string())?;
        let _ = sock.set_read_timeout(Some(Duration::from_secs(10)));
        let _ = sock.set_write_timeout(Some(Duration::from_secs(10)));
        let (mut ws, _) = tungstenite::client_tls(url.as_str(), stream).map_err(|e| e.to_string())?;
        let _ = sock.set_read_timeout(Some(Duration::from_millis(250)));
        let mut last_rx = Instant::now();
        let mut pinged = false;
        let mut empty_since: Option<Instant> = None;
        loop {
            match ws.read() {
                Ok(tungstenite::Message::Text(t)) => {
                    last_rx = Instant::now();
                    pinged = false;
                    self.on_text(t.as_str());
                }
                Ok(tungstenite::Message::Close(_)) => return Ok(()),
                Ok(_) => last_rx = Instant::now(),
                Err(tungstenite::Error::Io(e))
                    if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
                Err(tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed) => return Ok(()),
                Err(e) => return Err(e.to_string()),
            }
            while let Ok(m) = rx.try_recv() {
                ws.send(tungstenite::Message::text(m)).map_err(|e| e.to_string())?;
            }
            // sem salas por um tempo: fecha
            if self.st.lock().unwrap().rooms.is_empty() {
                let since = *empty_since.get_or_insert_with(Instant::now);
                if since.elapsed() >= IDLE_CLOSE {
                    let _ = ws.close(None);
                    let _ = ws.flush();
                    return Ok(());
                }
            } else {
                empty_since = None;
            }
            // conexão parada: pergunta se está viva; sem resposta, reconecta
            if last_rx.elapsed() >= PING_AFTER && !pinged {
                ws.send(tungstenite::Message::text(json!({"event": "pusher:ping", "data": {}}).to_string()))
                    .map_err(|e| e.to_string())?;
                pinged = true;
            }
            if last_rx.elapsed() >= DEAD_AFTER {
                return Err("o servidor parou de responder".into());
            }
        }
    }

    fn on_text(&self, raw: &str) {
        let Ok(msg) = serde_json::from_str::<Value>(raw) else { return };
        let event = msg.get("event").and_then(|v| v.as_str()).unwrap_or("");
        let data = match msg.get("data") {
            Some(Value::String(s)) => serde_json::from_str(s).unwrap_or(json!({})),
            Some(v @ Value::Object(_)) => v.clone(),
            _ => json!({}),
        };
        match event {
            "pusher:connection_established" => {
                {
                    let mut st = self.st.lock().unwrap();
                    st.connected = true;
                    if let Some(tx) = st.tx.clone() {
                        for r in st.rooms.values_mut() {
                            Self::subscribe(r, &tx);
                        }
                    }
                }
                (self.sink)(ChatEvent::ConnectedChanged);
                return;
            }
            "pusher:ping" => {
                self.queue(json!({"event": "pusher:pong", "data": {}}).to_string());
                return;
            }
            "pusher:error" => {
                log::warn!("chat da Kick: {data}");
                let code = data.get("code").and_then(|c| c.as_i64()).unwrap_or(0);
                if (4000..4100).contains(&code) {
                    self.st.lock().unwrap().server = None; // chave/cluster errados: pergunta de novo
                }
                return;
            }
            _ => {}
        }
        let topic = msg.get("channel").and_then(|v| v.as_str()).unwrap_or("");
        if let Some(cid) = channel_of_topic(topic) {
            if event == "App\\Events\\ChatMoveToSupportedChannelEvent" {
                let slug = self.st.lock().unwrap().rooms.values().find(|r| r.channel_id == cid).map(|r| r.slug.clone());
                if let Some(slug) = slug
                    && let Some((target, name)) = host_target(&data, &slug)
                {
                    log::info!("host da Kick: {slug} -> {target}");
                    (self.sink)(ChatEvent::Raid { room: slug, target, name, video_id: String::new() });
                }
            }
            return;
        }
        let Some(chatroom) = room_of_channel(topic) else {
            return;
        };
        let found = {
            let st = self.st.lock().unwrap();
            st.rooms
                .values()
                .find(|r| r.chatroom_id == chatroom)
                .map(|r| (r.slug.clone(), r.fresh, r.emotes.clone()))
        };
        let Some((slug, fresh, emotes)) = found else { return };
        match event {
            "pusher_internal:subscription_succeeded" => {
                if fresh {
                    (self.sink)(ChatEvent::Clear { room: slug.clone() });
                }
                self.system(&slug, &format!("Bem-vindo ao chat de {slug}!"));
            }
            "App\\Events\\ChatMessageEvent" => self.emit_line(&slug, message_line(&data, &emotes.map())),
            "App\\Events\\MessageDeletedEvent" => (self.sink)(ChatEvent::Deleted {
                room: slug,
                msg_id: id_str0(data.get("message").and_then(|m| m.get("id"))),
                login: String::new(),
            }),
            "App\\Events\\UserBannedEvent" => (self.sink)(ChatEvent::Deleted {
                room: slug,
                msg_id: String::new(),
                login: data
                    .get("user")
                    .and_then(|u| u.get("username"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_lowercase(),
            }),
            "App\\Events\\ChatroomClearEvent" => self.system(&slug, "O chat foi limpo por um moderador."),
            _ => {}
        }
    }
}

fn id_str0(v: Option<&Value>) -> String {
    match v {
        Some(Value::Number(n)) => n.to_string(),
        other => id_str(other),
    }
}

/// Evento ChatMessageEvent -> linha do chat.
fn message_line(d: &Value, emotes: &HashMap<String, Emote>) -> ChatLine {
    let sender = d.get("sender").cloned().unwrap_or(json!({}));
    let name = sender.get("username").and_then(|v| v.as_str()).filter(|s| !s.is_empty()).unwrap_or("?").to_string();
    let login = name.to_lowercase();
    let color = sender
        .get("identity")
        .and_then(|i| i.get("color"))
        .and_then(|c| c.as_str())
        .filter(|c| !c.is_empty())
        .unwrap_or_else(|| default_color(&login))
        .to_string();
    let content = d.get("content").and_then(|v| v.as_str()).unwrap_or("");
    ChatLine {
        color: readable_color(&color, &login),
        text: plain_text(content),
        parts: message_parts(content, emotes),
        id: id_str0(d.get("id")),
        reply: d.get("type").and_then(|v| v.as_str()) == Some("reply"),
        name,
        login,
        ..Default::default()
    }
}

impl ChatClient for KickChat {
    fn join(&self, room: &str) {
        let slug = room.to_lowercase();
        {
            let mut st = self.st.lock().unwrap();
            if let Some(r) = st.rooms.get_mut(&slug) {
                r.refs += 1;
                return;
            }
            st.rooms.insert(
                slug.clone(),
                Room {
                    slug: slug.clone(),
                    emotes: EmoteStore::new(),
                    chatroom_id: String::new(),
                    channel_id: String::new(),
                    user_id: String::new(),
                    subscribed: false,
                    channel_sub: String::new(),
                    refs: 1,
                    fresh: true,
                },
            );
        }
        (self.sink)(ChatEvent::Line { room: slug, line: system_line("Conectando ao chat da Kick…") });
    }

    fn part(&self, room: &str) {
        self.remove_room(&room.to_lowercase(), false);
    }

    fn leave(&self) {
        let slugs: Vec<String> = self.st.lock().unwrap().rooms.keys().cloned().collect();
        for s in slugs {
            self.remove_room(&s, true);
        }
    }

    /// Envia pela API oficial; a mensagem aparece quando o Pusher devolve (sem duplicar).
    fn send(&self, room: &str, text: &str) {
        let text = text.trim().to_string();
        let slug = room.to_lowercase();
        let uid = match self.st.lock().unwrap().rooms.get(&slug) {
            Some(r) => r.user_id.clone(),
            None => return,
        };
        if text.is_empty() || !self.can_send() {
            return;
        }
        if uid.is_empty() {
            log::info!("envio na Kick: canal {slug} ainda sem o id do dono");
            self.system(&slug, "Ainda carregando o canal; tente de novo em instantes.");
            return;
        }
        let (auth, sink) = (self.auth.clone(), self.sink.clone());
        std::thread::spawn(move || {
            let r = auth.send_chat(&uid, &text);
            if r.is_ok() {
                log::info!("envio na Kick: aceito (canal {slug}, dono {uid})");
            }
            if let Err(e) = r {
                log::info!("envio na Kick: {e}");
                sink(ChatEvent::SendFailed { room: slug, error: e });
                sink(ChatEvent::ConnectedChanged); // o login pode ter caído
            }
        });
    }

    fn connected(&self) -> bool {
        self.st.lock().unwrap().connected
    }

    fn can_send(&self) -> bool {
        self.connected() && self.auth.logged_in()
    }

    fn notice(&self, room: &str, text: &str) {
        self.system(&room.to_lowercase(), text);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partes_com_emotes_da_kick() {
        let mut tp = HashMap::new();
        tp.insert("KEKW".to_string(), Emote { name: "KEKW".into(), url: "u".into(), width: 0, height: 28, zero_width: false });
        let p = message_parts("oi [emote:37226:KEKLEO] KEKW fim", &tp);
        let t: Vec<(bool, &str)> = p.iter().map(|x| (x.emote, x.text.as_str())).collect();
        assert_eq!(t, vec![(false, "oi "), (true, "KEKLEO"), (false, " "), (true, "KEKW"), (false, " "), (false, "fim")]);
        assert_eq!(p[1].url, "https://files.kick.com/emotes/37226/fullsize");
        assert_eq!((p[1].w, p[1].h), (28, 28));
        assert_eq!(plain_text("a [emote:1:xD] b"), "a xD b");
    }

    #[test]
    fn mensagem_do_pusher() {
        let d = json!({"id": "abc-1", "content": "salve [emote:1:oi]", "type": "reply",
            "sender": {"username": "Fulano", "identity": {"color": "#00FF00"}}});
        let l = message_line(&d, &HashMap::new());
        assert_eq!((l.name.as_str(), l.login.as_str(), l.id.as_str()), ("Fulano", "fulano", "abc-1"));
        assert!(l.reply);
        assert_eq!(l.parts.len(), 2);
        assert!(l.color.starts_with('#'));
        let l = message_line(&json!({"sender": {}}), &HashMap::new());
        assert_eq!(l.name, "?");
        assert_eq!(room_of_channel("chatrooms.123.v2").as_deref(), Some("123"));
        assert_eq!(room_of_channel("channel.123"), None);
        // compara o JSON lido: a ordem das chaves muda se outro crate ligar o preserve_order
        let got: Value = serde_json::from_str(&sub_msg("pusher:subscribe", &chat_topic("9"))).unwrap();
        assert_eq!(got, json!({"data": {"auth": "", "channel": "chatrooms.9.v2"}, "event": "pusher:subscribe"}));
        let got: Value = serde_json::from_str(&sub_msg("pusher:unsubscribe", &channel_topic("5"))).unwrap();
        assert_eq!(got, json!({"data": {"channel": "channel.5"}, "event": "pusher:unsubscribe"}));
        assert_eq!(channel_of_topic("channel.123").as_deref(), Some("123"));
        assert_eq!(channel_of_topic("channel_123"), None);
    }

    #[test]
    fn salas_e_eventos() {
        let got: Arc<Mutex<Vec<ChatEvent>>> = Default::default();
        let g = got.clone();
        let chat = KickChat::new(Arc::new(move |e| g.lock().unwrap().push(e)), KickAuth::new());
        chat.join("Canal");
        chat.join("canal");
        assert!(!chat.connected());
        // sem ids ainda: não abre conexão
        chat.set_room("canal", "", "", "");
        assert!(!chat.st.lock().unwrap().running);
        chat.st.lock().unwrap().rooms.get_mut("canal").unwrap().chatroom_id = "77".into();
        chat.on_text(r#"{"event":"pusher_internal:subscription_succeeded","channel":"chatrooms.77.v2","data":"{}"}"#);
        chat.on_text(r#"{"event":"App\\Events\\ChatMessageEvent","channel":"chatrooms.77.v2","data":"{\"id\":\"m1\",\"content\":\"oi\",\"sender\":{\"username\":\"A\"}}"}"#);
        chat.on_text(r#"{"event":"App\\Events\\MessageDeletedEvent","channel":"chatrooms.77.v2","data":"{\"message\":{\"id\":\"m1\"}}"}"#);
        chat.on_text(r#"{"event":"App\\Events\\UserBannedEvent","channel":"chatrooms.77.v2","data":{"user":{"username":"A"}}}"#);
        chat.on_text(r#"{"event":"pusher:error","data":{"code":4001}}"#);
        let ev = got.lock().unwrap();
        assert!(matches!(&ev[0], ChatEvent::Line { line, .. } if line.system && line.text.starts_with("Conectando")));
        assert!(matches!(&ev[1], ChatEvent::Clear { room } if room == "canal"));
        assert!(matches!(&ev[2], ChatEvent::Line { line, .. } if line.text == "Bem-vindo ao chat de canal!"));
        assert!(matches!(&ev[3], ChatEvent::Line { line, .. } if line.id == "m1"));
        assert!(matches!(&ev[4], ChatEvent::Deleted { msg_id, .. } if msg_id == "m1"));
        assert!(matches!(&ev[5], ChatEvent::Deleted { login, .. } if login == "a"));
        drop(ev);
        chat.part("canal");
        assert!(chat.st.lock().unwrap().rooms.contains_key("canal")); // aberta 2x
        chat.part("canal");
        assert!(chat.st.lock().unwrap().rooms.is_empty());
    }

    #[test]
    fn host_para_outro_canal() {
        let got: Arc<Mutex<Vec<ChatEvent>>> = Default::default();
        let g = got.clone();
        let chat = KickChat::new(Arc::new(move |e| g.lock().unwrap().push(e)), KickAuth::new());
        chat.join("origem");
        chat.st.lock().unwrap().rooms.get_mut("origem").unwrap().channel_id = "55".into();
        got.lock().unwrap().clear();
        // formato que o site lê (JoinHostDialog): data.hosted.{slug,username}
        let ev = |slug: &str| {
            let d = json!({"channel": {"id": 55, "slug": "origem"}, "slug": slug,
                "hosted": {"id": 9, "username": "Destino", "slug": slug, "viewers_count": 10, "is_live": true}});
            json!({"event": "App\\Events\\ChatMoveToSupportedChannelEvent", "channel": "channel.55", "data": d.to_string()}).to_string()
        };
        chat.on_text(&ev("destino"));
        chat.on_text(&ev("origem")); // para si mesmo: ignora
        chat.on_text(&ev("destino").replace("channel.55", "channel.56")); // outro canal
        let evs = got.lock().unwrap();
        assert_eq!(evs.len(), 1);
        assert!(matches!(&evs[0], ChatEvent::Raid { room, target, name, .. }
            if room == "origem" && target == "destino" && name == "Destino"));
    }

    /// Conecta de verdade ao Pusher e lê o chat da live mais vista por ~20 s.
    #[test]
    #[ignore]
    fn rede_chat_ao_vivo() {
        let got: Arc<Mutex<Vec<ChatEvent>>> = Default::default();
        let g = got.clone();
        let chat = KickChat::new(Arc::new(move |e| g.lock().unwrap().push(e)), KickAuth::new());
        let top = crate::api::top_streams("", "").expect("top_streams");
        let info = crate::api::channel_info(&crate::api::channel(&top[0].login).expect("channel"));
        chat.join(&info.login);
        chat.set_room(&info.login, &info.extra_str("chatroomId"), &info.extra_str("channelId"), &info.user_id);
        std::thread::sleep(Duration::from_secs(20));
        let ev = got.lock().unwrap();
        let msgs = ev.iter().filter(|e| matches!(e, ChatEvent::Line { line, .. } if !line.system)).count();
        eprintln!("chat de {}: conectado={} {} eventos, {} mensagens", info.login, chat.connected(), ev.len(), msgs);
        if let Some(ChatEvent::Line { line, .. }) = ev.iter().rev().find(|e| matches!(e, ChatEvent::Line { line, .. } if !line.system)) {
            eprintln!("última: {}: {}", line.name, line.text);
        }
        assert!(chat.connected());
        assert!(ev.iter().any(|e| matches!(e, ChatEvent::Line { line, .. } if line.text.starts_with("Bem-vindo"))));
    }
}
