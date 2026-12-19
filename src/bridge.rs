//! Liga o estado (app.rs/backend.rs) à interface Slint (crates/ui): copia o que mudou para as
//! propriedades dos globais `Backend`, `UiPrefs` e `Updater`, responde aos callbacks, guarda as
//! mensagens do chat de cada sala e cuida dos players (mpv) e do desenho dos vídeos.
//!
//! Regra de reentrada: o estado da ponte (`UI`) nunca fica emprestado enquanto se chama
//! `with_app` (que termina chamando `sync`, que empresta a ponte de novo).

use crate::app::{self, App, MAX_STREAMS, peek, with_app};
use crate::player::Player;
use crate::video::Video;
use crate::images;
use serde_json::{Map, Value, json};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;
use std::sync::Arc;
use telespec_core::chat::{ChatEvent, ChatLine as CLine, MAX_MESSAGES};
use telespec_core::config;
use telespec_core::util::now;
use telespec_core::Item;
use telespec_youtube::comments as yc;
use telespec_ui as ui;

const DELETED: &str = "<mensagem apagada>";

// ==================================================================== modelos persistentes
#[derive(Default)]
struct Models {
    followed_live: Rc<VecModel<ui::Item>>,
    followed_offline: Rc<VecModel<ui::Item>>,
    sidebar: Rc<VecModel<ui::Item>>,
    browse: Rc<VecModel<ui::Item>>,
    search_categories: Rc<VecModel<ui::Item>>,
    search_channels: Rc<VecModel<ui::Item>>,
    search_videos: Rc<VecModel<ui::Item>>,
    yt_feed_shorts: Rc<VecModel<ui::Item>>,
    yt_channel_live: Rc<VecModel<ui::Item>>,
    picker_results: Rc<VecModel<ui::Item>>,
    picker_items: Rc<VecModel<ui::Item>>,
    slots: Rc<VecModel<ui::SlotData>>,
    order: Rc<VecModel<i32>>,
    chat_lines: Rc<VecModel<ui::ChatLine>>,
    comments: Rc<VecModel<ui::CommentRow>>,
    comment_sorts: Rc<VecModel<SharedString>>,
    chat_unread: Rc<VecModel<bool>>,
    /// estatísticas para nerds de cada vaga (índice = vaga)
    stats: Rc<VecModel<ui::NerdStats>>,
    yt_channels: Rc<VecModel<ui::YtChannelChoice>>,
    yt_accounts: Rc<VecModel<ui::YtAccount>>,
}

/// Troca o conteúdo do modelo mexendo só nas linhas que mudaram (não perde a rolagem).
fn update_model<T: Clone + PartialEq + 'static>(m: &VecModel<T>, new: Vec<T>) {
    let n = new.len();
    for (i, v) in new.into_iter().enumerate() {
        if i < m.row_count() {
            if m.row_data(i).as_ref() != Some(&v) {
                m.set_row_data(i, v);
            }
        } else {
            m.push(v);
        }
    }
    while m.row_count() > n {
        m.remove(m.row_count() - 1);
    }
}

// ==================================================================== chat
/// Uma mensagem guardada: a original e a convertida para a interface.
struct Msg {
    line: CLine,
    ui: ui::ChatLine,
    /// alguma imagem (emote/insígnia) ainda não tinha chegado na conversão
    missing: bool,
}

#[derive(Default)]
struct Room {
    msgs: VecDeque<Msg>,
}

fn room_key(platform: &str, room: &str) -> String {
    format!("{platform}|{room}")
}

fn color(hex: &str) -> slint::Color {
    let h = hex.trim_start_matches('#');
    u32::from_str_radix(h, 16)
        .ok()
        .filter(|_| h.len() == 6)
        .map(|v| slint::Color::from_rgb_u8((v >> 16) as u8, (v >> 8) as u8, v as u8))
        .unwrap_or(slint::Color::from_rgb_u8(0xbf, 0x94, 0xff))
}

fn convert_line(l: &CLine) -> (ui::ChatLine, bool) {
    let mut missing = false;
    let mut img = |url: &str| -> slint::Image {
        if url.is_empty() {
            return slint::Image::default();
        }
        if let Some(i) = images::cached(url) {
            return i;
        }
        missing = true;
        images::get(url, |_| CHAT_IMG.with(|c| c.set(true)))
    };
    let parts: Vec<ui::ChatPart> = l
        .parts
        .iter()
        .map(|p| ui::ChatPart {
            emote: p.emote,
            text: p.text.as_str().into(),
            img: if p.emote { img(&p.url) } else { slint::Image::default() },
            w: p.w,
            h: p.h,
            link: p.link,
        })
        .collect();
    let badges: Vec<slint::Image> = l.badges.iter().map(|b| img(b)).collect();
    (
        ui::ChatLine {
            name: l.name.as_str().into(),
            color: color(&l.color),
            text: l.text.as_str().into(),
            system: l.system,
            italic: l.italic,
            reply: l.reply,
            parts: ModelRc::from(Rc::new(VecModel::from(parts))),
            badges: ModelRc::from(Rc::new(VecModel::from(badges))),
        },
        missing,
    )
}

impl Msg {
    fn new(line: CLine) -> Msg {
        let (ui, missing) = convert_line(&line);
        Msg { line, ui, missing }
    }
}

// ==================================================================== preferências da interface
/// ui.json (uiprefs.py do Palco).
struct Prefs(Map<String, Value>);

const AVATAR_SOURCES: [&str; 5] = ["auto", "twitch", "kick", "youtube", "photo"];

impl Prefs {
    fn load() -> Prefs {
        Prefs(config::load(config::UI_PREFS))
    }
    fn save(&self) {
        config::save(config::UI_PREFS, &Value::Object(self.0.clone()));
    }
    fn put(&mut self, k: &str, v: Value) {
        if self.0.get(k) != Some(&v) {
            self.0.insert(k.into(), v);
            self.save();
        }
    }
    fn str(&self, k: &str, def: &str) -> String {
        self.0.get(k).and_then(|v| v.as_str()).unwrap_or(def).to_string()
    }
    fn bool(&self, k: &str, def: bool) -> bool {
        self.0.get(k).and_then(|v| v.as_bool()).unwrap_or(def)
    }
    fn photo_path(&self) -> Option<std::path::PathBuf> {
        let p = self.str("avatar_photo", "");
        (!p.is_empty()).then(|| std::path::PathBuf::from(p)).filter(|p| p.exists())
    }
    fn avatar_source(&self) -> String {
        let v = self.str("avatar_source", "auto");
        if v == "photo" && self.photo_path().is_none() {
            return "auto".into();
        }
        if AVATAR_SOURCES.contains(&v.as_str()) { v } else { "auto".into() }
    }
}

// ==================================================================== estado da ponte
struct Ui {
    win: slint::Weak<ui::AppWindow>,
    m: Models,
    players: Vec<Option<Player>>,
    video: Video,
    /// quadro (textura) de cada vaga
    frames: Vec<slint::Image>,
    /// texturas a liberar no próximo desenho (precisa do OpenGL ativo)
    to_free: Vec<usize>,
    /// rótulos das qualidades já entregues (reaproveita o modelo se não mudou)
    qualities: Vec<(Vec<String>, ModelRc<SharedString>)>,
    retries: [u32; MAX_STREAMS],
    rooms: HashMap<String, Room>,
    /// sala mostrada no painel (plataforma|sala)
    chat_room: String,
    unread: [bool; MAX_STREAMS],
    picker_query: String,
    mute_all: bool,
    prefs: Prefs,
    updater: Arc<telespec_system::updater::Updater>,
    /// tamanho das listas da última sincronização: só para o log de depuração
    synced_once: bool,
}

thread_local! {
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
    /// chegou imagem nova de alguma lista (relê as listas no próximo tique)
    static LIST_IMG: Cell<bool> = const { Cell::new(false) };
    /// chegou imagem nova de emote/insígnia
    static CHAT_IMG: Cell<bool> = const { Cell::new(false) };
    /// as listas precisam ser refeitas mesmo sem o app marcar (ex.: preferência da barra lateral)
    static FORCE_LISTS: Cell<bool> = const { Cell::new(false) };
}

fn with_ui<R>(f: impl FnOnce(&mut Ui) -> R) -> Option<R> {
    UI.with(|u| u.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f)))
}

fn win() -> Option<ui::AppWindow> {
    with_ui(|u| u.win.upgrade()).flatten()
}

// ==================================================================== conversões
/// Chaves usadas para os campos DERIVADOS dos itens.
struct Keys {
    open: HashSet<String>,
    fav: HashSet<String>,
    acct: HashSet<String>,
    pending: HashSet<String>,
    later: HashSet<String>,
}

impl Keys {
    fn of(a: &App) -> Keys {
        let low = |v: Vec<String>| v.into_iter().map(|k| k.to_lowercase()).collect::<HashSet<_>>();
        Keys {
            open: a.order.iter().map(|&i| a.slots[i].key().to_lowercase()).collect(),
            fav: low(a.favorite_keys()),
            acct: low(a.account_follow_keys()),
            pending: low(a.yt_pending.iter().cloned().collect()),
            later: a.yt_wl.clone(),
        }
    }
}

fn img(url: &str) -> slint::Image {
    if url.is_empty() {
        return slint::Image::default();
    }
    images::get(url, |_| LIST_IMG.with(|c| c.set(true)))
}

fn s(v: &str) -> SharedString {
    v.into()
}

fn ui_item(it: &Item, k: &Keys) -> ui::Item {
    let key = it.key().to_lowercase();
    let acct = it.platform() != "kick" && k.acct.contains(&key);
    let e = |n: &str| it.extra_str(n);
    ui::Item {
        platform: s(it.platform()),
        kind: s(&it.kind),
        login: s(&it.login),
        name: s(&it.name),
        user_id: s(&it.user_id),
        title: s(&it.title),
        game: s(&it.game),
        game_id: s(&it.game_id),
        viewers: if it.extra.get("viewers").is_some_and(|v| v.is_null())
            || it.extra.get("viewersUnknown").and_then(|v| v.as_bool()).unwrap_or(false)
        {
            -1
        } else {
            it.viewers as i32
        },
        thumb: img(&it.thumb),
        avatar: img(&it.avatar),
        live: it.live,
        id: s(&it.id),
        art: img(&it.art),
        video_id: s(&it.video_id),
        vod: it.vod,
        short: it.short,
        upcoming: it.upcoming,
        duration: s(&it.duration),
        meta: s(&it.meta),
        language: s(&it.language),
        status: s(&e("status")),
        likes: s(&e("likes")),
        rating: s(&e("rating")),
        rating_busy: it.extra.get("ratingBusy").and_then(|v| v.as_bool()).unwrap_or(false),
        banner: img(&e("banner")),
        handle: s(&e("handle")),
        stats: s(&e("stats")),
        description: s(&e("description")),
        is_open: k.open.contains(&it.slot_key().to_lowercase()),
        favorite: k.fav.contains(&key) || acct,
        account_follow: acct,
        yt_pending: k.pending.contains(&key),
        later: !it.video_id.is_empty() && k.later.contains(&it.video_id),
    }
}

fn items(v: &[Item], k: &Keys) -> Vec<ui::Item> {
    v.iter().map(|i| ui_item(i, k)).collect()
}

/// Posição de cada vaga na tela (no modo destaque com 3+ lives, a selecionada vem primeiro).
fn positions(a: &App) -> Vec<usize> {
    let mut o = a.order.clone();
    if a.multi_layout() == "focus" && o.len() >= 3
        && let Some(i) = o.iter().position(|&x| x == a.focus)
        && i > 0
    {
        let f = o.remove(i);
        o.insert(0, f);
    }
    o
}

// ==================================================================== sincronização
/// Copia para a interface o que o app marcou como mudado (chamado depois de cada `with_app`).
pub fn sync() {
    let Some(w) = win() else { return };
    let force = FORCE_LISTS.with(|c| c.replace(false));
    let (toasts, stop) = peek(|a| {
        let d = std::mem::take(&mut a.dirty);
        let lists = force
            || d.comments
            || d.followed || d.browse || d.streams || d.focus || d.picker || d.platform || d.favorites
            || d.yt || d.yt_feed || d.yt_channel || d.state || d.login || d.kick;
        with_ui(|u| {
            u.apply_players(a);
            sync_scalars(&w, a, u);
            if lists || !u.synced_once {
                u.sync_lists(&w, a);
                u.synced_once = true;
            }
            u.sync_slots(&w, a);
            u.sync_chat_room(&w, a);
            u.sync_comments(&w, a);
        });
        (d.toasts, d.stop_requested)
    })
    .unwrap_or_default();
    if stop {
        w.invoke_stop_requested();
    }
    for t in toasts {
        w.invoke_show_toast(t.into());
    }
}

macro_rules! set {
    ($g:expr, $get:ident, $set:ident, $v:expr) => {{
        let v = $v;
        if $g.$get() != v {
            $g.$set(v);
        }
    }};
}

fn sync_scalars(w: &ui::AppWindow, a: &App, u: &Ui) {
    let b = w.global::<ui::Backend>();
    set!(b, get_ready, set_ready, a.ready);
    set!(b, get_platform, set_platform, s(&a.platform));
    set!(b, get_error, set_error, s(&a.error));
    set!(b, get_loading, set_loading, a.loading);

    // Twitch
    let tu = a.api.as_ref().and_then(|x| x.user());
    let tf = |k: &str| tu.as_ref().and_then(|v| v[k].as_str()).unwrap_or("").to_string();
    set!(b, get_logged_in, set_logged_in, a.logged_in());
    set!(b, get_user_name, set_user_name, s(&tf("display_name")));
    b.set_user_avatar(img(&tf("profile_image_url")));
    set!(b, get_login_code, set_login_code, s(&a.login_code));
    set!(b, get_login_url, set_login_url, s(&a.login_url));
    set!(b, get_login_busy, set_login_busy, a.login_busy);
    set!(b, get_web_token_user, set_web_token_user, s(&a.web_user));
    set!(b, get_web_token_status, set_web_token_status, s(&a.web_status));
    set!(b, get_web_token_busy, set_web_token_busy, a.web_busy);

    // Kick
    let ku = a.kick_auth.user();
    set!(b, get_kick_has_app, set_kick_has_app, a.kick_auth.has_app());
    set!(b, get_kick_client_id, set_kick_client_id, s(&a.kick_auth.client_id()));
    set!(b, get_kick_logged_in, set_kick_logged_in, a.kick_auth.logged_in());
    set!(b, get_kick_user_name, set_kick_user_name, s(&ku.name));
    b.set_kick_user_avatar(img(&ku.avatar));
    set!(b, get_kick_login_busy, set_kick_login_busy, a.kick_busy);
    set!(b, get_kick_login_status, set_kick_login_status, s(&a.kick_status));
    set!(b, get_kick_redirect_uri, set_kick_redirect_uri, s(telespec_kick::auth::REDIRECT_URI));
    set!(b, get_kick_web_active, set_kick_web_active, !a.kick_web.is_empty());
    set!(b, get_kick_web_status, set_kick_web_status, s(&a.kick_web_status));

    // YouTube
    let yu = if a.yt_auth.logged_in() { a.yt_auth.user() } else { a.yt_web.user() };
    set!(b, get_yt_has_app, set_yt_has_app, a.yt_auth.has_app());
    set!(b, get_yt_client_id, set_yt_client_id, s(&a.yt_auth.client_id()));
    set!(b, get_yt_logged_in, set_yt_logged_in, a.yt_auth.logged_in());
    set!(b, get_yt_web_active, set_yt_web_active, a.yt_web.active());
    set!(b, get_yt_account, set_yt_account, a.yt_account());
    set!(b, get_yt_user_name, set_yt_user_name, s(&yu.name));
    b.set_yt_user_avatar(img(&yu.avatar));
    set!(b, get_yt_login_busy, set_yt_login_busy, a.yt_busy);
    set!(b, get_yt_login_status, set_yt_login_status, s(&a.yt_status));
    set!(b, get_yt_web_status, set_yt_web_status, s(&a.yt_web_status));
    set!(b, get_yt_channels_busy, set_yt_channels_busy, a.yt_channels_busy);
    set!(b, get_yt_subscription_count, set_yt_subscription_count, a.yt_subs.len() as i32);
    set!(b, get_yt_feed_has_more, set_yt_feed_has_more, !a.ytf_cont.is_empty());
    set!(b, get_yt_feed_loading_more, set_yt_feed_loading_more, a.ytf_more_busy);
    set!(b, get_yt_channel_tab, set_yt_channel_tab, s(&a.ytc_tab));
    set!(b, get_yt_channel_has_more, set_yt_channel_has_more, !a.ytc_cont.is_empty());
    set!(b, get_yt_channel_loading_more, set_yt_channel_loading_more, a.ytc_more_busy);

    // navegação
    set!(b, get_browse_title, set_browse_title, s(&a.browse_title));
    set!(b, get_browse_kind, set_browse_kind, s(&a.browse_kind));
    set!(b, get_browse_game_id, set_browse_game_id, s(&a.browse_game.0));
    set!(b, get_browse_game_name, set_browse_game_name, s(&a.browse_game.1));
    set!(b, get_browse_language, set_browse_language, s(&a.language));
    set!(b, get_favorite_count, set_favorite_count, a.favorite_keys().len() as i32);
    set!(b, get_yt_favorite_count, set_yt_favorite_count, a.cfg.favorites("youtube").len() as i32);

    // player
    set!(b, get_max_streams, set_max_streams, MAX_STREAMS as i32);
    set!(b, get_stream_count, set_stream_count, a.order.len() as i32);
    set!(b, get_focus_index, set_focus_index, a.focus as i32);
    set!(b, get_chat_index, set_chat_index, a.chat_idx as i32);
    set!(b, get_multi_layout, set_multi_layout, s(&a.multi_layout()));
    set!(b, get_mute_all, set_mute_all, u.mute_all);
    set!(b, get_picker_busy, set_picker_busy, a.picker_busy);
}

impl Ui {
    fn sync_lists(&mut self, w: &ui::AppWindow, a: &App) {
        let k = Keys::of(a);
        let b = w.global::<ui::Backend>();
        update_model(&self.m.followed_live, items(&a.followed_live, &k));
        update_model(&self.m.followed_offline, items(&a.followed_offline, &k));

        // barra lateral: "Todos" = ao vivo (mais assistidos primeiro) e depois os fora do ar por nome
        let side: Vec<&Item> = if self.prefs.str("sidebar_mode", "") == "all" {
            let mut live: Vec<&Item> = a.followed_live.iter().collect();
            live.sort_by(|x, y| y.viewers.cmp(&x.viewers));
            let mut off: Vec<&Item> = a.followed_offline.iter().collect();
            let name = |i: &Item| if i.name.is_empty() { i.login.to_lowercase() } else { i.name.to_lowercase() };
            off.sort_by_key(|i| name(i));
            live.into_iter().chain(off).collect()
        } else {
            a.followed_live.iter().chain(&a.followed_offline).filter(|i| i.platform() == a.platform).collect()
        };
        update_model(&self.m.sidebar, side.into_iter().map(|i| ui_item(i, &k)).collect());

        update_model(&self.m.browse, items(&a.browse, &k));
        let of_kind = |kind: &str| -> Vec<ui::Item> {
            if a.browse_kind != "search" {
                return vec![];
            }
            a.browse.iter().filter(|i| i.kind == kind).map(|i| ui_item(i, &k)).collect()
        };
        update_model(&self.m.search_categories, of_kind("category"));
        update_model(&self.m.search_channels, of_kind("channel"));
        update_model(&self.m.search_videos, of_kind("video"));
        update_model(&self.m.yt_feed_shorts, items(&a.ytf_shorts, &k));
        update_model(&self.m.yt_channel_live, items(&a.ytc_live, &k));
        b.set_yt_channel(ui_item(&a.ytc, &k));
        let tabs: Vec<SharedString> = a.ytc_tabs.iter().map(|t| s(t)).collect();
        b.set_yt_channel_tabs(ModelRc::from(Rc::new(VecModel::from(tabs))));

        // seletor: busca ou seguidos ao vivo, sem as lives já abertas
        update_model(&self.m.picker_results, items(&a.picker, &k));
        let src = if self.picker_query.trim().is_empty() { &a.followed_live } else { &a.picker };
        update_model(
            &self.m.picker_items,
            src.iter().filter(|i| !k.open.contains(&i.key().to_lowercase())).map(|i| ui_item(i, &k)).collect(),
        );

        // contas Google
        let choice = |c: &telespec_youtube::auth::Channel| ui::YtChannelChoice {
            name: s(&c.name),
            handle: s(&c.handle),
            avatar: img(&c.avatar),
            selected: c.selected,
            has_channel: c.has_channel,
            authuser: c.authuser as i32,
            page_id: s(&c.page_id),
        };
        update_model(&self.m.yt_channels, a.yt_accounts.iter().flat_map(|x| x.channels.iter().map(choice)).collect());
        let accs: Vec<ui::YtAccount> = a
            .yt_accounts
            .iter()
            .map(|x| ui::YtAccount {
                name: s(&x.name),
                email: s(&x.email),
                channels: ModelRc::from(Rc::new(VecModel::from(x.channels.iter().map(choice).collect::<Vec<_>>()))),
            })
            .collect();
        if accs.len() != self.m.yt_accounts.row_count()
            || accs.iter().zip(self.m.yt_accounts.iter()).any(|(x, y)| x.name != y.name || x.email != y.email || x.channels.row_count() != y.channels.row_count())
            || a.yt_accounts.iter().flat_map(|x| &x.channels).any(|c| c.selected)
        {
            self.m.yt_accounts.set_vec(accs);
        }

        update_model(&self.m.order, a.order.iter().map(|&i| i as i32).collect());
        let cur = if a.order.contains(&a.focus) { ui_item(&a.slots[a.focus].info, &k) } else { ui::Item::default() };
        b.set_current(cur);
    }

    fn slot_data(&mut self, a: &App, i: usize, pos: i32, k: &Keys) -> ui::SlotData {
        let sl = &a.slots[i];
        let labels: Vec<String> = sl.variants.iter().map(|v| app::quality_label(&v.name)).collect();
        if self.qualities[i].0 != labels {
            let m: Vec<SharedString> = labels.iter().map(|l| s(l)).collect();
            self.qualities[i] = (labels, ModelRc::from(Rc::new(VecModel::from(m))));
        }
        let client = a.chat_client(sl.platform());
        let p = self.players[i].as_ref();
        ui::SlotData {
            index: i as i32,
            used: sl.used,
            active: sl.active(),
            pos,
            info: ui_item(&sl.info, k),
            qualities: self.qualities[i].1.clone(),
            quality: sl.quality as i32,
            url: s(&sl.url),
            ad_active: sl.ad,
            ad_mode: s(&sl.ad_mode),
            ad_seconds_left: if sl.ad && sl.ad_ends > 0.0 { (sl.ad_ends - now()).max(0.0).ceil() as i32 } else { 0 },
            chat_connected: sl.active() && client.connected(),
            chat_can_send: sl.active() && client.can_send(),
            paused: p.is_some_and(|p| p.paused),
            muted: p.is_some_and(|p| p.muted),
            volume: p.map(|p| p.volume as i32).unwrap_or_else(|| a.cfg.int("volume", 80) as i32),
            buffering: p.is_some_and(|p| p.buffering),
            idle: p.is_none_or(|p| p.idle),
            position: p.map(|p| p.position as f32).unwrap_or(0.0),
            duration: p.map(|p| p.duration as f32).unwrap_or(0.0),
            video_frame: self.frames[i].clone(),
            hwdec: s(p.map(|p| p.hwdec.as_str()).unwrap_or("")),
        }
    }

    fn sync_slots(&mut self, _w: &ui::AppWindow, a: &App) {
        let pos = positions(a);
        let k = Keys::of(a);
        let rows: Vec<ui::SlotData> = (0..MAX_STREAMS)
            .map(|i| {
                let p = pos.iter().position(|&x| x == i).map(|p| p as i32).unwrap_or(-1);
                self.slot_data(a, i, p, &k)
            })
            .collect();
        update_model(&self.m.slots, rows);
        // só a live selecionada tem som
        for i in 0..MAX_STREAMS {
            if let Some(p) = &self.players[i] {
                let want = self.mute_all || i != a.focus;
                if p.muted != want {
                    p.set_muted(want);
                }
            }
        }
    }

    /// Entrega aos players as URLs que o app pediu (abrir/parar).
    fn apply_players(&mut self, a: &mut App) {
        for i in 0..MAX_STREAMS {
            let sl = &mut a.slots[i];
            if sl.stop {
                sl.stop = false;
                self.retries[i] = 0;
                if let Some(p) = &mut self.players[i] {
                    p.stop();
                }
                self.frames[i] = slint::Image::default();
                self.to_free.push(i);
            }
            if let Some(url) = sl.play_url.take() {
                if self.players[i].is_none() {
                    match Player::new(i, a.cfg.int("volume", 80)) {
                        Ok(p) => self.players[i] = Some(p),
                        Err(e) => {
                            log::warn!("vaga {i}: não deu para criar o player: {e}");
                            continue;
                        }
                    }
                }
                if let Some(p) = &mut self.players[i] {
                    p.load(&url);
                }
                if let Some(w) = self.win.upgrade() {
                    w.window().request_redraw();
                }
            }
        }
    }

    fn room_of(a: &App, i: usize) -> String {
        let sl = &a.slots[i];
        if sl.active() { room_key(sl.platform(), &sl.chat_login()) } else { String::new() }
    }

    /// Comentários do vídeo da vaga do chat (linhas, total, ordenações, estado).
    fn sync_comments(&mut self, w: &ui::AppWindow, a: &App) {
        let st = &a.comments;
        let row = |kind: i32, c: &yc::Comment, label: String| ui::CommentRow {
            kind,
            id: s(&c.id),
            author: s(&c.author),
            avatar: if kind <= 1 { img(&c.avatar) } else { Default::default() },
            text: s(&c.text),
            time: s(&c.time),
            likes: s(&c.likes),
            creator: c.creator,
            mine: c.mine,
            label: s(&label),
        };
        let mut rows = Vec::new();
        for e in &st.entries {
            rows.push(row(0, &e.c, String::new()));
            if e.expanded {
                rows.extend(e.replies.iter().map(|r| row(1, r, String::new())));
                if e.busy {
                    rows.push(row(4, &e.c, "Carregando respostas…".into()));
                } else if !e.reply_next.is_empty() {
                    rows.push(row(3, &e.c, "Mais respostas".into()));
                }
            }
            if !e.c.replies_token.is_empty() && !e.c.replies.is_empty() {
                if e.expanded {
                    rows.push(row(2, &e.c, "Ocultar respostas".into()));
                } else {
                    let n: i64 = e.c.replies.chars().filter(|c| c.is_ascii_digit()).collect::<String>().parse().unwrap_or(2);
                    rows.push(row(2, &e.c, format!("Ver {} {}", e.c.replies, if n == 1 { "resposta" } else { "respostas" })));
                }
            }
        }
        if st.more_busy {
            rows.push(row(4, &Default::default(), "Carregando mais comentários…".into()));
        }
        update_model(&self.m.comments, rows);
        update_model(&self.m.comment_sorts, st.sorts.iter().map(|(n, _)| s(n)).collect());
        let b = w.global::<ui::Backend>();
        set!(b, get_comments_total, set_comments_total, s(&st.total));
        set!(b, get_comments_busy, set_comments_busy, st.busy);
        set!(b, get_comments_sending, set_comments_sending, st.sending);
        set!(b, get_comments_disabled, set_comments_disabled, st.disabled);
        set!(b, get_comments_error, set_comments_error, s(&st.error));
        set!(b, get_comments_has_more, set_comments_has_more, !st.next.is_empty());
        set!(b, get_comment_sort, set_comment_sort, st.sort as i32);
    }

    fn sync_chat_room(&mut self, w: &ui::AppWindow, a: &App) {
        let room = if a.order.contains(&a.chat_idx) { Self::room_of(a, a.chat_idx) } else { String::new() };
        if room != self.chat_room {
            self.chat_room = room.clone();
            let rows: Vec<ui::ChatLine> =
                self.rooms.get(&room).map(|r| r.msgs.iter().map(|m| m.ui.clone()).collect()).unwrap_or_default();
            self.m.chat_lines.set_vec(rows);
        }
        if a.chat_idx < MAX_STREAMS {
            self.unread[a.chat_idx] = false;
        }
        for i in 0..MAX_STREAMS {
            if !a.order.contains(&i) {
                self.unread[i] = false;
            }
        }
        update_model(&self.m.chat_unread, self.unread.to_vec());
        let b = w.global::<ui::Backend>();
        set!(b, get_chat_visible, set_chat_visible, a.cfg.0.get("chat_visible").and_then(|v| v.as_bool()).unwrap_or(true));
        set!(b, get_stats_visible, set_stats_visible, a.cfg.bool("stats_visible"));
    }
}

/// Atualiza só as vagas (estado do mpv mudou), sem refazer as listas.
fn sync_slots_only() {
    let Some(w) = win() else { return };
    peek(|a| {
        with_ui(|u| u.sync_slots(&w, a));
    });
}

// ==================================================================== eventos do chat
fn chat_event(platform: &'static str, ev: ChatEvent) {
    match ev {
        ChatEvent::Line { room, line } => {
            let key = room_key(platform, &room);
            let shown = with_ui(|u| {
                let r = u.rooms.entry(key.clone()).or_default();
                if r.msgs.len() >= MAX_MESSAGES {
                    let n = r.msgs.len() - MAX_MESSAGES + 50;
                    r.msgs.drain(..n);
                    if u.chat_room == key {
                        for _ in 0..n.min(u.m.chat_lines.row_count()) {
                            u.m.chat_lines.remove(0);
                        }
                    }
                }
                let m = Msg::new(line);
                let row = m.ui.clone();
                r.msgs.push_back(m);
                if u.chat_room == key {
                    u.m.chat_lines.push(row);
                    true
                } else {
                    false
                }
            })
            .unwrap_or(false);
            if !shown {
                // aviso de "mensagem nova" na aba da vaga que tem esta sala
                let idx: Vec<usize> = peek(|a| a.order.iter().copied().filter(|&i| Ui::room_of(a, i) == key).collect()).unwrap_or_default();
                if !idx.is_empty() {
                    with_ui(|u| {
                        for i in idx {
                            u.unread[i] = true;
                        }
                        update_model(&u.m.chat_unread, u.unread.to_vec());
                    });
                }
            }
        }
        ChatEvent::Deleted { room, msg_id, login } => {
            let key = room_key(platform, &room);
            with_ui(|u| {
                let shown = u.chat_room == key;
                let Some(r) = u.rooms.get_mut(&key) else { return };
                for (row, m) in r.msgs.iter_mut().enumerate() {
                    if m.line.system {
                        continue;
                    }
                    let hit = (!msg_id.is_empty() && m.line.id == msg_id) || (!login.is_empty() && m.line.login == login);
                    if hit && !(m.line.parts.is_empty() && m.line.text == DELETED) {
                        m.line.parts.clear();
                        m.line.text = DELETED.into();
                        let (l, _) = convert_line(&m.line);
                        m.ui = l;
                        m.missing = false;
                        if shown && row < u.m.chat_lines.row_count() {
                            u.m.chat_lines.set_row_data(row, m.ui.clone());
                        }
                    }
                }
            });
        }
        ChatEvent::Clear { room } => {
            let key = room_key(platform, &room);
            with_ui(|u| {
                if let Some(r) = u.rooms.get_mut(&key) {
                    r.msgs.clear();
                }
                if u.chat_room == key {
                    u.m.chat_lines.set_vec(vec![]);
                }
            });
        }
        ChatEvent::ConnectedChanged => sync_slots_only(),
        ChatEvent::AuthFailed => {
            with_app(|a| a.chat_auth_failed());
        }
        ChatEvent::Raid { room, target, name, video_id } => {
            with_app(|a| a.follow_raid(platform, &room, &target, &name, &video_id));
        }
        ChatEvent::SendFailed { error, .. } => {
            if let Some(w) = win() {
                w.invoke_show_toast(format!("Não deu para enviar a mensagem: {error}").into());
            }
        }
    }
}

/// Emotes/insígnias que chegaram depois: reconverte só as mensagens que estavam sem imagem.
fn refresh_chat_images() {
    with_ui(|u| {
        let shown = u.chat_room.clone();
        for (key, r) in u.rooms.iter_mut() {
            for (row, m) in r.msgs.iter_mut().enumerate() {
                if !m.missing {
                    continue;
                }
                let (l, missing) = convert_line(&m.line);
                m.ui = l;
                m.missing = missing;
                if *key == shown && row < u.m.chat_lines.row_count() {
                    u.m.chat_lines.set_row_data(row, m.ui.clone());
                }
            }
        }
    });
}

/// Para onde cada chat manda os eventos (de qualquer thread → thread da interface).
pub fn chat_sink(platform: &'static str) -> telespec_core::chat::ChatSink {
    Arc::new(move |ev| {
        let _ = slint::invoke_from_event_loop(move || chat_event(platform, ev));
    })
}

// ==================================================================== mpv
struct Notifier;

impl crate::mpv::Notify for Notifier {
    fn wakeup(&self, id: usize) {
        let _ = slint::invoke_from_event_loop(move || on_mpv(id));
    }
    fn frame(&self, _id: usize) {
        let _ = slint::invoke_from_event_loop(|| {
            if let Some(w) = win() {
                w.window().request_redraw();
            }
        });
    }
}

static NOTIFIER: Notifier = Notifier;

enum MpvAction {
    Retry,
    AudioMissing,
    LowerForCpu(i64),
}

fn on_mpv(id: usize) {
    let Some((changes, actions)) = with_ui(|u| {
        let Some(p) = u.players.get_mut(id).and_then(|p| p.as_mut()) else { return (false, vec![]) };
        let c = p.handle_events();
        let mut act = vec![];
        if c.playing_changed {
            telespec_system::awake::update(id, p.playing());
        }
        // tocou de verdade por alguns segundos: zera as tentativas
        if u.retries[id] > 0 && p.position > 3.0 && !p.buffering {
            u.retries[id] = 0;
        }
        if let Some(e) = &c.error {
            log::warn!("vaga {id}: {e}");
            if u.retries[id] < 3 {
                u.retries[id] += 1;
                act.push(MpvAction::Retry);
            }
        }
        if c.audio_missing {
            act.push(MpvAction::AudioMissing);
        }
        if let Some(h) = c.software_decode {
            act.push(MpvAction::LowerForCpu(h));
        }
        if c.size
            && let Some(w) = u.win.upgrade()
        {
            w.window().request_redraw();
        }
        (c.state || c.size, act)
    }) else {
        return;
    };
    if changes {
        sync_slots_only();
    }
    for a in actions {
        match a {
            MpvAction::Retry => {
                // 1,5 s antes de tentar de novo (como o retryTimer do StreamTile)
                slint::Timer::single_shot(std::time::Duration::from_millis(1500), move || {
                    with_app(|a| a.retry(id));
                });
            }
            MpvAction::AudioMissing => {
                with_app(|a| a.audio_missing(id));
            }
            MpvAction::LowerForCpu(h) => {
                with_app(|a| a.lower_for_cpu(id, h));
            }
        }
    }
}

fn render(state: slint::RenderingState, api: &slint::GraphicsAPI<'_>) {
    match state {
        slint::RenderingState::RenderingSetup => {
            let Some(w) = win() else { return };
            with_ui(|u| {
                u.video.setup(api, w.window());
                if u.video.is_software() {
                    let _ = slint::invoke_from_event_loop(|| {
                        if let Some(w) = win() {
                            w.invoke_show_toast(
                                "Sem aceleração de vídeo (OpenGL por software): o TeleSpec pode ficar lento. Instale/atualize o driver da placa de vídeo.".into(),
                            );
                        }
                    });
                }
            });
        }
        slint::RenderingState::BeforeRendering => {
            let Some(w) = win() else { return };
            let (n, chat) = peek(|a| (a.order.len(), a.cfg.0.get("chat_visible").and_then(|v| v.as_bool()).unwrap_or(true))).unwrap_or((0, true));
            let new = with_ui(|u| {
                for i in std::mem::take(&mut u.to_free) {
                    u.video.drop_texture(i);
                }
                // tamanho aproximado de cada vaga na tela (o mpv desenha já nesse tamanho)
                let size = w.window().size();
                let sf = w.window().scale_factor();
                let gw = size.width as f32 - if chat { 340.0 * sf } else { 0.0 };
                let gh = size.height as f32;
                let cols = if n <= 1 { 1 } else { 2 };
                let rows = n.max(1).div_ceil(cols);
                u.video.max_size = (((gw / cols as f32) as i32).max(64), ((gh / rows as f32) as i32).max(64));
                let mut ps: Vec<Option<&mut Player>> = u.players.iter_mut().map(|p| p.as_mut()).collect();
                u.video.render(api, &mut ps)
            })
            .unwrap_or_default();
            if !new.is_empty() {
                with_ui(|u| {
                    for (i, im) in new {
                        u.frames[i] = im;
                    }
                });
                let _ = slint::invoke_from_event_loop(sync_slots_only);
            }
        }
        slint::RenderingState::AfterRendering => {
            with_ui(|u| {
                let mut ps: Vec<Option<&mut Player>> = u.players.iter_mut().map(|p| p.as_mut()).collect();
                u.video.after_render(&mut ps);
            });
        }
        slint::RenderingState::RenderingTeardown => {
            with_ui(|u| {
                let mut ps: Vec<Option<&mut Player>> = u.players.iter_mut().map(|p| p.as_mut()).collect();
                u.video.teardown(&mut ps);
            });
        }
        _ => {}
    }
}

fn player_do(i: i32, f: impl FnOnce(&mut Player)) {
    with_ui(|u| {
        if let Some(Some(p)) = u.players.get_mut(i as usize) {
            f(p);
        }
    });
}

// ==================================================================== preferências e atualizador
fn sync_prefs(w: &ui::AppWindow) {
    with_ui(|u| {
        let g = w.global::<ui::UiPrefs>();
        let p = &u.prefs;
        g.set_sidebar_mode(s(&p.str("sidebar_mode", "")));
        g.set_sidebar_visible(p.bool("sidebar_visible", true));
        g.set_show_all_tab(p.bool("show_all_tab", true));
        g.set_avatar_source(s(&p.avatar_source()));
        let photo = p.photo_path();
        g.set_has_avatar_photo(photo.is_some());
        g.set_avatar_photo(photo.and_then(|f| slint::Image::load_from_path(&f).ok()).unwrap_or_default());
        g.set_kick_embedded(telespec_kick::auth::kick_embedded());
    });
}

fn prefs_put(k: &str, v: Value) {
    with_ui(|u| u.prefs.put(k, v));
    if let Some(w) = win() {
        sync_prefs(&w);
    }
    FORCE_LISTS.with(|c| c.set(true));
    sync();
}

fn sync_updater() {
    let Some(w) = win() else { return };
    let Some(up) = with_ui(|u| u.updater.clone()) else { return };
    let g = w.global::<ui::Updater>();
    g.set_current_version(s(up.current_version()));
    g.set_state(s(&up.state()));
    g.set_latest_version(s(&up.latest_version()));
    g.set_progress(up.progress() as f32);
    g.set_message(s(&up.message()));
    g.set_can_install(up.can_install());
    g.set_manual_hint(s(&up.manual_hint()));
}

// ==================================================================== montagem
fn to_item(i: &ui::Item) -> Item {
    let mut it = Item {
        platform: i.platform.to_string(),
        kind: i.kind.to_string(),
        login: i.login.to_string(),
        name: i.name.to_string(),
        user_id: i.user_id.to_string(),
        title: i.title.to_string(),
        game: i.game.to_string(),
        game_id: i.game_id.to_string(),
        viewers: i.viewers.max(0) as i64,
        live: i.live,
        id: i.id.to_string(),
        video_id: i.video_id.to_string(),
        vod: i.vod,
        short: i.short,
        upcoming: i.upcoming,
        duration: i.duration.to_string(),
        meta: i.meta.to_string(),
        language: i.language.to_string(),
        ..Default::default()
    };
    // a interface só tem as imagens: as URLs ficam no app; busca o item original pelas chaves
    let found = peek(|a| {
        let same = |x: &&Item| {
            x.platform() == it.platform() && x.login == it.login && x.video_id == it.video_id && x.id == it.id && x.kind == it.kind
        };
        a.followed_live
            .iter()
            .chain(&a.followed_offline)
            .chain(&a.browse)
            .chain(&a.ytf_shorts)
            .chain(&a.ytc_live)
            .chain(&a.picker)
            .chain(std::iter::once(&a.ytc))
            .chain(a.slots.iter().map(|s| &s.info))
            .find(same)
            .cloned()
    })
    .flatten();
    if let Some(f) = found {
        it = f;
    }
    it
}

/// Cria a ponte: instala o estado, liga os callbacks e o desenho do vídeo.
pub fn install(w: &ui::AppWindow) -> Result<(), slint::PlatformError> {
    crate::mpv::set_notify(&NOTIFIER);
    let updater = Arc::new(telespec_system::updater::Updater::new());
    let m = Models::default();
    {
        let b = w.global::<ui::Backend>();
        b.set_followed_live(m.followed_live.clone().into());
        b.set_followed_offline(m.followed_offline.clone().into());
        b.set_sidebar_channels(m.sidebar.clone().into());
        b.set_browse(m.browse.clone().into());
        b.set_search_categories(m.search_categories.clone().into());
        b.set_search_channels(m.search_channels.clone().into());
        b.set_search_videos(m.search_videos.clone().into());
        b.set_yt_feed_shorts(m.yt_feed_shorts.clone().into());
        b.set_yt_channel_live(m.yt_channel_live.clone().into());
        b.set_picker_results(m.picker_results.clone().into());
        b.set_picker_items(m.picker_items.clone().into());
        b.set_slots(m.slots.clone().into());
        b.set_order(m.order.clone().into());
        b.set_chat_lines(m.chat_lines.clone().into());
        b.set_comments(m.comments.clone().into());
        b.set_comment_sorts(m.comment_sorts.clone().into());
        b.set_chat_unread(m.chat_unread.clone().into());
        b.set_stats(m.stats.clone().into());
        b.set_yt_channels(m.yt_channels.clone().into());
        b.set_yt_accounts(m.yt_accounts.clone().into());
    }
    UI.with(|u| {
        *u.borrow_mut() = Some(Ui {
            win: w.as_weak(),
            m,
            players: (0..MAX_STREAMS).map(|_| None).collect(),
            video: Video::new(MAX_STREAMS),
            frames: vec![slint::Image::default(); MAX_STREAMS],
            to_free: vec![],
            qualities: (0..MAX_STREAMS).map(|_| (vec![], ModelRc::default())).collect(),
            retries: [0; MAX_STREAMS],
            rooms: HashMap::new(),
            chat_room: String::new(),
            unread: [false; MAX_STREAMS],
            picker_query: String::new(),
            mute_all: false,
            prefs: Prefs::load(),
            updater: updater.clone(),
            synced_once: false,
        })
    });
    sync_prefs(w);
    sync_updater();
    wire_backend(w);
    wire_prefs(w);
    wire_updater(w);
    w.window().set_rendering_notifier(render).map_err(|e| slint::PlatformError::Other(e.to_string()))?;
    telespec_system::updater::start_background(updater, || {
        let _ = slint::invoke_from_event_loop(sync_updater);
    });
    Ok(())
}

/// Tiques periódicos: imagens que chegaram, contagem do anúncio e seguidos a cada 2 min.
pub fn start_timers() -> Vec<slint::Timer> {
    let t = slint::Timer::default();
    t.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(150), || {
        if LIST_IMG.with(|c| c.replace(false)) {
            FORCE_LISTS.with(|c| c.set(true));
            sync();
        }
        if CHAT_IMG.with(|c| c.replace(false)) {
            refresh_chat_images();
        }
    });
    let ad = slint::Timer::default();
    ad.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(500), || {
        if peek(|a| a.slots.iter().any(|s| s.ad)).unwrap_or(false) {
            sync_slots_only();
        }
    });
    let stats = slint::Timer::default();
    stats.start(slint::TimerMode::Repeated, std::time::Duration::from_secs(1), refresh_stats);
    let follow = slint::Timer::default();
    follow.start(slint::TimerMode::Repeated, std::time::Duration::from_secs(120), || {
        if peek(|a| a.ready).unwrap_or(false) {
            with_app(|a| a.refresh_followed());
        }
    });
    vec![t, ad, stats, follow]
}

/// Estatísticas para nerds: lê o mpv de cada vaga aberta (só com o painel ligado).
fn refresh_stats() {
    let Some(rows) = peek(|a| {
        if !a.cfg.bool("stats_visible") {
            return None;
        }
        Some(
            (0..MAX_STREAMS)
                .map(|i| {
                    let sl = &a.slots[i];
                    if !sl.active() {
                        return (String::new(), String::new());
                    }
                    let plat = match sl.platform() {
                        "kick" => "Kick",
                        "youtube" => "YouTube",
                        _ => "Twitch",
                    };
                    let v = sl.variants.get(sl.quality);
                    let q = v.map(|v| app::quality_label(&v.name)).unwrap_or_default();
                    let mut variant = String::new();
                    if let Some(v) = v {
                        let mut p = Vec::new();
                        if v.bandwidth > 0 {
                            p.push(crate::player::fmt_bits(v.bandwidth as f64));
                        }
                        if !v.codecs.is_empty() {
                            p.push(v.codecs.clone());
                        }
                        variant = p.join(" · ");
                    }
                    let mut head = plat.to_string();
                    if !q.is_empty() {
                        head += &format!(" · {q}");
                    }
                    if sl.ad {
                        head += " · anúncio bloqueado";
                    }
                    (head, variant)
                })
                .collect::<Vec<_>>(),
        )
    })
    .flatten() else {
        return;
    };
    with_ui(|u| {
        let texts: Vec<ui::NerdStats> = rows
            .into_iter()
            .enumerate()
            .map(|(i, (head, variant))| {
                if head.is_empty() {
                    return ui::NerdStats::default();
                }
                let mut lines: Vec<(&str, String)> = vec![("Plataforma", head)];
                if !variant.is_empty() {
                    lines.push(("Qualidade (lista)", variant));
                }
                match &u.players[i] {
                    Some(p) if !p.idle => lines.extend(p.stats()),
                    _ => lines.push(("Player", "carregando…".into())),
                }
                let join = |f: &dyn Fn(&(&str, String)) -> String| lines.iter().map(f).collect::<Vec<_>>().join("\n");
                ui::NerdStats { labels: s(&join(&|l| l.0.to_string())), values: s(&join(&|l| l.1.clone())) }
            })
            .collect();
        update_model(&u.m.stats, texts);
    });
}

/// Fecha tudo (janela fechada).
pub fn shutdown() {
    with_ui(|u| {
        for p in u.players.iter_mut().flatten() {
            p.stop();
        }
    });
    telespec_system::awake::release_all();
    with_app(|a| a.shutdown());
    telespec_youtube::api::pot_stop();
}

fn wire_backend(w: &ui::AppWindow) {
    let b = w.global::<ui::Backend>();
    // Kick
    b.on_kick_login(|id, secret| {
        with_app(|a| a.kick_login(&id, &secret));
    });
    b.on_set_kick_web_token(|t| {
        with_app(|a| a.set_kick_web_token(&t));
    });
    b.on_clear_kick_web_token(|| {
        with_app(|a| a.clear_kick_web_token());
    });
    b.on_kick_cancel_login(|| {
        with_app(|a| a.kick_cancel_login());
    });
    b.on_kick_logout(|| {
        with_app(|a| a.kick_logout());
    });
    b.on_kick_forget_app(|| {
        with_app(|a| a.kick_forget_app());
    });
    // YouTube
    b.on_yt_load_channels(|| {
        with_app(|a| a.yt_load_channels());
    });
    b.on_yt_select_channel(|au, page| {
        with_app(|a| a.yt_select_channel(au as i64, &page));
    });
    b.on_load_yt_feed(|which| {
        with_app(|a| a.load_yt_feed(&which));
    });
    b.on_yt_feed_load_more(|| {
        with_app(|a| a.yt_feed_load_more());
    });
    b.on_open_yt_channel(|i| {
        let it = to_item(&i);
        with_app(|a| a.open_yt_channel(&it));
    });
    b.on_set_yt_channel_tab(|t| {
        with_app(|a| a.set_yt_channel_tab(&t));
    });
    b.on_yt_channel_load_more(|| {
        with_app(|a| a.yt_channel_load_more());
    });
    b.on_yt_channel_search(|q| {
        with_app(|a| a.yt_channel_search(&q));
    });
    b.on_yt_toggle_later(|v| {
        with_app(|a| a.yt_toggle_later(&v));
    });
    b.on_load_comments(|i| {
        with_app(|a| a.load_comments(i as usize));
    });
    b.on_reload_comments(|i| {
        with_app(|a| a.reload_comments(i as usize));
    });
    b.on_comments_load_more(|| {
        with_app(|a| a.comments_more());
    });
    b.on_comments_set_sort(|i| {
        with_app(|a| a.comments_sort(i as usize));
    });
    b.on_comment_replies(|id, more| {
        with_app(|a| a.comment_replies(&id, more));
    });
    b.on_send_comment(|i, t, r| {
        with_app(|a| a.send_comment(i as usize, &t, &r));
    });
    b.on_yt_rate(|i, r| {
        with_app(|a| a.yt_rate(i as usize, &r));
    });
    b.on_yt_login(|id, secret| {
        with_app(|a| a.yt_login(&id, &secret));
    });
    b.on_yt_cancel_login(|| {
        with_app(|a| a.yt_cancel_login());
    });
    b.on_yt_logout(|| {
        with_app(|a| a.yt_logout());
    });
    b.on_yt_forget_app(|| {
        with_app(|a| a.yt_forget_app());
    });
    b.on_yt_clear_web(|| {
        with_app(|a| a.yt_clear_web());
    });
    b.on_yt_toggle_subscribe(|i| {
        let it = to_item(&i);
        with_app(|a| a.yt_toggle_subscribe(&it));
    });
    // Twitch e contas
    b.on_set_web_token(|t| {
        with_app(|a| a.set_web_token(&t));
    });
    b.on_clear_web_token(|| {
        with_app(|a| a.clear_web_token());
    });
    b.on_start_login(|| {
        with_app(|a| a.start_login());
    });
    b.on_open_login_url(|| {
        with_app(|a| a.open_login_url());
    });
    b.on_cancel_login(|| {
        with_app(|a| a.cancel_login());
    });
    b.on_logout(|| {
        with_app(|a| a.logout());
    });
    b.on_import_browser_sessions(|| {
        with_app(|a| a.import_browser_sessions());
    });
    b.on_login_on_site(|p| {
        with_app(|a| a.login_on_site(&p));
    });
    b.on_follow_on_site(|i| {
        let it = to_item(&i);
        with_app(|a| a.follow_on_site(&it));
    });
    // navegação
    b.on_set_platform(|p| {
        with_app(|a| a.set_platform(&p));
    });
    b.on_open_category(|i| {
        let it = to_item(&i);
        with_app(|a| a.open_category(&it));
    });
    b.on_refresh_followed(|| {
        with_app(|a| a.refresh_followed());
    });
    b.on_toggle_favorite(|i| {
        let it = to_item(&i);
        with_app(|a| a.toggle_favorite(&it));
    });
    b.on_load_followed_page(|| {
        with_app(|a| a.load_followed_page());
    });
    b.on_load_top_streams(|id, name| {
        with_app(|a| a.load_top_streams(id.to_string(), name.to_string()));
    });
    b.on_set_browse_language(|c| {
        with_app(|a| a.set_browse_language(&c));
    });
    b.on_load_categories(|| {
        with_app(|a| a.load_categories());
    });
    b.on_search(|q| {
        with_app(|a| a.search(&q));
    });
    b.on_open_url(|u| telespec_core::util::open_url(&u));
    // player
    b.on_play(|i| {
        let it = to_item(&i);
        with_app(|a| a.play(&it));
    });
    b.on_add_stream(|i| {
        let it = to_item(&i);
        with_app(|a| a.add_stream(&it));
    });
    b.on_remove_stream(|i| {
        with_app(|a| a.remove_stream(i as usize));
    });
    b.on_set_focus(|i| {
        with_app(|a| a.set_focus(i as usize));
    });
    b.on_set_chat_index(|i| {
        with_app(|a| a.set_chat_index(i as usize));
    });
    b.on_set_multi_layout(|m| {
        with_app(|a| a.set_multi_layout(&m));
    });
    b.on_stop(|| {
        with_app(|a| a.stop());
    });
    b.on_picker_search(|q| {
        with_ui(|u| u.picker_query = q.to_string());
        FORCE_LISTS.with(|c| c.set(true));
        with_app(|a| a.picker_search(&q));
    });
    b.on_picker_enter(|q| {
        let q = q.trim().to_lowercase();
        let q = q.trim_start_matches('@').to_string();
        let hit = peek(|a| {
            let open: HashSet<String> = a.order.iter().map(|&i| a.slots[i].key().to_lowercase()).collect();
            let picker_q = with_ui(|u| u.picker_query.clone()).unwrap_or_default();
            let src = if picker_q.trim().is_empty() { &a.followed_live } else { &a.picker };
            src.iter().find(|x| x.login.to_lowercase() == q && x.live && !open.contains(&x.key().to_lowercase())).cloned()
        })
        .flatten();
        match hit {
            Some(it) => {
                with_app(|a| a.add_stream(&it));
                true
            }
            None => false,
        }
    });
    b.on_save_chat_visible(|v| {
        with_app(|a| a.save_chat_visible(v));
    });
    b.on_save_stats_visible(|v| {
        with_app(|a| {
            a.cfg.set("stats_visible", json!(v));
            a.cfg.save();
        });
        if let Some(w) = win() {
            w.global::<ui::Backend>().set_stats_visible(v);
        }
        refresh_stats();
    });
    b.on_set_quality(|i, q| {
        with_app(|a| a.set_quality(i as usize, q as usize));
    });
    b.on_toggle_pause(|i| player_do(i, |p| p.toggle_pause()));
    b.on_set_volume(|i, v| {
        player_do(i, |p| {
            p.set_volume(v as i64);
            p.volume = v as i64;
        });
        sync_slots_only();
        // grava o volume 0,8 s depois do último movimento
        thread_local!(static SAVE: slint::Timer = slint::Timer::default());
        SAVE.with(|t| {
            t.start(slint::TimerMode::SingleShot, std::time::Duration::from_millis(800), move || {
                with_app(|a| a.save_volume(v as i64));
            })
        });
    });
    b.on_seek(|i, secs| player_do(i, |p| p.seek(secs as f64)));
    b.on_seek_relative(|i, secs| player_do(i, |p| p.seek_relative(secs as f64)));
    b.on_set_mute_all(|m| {
        with_ui(|u| u.mute_all = m);
        sync();
    });
    b.on_send_chat(|i, text| {
        let text = text.trim().to_string();
        if text.is_empty() {
            return;
        }
        peek(|a| {
            let i = i as usize;
            if i < MAX_STREAMS && a.slots[i].active() {
                let room = a.slots[i].chat_login();
                a.chat_client(a.slots[i].platform()).send(&room, &text);
            }
        });
    });
    b.on_toast(|msg| {
        if let Some(w) = win() {
            w.invoke_show_toast(msg);
        }
    });
}

fn wire_prefs(w: &ui::AppWindow) {
    let g = w.global::<ui::UiPrefs>();
    g.on_set_sidebar_mode(|v| prefs_put("sidebar_mode", json!(v.to_string())));
    g.on_set_sidebar_visible(|v| prefs_put("sidebar_visible", json!(v)));
    g.on_set_show_all_tab(|v| {
        if !v && with_ui(|u| u.prefs.str("sidebar_mode", "") == "all").unwrap_or(false) {
            // escondeu a aba que estava aberta
            with_ui(|u| u.prefs.put("sidebar_mode", json!("")));
        }
        prefs_put("show_all_tab", json!(v));
    });
    g.on_set_avatar_source(|v| {
        if AVATAR_SOURCES.contains(&v.as_str()) {
            prefs_put("avatar_source", json!(v.to_string()));
        }
    });
    g.on_choose_avatar_photo(|| {
        let Some(src) = rfd::FileDialog::new()
            .set_title("Escolher foto do perfil")
            .add_filter("Imagens", &["png", "jpg", "jpeg", "webp", "gif", "bmp"])
            .pick_file()
        else {
            return;
        };
        let ext = src
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_lowercase())
            .filter(|e| ["png", "jpg", "jpeg", "webp", "gif", "bmp"].contains(&e.as_str()))
            .unwrap_or_else(|| "png".into());
        let dir = config::dir();
        let dst = dir.join(format!("avatar.{ext}"));
        let _ = std::fs::create_dir_all(&dir);
        if let Ok(rd) = std::fs::read_dir(&dir) {
            for e in rd.flatten() {
                let p = e.path();
                if p != dst && p.file_stem().is_some_and(|s| s == "avatar") {
                    let _ = std::fs::remove_file(p);
                }
            }
        }
        if std::fs::copy(&src, &dst).is_err() {
            if let Some(w) = win() {
                w.invoke_show_toast("Não deu para copiar a foto.".into());
            }
            return;
        }
        with_ui(|u| {
            u.prefs.0.insert("avatar_photo".into(), json!(dst.to_string_lossy()));
            let rev = u.prefs.0.get("avatar_rev").and_then(|v| v.as_i64()).unwrap_or(0) + 1;
            u.prefs.0.insert("avatar_rev".into(), json!(rev));
            u.prefs.put("avatar_source", json!("photo"));
            u.prefs.save();
        });
        if let Some(w) = win() {
            sync_prefs(&w);
        }
    });
    g.on_remove_avatar_photo(|| {
        with_ui(|u| {
            if let Some(p) = u.prefs.photo_path() {
                let _ = std::fs::remove_file(p);
            }
            u.prefs.0.remove("avatar_photo");
            u.prefs.0.insert("avatar_source".into(), json!("auto"));
            u.prefs.save();
        });
        if let Some(w) = win() {
            sync_prefs(&w);
        }
    });
}

fn wire_updater(w: &ui::AppWindow) {
    let g = w.global::<ui::Updater>();
    let up = || with_ui(|u| u.updater.clone());
    g.on_check_now(move || {
        let Some(u) = up() else { return };
        std::thread::spawn(move || {
            let msg = u.check(true);
            let _ = slint::invoke_from_event_loop(move || {
                sync_updater();
                if let (Some(m), Some(w)) = (msg, win()) {
                    w.invoke_show_toast(m.into());
                }
            });
        });
    });
    g.on_dismiss(move || {
        if let Some(u) = up() {
            u.dismiss();
        }
        sync_updater();
    });
    g.on_open_page(move || {
        if let Some(u) = up() {
            u.open_page();
        }
    });
    g.on_install(move || {
        let Some(u) = up() else { return };
        std::thread::spawn(move || {
            let res = u.install(&|_| {
                let _ = slint::invoke_from_event_loop(sync_updater);
            });
            let _ = slint::invoke_from_event_loop(move || {
                sync_updater();
                if res.is_ok() {
                    // o instalador/script reabre o app
                    shutdown();
                    let _ = slint::quit_event_loop();
                }
            });
        });
    });
}
