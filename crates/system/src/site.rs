//! Janela do site da Twitch/Kick ("Seguir no site") com o motor de navegador do sistema —
//! porte do sitewin.py do Palco.
//!
//! Seguir um canal só funciona no próprio site (as APIs oficiais não têm "seguir" e as internas
//! exigem a verificação anti-robô de um navegador de verdade). A janela roda num PROCESSO SEPARADO
//! (`telespec --site <url>`): o motor só é carregado enquanto ela está aberta e toda a memória volta
//! ao fechar. Motores (via wry; nada é empacotado, usa o que o sistema já tem):
//!   Linux   → WebKitGTK (webkit2gtk-4.1)
//!   Windows → WebView2 (Edge)
//!   macOS   → WKWebView (Safari)
//! O login feito aqui fica salvo em <config>/site (separado do navegador do sistema).
//!
//! Código de saída 3 = motor indisponível → o TeleSpec abre o navegador padrão.

use std::path::PathBuf;

/// Código de saída quando não há motor de navegador (o app abre no navegador padrão).
pub const UNAVAILABLE: i32 = 3;

/// Pasta do perfil persistente da janela do site (<config>/site, permissão 700).
pub fn storage_dir() -> PathBuf {
    let path = telespec_core::config::dir().join("site");
    let _ = std::fs::create_dir_all(&path);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700));
    }
    path
}

/// Nome do site para o título da janela ("https://www.twitch.tv/x" -> "Twitch").
pub fn site_name(url: &str) -> String {
    let host = url::Url::parse(url).ok().and_then(|u| u.host_str().map(str::to_string)).unwrap_or_default();
    let host = host.trim_start_matches("www.").trim_start_matches("m.");
    match host {
        h if h == "twitch.tv" || h.ends_with(".twitch.tv") => "Twitch".into(),
        h if h == "kick.com" || h.ends_with(".kick.com") => "Kick".into(),
        h if h == "youtube.com" || h.ends_with(".youtube.com") || h == "youtu.be" => "YouTube".into(),
        "" => "TeleSpec".into(),
        h => h.to_string(),
    }
}

/// Abre a janela num processo filho (`<este executável> --site <url>`), sem bloquear.
pub fn launch(url: &str) -> std::io::Result<std::process::Child> {
    let exe = std::env::current_exe()?;
    std::process::Command::new(exe).args(["--site", url]).stdin(std::process::Stdio::null()).spawn()
}

/// Lado da janela: mostra o site e só volta quando ela fecha (0 = ok, 3 = sem motor).
pub fn run_site_window(url: &str) -> i32 {
    #[cfg(feature = "site")]
    {
        match std::panic::catch_unwind(|| engine::run(url)) {
            Ok(Ok(code)) => code,
            Ok(Err(e)) => {
                eprintln!("telespec --site: motor do navegador indisponível: {e}");
                UNAVAILABLE
            }
            Err(_) => {
                eprintln!("telespec --site: motor do navegador indisponível (falhou ao iniciar)");
                UNAVAILABLE
            }
        }
    }
    #[cfg(not(feature = "site"))]
    {
        let _ = url;
        eprintln!("telespec --site: compilado sem a janela do site (feature \"site\")");
        UNAVAILABLE
    }
}

#[cfg(feature = "site")]
mod engine {
    use tao::event::{Event, WindowEvent};
    use tao::event_loop::{ControlFlow, EventLoopBuilder};
    use tao::platform::run_return::EventLoopExtRunReturn;
    use tao::window::WindowBuilder;
    use wry::{NewWindowResponse, WebContext, WebViewBuilder};

    pub fn run(url: &str) -> Result<i32, String> {
        #[cfg(target_os = "linux")]
        if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
            return Err("sem tela gráfica".into());
        }
        let base = super::storage_dir();
        // o WebKit pode criar arquivos temporários (ex.: 1.blob) no diretório atual
        let _ = std::env::set_current_dir(&base);
        // o laço de eventos inicia o GTK: o contexto do WebKit só pode ser criado depois
        let mut event_loop = EventLoopBuilder::<String>::with_user_event().build();
        let mut context = WebContext::new(Some(base.join("data")));
        let proxy = event_loop.create_proxy();
        let window = WindowBuilder::new()
            .with_title(format!("{} — TeleSpec", super::site_name(url)))
            .with_inner_size(tao::dpi::LogicalSize::new(1100.0, 800.0))
            .build(&event_loop)
            .map_err(|e| e.to_string())?;

        let builder = WebViewBuilder::new_with_web_context(&mut context)
            .with_url(url)
            // a live já está tocando no TeleSpec: o vídeo da página só toca se você clicar nele
            .with_autoplay(false)
            // pop-ups (login com Google/Apple etc.) abrem na mesma janela
            .with_new_window_req_handler(move |u, _| {
                let _ = proxy.send_event(u);
                NewWindowResponse::Deny
            });

        #[cfg(any(target_os = "windows", target_os = "macos"))]
        let webview = builder.build(&window).map_err(|e| e.to_string())?;
        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        let webview = {
            use tao::platform::unix::WindowExtUnix;
            use wry::WebViewBuilderExtUnix;
            let vbox = window.default_vbox().ok_or("janela GTK sem vbox")?;
            builder.build_gtk(vbox).map_err(|e| e.to_string())?
        };

        let code = event_loop.run_return(move |event, _, flow| {
            *flow = ControlFlow::Wait;
            match event {
                Event::UserEvent(u) => {
                    let _ = webview.load_url(&u);
                }
                Event::WindowEvent { event: WindowEvent::CloseRequested, .. } => *flow = ControlFlow::Exit,
                _ => {}
            }
        });
        drop(window);
        Ok(code)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nomes() {
        assert_eq!(site_name("https://www.twitch.tv/gaules"), "Twitch");
        assert_eq!(site_name("https://kick.com/x"), "Kick");
        assert_eq!(site_name("https://m.youtube.com/@a"), "YouTube");
        assert_eq!(site_name("https://exemplo.com.br/a"), "exemplo.com.br");
        assert_eq!(site_name("lixo"), "TeleSpec");
    }
}
