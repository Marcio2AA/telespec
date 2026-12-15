//! Estado do app e a lógica do backend.py do Palco: vagas da multistream (live, qualidade,
//! anúncio, chat), navegação por plataforma, seguidos/favoritos, contas e importação de sessões.
//! Não conhece a interface: marca o que mudou em `Dirty` e o bridge.rs copia para o Slint.

use crate::variant::Variant;
use serde_json::{Value, json};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use telespec_core::config::{self, Config};
use telespec_core::chat::ChatClient;
use telespec_core::util::{bg, cap, now, Res};
use telespec_core::Item;

pub const MAX_STREAMS: usize = 4;
pub const PLATFORMS: [&str; 3] = ["twitch", "kick", "youtube"];

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

pub fn install(app: App) {
    APP.with(|a| *a.borrow_mut() = Some(app));
}

/// Acesso ao estado na thread da interface; depois sincroniza o que mudou com a interface.
pub fn with_app<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    let r = APP.with(|a| match a.try_borrow_mut() {
        Ok(mut g) => g.as_mut().map(f),
        Err(_) => {
            log::warn!("estado do app ocupado (reentrada)");
            None
        }
    });
    crate::bridge::sync();
    r
}

/// Só leitura do estado, sem sincronizar (usado pelo bridge).
pub fn peek<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|a| a.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f)))
}

fn platform_of(i: &Item) -> &'static str {
    match i.platform.as_str() {
        "kick" => "kick",
        "youtube" => "youtube",
        _ => "twitch",
    }
}

pub fn quality_label(name: &str) -> String {
    name.replace("(source)", "(fonte)").replace("audio_only", "Só áudio")
}

pub fn thumb(url: &str, w: u32, h: u32) -> String {
    if url.is_empty() {
        return String::new();
    }
    // ?t= muda a cada 5 min para a miniatura não ficar velha no cache
    format!("{}?t={}", url.replace("{width}", &w.to_string()).replace("{height}", &h.to_string()), (now() / 300.0) as i64)
}

/// Live da Helix -> Item (igual ao _stream do Palco).
pub fn helix_stream(s: &Value, users: Option<&serde_json::Map<String, Value>>) -> Item {
    let st = |k: &str| s[k].as_str().unwrap_or_default().to_string();
    let uid = st("user_id");
    Item {
        platform: "twitch".into(),
        login: st("user_login"),
        name: st("user_name"),
        user_id: uid.clone(),
        title: st("title"),
        game: st("game_name"),
        game_id: st("game_id"),
        viewers: s["viewer_count"].as_i64().unwrap_or(0),
        thumb: thumb(&st("thumbnail_url"), 440, 248),
        avatar: users
            .and_then(|u| u.get(&uid))
            .and_then(|u| u["profile_image_url"].as_str())
            .unwrap_or_default()
            .to_string(),
        live: true,
        language: st("language"),
        ..Default::default()
    }
}

/// O que mudou desde a última sincronização com a interface.
#[derive(Default, Clone)]
pub struct Dirty {
    pub state: bool,
    pub login: bool,
    pub followed: bool,
    pub browse: bool,
    pub error: bool,
    pub web_token: bool,
    pub streams: bool,
    pub focus: bool,
    pub picker: bool,
    pub platform: bool,
    pub kick: bool,
    pub favorites: bool,
    pub yt: bool,
    pub yt_feed: bool,
    pub yt_channel: bool,
    pub comments: bool,
    pub language: bool,
    pub slots: [bool; MAX_STREAMS],
    pub players: [bool; MAX_STREAMS],
    pub toasts: Vec<String>,
    pub stop_requested: bool,
}

impl Dirty {
    pub fn all() -> Dirty {
        Dirty {
            state: true,
            login: true,
            followed: true,
            browse: true,
            error: true,
            web_token: true,
            streams: true,
            focus: true,
            picker: true,
            platform: true,
            kick: true,
            favorites: true,
            yt: true,
            yt_feed: true,
            yt_channel: true,
            comments: true,
            language: true,
            slots: [true; MAX_STREAMS],
            players: [true; MAX_STREAMS],
            toasts: vec![],
            stop_requested: false,
        }
    }
}

/// Uma live aberta na multistream (o StreamSlot do Palco).
pub struct Slot {
    #[allow(dead_code)] // ainda sem uso na interface
    pub index: usize,
    pub used: bool,
    /// dados do canal + status/likes/rating/views/date/chatLogin/ratingBusy em `extra`
    pub info: Item,
    pub variants: Vec<Variant>,
    pub quality: usize,
    pub vod_bad: HashSet<String>,
    pub vod_bad_id: String,
    pub vod_cur: (String, String),
    pub vod_refreshed: HashMap<String, f64>,
    pub ad: bool,
    pub ad_mode: String,
    pub ad_ends: f64,
    pub session_url: String,
    pub url: String,
    /// YouTube: resultado do resolve (formatos DASH/HLS) e a playlist da ponte em uso
    pub yt: Option<Arc<telespec_youtube::api::LiveRes>>,
    /// vídeo gravado/short: os formatos do yt-dlp
    pub vodres: Option<Arc<telespec_youtube::api::VodRes>>,
    pub yt_url: String,
    pub seq: u64,
    pub user_quality: Option<(String, String, String)>,
    /// URL que o player deve abrir (o bridge entrega e limpa); "" + stop = parar
    pub play_url: Option<String>,
    pub stop: bool,
}

impl Slot {
    fn new(index: usize) -> Slot {
        Slot {
            index,
            used: false,
            info: Item::default(),
            variants: vec![],
            quality: 0,
            vod_bad: HashSet::new(),
            vod_bad_id: String::new(),
            vod_cur: Default::default(),
            vod_refreshed: HashMap::new(),
            ad: false,
            ad_mode: String::new(),
            ad_ends: 0.0,
            session_url: String::new(),
            url: String::new(),
            yt: None,
            vodres: None,
            yt_url: String::new(),
            seq: 0,
            user_quality: None,
            play_url: None,
            stop: false,
        }
    }
    pub fn active(&self) -> bool {
        !self.info.login.is_empty()
    }
    pub fn login(&self) -> &str {
        &self.info.login
    }
    pub fn platform(&self) -> &'static str {
        platform_of(&self.info)
    }
    pub fn key(&self) -> String {
        if self.active() { self.info.slot_key() } else { String::new() }
    }
    /// Sala do chat: o canal; vídeo gravado tem sala própria (só um aviso, sem chat).
    pub fn chat_login(&self) -> String {
        let c = self.info.extra_str("chatLogin");
        if c.is_empty() { self.info.login.clone() } else { c }
    }
    #[allow(dead_code)] // ainda sem uso na interface
    pub fn status(&self) -> String {
        self.info.extra_str("status")
    }
    fn set_status(&mut self, s: &str) {
        self.info.set_extra("status", s);
    }
    fn stream_key(&self) -> (String, String, String) {
        (self.platform().into(), self.info.login.clone(), self.info.video_id.clone())
    }
}

pub struct App {
    pub dirty: Dirty,
    pub cfg: Config,
    pub api: Option<Arc<telespec_twitch::helix::Twitch>>,
    pub proxy: Arc<telespec_twitch::adproxy::AdBlockProxy>,
    pub chat: Arc<telespec_twitch::chat::TwitchChat>,
    pub kick_auth: Arc<telespec_kick::auth::KickAuth>,
    pub kick_chat: Arc<telespec_kick::chat::KickChat>,
    pub yt_auth: Arc<telespec_youtube::auth::YouTubeAuth>,
    pub yt_web: Arc<telespec_youtube::auth::YouTubeWeb>,
    pub yt_chat: Arc<telespec_youtube::chat::YouTubeChat>,
    pub ytbridge: Arc<telespec_youtube::dash::DashBridge>,

    pub kick_busy: bool,
    pub kick_cancel: Arc<std::sync::atomic::AtomicBool>,
    pub kick_status: String,
    pub kick_web: String,
    pub kick_web_status: String,
    pub import_pending: i32,

    pub yt_busy: bool,
    pub yt_cancel: Arc<std::sync::atomic::AtomicBool>,
    pub yt_status: String,
    pub yt_web_status: String,
    pub comments: crate::comments::State,
    pub yt_subs: Vec<Item>,
    yt_subs_at: f64,
    yt_subs_src: String,
    pub yt_sub_keys: HashSet<String>,
    pub yt_accounts: Vec<telespec_youtube::auth::Account>,
    pub yt_channels_busy: bool,
    pub yt_pending: HashSet<String>,
    pub ytc: Item,
    pub ytc_tab: String,
    pub ytc_tabs: Vec<String>,
    pub ytc_cont: String,
    pub ytc_more_busy: bool,
    pub ytc_live: Vec<Item>,
    ytc_gen: u64,
    pub ytf_cont: String,
    pub ytf_more_busy: bool,
    pub ytf_shorts: Vec<Item>,
    /// ids dos vídeos na "Assistir mais tarde" (para marcar os cartões)
    pub yt_wl: std::collections::HashSet<String>,
    pub yt_wl_loaded: bool,
    /// assunto buscado dentro do canal aberto
    pub ytc_query: String,

    pub platform: String,
    pub web_user: String,
    pub web_status: String,
    pub web_busy: bool,

    pub ready: bool,
    pub login_code: String,
    pub login_url: String,
    pub login_busy: bool,
    pub login_cancel: Arc<std::sync::atomic::AtomicBool>,
    pub followed_live: Vec<Item>,
    pub twitch_follow_keys: HashSet<String>,
    pub followed_offline: Vec<Item>,
    pub browse: Vec<Item>,
    pub browse_title: String,
    pub browse_kind: String,
    pub browse_game: (String, String),
    browse_gen: u64,
    pub language: String,
    pub loading: bool,
    pub error: String,
    pub slots: Vec<Slot>,
    pub order: Vec<usize>,
    pub focus: usize,
    pub chat_idx: usize,
    pub picker: Vec<Item>,
    pub picker_busy: bool,
    picker_gen: u64,
    refreshing: bool,
    refresh_again: bool,
}

/// Rodar no fundo e voltar ao estado (atalho para o padrão `_bg` do Palco).
pub fn job<T: Send + 'static>(
    work: impl FnOnce() -> Res<T> + Send + 'static,
    done: impl FnOnce(&mut App, T) + Send + 'static,
    fail: impl FnOnce(&mut App, String) + Send + 'static,
) {
    bg(work, move |v| {
        with_app(|a| done(a, v));
    }, move |e| {
        with_app(|a| fail(a, e));
    });
}

impl App {
    /// `chat_sink(plataforma)`: para onde cada chat (twitch/kick/youtube) manda os eventos.
    pub fn new(chat_sink: impl Fn(&'static str) -> telespec_core::chat::ChatSink) -> App {
        let cfg = Config::load();
        let cid = cfg.str("client_id");
        let api = if cid.is_empty() { None } else { Some(telespec_twitch::helix::Twitch::new(&cid)) };
        let kick_auth = telespec_kick::auth::KickAuth::new();
        let yt_auth = telespec_youtube::auth::YouTubeAuth::new();
        let yt_web = telespec_youtube::auth::YouTubeWeb::new();
        telespec_youtube::api::set_session(yt_web.clone());
        // sessão do youtube.com expirada: relê os cookies do navegador padrão
        yt_web.set_cookie_source(Box::new(|| {
            telespec_system::cookies::read_default_browser_sessions().map(|s| s.youtube.into_iter().collect())
        }));
        let mut platform = cfg.str("platform");
        if !PLATFORMS.contains(&platform.as_str()) {
            platform = "twitch".into();
        }
        let language = cfg.str("browse_language");
        let mut app = App {
            dirty: Dirty::all(),
            api,
            proxy: Arc::new(telespec_twitch::adproxy::AdBlockProxy::new().unwrap_or_else(|e| panic!("proxy local: {e}"))),
            chat: telespec_twitch::chat::TwitchChat::new(chat_sink("twitch")),
            kick_chat: telespec_kick::chat::KickChat::new(chat_sink("kick"), kick_auth.clone()),
            kick_auth,
            yt_chat: telespec_youtube::chat::YouTubeChat::new(chat_sink("youtube"), yt_auth.clone(), yt_web.clone()),
            yt_auth,
            yt_web,
            ytbridge: Arc::new(telespec_youtube::dash::DashBridge::new().unwrap_or_else(|e| panic!("ponte DASH local: {e}"))),
            kick_busy: false,
            kick_cancel: Default::default(),
            kick_status: String::new(),
            kick_web: config::load_kick_web_token(),
            kick_web_status: String::new(),
            import_pending: 0,
            yt_busy: false,
            yt_cancel: Default::default(),
            yt_status: String::new(),
            yt_web_status: String::new(),
            comments: Default::default(),
            yt_subs: vec![],
            yt_subs_at: 0.0,
            yt_subs_src: String::new(),
            yt_sub_keys: HashSet::new(),
            yt_accounts: vec![],
            yt_channels_busy: false,
            yt_pending: HashSet::new(),
            ytc: Item::default(),
            ytc_tab: "videos".into(),
            ytc_tabs: vec![],
            ytc_cont: String::new(),
            ytc_more_busy: false,
            ytc_live: vec![],
            ytc_gen: 0,
            ytf_cont: String::new(),
            ytf_more_busy: false,
            ytf_shorts: vec![],
            yt_wl: Default::default(),
            yt_wl_loaded: false,
            ytc_query: String::new(),
            platform,
            web_user: String::new(),
            web_status: String::new(),
            web_busy: false,
            ready: false,
            login_code: String::new(),
            login_url: String::new(),
            login_busy: false,
            login_cancel: Default::default(),
            followed_live: vec![],
            twitch_follow_keys: HashSet::new(),
            followed_offline: vec![],
            browse: vec![],
            browse_title: String::new(),
            browse_kind: "streams".into(),
            browse_game: Default::default(),
            browse_gen: 0,
            language,
            loading: false,
            error: String::new(),
            slots: (0..MAX_STREAMS).map(Slot::new).collect(),
            order: vec![],
            focus: 0,
            chat_idx: 0,
            picker: vec![],
            picker_busy: false,
            picker_gen: 0,
            refreshing: false,
            refresh_again: false,
            cfg,
        };
        let tok = config::load_web_token();
        if !tok.is_empty() {
            telespec_twitch::playback::set_web_token(&tok);
            app.check_web_token(tok, false);
        }
        app
    }

    pub fn toast(&mut self, msg: impl Into<String>) {
        self.dirty.toasts.push(msg.into());
    }

    #[allow(dead_code)] // ainda sem uso na interface
    fn set_error(&mut self, msg: String) {
        self.error = msg;
        self.loading = false;
        self.dirty.error = true;
        self.dirty.browse = true;
    }

    fn slot_changed(&mut self, i: usize) {
        self.dirty.slots[i] = true;
        self.dirty.streams = true;
    }

    pub fn logged_in(&self) -> bool {
        self.api.as_ref().is_some_and(|a| a.user().is_some())
    }

    pub fn twitch_skipped(&self) -> bool {
        self.cfg.bool("skip_twitch")
    }

    pub fn yt_account(&self) -> bool {
        self.yt_auth.logged_in() || self.yt_web.active()
    }

    // ================================================================ vagas: abrir / fechar
    fn chat_join(&mut self, i: usize) {
        let room = self.slots[i].chat_login();
        match self.slots[i].platform() {
            "kick" => telespec_core::chat::ChatClient::join(&*self.kick_chat, &room),
            "youtube" => telespec_core::chat::ChatClient::join(&*self.yt_chat, &room),
            _ => telespec_core::chat::ChatClient::join(&*self.chat, &room),
        }
    }

    fn chat_part(&mut self, platform: &str, room: &str) {
        match platform {
            "kick" => telespec_core::chat::ChatClient::part(&*self.kick_chat, room),
            "youtube" => telespec_core::chat::ChatClient::part(&*self.yt_chat, room),
            _ => telespec_core::chat::ChatClient::part(&*self.chat, room),
        }
    }

    pub fn chat_client(&self, platform: &str) -> &dyn telespec_core::chat::ChatClient {
        match platform {
            "kick" => &*self.kick_chat,
            "youtube" => &*self.yt_chat,
            _ => &*self.chat,
        }
    }

    pub fn slot_open(&mut self, i: usize, info: &Item) {
        let platform = platform_of(info);
        let mut login = info.login.clone();
        if platform != "youtube" {
            login = login.to_lowercase();
        }
        if login.is_empty() {
            return;
        }
        if self.slots[i].active() {
            self.slot_close(i, false);
        }
        let s = &mut self.slots[i];
        s.seq += 1;
        let seq = s.seq;
        s.used = true;
        let vod = platform == "youtube" && info.vod && !info.video_id.is_empty();
        let mut ni = Item {
            platform: platform.into(),
            login: login.clone(),
            vod,
            short: vod && info.short,
            name: if info.name.is_empty() { login.clone() } else { info.name.clone() },
            title: info.title.clone(),
            game: info.game.clone(),
            viewers: info.viewers,
            avatar: info.avatar.clone(),
            video_id: info.video_id.clone(),
            ..Default::default()
        };
        ni.set_extra("chatLogin", if vod { format!("v:{}", info.video_id) } else { String::new() });
        ni.set_extra("likes", "");
        ni.set_extra("rating", "");
        ni.set_extra("status", "Conectando…");
        s.info = ni;
        s.variants.clear();
        self.set_ad(i, false, "", 0.0);
        self.chat_join(i);
        self.slot_changed(i);
        if vod {
            self.open_vod(i, seq, String::new());
        } else if platform == "kick" {
            self.open_kick(i, seq, String::new());
        } else if platform == "youtube" {
            self.open_youtube(i, seq, String::new());
        } else {
            self.open_twitch(i, seq, info.title.is_empty() || info.avatar.is_empty());
        }
    }

    fn open_twitch(&mut self, i: usize, seq: u64, need_info: bool) {
        let login = self.slots[i].login().to_string();
        let api = self.api.clone();
        job(
            move || {
                use telespec_twitch::playback as pb;
                let master = pb::master_playlist(&login, telespec_twitch::adproxy::PRIMARY_PLAYER_TYPE)?;
                let variants: Vec<Variant> = pb::parse_master(&master).into_iter().map(Variant::from).collect();
                if variants.is_empty() {
                    return Err("a live não tem nenhuma qualidade disponível".into());
                }
                let (mut stream, mut avatar) = (None, String::new());
                if let Some(api) = api.filter(|_| need_info) {
                    if api.user().is_none() {
                        let _ = api.validate(); // ainda validando o login (ex.: canais abertos no início)
                    }
                    if api.user().is_some() {
                        stream = api.streams_by_login(&[login.clone()]).ok().and_then(|v| v.into_iter().next());
                        if let Some(s) = &stream {
                            let uid = s["user_id"].as_str().unwrap_or_default().to_string();
                            avatar = api
                                .users_by_id(&[uid.clone()])
                                .ok()
                                .and_then(|m| m.get(&uid).and_then(|u| u["profile_image_url"].as_str().map(str::to_string)))
                                .unwrap_or_default();
                        }
                    }
                }
                Ok((variants, stream, avatar))
            },
            move |a, (variants, stream, avatar)| {
                if a.slots[i].seq != seq {
                    return; // a vaga já foi fechada/trocada
                }
                let want = a.cfg.str("quality");
                let idx = variants.iter().position(|v| v.group == want).unwrap_or(0);
                let s = &mut a.slots[i];
                s.variants = variants;
                if let Some(st) = stream {
                    s.info.title = st["title"].as_str().unwrap_or_default().into();
                    s.info.game = st["game_name"].as_str().unwrap_or_default().into();
                    s.info.viewers = st["viewer_count"].as_i64().unwrap_or(0);
                    if let Some(n) = st["user_name"].as_str().filter(|n| !n.is_empty()) {
                        s.info.name = n.into();
                    }
                }
                if !avatar.is_empty() {
                    s.info.avatar = avatar;
                }
                a.start_quality(i, idx);
            },
            move |a, msg| {
                if a.slots[i].seq == seq {
                    a.slots[i].set_status(&msg);
                    a.slot_changed(i);
                }
            },
        );
    }

    fn open_kick(&mut self, i: usize, seq: u64, quality_group: String) {
        let login = self.slots[i].login().to_string();
        job(
            move || {
                let data = telespec_kick::api::channel(&login)?;
                // fora do ar não há vídeo, mas o chat funciona: os dados do canal vêm sempre
                let variants = telespec_kick::api::variants(&data).map(|v| v.into_iter().map(Variant::from).collect::<Vec<Variant>>());
                Ok((telespec_kick::api::channel_info(&data), variants))
            },
            move |a, (ch, variants)| {
                if a.slots[i].seq != seq {
                    return;
                }
                let variants = match variants {
                    Ok(v) => v,
                    Err(msg) => {
                        let login = a.slots[i].info.login.clone();
                        a.kick_chat.set_room(&login, &ch.extra_str("chatroomId"), &ch.extra_str("channelId"), &ch.user_id);
                        let s = &mut a.slots[i];
                        s.info.name = ch.name.clone();
                        if s.info.avatar.is_empty() {
                            s.info.avatar = ch.avatar.clone();
                        }
                        s.set_status(&cap(&msg));
                        a.slot_changed(i);
                        return;
                    }
                };
                let want = if quality_group.is_empty() { a.cfg.str("quality") } else { quality_group };
                let idx = variants.iter().position(|v| v.group == want).unwrap_or(0);
                let s = &mut a.slots[i];
                s.variants = variants;
                s.info.name = ch.name.clone();
                s.info.title = ch.title.clone();
                s.info.game = ch.game.clone();
                s.info.viewers = ch.viewers;
                if s.info.avatar.is_empty() {
                    s.info.avatar = ch.avatar.clone();
                }
                let login = s.info.login.clone();
                a.kick_chat.set_room(&login, &ch.extra_str("chatroomId"), &ch.extra_str("channelId"), &ch.user_id);
                a.start_quality(i, idx);
            },
            move |a, msg| {
                if a.slots[i].seq == seq {
                    a.slots[i].set_status(&cap(&msg));
                    a.slot_changed(i);
                }
            },
        );
    }

    fn open_youtube(&mut self, i: usize, seq: u64, quality_group: String) {
        let want_info = self.slots[i].info.clone();
        job(
            move || {
                use telespec_youtube::api as yt;
                let mut res = yt::resolve(&want_info)?;
                if want_info.avatar.is_empty() {
                    // aberto só pelo id (ex.: favorito antigo): busca o avatar
                    let cid = if res.channel_id.is_empty() { want_info.login.clone() } else { res.channel_id.clone() };
                    match yt::channel_basic(&cid) {
                        Ok(b) => res.avatar = b.avatar,
                        Err(e) => log::info!("avatar do canal: {e}"),
                    }
                }
                let variants: Vec<Variant> = yt::variants(&res)?.into_iter().map(Variant::from).collect();
                Ok((Arc::new(res), variants))
            },
            move |a, (data, variants)| {
                if a.slots[i].seq != seq {
                    return;
                }
                let want = if quality_group.is_empty() { a.cfg.str("quality") } else { quality_group };
                let idx = variants.iter().position(|v| v.group == want).unwrap_or(0);
                let s = &mut a.slots[i];
                s.variants = variants;
                if !data.title.is_empty() {
                    s.info.title = data.title.clone();
                }
                if (s.info.name.is_empty() || s.info.name == s.info.login) && !data.name.is_empty() {
                    s.info.name = data.name.clone();
                }
                if s.info.avatar.is_empty() {
                    s.info.avatar = data.avatar.clone();
                }
                if data.viewers > 0 {
                    s.info.viewers = data.viewers;
                }
                s.info.video_id = data.video_id.clone();
                let (login, vid) = (s.info.login.clone(), data.video_id.clone());
                s.yt = Some(data);
                a.yt_chat.set_room(&login, &vid);
                a.start_quality(i, idx);
                a.load_rating(i, seq);
            },
            move |a, msg| {
                if a.slots[i].seq == seq {
                    a.slots[i].set_status(&cap(&msg));
                    a.slot_changed(i);
                    let login = a.slots[i].login().to_string();
                    a.yt_chat.notice(&login, "O chat aparece quando a live estiver no ar.");
                }
            },
        );
    }

    /// Vídeo gravado ou short do YouTube (tem começo e fim: barra de tempo, sem chat).
    fn open_vod(&mut self, i: usize, seq: u64, quality_group: String) {
        let want = self.slots[i].info.clone();
        job(
            move || {
                use telespec_youtube::api as yt;
                let mut res = match yt::resolve_vod(&want.video_id)? {
                    yt::VodOrLive::Vod(v) => *v,
                    yt::VodOrLive::LiveNow(l) => return Err(format!("LIVE:{}", l.video_id)),
                };
                if want.avatar.is_empty() && !res.channel_id.is_empty() {
                    match yt::channel_basic(&res.channel_id) {
                        Ok(b) => res.avatar = b.avatar,
                        Err(e) => log::info!("avatar do canal: {e}"),
                    }
                }
                let variants: Vec<Variant> = yt::vod_variants(&res).into_iter().map(Variant::from).collect();
                Ok((Arc::new(res), variants))
            },
            move |a, (data, variants)| {
                if a.slots[i].seq != seq {
                    return;
                }
                let want_q = if quality_group.is_empty() { a.cfg.str("quality") } else { quality_group };
                let idx = variants.iter().position(|v| v.group == want_q).unwrap_or(0);
                let s = &mut a.slots[i];
                s.variants = variants;
                if !data.title.is_empty() {
                    s.info.title = data.title.clone();
                }
                if s.info.name.is_empty() || s.info.name == s.info.login {
                    s.info.name = data.name.clone();
                }
                if s.info.avatar.is_empty() {
                    s.info.avatar = data.avatar.clone();
                }
                if !data.channel_id.is_empty() {
                    s.info.login = data.channel_id.clone();
                }
                s.vodres = Some(data);
                let room = s.chat_login();
                a.yt_chat.notice(&room, "Vídeos gravados e shorts não têm chat ao vivo.");
                a.start_quality(i, idx);
                a.load_rating(i, seq);
            },
            move |a, msg| {
                if a.slots[i].seq != seq {
                    return;
                }
                if let Some(m) = msg.strip_prefix("LIVE:") {
                    // era uma live no ar: abre como live
                    log::info!("vídeo é uma live no ar: {m}");
                    a.slots[i].info.vod = false;
                    a.slots[i].info.short = false;
                    a.slots[i].info.video_id = m.to_string();
                    a.slots[i].info.set_extra("chatLogin", "");
                    let room = a.slots[i].chat_login();
                    a.chat_join(i);
                    let _ = room;
                    a.open_youtube(i, seq, String::new());
                    return;
                }
                a.slots[i].set_status(&cap(&msg));
                a.slot_changed(i);
                let room = a.slots[i].chat_login();
                a.yt_chat.notice(&room, "Vídeos gravados e shorts não têm chat ao vivo.");
            },
        );
    }

    /// Curtidas do vídeo e, com a conta conectada, se você deu gostei/não gostei.
    fn load_rating(&mut self, i: usize, seq: u64) {
        let s = &self.slots[i];
        let vid = if s.info.video_id.is_empty() {
            s.yt.as_ref().map(|y| y.video_id.clone()).or(s.vodres.as_ref().map(|y| y.video_id.clone())).unwrap_or_default()
        } else {
            s.info.video_id.clone()
        };
        if vid.is_empty() {
            return;
        }
        let web = self.yt_web.active().then(|| self.yt_web.clone());
        let oauth = (web.is_none() && self.yt_auth.logged_in()).then(|| self.yt_auth.clone());
        let vid2 = vid.clone();
        job(
            move || {
                use telespec_youtube::api as yt;
                let mut info = match yt::video_info(&vid, web.as_deref()) {
                    Ok(i) => i,
                    Err(e) if web.is_some() => {
                        log::info!("curtidas (sessão): {e}");
                        yt::video_info(&vid, None)? // sessão expirada: ao menos o número de curtidas
                    }
                    Err(e) => return Err(e),
                };
                if let Some(o) = oauth {
                    match o.get_rating(&vid) {
                        Ok(r) => info.status = r,
                        Err(e) => log::info!("avaliação do vídeo: {e}"),
                    }
                }
                Ok(info)
            },
            move |a, info| {
                if a.slots[i].seq != seq {
                    return;
                }
                let st = info.status.to_lowercase();
                let rating = if st == "indifferent" { "none".to_string() } else { st };
                let s = &mut a.slots[i];
                s.info.set_extra("likes", info.likes.clone());
                s.info.set_extra("rating", rating);
                s.info.set_extra("views", info.views.clone());
                s.info.set_extra("date", info.date.clone());
                a.slot_changed(i);
            },
            move |_, msg| log::info!("curtidas de {vid2}: {msg}"),
        );
    }

    fn close_yt(&mut self, i: usize) {
        let u = std::mem::take(&mut self.slots[i].yt_url);
        if !u.is_empty() {
            self.ytbridge.close(&u);
        }
    }

    pub fn slot_close(&mut self, i: usize, notify: bool) {
        self.slots[i].seq += 1;
        self.close_yt(i);
        self.slots[i].yt = None;
        self.slots[i].vodres = None;
        let su = std::mem::take(&mut self.slots[i].session_url);
        if !su.is_empty() {
            self.proxy.close(&su);
        }
        let old = self.slots[i].chat_login();
        let plat = self.slots[i].platform();
        let s = &mut self.slots[i];
        s.info = Item::default();
        s.variants.clear();
        s.url.clear();
        self.set_ad(i, false, "", 0.0);
        if notify {
            self.slots[i].stop = true;
            self.slots[i].play_url = None;
            self.slot_changed(i);
        }
        if !old.is_empty() {
            self.chat_part(plat, &old);
        }
    }

    fn emit_play(&mut self, i: usize, url: String) {
        self.slots[i].stop = false;
        self.slots[i].play_url = Some(url);
        self.dirty.players[i] = true;
    }

    pub fn start_quality(&mut self, i: usize, idx: usize) {
        let su = std::mem::take(&mut self.slots[i].session_url);
        if !su.is_empty() {
            self.proxy.close(&su);
        }
        self.close_yt(i);
        self.slots[i].quality = idx;
        let Some(v) = self.slots[i].variants.get(idx).cloned() else { return };
        let platform = self.slots[i].platform();
        if platform == "youtube" && v.url.starts_with("ytvod:") {
            self.start_vod(i, idx);
            return;
        }
        if platform == "youtube" {
            let url = if let Some(rest) = v.url.strip_prefix("ytdash:") {
                // DASH do YouTube (até 4K) -> playlist HLS local
                let (vid, aid) = rest.split_once(':').unwrap_or((rest, ""));
                let s = &self.slots[i];
                let yt = s.yt.clone();
                let info = s.info.clone();
                let dash = yt.as_ref().map(|y| y.dash.clone()).unwrap_or_default();
                let refresh: telespec_youtube::dash::Refresh = Arc::new(move || telespec_youtube::api::resolve(&info).map(|r| r.dash));
                let yurl = self.ytbridge.open(&dash, vid, aid, refresh);
                let start = self.ytbridge.live_start(&yurl);
                self.slots[i].yt_url = yurl.clone();
                // "#ts-live-start=N": o player começa N pedaços antes do "ao vivo" (folga)
                format!("{yurl}#ts-live-start={start}")
            } else {
                v.url.clone() // HLS do próprio YouTube (hls-bitrate no mpv)
            };
            let s = &mut self.slots[i];
            s.url = url.clone();
            s.set_status("");
            self.slot_changed(i);
            self.emit_play(i, url);
            return;
        }
        if platform == "kick" {
            // sem anúncios: o mpv toca o HLS direto
            let s = &mut self.slots[i];
            s.url = v.url.clone();
            s.set_status("");
            self.slot_changed(i);
            self.emit_play(i, v.url);
            return;
        }
        let login = self.slots[i].login().to_string();
        let (url, sess) = self.proxy.open(&login, &v.into(), ad_callback(i, String::new()));
        sess.set_on_ad(ad_callback(i, url.clone()));
        let s = &mut self.slots[i];
        s.session_url = url.clone();
        s.url.clear();
        s.set_status("");
        self.slot_changed(i);
        job(
            move || Ok(sess.wait_ready()),
            move |a, ok| {
                if a.slots[i].session_url != url {
                    return; // trocou de canal/qualidade nesse meio tempo
                }
                if ok {
                    a.slots[i].url = url.clone();
                    a.slot_changed(i);
                    a.emit_play(i, url);
                } else {
                    a.slots[i].set_status("A live não respondeu. Tente de novo.");
                    a.slot_changed(i);
                }
            },
            |_, _| {},
        );
    }

    /// Vídeo gravado: escolhe os links que respondem, sempre na qualidade escolhida (vídeo: HLS
    /// e, de reserva, o link direto da mesma altura; áudio: HLS e https). Formato que falha fica
    /// marcado e é pulado naquele vídeo.
    fn start_vod(&mut self, i: usize, idx: usize) {
        let Some(yt) = self.slots[i].vodres.clone() else { return };
        let video_id = yt.video_id.clone();
        let s = &mut self.slots[i];
        if s.vod_bad_id != video_id {
            s.vod_bad_id = video_id.clone();
            s.vod_bad.clear();
        }
        let url = s.variants[idx].url.clone();
        let mut parts = url.splitn(3, ':');
        parts.next();
        let vid = parts.next().unwrap_or("").to_string();
        let aid_unused = parts.next().unwrap_or("").to_string();
        let _ = aid_unused;
        let fmts = &yt.formats;
        let bad = &s.vod_bad;
        let mut vids: Vec<String> = Vec::new();
        for x in [vid.clone(), yt.video_alt.get(&vid).cloned().unwrap_or_default()] {
            if !x.is_empty() && fmts.contains_key(&x) && !bad.contains(&x) && !vids.contains(&x) {
                vids.push(x);
            }
        }
        let mut auds: Vec<String> = Vec::new();
        for x in [yt.audio.clone(), yt.audio_alt.clone()] {
            if !x.is_empty() && fmts.contains_key(&x) && !bad.contains(&x) && !auds.contains(&x) {
                auds.push(x);
            }
        }
        let audio_only = vid.is_empty();
        if (vids.is_empty() && !audio_only) || (audio_only && auds.is_empty()) {
            self.vod_refresh(i, idx, "o vídeo");
            return;
        }
        let seq = s.seq;
        s.set_status("");
        self.slot_changed(i);
        let fmts2 = yt.formats.clone();
        let has_auds = !auds.is_empty();
        job(
            move || {
                let mut bad_new = Vec::new();
                let mut first_ok = |ids: &[String]| -> String {
                    for x in ids {
                        if telespec_youtube::api::probe(&fmts2[x], 2) {
                            return x.clone();
                        }
                        log::info!("{video_id}: o formato {x} não responde, tentando o próximo");
                        bad_new.push(x.clone());
                    }
                    String::new()
                };
                let v = if audio_only { String::new() } else { first_ok(&vids) };
                let a = first_ok(&auds);
                Ok((v, a, bad_new, video_id))
            },
            move |a, (v, au, bad_new, video_id)| {
                let s = &mut a.slots[i];
                s.vod_bad.extend(bad_new);
                let same = s.vodres.as_ref().is_some_and(|y| Arc::ptr_eq(y, &yt));
                if s.seq != seq || s.quality != idx || !same {
                    return; // trocou de vídeo/qualidade nesse meio tempo
                }
                if (!audio_only && v.is_empty()) || (audio_only && au.is_empty()) {
                    a.vod_refresh(i, idx, "o vídeo");
                    return;
                }
                if has_auds && au.is_empty() {
                    log::info!("{video_id}: nenhum caminho do áudio responde; vídeo sem som");
                    a.toast("O YouTube não entregou o áudio deste vídeo agora. Tente abrir de novo daqui a pouco.");
                }
                let s = &mut a.slots[i];
                s.vod_cur = (v.clone(), au.clone());
                let vurl = yt.formats.get(&v).cloned().unwrap_or_default();
                let aurl = yt.formats.get(&au).cloned().unwrap_or_default();
                let main = if vurl.is_empty() { aurl.clone() } else { vurl.clone() };
                let mut url = format!("{main}#ts-vod={video_id}");
                if !vurl.is_empty() && !aurl.is_empty() {
                    url += &format!("#ts-audio={aurl}");
                }
                s.url = url.clone();
                a.slot_changed(i);
                a.emit_play(i, url);
            },
            |_, _| {},
        );
    }

    /// Todos os links falharam: pede links novos ao YouTube (1x a cada 2 min); senão avisa.
    fn vod_refresh(&mut self, i: usize, idx: usize, what: &str) {
        let video_id = self.slots[i].vodres.as_ref().map(|y| y.video_id.clone()).unwrap_or_default();
        let last = self.slots[i].vod_refreshed.get(&video_id).copied().unwrap_or(0.0);
        if now() - last > 120.0 {
            let s = &mut self.slots[i];
            s.vod_refreshed = HashMap::from([(video_id.clone(), now())]);
            s.vod_bad.clear();
            log::info!("{video_id}: nenhum link d{what} responde, pedindo links novos");
            s.seq += 1;
            let (seq, group) = (s.seq, s.variants.get(idx).map(|v| v.group.clone()).unwrap_or_default());
            self.open_vod(i, seq, group);
            return;
        }
        log::info!("{video_id}: o YouTube não está entregando {what}");
        self.slots[i].set_status("O YouTube não está entregando este vídeo agora. Tente de novo daqui a pouco.");
        self.slot_changed(i);
    }

    pub fn set_quality(&mut self, i: usize, idx: usize) {
        let s = &self.slots[i];
        if idx < s.variants.len() && idx != s.quality {
            let g = s.variants[idx].group.clone();
            self.cfg.set("quality", json!(g));
            self.cfg.save();
            self.slots[i].user_quality = Some(self.slots[i].stream_key()); // escolha da pessoa: não baixa sozinho
            self.start_quality(i, idx);
        }
    }

    /// O vídeo gravado abriu sem o áudio: marca esse caminho como ruim e reabre com o outro.
    pub fn audio_missing(&mut self, i: usize) {
        let s = &self.slots[i];
        if !(s.active() && s.platform() == "youtube" && s.info.vod && !s.variants.is_empty()) {
            return;
        }
        let a = s.vod_cur.1.clone();
        let Some(yt) = s.vodres.clone() else { return };
        if !a.is_empty() {
            log::info!("{}: o áudio {a} não abriu no mpv", yt.video_id);
            self.slots[i].vod_bad.insert(a);
        }
        let bad = &self.slots[i].vod_bad;
        let any = [yt.audio.clone(), yt.audio_alt.clone()].iter().any(|x| !x.is_empty() && !bad.contains(x));
        let q = self.slots[i].quality;
        if any {
            self.start_vod(i, q);
        } else if now() - self.slots[i].vod_refreshed.get(&yt.video_id).copied().unwrap_or(0.0) > 120.0 {
            self.vod_refresh(i, q, "o áudio");
        } else {
            self.toast("O YouTube não entregou o áudio deste vídeo agora. Tente abrir de novo daqui a pouco.");
        }
    }

    /// Vídeo decodificado na CPU acima de 1080p: baixa para a melhor qualidade até 1080p,
    /// a não ser que a pessoa tenha escolhido essa.
    pub fn lower_for_cpu(&mut self, i: usize, height: i64) {
        let s = &self.slots[i];
        if s.user_quality.as_ref() == Some(&s.stream_key()) {
            return;
        }
        let h = |v: &Variant| v.resolution.split('x').nth(1).and_then(|x| x.parse::<i64>().ok()).unwrap_or(0);
        let best = s
            .variants
            .iter()
            .enumerate()
            .filter(|(_, v)| (1..=1080).contains(&h(v)))
            .max_by_key(|(_, v)| (h(v), v.bandwidth))
            .map(|(k, _)| k);
        let Some(idx) = best else { return };
        if idx == s.quality {
            return;
        }
        let name = s.variants[idx].name.clone();
        log::info!("{}: {height}p decodificado na CPU; baixando para {name}", s.info.login);
        self.toast(format!(
            "Sua placa de vídeo não decodifica este vídeo em {height}p, e a CPU ficaria sobrecarregada: usando {name}. Dá para trocar a qualidade no player."
        ));
        self.start_quality(i, idx);
    }

    /// O mpv falhou: reabre a mesma live com uma sessão nova.
    pub fn retry(&mut self, i: usize) {
        let s = &self.slots[i];
        if !s.active() {
            return;
        }
        let platform = s.platform();
        if platform == "kick" || platform == "youtube" {
            // o link do vídeo expira: pede de novo
            let group = s.variants.get(s.quality).map(|v| v.group.clone()).unwrap_or_default();
            self.slots[i].seq += 1;
            let seq = self.slots[i].seq;
            if platform == "kick" {
                self.open_kick(i, seq, group);
            } else if self.slots[i].info.vod {
                let s = &mut self.slots[i];
                if !s.vod_cur.0.is_empty() && s.vodres.is_some() {
                    log::info!("{}: o formato {} falhou no mpv", s.info.video_id, s.vod_cur.0);
                    let v = s.vod_cur.0.clone();
                    s.vod_bad.insert(v);
                    let q = s.quality;
                    self.start_vod(i, q);
                } else {
                    self.open_vod(i, seq, group);
                }
            } else {
                self.close_yt(i);
                self.open_youtube(i, seq, group);
            }
        } else if !s.variants.is_empty() {
            let q = s.quality;
            self.start_quality(i, q);
        }
    }

    pub fn set_ad(&mut self, i: usize, active: bool, mode: &str, ends: f64) {
        let s = &mut self.slots[i];
        if (s.ad, s.ad_mode.as_str(), s.ad_ends) != (active, mode, ends) {
            s.ad = active;
            s.ad_mode = mode.into();
            s.ad_ends = ends;
            self.dirty.slots[i] = true;
        }
    }
}

/// Avisos de anúncio do proxy (thread dele) -> vaga i, se a sessão ainda for a mesma.
fn ad_callback(i: usize, url: String) -> telespec_twitch::adproxy::AdCallback {
    Arc::new(move |active: bool, mode: String, ends: f64| {
        let url = url.clone();
        telespec_core::util::ui(move || {
            with_app(|a| {
                if !url.is_empty() && url == a.slots[i].session_url {
                    a.set_ad(i, active, &mode, ends);
                }
            });
        });
    })
}

/// Acessores dos contadores internos (usados pelo backend.rs).
impl App {
    pub fn browse_gen(&self) -> u64 {
        self.browse_gen
    }
    pub fn bump_browse(&mut self) -> u64 {
        self.browse_gen += 1;
        self.browse_gen
    }
    pub fn ytc_gen(&self) -> u64 {
        self.ytc_gen
    }
    pub fn ytc_gen_bump(&mut self) {
        self.ytc_gen += 1;
    }
    pub fn picker_gen_bump(&mut self) -> u64 {
        self.picker_gen += 1;
        self.picker_gen
    }
    pub fn picker_gen_now(&self) -> u64 {
        self.picker_gen
    }
    pub fn is_refreshing(&self) -> bool {
        self.refreshing
    }
    pub fn set_refreshing(&mut self, v: bool) {
        self.refreshing = v;
    }
    pub fn set_refresh_again(&mut self) {
        self.refresh_again = true;
    }
    pub fn take_refresh_again(&mut self) -> bool {
        std::mem::take(&mut self.refresh_again)
    }
    pub fn yt_subs_src_get(&self) -> String {
        self.yt_subs_src.clone()
    }
    pub fn yt_subs_at_get(&self) -> f64 {
        self.yt_subs_at
    }
    pub fn set_yt_subs_at(&mut self, t: f64) {
        self.yt_subs_at = t;
    }
    pub fn set_yt_subs_meta(&mut self, t: f64, src: String) {
        self.yt_subs_at = t;
        self.yt_subs_src = src;
    }
}
