//! Raids da Twitch: quando um canal aberto manda o público para outro, avisa o app
//! (ChatEvent::Raid) para a vaga seguir, como o site faz.
//!
//! O IRC só avisa o canal que RECEBE a raid; quem sai dela recebe o evento pelo tópico
//! `raid.<id do canal>` do Hermes (wss://hermes.twitch.tv, o tempo real do site, sem login):
//! `raid_update_v2` durante a contagem e `raid_go_v2` quando a raid acontece (repetido a cada
//! segundo por alguns segundos; o app recebe uma vez só por raid).

use crate::playback::{GQL_CLIENT_ID, GQL_URL};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::io::ErrorKind;
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use telespec_core::chat::{ChatEvent, ChatSink};
use telespec_core::util::{Res, http};
use tungstenite::Message;

const HERMES_HOST: &str = "hermes.twitch.tv";
/// sem nenhum quadro do servidor por este tempo (ele manda keepalive a cada ~15 s): reconecta
const SILENCE: Duration = Duration::from_secs(40);
const RECONNECT: Duration = Duration::from_secs(5);
/// sem canais por este tempo: fecha a conexão
const IDLE_CLOSE: Duration = Duration::from_secs(10);
/// nenhum canal aberto tem id (rede fora ou canal inexistente): espera isto para tentar de novo
const NO_ID_RETRY: Duration = Duration::from_secs(120);

enum Cmd {
    Watch(String),
    Unwatch(String),
}

/// Um canal vigiado: quantas vagas o abriram e o id numérico (para o tópico).
#[derive(Default)]
struct Room {
    refs: u32,
    id: String,
}

/// Vigia de raids: uma conexão com o Hermes para todos os canais abertos, numa thread própria.
pub struct RaidWatch {
    tx: Mutex<Sender<Cmd>>,
}

impl RaidWatch {
    /// Cria a thread (só conecta quando houver canal).
    pub fn new(sink: ChatSink) -> Arc<RaidWatch> {
        let (tx, rx) = mpsc::channel();
        let _ = std::thread::Builder::new().name("twitch-raids".into()).spawn(move || Worker::new(sink).run(rx));
        Arc::new(RaidWatch { tx: Mutex::new(tx) })
    }

    /// Passa a vigiar o canal (conta referências).
    pub fn watch(&self, login: &str) {
        let _ = self.tx.lock().unwrap().send(Cmd::Watch(login.to_lowercase()));
    }

    /// Deixa de vigiar o canal.
    pub fn unwatch(&self, login: &str) {
        let _ = self.tx.lock().unwrap().send(Cmd::Unwatch(login.to_lowercase()));
    }
}

/// Id numérico do canal (GQL anônimo, o mesmo do site).
fn channel_id(login: &str) -> Res<String> {
    let body = json!({"query": "query($l:String!){user(login:$l){id}}", "variables": {"l": login}});
    let v: Value = http()
        .post(GQL_URL)
        .header("Client-Id", GQL_CLIENT_ID)
        .json(&body)
        .send()
        .and_then(|r| r.json())
        .map_err(|e| format!("id do canal {login}: {e}"))?;
    v["data"]["user"]["id"].as_str().map(str::to_string).ok_or_else(|| format!("canal {login} não encontrado"))
}

fn sub_id(id: &str) -> String {
    format!("raid-{id}")
}

fn subscribe_msg(id: &str) -> String {
    let s = sub_id(id);
    json!({"type": "subscribe", "id": format!("s-{s}"),
           "subscribe": {"id": s, "type": "pubsub", "pubsub": {"topic": format!("raid.{id}")}}})
    .to_string()
}

fn unsubscribe_msg(id: &str) -> String {
    let s = sub_id(id);
    json!({"type": "unsubscribe", "id": format!("u-{s}"), "unsubscribe": {"id": s}}).to_string()
}

/// Uma raid que começou: (id da raid, id do canal de origem, login do destino, nome do destino).
#[derive(Debug, PartialEq)]
pub struct RaidGo {
    pub raid_id: String,
    pub source_id: String,
    pub target_login: String,
    pub target_name: String,
}

/// Lê um quadro do Hermes; devolve a raid se for um `raid_go_v2`.
pub fn parse_frame(frame: &str) -> Option<RaidGo> {
    let m: Value = serde_json::from_str(frame).ok()?;
    if m["type"].as_str() != Some("notification") {
        return None;
    }
    let n = &m["notification"];
    // o conteúdo vem como texto JSON dentro do JSON
    let p: Value = match &n["pubsub"] {
        Value::String(s) => serde_json::from_str(s).ok()?,
        v => v.clone(),
    };
    if p["type"].as_str() != Some("raid_go_v2") {
        return None;
    }
    let r = &p["raid"];
    let s = |k: &str| r[k].as_str().unwrap_or("").to_string();
    let target_login = s("target_login").to_lowercase();
    if target_login.is_empty() {
        return None;
    }
    let source_id = match s("source_id") {
        x if !x.is_empty() => x,
        _ => n["subscription"]["id"].as_str().unwrap_or("").trim_start_matches("raid-").to_string(),
    };
    let name = s("target_display_name");
    Some(RaidGo {
        raid_id: s("id"),
        source_id,
        target_name: if name.is_empty() { target_login.clone() } else { name },
        target_login,
    })
}

type Ws = tungstenite::WebSocket<tungstenite::stream::MaybeTlsStream<TcpStream>>;

struct Worker {
    sink: ChatSink,
    rooms: HashMap<String, Room>,
    /// raids já avisadas (o raid_go_v2 se repete)
    seen: HashSet<String>,
}

impl Worker {
    fn new(sink: ChatSink) -> Worker {
        Worker { sink, rooms: HashMap::new(), seen: HashSet::new() }
    }

    /// Aplica um comando; devolve as mensagens a mandar ao servidor (se conectado).
    fn apply(&mut self, cmd: Cmd) -> Vec<String> {
        match cmd {
            Cmd::Watch(login) => {
                let r = self.rooms.entry(login.clone()).or_default();
                r.refs += 1;
                if r.refs > 1 {
                    return vec![];
                }
                match channel_id(&login) {
                    Ok(id) => {
                        let msg = subscribe_msg(&id);
                        self.rooms.get_mut(&login).unwrap().id = id;
                        vec![msg]
                    }
                    Err(e) => {
                        log::info!("raids da Twitch: {e}");
                        vec![]
                    }
                }
            }
            Cmd::Unwatch(login) => {
                let Some(r) = self.rooms.get_mut(&login) else { return vec![] };
                r.refs = r.refs.saturating_sub(1);
                if r.refs > 0 {
                    return vec![];
                }
                let id = self.rooms.remove(&login).map(|r| r.id).unwrap_or_default();
                if id.is_empty() { vec![] } else { vec![unsubscribe_msg(&id)] }
            }
        }
    }

    fn run(mut self, rx: Receiver<Cmd>) {
        loop {
            // sem canais: espera algum
            while self.rooms.is_empty() {
                match rx.recv() {
                    Ok(c) => {
                        self.apply(c);
                    }
                    Err(_) => return,
                }
            }
            // canais que não acharam o id antes (rede fora): tenta de novo; sem nenhum, nem conecta
            for (login, r) in self.rooms.iter_mut() {
                if r.id.is_empty() {
                    match channel_id(login) {
                        Ok(id) => r.id = id,
                        Err(e) => log::debug!("raids da Twitch: {e}"),
                    }
                }
            }
            if self.rooms.values().all(|r| r.id.is_empty()) {
                match rx.recv_timeout(NO_ID_RETRY) {
                    Ok(c) => {
                        self.apply(c);
                    }
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => return,
                }
                continue;
            }
            match connect() {
                Ok(ws) => {
                    if !self.session(ws, &rx) {
                        return;
                    }
                }
                Err(e) => log::info!("raids da Twitch: {e}"),
            }
            // espera antes de reconectar, sem perder os comandos
            let until = Instant::now() + RECONNECT;
            while let Some(left) = until.checked_duration_since(Instant::now()) {
                match rx.recv_timeout(left) {
                    Ok(c) => {
                        self.apply(c);
                    }
                    Err(RecvTimeoutError::Timeout) => break,
                    Err(RecvTimeoutError::Disconnected) => return,
                }
            }
        }
    }

    /// Uma conexão, até cair ou ficar sem canais; false = o app acabou.
    fn session(&mut self, mut ws: Ws, rx: &Receiver<Cmd>) -> bool {
        for r in self.rooms.values() {
            if !r.id.is_empty() && ws.send(Message::text(subscribe_msg(&r.id))).is_err() {
                return true;
            }
        }
        let mut last_rx = Instant::now();
        let mut empty_since: Option<Instant> = None;
        loop {
            match ws.read() {
                Ok(Message::Text(t)) => {
                    last_rx = Instant::now();
                    if self.on_frame(t.as_str()) {
                        log::debug!("raids da Twitch: o servidor pediu reconexão");
                        return true;
                    }
                }
                Ok(Message::Close(_)) => return true,
                Ok(_) => last_rx = Instant::now(),
                Err(tungstenite::Error::Io(e)) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
                Err(e) => {
                    log::info!("raids da Twitch: {e}");
                    return true;
                }
            }
            loop {
                match rx.try_recv() {
                    Ok(c) => {
                        for m in self.apply(c) {
                            if ws.send(Message::text(m)).is_err() {
                                return true;
                            }
                        }
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => return false,
                }
            }
            if last_rx.elapsed() >= SILENCE {
                log::info!("raids da Twitch: servidor calado, reconectando");
                return true;
            }
            if self.rooms.is_empty() {
                if empty_since.get_or_insert_with(Instant::now).elapsed() >= IDLE_CLOSE {
                    let _ = ws.close(None);
                    let _ = ws.flush();
                    return true;
                }
            } else {
                empty_since = None;
            }
        }
    }

    /// Trata um quadro; true = o servidor pediu para reconectar.
    fn on_frame(&mut self, frame: &str) -> bool {
        if frame.starts_with("{") && frame.contains("\"type\":\"reconnect\"") {
            return true;
        }
        let Some(go) = parse_frame(frame) else { return false };
        if !go.raid_id.is_empty() && !self.seen.insert(go.raid_id.clone()) {
            return false;
        }
        let Some(room) = self.rooms.iter().find(|(_, r)| r.id == go.source_id).map(|(l, _)| l.clone()) else {
            return false;
        };
        if room == go.target_login {
            return false;
        }
        log::info!("raid da Twitch: {room} -> {}", go.target_login);
        (self.sink)(ChatEvent::Raid { room, target: go.target_login, name: go.target_name, video_id: String::new() });
        false
    }
}

fn connect() -> Res<Ws> {
    let url = format!("wss://{HERMES_HOST}/v1?clientId={GQL_CLIENT_ID}");
    let addrs: Vec<_> = (HERMES_HOST, 443).to_socket_addrs().map_err(|e| format!("DNS: {e}"))?.collect();
    let mut last = String::from("sem endereço");
    for a in addrs {
        match TcpStream::connect_timeout(&a, Duration::from_secs(10)) {
            Ok(tcp) => {
                let sock = tcp.try_clone().map_err(|e| e.to_string())?;
                let _ = sock.set_read_timeout(Some(Duration::from_secs(10)));
                let _ = sock.set_write_timeout(Some(Duration::from_secs(10)));
                let (ws, _) = tungstenite::client_tls(url.as_str(), tcp).map_err(|e| format!("Hermes: {e}"))?;
                let _ = sock.set_read_timeout(Some(Duration::from_millis(250)));
                return Ok(ws);
            }
            Err(e) => last = e.to_string(),
        }
    }
    Err(format!("falha ao conectar ao Hermes: {last}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    // quadro real (19/12/2026), encurtado
    const GO: &str = r#"{"notification":{"subscription":{"id":"raid-170535774"},"type":"pubsub","pubsub":"{\"type\":\"raid_go_v2\",\"raid\":{\"id\":\"0dcdddba-b9b4-4361-99e6-90971354817b\",\"creator_id\":\"170535774\",\"source_id\":\"170535774\",\"source_display_name\":\"Miguelnutt\",\"target_id\":\"639589301\",\"target_login\":\"malurgb\",\"target_display_name\":\"MaluRGB\",\"transition_jitter_seconds\":8,\"force_raid_now_seconds\":90,\"viewer_count\":3409,\"source_login\":\"miguelnutt\"}}"},"id":"x","type":"notification","timestamp":"2026-12-19T17:04:35.729944994Z"}"#;

    #[test]
    fn raid_go() {
        let g = parse_frame(GO).unwrap();
        assert_eq!(g.source_id, "170535774");
        assert_eq!(g.target_login, "malurgb");
        assert_eq!(g.target_name, "MaluRGB");
        assert_eq!(g.raid_id, "0dcdddba-b9b4-4361-99e6-90971354817b");
    }

    #[test]
    fn contagem_nao_segue() {
        let upd = GO.replace("raid_go_v2", "raid_update_v2");
        assert!(parse_frame(&upd).is_none());
        assert!(parse_frame(r#"{"type":"keepalive"}"#).is_none());
    }

    #[test]
    fn avisa_uma_vez_e_so_do_canal_vigiado() {
        let got = Arc::new(Mutex::new(Vec::new()));
        let g = got.clone();
        let mut w = Worker::new(Arc::new(move |e| g.lock().unwrap().push(e)));
        w.rooms.insert("miguelnutt".into(), Room { refs: 1, id: "170535774".into() });
        w.on_frame(GO);
        w.on_frame(GO);
        w.on_frame(&GO.replace("170535774", "999"));
        let got = got.lock().unwrap();
        assert_eq!(got.len(), 1);
        assert!(matches!(&got[0], ChatEvent::Raid { room, target, .. } if room == "miguelnutt" && target == "malurgb"));
    }

    #[test]
    #[ignore = "rede"]
    fn hermes_inscreve() {
        let mut ws = connect().unwrap();
        let id = channel_id("gaules").unwrap();
        ws.send(Message::text(subscribe_msg(&id))).unwrap();
        let t0 = Instant::now();
        while t0.elapsed() < Duration::from_secs(10) {
            if let Ok(Message::Text(t)) = ws.read()
                && t.contains("subscribeResponse")
            {
                assert!(t.contains("\"ok\""), "{t}");
                return;
            }
        }
        panic!("sem resposta");
    }
}
