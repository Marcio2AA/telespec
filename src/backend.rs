//! Segunda metade do backend.py: contas (Twitch, Kick, YouTube), sessões do navegador, seguidos e
//! favoritos, navegação/busca por plataforma, página de canal e feeds do YouTube, multistream.

use crate::app::{App, MAX_STREAMS, PLATFORMS, helix_stream, job, with_app};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};
use telespec_core::chat::ChatClient;
use std::sync::atomic::Ordering;
use telespec_core::util::{cap, now, open_url};
use telespec_core::Item;

const YT_SUBS_TTL: f64 = 15.0 * 60.0;
const YT_FEEDS: [(&str, &str); 3] = [("home", "ythome"), ("history", "ythistory"), ("later", "ytlater")];

fn platform_of(i: &Item) -> &'static str {
    match i.platform.as_str() {
        "kick" => "kick",
        "youtube" => "youtube",
        _ => "twitch",
    }
}

fn fav_item(platform: &str, f: &serde_json::Map<String, Value>) -> Item {
    let mut it = Item::from_map(f);
    it.platform = platform.into();
    it
}

impl App {
    // ================================================================ início
    pub fn startup(&mut self) {
        if self.yt_web.active() {
            self.yt_check_web(None, true);
        }
        let Some(api) = self.api.clone() else {
            self.dirty.state = true;
            self.refresh_followed();
            if self.twitch_skipped() {
                self.set_platform("kick");
            }
            return;
        };
        job(
            move || api.validate(),
            |a, ok| a.after_validate(ok),
            |a, _| a.after_validate(false),
        );
    }

    fn after_validate(&mut self, ok: bool) {
        self.ready = true;
        self.dirty.state = true;
        self.dirty.login = true;
        if ok {
            self.after_login();
        } else {
            self.refresh_followed();
            self.load_top_streams(String::new(), String::new());
        }
    }

    /// Usar sem conta da Twitch: vai direto para a Kick.
    #[allow(dead_code)] // ainda sem uso na interface
    pub fn skip_twitch(&mut self) {
        self.cfg.set("skip_twitch", json!(true));
        self.cfg.save();
        self.dirty.state = true;
        self.set_platform("kick");
    }

    /// Volta para a tela de entrar com a Twitch.
    #[allow(dead_code)] // ainda sem uso na interface
    pub fn want_twitch_login(&mut self) {
        self.cfg.set("skip_twitch", json!(false));
        self.cfg.save();
        self.dirty.state = true;
    }

    /// Troca a plataforma e mostra a mesma página dela (Seguindo, Categorias ou Em alta).
    pub fn set_platform(&mut self, platform: &str) {
        if !self.switch_platform(platform) {
            return;
        }
        match self.browse_kind.as_str() {
            "followed" => self.load_followed_page(),
            "ythome" | "ythistory" | "ytlater" if platform == "youtube" => {
                let w = self.browse_kind[2..].to_string();
                self.load_yt_feed(&w)
            }
            "categories" => self.load_categories(),
            _ => self.load_top_streams(String::new(), String::new()),
        }
    }

    pub fn switch_platform(&mut self, platform: &str) -> bool {
        if !PLATFORMS.contains(&platform) {
            return false;
        }
        if platform != self.platform {
            self.platform = platform.into();
            self.cfg.set("platform", json!(platform));
            self.cfg.save();
            self.dirty.platform = true;
        }
        true
    }

    /// Clique na categoria de um cartão (pode ser de outra plataforma).
    pub fn open_category(&mut self, info: &Item) {
        if self.switch_platform(platform_of(info)) && !info.game_id.is_empty() {
            self.load_top_streams(info.game_id.clone(), info.game.clone());
        }
    }

    fn after_login(&mut self) {
        let Some(api) = self.api.clone() else { return };
        self.chat.set_identity(&api.access_token(), &api.user_field("login"), &api.user_field("display_name"));
        if self.cfg.bool("skip_twitch") {
            self.cfg.set("skip_twitch", json!(false));
            self.cfg.save();
            self.dirty.state = true;
        }
        self.refresh_followed();
        self.load_followed_page();
    }

    /// O chat recusou o token (expirou/renovado): renova e reconecta.
    pub fn chat_auth_failed(&mut self) {
        if !self.logged_in() {
            return;
        }
        let api = self.api.clone().unwrap();
        job(
            move || {
                api.refresh();
                Ok(api)
            },
            |a, api| a.chat.set_identity(&api.access_token(), &api.user_field("login"), &api.user_field("display_name")),
            |_, _| {},
        );
    }

    // ================================================================ login da Twitch
    pub fn start_login(&mut self) {
        let Some(api) = self.api.clone() else { return };
        if self.login_busy {
            return;
        }
        self.login_busy = true;
        self.login_cancel.store(false, Ordering::SeqCst);
        self.dirty.login = true;
        let cancel = self.login_cancel.clone();
        job(
            move || {
                let (srv, state, url) = api.start_login()?;
                let u2 = url.clone();
                telespec_core::util::ui(move || {
                    with_app(|a| {
                        a.login_url = u2.clone();
                        a.dirty.login = true;
                    });
                    open_url(&u2);
                });
                let ok = api.wait_login(srv, &state, &|| cancel.load(Ordering::SeqCst))?;
                Ok(ok && api.validate()?)
            },
            |a, ok| {
                a.login_busy = false;
                a.login_code.clear();
                a.login_url.clear();
                a.dirty.login = true;
                if ok {
                    a.after_login();
                }
            },
            |a, msg| {
                a.login_busy = false;
                a.login_code.clear();
                a.login_url.clear();
                a.dirty.login = true;
                a.set_error_pub(msg);
            },
        );
    }

    pub fn set_error_pub(&mut self, msg: String) {
        self.error = msg;
        self.loading = false;
        self.dirty.error = true;
        self.dirty.browse = true;
    }

    pub fn open_login_url(&self) {
        if !self.login_url.is_empty() {
            open_url(&self.login_url);
        }
    }

    pub fn cancel_login(&self) {
        self.login_cancel.store(true, Ordering::SeqCst);
    }

    pub fn logout(&mut self) {
        let Some(api) = self.api.clone() else { return };
        job(
            move || {
                api.logout();
                Ok(())
            },
            |a, _| a.after_logout(),
            |_, _| {},
        );
    }

    fn after_logout(&mut self) {
        self.clear_web_token();
        self.chat.set_identity("", "", "");
        self.followed_live.clear();
        self.followed_offline.clear();
        self.twitch_follow_keys.clear();
        self.dirty.followed = true;
        self.dirty.login = true;
        self.refresh_followed();
        self.load_top_streams(String::new(), String::new());
    }

    // ================================================================ token web (anúncios)
    pub fn check_web_token(&mut self, tok: String, save: bool) {
        self.web_busy = true;
        self.web_status = "Verificando…".into();
        self.dirty.web_token = true;
        let t2 = tok.clone();
        job(
            move || telespec_twitch::playback::check_web_token(&t2),
            move |a, user| {
                a.web_busy = false;
                a.web_status = format!("Ativo: tokens de vídeo pedidos como {user}");
                a.web_user = user.clone();
                telespec_twitch::playback::set_web_token(&tok);
                if save {
                    telespec_core::config::save_web_token(&tok);
                }
                a.dirty.web_token = true;
                a.import_toast(format!("Twitch: conectado como {user} ✓ (anúncios)"));
            },
            move |a, msg| {
                a.web_busy = false;
                a.web_user.clear();
                a.web_status = msg.clone();
                if !save {
                    // o token salvo expirou: deixa de usar (um novo inválido não substitui nada)
                    telespec_twitch::playback::set_web_token("");
                }
                a.dirty.web_token = true;
                a.import_toast(format!("Twitch: {msg}"));
            },
        );
    }

    pub fn set_web_token(&mut self, tok: &str) {
        let tok = tok.trim().trim_matches('"');
        if !tok.is_empty() {
            self.check_web_token(tok.into(), true);
        }
    }

    pub fn clear_web_token(&mut self) {
        telespec_twitch::playback::set_web_token("");
        telespec_core::config::save_web_token("");
        self.web_user.clear();
        self.web_status = "Removido: tokens de vídeo anônimos".into();
        self.dirty.web_token = true;
    }

    // ================================================================ Kick (conta)
    /// Salva o app (se mudou) e abre o navegador para autorizar.
    pub fn kick_login(&mut self, client_id: &str, client_secret: &str) {
        if self.kick_busy {
            return;
        }
        let (cid, sec) = (client_id.trim(), client_secret.trim());
        if !cid.is_empty() && !sec.is_empty() {
            self.kick_auth.set_app(cid, sec);
        }
        self.kick_busy = true;
        self.kick_cancel.store(false, Ordering::SeqCst);
        self.kick_status = "Confirme no navegador que abriu…".into();
        self.dirty.kick = true;
        let (auth, cancel) = (self.kick_auth.clone(), self.kick_cancel.clone());
        job(
            move || {
                auth.login(&|| cancel.load(Ordering::SeqCst), &|url: &str| {
                    let u = url.to_string();
                    telespec_core::util::ui(move || open_url(&u));
                })
            },
            |a, user| {
                a.kick_busy = false;
                a.kick_status = format!("Conectado como {}", user.name);
                a.dirty.kick = true;
                a.kick_chat.auth_changed();
            },
            |a, msg| {
                a.kick_busy = false;
                a.kick_status = cap(&msg);
                a.dirty.kick = true;
            },
        );
    }

    pub fn set_kick_web_token(&mut self, tok: &str) {
        let tok = tok.trim().to_string(); // valor do session_token ou o cabeçalho Cookie inteiro
        if tok.is_empty() {
            return;
        }
        self.kick_web_status = "Verificando…".into();
        self.dirty.kick = true;
        let t2 = tok.clone();
        job(
            move || telespec_kick::api::followed(&t2),
            move |a, chans| {
                a.kick_web = tok.clone();
                telespec_core::config::save_kick_web_token(&tok);
                a.kick_web_status = format!("Ativo: {} canais seguidos importados", chans.len());
                a.dirty.kick = true;
                a.import_toast(format!("Kick: {} seguidos importados ✓", chans.len()));
                a.refresh_followed();
            },
            |a, msg| {
                a.kick_web_status = cap(&msg);
                a.dirty.kick = true;
                a.import_toast(format!("Kick: {msg}"));
            },
        );
    }

    pub fn clear_kick_web_token(&mut self) {
        self.kick_web.clear();
        telespec_core::config::save_kick_web_token("");
        self.kick_web_status = "Removido: a lista da Kick volta a ser só os favoritos".into();
        self.dirty.kick = true;
        self.refresh_followed();
    }

    pub fn kick_cancel_login(&self) {
        self.kick_cancel.store(true, Ordering::SeqCst);
    }

    pub fn kick_logout(&mut self) {
        self.kick_auth.logout();
        self.kick_status = "Você saiu da conta da Kick".into();
        self.dirty.kick = true;
        self.kick_chat.auth_changed();
    }

    pub fn kick_forget_app(&mut self) {
        self.kick_auth.logout();
        self.kick_auth.set_app("", "");
        self.kick_status.clear();
        self.dirty.kick = true;
        self.kick_chat.auth_changed();
    }

    // ================================================================ YouTube (conta)
    /// Contas Google logadas no navegador e os canais de cada uma (para "Mudar de conta").
    pub fn yt_load_channels(&mut self) {
        if !self.yt_web.active() || self.yt_channels_busy {
            return;
        }
        self.yt_channels_busy = true;
        self.dirty.yt = true;
        let web = self.yt_web.clone();
        job(
            move || web.accounts(),
            |a, accs| {
                a.yt_accounts = accs;
                a.yt_channels_busy = false;
                a.dirty.yt = true;
            },
            |a, msg| {
                a.yt_channels_busy = false;
                a.yt_web_status = cap(&msg);
                a.dirty.yt = true;
            },
        );
    }

    /// Passa a usar outra conta Google/canal (inscrições, Inscrever-se e chat).
    pub fn yt_select_channel(&mut self, authuser: i64, page_id: &str) {
        if self.yt_channels_busy || (authuser, page_id.to_string()) == (self.yt_web.authuser(), self.yt_web.page_id()) {
            return;
        }
        let email = self
            .yt_accounts
            .iter()
            .find(|a| a.authuser == authuser)
            .map(|a| a.email.clone())
            .unwrap_or_default();
        self.yt_channels_busy = true;
        self.yt_web_status = "Trocando de canal…".into();
        self.dirty.yt = true;
        let web = self.yt_web.clone();
        let pid = page_id.to_string();
        let pid2 = pid.clone();
        job(
            move || web.set_channel(&pid, Some(authuser), (!email.is_empty()).then_some(email.as_str())),
            move |a, user| {
                a.yt_channels_busy = false;
                for acc in a.yt_accounts.iter_mut() {
                    for c in acc.channels.iter_mut() {
                        c.selected = c.authuser == authuser && c.page_id == pid2;
                    }
                }
                a.yt_web_status = format!("Ativa: conectado como {}", user.name);
                a.yt_subs_at_reset();
                a.yt_sub_keys.clear();
                a.dirty.yt = true;
                a.yt_chat.auth_changed();
                a.toast(format!("YouTube: agora como {} ✓", user.name));
                a.refresh_followed();
                a.yt_wl.clear();
                a.yt_wl_loaded = false;
                if a.platform == "youtube" && YT_FEEDS.iter().any(|(_, v)| *v == a.browse_kind) {
                    let w = a.browse_kind[2..].to_string();
                    a.load_yt_feed(&w); // Início/Histórico do perfil novo
                }
            },
            |a, msg| {
                a.yt_channels_busy = false;
                a.yt_web_status = format!("Não deu para trocar de canal: {msg}");
                a.dirty.yt = true;
            },
        );
    }

    /// Página "Início" (recomendações) ou "Histórico" da conta/canal escolhido no YouTube.
    pub fn load_yt_feed(&mut self, which: &str) {
        let Some(kind) = YT_FEEDS.iter().find(|(k, _)| *k == which).map(|(_, v)| *v) else { return };
        self.switch_platform("youtube");
        let title = match which {
            "home" => "Início",
            "history" => "Histórico",
            _ => "Assistir mais tarde",
        };
        self.start_browse(title, kind);
        if which != "later" {
            self.yt_load_wl();
        }
        self.ytf_cont.clear();
        self.ytf_more_busy = false;
        self.ytf_shorts.clear();
        self.dirty.yt_feed = true;
        if !self.yt_web.active() {
            self.bump_browse();
            self.finish_browse(vec![]);
            self.set_error_pub(
                "O Início, o Histórico e o Assistir mais tarde vêm da sua conta: importe a sessão do YouTube do navegador (menu do canto superior)."
                    .into(),
            );
            return;
        }
        let seq = self.bump_browse();
        let (web, w) = (self.yt_web.clone(), which.to_string());
        job(
            move || telespec_youtube::api::feed(&web, &w, ""),
            move |a, r| {
                if seq == a.browse_gen() {
                    if a.browse_kind == "ytlater" {
                        a.yt_wl = r.items.iter().map(|x| x.video_id.clone()).collect();
                        a.yt_wl_loaded = true;
                    }
                    a.ytf_cont = r.continuation;
                    a.ytf_shorts = r.shorts;
                    a.dirty.yt_feed = true;
                    a.finish_browse(r.items);
                }
            },
            move |a, msg| {
                if seq == a.browse_gen() {
                    a.loading = false;
                    a.dirty.browse = true;
                    a.set_error_pub(msg);
                }
            },
        );
    }

    /// Próxima página do Início/Histórico (rolou até o fim).
    pub fn yt_feed_load_more(&mut self) {
        let Some(which) = YT_FEEDS.iter().find(|(_, v)| *v == self.browse_kind).map(|(k, _)| k.to_string()) else { return };
        if self.ytf_cont.is_empty() || self.ytf_more_busy {
            return;
        }
        let (cont, seq, web) = (self.ytf_cont.clone(), self.browse_gen(), self.yt_web.clone());
        self.ytf_more_busy = true;
        self.dirty.yt_feed = true;
        job(
            move || telespec_youtube::api::feed(&web, &which, &cont),
            move |a, r| {
                if seq != a.browse_gen() {
                    return;
                }
                a.ytf_more_busy = false;
                a.ytf_cont = r.continuation;
                if a.browse_kind == "ytlater" {
                    a.yt_wl.extend(r.items.iter().map(|x| x.video_id.clone()));
                }
                let seen: HashSet<String> = a.browse.iter().map(|x| x.video_id.clone()).collect();
                a.browse.extend(r.items.into_iter().filter(|x| !seen.contains(&x.video_id)));
                let seen_s: HashSet<String> = a.ytf_shorts.iter().map(|x| x.video_id.clone()).collect();
                a.ytf_shorts.extend(r.shorts.into_iter().filter(|x| !seen_s.contains(&x.video_id)));
                a.dirty.yt_feed = true;
                a.dirty.browse = true;
            },
            move |a, msg| {
                if seq == a.browse_gen() {
                    a.ytf_more_busy = false;
                    a.dirty.yt_feed = true;
                    a.toast(format!("YouTube: {msg}"));
                }
            },
        );
    }

    /// Lê (uma vez) a primeira página da "Assistir mais tarde", para os cartões já vierem marcados.
    fn yt_load_wl(&mut self) {
        if self.yt_wl_loaded || !self.yt_web.active() {
            return;
        }
        self.yt_wl_loaded = true;
        let web = self.yt_web.clone();
        job(
            move || telespec_youtube::api::feed(&web, "later", ""),
            |a, r| {
                a.yt_wl.extend(r.items.into_iter().map(|x| x.video_id));
                a.dirty.yt_feed = true;
            },
            |a, msg| {
                a.yt_wl_loaded = false;
                log::info!("Assistir mais tarde: {msg}");
            },
        );
    }

    /// Marca ou desmarca um vídeo para assistir mais tarde.
    pub fn yt_toggle_later(&mut self, video_id: &str) {
        if video_id.is_empty() {
            return;
        }
        if !self.yt_web.active() {
            self.toast("Importe a sessão do YouTube do navegador para usar o Assistir mais tarde.");
            return;
        }
        let vid = video_id.to_string();
        let add = !self.yt_wl.contains(&vid);
        if add {
            self.yt_wl.insert(vid.clone());
        } else {
            self.yt_wl.remove(&vid);
        }
        self.dirty.yt_feed = true;
        self.dirty.slots = [true; crate::app::MAX_STREAMS];
        let (web, v, v2, v3) = (self.yt_web.clone(), vid.clone(), vid.clone(), vid);
        job(
            move || web.watch_later(&v, add),
            move |a, ()| {
                if !add && a.browse_kind == "ytlater" {
                    a.browse.retain(|x| x.video_id != v2);
                    a.dirty.browse = true;
                }
                a.toast(if add { "Salvo em Assistir mais tarde ✓" } else { "Removido de Assistir mais tarde" });
            },
            move |a, msg| {
                if add {
                    a.yt_wl.remove(&v3);
                } else {
                    a.yt_wl.insert(v3);
                }
                a.dirty.yt_feed = true;
                a.dirty.slots = [true; crate::app::MAX_STREAMS];
                a.toast(format!("YouTube: {msg}"));
            },
        );
    }

    /// Busca por assunto dentro do canal aberto.
    pub fn yt_channel_search(&mut self, query: &str) {
        let query = query.trim();
        if self.ytc.login.is_empty() {
            return;
        }
        self.ytc_query = query.to_string();
        self.load_yt_channel_tab(if query.is_empty() { "videos" } else { "search" }, false);
    }

    /// Abre a página do canal do YouTube (aba Vídeos) e procura se ele está ao vivo.
    pub fn open_yt_channel(&mut self, info: &Item) {
        let cid = if !info.login.is_empty() { info.login.clone() } else { info.user_id.clone() };
        if cid.is_empty() {
            return;
        }
        self.ytc = Item {
            platform: "youtube".into(),
            login: cid.clone(),
            name: info.name.clone(),
            avatar: info.avatar.clone(),
            ..Default::default()
        };
        for k in ["handle", "stats", "banner"] {
            self.ytc.set_extra(k, "");
        }
        self.ytc_live = if info.live && !info.vod && !info.video_id.is_empty() { vec![info.clone()] } else { vec![] };
        self.ytc_tabs.clear();
        self.ytc_query.clear();
        self.yt_load_wl();
        self.ytc_gen_bump();
        let seq = self.ytc_gen();
        let tab_req = info.extra_str("tab");
        let tab = telespec_youtube::api::channel_tab(&tab_req).unwrap_or("videos").to_string();
        let first = tab == "videos";
        self.load_yt_channel_tab(&tab, first);
        let (name, avatar) = (self.ytc.name.clone(), self.ytc.avatar.clone());
        let cid2 = cid.clone();
        job(
            move || {
                use telespec_youtube::api as yt;
                let mut out = Vec::new();
                for vid in yt::streams_tab_live(&cid).unwrap_or_default().into_iter().take(3) {
                    let st = yt::video_status(&vid, false)?;
                    if st.live {
                        let ch = Item { login: cid.clone(), name: name.clone(), avatar: avatar.clone(), ..Default::default() };
                        out.push(yt::live_item(&ch, &vid, &st));
                    }
                }
                Ok(out)
            },
            move |a, items| {
                if seq == a.ytc_gen() && !items.is_empty() {
                    a.ytc_live = items;
                    a.dirty.yt_channel = true;
                }
            },
            move |_, msg| log::info!("lives do canal {cid2}: {msg}"),
        );
    }

    fn load_yt_channel_tab(&mut self, tab: &str, first: bool) {
        let cid = self.ytc.login.clone();
        self.ytc_tab = tab.into();
        self.ytc_cont.clear();
        self.ytc_more_busy = false;
        let title = if self.ytc.name.is_empty() { "Canal do YouTube".to_string() } else { self.ytc.name.clone() };
        self.start_browse(&title, "ytchannel");
        self.dirty.yt_channel = true;
        let seq = self.bump_browse();
        let tab = tab.to_string();
        let query = self.ytc_query.clone();
        job(
            move || {
                use telespec_youtube::api as yt;
                if tab == "search" {
                    return Ok((yt::channel_search(&cid, &query, "")?, tab));
                }
                let mut r = yt::channel_page(&cid, &tab, "")?;
                let mut shown = tab.clone();
                if first && r.items.is_empty() && tab == "videos" && !r.tabs.is_empty() {
                    // canal sem a aba Vídeos (só shorts ou só lives): mostra a primeira que tiver
                    let t0 = r.tabs[0].clone();
                    let mut r2 = yt::channel_page(&cid, &t0, "")?;
                    if !r2.items.is_empty() {
                        shown = t0;
                    }
                    if r2.channel.is_none() {
                        r2.channel = r.channel.take();
                    }
                    r = r2;
                }
                Ok((r, shown))
            },
            move |a, (r, shown)| {
                if seq != a.browse_gen() {
                    return;
                }
                let ch = r.channel.unwrap_or_default();
                if !ch.name.is_empty() {
                    a.ytc.name = ch.name.clone();
                }
                if !ch.avatar.is_empty() {
                    a.ytc.avatar = ch.avatar.clone();
                }
                for (k, v) in ch.extra.iter() {
                    if v.as_str().is_some_and(|s| !s.is_empty()) {
                        a.ytc.extra.insert(k.clone(), v.clone());
                    }
                }
                if shown != "search" {
                    a.ytc_tabs = r.tabs;
                }
                a.ytc_tab = shown;
                a.ytc_cont = r.continuation;
                if !a.ytc.name.is_empty() {
                    a.browse_title = a.ytc.name.clone();
                }
                a.dirty.yt_channel = true;
                let items = a.fill_channel(r.items);
                a.finish_browse(items);
            },
            move |a, msg| {
                if seq == a.browse_gen() {
                    a.loading = false;
                    a.dirty.browse = true;
                    a.set_error_pub(msg);
                }
            },
        );
    }

    /// Itens vindos da continuação não trazem nome/avatar do canal: completa com o cabeçalho.
    fn fill_channel(&self, items: Vec<Item>) -> Vec<Item> {
        let ch = &self.ytc;
        items
            .into_iter()
            .map(|mut x| {
                if x.login.is_empty() {
                    x.login = ch.login.clone();
                }
                x.user_id = x.login.clone();
                if x.name.is_empty() {
                    x.name = ch.name.clone();
                }
                if x.avatar.is_empty() {
                    x.avatar = ch.avatar.clone();
                }
                x
            })
            .collect()
    }

    pub fn set_yt_channel_tab(&mut self, tab: &str) {
        if !self.ytc.login.is_empty() && telespec_youtube::api::channel_tab(tab).is_some() {
            self.load_yt_channel_tab(tab, false);
        }
    }

    pub fn yt_channel_load_more(&mut self) {
        if self.ytc_cont.is_empty() || self.ytc_more_busy || self.browse_kind != "ytchannel" {
            return;
        }
        let (cid, cont, seq, tab) = (self.ytc.login.clone(), self.ytc_cont.clone(), self.browse_gen(), self.ytc_tab.clone());
        self.ytc_more_busy = true;
        self.dirty.yt_channel = true;
        let query = self.ytc_query.clone();
        job(
            move || {
                use telespec_youtube::api as yt;
                if tab == "search" { yt::channel_search(&cid, &query, &cont) } else { yt::channel_page(&cid, &tab, &cont) }
            },
            move |a, r| {
                if seq != a.browse_gen() {
                    return;
                }
                a.ytc_more_busy = false;
                a.ytc_cont = r.continuation;
                let seen: HashSet<String> = a.browse.iter().map(|x| x.video_id.clone()).collect();
                let more = a.fill_channel(r.items);
                a.browse.extend(more.into_iter().filter(|x| !seen.contains(&x.video_id)));
                a.dirty.yt_channel = true;
                a.dirty.browse = true;
            },
            move |a, msg| {
                if seq == a.browse_gen() {
                    a.ytc_more_busy = false;
                    a.dirty.yt_channel = true;
                    a.toast(format!("YouTube: {msg}"));
                }
            },
        );
    }

    /// Gostei / Não gostei no vídeo da vaga (rating: "like", "dislike" ou "none").
    pub fn yt_rate(&mut self, index: usize, rating: &str) {
        if index >= MAX_STREAMS {
            return;
        }
        let sl = &self.slots[index];
        let vid = if sl.info.video_id.is_empty() {
            sl.yt.as_ref().map(|y| y.video_id.clone()).unwrap_or_default()
        } else {
            sl.info.video_id.clone()
        };
        if sl.platform() != "youtube" || vid.is_empty() || !["like", "dislike", "none"].contains(&rating) {
            return;
        }
        if !self.yt_account() {
            self.toast("Conecte a conta do YouTube para avaliar vídeos (menu do avatar → YouTube).");
            return;
        }
        let web = self.yt_web.active();
        let old = sl.info.extra_str("rating");
        let seq = sl.seq;
        let s = &mut self.slots[index];
        s.info.set_extra("rating", rating);
        s.info.set_extra("ratingBusy", true); // já mostra; desfaz se falhar
        self.dirty.slots[index] = true;
        let (yw, ya, r) = (self.yt_web.clone(), self.yt_auth.clone(), rating.to_string());
        job(
            move || {
                if web {
                    yw.rate(&vid, &r)?;
                    return Ok(telespec_youtube::api::video_info(&vid, Some(&yw)).map(|i| i.likes).unwrap_or_default());
                }
                ya.rate(&vid, &r)?;
                Ok(String::new())
            },
            move |a, likes| {
                let s = &mut a.slots[index];
                if seq != s.seq {
                    return;
                }
                s.info.set_extra("ratingBusy", false);
                if !likes.is_empty() {
                    s.info.set_extra("likes", likes);
                }
                a.dirty.slots[index] = true;
            },
            move |a, msg| {
                let s = &mut a.slots[index];
                if seq == s.seq {
                    s.info.set_extra("rating", old);
                    s.info.set_extra("ratingBusy", false);
                    a.dirty.slots[index] = true;
                }
                a.toast(format!("YouTube: {msg}"));
            },
        );
    }

    /// Salva o app do usuário (se mudou) e abre o navegador para autorizar.
    pub fn yt_login(&mut self, client_id: &str, client_secret: &str) {
        if self.yt_busy {
            return;
        }
        let (cid, sec) = (client_id.trim(), client_secret.trim());
        let cur = self.yt_auth.client_id();
        if !cid.is_empty() && (!sec.is_empty() || cid != cur) {
            let s = if sec.is_empty() { self.yt_auth.client_secret() } else { sec.to_string() };
            self.yt_auth.set_app(cid, &s);
        }
        self.yt_busy = true;
        self.yt_cancel.store(false, Ordering::SeqCst);
        self.yt_status = "Confirme no navegador que abriu…".into();
        self.dirty.yt = true;
        let (auth, cancel) = (self.yt_auth.clone(), self.yt_cancel.clone());
        job(
            move || {
                auth.login(&|| cancel.load(Ordering::SeqCst), Some(&|url: &str| {
                    let u = url.to_string();
                    telespec_core::util::ui(move || open_url(&u));
                }))
            },
            |a, user| {
                a.yt_busy = false;
                a.yt_status = format!("Conectado como {}", user.name);
                a.dirty.yt = true;
                a.yt_chat.auth_changed();
                a.yt_subs_at_reset(); // relê as inscrições pela conta
                a.refresh_followed();
            },
            |a, msg| {
                a.yt_busy = false;
                a.yt_status = cap(&msg);
                a.dirty.yt = true;
            },
        );
    }

    pub fn yt_cancel_login(&self) {
        self.yt_cancel.store(true, Ordering::SeqCst);
    }

    pub fn yt_logout(&mut self) {
        let tok = self.yt_auth.refresh_token();
        self.yt_auth.logout(false);
        if !tok.is_empty() {
            let auth = self.yt_auth.clone();
            std::thread::spawn(move || auth.revoke(&tok));
        }
        self.yt_status = "Você saiu da conta do Google no TeleSpec".into();
        self.yt_subs_at_reset();
        self.dirty.yt = true;
        self.yt_chat.auth_changed();
        self.refresh_followed();
    }

    pub fn yt_forget_app(&mut self) {
        self.yt_auth.set_app("", "");
        self.yt_status.clear();
        self.dirty.yt = true;
        self.yt_chat.auth_changed();
    }

    pub fn yt_clear_web(&mut self) {
        self.yt_wl.clear();
        self.yt_wl_loaded = false;
        self.yt_web.clear();
        self.yt_accounts.clear();
        self.yt_web_status = "Removida: a sessão do navegador não é mais usada".into();
        self.yt_subs_at_reset();
        self.dirty.yt = true;
        self.yt_chat.auth_changed();
        self.refresh_followed();
    }

    /// Valida a sessão do youtube.com (nova, vinda do navegador, ou a salva).
    pub fn yt_check_web(&mut self, cookies: Option<BTreeMap<String, String>>, quiet: bool) {
        let old = self.yt_web.cookies();
        let is_new = cookies.is_some();
        if let Some(c) = cookies {
            self.yt_web.set_cookies_unsaved(c); // só salva se a validação passar
        }
        self.yt_web_status = "Verificando…".into();
        self.dirty.yt = true;
        let web = self.yt_web.clone();
        job(
            move || web.check(),
            move |a, user| {
                let c = a.yt_web.cookies();
                a.yt_web.set_cookies(&c, Some(user.clone()));
                a.yt_web_status = format!("Ativa: conectado como {}", user.name);
                a.dirty.yt = true;
                a.yt_chat.auth_changed();
                a.yt_subs_at_reset();
                if !quiet {
                    a.yt_load_channels();
                    a.import_toast(format!("YouTube: conectado como {} ✓", user.name));
                }
                a.refresh_followed();
            },
            move |a, msg| {
                if is_new {
                    a.yt_web.set_cookies_unsaved(old); // a nova não serviu: volta para a anterior
                }
                a.yt_web_status = cap(&msg);
                a.dirty.yt = true;
                if !quiet {
                    a.import_toast(format!("YouTube: {msg}"));
                }
            },
        );
    }

    /// Inscrever-se / cancelar a inscrição no canal, de dentro do TeleSpec.
    pub fn yt_toggle_subscribe(&mut self, info: &Item) {
        let cid = info.login.clone();
        if platform_of(info) != "youtube" || cid.is_empty() {
            return;
        }
        let key = info.key();
        if self.yt_pending.contains(&key) {
            return;
        }
        if !self.yt_account() {
            self.toast("Conecte a conta do YouTube para se inscrever (menu do avatar → YouTube).");
            return;
        }
        let subscribed = self.yt_sub_keys.contains(&key);
        let oauth = self.yt_auth.logged_in();
        let sub_id = self.yt_subs.iter().find(|c| c.login == cid).map(|c| c.extra_str("subId")).unwrap_or_default();
        let name = if info.name.is_empty() { cid.clone() } else { info.name.clone() };
        self.yt_pending.insert(key.clone());
        self.dirty.yt = true;
        let (ya, yw) = (self.yt_auth.clone(), self.yt_web.clone());
        let cid2 = cid.clone();
        let avatar = info.avatar.clone();
        let key2 = key.clone();
        job(
            move || {
                if subscribed {
                    if oauth {
                        let mut sid = sub_id;
                        if sid.is_empty() {
                            sid = ya
                                .subscriptions()?
                                .into_iter()
                                .find(|c| c.login == cid2)
                                .map(|c| c.extra_str("subId"))
                                .unwrap_or_default();
                        }
                        if !sid.is_empty() {
                            ya.unsubscribe(&sid)?;
                        }
                    } else {
                        yw.unsubscribe(&cid2)?;
                    }
                    return Ok(String::new());
                }
                if oauth { ya.subscribe(&cid2) } else { yw.subscribe(&cid2).map(|_| String::new()) }
            },
            move |a, new_sub_id| {
                a.yt_pending.remove(&key);
                if subscribed {
                    a.yt_subs.retain(|c| c.login != cid);
                    a.yt_sub_keys.remove(&key);
                    a.toast(format!("Inscrição em {name} cancelada"));
                } else {
                    let mut it = Item { platform: "youtube".into(), login: cid.clone(), name: name.clone(), avatar, ..Default::default() };
                    it.set_extra("subId", new_sub_id);
                    a.yt_subs.push(it);
                    a.yt_sub_keys.insert(key.clone());
                    a.toast(format!("Inscrito em {name} ✓"));
                }
                a.dirty.yt = true;
                a.dirty.followed = true;
                a.refresh_followed();
            },
            move |a, msg| {
                a.yt_pending.remove(&key2);
                a.dirty.yt = true;
                a.toast(format!("YouTube: {msg}"));
            },
        );
    }

    pub fn favorite_keys(&self) -> Vec<String> {
        PLATFORMS
            .iter()
            .flat_map(|p| self.cfg.favorites(p).into_iter().map(move |f| format!("{p}:{}", f.get("login").and_then(|v| v.as_str()).unwrap_or(""))))
            .collect()
    }

    /// Canais que a conta já segue (esconde o botão "Seguir na …").
    pub fn account_follow_keys(&self) -> Vec<String> {
        let mut v: Vec<String> = self.twitch_follow_keys.union(&self.yt_sub_keys).cloned().collect();
        v.sort();
        v
    }

    // ================================================================ seguidos
    /// Seguidos da Twitch + favoritos/seguidos da Kick + inscrições do YouTube, ao vivo primeiro.
    pub fn refresh_followed(&mut self) {
        if self.is_refreshing() {
            self.set_refresh_again();
            return;
        }
        let twitch = self.logged_in();
        let favs: Vec<Item> = self.cfg.favorites("kick").iter().map(|f| fav_item("kick", f)).collect();
        let tfavs: Vec<Item> = self.cfg.favorites("twitch").iter().map(|f| fav_item("twitch", f)).collect();
        let yfavs: Vec<Item> = self.cfg.favorites("youtube").iter().map(|f| fav_item("youtube", f)).collect();
        let web = self.kick_web.clone();
        let yt = self.yt_account();
        if !twitch && favs.is_empty() && web.is_empty() && !yt && yfavs.is_empty() {
            self.followed_live.clear();
            self.followed_offline.clear();
            self.twitch_follow_keys.clear();
            self.yt_sub_keys.clear();
            self.dirty.followed = true;
            return;
        }
        let api = self.api.clone();
        let ytsrc = YtSubsSource::capture(self);
        self.set_refreshing(true);
        job(
            move || {
                let (mut live, mut offline) = if twitch { twitch_followed(api.as_deref().unwrap())? } else { (vec![], vec![]) };
                let mut follow_keys: HashSet<String> =
                    live.iter().chain(offline.iter()).map(|x| format!("twitch:{}", x.login.to_lowercase())).collect();
                if twitch && !tfavs.is_empty() {
                    // favoritos locais da Twitch que a conta não segue
                    let rest: Vec<Item> = tfavs.into_iter().filter(|f| !follow_keys.contains(&format!("twitch:{}", f.login))).collect();
                    match twitch_favorites(api.as_deref().unwrap(), &rest) {
                        Ok((fl, fo)) => {
                            live.extend(fl);
                            offline.extend(fo);
                        }
                        Err(e) => log::info!("favoritos da Twitch: {e}"),
                    }
                }
                let mut chans = favs;
                if !web.is_empty() {
                    // seguidos de verdade (sessão do navegador) + favoritos locais
                    match telespec_kick::api::followed(&web) {
                        Ok(kf) => {
                            let known: HashSet<String> = chans.iter().map(|f| f.login.clone()).collect();
                            follow_keys.extend(kf.iter().map(|c| format!("kick:{}", c.login.to_lowercase())));
                            chans.extend(kf.into_iter().filter(|c| !known.contains(&c.login)));
                        }
                        Err(e) => {
                            log::info!("seguidos da Kick: {e}");
                            telespec_core::util::ui(move || {
                                with_app(|a| {
                                    a.kick_web_status = cap(&e);
                                    a.dirty.kick = true;
                                });
                            });
                        }
                    }
                }
                let (klive, koff, kick_updates) = kick_favorites(&chans);
                let (ylive, yoff, ykeys, ysubs) = youtube_followed(yt, &yfavs, ytsrc);
                live.extend(klive);
                live.extend(ylive);
                offline.extend(koff);
                offline.extend(yoff);
                live.sort_by_key(|x| -x.viewers);
                offline.sort_by_key(|x| x.name.to_lowercase());
                Ok((live, offline, follow_keys, ykeys, ysubs, kick_updates))
            },
            |a, (live, offline, keys, ykeys, ysubs, kick_updates)| {
                a.followed_live = live;
                a.followed_offline = offline;
                a.twitch_follow_keys = keys;
                if let Some(k) = ykeys {
                    a.yt_sub_keys = k;
                }
                a.apply_yt_subs(ysubs);
                a.apply_kick_fav_updates(kick_updates);
                a.dirty.followed = true;
                if a.browse_kind == "followed" {
                    a.browse = a.live_of_platform();
                    a.loading = false;
                    a.dirty.browse = true;
                }
                a.refresh_finished();
            },
            |a, msg| {
                log::info!("atualizar seguidos: {msg}");
                if a.browse_kind == "followed" && a.loading {
                    a.loading = false;
                    a.dirty.browse = true;
                }
                a.refresh_finished();
            },
        );
    }

    fn refresh_finished(&mut self) {
        self.set_refreshing(false);
        if self.take_refresh_again() {
            self.refresh_followed();
        }
    }

    /// Guarda nome/avatar atualizados dos favoritos da Kick e do YouTube.
    fn apply_kick_fav_updates(&mut self, upd: Vec<(String, String, String, String)>) {
        let mut changed = false;
        for (plat, login, name, avatar) in upd {
            let mut favs = self.cfg.favorites(&plat);
            for f in favs.iter_mut() {
                if f.get("login").and_then(|v| v.as_str()) == Some(&login) {
                    let cur_a = f.get("avatar").and_then(|v| v.as_str()).unwrap_or("").to_string();
                    let cur_n = f.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
                    if !avatar.is_empty() && (avatar != cur_a || (!name.is_empty() && name != cur_n)) {
                        f.insert("avatar".into(), json!(avatar));
                        if !name.is_empty() {
                            f.insert("name".into(), json!(name));
                        }
                        changed = true;
                    }
                }
            }
            self.cfg.set_favorites(&plat, favs);
        }
        if changed {
            self.cfg.save();
        }
    }

    /// Favoritos locais: aparecem em Seguidos junto com quem a conta segue.
    pub fn toggle_favorite(&mut self, info: &Item) {
        if info.login.is_empty() {
            return;
        }
        let plat = platform_of(info);
        let login = if plat == "youtube" { info.login.clone() } else { info.login.to_lowercase() };
        if plat == "twitch" && self.twitch_follow_keys.contains(&format!("twitch:{login}")) {
            return; // já seguido pela conta da Twitch
        }
        if plat == "youtube" && self.yt_sub_keys.contains(&info.key()) {
            return; // já inscrito pela conta do YouTube
        }
        let mut favs = self.cfg.favorites(plat);
        if favs.iter().any(|f| f.get("login").and_then(|v| v.as_str()) == Some(&login)) {
            favs.retain(|f| f.get("login").and_then(|v| v.as_str()) != Some(&login));
        } else {
            let mut m = serde_json::Map::new();
            m.insert("login".into(), json!(login));
            m.insert("name".into(), json!(if info.name.is_empty() { login.clone() } else { info.name.clone() }));
            m.insert("avatar".into(), json!(info.avatar));
            favs.push(m);
        }
        self.cfg.set_favorites(plat, favs);
        self.cfg.save();
        self.dirty.favorites = true;
        self.refresh_followed();
    }

    /// Seguir um canal: abre a página no navegador padrão, onde a pessoa clica em Seguir.
    pub fn follow_on_site(&self, info: &Item) {
        if info.login.is_empty() {
            return;
        }
        match platform_of(info) {
            "youtube" => open_url(&format!("https://www.youtube.com/channel/{}", info.login)),
            "kick" => open_url(&format!("https://kick.com/{}", info.login.to_lowercase())),
            _ => open_url(&format!("https://www.twitch.tv/{}", info.login.to_lowercase())),
        }
    }

    pub fn login_on_site(&self, plat: &str) {
        open_url(match plat {
            "kick" => "https://kick.com/",
            "youtube" => "https://www.youtube.com/",
            _ => "https://www.twitch.tv/login",
        });
    }

    /// Importa a sessão logada do navegador PADRÃO (Twitch: anúncios; Kick: seguidos; YouTube: conta).
    pub fn import_browser_sessions(&mut self) {
        self.import_status("Importando a sessão do navegador…");
        job(
            telespec_system::cookies::read_default_browser_sessions,
            |a, s| {
                if s.twitch.is_empty() && s.kick.is_empty() && s.youtube.is_empty() {
                    a.import_status(
                        "Não achei sessão logada no navegador padrão. Abra a Twitch, a Kick ou o YouTube nele, faça login e tente de novo.",
                    );
                    return;
                }
                a.apply_sessions(s);
            },
            |a, msg| a.import_status(&cap(&msg)),
        );
    }

    fn import_status(&mut self, msg: &str) {
        self.kick_web_status = msg.into();
        self.web_status = msg.into();
        self.dirty.kick = true;
        self.dirty.web_token = true;
        self.toast(msg);
    }

    fn apply_sessions(&mut self, s: telespec_system::cookies::Sessions) {
        let mut found = vec![];
        if !s.twitch.is_empty() {
            found.push("twitch");
        }
        if !s.kick.is_empty() {
            found.push("kick");
        }
        if !s.youtube.is_empty() {
            found.push("youtube");
        }
        log::info!("sessões lidas do navegador: {}", found.join(", "));
        let (tw, kk) = (s.twitch, s.kick);
        let yt: BTreeMap<String, String> = s.youtube.into_iter().collect();
        let yt_new = !yt.is_empty() && yt != self.yt_web.cookies();
        let tw_new = !tw.is_empty() && tw != telespec_core::config::load_web_token();
        let kk_new = !kk.is_empty() && kk != self.kick_web;
        self.import_pending = tw_new as i32 + kk_new as i32 + yt_new as i32;
        self.toast("Sessão encontrada. Validando…");
        if yt_new {
            self.yt_check_web(Some(yt.clone()), false);
        } else if !yt.is_empty() {
            self.toast("A sessão do YouTube já estava ativa.");
        }
        if tw_new {
            self.check_web_token(tw.clone(), true); // anúncios: pede o vídeo como o navegador logado
        } else if !tw.is_empty() {
            self.toast("A sessão da Twitch já estava ativa.");
        }
        if kk_new {
            self.set_kick_web_token(&kk); // valida pela lista de seguidos e atualiza
        } else if !kk.is_empty() {
            self.toast("A sessão da Kick já estava ativa.");
            self.refresh_followed();
        } else if tw.is_empty() {
            self.refresh_followed();
        }
        if self.import_pending == 0 && (!tw.is_empty() || !kk.is_empty() || !yt.is_empty()) {
            self.toast("Tudo já estava atualizado.");
        }
    }

    /// Resultado de uma validação por toast, só se veio da importação pelo menu.
    pub fn import_toast(&mut self, msg: String) {
        if self.import_pending > 0 {
            self.import_pending -= 1;
            self.toast(msg);
        }
    }

    // ================================================================ navegação
    pub fn start_browse(&mut self, title: &str, kind: &str) {
        self.browse_title = title.into();
        self.browse_kind = kind.into();
        self.browse.clear();
        self.loading = true;
        self.error.clear();
        self.dirty.error = true;
        self.dirty.browse = true;
    }

    pub fn finish_browse(&mut self, items: Vec<Item>) {
        self.browse = items;
        self.loading = false;
        self.dirty.browse = true;
    }

    pub fn load_followed_page(&mut self) {
        self.error.clear();
        self.dirty.error = true;
        self.bump_browse(); // descarta buscas pendentes
        self.browse_title = match self.platform.as_str() {
            "twitch" => "Seguindo — ao vivo",
            "youtube" => "Inscrições — ao vivo",
            _ => "Favoritos — ao vivo",
        }
        .into();
        self.browse_kind = "followed".into();
        self.browse = self.live_of_platform();
        // seguidos ainda chegando (ex.: logo ao abrir): "carregando" em vez de "ninguém ao vivo"
        self.loading = self.browse.is_empty() && self.is_refreshing();
        self.dirty.browse = true;
    }

    pub fn live_of_platform(&self) -> Vec<Item> {
        self.followed_live.iter().filter(|x| platform_of(x) == self.platform).cloned().collect()
    }

    /// Roda a busca da página e ignora respostas de uma página que já foi trocada.
    fn browse_job(&mut self, work: impl FnOnce() -> telespec_core::Res<Vec<Item>> + Send + 'static) {
        let seq = self.bump_browse();
        job(
            work,
            move |a, items| {
                if seq == a.browse_gen() {
                    a.finish_browse(items);
                }
            },
            move |a, msg| {
                if seq == a.browse_gen() {
                    a.set_error_pub(msg);
                }
            },
        );
    }

    fn need_twitch(&mut self, msg: &str) {
        self.bump_browse();
        self.finish_browse(vec![]);
        self.set_error_pub(msg.into());
    }

    pub fn load_top_streams(&mut self, game_id: String, game_name: String) {
        self.browse_game = (game_id.clone(), game_name.clone());
        let lang = self.language.clone();
        let title = if game_name.is_empty() { "Em alta agora".to_string() } else { game_name };
        self.start_browse(&title, "streams");
        match self.platform.as_str() {
            "youtube" => {
                let q = game_id.strip_prefix("q:").unwrap_or("").to_string();
                self.browse_job(move || telespec_youtube::api::top_streams(&q, &lang));
            }
            "kick" => self.browse_job(move || telespec_kick::api::top_streams(&game_id, &lang)),
            _ => {
                if !self.logged_in() {
                    self.need_twitch("Entre com sua conta da Twitch para navegar pela Twitch (menu do canto superior).");
                    return;
                }
                let api = self.api.clone().unwrap();
                self.browse_job(move || Ok(api.top_streams(&game_id, &lang)?.iter().map(|s| helix_stream(s, None)).collect()));
            }
        }
    }

    /// Filtra as lives por idioma (Twitch e Kick). Recarrega a página de streams atual.
    pub fn set_browse_language(&mut self, code: &str) {
        if code == self.language {
            return;
        }
        self.language = code.into();
        self.cfg.set("browse_language", json!(code));
        self.cfg.save();
        self.dirty.language = true;
        if self.browse_kind == "streams" {
            let (g, n) = self.browse_game.clone();
            self.load_top_streams(g, n);
        }
    }

    pub fn load_categories(&mut self) {
        self.start_browse("Categorias", "categories");
        match self.platform.as_str() {
            "youtube" => {
                let lang = self.language.clone();
                self.browse_job(move || Ok(telespec_youtube::api::categories(&lang)));
            }
            "kick" => self.browse_job(telespec_kick::api::categories),
            _ => {
                if !self.logged_in() {
                    self.need_twitch("Entre com sua conta da Twitch para navegar pela Twitch (menu do canto superior).");
                    return;
                }
                let api = self.api.clone().unwrap();
                self.browse_job(move || {
                    Ok(api
                        .top_games()?
                        .iter()
                        .map(|g| Item {
                            platform: "twitch".into(),
                            kind: "category".into(),
                            id: g["id"].as_str().unwrap_or_default().into(),
                            name: g["name"].as_str().unwrap_or_default().into(),
                            art: g["box_art_url"].as_str().unwrap_or_default().replace("{width}", "188").replace("{height}", "250"),
                            ..Default::default()
                        })
                        .collect())
                });
            }
        }
    }

    pub fn search(&mut self, query: &str) {
        let query = query.trim().to_string();
        if query.is_empty() {
            return;
        }
        self.start_browse(&format!("Busca: “{query}”"), "search");
        match self.platform.as_str() {
            "youtube" => self.search_youtube(query),
            "kick" => self.browse_job(move || {
                let r = telespec_kick::api::search(&query)?;
                let mut out: Vec<Item> = r.categories.into_iter().take(8).collect();
                let mut ch = r.channels;
                ch.sort_by_key(|c| !c.live);
                out.extend(ch);
                Ok(out)
            }),
            _ => {
                if !self.logged_in() {
                    self.need_twitch("Entre com sua conta da Twitch para buscar na Twitch, ou troque para a Kick.");
                    return;
                }
                let api = self.api.clone().unwrap();
                self.browse_job(move || {
                    let chans = api.search_channels(&query)?;
                    let cats = api.search_categories(&query)?;
                    let mut items: Vec<Item> = cats
                        .iter()
                        .take(8)
                        .map(|c| Item {
                            kind: "category".into(),
                            platform: "twitch".into(),
                            id: c["id"].as_str().unwrap_or_default().into(),
                            name: c["name"].as_str().unwrap_or_default().into(),
                            art: c["box_art_url"].as_str().unwrap_or_default().replace("52x72", "188x250"),
                            ..Default::default()
                        })
                        .collect();
                    let mut cs: Vec<Item> = chans.iter().map(helix_channel).collect();
                    cs.sort_by_key(|c| !c.live);
                    items.extend(cs);
                    Ok(items)
                });
            }
        }
    }

    fn search_youtube(&mut self, query: String) {
        self.yt_load_wl();
        use telespec_youtube::api as yt;
        let lang = self.language.clone();
        let vid = yt::video_id_from(&query);
        let is_channel = vid.is_empty()
            && (query.starts_with('@')
                || regex::Regex::new(r"(youtube\.com|youtu\.be)/").unwrap().is_match(&query)
                || regex::Regex::new(r"^UC[\w-]{22}$").unwrap().is_match(&query));
        if is_channel {
            // @canal ou link do canal: abre direto a página dele
            let tab = regex::Regex::new(r"/(videos|shorts|streams)/?(?:[?#]|$)")
                .unwrap()
                .captures(&query)
                .map(|c| c[1].to_string())
                .unwrap_or_default();
            let q = query.clone();
            job(
                move || {
                    let mut cid = yt::resolve_channel(&q)?;
                    if cid.is_empty() {
                        // handle que o YouTube não resolve: o 1º canal da busca
                        cid = yt::search(q.trim_start_matches('@'), &lang)?.channels.first().map(|c| c.login.clone()).unwrap_or_default();
                    }
                    if cid.is_empty() {
                        return Err(format!("nenhum canal encontrado para “{q}”"));
                    }
                    Ok(cid)
                },
                move |a, cid| {
                    let mut it = Item { login: cid, ..Default::default() };
                    it.set_extra("tab", tab);
                    a.open_yt_channel(&it);
                },
                |a, msg| a.set_error_pub(msg),
            );
            return;
        }
        self.browse_job(move || {
            if !vid.is_empty() {
                // link de vídeo/short/live: mostra o próprio vídeo
                let st = yt::video_status(&vid, true)?;
                return Ok(vec![Item {
                    kind: "video".into(),
                    platform: "youtube".into(),
                    login: st.channel_id.clone(),
                    user_id: st.channel_id.clone(),
                    name: st.name.clone(),
                    video_id: vid.clone(),
                    title: st.title.clone(),
                    thumb: format!("https://i.ytimg.com/vi/{vid}/hqdefault.jpg"),
                    live: st.live,
                    vod: !st.live,
                    short: query.contains("/shorts/"),
                    viewers: st.viewers,
                    ..Default::default()
                }]);
            }
            let r = yt::search(&query, &lang)?;
            // lives primeiro (o que dá para assistir agora), depois os canais e os vídeos
            let mut out = r.lives;
            let mut ch = r.channels;
            ch.sort_by_key(|c| !c.live);
            out.extend(ch);
            out.extend(r.videos);
            Ok(out)
        });
    }

    // ================================================================ multistream
    fn index_of(&self, info: &Item) -> Option<usize> {
        let key = info.slot_key();
        self.order.iter().copied().find(|&i| self.slots[i].key() == key)
    }

    /// O canal do YouTube já está aberto na vaga, mas o clique foi em OUTRA live dele.
    fn other_live(&self, i: usize, info: &Item) -> bool {
        if platform_of(info) != "youtube" || info.vod {
            return false;
        }
        !info.video_id.is_empty() && info.video_id != self.slots[i].info.video_id
    }

    /// Clique num canal: se já está aberto, seleciona; senão troca a live selecionada.
    pub fn play(&mut self, info: &Item) {
        if info.login.is_empty() {
            return;
        }
        if let Some(i) = self.index_of(info) {
            self.set_focus(i);
            if self.other_live(i, info) {
                self.slot_open(i, info);
            }
            return;
        }
        if self.order.is_empty() {
            self.add_stream(info);
            return;
        }
        let f = self.focus;
        self.slot_open(f, info);
    }

    /// Adiciona uma live à multistream (até MAX_STREAMS).
    pub fn add_stream(&mut self, info: &Item) {
        if info.login.is_empty() {
            return;
        }
        if let Some(i) = self.index_of(info) {
            self.set_focus(i);
            if self.other_live(i, info) {
                self.slot_open(i, info);
            }
            return;
        }
        if self.order.len() >= MAX_STREAMS {
            return;
        }
        // prefere uma vaga que já tem player criado
        let free: Vec<usize> = (0..MAX_STREAMS).filter(|&i| !self.slots[i].active() && !self.order.contains(&i)).collect();
        let Some(&idx) = free.iter().find(|&&i| self.slots[i].used).or(free.first()) else { return };
        self.order.push(idx);
        let first = self.order.len() == 1;
        if first {
            self.focus = idx;
            self.chat_idx = idx;
        }
        self.slot_open(idx, info);
        self.dirty.streams = true;
        if first {
            self.dirty.focus = true;
        }
    }

    pub fn remove_stream(&mut self, i: usize) {
        if !self.order.contains(&i) {
            return;
        }
        self.order.retain(|&x| x != i);
        self.slot_close(i, true);
        if self.order.is_empty() {
            self.dirty.streams = true;
            self.dirty.stop_requested = true;
            return;
        }
        if self.focus == i {
            self.focus = self.order[0];
        }
        if self.chat_idx == i {
            self.chat_idx = self.focus;
        }
        self.dirty.streams = true;
        self.dirty.focus = true;
    }

    pub fn set_focus(&mut self, i: usize) {
        if self.order.contains(&i) && i != self.focus {
            self.focus = i;
            self.dirty.focus = true;
        }
    }

    pub fn set_chat_index(&mut self, i: usize) {
        if self.order.contains(&i) && i != self.chat_idx {
            self.chat_idx = i;
            self.dirty.focus = true;
        }
    }

    // ================================================================ raids / hosts
    /// O canal da sala `room` mandou o público para outro (raid da Twitch, host da Kick,
    /// redirecionamento do YouTube): cada vaga com esse canal passa a tocar o destino, como o site.
    /// Twitch/Kick informam o login/slug (`target`); o YouTube só o vídeo (`video_id`).
    pub fn follow_raid(&mut self, platform: &str, room: &str, target: &str, name: &str, video_id: &str) {
        let slots: Vec<usize> = self
            .order
            .iter()
            .copied()
            .filter(|&i| {
                let s = &self.slots[i];
                s.platform() == platform && !s.info.vod && s.chat_login().eq_ignore_ascii_case(room)
            })
            .collect();
        if slots.is_empty() {
            return;
        }
        if platform == "youtube" {
            if video_id.is_empty() {
                return;
            }
            // o redirecionamento só traz o vídeo: o canal (id da vaga) vem do estado dele
            let seqs: Vec<(usize, u64)> = slots.iter().map(|&i| (i, self.slots[i].seq)).collect();
            let (vid, name) = (video_id.to_string(), name.to_string());
            job(
                move || telespec_youtube::api::video_status(&vid, true).map(|st| (vid, st)),
                move |a, (vid, st)| {
                    if st.channel_id.is_empty() {
                        return;
                    }
                    let mut it = Item {
                        platform: "youtube".into(),
                        login: st.channel_id.clone(),
                        video_id: vid,
                        name: if st.name.is_empty() { name } else { st.name.clone() },
                        title: st.title.clone(),
                        viewers: st.viewers,
                        live: true,
                        ..Default::default()
                    };
                    if it.name.is_empty() {
                        it.name = it.login.clone();
                    }
                    // só as vagas que ainda estão na mesma live
                    let still: Vec<usize> = seqs.iter().filter(|(i, s)| a.slots[*i].seq == *s).map(|(i, _)| *i).collect();
                    a.raid_to(still, &it);
                },
                |_, e| log::info!("redirecionamento do YouTube: {e}"),
            );
            return;
        }
        if target.is_empty() {
            return;
        }
        let it = Item {
            platform: platform.into(),
            login: target.to_lowercase(),
            name: if name.is_empty() { target.to_string() } else { name.to_string() },
            ..Default::default()
        };
        self.raid_to(slots, &it);
    }

    /// Troca as vagas `slots` para o canal `to` (ou, se ele já estiver aberto noutra vaga, fecha
    /// estas e seleciona aquela).
    fn raid_to(&mut self, slots: Vec<usize>, to: &Item) {
        for i in slots {
            if !self.order.contains(&i) {
                continue;
            }
            let from = if self.slots[i].info.name.is_empty() { self.slots[i].login().to_string() } else { self.slots[i].info.name.clone() };
            if let Some(j) = self.index_of(to) {
                if j != i {
                    self.toast(format!("{from} mandou o público para {}, que já está aberto", to.name));
                    let focused = self.focus == i;
                    self.remove_stream(i);
                    if focused {
                        self.set_focus(j);
                    }
                }
                continue;
            }
            self.toast(format!("{from} mandou o público para {}: seguindo", to.name));
            self.slot_open(i, to);
        }
    }

    pub fn multi_layout(&self) -> String {
        let l = self.cfg.str("multi_layout");
        if l.is_empty() { "grid".into() } else { l }
    }

    pub fn set_multi_layout(&mut self, mode: &str) {
        self.cfg.set("multi_layout", json!(mode));
        self.cfg.save();
        self.dirty.streams = true;
    }

    pub fn stop(&mut self) {
        for i in self.order.clone() {
            self.order.retain(|&x| x != i);
            self.slot_close(i, true);
        }
        self.chat.leave();
        self.kick_chat.leave();
        self.yt_chat.leave();
        self.dirty.streams = true;
        self.dirty.stop_requested = true;
    }

    /// Busca de canais para o seletor da multistream (qualquer canal, seguido ou não).
    pub fn picker_search(&mut self, query: &str) {
        let query = query.trim().trim_start_matches('@').to_string();
        let seq = self.picker_gen_bump();
        if query.is_empty() {
            self.picker.clear();
            self.picker_busy = false;
            self.dirty.picker = true;
            return;
        }
        self.picker_busy = true;
        self.dirty.picker = true;
        let api = if self.logged_in() { self.api.clone() } else { None };
        job(
            move || {
                let q2 = query.clone();
                let kick = std::thread::spawn(move || telespec_kick::api::search(&q2).map(|r| r.channels).unwrap_or_else(|e| {
                    log::info!("busca na Kick: {e}");
                    vec![]
                }));
                let q3 = query.clone();
                let ytj = std::thread::spawn(move || match telespec_youtube::api::search(&q3, "") {
                    Ok(r) => {
                        let mut v: Vec<Item> = r.channels.into_iter().filter(|c| c.live).collect();
                        v.extend(r.lives);
                        v
                    }
                    Err(e) => {
                        log::info!("busca no YouTube: {e}");
                        vec![]
                    }
                });
                let mut items = match api {
                    Some(api) => picker_twitch(&api, &query).unwrap_or_default(),
                    None => vec![],
                };
                items.extend(kick.join().unwrap_or_default());
                items.extend(ytj.join().unwrap_or_default());
                let q = query.to_lowercase();
                // nome exato primeiro, depois quem está ao vivo
                items.sort_by_key(|c| (c.login.to_lowercase() != q && c.name.to_lowercase() != q, !c.live));
                Ok(items)
            },
            move |a, items| {
                if seq == a.picker_gen_now() {
                    a.picker = items;
                    a.picker_busy = false;
                    a.dirty.picker = true;
                }
            },
            move |a, _| {
                if seq == a.picker_gen_now() {
                    a.picker.clear();
                    a.picker_busy = false;
                    a.dirty.picker = true;
                }
            },
        );
    }

    pub fn save_volume(&mut self, v: i64) {
        self.cfg.set("volume", json!(v));
        self.cfg.save();
    }

    pub fn save_chat_visible(&mut self, v: bool) {
        self.cfg.set("chat_visible", json!(v));
        self.cfg.save();
    }

    pub fn shutdown(&mut self) {
        self.proxy.shutdown();
        self.ytbridge.shutdown();
    }

    fn yt_subs_at_reset(&mut self) {
        self.set_yt_subs_at(0.0);
    }
}

/// Canal da busca da Helix -> Item.
fn helix_channel(c: &Value) -> Item {
    let s = |k: &str| c[k].as_str().unwrap_or_default().to_string();
    Item {
        kind: "channel".into(),
        platform: "twitch".into(),
        login: s("broadcaster_login"),
        name: s("display_name"),
        title: s("title"),
        game: s("game_name"),
        avatar: s("thumbnail_url"),
        live: c["is_live"].as_bool().unwrap_or(false),
        ..Default::default()
    }
}

fn picker_twitch(api: &telespec_twitch::helix::Twitch, query: &str) -> telespec_core::Res<Vec<Item>> {
    let mut items: Vec<Item> = api.search_channels(query)?.iter().map(|c| {
        let mut i = helix_channel(c);
        i.kind.clear();
        i
    }).collect();
    let live: Vec<String> = items.iter().filter(|c| c.live).map(|c| c.login.clone()).take(100).collect();
    if !live.is_empty() {
        // a busca não traz espectadores: completa com /streams
        let st = api.streams_by_login(&live)?;
        for c in items.iter_mut() {
            if let Some(s) = st.iter().find(|s| s["user_login"].as_str() == Some(&c.login)) {
                c.viewers = s["viewer_count"].as_i64().unwrap_or(0);
            }
        }
    }
    Ok(items)
}

fn twitch_followed(api: &telespec_twitch::helix::Twitch) -> telespec_core::Res<(Vec<Item>, Vec<Item>)> {
    let live = api.followed_live()?;
    let follows = api.followed_channels()?;
    let live_ids: HashSet<String> = live.iter().map(|s| s["user_id"].as_str().unwrap_or_default().to_string()).collect();
    let mut ids: Vec<String> = live_ids.iter().cloned().collect();
    for f in &follows {
        let id = f["broadcaster_id"].as_str().unwrap_or_default().to_string();
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    let avatars = api.users_by_id(&ids)?;
    let mut live_list: Vec<Item> = live.iter().map(|s| helix_stream(s, Some(&avatars))).collect();
    live_list.sort_by_key(|x| -x.viewers);
    let mut offline: Vec<Item> = follows
        .iter()
        .filter(|f| !live_ids.contains(f["broadcaster_id"].as_str().unwrap_or_default()))
        .map(|f| {
            let id = f["broadcaster_id"].as_str().unwrap_or_default().to_string();
            Item {
                platform: "twitch".into(),
                login: f["broadcaster_login"].as_str().unwrap_or_default().into(),
                name: f["broadcaster_name"].as_str().unwrap_or_default().into(),
                avatar: avatars.get(&id).and_then(|u| u["profile_image_url"].as_str()).unwrap_or_default().into(),
                user_id: id,
                live: false,
                ..Default::default()
            }
        })
        .collect();
    offline.sort_by_key(|x| x.name.to_lowercase());
    Ok((live_list, offline))
}

fn twitch_favorites(api: &telespec_twitch::helix::Twitch, favs: &[Item]) -> telespec_core::Res<(Vec<Item>, Vec<Item>)> {
    if favs.is_empty() {
        return Ok((vec![], vec![]));
    }
    let logins: Vec<String> = favs.iter().map(|f| f.login.clone()).collect();
    let users = api.users_by_login(&logins)?;
    let streams = api.streams_by_login(&logins)?;
    let mut by_id = serde_json::Map::new();
    for u in users.values() {
        by_id.insert(u["id"].as_str().unwrap_or_default().into(), u.clone());
    }
    let live: Vec<Item> = streams.iter().map(|s| helix_stream(s, Some(&by_id))).collect();
    let live_logins: HashSet<String> = live.iter().map(|x| x.login.to_lowercase()).collect();
    let mut offline = vec![];
    for f in favs {
        if live_logins.contains(&f.login) {
            continue;
        }
        let u = users.get(&f.login).cloned().unwrap_or(Value::Null);
        let s = |k: &str| u[k].as_str().unwrap_or_default().to_string();
        offline.push(Item {
            platform: "twitch".into(),
            login: f.login.clone(),
            name: [s("display_name"), f.name.clone(), f.login.clone()].into_iter().find(|x| !x.is_empty()).unwrap(),
            user_id: s("id"),
            avatar: if s("profile_image_url").is_empty() { f.avatar.clone() } else { s("profile_image_url") },
            live: false,
            ..Default::default()
        });
    }
    Ok((live, offline))
}

/// Favoritos/seguidos da Kick: (ao vivo, offline, atualizações de nome/avatar dos favoritos).
fn kick_favorites(favs: &[Item]) -> (Vec<Item>, Vec<Item>, Vec<(String, String, String, String)>) {
    let handles: Vec<_> = favs
        .chunks(8)
        .map(|c| {
            let c = c.to_vec();
            std::thread::spawn(move || {
                c.into_iter()
                    .map(|f| {
                        if f.extra.get("known_offline").and_then(|v| v.as_bool()).unwrap_or(false) {
                            return Item {
                                platform: "kick".into(),
                                name: if f.name.is_empty() { f.login.clone() } else { f.name.clone() },
                                login: f.login.clone(),
                                avatar: f.avatar.clone(),
                                live: false,
                                ..Default::default()
                            };
                        }
                        match telespec_kick::api::channel(&f.login) {
                            Ok(d) => {
                                let mut info = telespec_kick::api::channel_info(&d);
                                info.thumb = if info.live { telespec_kick::api::thumbnail(&info.extra_str("channelId")) } else { String::new() };
                                info
                            }
                            Err(e) => {
                                log::info!("favorito {}: {e}", f.login);
                                let mut x = f.clone();
                                x.platform = "kick".into();
                                x.live = false;
                                x
                            }
                        }
                    })
                    .collect::<Vec<Item>>()
            })
        })
        .collect();
    let res: Vec<Item> = handles.into_iter().flat_map(|h| h.join().unwrap_or_default()).collect();
    let upd = res.iter().map(|r| ("kick".to_string(), r.login.clone(), r.name.clone(), r.avatar.clone())).collect();
    let (live, off): (Vec<Item>, Vec<Item>) = res.into_iter().partition(|r| r.live);
    (live, off, upd)
}

/// O que a thread de seguidos precisa para ler as inscrições do YouTube (com cache).
pub struct YtSubsSource {
    src: String,
    cached: Vec<Item>,
    cached_src: String,
    at: f64,
    auth: std::sync::Arc<telespec_youtube::auth::YouTubeAuth>,
    web: std::sync::Arc<telespec_youtube::auth::YouTubeWeb>,
}

impl YtSubsSource {
    fn capture(a: &App) -> YtSubsSource {
        YtSubsSource {
            // a conta/canal entram na chave do cache: uma leitura que termine DEPOIS de trocar de
            // conta não pode ser aproveitada para a conta nova
            src: if a.yt_auth.logged_in() {
                "oauth".into()
            } else if a.yt_web.active() {
                format!("web:{}:{}", a.yt_web.authuser(), a.yt_web.page_id())
            } else {
                String::new()
            },
            cached: a.yt_subs.clone(),
            cached_src: a.yt_subs_src_get(),
            at: a.yt_subs_at_get(),
            auth: a.yt_auth.clone(),
            web: a.yt_web.clone(),
        }
    }
    fn get(&self) -> telespec_core::Res<(Vec<Item>, bool)> {
        if self.src.is_empty() {
            return Ok((vec![], false));
        }
        if self.src == self.cached_src && now() - self.at < YT_SUBS_TTL {
            return Ok((self.cached.clone(), false));
        }
        let subs = if self.src == "oauth" { self.auth.subscriptions()? } else { self.web.subscriptions()? };
        log::info!("inscrições do YouTube lidas de novo ({}): {} canais", self.src, subs.len());
        Ok((subs, true))
    }
}

/// Inscrições (conta) + favoritos locais do YouTube -> (ao vivo, offline, chaves das inscrições
/// [None = não deu para ler agora], inscrições novas para guardar no cache).
fn youtube_followed(account: bool, favs: &[Item], src: YtSubsSource) -> (Vec<Item>, Vec<Item>, Option<HashSet<String>>, Option<(Vec<Item>, String)>) {
    use telespec_youtube::api as yt;
    let mut chans: Vec<Item> = vec![];
    let mut keys = None;
    let mut new_subs = None;
    if account {
        match src.get() {
            Ok((c, fresh)) => {
                keys = Some(c.iter().map(|x| format!("youtube:{}", x.login.to_lowercase())).collect());
                if fresh {
                    new_subs = Some((c.clone(), src.src.clone()));
                }
                chans = c;
            }
            Err(e) => {
                log::info!("inscrições do YouTube: {e}");
                chans = src.cached.clone(); // usa a última lista boa
                let oauth = src.src == "oauth";
                telespec_core::util::ui(move || {
                    with_app(|a| {
                        if oauth {
                            a.yt_status = cap(&e);
                        } else {
                            a.yt_web_status = cap(&e);
                        }
                        a.dirty.yt = true;
                    });
                });
            }
        }
    } else {
        keys = Some(HashSet::new());
    }
    let hint = if account && src.web.active() {
        // a sessão do site diz quem está ao vivo (1 pedido)
        src.web.live_now().map_err(|e| log::info!("menu do YouTube: {e}")).ok()
    } else {
        None
    };
    let known: HashSet<String> = chans.iter().map(|c| c.login.clone()).collect();
    let fav_only: Vec<Item> = favs.iter().filter(|f| !known.contains(&f.login)).cloned().collect();
    chans.extend(fav_only.iter().cloned());
    if chans.is_empty() {
        return (vec![], vec![], keys, new_subs);
    }
    // favoritos salvos sem foto/nome: completa
    let missing: Vec<String> = chans.iter().filter(|c| c.avatar.is_empty()).take(12).map(|c| c.login.clone()).collect();
    if !missing.is_empty() {
        let got: Vec<(String, Option<Item>)> = missing
            .into_iter()
            .map(|l| std::thread::spawn(move || (l.clone(), yt::channel_basic(&l).ok())))
            .collect::<Vec<_>>()
            .into_iter()
            .filter_map(|h| h.join().ok())
            .collect();
        let mut upd = vec![];
        for (l, b) in got {
            if let Some(b) = b.filter(|b| !b.avatar.is_empty()) {
                for c in chans.iter_mut().filter(|c| c.login == l) {
                    c.avatar = b.avatar.clone();
                    if c.name.is_empty() {
                        c.name = b.name.clone();
                    }
                }
                upd.push(("youtube".to_string(), l, b.name, b.avatar));
            }
        }
        if !upd.is_empty() {
            telespec_core::util::ui(move || {
                with_app(|a| a.apply_kick_fav_updates_pub(upd));
            });
        }
    }
    if let (Some(h), false) = (&hint, fav_only.is_empty()) {
        // favoritos fora das inscrições: o menu não cobre
        let (fl, fo) = yt::subscriptions_live(&fav_only, None);
        let rest: Vec<Item> = chans.iter().filter(|c| !fav_only.iter().any(|f| f.login == c.login)).cloned().collect();
        let (mut live, mut off) = yt::subscriptions_live(&rest, Some(h));
        live.extend(fl);
        live.sort_by_key(|x| -x.viewers);
        off.extend(fo);
        return (live, off, keys, new_subs);
    }
    let (live, off) = yt::subscriptions_live(&chans, hint.as_ref());
    (live, off, keys, new_subs)
}

impl App {
    pub fn apply_kick_fav_updates_pub(&mut self, upd: Vec<(String, String, String, String)>) {
        self.apply_kick_fav_updates(upd);
    }
    fn apply_yt_subs(&mut self, s: Option<(Vec<Item>, String)>) {
        if let Some((subs, src)) = s {
            self.yt_subs = subs;
            self.set_yt_subs_meta(now(), src);
        }
    }
}
