//! Configuração e tokens em ~/.config/telespec/ (arquivos com permissão 600), no mesmo formato
//! do Palco. Na primeira vez, copia a pasta do Palco (~/.config/palco): login, favoritos,
//! sessões e preferências continuam valendo.

use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};

pub fn dir() -> PathBuf {
    if let Ok(d) = std::env::var("TELESPEC_CONFIG_DIR") {
        return PathBuf::from(d);
    }
    base_config().join("telespec")
}

/// Pasta das configurações: ~/.config (Linux e macOS, como o Palco) ou %APPDATA% (Windows).
fn base_config() -> PathBuf {
    if cfg!(windows) {
        return std::env::var("APPDATA").map(PathBuf::from).unwrap_or_else(|_| home().join("AppData").join("Roaming"));
    }
    std::env::var("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| home().join(".config"))
}

pub fn home() -> PathBuf {
    let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(var).map(PathBuf::from).unwrap_or_else(std::env::temp_dir)
}

/// Cache e log: ~/.cache/telespec ou %LOCALAPPDATA%\telespec (Windows).
pub fn cache_dir() -> PathBuf {
    if cfg!(windows) {
        return std::env::var("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|_| home().join("AppData").join("Local"))
            .join("telespec");
    }
    std::env::var("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| home().join(".cache"))
        .join("telespec")
}

pub fn log_file() -> PathBuf {
    std::env::var("TELESPEC_LOG").map(PathBuf::from).unwrap_or_else(|_| cache_dir().join("telespec.log"))
}

/// Logins OAuth que NÃO são copiados do Palco: o token de renovação vale uma vez só, então o
/// app que renovasse primeiro derrubaria o login do outro (aconteceu com a Twitch).
const NOT_COPIED: [&str; 3] = ["tokens.json", "kick_tokens.json", "youtube_tokens.json"];

/// Primeira vez como TeleSpec: copia a configuração do Palco (ou do Twitch Player, nome antigo),
/// menos os logins OAuth (NOT_COPIED): esses o usuário refaz no TeleSpec.
pub fn migrate() {
    let d = dir();
    if d.exists() {
        return;
    }
    for old in ["palco", "twitch-player"] {
        let src = base_config().join(old);
        if src.is_dir() {
            if copy_dir(&src, &d).is_ok() {
                log::info!("configuração copiada de {}", src.display());
            }
            return;
        }
    }
}

fn copy_dir(src: &Path, dst: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    set_private_dir(dst);
    for e in std::fs::read_dir(src)? {
        let e = e?;
        let to = dst.join(e.file_name());
        if NOT_COPIED.iter().any(|n| e.file_name() == *n) {
            continue;
        }
        if e.file_type()?.is_dir() {
            copy_dir(&e.path(), &to)?;
        } else {
            std::fs::copy(e.path(), &to)?;
        }
    }
    Ok(())
}

#[cfg(unix)]
fn set_private_dir(p: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o700));
}
#[cfg(not(unix))]
fn set_private_dir(_: &Path) {}

pub fn path(name: &str) -> PathBuf {
    dir().join(name)
}

pub fn load(name: &str) -> Map<String, Value> {
    std::fs::read_to_string(path(name))
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| match v {
            Value::Object(m) => Some(m),
            _ => None,
        })
        .unwrap_or_default()
}

/// Grava atômico, com permissão 600.
pub fn save(name: &str, data: &Value) {
    let d = dir();
    let _ = std::fs::create_dir_all(&d);
    let p = path(name);
    let tmp = p.with_extension("tmp");
    let text = serde_json::to_string_pretty(data).unwrap_or_default();
    #[cfg(unix)]
    let ok = {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)
            .and_then(|mut f| f.write_all(text.as_bytes()))
            .is_ok()
    };
    #[cfg(not(unix))]
    let ok = std::fs::write(&tmp, text).is_ok();
    if ok {
        let _ = std::fs::rename(&tmp, &p);
    } else {
        log::warn!("não deu para gravar {}", p.display());
    }
}

pub fn remove(name: &str) {
    let _ = std::fs::remove_file(path(name));
}

pub const CONFIG: &str = "config.json";
pub const TOKENS: &str = "tokens.json";
pub const WEB_TOKEN: &str = "web_token.json";
pub const KICK_APP: &str = "kick_app.json";
pub const KICK_EMBED: &str = "kick_embutido.json";
pub const UI_PREFS: &str = "ui.json";
pub const KICK_TOKENS: &str = "kick_tokens.json";
pub const KICK_WEB: &str = "kick_web_token.json";

/// App do Palco na Twitch (cliente público, sem segredo; URL de retorno http://localhost:17563).
pub const TWITCH_CLIENT_ID: &str = "9y76e316zafjjtg3js04ycicmnag6t";

/// config.json: um mapa JSON (as chaves desconhecidas são mantidas, compatível com o Palco).
#[derive(Clone, Default)]
pub struct Config(pub Map<String, Value>);

impl Config {
    pub fn load() -> Self {
        let mut m = Map::new();
        for (k, v) in [
            ("client_id", json!("")),
            ("quality", json!("chunked")),
            ("volume", json!(80)),
            ("chat_visible", json!(true)),
            ("platform", json!("twitch")),
            ("kick_favorites", json!([])),
            ("twitch_favorites", json!([])),
            ("skip_twitch", json!(false)),
        ] {
            m.insert(k.into(), v);
        }
        m.extend(load(CONFIG));
        let cid = std::env::var("TWITCH_CLIENT_ID").unwrap_or_else(|_| TWITCH_CLIENT_ID.into());
        m.insert("client_id".into(), json!(cid));
        Config(m)
    }

    pub fn save(&self) {
        save(CONFIG, &Value::Object(self.0.clone()));
    }

    pub fn str(&self, k: &str) -> String {
        self.0.get(k).and_then(|v| v.as_str()).unwrap_or_default().to_string()
    }
    pub fn bool(&self, k: &str) -> bool {
        self.0.get(k).and_then(|v| v.as_bool()).unwrap_or(false)
    }
    pub fn int(&self, k: &str, def: i64) -> i64 {
        self.0.get(k).and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64))).unwrap_or(def)
    }
    pub fn set(&mut self, k: &str, v: Value) {
        self.0.insert(k.into(), v);
    }
    /// Lista de favoritos de uma plataforma: [{login, name, avatar, ...}]
    pub fn favorites(&self, platform: &str) -> Vec<Map<String, Value>> {
        self.0
            .get(&format!("{platform}_favorites"))
            .and_then(|v| v.as_array())
            .map(|a| a.iter().filter_map(|x| x.as_object().cloned()).collect())
            .unwrap_or_default()
    }
    pub fn set_favorites(&mut self, platform: &str, favs: Vec<Map<String, Value>>) {
        self.0.insert(format!("{platform}_favorites"), Value::Array(favs.into_iter().map(Value::Object).collect()));
    }
}

pub fn load_web_token() -> String {
    load(WEB_TOKEN).get("auth_token").and_then(|v| v.as_str()).unwrap_or_default().to_string()
}
pub fn save_web_token(tok: &str) {
    if tok.is_empty() {
        remove(WEB_TOKEN)
    } else {
        save(WEB_TOKEN, &json!({"auth_token": tok}))
    }
}
pub fn load_kick_web_token() -> String {
    load(KICK_WEB).get("session_token").and_then(|v| v.as_str()).unwrap_or_default().to_string()
}
pub fn save_kick_web_token(tok: &str) {
    if tok.is_empty() {
        remove(KICK_WEB)
    } else {
        save(KICK_WEB, &json!({"session_token": tok}))
    }
}
