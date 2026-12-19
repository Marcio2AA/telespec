//! Prévia da interface com dados falsos (sem rede, sem mpv), para conferir o visual.
//!
//! `cargo run -p telespec-ui --example preview`
//! Página pela variável TELESPEC_PAGE: setup | browse (padrão) | categories | search | ythome |
//! ytchannel | player | player1 | player3 | picker | kick | youtube | webtoken | update | menu.

use slint::{Color, ComponentHandle, Image, Model, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, VecModel};
use std::rc::Rc;
use telespec_ui::*;

/// Imagem de teste: degradê diagonal com listras, na cor `hue` (0–360).
fn fake_image(w: u32, h: u32, hue: f32, stripes: bool) -> Image {
    let mut buf = SharedPixelBuffer::<Rgba8Pixel>::new(w, h);
    let (r0, g0, b0) = hsv(hue, 0.65, 0.85);
    let (r1, g1, b1) = hsv((hue + 50.0) % 360.0, 0.8, 0.25);
    let pixels = buf.make_mut_slice();
    for y in 0..h {
        for x in 0..w {
            let t = (x as f32 / w as f32 * 0.6 + y as f32 / h as f32 * 0.4).clamp(0.0, 1.0);
            let mut k = 1.0;
            if stripes && ((x + y) / 40) % 2 == 0 {
                k = 0.88;
            }
            let mix = |a: f32, b: f32| ((a * (1.0 - t) + b * t) * k) as u8;
            pixels[(y * w + x) as usize] = Rgba8Pixel { r: mix(r0, r1), g: mix(g0, g1), b: mix(b0, b1), a: 255 };
        }
    }
    Image::from_rgba8(buf)
}

fn hsv(h: f32, s: f32, v: f32) -> (f32, f32, f32) {
    let c = v * s;
    let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
    let m = v - c;
    let (r, g, b) = match (h / 60.0) as i32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    ((r + m) * 255.0, (g + m) * 255.0, (b + m) * 255.0)
}

fn s(v: &str) -> SharedString {
    v.into()
}

fn model<T: Clone + 'static>(v: Vec<T>) -> ModelRc<T> {
    ModelRc::from(Rc::new(VecModel::from(v)))
}

/// Canal ao vivo de mentira.
fn live(platform: &str, login: &str, name: &str, title: &str, game: &str, viewers: i32, hue: f32) -> Item {
    Item {
        platform: s(platform),
        kind: s("stream"),
        login: s(login),
        name: s(name),
        title: s(title),
        game: s(game),
        viewers,
        live: true,
        thumb: fake_image(440, 248, hue, true),
        avatar: fake_image(96, 96, (hue + 120.0) % 360.0, false),
        ..Default::default()
    }
}

fn offline(platform: &str, login: &str, name: &str, hue: f32) -> Item {
    Item {
        platform: s(platform),
        kind: s("channel"),
        login: s(login),
        name: s(name),
        avatar: fake_image(96, 96, hue, false),
        ..Default::default()
    }
}

fn video(name: &str, title: &str, dur: &str, meta: &str, short: bool, hue: f32) -> Item {
    Item {
        platform: s("youtube"),
        kind: s("video"),
        login: s("UCabc"),
        name: s(name),
        title: s(title),
        duration: s(dur),
        meta: s(meta),
        vod: true,
        short,
        video_id: s("abc123"),
        thumb: if short { fake_image(270, 480, hue, true) } else { fake_image(480, 270, hue, true) },
        avatar: fake_image(96, 96, hue + 30.0, false),
        ..Default::default()
    }
}

fn category(id: &str, name: &str, hue: f32) -> Item {
    Item { kind: s("category"), id: s(id), name: s(name), art: fake_image(188, 250, hue, true), ..Default::default() }
}

fn word(t: &str) -> ChatPart {
    ChatPart { text: s(t), ..Default::default() }
}

fn emote(name: &str, hue: f32) -> ChatPart {
    ChatPart { emote: true, text: s(name), img: fake_image(56, 56, hue, false), w: 28, h: 28, link: false }
}

/// Mensagem de chat: texto quebrado em palavras, com "::nome" virando emote.
fn line(name: &str, color: Color, text: &str) -> ChatLine {
    let parts: Vec<ChatPart> = text
        .split(' ')
        .enumerate()
        .map(|(i, w)| {
            if let Some(e) = w.strip_prefix("::") {
                emote(e, (i as f32 * 67.0) % 360.0)
            } else if w.starts_with("https://") {
                ChatPart { text: s(w), link: true, ..Default::default() }
            } else {
                word(w)
            }
        })
        .collect();
    ChatLine {
        name: s(name),
        color,
        parts: model(parts),
        badges: model(vec![fake_image(36, 36, 280.0, false)]),
        ..Default::default()
    }
}

fn main() {
    let page = std::env::var("TELESPEC_PAGE").unwrap_or_else(|_| "browse".into());
    install_icon_fonts();
    let app = AppWindow::new().expect("janela");
    let b = app.global::<Backend>();
    let prefs = app.global::<UiPrefs>();
    let upd = app.global::<Updater>();
    let nav = app.global::<Nav>();

    // ---------- contas
    b.set_ready(true);
    b.set_logged_in(page != "setup");
    b.set_user_name(s("marcio"));
    b.set_user_avatar(fake_image(96, 96, 270.0, false));
    b.set_kick_user_name(s("marcio_kick"));
    b.set_kick_redirect_uri(s("http://localhost:17563/kick"));
    b.set_yt_account(page.starts_with("yt") || page == "youtube");
    b.set_yt_web_active(page == "youtube");
    b.set_yt_user_name(s("Marcio"));
    b.set_yt_web_status(s("Ativa: conectado como Marcio"));
    b.set_yt_accounts(model(vec![YtAccount {
        name: s("Marcio"),
        email: s("marcio@exemplo.com"),
        channels: model(vec![
            YtChannelChoice { name: s("Marcio"), handle: s("@marcio"), selected: true, has_channel: true, avatar: fake_image(60, 60, 10.0, false), ..Default::default() },
            YtChannelChoice { name: s("Canal de marca"), handle: s("@marca"), has_channel: true, authuser: 0, page_id: s("123"), avatar: fake_image(60, 60, 200.0, false), ..Default::default() },
        ]),
    }]));
    b.set_yt_channels(model(vec![YtChannelChoice::default(), YtChannelChoice::default()]));
    upd.set_current_version(s("1.0.0"));
    prefs.set_show_all_tab(true);
    app.set_entered(page != "setup");

    // ---------- seguidos
    let lives = vec![
        live("twitch", "gaules", "Gaules", "MAJOR AO VIVO — CS2 com a tribo !sorteio", "Counter-Strike 2", 48211, 20.0),
        live("kick", "loud_coringa", "LOUD Coringa", "Free Fire com inscritos, bora pro top 1", "Free Fire", 12034, 110.0),
        live("youtube", "UCcasimiro", "Casimiro", "REACT da rodada do Brasileirão", "Esportes", 87022, 0.0),
        live("twitch", "alanzoka", "alanzoka", "jogando o jogo novo que lançou ontem", "Just Chatting", 23450, 200.0),
        live("twitch", "jukes", "Jukes", "ranked até o mestre", "League of Legends", 3120, 300.0),
        live("kick", "brino", "Brino", "maratona de terror", "Horror", 980, 60.0),
    ];
    let mut side: Vec<Item> = lives.clone();
    side.push(offline("twitch", "cellbit", "Cellbit", 320.0));
    side.push(offline("kick", "nobru", "Nobru", 140.0));
    side.push(offline("youtube", "UCfelipe", "Felipe Neto", 30.0));
    b.set_followed_live(model(lives.clone()));
    b.set_sidebar_channels(model(side));
    b.set_favorite_count(2);

    // ---------- página de navegação
    b.set_browse_kind(s("followed"));
    b.set_browse_title(s("Seguindo"));
    b.set_browse(model(lives.clone()));
    match page.as_str() {
        "categories" => {
            b.set_browse_kind(s("categories"));
            b.set_browse_title(s("Categorias"));
            let names = ["Just Chatting", "Counter-Strike 2", "League of Legends", "Valorant", "Fortnite", "Minecraft", "GTA V", "Free Fire", "EA FC 25", "Dota 2", "Apex Legends", "Música"];
            b.set_browse(model(names.iter().enumerate().map(|(i, n)| category(&i.to_string(), n, i as f32 * 29.0)).collect()));
        }
        "search" => {
            b.set_browse_kind(s("search"));
            b.set_browse_title(s("Busca: gau"));
            let cats = vec![category("1", "Counter-Strike 2", 30.0), category("2", "Garry's Mod", 90.0)];
            let chans = vec![lives[0].clone(), offline("twitch", "gaulesreplay", "GaulesReplay", 50.0), offline("youtube", "UCgau", "Gaules no YouTube", 0.0)];
            let vids = vec![video("Gaules", "MELHORES MOMENTOS DO MAJOR", "12:34", "120 mil visualizações • há 2 dias", false, 10.0), video("Gaules", "o clutch impossível", "0:42", "2 mi de visualizações", true, 200.0)];
            let mut all = cats.clone();
            all.extend(chans.clone());
            all.extend(vids.clone());
            b.set_browse(model(all));
            b.set_search_categories(model(cats));
            b.set_search_channels(model(chans));
            b.set_search_videos(model(vids));
        }
        "ythome" => {
            b.set_platform(s("youtube"));
            b.set_browse_kind(s("ythome"));
            b.set_browse_title(s("Início"));
            b.set_yt_feed_has_more(true);
            b.set_yt_feed_loading_more(true);
            b.set_yt_feed_shorts(model((0..10).map(|i| video("Canal", &format!("short engraçado número {i}"), "", "1 mi de visualizações", true, i as f32 * 35.0)).collect()));
            b.set_browse(model((0..9).map(|i| video("Canal Legal", &format!("Vídeo muito interessante com um título comprido que quebra em duas linhas #{i}"), "15:02", "300 mil visualizações • há 1 semana", false, i as f32 * 40.0)).collect()));
        }
        "ytchannel" => {
            b.set_platform(s("youtube"));
            b.set_browse_kind(s("ytchannel"));
            b.set_browse_title(s("Casimiro"));
            b.set_yt_channel(Item {
                platform: s("youtube"),
                login: s("UCcasimiro"),
                name: s("Casimiro"),
                handle: s("@CasimiroMiguel"),
                stats: s("5,2 mi de inscritos • 3,1 mil vídeos"),
                description: s("Canal oficial do Cazé.\nLives de futebol, reacts e muito mais."),
                banner: fake_image(1600, 260, 15.0, true),
                avatar: fake_image(96, 96, 40.0, false),
                account_follow: true,
                favorite: true,
                ..Default::default()
            });
            b.set_yt_channel_live(model(vec![lives[2].clone()]));
            b.set_yt_channel_tab(s("videos"));
            b.set_yt_channel_tabs(model(vec![s("videos"), s("shorts"), s("streams")]));
            b.set_yt_channel_has_more(true);
            b.set_browse(model((0..6).map(|i| video("Casimiro", &format!("REACT: os melhores momentos da semana {i}"), "1:02:11", "800 mil visualizações • há 3 dias", false, i as f32 * 50.0)).collect()));
        }
        _ => {}
    }

    // ---------- player: vagas
    let n_live = match page.as_str() {
        "player1" => 1,
        "player3" => 3,
        "player" | "picker" => 2,
        _ => 0,
    };
    let quals = model(vec![s("Auto"), s("1080p60"), s("720p60"), s("480p"), s("160p")]);
    let slots: Vec<SlotData> = (0..4)
        .map(|i| {
            let active = i < n_live;
            let mut info = if active { lives[i as usize].clone() } else { Item::default() };
            if i == 1 {
                info.status = s("");
            }
            SlotData {
                index: i,
                used: active,
                active,
                pos: if active { i } else { -1 },
                info,
                qualities: quals.clone(),
                quality: 1,
                volume: 70,
                ad_active: i == 1,
                ad_mode: s("trocando para 480p"),
                ad_seconds_left: 17,
                chat_connected: true,
                chat_can_send: true,
                buffering: i == 2,
                video_frame: if active { fake_image(1280, 720, 220.0 + i as f32 * 60.0, true) } else { Image::default() },
                ..Default::default()
            }
        })
        .collect();
    b.set_slots(model(slots));
    b.set_order(model((0..n_live).collect()));
    b.set_stream_count(n_live);
    b.set_focus_index(0);
    b.set_chat_index(0);
    b.set_chat_unread(model(vec![false, true, false, false]));
    if n_live > 0 {
        b.set_current(lives[0].clone());
        nav.set_page(s("player"));
    }
    if page == "player3" {
        b.set_multi_layout(s("focus"));
    }
    let purple = Color::from_rgb_u8(0xa9, 0x70, 0xff);
    let green = Color::from_rgb_u8(0x53, 0xfc, 0x18);
    let orange = Color::from_rgb_u8(0xff, 0x9a, 0x1f);
    let mut chat = vec![
        ChatLine { system: true, text: s("Conectado ao chat de gaules"), ..Default::default() },
        line("tribo_fiel", purple, "que jogada absurda ::PogChamp ::PogChamp"),
        line("cs_lover", green, "alguém sabe qual é a música?"),
        line("Mod_Ze", orange, "regras do chat: https://exemplo.com/regras respeitem todo mundo ::Kappa"),
    ];
    for i in 0..30 {
        chat.push(line(&format!("viewer{i}"), if i % 2 == 0 { purple } else { green }, "mensagem comprida para ver a quebra de linha funcionando direitinho no painel do chat ::LUL com emote no meio"));
    }
    b.set_chat_lines(model(chat));
    b.set_picker_items(model(lives[2..].to_vec()));

    // ---------- diálogos e avisos
    match page.as_str() {
        "picker" => nav.set_dialog(s("picker")),
        "kick" => nav.set_dialog(s("kick")),
        "youtube" => nav.set_dialog(s("youtube")),
        "webtoken" => {
            b.set_web_token_status(s("Token recusado pela Twitch (expirou?)"));
            nav.set_dialog(s("webtoken"));
        }
        "update" => {
            upd.set_state(s("available"));
            upd.set_latest_version(s("1.1.0"));
            upd.set_can_install(true);
        }
        _ => {}
    }

    // ---------- callbacks que mexem só no visual (o app de verdade faz o resto)
    {
        let w = app.as_weak();
        prefs.on_set_sidebar_visible(move |v| w.unwrap().global::<UiPrefs>().set_sidebar_visible(v));
        let w = app.as_weak();
        prefs.on_set_sidebar_mode(move |v| w.unwrap().global::<UiPrefs>().set_sidebar_mode(v));
        let w = app.as_weak();
        prefs.on_set_show_all_tab(move |v| w.unwrap().global::<UiPrefs>().set_show_all_tab(v));
        let w = app.as_weak();
        b.on_set_platform(move |p| w.unwrap().global::<Backend>().set_platform(p));
        let w = app.as_weak();
        b.on_save_chat_visible(move |v| w.unwrap().global::<Backend>().set_chat_visible(v));
        let w = app.as_weak();
        b.on_set_mute_all(move |v| w.unwrap().global::<Backend>().set_mute_all(v));
        let w = app.as_weak();
        b.on_set_focus(move |i| w.unwrap().global::<Backend>().set_focus_index(i));
        let w = app.as_weak();
        b.on_set_chat_index(move |i| w.unwrap().global::<Backend>().set_chat_index(i));
        let w = app.as_weak();
        b.on_set_multi_layout(move |m| w.unwrap().global::<Backend>().set_multi_layout(m));
        let w = app.as_weak();
        b.on_import_browser_sessions(move || w.unwrap().invoke_show_toast(s("Importado do navegador: Twitch ✓ · Kick ✓ · YouTube ✓")));
        let w = app.as_weak();
        b.on_set_volume(move |i, v| {
            let app = w.unwrap();
            let slots = app.global::<Backend>().get_slots();
            if let Some(mut sd) = slots.row_data(i as usize) {
                sd.volume = v;
                slots.set_row_data(i as usize, sd);
            }
        });
        let w = app.as_weak();
        b.on_toggle_pause(move |i| {
            let app = w.unwrap();
            let slots = app.global::<Backend>().get_slots();
            if let Some(mut sd) = slots.row_data(i as usize) {
                sd.paused = !sd.paused;
                slots.set_row_data(i as usize, sd);
            }
        });
        b.on_picker_enter(|_| false);
    }
    if page == "toast" {
        app.invoke_show_toast(s("Importado do navegador: Twitch ✓ · Kick ✓ · YouTube ✓"));
    }

    // na prévia os controles do player ficam sempre à mostra (para as capturas)
    let w = app.as_weak();
    let keep = slint::Timer::default();
    keep.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(1000), move || {
        if let Some(app) = w.upgrade() {
            app.global::<Nav>().invoke_show_controls();
        }
    });

    app.run().expect("rodar");
}
