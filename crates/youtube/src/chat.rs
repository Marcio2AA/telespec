//! Chat ao vivo do YouTube: leitura pela API interna do site (sem login e sem cota) e envio pela
//! conta (OAuth do app do usuário ou sessão do navegador, ver auth.rs).
//!
//! A página /live_chat?v=<vídeo> traz a configuração (ytcfg) e o "continuation" do modo
//! "Chat ao vivo" (todas as mensagens, não só as "principais"); depois é só perguntar a
//! /youtubei/v1/live_chat/get_live_chat a cada poucos segundos, como o próprio site faz. As
//! mensagens de cada resposta são espalhadas no intervalo até a próxima, para o chat correr liso.

use crate::api::{SITE, UA, net_kind, text, vs};
use crate::auth::{YouTubeAuth, YouTubeWeb, json_from_page, send_params_from_page};
use regex::Regex;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Condvar, LazyLock, Mutex, Weak};
use std::time::Duration;
use telespec_core::chat::{ChatClient, ChatEvent, ChatLine, ChatSink, Part, words_to_parts};
use telespec_core::util::Res;

pub const OWNER: &str = "#ffd600";
pub const MODERATOR: &str = "#5e84f1";
pub const MEMBER: &str = "#2ba640";
const DEFAULT_COLORS: [&str; 10] =
    ["#FF4A80", "#FF7070", "#FA8E4B", "#FEE440", "#5FFF77", "#00F5D4", "#00B5FF", "#A0A0FF", "#C59BFF", "#FF7BEA"];

fn color(r: &Value, cid: &str) -> String {
    let badges = serde_json::to_string(&r["authorBadges"]).unwrap_or_default();
    if badges.contains("\"OWNER\"") {
        return OWNER.into();
    }
    if badges.contains("\"MODERATOR\"") {
        return MODERATOR.into();
    }
    if badges.contains("customThumbnail") {
        return MEMBER.into();
    }
    // hash estável (o hash() do Python mudava a cada execução)
    let h = cid.bytes().fold(0u32, |a, b| a.wrapping_mul(31).wrapping_add(b as u32));
    DEFAULT_COLORS[(h as usize) % DEFAULT_COLORS.len()].to_lowercase()
}

/// Runs da mensagem -> partes (texto por palavra; emojis dos canais viram emote).
pub fn parts(runs: &Value) -> Vec<Part> {
    let mut out = Vec::new();
    for run in runs.as_array().into_iter().flatten() {
        if let Some(e) = run.get("emoji") {
            let thumbs = e["image"]["thumbnails"].as_array();
            match thumbs.and_then(|t| t.last()) {
                Some(last) if e["isCustomEmoji"].as_bool().unwrap_or(false) => {
                    let name = vs(&e["shortcuts"][0]);
                    out.push(Part::emote(name, vs(&last["url"]), 24, 24));
                }
                _ => out.push(Part::text(vs(&e["emojiId"]))),
            }
        } else if let Some(t) = run.get("text") {
            words_to_parts(&vs(t), &|_| None, &mut out);
        }
    }
    out
}

/// Sinal de parada com espera interrompível (como o threading.Event do Palco).
#[derive(Clone, Default)]
struct Stop(Arc<(Mutex<bool>, Condvar)>);

impl Stop {
    fn set(&self) {
        *self.0.0.lock().unwrap() = true;
        self.0.1.notify_all();
    }
    fn is_set(&self) -> bool {
        *self.0.0.lock().unwrap()
    }
    /// Espera até `secs` ou até parar; true = parou.
    fn wait(&self, secs: f64) -> bool {
        let g = self.0.0.lock().unwrap();
        let (g, _) = self.0.1.wait_timeout_while(g, Duration::from_secs_f64(secs.max(0.0)), |s| !*s).unwrap();
        *g
    }
}

struct Room {
    refs: usize,
    video_id: String,
    stop: Stop,
    send_params: String,
    ctx: Value,
}

/// Uma ação do chat, ou o marcador da primeira leva (limpa e dá boas-vindas).
enum Action {
    Clear,
    Yt(Value),
}

/// Chat ao vivo do YouTube (salas = id do canal, ou "v:<vídeo>").
pub struct YouTubeChat {
    sink: ChatSink,
    auth: Arc<YouTubeAuth>,
    web: Arc<YouTubeWeb>,
    rooms: Mutex<HashMap<String, Room>>,
    me: Weak<YouTubeChat>,
}

impl YouTubeChat {
    /// Cria o cliente (envia pela conta OAuth ou pela sessão do navegador).
    pub fn new(sink: ChatSink, auth: Arc<YouTubeAuth>, web: Arc<YouTubeWeb>) -> Arc<YouTubeChat> {
        Arc::new_cyclic(|me| YouTubeChat { sink, auth, web, rooms: Mutex::new(HashMap::new()), me: me.clone() })
    }

    /// O login mudou: o app relê connected()/can_send().
    pub fn auth_changed(&self) {
        (self.sink)(ChatEvent::ConnectedChanged);
    }

    /// Liga a sala ao vídeo da live (começa a ler o chat dele).
    pub fn set_room(&self, login: &str, video_id: &str) {
        let stop = {
            let mut rooms = self.rooms.lock().unwrap();
            let Some(room) = rooms.get_mut(login) else { return };
            if room.video_id == video_id {
                return;
            }
            room.stop.set();
            room.stop = Stop::default();
            room.video_id = video_id.to_string();
            room.stop.clone()
        };
        let Some(me) = self.me.upgrade() else { return };
        let (login, vid) = (login.to_string(), video_id.to_string());
        let _ = std::thread::Builder::new().name(format!("ytchat-{vid}")).spawn(move || me.poll(&login, &vid, &stop));
        (self.sink)(ChatEvent::ConnectedChanged);
    }

    fn room_alive(&self, login: &str, stop: &Stop) -> bool {
        !stop.is_set() && self.rooms.lock().unwrap().contains_key(login)
    }

    fn system(&self, login: &str, msg: &str) {
        if !self.rooms.lock().unwrap().contains_key(login) {
            return;
        }
        let line = ChatLine { text: msg.to_string(), system: true, ..Default::default() };
        (self.sink)(ChatEvent::Line { room: login.to_string(), line });
    }

    // ---------- leitura

    fn poll(&self, login: &str, video_id: &str, stop: &Stop) {
        let mut h = reqwest::header::HeaderMap::new();
        h.insert("Accept-Language", "pt-BR,pt;q=0.9".parse().unwrap());
        h.insert("Cookie", "CONSENT=YES+1".parse().unwrap());
        let http = reqwest::blocking::Client::builder()
            .user_agent(UA)
            .default_headers(h)
            .timeout(Duration::from_secs(15))
            .build()
            .expect("cliente HTTP");
        if let Err(e) = self.run(login, video_id, stop, &http) {
            log::info!("chat do YouTube: {e}");
            if !stop.is_set() {
                self.system(login, &format!("O chat do YouTube parou: {e}"));
            }
        }
    }

    fn start(&self, login: &str, video_id: &str, stop: &Stop, http: &reqwest::blocking::Client) -> Res<(Value, String, Vec<Value>)> {
        let mut page = String::new();
        if self.web.active() {
            // logado: a página traz também o parâmetro para enviar mensagens
            match self.web.chat_page(video_id) {
                Ok(p) => page = p,
                Err(e) => log::info!("página do chat logada: {e}"),
            }
        }
        if !page.contains("ytcfg.set") {
            page = http
                .get(format!("{SITE}/live_chat"))
                .query(&[("is_popout", "1"), ("v", video_id)])
                .send()
                .and_then(|r| r.text())
                .map_err(|e| format!("o YouTube não respondeu ({})", net_kind(&e)))?;
        }
        static CFG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)ytcfg\.set\((\{.+?\})\);").unwrap());
        let cfg: Value = CFG.captures(&page).and_then(|m| serde_json::from_str(&m[1]).ok()).unwrap_or_else(|| json!({}));
        let ctx = if cfg["INNERTUBE_CONTEXT"].is_object() { cfg["INNERTUBE_CONTEXT"].clone() } else { json!({}) };
        let data = json_from_page(&page, "ytInitialData");
        let lcr = &data["contents"]["liveChatRenderer"];
        if !lcr.is_object() || lcr.as_object().is_some_and(|m| m.is_empty()) {
            return Err("esta live não tem chat (desativado ou só para membros)".into());
        }
        let send_params = if self.web.active() { send_params_from_page(&page) } else { String::new() };
        {
            let mut rooms = self.rooms.lock().unwrap();
            if let Some(room) = rooms.get_mut(login)
                && room.video_id == video_id
                && !stop.is_set()
            {
                room.send_params = send_params;
                room.ctx = ctx.clone();
            }
        }
        // "Chat ao vivo" (todas as mensagens) em vez de "Principais mensagens"
        let items = &lcr["header"]["liveChatHeaderRenderer"]["viewSelector"]["sortFilterSubMenuRenderer"]["subMenuItems"];
        let mut cont = items.as_array().and_then(|a| a.last()).map(|x| vs(&x["continuation"]["reloadContinuationData"]["continuation"])).unwrap_or_default();
        let mut initial = Vec::new();
        if cont.is_empty() {
            initial = lcr["actions"].as_array().cloned().unwrap_or_default();
            let c = &lcr["continuations"][0];
            cont = c.as_object().and_then(|m| m.values().next()).map(|v| vs(&v["continuation"])).unwrap_or_default();
        }
        if cont.is_empty() {
            return Err("não achei o chat desta live".into());
        }
        Ok((ctx, cont, initial))
    }

    fn run(&self, login: &str, video_id: &str, stop: &Stop, http: &reqwest::blocking::Client) -> Res<()> {
        let (ctx, mut cont, initial) = self.start(login, video_id, stop, http)?;
        (self.sink)(ChatEvent::ConnectedChanged);
        let mut first = true;
        if !initial.is_empty() {
            let skip = initial.len().saturating_sub(60);
            let mut acts = vec![Action::Clear];
            acts.extend(initial.into_iter().skip(skip).map(Action::Yt));
            self.on_items(login, stop, acts);
            first = false;
        }
        let mut errors = 0;
        while !stop.is_set() {
            let got = http
                .post(format!("{SITE}/youtubei/v1/live_chat/get_live_chat?prettyPrint=false"))
                .header("Origin", SITE)
                .json(&json!({"context": ctx, "continuation": cont}))
                .send()
                .and_then(|r| r.error_for_status())
                .map_err(|e| net_kind(&e).to_string())
                .and_then(|r| r.json::<Value>().map_err(|_| "resposta inválida".to_string()));
            let lc = match got {
                Ok(v) => {
                    errors = 0;
                    v["continuationContents"]["liveChatContinuation"].clone()
                }
                Err(e) => {
                    errors += 1;
                    log::info!("chat do YouTube: {e}");
                    if errors >= 5 {
                        self.system(login, "Perdi a conexão com o chat; tentando de novo…");
                        errors = 0;
                    }
                    stop.wait(5.0);
                    continue;
                }
            };
            if !lc.is_object() || lc.as_object().is_some_and(|m| m.is_empty()) {
                // a live acabou ou o chat foi fechado
                if !stop.is_set() {
                    self.system(login, "O chat desta live terminou.");
                }
                return Ok(());
            }
            let actions = lc["actions"].as_array().cloned().unwrap_or_default();
            let data = lc["continuations"][0].as_object().and_then(|m| m.values().next()).cloned().unwrap_or(Value::Null);
            let c = vs(&data["continuation"]);
            if !c.is_empty() {
                cont = c;
            }
            let timeout = data["timeoutMs"].as_f64().filter(|x| *x != 0.0).unwrap_or(3000.0);
            let wait = timeout.clamp(1000.0, 8000.0).trunc() / 1000.0;
            if first {
                let skip = actions.len().saturating_sub(60);
                let mut acts = vec![Action::Clear];
                acts.extend(actions.into_iter().skip(skip).map(Action::Yt));
                self.on_items(login, stop, acts);
                first = false;
                stop.wait(wait);
                continue;
            }
            let (msgs, others): (Vec<Value>, Vec<Value>) = actions.into_iter().partition(|a| a.get("addChatItemAction").is_some());
            if !others.is_empty() {
                self.on_items(login, stop, others.into_iter().map(Action::Yt).collect());
            }
            // espalha as mensagens até a próxima pergunta (o site faz igual)
            if !msgs.is_empty() {
                let step = wait / msgs.len() as f64;
                let chunk = if wait > 0.0 { ((msgs.len() as f64 / (wait / 0.25)) as usize).max(1) } else { msgs.len() };
                for part in msgs.chunks(chunk) {
                    if stop.is_set() {
                        return Ok(());
                    }
                    self.on_items(login, stop, part.iter().cloned().map(Action::Yt).collect());
                    stop.wait(step * chunk as f64);
                }
            } else {
                stop.wait(wait);
            }
        }
        Ok(())
    }

    fn on_items(&self, login: &str, stop: &Stop, actions: Vec<Action>) {
        if !self.room_alive(login, stop) {
            return;
        }
        let room = login.to_string();
        for a in actions {
            let a = match a {
                Action::Clear => {
                    // primeira leva
                    (self.sink)(ChatEvent::Clear { room: room.clone() });
                    self.system(login, "Bem-vindo ao chat do YouTube!");
                    continue;
                }
                Action::Yt(a) => a,
            };
            if let Some(x) = a.get("addChatItemAction") {
                if let Some(line) = item_line(&x["item"]) {
                    (self.sink)(ChatEvent::Line { room: room.clone(), line });
                }
            } else if let Some(x) = a.get("markChatItemAsDeletedAction") {
                (self.sink)(ChatEvent::Deleted { room: room.clone(), msg_id: vs(&x["targetItemId"]), login: String::new() });
            } else if let Some(x) = a.get("markChatItemsByAuthorAsDeletedAction") {
                (self.sink)(ChatEvent::Deleted { room: room.clone(), msg_id: String::new(), login: vs(&x["externalChannelId"]) });
            } else if let Some((vid, name)) = redirect_target(&a) {
                let cur = self.rooms.lock().unwrap().get(login).map(|r| r.video_id.clone()).unwrap_or_default();
                if vid != cur {
                    log::info!("redirecionamento do YouTube: {login} ({cur}) -> {vid}");
                    (self.sink)(ChatEvent::Raid { room: room.clone(), target: String::new(), name, video_id: vid });
                }
            }
            // replaceChatItemAction: ignorado, como no Palco
        }
    }
}

/// Redirecionamento ao vivo ("raid" do YouTube): quando a live acaba e o canal manda o público
/// para outra, o chat recebe a faixa `liveChatBannerRedirectRenderer` ("Don't miss out! People are
/// going to watch something from <nome>") com o botão "Go now" apontando o vídeo de destino.
/// A MESMA faixa avisa quem chega ("<nome> and their viewers just joined"), mas aí o botão abre
/// a ajuda, sem vídeo: só a de saída tem `watchEndpoint`. Devolve (vídeo, nome do destino).
pub fn redirect_target(action: &Value) -> Option<(String, String)> {
    let r = &action["addBannerToLiveChatCommand"]["bannerRenderer"]["liveChatBannerRenderer"]["contents"]
        ["liveChatBannerRedirectRenderer"];
    if !r.is_object() {
        return None;
    }
    let b = &r["inlineActionButton"]["buttonRenderer"];
    let vid = [&b["command"], &b["navigationEndpoint"], &b["serviceEndpoint"]]
        .iter()
        .map(|e| vs(&e["watchEndpoint"]["videoId"]))
        .find(|v| !v.is_empty())?;
    let name = r["bannerMessage"]["runs"]
        .as_array()
        .and_then(|runs| runs.iter().find(|x| x["bold"].as_bool() == Some(true)))
        .map(|x| vs(&x["text"]).trim().to_string())
        .unwrap_or_default();
    Some((vid, name))
}

fn author(r: &Value) -> String {
    text(&r["authorName"]).trim_start_matches('@').to_string()
}

fn sys_line(text: String, id: String) -> ChatLine {
    ChatLine { text, id, system: true, ..Default::default() }
}

/// Um item do chat -> linha (mensagem, Super Chat, membro, presente); None = tipo ignorado.
pub fn item_line(item: &Value) -> Option<ChatLine> {
    if let Some(r) = item.get("liveChatTextMessageRenderer") {
        let cid = vs(&r["authorExternalChannelId"]);
        let mut name = author(r);
        if name.is_empty() {
            name = "?".into();
        }
        return Some(ChatLine {
            color: color(r, &cid),
            name,
            login: cid,
            id: vs(&r["id"]),
            parts: parts(&r["message"]["runs"]),
            ..Default::default()
        });
    }
    if let Some(r) = item.get("liveChatPaidMessageRenderer") {
        let amount = text(&r["purchaseAmountText"]);
        let msg = parts(&r["message"]["runs"]).into_iter().map(|p| p.text).collect::<Vec<_>>().join(" ");
        let tail = if msg.is_empty() { String::new() } else { format!(": {msg}") };
        return Some(sys_line(format!("💰 {} mandou {amount}{tail}", author(r)), vs(&r["id"])));
    }
    if let Some(r) = item.get("liveChatPaidStickerRenderer") {
        return Some(sys_line(format!("💰 {} mandou {} (figurinha)", author(r), text(&r["purchaseAmountText"])), String::new()));
    }
    if let Some(r) = item.get("liveChatMembershipItemRenderer") {
        let mut what = text(&r["headerSubtext"]);
        if what.is_empty() {
            what = text(&r["headerPrimaryText"]);
        }
        if what.is_empty() {
            what = "virou membro".into();
        }
        return Some(sys_line(format!("⭐ {}: {what}", author(r)), String::new()));
    }
    if let Some(r) = item.get("liveChatSponsorshipsGiftPurchaseAnnouncementRenderer") {
        let hdr = &r["header"]["liveChatSponsorshipsHeaderRenderer"];
        return Some(sys_line(format!("🎁 {} {}", author(hdr), text(&hdr["primaryText"])), String::new()));
    }
    None
}

impl ChatClient for YouTubeChat {
    fn join(&self, room: &str) {
        {
            let mut rooms = self.rooms.lock().unwrap();
            if let Some(r) = rooms.get_mut(room) {
                r.refs += 1;
                return;
            }
            rooms.insert(
                room.to_string(),
                Room { refs: 1, video_id: String::new(), stop: Stop::default(), send_params: String::new(), ctx: json!({}) },
            );
        }
        self.system(room, "Conectando ao chat do YouTube…");
        (self.sink)(ChatEvent::ConnectedChanged);
    }

    fn part(&self, room: &str) {
        let removed = {
            let mut rooms = self.rooms.lock().unwrap();
            match rooms.get_mut(room) {
                Some(r) if r.refs > 1 => {
                    r.refs -= 1;
                    false
                }
                Some(_) => {
                    if let Some(r) = rooms.remove(room) {
                        r.stop.set();
                    }
                    true
                }
                None => false,
            }
        };
        if removed {
            (self.sink)(ChatEvent::ConnectedChanged);
        }
    }

    fn leave(&self) {
        let all: Vec<Room> = self.rooms.lock().unwrap().drain().map(|(_, r)| r).collect();
        for r in &all {
            r.stop.set();
        }
        if !all.is_empty() {
            (self.sink)(ChatEvent::ConnectedChanged);
        }
    }

    fn send(&self, room: &str, text: &str) {
        let msg = text.trim().to_string();
        let (vid, params, ctx) = {
            let rooms = self.rooms.lock().unwrap();
            let Some(r) = rooms.get(room) else { return };
            if msg.is_empty() || r.video_id.is_empty() {
                return;
            }
            (r.video_id.clone(), r.send_params.clone(), r.ctx.clone())
        };
        let (auth, web, sink, room) = (self.auth.clone(), self.web.clone(), self.sink.clone(), room.to_string());
        std::thread::spawn(move || {
            let r = if auth.logged_in() {
                auth.send_chat(&vid, &msg)
            } else if web.active() && !params.is_empty() {
                web.send_chat(&params, &ctx, &msg)
            } else if web.active() {
                Err("o YouTube não liberou o envio neste chat (só membros, modo lento ou a sessão do navegador expirou)".into())
            } else {
                Err("entre com o YouTube para conversar".into())
            };
            if let Err(e) = r {
                log::info!("mensagem não enviada: {e}");
                sink(ChatEvent::SendFailed { room, error: format!("Mensagem não enviada: {e}") });
            }
        });
    }

    fn connected(&self) -> bool {
        self.rooms.lock().unwrap().values().any(|r| !r.video_id.is_empty())
    }

    fn can_send(&self) -> bool {
        !self.rooms.lock().unwrap().is_empty() && (self.auth.logged_in() || self.web.active())
    }

    /// Aviso no lugar do chat (ex.: canal offline): limpa e mostra a mensagem.
    fn notice(&self, room: &str, text: &str) {
        if !self.rooms.lock().unwrap().contains_key(room) {
            return;
        }
        (self.sink)(ChatEvent::Clear { room: room.to_string() });
        self.system(room, text);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// faixas reais (amostras de jonz94/youtube-js-raw-data-dumper), encurtadas
    fn banner(contents: Value) -> Value {
        json!({"addBannerToLiveChatCommand": {"bannerRenderer": {"liveChatBannerRenderer": {
            "contents": contents, "actionId": "x", "bannerType": "LIVE_CHAT_BANNER_TYPE_CROSS_CHANNEL_REDIRECT"}}}})
    }

    #[test]
    fn redirecionamento() {
        let saida = banner(json!({"liveChatBannerRedirectRenderer": {
            "bannerMessage": {"runs": [{"text": "Don't miss out! People are going to watch something from "},
                {"text": "洛可洛斯特Loco Lost", "bold": true}]},
            "inlineActionButton": {"buttonRenderer": {"text": {"runs": [{"text": "Go now"}]},
                "command": {"commandMetadata": {"webCommandMetadata": {"url": "/watch?v=U9xhA27lySE"}},
                    "watchEndpoint": {"videoId": "U9xhA27lySE"}}}}}}));
        assert_eq!(redirect_target(&saida), Some(("U9xhA27lySE".into(), "洛可洛斯特Loco Lost".into())));
        let chegada = banner(json!({"liveChatBannerRedirectRenderer": {
            "bannerMessage": {"runs": [{"text": "月下香幽芳YuFang", "bold": true},
                {"text": " and their viewers just joined. Say hello!"}]},
            "inlineActionButton": {"buttonRenderer": {"text": {"runs": [{"text": "Learn more"}]},
                "command": {"urlEndpoint": {"url": "https://support.google.com/youtube/answer/10359590?hl=en"}}}}}}));
        assert_eq!(redirect_target(&chegada), None);
        let fixada = banner(json!({"liveChatBannerHeaderRenderer": {}}));
        assert_eq!(redirect_target(&fixada), None);
    }

    #[test]
    fn mensagens() {
        let item = json!({"liveChatTextMessageRenderer": {
            "id": "m1", "authorExternalChannelId": "UCabc", "authorName": {"simpleText": "@fulano"},
            "authorBadges": [{"liveChatAuthorBadgeRenderer": {"icon": {"iconType": "MODERATOR"}}}],
            "message": {"runs": [{"text": "oi pessoal "}, {"emoji": {"emojiId": "UCabc/xyz", "shortcuts": [":gato:"], "isCustomEmoji": true,
                "image": {"thumbnails": [{"url": "https://e/24"}, {"url": "https://e/48"}]}}}, {"emoji": {"emojiId": "😀"}}]}}});
        let l = item_line(&item).unwrap();
        assert_eq!(l.name, "fulano");
        assert_eq!(l.color, MODERATOR);
        assert_eq!(l.id, "m1");
        let ps: Vec<(bool, &str)> = l.parts.iter().map(|p| (p.emote, p.text.as_str())).collect();
        assert_eq!(ps, [(false, "oi"), (false, "pessoal"), (true, ":gato:"), (false, "😀")]);
        assert_eq!(l.parts[2].url, "https://e/48");
        let sc = json!({"liveChatPaidMessageRenderer": {"id": "p", "authorName": {"simpleText": "@ciclano"},
            "purchaseAmountText": {"simpleText": "R$ 10,00"}, "message": {"runs": [{"text": "valeu"}]}}});
        let l = item_line(&sc).unwrap();
        assert!(l.system);
        assert_eq!(l.text, "💰 ciclano mandou R$ 10,00: valeu");
    }

    #[test]
    #[ignore]
    fn rede_chat_de_uma_live() {
        // lê o chat da live mais vista por ~12 s
        let l = crate::api::top_streams("", "").unwrap();
        let vid = l[0].video_id.clone();
        let n = Arc::new(Mutex::new(0usize));
        let n2 = n.clone();
        let sink: ChatSink = Arc::new(move |ev| {
            if let ChatEvent::Line { line, .. } = &ev {
                let mut c = n2.lock().unwrap();
                *c += 1;
                if *c <= 8 {
                    println!("  [{}] {}{}", line.name, line.text, line.parts.iter().map(|p| if p.emote { format!(" <{}>", p.text) } else { format!(" {}", p.text) }).collect::<String>());
                }
            }
        });
        let chat = YouTubeChat::new(sink, YouTubeAuth::new(), YouTubeWeb::new());
        chat.join("sala");
        chat.set_room("sala", &vid);
        std::thread::sleep(Duration::from_secs(12));
        println!("chat de {vid}: {} linhas, conectado={}", n.lock().unwrap(), chat.connected());
        chat.leave();
        assert!(*n.lock().unwrap() > 1);
    }
}
