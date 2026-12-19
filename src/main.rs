#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
//! TeleSpec — player nativo de lives da Twitch, da Kick e do YouTube (Rust + Slint + libmpv).

mod app;
mod backend;
mod bridge;
mod comments;
mod images;
mod mpv;
mod player;
#[cfg(feature = "uitest")]
mod uitest;
mod variant;
mod video;

use slint::ComponentHandle;
use telespec_core::Item;
use telespec_ui::{AppWindow, Nav};

/// Variáveis de teste (como os PALCO_* do Palco):
/// - TELESPEC_PLAY=canal1,kick:canal2,youtube:<id do canal>,ytv:<id do vídeo>,ytl:<canal>/<id da live>
/// - TELESPEC_PLATFORM=twitch|kick|youtube
/// - TELESPEC_BROWSE=categories|home|history|busca:<texto>
/// - TELESPEC_IMPORT=1 (importa a sessão do navegador padrão)
fn debug_hooks(w: &AppWindow) {
    use std::time::Duration;
    if let Ok(list) = std::env::var("TELESPEC_PLAY") {
        w.set_force_ui(true);
        w.global::<Nav>().set_page("player".into());
        for one in list.split(',').map(str::trim).filter(|x| !x.is_empty()) {
            let (plat, name) = one.split_once(':').unwrap_or(("", one));
            let it = match plat {
                "ytv" => Item { platform: "youtube".into(), login: name.into(), vod: true, video_id: name.into(), ..Default::default() },
                "ytl" => {
                    let (ch, vid) = name.split_once('/').unwrap_or((name, ""));
                    Item { platform: "youtube".into(), login: ch.into(), video_id: vid.into(), live: true, ..Default::default() }
                }
                p => Item { platform: if p.is_empty() { "twitch".into() } else { p.into() }, login: name.into(), ..Default::default() },
            };
            app::with_app(|a| a.add_stream(&it));
        }
    }
    if let Ok(p) = std::env::var("TELESPEC_PLATFORM") {
        w.set_force_ui(true);
        slint::Timer::single_shot(Duration::from_millis(200), move || {
            app::with_app(|a| a.set_platform(&p));
        });
    }
    if let Ok(page) = std::env::var("TELESPEC_BROWSE") {
        let delay = if page == "home" || page == "history" { 3000 } else { 600 };
        slint::Timer::single_shot(Duration::from_millis(delay), move || {
            app::with_app(|a| match page.as_str() {
                "categories" => a.load_categories(),
                "home" | "history" => a.load_yt_feed(&page),
                q => a.search(q.strip_prefix("busca:").unwrap_or(q)),
            });
        });
    }
    // teste de fumaça dos pacotes: tira um print depois de TELESPEC_SHOT_DELAY ms e fecha
    if let Ok(path) = std::env::var("TELESPEC_SHOT") {
        let delay = std::env::var("TELESPEC_SHOT_DELAY").ok().and_then(|d| d.parse().ok()).unwrap_or(30000);
        let weak = w.as_weak();
        slint::Timer::single_shot(Duration::from_millis(delay), move || {
            if let Some(w) = weak.upgrade() {
                match w.window().take_snapshot() {
                    Ok(buf) => {
                        let (wd, ht) = (buf.width(), buf.height());
                        let ok = image::RgbaImage::from_raw(wd, ht, buf.as_bytes().to_vec()).map(|img| img.save(&path));
                        log::info!("print do teste: {path} ({wd}x{ht}) {:?}", ok.map(|r| r.is_ok()));
                    }
                    Err(e) => log::info!("print do teste falhou: {e}"),
                }
            }
            bridge::shutdown();
            let _ = slint::quit_event_loop();
        });
    }
    if std::env::var_os("TELESPEC_IMPORT").is_some() {
        slint::Timer::single_shot(Duration::from_millis(300), || {
            app::with_app(|a| a.import_browser_sessions());
        });
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    telespec_core::util::init_log();
    telespec_core::config::migrate();
    log::info!("TeleSpec {} iniciando", telespec_system::updater::current_version());
    // o vídeo precisa de OpenGL: força o femtovg sobre o winit
    slint::BackendSelector::new().backend_name("winit".into()).renderer_name("femtovg".into()).select()?;
    // identidade da janela no Linux (app_id do Wayland / WM_CLASS do X11): casa com telespec.desktop,
    // senão o painel adivinha o atalho e o ícone (e pode pegar o de outro app)
    #[cfg(all(unix, not(target_os = "macos")))]
    slint::set_xdg_app_id("telespec")?;

    telespec_ui::install_icon_fonts();
    let w = AppWindow::new()?;
    app::install(app::App::new(bridge::chat_sink));
    bridge::install(&w)?;
    app::with_app(|a| a.startup());
    let _timers = bridge::start_timers();
    debug_hooks(&w);
    #[cfg(feature = "uitest")]
    let _uitest = uitest::start(&w);

    w.window().on_close_requested(|| {
        bridge::shutdown();
        slint::CloseRequestResponse::HideWindow
    });
    w.run()?;
    bridge::shutdown();
    Ok(())
}
