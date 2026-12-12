//! Utilidades: tarefas em segundo plano (como o `_bg` do Palco), cliente HTTP, log, navegador.

use std::io::Write;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

pub type Res<T> = Result<T, String>;

pub const BROWSER_UA: &str =
    "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

/// Roda `work` numa thread; o resultado volta na thread da interface (done/fail).
pub fn bg<T: Send + 'static>(
    work: impl FnOnce() -> Res<T> + Send + 'static,
    done: impl FnOnce(T) + Send + 'static,
    fail: impl FnOnce(String) + Send + 'static,
) {
    std::thread::spawn(move || {
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work))
            .unwrap_or_else(|_| Err("erro interno (pânico na tarefa)".into()));
        let _ = slint::invoke_from_event_loop(move || match r {
            Ok(v) => done(v),
            Err(e) => {
                log::info!("tarefa: {e}");
                fail(e)
            }
        });
    });
}

/// Roda na thread da interface (de qualquer thread).
pub fn ui(f: impl FnOnce() + Send + 'static) {
    let _ = slint::invoke_from_event_loop(f);
}

static HTTP: OnceLock<reqwest::blocking::Client> = OnceLock::new();

/// Cliente HTTP compartilhado (User-Agent de navegador, 15 s).
pub fn http() -> &'static reqwest::blocking::Client {
    HTTP.get_or_init(|| {
        reqwest::blocking::Client::builder()
            .user_agent(BROWSER_UA)
            // o Cloudflare da Kick barra HTTP/1.1 com cabeçalhos em minúsculas (403)
            .http1_title_case_headers()
            .timeout(Duration::from_secs(15))
            .connect_timeout(Duration::from_secs(10))
            .build()
            .expect("cliente HTTP")
    })
}

pub fn err<E: std::fmt::Display>(e: E) -> String {
    e.to_string()
}

/// "erro tal" -> "Erro tal"
pub fn cap(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

pub fn now() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

pub fn open_url(url: &str) {
    log::info!("abrindo no navegador: {url}");
    if let Err(e) = open::that_detached(url) {
        log::warn!("não deu para abrir o navegador: {e}");
    }
}

/// Número pseudoaleatório (sem dependência extra): xorshift semeado pelo relógio.
pub fn rand_u64() -> u64 {
    static STATE: Mutex<u64> = Mutex::new(0);
    let mut s = STATE.lock().unwrap();
    if *s == 0 {
        *s = (now() * 1e9) as u64 ^ ((std::process::id() as u64) << 32) | 1;
    }
    let mut x = *s;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *s = x;
    x
}

pub fn rand_range(lo: u64, hi: u64) -> u64 {
    lo + rand_u64() % (hi - lo + 1)
}

pub fn rand_string(n: usize, alphabet: &[u8]) -> String {
    (0..n).map(|_| alphabet[(rand_u64() % alphabet.len() as u64) as usize] as char).collect()
}

// ------------------------------------------------------------------ log

struct Logger {
    file: Mutex<Option<std::fs::File>>,
    path: std::path::PathBuf,
    level: log::LevelFilter,
}

impl log::Log for Logger {
    fn enabled(&self, m: &log::Metadata) -> bool {
        m.level() <= self.level
            && (m.target().starts_with("telespec") || m.level() <= log::Level::Warn)
    }
    fn log(&self, r: &log::Record) {
        if !self.enabled(r.metadata()) {
            return;
        }
        let t = now() as i64;
        let (h, m, s) = ((t / 3600 + 21) % 24, (t / 60) % 60, t % 60); // UTC-3 (Brasília)
        let target = r.target().strip_prefix("telespec::").unwrap_or(r.target());
        let line = format!("{h:02}:{m:02}:{s:02} {target}: {}\n", r.args());
        eprint!("{line}");
        let mut f = self.file.lock().unwrap();
        if let Some(file) = f.as_mut() {
            let _ = file.write_all(line.as_bytes());
            if file.metadata().map(|m| m.len()).unwrap_or(0) > 2_000_000 {
                let old = self.path.with_extension("log.1");
                let _ = std::fs::rename(&self.path, old);
                *f = std::fs::File::create(&self.path).ok();
            }
        }
    }
    fn flush(&self) {}
}

pub fn init_log() {
    let path = crate::config::log_file();
    let _ = std::fs::create_dir_all(path.parent().unwrap());
    let file = std::fs::OpenOptions::new().create(true).append(true).open(&path).ok();
    let level = if std::env::var_os("TELESPEC_DEBUG").is_some() { log::LevelFilter::Debug } else { log::LevelFilter::Info };
    let logger = Box::leak(Box::new(Logger { file: Mutex::new(file), path, level }));
    let _ = log::set_logger(logger);
    log::set_max_level(level);
    std::panic::set_hook(Box::new(|p| log::error!("pânico: {p}")));
}
