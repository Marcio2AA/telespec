//! Roteiros de teste da interface (só com `--features uitest`): rodam na janela de verdade,
//! acham os textos da tela, clicam, digitam, conferem o estado e salvam prints.
//!
//! `TELESPEC_UITEST=<roteiro> TELESPEC_UITEST_DIR=<pasta dos prints> telespec`
//! Roteiros: navegacao | player | dialogos | contas | atualizador | comentarios | campos

use i_slint_backend_testing::{ElementHandle, ElementRoot};
use slint::platform::{Key, PointerEventButton, WindowEvent};
use slint::{ComponentHandle, LogicalPosition, Model};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};
use telespec_ui::{AppWindow, Backend, Nav, UiPrefs};

type Act = Box<dyn Fn(&AppWindow) -> Result<(), String>>;
type Cond = Box<dyn Fn(&AppWindow) -> bool>;

enum Step {
    Do(String, Act),
    Wait(String, Cond, u64),
    Sleep(u64),
}

#[derive(Default)]
struct Run {
    steps: Vec<Step>,
    i: usize,
    started: Option<Instant>,
    ok: u32,
    fail: Vec<String>,
}

// ------------------------------------------------------------------ ações básicas
fn visible(e: &ElementHandle, w: &AppWindow) -> bool {
    let s = w.window().size().to_logical(w.window().scale_factor());
    let p = e.absolute_position();
    let z = e.size();
    e.computed_opacity() > 0.01
        && z.width > 0.0
        && z.height > 0.0
        && p.x + z.width / 2.0 >= 0.0
        && p.y + z.height / 2.0 >= 0.0
        && p.x + z.width / 2.0 <= s.width
        && p.y + z.height / 2.0 <= s.height
}

/// Elemento visível cujo texto/rótulo é exatamente `label` (o último da árvore = o de cima).
fn find(w: &AppWindow, label: &str) -> Option<ElementHandle> {
    ElementHandle::find_by_accessible_label(w, label).filter(|e| visible(e, w)).last()
}

/// Como `find`, mas o mais de cima da tela (quando o mesmo texto aparece várias vezes).
fn find_top(w: &AppWindow, label: &str) -> Option<ElementHandle> {
    ElementHandle::find_by_accessible_label(w, label)
        .filter(|e| visible(e, w))
        .min_by(|a, b| a.absolute_position().y.total_cmp(&b.absolute_position().y))
}

/// Elemento visível cujo rótulo começa com `prefix`.
fn find_prefix(w: &AppWindow, prefix: &str) -> Option<ElementHandle> {
    let p = prefix.to_string();
    w.root_element()
        .query_descendants()
        .match_predicate(move |e| e.accessible_label().is_some_and(|l| l.starts_with(p.as_str())))
        .find_all()
        .into_iter()
        .filter(|e| visible(e, w))
        .last()
}

fn click_pos(w: &AppWindow, p: LogicalPosition) {
    let win = w.window();
    win.dispatch_event(WindowEvent::PointerMoved { position: p });
    win.dispatch_event(WindowEvent::PointerPressed { position: p, button: PointerEventButton::Left });
    win.dispatch_event(WindowEvent::PointerReleased { position: p, button: PointerEventButton::Left });
}

fn center(e: &ElementHandle) -> LogicalPosition {
    let p = e.absolute_position();
    let s = e.size();
    LogicalPosition::new(p.x + s.width / 2.0, p.y + s.height / 2.0)
}

fn click_el(w: &AppWindow, e: &ElementHandle) {
    click_pos(w, center(e));
}

fn type_text(w: &AppWindow, t: &str) {
    for c in t.chars() {
        let s: slint::SharedString = c.to_string().into();
        w.window().dispatch_event(WindowEvent::KeyPressed { text: s.clone() });
        w.window().dispatch_event(WindowEvent::KeyReleased { text: s });
    }
}

fn key(w: &AppWindow, k: Key) {
    let s: slint::SharedString = k.into();
    w.window().dispatch_event(WindowEvent::KeyPressed { text: s.clone() });
    w.window().dispatch_event(WindowEvent::KeyReleased { text: s });
}

/// Foca o campo de busca da barra lateral e apaga o texto que já estiver nele.
fn focus_search(w: &AppWindow) -> Result<(), String> {
    let e = w
        .root_element()
        .query_descendants()
        .match_accessible_role(i_slint_backend_testing::AccessibleRole::TextInput)
        .find_all()
        .into_iter()
        .filter(|e| visible(e, w) && e.absolute_position().x < 330.0)
        .min_by(|a, b| a.absolute_position().y.total_cmp(&b.absolute_position().y))
        .ok_or("campo de busca não está na tela")?;
    click_el(w, &e);
    e.set_accessible_value("");
    Ok(())
}

fn shot(w: &AppWindow, name: &str) -> Result<(), String> {
    let dir = std::env::var("TELESPEC_UITEST_DIR").unwrap_or_else(|_| ".".into());
    let buf = w.window().take_snapshot().map_err(|e| e.to_string())?;
    let img = image::RgbaImage::from_raw(buf.width(), buf.height(), buf.as_bytes().to_vec()).ok_or("print vazio")?;
    img.save(format!("{dir}/{name}.png")).map_err(|e| e.to_string())
}

// ------------------------------------------------------------------ montagem do roteiro
struct B(Vec<Step>);

impl B {
    fn act(&mut self, name: impl Into<String>, f: impl Fn(&AppWindow) -> Result<(), String> + 'static) -> &mut Self {
        self.0.push(Step::Do(name.into(), Box::new(f)));
        self
    }
    fn wait(&mut self, name: impl Into<String>, ms: u64, f: impl Fn(&AppWindow) -> bool + 'static) -> &mut Self {
        self.0.push(Step::Wait(name.into(), Box::new(f), ms));
        self
    }
    fn sleep(&mut self, ms: u64) -> &mut Self {
        self.0.push(Step::Sleep(ms));
        self
    }
    /// Clica no texto `label`; no player, mostra os controles antes (eles somem sozinhos) e
    /// espera o botão aparecer (até 3 s).
    fn click(&mut self, label: &'static str) -> &mut Self {
        self.0.push(Step::Wait(
            format!("clicar em “{label}”"),
            Box::new(move |w| {
                w.global::<Nav>().invoke_show_controls();
                match find(w, label) {
                    Some(e) => {
                        click_el(w, &e);
                        true
                    }
                    None => false,
                }
            }),
            3000,
        ));
        self
    }
    fn shot(&mut self, name: &'static str) -> &mut Self {
        self.act(format!("print {name}"), move |w| shot(w, name))
    }
    fn typ(&mut self, t: &'static str) -> &mut Self {
        self.act(format!("digitar “{t}”"), move |w| {
            type_text(w, t);
            Ok(())
        })
    }
    fn key(&mut self, k: Key, name: &'static str) -> &mut Self {
        self.act(format!("tecla {name}"), move |w| {
            key(w, k);
            Ok(())
        })
    }
    fn check(&mut self, name: impl Into<String>, f: impl Fn(&AppWindow) -> bool + 'static) -> &mut Self {
        let name = name.into();
        let n2 = name.clone();
        self.act(name, move |w| if f(w) { Ok(()) } else { Err(format!("falhou: {n2}")) })
    }
}

fn b(w: &AppWindow) -> Backend<'_> {
    w.global::<Backend>()
}

fn browse_ready(w: &AppWindow) -> bool {
    !b(w).get_loading() && b(w).get_browse().row_count() > 0
}

fn row<T: Clone + 'static>(m: slint::ModelRc<T>, i: usize) -> Result<T, String> {
    m.row_data(i).ok_or_else(|| format!("lista sem a linha {i}"))
}

// ------------------------------------------------------------------ roteiros
fn navegacao(s: &mut B) {
    s.wait("app pronto", 30000, |w| b(w).get_ready())
        // Kick
        .act("plataforma Kick", |w| {
            b(w).invoke_set_platform("kick".into());
            Ok(())
        })
        .click("Em alta")
        .wait("Em alta da Kick carregou", 20000, browse_ready)
        .check("Em alta é da Kick", |w| row(b(w).get_browse(), 0).is_ok_and(|i| i.platform == "kick"))
        .sleep(2500)
        .shot("kick-em-alta")
        .click("Categorias")
        .wait("categorias da Kick", 20000, |w| b(w).get_browse_kind() == "categories" && browse_ready(w))
        .sleep(2500)
        .shot("kick-categorias")
        .act("abrir a 1ª categoria (clique no cartão)", |w| {
            let name = row(b(w).get_browse(), 0)?.name;
            let e = find(w, &name).ok_or(format!("cartão “{name}” não está na tela"))?;
            click_el(w, &e);
            Ok(())
        })
        .wait("lives da categoria", 20000, |w| b(w).get_browse_kind() == "streams" && b(w).get_browse_game_id() != "" && browse_ready(w))
        .sleep(2000)
        .shot("kick-categoria-aberta")
        .sleep(5000) // a Kick limita pedidos seguidos (429)
        .act("focar a busca da barra lateral", |w| {
            let e = search_input(w).ok_or("busca da barra lateral não está na tela")?;
            click_el(w, &e);
            Ok(())
        })
        .typ("gaules")
        .key(Key::Return, "Enter")
        .wait("busca na Kick", 20000, |w| b(w).get_browse_kind() == "search" && !b(w).get_loading())
        .check("busca achou canais", |w| b(w).get_search_channels().row_count() > 0)
        .sleep(2000)
        .shot("kick-busca")
        // Twitch (sem conta)
        .act("plataforma Twitch", |w| {
            b(w).invoke_set_platform("twitch".into());
            Ok(())
        })
        .click("Em alta")
        .wait("Em alta da Twitch", 20000, |w| browse_ready(w) && row(b(w).get_browse(), 0).is_ok_and(|i| i.platform == "twitch"))
        .sleep(2500)
        .shot("twitch-em-alta")
        .act("idioma: Português", |w| {
            b(w).invoke_set_browse_language("pt".into());
            Ok(())
        })
        .wait("Em alta em português", 20000, |w| {
            browse_ready(w) && b(w).get_browse_language() == "pt" && row(b(w).get_browse(), 0).is_ok_and(|i| i.language == "pt")
        })
        .sleep(2000)
        .shot("twitch-em-alta-pt")
        .act("idioma: todos", |w| {
            b(w).invoke_set_browse_language("".into());
            Ok(())
        })
        .click("Categorias")
        .wait("categorias da Twitch", 20000, |w| b(w).get_browse_kind() == "categories" && browse_ready(w))
        .sleep(2500)
        .shot("twitch-categorias")
        // YouTube
        .act("plataforma YouTube", |w| {
            b(w).invoke_set_platform("youtube".into());
            Ok(())
        })
        .click("Início")
        .wait("Início do YouTube", 25000, |w| b(w).get_browse_kind() == "ythome" && browse_ready(w))
        .check("fileira de shorts", |w| b(w).get_yt_feed_shorts().row_count() > 0)
        .sleep(2500)
        .shot("yt-inicio")
        .click("Histórico")
        .wait("Histórico do YouTube", 25000, |w| b(w).get_browse_kind() == "ythistory" && browse_ready(w))
        .sleep(2500)
        .shot("yt-historico")
        .click("Inscrições")
        .wait("Inscrições", 25000, |w| b(w).get_browse_kind() == "followed" && !b(w).get_loading())
        .sleep(2500)
        .shot("yt-inscricoes")
        .click("Em alta")
        .wait("Em alta do YouTube", 25000, |w| b(w).get_browse_kind() == "streams" && browse_ready(w))
        .sleep(2500)
        .shot("yt-em-alta")
        .act("focar a busca da barra lateral", |w| {
            let e = search_input(w).ok_or("busca da barra lateral não está na tela")?;
            click_el(w, &e);
            Ok(())
        })
        .typ("lofi girl")
        .key(Key::Return, "Enter")
        .wait("busca no YouTube", 25000, |w| b(w).get_browse_kind() == "search" && !b(w).get_loading())
        .check("busca achou canais e vídeos", |w| b(w).get_search_channels().row_count() > 0 && b(w).get_search_videos().row_count() > 0)
        .sleep(2500)
        .shot("yt-busca")
        .act("abrir o 1º canal FORA DO AR da busca (clique no nome)", |w| {
            let it = b(w).get_search_channels().iter().find(|i| !i.live).ok_or("nenhum canal fora do ar")?;
            let e = find_top(w, &it.name).ok_or(format!("canal “{}” não está na tela", it.name))?;
            click_el(w, &e);
            Ok(())
        })
        .wait("página do canal", 25000, |w| b(w).get_browse_kind() == "ytchannel" && !b(w).get_loading())
        .sleep(2500)
        .shot("yt-canal-offline")
        .act("abrir o canal Lofi Girl (ao vivo)", |w| {
            let it = telespec_ui::Item {
                platform: "youtube".into(),
                login: "UCSJ4gkVC6NrvII8umztf0Ow".into(),
                name: "Lofi Girl".into(),
                ..Default::default()
            };
            b(w).invoke_open_yt_channel(it);
            Ok(())
        })
        .wait("faixa “Ao vivo agora”", 30000, |w| b(w).get_browse_kind() == "ytchannel" && b(w).get_yt_channel_live().row_count() > 1)
        .sleep(3000)
        .shot("yt-canal")
        .click("Shorts")
        .wait("aba Shorts", 25000, |w| b(w).get_yt_channel_tab() == "shorts" && browse_ready(w))
        .sleep(2500)
        .shot("yt-canal-shorts")
        .act("barra lateral: Ctrl+B esconde", |w| {
            w.window().dispatch_event(WindowEvent::KeyPressed { text: Key::Control.into() });
            type_text(w, "b");
            w.window().dispatch_event(WindowEvent::KeyReleased { text: Key::Control.into() });
            Ok(())
        })
        .check("barra lateral escondida", |w| !w.global::<UiPrefs>().get_sidebar_visible())
        .shot("sem-barra-lateral")
        .act("Ctrl+B mostra de novo", |w| {
            w.window().dispatch_event(WindowEvent::KeyPressed { text: Key::Control.into() });
            type_text(w, "b");
            w.window().dispatch_event(WindowEvent::KeyReleased { text: Key::Control.into() });
            Ok(())
        })
        .check("barra lateral de volta", |w| w.global::<UiPrefs>().get_sidebar_visible())
        .act("aba Todos na barra lateral", |w| {
            w.global::<UiPrefs>().invoke_set_sidebar_mode("all".into());
            Ok(())
        })
        .check("barra lateral mistura plataformas", |w| {
            let m = b(w).get_sidebar_channels();
            let mut p: Vec<String> = m.iter().map(|i| i.platform.to_string()).collect();
            p.sort();
            p.dedup();
            p.len() >= 2
        })
        .shot("barra-todos")
        .act("volta a barra por plataforma", |w| {
            w.global::<UiPrefs>().invoke_set_sidebar_mode("".into());
            Ok(())
        });
}

fn slot(w: &AppWindow, i: usize) -> telespec_ui::SlotData {
    b(w).get_slots().row_data(i).unwrap_or_default()
}

fn focus_slot(w: &AppWindow) -> telespec_ui::SlotData {
    slot(w, b(w).get_focus_index() as usize)
}

fn player(s: &mut B) {
    s.wait("app pronto", 30000, |w| b(w).get_ready())
        .act("plataforma Kick", |w| {
            b(w).invoke_set_platform("kick".into());
            Ok(())
        })
        .click("Em alta")
        .wait("Em alta da Kick", 20000, browse_ready)
        .sleep(1500)
        .act("clicar na 1ª live (título)", |w| {
            let t = row(b(w).get_browse(), 0)?.title;
            let e = find(w, &t).ok_or(format!("“{t}” não está na tela"))?;
            click_el(w, &e);
            Ok(())
        })
        .wait("player abriu e tocando", 30000, |w| {
            let s = focus_slot(w);
            w.global::<Nav>().get_page() == "player" && s.active && !s.idle && !s.buffering && s.video_frame.size().width > 0
        })
        .sleep(3000)
        .shot("player-kick")
        .act("mostrar controles", |w| {
            w.global::<Nav>().invoke_show_controls();
            Ok(())
        })
        .sleep(600)
        .act("qualidade: abrir a lista e escolher a última", |w| {
            let c = find_prefix(w, "⚙ ").ok_or("botão de qualidade não está na tela")?;
            click_el(w, &c);
            let n = focus_slot(w).qualities.row_count();
            if n < 2 {
                return Err(format!("só {n} qualidade(s)"));
            }
            // o menu abre para cima: linhas de 32 px, a última fica logo acima do botão
            let p = c.absolute_position();
            let h = (n as f32 * 32.0 + 2.0).min(360.0);
            let top = p.y - 2.0 - h;
            let y = top + 1.0 + (n as f32 - 1.0) * 32.0 + 16.0;
            click_pos(w, LogicalPosition::new(p.x + 40.0, y));
            Ok(())
        })
        .wait("qualidade trocou para a última", 8000, |w| {
            let s = focus_slot(w);
            s.quality == s.qualities.row_count() as i32 - 1
        })
        .wait("tocando na qualidade nova", 30000, |w| {
            let s = focus_slot(w);
            !s.idle && !s.buffering && s.position > 0.0 || (!s.idle && !s.buffering)
        })
        .sleep(4000)
        .shot("player-qualidade")
        .click("❚❚")
        .wait("pausou", 5000, |w| focus_slot(w).paused)
        .click("▶")
        .wait("voltou a tocar", 5000, |w| !focus_slot(w).paused)
        .click("🔊")
        .check("mudo geral", |w| b(w).get_mute_all())
        .click("🔇")
        .check("som de volta", |w| !b(w).get_mute_all())
        // seletor: adicionar live
        .click("＋  Live")
        .check("seletor aberto", |w| w.global::<Nav>().get_dialog() == "picker")
        .sleep(1500)
        .shot("seletor")
        .typ("gaules")
        .wait("seletor achou o gaules", 20000, |w| {
            b(w).get_picker_items().iter().any(|i| i.login.to_lowercase() == "gaules")
        })
        .sleep(1500)
        .shot("seletor-busca")
        .act("clicar no gaules", |w| {
            let it = b(w).get_picker_items().iter().find(|i| i.login.to_lowercase() == "gaules").ok_or("sem gaules")?;
            let e = find(w, &it.name).ok_or(format!("“{}” não está na tela", it.name))?;
            click_el(w, &e);
            Ok(())
        })
        .wait("2 lives abertas", 10000, |w| b(w).get_stream_count() == 2)
        .wait("2ª live tocando", 30000, |w| b(w).get_slots().iter().filter(|s| s.active && !s.idle && s.video_frame.size().width > 0).count() == 2)
        .sleep(4000)
        .shot("multi-2")
        .act("3ª live: YouTube pelo seletor do app", |w| {
            let it = telespec_ui::Item {
                platform: "youtube".into(),
                login: "UCSJ4gkVC6NrvII8umztf0Ow".into(),
                video_id: "4t4AQ15yj1M".into(),
                live: true,
                ..Default::default()
            };
            b(w).invoke_add_stream(it);
            Ok(())
        })
        .wait("3 lives tocando", 40000, |w| b(w).get_slots().iter().filter(|s| s.active && !s.idle && s.video_frame.size().width > 0).count() == 3)
        .sleep(4000)
        .shot("multi-3")
        .click("◧")
        .check("layout destaque", |w| b(w).get_multi_layout() == "focus")
        .sleep(1500)
        .shot("multi-3-destaque")
        .click("⊞")
        .check("layout grade", |w| b(w).get_multi_layout() == "grid")
        .act("tecla 2 seleciona a 2ª live", |w| {
            type_text(w, "2");
            Ok(())
        })
        .check("foco na 2ª", |w| b(w).get_focus_index() == b(w).get_order().row_data(1).unwrap_or(-1))
        .check("só a selecionada tem som", |w| {
            let f = b(w).get_focus_index();
            b(w).get_slots().iter().filter(|s| s.active).all(|s| s.muted == (s.index != f))
        })
        .act("Shift+3 mostra o chat da 3ª", |w| {
            type_text(w, "#");
            Ok(())
        })
        .check("chat da 3ª", |w| b(w).get_chat_index() == b(w).get_order().row_data(2).unwrap_or(-1))
        .sleep(4000)
        .check("chat da 3ª tem mensagens", |w| b(w).get_chat_lines().row_count() > 0)
        .shot("multi-3-chat-yt")
        .act("favoritar a live da Kick (☆)", |w| {
            let s = slot(w, b(w).get_order().row_data(0).unwrap_or(0) as usize);
            b(w).invoke_toggle_favorite(s.info);
            Ok(())
        })
        .sleep(500)
        .check("virou favorita", |w| slot(w, b(w).get_order().row_data(0).unwrap_or(0) as usize).info.favorite)
        .act("desfavoritar", |w| {
            let s = slot(w, b(w).get_order().row_data(0).unwrap_or(0) as usize);
            b(w).invoke_toggle_favorite(s.info);
            Ok(())
        })
        .sleep(500)
        .check("deixou de ser favorita", |w| !slot(w, b(w).get_order().row_data(0).unwrap_or(0) as usize).info.favorite)
        .act("fechar a 2ª live", |w| {
            let i = b(w).get_order().row_data(1).ok_or("sem 2ª")?;
            b(w).invoke_remove_stream(i);
            Ok(())
        })
        .check("2 lives", |w| b(w).get_stream_count() == 2)
        .act("parar tudo", |w| {
            b(w).invoke_stop();
            Ok(())
        })
        .check("nenhuma live", |w| b(w).get_stream_count() == 0)
        .check("voltou para a navegação", |w| w.global::<Nav>().get_page() == "browse")
        // vídeo gravado
        .act("abrir vídeo gravado (ytv)", |w| {
            let it = telespec_ui::Item {
                platform: "youtube".into(),
                login: "vNjbHBMsiqc".into(),
                video_id: "vNjbHBMsiqc".into(),
                vod: true,
                ..Default::default()
            };
            b(w).invoke_play(it);
            w.global::<Nav>().set_page("player".into());
            Ok(())
        })
        .wait("vídeo gravado tocando", 40000, |w| {
            let s = focus_slot(w);
            s.active && !s.idle && s.duration > 0.0 && s.position > 1.0
        })
        .act("avançar 60 s", |w| {
            let s = focus_slot(w);
            b(w).invoke_seek(s.index, s.position + 60.0);
            Ok(())
        })
        .wait("posição avançou", 15000, |w| focus_slot(w).position > 55.0)
        .sleep(3000)
        .shot("player-video-gravado");
}

fn dialogos(s: &mut B) {
    s.wait("app pronto", 30000, |w| b(w).get_ready());
    for (d, name) in [("kick", "dlg-kick"), ("youtube", "dlg-youtube"), ("webtoken", "dlg-webtoken"), ("picker", "dlg-picker")] {
        s.act(format!("abrir diálogo {d}"), move |w| {
            w.global::<Nav>().set_dialog(d.into());
            Ok(())
        })
        .sleep(1500)
        .shot(name)
        .key(Key::Escape, "Esc")
        .sleep(300)
        .check(format!("Esc fechou {d}"), |w| w.global::<Nav>().get_dialog() == "");
    }
    s.act("abrir o menu do avatar (clique na foto)", |w| {
        let e = ElementHandle::find_by_element_id(w, "Sidebar::me").find(|e| visible(e, w)).ok_or("avatar sem id Sidebar::me")?;
        click_el(w, &e);
        Ok(())
    })
    .sleep(1000)
    .shot("menu-avatar")
    .key(Key::Escape, "Esc");
}

fn search_input(w: &AppWindow) -> Option<ElementHandle> {
    w.root_element()
        .query_descendants()
        .match_accessible_role(i_slint_backend_testing::AccessibleRole::TextInput)
        .find_all()
        .into_iter()
        .filter(|e| visible(e, w) && e.absolute_position().x < 250.0)
        .min_by(|a, b| a.absolute_position().y.total_cmp(&b.absolute_position().y))
}

thread_local! {
    static H0: std::cell::Cell<f32> = const { std::cell::Cell::new(0.0) };
}

/// Campos de texto crescem com o texto e Enter continua confirmando (sem quebrar linha).
fn campos(s: &mut B) {
    const LONGO: &str = "um texto bem comprido para ver se a caixa de busca cresce e mostra tudo o que foi escrito sem esconder nada atras";
    s.wait("app pronto", 30000, |w| b(w).get_ready())
        .act("focar a busca da barra lateral", |w| {
            let e = search_input(w).ok_or("busca da barra lateral não está na tela")?;
            click_el(w, &e);
            Ok(())
        })
        .sleep(300)
        .act("altura com uma linha", |w| {
            let e = search_input(w).ok_or("busca sumiu")?;
            H0.with(|h| h.set(e.size().height));
            Ok(())
        })
        .typ(LONGO)
        .sleep(400)
        .shot("campo-busca-longo")
        .check("a busca cresceu com o texto", |w| {
            search_input(w).is_some_and(|e| e.size().height > H0.with(|h| h.get()) * 1.8)
        })
        .key(Key::Return, "Enter")
        .sleep(500)
        .check("Enter não quebrou linha", |w| {
            search_input(w).is_some_and(|e| !e.accessible_value().unwrap_or_default().contains('\n'))
        })
        .act("abrir o diálogo de adicionar", |w| {
            w.global::<Nav>().set_dialog("picker".into());
            Ok(())
        })
        .sleep(800)
        .typ(LONGO)
        .sleep(600)
        .shot("campo-dialogo-longo")
        .key(Key::Escape, "Esc");
}

thread_local! {
    static SUBS0: std::cell::Cell<i32> = const { std::cell::Cell::new(-1) };
    /// canal em uso antes do teste (authuser, page_id)
    static ORIG: RefCell<(i32, String)> = const { RefCell::new((0, String::new())) };
}

fn contas(s: &mut B) {
    s.wait("app pronto", 30000, |w| b(w).get_ready())
        .act("importar sessões do navegador", |w| {
            b(w).invoke_import_browser_sessions();
            Ok(())
        })
        .wait("sessão da Twitch (login web) validada", 30000, |w| b(w).get_web_token_user() != "")
        .wait("sessão da Kick ativa", 30000, |w| b(w).get_kick_web_active())
        .check("YouTube pela sessão do navegador", |w| b(w).get_yt_web_active())
        .act("abrir “Mudar de conta” do YouTube", |w| {
            b(w).invoke_yt_load_channels();
            w.global::<Nav>().set_dialog("youtube".into());
            Ok(())
        })
        .wait("contas Google carregadas", 40000, |w| !b(w).get_yt_channels_busy() && b(w).get_yt_accounts().row_count() > 0)
        .sleep(2500)
        .shot("yt-contas")
        .wait("inscrições da conta atual lidas", 40000, |w| b(w).get_yt_subscription_count() > 0)
        .act("anotar o nº de inscrições", |w| {
            SUBS0.with(|c| c.set(b(w).get_yt_subscription_count()));
            let cur = b(w).get_yt_channels().iter().find(|c| c.selected).ok_or("nenhum canal marcado")?;
            ORIG.with(|o| *o.borrow_mut() = (cur.authuser, cur.page_id.to_string()));
            println!("UITEST   inscrições na conta atual: {}", b(w).get_yt_subscription_count());
            Ok(())
        })
        .act("trocar para outra conta com canal", |w| {
            let cur = b(w).get_yt_channels().iter().find(|c| c.selected).ok_or("nenhum canal marcado")?;
            let other = b(w)
                .get_yt_channels()
                .iter()
                .find(|c| c.has_channel && c.authuser != cur.authuser)
                .ok_or("sem outra conta com canal")?;
            b(w).invoke_yt_select_channel(other.authuser, other.page_id);
            Ok(())
        })
        .wait("trocou de conta", 40000, |w| {
            !b(w).get_yt_channels_busy() && b(w).get_yt_channels().iter().any(|c| c.selected && c.authuser != 0)
        })
        .wait("inscrições da outra conta", 60000, |w| {
            let n = b(w).get_yt_subscription_count();
            n > 0 && n != SUBS0.with(|c| c.get())
        })
        .act("nº na outra conta", |w| {
            println!("UITEST   inscrições na outra conta: {}", b(w).get_yt_subscription_count());
            Ok(())
        })
        .sleep(2000)
        .shot("yt-outra-conta")
        .act("voltar para o canal original", |w| {
            let (au, pid) = ORIG.with(|o| o.borrow().clone());
            b(w).invoke_yt_select_channel(au, pid.into());
            Ok(())
        })
        .wait("de volta no canal original", 40000, |w| {
            let (au, pid) = ORIG.with(|o| o.borrow().clone());
            !b(w).get_yt_channels_busy() && b(w).get_yt_channels().iter().any(|c| c.selected && c.authuser == au && c.page_id == pid.as_str())
        })
        .wait("inscrições de volta ao nº original", 60000, |w| b(w).get_yt_subscription_count() == SUBS0.with(|c| c.get()))
        .key(Key::Escape, "Esc");
}

fn atualizador(s: &mut B) {
    s.wait("app pronto", 30000, |w| b(w).get_ready())
        .act("procurar atualização (manual)", |w| {
            w.global::<telespec_ui::Updater>().invoke_check_now();
            Ok(())
        })
        .wait("aviso de versão nova", 20000, |w| w.global::<telespec_ui::Updater>().get_state() == "available")
        .sleep(1000)
        .shot("atualizacao-disponivel")
        .act("dispensar", |w| {
            w.global::<telespec_ui::Updater>().invoke_dismiss();
            Ok(())
        })
        .check("aviso sumiu", |w| w.global::<telespec_ui::Updater>().get_state() == "")
        .act("procurar de novo (manual traz o aviso de volta)", |w| {
            w.global::<telespec_ui::Updater>().invoke_check_now();
            Ok(())
        })
        .wait("aviso de volta", 20000, |w| w.global::<telespec_ui::Updater>().get_state() == "available")
        .check("dá para instalar sozinho", |w| w.global::<telespec_ui::Updater>().get_can_install())
        .act("instalar (o app fecha e reabre)", |w| {
            println!("UITEST ✓ instalando…");
            w.global::<telespec_ui::Updater>().invoke_install();
            Ok(())
        })
        .wait("instalação (o app deveria fechar antes)", 60000, |_| false);
}

/// Nome do canal da conta conectada (Twitch: login do Helix; Kick: usuário salvo no login).
fn own(platform: &str) -> String {
    crate::app::peek(|a| match platform {
        "kick" => a.kick_auth.user().name.to_lowercase(),
        _ => a
            .api
            .as_ref()
            .and_then(|x| x.user())
            .and_then(|u| u["login"].as_str().map(str::to_string))
            .unwrap_or_default(),
    })
    .unwrap_or_default()
}

fn has_line(w: &AppWindow, text: &str) -> bool {
    b(w).get_chat_lines().iter().any(|l| {
        l.text.contains(text) || l.parts.iter().map(|p| p.text.to_string()).collect::<Vec<_>>().join(" ").contains(text)
    })
}

/// Manda "teste" no chat do próprio canal da Twitch e da Kick (pedido do usuário).
fn chat(s: &mut B) {
    s.wait("Twitch conectada", 30000, |w| b(w).get_logged_in())
        .wait("Kick conectada", 30000, |w| b(w).get_kick_logged_in());
    let plats: Vec<&'static str> = match std::env::var("TELESPEC_UITEST_CHAT").as_deref() {
        Ok("kick") => vec!["kick"],
        Ok("twitch") => vec!["twitch"],
        _ => vec!["twitch", "kick"],
    };
    for plat in plats {
        s.act(format!("abrir o próprio canal ({plat})"), move |w| {
            let login = own(plat);
            if login.is_empty() {
                return Err("sem o nome da conta".into());
            }
            println!("UITEST   canal: {plat}:{login}");
            b(w).invoke_stop();
            b(w).invoke_play(telespec_ui::Item { platform: plat.into(), login: login.into(), ..Default::default() });
            w.global::<Nav>().set_page("player".into());
            Ok(())
        })
        .wait(format!("chat {plat} pode enviar"), 30000, |w| {
            let s = focus_slot(w);
            s.active && s.chat_connected && s.chat_can_send
        })
        .sleep(3000)
        .act(format!("enviar “teste” ({plat})"), |w| {
            b(w).invoke_send_chat(b(w).get_focus_index(), "teste".into());
            Ok(())
        })
        .wait(format!("“teste” apareceu no chat ({plat})"), 20000, |w| has_line(w, "teste"))
        .act("últimas linhas do chat", |w| {
            let m = b(w).get_chat_lines();
            for l in m.iter().skip(m.row_count().saturating_sub(4)) {
                let parts: Vec<String> = l.parts.iter().map(|p| p.text.to_string()).collect();
                println!("UITEST   chat> {}: {}{}", l.name, l.text, parts.join(" "));
            }
            Ok(())
        })
        .sleep(1500)
        .shot(if plat == "kick" { "chat-kick" } else { "chat-twitch" });
    }
    s.act("fechar", |w| {
        b(w).invoke_stop();
        Ok(())
    });
}

/// Comentários de um vídeo do YouTube: carrega, abre respostas, troca a ordenação e rola até a 2ª página.
/// (Não envia comentário: isso publicaria de verdade na conta do usuário.)
fn comentarios(s: &mut B) {
    s.wait("app pronto", 30000, |w| b(w).get_ready())
        .act("abrir um vídeo do YouTube", |w| {
            b(w).invoke_stop();
            b(w).invoke_play(telespec_ui::Item {
                platform: "youtube".into(),
                login: "UCuAXFkgsw1L7xaCfnd5JJOw".into(),
                name: "Rick Astley".into(),
                video_id: "dQw4w9WgXcQ".into(),
                title: "Rick Astley - Never Gonna Give You Up".into(),
                vod: true,
                ..Default::default()
            });
            w.global::<Nav>().set_page("player".into());
            Ok(())
        })
        .wait("vídeo tocando", 60000, |w| {
            let s = focus_slot(w);
            s.active && !s.idle && !s.buffering && s.video_frame.size().width > 0
        })
        .wait("comentários carregaram", 40000, |w| b(w).get_comments().row_count() >= 10)
        .check("total no cabeçalho", |w| b(w).get_comments_total().contains("coment"))
        .check("duas ordenações", |w| b(w).get_comment_sorts().row_count() >= 2)
        .check("comentário com autor e texto", |w| {
            let r = b(w).get_comments().row_data(0).unwrap();
            r.kind == 0 && !r.author.is_empty() && !r.text.is_empty()
        })
        .sleep(1500)
        .shot("comentarios")
        .act("abrir as respostas do 1º comentário com respostas", |w| {
            let r = b(w).get_comments().iter().find(|r| r.kind == 2).ok_or("nenhum comentário com respostas")?;
            b(w).invoke_comment_replies(r.id, false);
            Ok(())
        })
        .wait("respostas apareceram", 30000, |w| b(w).get_comments().iter().any(|r| r.kind == 1))
        .sleep(1000)
        .shot("comentarios-respostas")
        .act("ocultar as respostas", |w| {
            let r = b(w).get_comments().iter().find(|r| r.kind == 2).ok_or("sem a linha Ocultar")?;
            b(w).invoke_comment_replies(r.id, false);
            Ok(())
        })
        .wait("respostas ocultas", 5000, |w| !b(w).get_comments().iter().any(|r| r.kind == 1))
        .act("ordenar por mais recentes", |w| {
            b(w).invoke_comments_set_sort(1);
            Ok(())
        })
        .wait("recarregou na nova ordem", 30000, |w| !b(w).get_comments_busy() && b(w).get_comments().row_count() >= 10)
        .check("ordenação escolhida", |w| b(w).get_comment_sort() == 1)
        .act("pedir a próxima página", |w| {
            b(w).invoke_comments_load_more();
            Ok(())
        })
        .wait("2ª página chegou", 30000, |w| b(w).get_comments().iter().filter(|r| r.kind == 0).count() > 20)
        .shot("comentarios-ordem")
        .act("fechar", |w| {
            b(w).invoke_stop();
            Ok(())
        });
}

/// Navegação da Twitch com a conta (devolve o filtro de idioma que estava).
fn twitch(s: &mut B) {
    thread_local!(static LANG: RefCell<String> = const { RefCell::new(String::new()) });
    s.wait("Twitch conectada", 30000, |w| b(w).get_logged_in())
        .act("plataforma Twitch", |w| {
            LANG.with(|l| *l.borrow_mut() = b(w).get_browse_language().to_string());
            b(w).invoke_set_platform("twitch".into());
            Ok(())
        })
        .click("Seguindo")
        .wait("seguidos da Twitch", 30000, |w| b(w).get_browse_kind() == "followed" && !b(w).get_loading())
        .wait("barra lateral com canais seguidos", 30000, |w| b(w).get_sidebar_channels().row_count() > 0)
        .sleep(2500)
        .shot("twitch-seguindo")
        .click("Em alta")
        .wait("Em alta da Twitch", 20000, |w| browse_ready(w) && row(b(w).get_browse(), 0).is_ok_and(|i| i.platform == "twitch"))
        .sleep(2500)
        .shot("twitch-em-alta")
        .act("idioma: inglês", |w| {
            b(w).invoke_set_browse_language("en".into());
            Ok(())
        })
        .wait("Em alta em inglês", 20000, |w| {
            browse_ready(w) && b(w).get_browse_language() == "en" && row(b(w).get_browse(), 0).is_ok_and(|i| i.language == "en")
        })
        .act("idioma de volta ao que estava", |w| {
            let l = LANG.with(|l| l.borrow().clone());
            b(w).invoke_set_browse_language(l.into());
            Ok(())
        })
        .click("Categorias")
        .wait("categorias da Twitch", 20000, |w| b(w).get_browse_kind() == "categories" && browse_ready(w))
        .sleep(2500)
        .shot("twitch-categorias")
        .act("abrir a 1ª categoria (clique no cartão)", |w| {
            let name = row(b(w).get_browse(), 0)?.name;
            let e = find(w, &name).ok_or(format!("cartão “{name}” não está na tela"))?;
            click_el(w, &e);
            Ok(())
        })
        .wait("lives da categoria", 20000, |w| b(w).get_browse_kind() == "streams" && b(w).get_browse_game_id() != "" && browse_ready(w))
        .sleep(2000)
        .shot("twitch-categoria-aberta")
        .act("focar a busca da barra lateral", |w| {
            let e = search_input(w).ok_or("busca da barra lateral não está na tela")?;
            click_el(w, &e);
            Ok(())
        })
        .typ("gaules")
        .key(Key::Return, "Enter")
        .wait("busca na Twitch", 20000, |w| b(w).get_browse_kind() == "search" && !b(w).get_loading())
        .check("busca achou canais e categorias", |w| b(w).get_search_channels().row_count() > 0)
        .sleep(2000)
        .shot("twitch-busca")
        .act("tocar a 1ª live de quem você segue", |w| {
            let it = b(w).get_followed_live().iter().find(|i| i.platform == "twitch").ok_or("nenhum seguido ao vivo na Twitch")?;
            b(w).invoke_play(it);
            w.global::<Nav>().set_page("player".into());
            Ok(())
        })
        .wait("tocando", 30000, |w| {
            let s = focus_slot(w);
            s.active && !s.idle && s.video_frame.size().width > 0
        })
        .sleep(4000)
        .check("chat da Twitch com mensagens", |w| b(w).get_chat_lines().row_count() > 0)
        .shot("twitch-player")
        .act("fechar", |w| {
            b(w).invoke_stop();
            Ok(())
        });
}

// ------------------------------------------------------------------ execução
pub fn start(w: &AppWindow) -> Option<slint::Timer> {
    let name = std::env::var("TELESPEC_UITEST").ok()?;
    let mut s = B(vec![]);
    match name.as_str() {
        "navegacao" => navegacao(&mut s),
        "player" => player(&mut s),
        "dialogos" => dialogos(&mut s),
        "contas" => contas(&mut s),
        "atualizador" => atualizador(&mut s),
        "chat" => chat(&mut s),
        "twitch" => twitch(&mut s),
        "comentarios" => comentarios(&mut s),
        "campos" => campos(&mut s),
        _ => {
            println!("UITEST roteiro desconhecido: {name}");
            return None;
        }
    }
    w.set_force_ui(true);
    let run = Rc::new(RefCell::new(Run { steps: s.0, ..Default::default() }));
    let weak = w.as_weak();
    let t = slint::Timer::default();
    t.start(slint::TimerMode::Repeated, Duration::from_millis(100), move || {
        let Some(w) = weak.upgrade() else { return };
        let mut r = run.borrow_mut();
        if r.i > r.steps.len() {
            return;
        }
        if r.i == r.steps.len() {
            println!("UITEST FIM: {} ok, {} falhas", r.ok, r.fail.len());
            for f in &r.fail {
                println!("UITEST   ✗ {f}");
            }
            r.i += 1;
            let _ = w.hide();
            let _ = slint::quit_event_loop();
            return;
        }
        let started = *r.started.get_or_insert_with(Instant::now);
        let i = r.i;
        let (res, done) = match &r.steps[i] {
            Step::Sleep(ms) => (Ok(String::new()), started.elapsed() >= Duration::from_millis(*ms)),
            Step::Do(n, f) => (f(&w).map(|_| n.clone()).map_err(|e| format!("{n}: {e}")), true),
            Step::Wait(n, f, ms) => {
                if f(&w) {
                    (Ok(format!("{n} ({:.1} s)", started.elapsed().as_secs_f32())), true)
                } else if started.elapsed() >= Duration::from_millis(*ms) {
                    (Err(format!("{n}: não aconteceu em {} s", ms / 1000)), true)
                } else {
                    (Ok(String::new()), false)
                }
            }
        };
        if !done {
            return;
        }
        match res {
            Ok(m) => {
                if !m.is_empty() {
                    println!("UITEST ✓ {m}");
                    r.ok += 1;
                }
            }
            Err(e) => {
                println!("UITEST ✗ {e}");
                r.fail.push(e);
            }
        }
        r.i += 1;
        r.started = None;
    });
    Some(t)
}
