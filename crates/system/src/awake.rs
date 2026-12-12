//! Mantém a tela acordada enquanto algum vídeo está tocando (não pausado) — porte do awake.py.
//!
//! O mpv só faz isso sozinho quando abre a própria janela; aqui ele desenha dentro da janela do
//! app (render API), então o pedido ao sistema é nosso:
//! * macOS: `caffeinate -d -i -w <pid>` (some sozinho se o TeleSpec fechar);
//! * Windows: SetThreadExecutionState(ES_CONTINUOUS | ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED)
//!   (o Windows guarda o pedido POR THREAD: chame sempre da thread da interface);
//! * Linux: D-Bus org.freedesktop.ScreenSaver.Inhibit (KDE, COSMIC, Xfce...) ou, se não houver,
//!   o portal org.freedesktop.portal.Inhibit (GNOME, Flatpak). A conexão D-Bus fica aberta
//!   enquanto a tela estiver segura (o KDE solta o pedido quando o cliente desconecta).

use std::collections::HashSet;
use std::sync::Mutex;

const REASON: &str = "Assistindo a uma live";

#[derive(Default)]
struct Inhibitor {
    active: bool,
    #[cfg(target_os = "macos")]
    proc: Option<std::process::Child>, // caffeinate
    #[cfg(target_os = "linux")]
    conn: Option<zbus::blocking::Connection>,
    #[cfg(target_os = "linux")]
    cookie: Option<u32>, // ScreenSaver
    #[cfg(target_os = "linux")]
    portal_req: Option<String>, // portal (caminho do Request)
}

impl Inhibitor {
    fn set(&mut self, on: bool) {
        if on == self.active {
            return;
        }
        let r = if on { self.on() } else { self.off() };
        match r {
            Ok(()) => log::info!("tela acordada: {}", if on { "sim" } else { "não" }),
            // sem suporte: só não impede a proteção de tela
            Err(e) => log::info!("não deu para {} a proteção de tela: {e}", if on { "segurar" } else { "liberar" }),
        }
        self.active = on;
    }

    #[cfg(target_os = "macos")]
    fn on(&mut self) -> Result<(), String> {
        let child = std::process::Command::new("/usr/bin/caffeinate")
            .args(["-d", "-i", "-w", &std::process::id().to_string()])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| e.to_string())?;
        self.proc = Some(child);
        Ok(())
    }

    #[cfg(target_os = "macos")]
    fn off(&mut self) -> Result<(), String> {
        if let Some(mut p) = self.proc.take() {
            let _ = p.kill();
            let _ = p.wait();
        }
        Ok(())
    }

    #[cfg(windows)]
    fn on(&mut self) -> Result<(), String> {
        use windows_sys::Win32::System::Power::*;
        // SAFETY: chamada simples da API do Windows, sem ponteiros
        let r = unsafe { SetThreadExecutionState(ES_CONTINUOUS | ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED) };
        if r == 0 { Err("SetThreadExecutionState falhou".into()) } else { Ok(()) }
    }

    #[cfg(windows)]
    fn off(&mut self) -> Result<(), String> {
        use windows_sys::Win32::System::Power::*;
        // SAFETY: idem
        unsafe { SetThreadExecutionState(ES_CONTINUOUS) };
        Ok(())
    }

    #[cfg(target_os = "linux")]
    fn on(&mut self) -> Result<(), String> {
        use zbus::blocking::{Connection, Proxy};
        use zbus::zvariant::{OwnedObjectPath, Value};
        let e = |x: zbus::Error| x.to_string();
        let conn = match self.conn.take() {
            Some(c) => c,
            None => Connection::session().map_err(e)?,
        };
        let ss = Proxy::new(&conn, "org.freedesktop.ScreenSaver", "/org/freedesktop/ScreenSaver", "org.freedesktop.ScreenSaver");
        match ss.and_then(|p| p.call::<_, _, u32>("Inhibit", &("TeleSpec", REASON))) {
            Ok(cookie) => {
                self.cookie = Some(cookie);
                self.conn = Some(conn);
                return Ok(());
            }
            Err(err) => log::info!("ScreenSaver.Inhibit: {err}"),
        }
        let portal = Proxy::new(&conn, "org.freedesktop.portal.Desktop", "/org/freedesktop/portal/desktop", "org.freedesktop.portal.Inhibit")
            .map_err(|x| format!("nem ScreenSaver nem portal de inibição no D-Bus ({x})"))?;
        let mut opts = std::collections::HashMap::new();
        opts.insert("reason", Value::from(REASON));
        // 8 = ocioso (proteção de tela)
        let path: OwnedObjectPath = portal.call("Inhibit", &("", 8u32, opts)).map_err(|x| format!("portal Inhibit: {x}"))?;
        self.portal_req = Some(path.as_str().to_string());
        self.conn = Some(conn);
        Ok(())
    }

    #[cfg(target_os = "linux")]
    fn off(&mut self) -> Result<(), String> {
        use zbus::blocking::Proxy;
        let Some(conn) = self.conn.as_ref() else { return Ok(()) };
        let mut res = Ok(());
        if let Some(cookie) = self.cookie.take() {
            res = Proxy::new(conn, "org.freedesktop.ScreenSaver", "/org/freedesktop/ScreenSaver", "org.freedesktop.ScreenSaver")
                .and_then(|p| p.call_method("UnInhibit", &(cookie,)))
                .map(|_| ())
                .map_err(|x| x.to_string());
        }
        if let Some(req) = self.portal_req.take() {
            res = Proxy::new(conn, "org.freedesktop.portal.Desktop", req, "org.freedesktop.portal.Request")
                .and_then(|p| p.call_method("Close", &()))
                .map(|_| ())
                .map_err(|x| x.to_string());
        }
        res
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    fn on(&mut self) -> Result<(), String> {
        Err("sistema sem suporte".into())
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    fn off(&mut self) -> Result<(), String> {
        Ok(())
    }
}

struct State {
    inhibitor: Inhibitor,
    playing: HashSet<usize>,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

fn with_state(f: impl FnOnce(&mut State)) {
    let mut g = STATE.lock().unwrap_or_else(|p| p.into_inner());
    let st = g.get_or_insert_with(|| State { inhibitor: Inhibitor::default(), playing: HashSet::new() });
    f(st);
}

/// Chamado (na thread da interface) quando um player começa/para de tocar.
pub fn update(id: usize, playing: bool) {
    with_state(|st| {
        if playing {
            st.playing.insert(id);
        } else {
            st.playing.remove(&id);
        }
        let on = !st.playing.is_empty();
        st.inhibitor.set(on);
    });
}

/// Solta a tela (ao fechar o app).
pub fn release_all() {
    with_state(|st| {
        st.playing.clear();
        st.inhibitor.set(false);
    });
}

/// A tela está sendo segura agora?
pub fn is_active() -> bool {
    let g = STATE.lock().unwrap_or_else(|p| p.into_inner());
    g.as_ref().is_some_and(|s| s.inhibitor.active)
}

#[cfg(test)]
mod tests {
    /// Pede de verdade ao sistema para segurar a tela e depois solta.
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore]
    fn inibe_e_solta_de_verdade() {
        super::update(1, true);
        {
            let g = super::STATE.lock().unwrap();
            let inh = &g.as_ref().unwrap().inhibitor;
            println!("cookie do ScreenSaver: {:?}, portal: {:?}", inh.cookie, inh.portal_req);
            assert!(inh.cookie.is_some() || inh.portal_req.is_some(), "nenhum pedido aceito");
        }
        super::update(2, true);
        super::update(1, false);
        assert!(super::is_active()); // o 2 ainda toca
        super::release_all();
        assert!(!super::is_active());
        let g = super::STATE.lock().unwrap();
        let inh = &g.as_ref().unwrap().inhibitor;
        assert!(inh.cookie.is_none() && inh.portal_req.is_none());
    }
}
