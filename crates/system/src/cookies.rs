//! Importa a sessão logada do navegador PADRÃO do sistema (porte do browsercookies.py), para usar
//! na Twitch (anúncios), na Kick (lista de seguidos) e no YouTube sem colar nada à mão.
//!
//! Lê SÓ os cookies de login: `auth-token` (twitch.tv), `session_token` (kick.com) e os de login
//! do Google no youtube.com (SAPISID e afins) — do perfil do próprio usuário; cada um só é enviado
//! ao próprio site. Inspirado no `--cookies-from-browser` do yt-dlp.
//!
//! Suporta a família Firefox (Firefox, Zen, LibreWolf, Floorp, Waterfox; `cookies.sqlite` em texto
//! puro) e a Chromium (Chrome, Chromium, Brave, Edge, Vivaldi, Opera; cookies cifrados com
//! AES-128-CBC, chave "peanuts" (v10) ou a senha do chaveiro (v11)). Também acha perfis Flatpak.
//! Linux e Windows (no Windows, Firefox e família; Chrome/Edge só sem a criptografia presa ao app).
//! O macOS ainda não.

use std::collections::HashMap;
use telespec_core::Res;

/// Cookies de login achados no navegador padrão (vazio = não achou daquela plataforma).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Sessions {
    /// `auth-token` do twitch.tv
    pub twitch: String,
    /// `session_token` do kick.com
    pub kick: String,
    /// cookies de login do Google no youtube.com ({nome: valor}); vazio se não houver login
    pub youtube: HashMap<String, String>,
}

impl Sessions {
    /// Nenhuma plataforma encontrada.
    pub fn is_empty(&self) -> bool {
        self.twitch.is_empty() && self.kick.is_empty() && self.youtube.is_empty()
    }
}

/// Erro da importação (mensagem para o usuário), como o `CookieError` do Palco.
pub type CookieError = String;

/// (plataforma, fim do domínio, nome do cookie)
const TARGETS: [(&str, &str, &str); 2] = [("twitch", ".twitch.tv", "auth-token"), ("kick", "kick.com", "session_token")];
/// YouTube: os cookies de login do Google no domínio youtube.com (ver ytauth.WEB_COOKIES).
const YT_DOMAIN: &str = "youtube.com";
const YT_NAMES: [&str; 16] = [
    "SID", "HSID", "SSID", "APISID", "SAPISID", "__Secure-1PSID", "__Secure-3PSID",
    "__Secure-1PAPISID", "__Secure-3PAPISID", "__Secure-1PSIDTS", "__Secure-3PSIDTS",
    "__Secure-1PSIDCC", "__Secure-3PSIDCC", "SIDCC", "LOGIN_INFO", "PREF",
];

/// Id do .desktop do navegador padrão (ex.: "zen.desktop"), ou "" se não der para descobrir.
pub fn default_browser_id() -> String {
    #[cfg(target_os = "linux")]
    {
        linux::default_browser_id()
    }
    #[cfg(not(target_os = "linux"))]
    {
        String::new()
    }
}

/// Nome amigável do navegador padrão para mostrar na interface.
pub fn default_browser_name() -> String {
    #[cfg(target_os = "linux")]
    {
        linux::default_browser_name()
    }
    #[cfg(windows)]
    {
        windows::default_browser_name()
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        "navegador padrão".into()
    }
}

/// Cookies de login (Twitch, Kick, YouTube) do navegador padrão; erro se não der para ler.
pub fn read_default_browser_sessions() -> Res<Sessions> {
    #[cfg(target_os = "linux")]
    {
        linux::read_default_browser_sessions()
    }
    #[cfg(windows)]
    {
        windows::read_default_browser_sessions()
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        Err("importar a sessão do navegador está disponível só no Linux e no Windows por enquanto".into())
    }
}

/// Guarda o cookie no resultado: Twitch/Kick como texto, YouTube no dicionário.
/// `first_wins`: não sobrescreve o que já foi achado.
fn put(found: &mut Sessions, host: &str, name: &str, value: &str, first_wins: bool) {
    if value.is_empty() {
        return;
    }
    let h = host.trim_start_matches('.');
    if YT_NAMES.contains(&name) && h.ends_with(YT_DOMAIN) {
        if !(first_wins && found.youtube.contains_key(name)) {
            found.youtube.insert(name.into(), value.into());
        }
    } else if let Some(plat) = matches(host, name) {
        let slot = if plat == "twitch" { &mut found.twitch } else { &mut found.kick };
        if !(first_wins && !slot.is_empty()) {
            *slot = value.into();
        }
    }
}

fn matches(host: &str, name: &str) -> Option<&'static str> {
    let h = host.trim_start_matches('.');
    TARGETS
        .iter()
        .find(|(_, domain, cname)| name == *cname && h.ends_with(domain.trim_start_matches('.')))
        .map(|(plat, _, _)| *plat)
}

/// "'auth-token', 'session_token', ..." com todos os nomes de interesse (para o WHERE name IN).
fn all_names_sql() -> String {
    TARGETS
        .iter()
        .map(|t| t.2)
        .chain(YT_NAMES)
        .map(|n| format!("'{n}'"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Sem login no YouTube (SAPISID), os outros cookies do Google não servem.
fn finish(mut found: Sessions) -> Sessions {
    if !(found.youtube.contains_key("SAPISID") || found.youtube.contains_key("__Secure-3PAPISID")) {
        found.youtube.clear();
    }
    found
}

/// Tira o padding PKCS7 e decodifica o valor do cookie do Chromium. Bancos novos (versão 24+)
/// põem os 32 bytes do SHA-256 do domínio antes do valor.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn chromium_plain(host: &str, mut raw: Vec<u8>) -> String {
    use sha2::Digest;
    let Some(&pad) = raw.last() else { return String::new() };
    if pad == 0 || pad as usize > 16 || pad as usize > raw.len() {
        return String::new();
    }
    raw.truncate(raw.len() - pad as usize);
    if raw.len() >= 32 && raw[..32] == sha2::Sha256::digest(host.as_bytes())[..] {
        return String::from_utf8_lossy(&raw[32..]).into_owned();
    }
    match String::from_utf8(raw) {
        Ok(s) => s,
        // Chrome novo: 32 bytes de hash antes (mesmo sem bater com o domínio, como o Palco faz)
        Err(e) => {
            let raw = e.into_bytes();
            String::from_utf8_lossy(raw.get(32..).unwrap_or_default()).replace('\u{FFFD}', "")
        }
    }
}

#[cfg(windows)]
#[path = "cookies_win.rs"]
mod windows;

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::time::Duration;
    use telespec_core::config::home;

    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub(super) enum Family {
        Firefox,
        Chromium,
    }

    /// Por família, (chave, subpasta sob $HOME onde ficam os perfis) — a chave casa o id do .desktop.
    const FIREFOX_ROOTS: [(&str, &str); 5] = [
        ("firefox", ".mozilla/firefox"),
        ("zen", ".zen"),
        ("librewolf", ".librewolf"),
        ("floorp", ".floorp"),
        ("waterfox", ".waterfox"),
    ];
    const CHROMIUM_ROOTS: [(&str, &str); 6] = [
        ("chrome", ".config/google-chrome"),
        ("chromium", ".config/chromium"),
        ("brave", ".config/BraveSoftware/Brave-Browser"),
        ("edge", ".config/microsoft-edge"),
        ("vivaldi", ".config/vivaldi"),
        ("opera", ".config/opera"),
    ];
    /// Subpastas de dados do navegador dentro de um app Flatpak (~/.var/app/<id>/).
    const FLATPAK_FIREFOX: [&str; 5] = [".zen", ".mozilla/firefox", ".librewolf", ".floorp", ".waterfox"];
    const FLATPAK_CHROMIUM: [&str; 6] = [
        "config/google-chrome",
        "config/chromium",
        "config/BraveSoftware/Brave-Browser",
        "config/microsoft-edge",
        "config/vivaldi",
        "config/opera",
    ];

    /// Roda um comando com limite de tempo; devolve (saiu com sucesso, saída padrão).
    fn run_timeout(cmd: &str, args: &[&str], secs: u64) -> Option<(bool, Vec<u8>)> {
        let mut child = Command::new(cmd)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let mut out = child.stdout.take()?;
        let reader = std::thread::spawn(move || {
            let mut v = Vec::new();
            let _ = std::io::Read::read_to_end(&mut out, &mut v);
            v
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(secs);
        let status = loop {
            match child.try_wait() {
                Ok(Some(s)) => break s,
                Ok(None) if std::time::Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
            }
        };
        Some((status.success(), reader.join().unwrap_or_default()))
    }

    pub fn default_browser_id() -> String {
        let cmds: [(&str, &[&str]); 2] =
            [("xdg-settings", &["get", "default-web-browser"]), ("xdg-mime", &["query", "default", "x-scheme-handler/https"])];
        for (cmd, args) in cmds {
            if let Some((_, out)) = run_timeout(cmd, args, 5) {
                let s = String::from_utf8_lossy(&out);
                if let Some(line) = s.trim().lines().next() {
                    let line = line.trim();
                    if !line.is_empty() {
                        return line.to_string();
                    }
                }
            }
        }
        String::new()
    }

    pub fn default_browser_name() -> String {
        let raw = default_browser_id();
        if let Some((_, key)) = family_key(&raw) {
            return telespec_core::util::cap(key);
        }
        if raw.is_empty() { "navegador padrão".into() } else { desktop_name(&raw) }
    }

    pub(super) fn family_key(browser_id: &str) -> Option<(Family, &'static str)> {
        let bid = browser_id.to_lowercase();
        if let Some((key, _)) = FIREFOX_ROOTS.iter().find(|(k, _)| bid.contains(k)) {
            return Some((Family::Firefox, key));
        }
        CHROMIUM_ROOTS.iter().find(|(k, _)| bid.contains(k)).map(|(k, _)| (Family::Chromium, *k))
    }

    fn flatpak_base(browser_id: &str) -> Option<PathBuf> {
        let appid = browser_id.strip_suffix(".desktop").unwrap_or(browser_id);
        if appid.is_empty() {
            return None;
        }
        let base = home().join(".var/app").join(appid);
        base.is_dir().then_some(base)
    }

    /// Nome do app no .desktop do navegador (ex.: "Blanc-1.45.1.AppImage" -> "Blanc").
    pub(super) fn desktop_name(browser_id: &str) -> String {
        let bare = browser_id.strip_suffix(".desktop").unwrap_or(browser_id);
        let mut name = bare.to_string();
        for d in [home().join(".local/share/applications"), PathBuf::from("/usr/share/applications")] {
            let f = d.join(browser_id);
            if f.is_file() {
                if let Ok(bytes) = std::fs::read(&f) {
                    let text = String::from_utf8_lossy(&bytes);
                    if let Some(l) = text.lines().find(|l| l.starts_with("Name=")) {
                        name = l[5..].trim().to_string();
                    }
                }
                break;
            }
        }
        clean_app_name(&name, bare)
    }

    pub(super) fn clean_app_name(name: &str, fallback: &str) -> String {
        let re = regex::Regex::new(r"(?i)[-_ ]?(\d+(\.\d+)*)?([-_.]?(x86_64|amd64))?(\.appimage)?$").unwrap();
        let n = re.replace(name, "").trim().to_string();
        if n.is_empty() { fallback.to_string() } else { n }
    }

    /// Navegador fora da lista (ex.: um baseado em Electron/Chromium instalado como AppImage):
    /// procura a pasta do perfil pelo nome do app e descobre a família pelo que tem dentro.
    fn guess_unknown(browser_id: &str) -> Option<(Family, String, Vec<PathBuf>)> {
        let name = desktop_name(browser_id);
        let low = name.to_lowercase();
        let mut variants = vec![name.clone(), low.clone(), telespec_core::util::cap(&low), format!(".{low}")];
        variants.dedup();
        for base in [home().join(".config"), home()] {
            for n in &variants {
                let root = base.join(n);
                if !root.is_dir() {
                    continue;
                }
                if root.join("profiles.ini").is_file() {
                    return Some((Family::Firefox, name, vec![root]));
                }
                if root.join("Cookies").is_file() || root.join("Network/Cookies").is_file() || root.join("Default").is_dir() {
                    return Some((Family::Chromium, name, vec![root]));
                }
            }
        }
        None
    }

    /// (família, chave para o chaveiro, pastas de perfil candidatas) do navegador padrão.
    fn roots_for(browser_id: &str) -> Res<(Family, String, Vec<PathBuf>)> {
        let Some((family, key)) = family_key(browser_id) else {
            let Some((family, name, roots)) = guess_unknown(browser_id) else {
                let b = if browser_id.is_empty() { "desconhecido" } else { browser_id };
                return Err(format!("navegador '{b}' ainda não é suportado"));
            };
            log::info!("navegador desconhecido {browser_id}: família {family:?} em {}", roots[0].display());
            return Ok((family, name, roots));
        };
        let (natives, flatpak): (Vec<&str>, &[&str]) = match family {
            Family::Firefox => (FIREFOX_ROOTS.iter().filter(|r| r.0 == key).map(|r| r.1).collect(), &FLATPAK_FIREFOX),
            Family::Chromium => (CHROMIUM_ROOTS.iter().filter(|r| r.0 == key).map(|r| r.1).collect(), &FLATPAK_CHROMIUM),
        };
        let mut roots: Vec<PathBuf> = natives.iter().map(|s| home().join(s)).filter(|p| p.is_dir()).collect();
        if let Some(base) = flatpak_base(browser_id) {
            // instalado por Flatpak
            roots.extend(flatpak.iter().map(|s| base.join(s)).filter(|p| p.is_dir()));
        }
        Ok((family, key.to_string(), roots))
    }

    /// Seções de um .ini na ordem do arquivo: [(nome, [(chave minúscula, valor)])].
    fn parse_ini(text: &str) -> Vec<(String, Vec<(String, String)>)> {
        let mut out: Vec<(String, Vec<(String, String)>)> = Vec::new();
        for line in text.lines() {
            let l = line.trim();
            if l.is_empty() || l.starts_with('#') || l.starts_with(';') {
                continue;
            }
            if l.starts_with('[') && l.ends_with(']') {
                out.push((l[1..l.len() - 1].to_string(), Vec::new()));
            } else if let (Some((k, v)), Some(sec)) = (l.split_once('='), out.last_mut()) {
                sec.1.push((k.trim().to_lowercase(), v.trim().to_string()));
            }
        }
        out
    }

    /// Perfis de um profiles.ini, o em uso primeiro (seção [Install*] → Default).
    pub(super) fn firefox_profiles(text: &str) -> Vec<String> {
        let secs = parse_ini(text);
        let get = |kv: &Vec<(String, String)>, k: &str| kv.iter().find(|(a, _)| a == k).map(|(_, v)| v.clone());
        let truthy =
            |v: Option<String>| matches!(v.map(|s| s.to_lowercase()).as_deref(), Some("1" | "yes" | "true" | "on"));
        let mut order: Vec<String> = Vec::new();
        let mut add = |p: Option<String>| {
            if let Some(p) = p.filter(|p| !p.is_empty() && !order.contains(p)) {
                order.push(p);
            }
        };
        for (name, kv) in &secs {
            if name.starts_with("Install") {
                add(get(kv, "default"));
            }
        }
        for (name, kv) in &secs {
            if name.starts_with("Profile") && truthy(get(kv, "default")) {
                add(get(kv, "path"));
            }
        }
        for (name, kv) in &secs {
            if name.starts_with("Profile") {
                add(get(kv, "path"));
            }
        }
        order
    }

    fn firefox_dbs(root: &Path) -> Vec<PathBuf> {
        let mut dbs = Vec::new();
        if let Ok(text) = std::fs::read_to_string(root.join("profiles.ini")) {
            for prof in firefox_profiles(&text) {
                let db = root.join(prof).join("cookies.sqlite");
                if db.is_file() {
                    dbs.push(db);
                }
            }
        }
        // garantia: qualquer perfil
        let mut extra: Vec<PathBuf> = std::fs::read_dir(root)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path().join("cookies.sqlite"))
            .filter(|p| p.is_file())
            .collect();
        extra.sort();
        for db in extra {
            if !dbs.contains(&db) {
                dbs.push(db);
            }
        }
        dbs
    }

    fn chromium_dbs(root: &Path) -> Vec<PathBuf> {
        let mut profs = vec![".".to_string(), "Default".to_string()]; // "." = Electron
        let mut others: Vec<String> = std::fs::read_dir(root)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| n.starts_with("Profile "))
            .collect();
        others.sort();
        profs.extend(others);
        let mut dbs = Vec::new();
        for prof in profs {
            for name in ["Cookies", "Network/Cookies"] {
                let db = root.join(&prof).join(name);
                if db.is_file() {
                    dbs.push(db);
                }
            }
        }
        dbs
    }

    /// Pasta temporária apagada ao sair do escopo.
    struct TempDir(PathBuf);
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Lê o SQLite mesmo com o navegador aberto: copia o arquivo (e -wal/-shm) e abre a cópia.
    fn read_locked<T>(
        db: &Path,
        query: &str,
        row: impl Fn(&rusqlite::Row) -> rusqlite::Result<T>,
    ) -> Result<Vec<T>, String> {
        use std::os::unix::fs::DirBuilderExt;
        let tmp = TempDir(std::env::temp_dir().join(format!(
            "telespec-cookies-{}-{}",
            std::process::id(),
            telespec_core::util::rand_string(8, b"abcdefghijklmnopqrstuvwxyz0123456789")
        )));
        std::fs::DirBuilder::new().mode(0o700).create(&tmp.0).map_err(|e| e.to_string())?;
        let dst = tmp.0.join("db.sqlite");
        std::fs::copy(db, &dst).map_err(|e| e.to_string())?;
        for suf in ["-wal", "-shm"] {
            let src = PathBuf::from(format!("{}{suf}", db.display()));
            if src.exists() {
                std::fs::copy(&src, format!("{}{suf}", dst.display())).map_err(|e| e.to_string())?;
            }
        }
        let flags = rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let con = rusqlite::Connection::open_with_flags(&dst, flags).map_err(|e| e.to_string())?;
        con.busy_timeout(Duration::from_secs(5)).map_err(|e| e.to_string())?;
        let mut st = con.prepare(query).map_err(|e| e.to_string())?;
        let rows = st.query_map([], row).map_err(|e| e.to_string())?;
        rows.collect::<rusqlite::Result<Vec<T>>>().map_err(|e| e.to_string())
    }

    /// Texto de uma coluna que pode vir como TEXT ou BLOB (ou NULL).
    fn col_text(r: &rusqlite::Row, i: usize) -> rusqlite::Result<String> {
        use rusqlite::types::ValueRef;
        Ok(match r.get_ref(i)? {
            ValueRef::Text(t) | ValueRef::Blob(t) => String::from_utf8_lossy(t).into_owned(),
            ValueRef::Integer(n) => n.to_string(),
            ValueRef::Real(f) => f.to_string(),
            ValueRef::Null => String::new(),
        })
    }

    fn col_blob(r: &rusqlite::Row, i: usize) -> rusqlite::Result<Vec<u8>> {
        use rusqlite::types::ValueRef;
        Ok(match r.get_ref(i)? {
            ValueRef::Text(t) | ValueRef::Blob(t) => t.to_vec(),
            _ => Vec::new(),
        })
    }

    fn firefox_sessions(dbs: &[PathBuf]) -> Sessions {
        let mut found = Sessions::default();
        let q = format!(
            "SELECT host, name, value FROM moz_cookies WHERE name IN ({}) ORDER BY lastAccessed",
            all_names_sql()
        );
        for db in dbs {
            let rows = match read_locked(db, &q, |r| Ok((col_text(r, 0)?, col_text(r, 1)?, col_text(r, 2)?))) {
                Ok(r) => r,
                Err(e) => {
                    log::info!("cookies de {}: {e}", db.display());
                    continue;
                }
            };
            for (host, name, value) in rows {
                put(&mut found, &host, &name, &value, false); // o acessado por último fica (ORDER BY)
            }
        }
        found
    }

    fn chromium_sessions(dbs: &[PathBuf], browser_key: &str) -> Sessions {
        let mut found = Sessions::default();
        if dbs.is_empty() {
            return found;
        }
        let dec = Decryptor::new(browser_key);
        let q = format!(
            "SELECT host_key, name, encrypted_value, value FROM cookies WHERE name IN ({})",
            all_names_sql()
        );
        for db in dbs {
            let rows = match read_locked(db, &q, |r| {
                Ok((col_text(r, 0)?, col_text(r, 1)?, col_blob(r, 2)?, col_text(r, 3)?))
            }) {
                Ok(r) => r,
                Err(e) => {
                    log::info!("cookies de {}: {e}", db.display());
                    continue;
                }
            };
            for (host, name, enc, plain) in rows {
                let v = if plain.is_empty() { dec.decrypt(&host, &enc) } else { plain };
                put(&mut found, &host, &name, &v, false);
            }
        }
        found
    }

    /// Decifra o encrypted_value do Chromium (Linux: AES-128-CBC, IV de 16 espaços).
    pub(super) struct Decryptor {
        v10: [u8; 16],
        v11: Option<[u8; 16]>,
    }

    /// Chave AES do Chromium no Linux: PBKDF2-SHA1(senha, "saltysalt", 1 iteração, 16 bytes).
    pub(super) fn derive_key(password: &[u8]) -> [u8; 16] {
        let mut k = [0u8; 16];
        pbkdf2::pbkdf2_hmac::<sha1::Sha1>(password, b"saltysalt", 1, &mut k);
        k
    }

    impl Decryptor {
        fn new(browser_key: &str) -> Self {
            let v11 = keyring_password(browser_key).map(|pw| derive_key(&pw)); // cookies v11 (senha do chaveiro)
            if v11.is_none() {
                log::info!("sem a senha do chaveiro: só os cookies v10 dão para ler");
            }
            Decryptor { v10: derive_key(b"peanuts"), v11 }
        }

        #[cfg(test)]
        pub(super) fn with_keys(v10: [u8; 16], v11: Option<[u8; 16]>) -> Self {
            Decryptor { v10, v11 }
        }

        pub(super) fn decrypt(&self, host: &str, enc: &[u8]) -> String {
            use aes::cipher::{BlockModeDecrypt, KeyIvInit};
            if enc.len() < 3 {
                return String::new();
            }
            let key = match &enc[..3] {
                b"v10" => self.v10,
                b"v11" => match self.v11 {
                    Some(k) => k,
                    None => return String::new(),
                },
                _ => return String::new(),
            };
            let body = &enc[3..];
            if body.is_empty() || !body.len().is_multiple_of(16) {
                return String::new();
            }
            let mut buf = body.to_vec();
            let dec = cbc::Decryptor::<aes::Aes128>::new(&key.into(), &[b' '; 16].into());
            if dec.decrypt_padded::<aes::cipher::block_padding::NoPadding>(&mut buf).is_err() {
                return String::new();
            }
            chromium_plain(host, buf)
        }
    }

    /// KDE com KWallet: o Chromium/Electron guarda a senha na pasta "Chromium Keys".
    fn kwallet_password(want: &str) -> Option<Vec<u8>> {
        let (ok, out) =
            run_timeout("kwallet-query", &["--read-password", want, "--folder", "Chromium Keys", "kdewallet"], 20)?;
        let out = out.trim_ascii().to_vec();
        if ok && !out.is_empty() && !out.to_ascii_lowercase().starts_with(b"failed to read") {
            return Some(out);
        }
        None
    }

    fn keyring_password(browser_key: &str) -> Option<Vec<u8>> {
        let label = match browser_key {
            "chrome" => "Chrome",
            "chromium" | "vivaldi" | "opera" | "" => "Chromium",
            "brave" => "Brave",
            "edge" => "Microsoft Edge",
            other => other,
        };
        let want = format!("{label} Safe Storage");
        let mut wants = vec![want.clone()];
        if want != "Chromium Safe Storage" {
            wants.push("Chromium Safe Storage".into());
        }
        match secret_service_password(&wants) {
            Ok(Some(pw)) => return Some(pw),
            Ok(None) => {}
            // sem D-Bus/chaveiro: tenta a KWallet
            Err(e) => log::info!("chaveiro (Secret Service) indisponível: {e}"),
        }
        wants.iter().find_map(|w| kwallet_password(w))
    }

    /// Procura a senha pelo rótulo na coleção padrão do Secret Service (D-Bus, sessão "plain").
    fn secret_service_password(wants: &[String]) -> Result<Option<Vec<u8>>, String> {
        use zbus::blocking::{Connection, Proxy};
        use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};
        const DEST: &str = "org.freedesktop.secrets";
        let e = |x: zbus::Error| x.to_string();
        let conn = Connection::session().map_err(e)?;
        let proxy = |path: &str, iface: &'static str| Proxy::new(&conn, DEST, path.to_string(), iface).map_err(e);
        let service = proxy("/org/freedesktop/secrets", "org.freedesktop.Secret.Service")?;
        let (_, session): (OwnedValue, OwnedObjectPath) =
            service.call("OpenSession", &("plain", Value::from(""))).map_err(e)?;
        let close = || {
            if let Ok(s) = proxy(session.as_str(), "org.freedesktop.Secret.Session") {
                let _ = s.call_method("Close", &());
            }
        };
        let alias: OwnedObjectPath = service.call("ReadAlias", &("default",)).map_err(e)?;
        let col_path = if alias.as_str() == "/" {
            "/org/freedesktop/secrets/aliases/default".to_string()
        } else {
            alias.as_str().to_string()
        };
        let col = proxy(&col_path, "org.freedesktop.Secret.Collection")?;
        if col.get_property::<bool>("Locked").unwrap_or(false) {
            let target = OwnedObjectPath::try_from(col_path.clone()).map_err(|x| x.to_string())?;
            let (_, prompt): (Vec<OwnedObjectPath>, OwnedObjectPath) =
                service.call("Unlock", &(vec![target],)).map_err(e)?;
            if prompt.as_str() != "/" {
                let p = proxy(prompt.as_str(), "org.freedesktop.Secret.Prompt")?;
                let mut sig = p.receive_signal("Completed").map_err(e)?;
                p.call_method("Prompt", &("",)).map_err(e)?;
                let _ = sig.next(); // espera o usuário desbloquear (ou cancelar)
            }
        }
        let items: Vec<OwnedObjectPath> = col.get_property("Items").map_err(e)?;
        let mut by_label: HashMap<String, OwnedObjectPath> = HashMap::new();
        for it in items {
            if let Ok(label) = proxy(it.as_str(), "org.freedesktop.Secret.Item")?.get_property::<String>("Label") {
                by_label.entry(label).or_insert(it);
            }
        }
        for w in wants {
            if let Some(it) = by_label.get(w) {
                let item = proxy(it.as_str(), "org.freedesktop.Secret.Item")?;
                let r: zbus::Result<(OwnedObjectPath, Vec<u8>, Vec<u8>, String)> = item.call("GetSecret", &(&session,));
                close();
                return r.map(|(_, _, value, _)| Some(value)).map_err(e);
            }
        }
        close();
        Ok(None)
    }

    /// Teste: lê um navegador da família Chromium por uma pasta de perfil e a chave do chaveiro.
    #[cfg(test)]
    pub(super) fn chromium_root_sessions(root: &Path, key: &str) -> (usize, Sessions) {
        let dbs = chromium_dbs(root);
        (dbs.len(), chromium_sessions(&dbs, key))
    }

    pub fn read_default_browser_sessions() -> Res<Sessions> {
        let bid = default_browser_id();
        let (family, key, roots) = roots_for(&bid)?;
        if roots.is_empty() {
            return Err(format!("não achei o perfil do {} (ele já foi aberto e logado?)", default_browser_name()));
        }
        let mut found = Sessions::default();
        for root in &roots {
            let got = match family {
                Family::Firefox => firefox_sessions(&firefox_dbs(root)),
                Family::Chromium => chromium_sessions(&chromium_dbs(root), &key),
            };
            // como o setdefault do Palco: a primeira pasta que tiver a plataforma vale
            if found.twitch.is_empty() {
                found.twitch = got.twitch;
            }
            if found.kick.is_empty() {
                found.kick = got.kick;
            }
            if found.youtube.is_empty() {
                found.youtube = got.youtube;
            }
        }
        Ok(finish(found))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn put_e_finish() {
        let mut s = Sessions::default();
        put(&mut s, ".twitch.tv", "auth-token", "abc", false);
        put(&mut s, "kick.com", "session_token", "k1", false);
        put(&mut s, ".kick.com", "session_token", "k2", true); // first_wins: fica o k1
        put(&mut s, ".evil.com", "auth-token", "x", false);
        put(&mut s, ".youtube.com", "SID", "s", false);
        put(&mut s, ".google.com", "SAPISID", "g", false); // domínio errado
        assert_eq!(s.twitch, "abc");
        assert_eq!(s.kick, "k1");
        assert_eq!(s.youtube.len(), 1);
        assert!(finish(s.clone()).youtube.is_empty()); // sem SAPISID: some
        put(&mut s, ".youtube.com", "SAPISID", "sap", false);
        assert_eq!(finish(s).youtube.len(), 2);
    }

    #[test]
    fn sql_dos_nomes() {
        let q = all_names_sql();
        assert!(q.starts_with("'auth-token', 'session_token', 'SID'"));
        assert!(q.ends_with("'PREF'"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn profiles_ini() {
        let ini = "[Profile1]\nName=b\nIsRelative=1\nPath=bbb.default\nDefault=1\n\n[Profile0]\nName=a\nPath=aaa.default-release\n\n[Install4F96D1932A9F858E]\nDefault=ccc.zen\nLocked=1\n\n[General]\nStartWithLastProfile=1\n";
        assert_eq!(linux::firefox_profiles(ini), vec!["ccc.zen", "bbb.default", "aaa.default-release"]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn familia_e_nome() {
        use linux::Family;
        assert_eq!(linux::family_key("app.zen_browser.zen.desktop"), Some((Family::Firefox, "zen")));
        assert_eq!(linux::family_key("google-chrome.desktop"), Some((Family::Chromium, "chrome")));
        assert_eq!(linux::family_key("chromium.desktop"), Some((Family::Chromium, "chromium")));
        assert_eq!(linux::family_key("blanc.desktop"), None);
        assert_eq!(linux::clean_app_name("Blanc-1.45.1.AppImage", "x"), "Blanc");
        assert_eq!(linux::clean_app_name("Blanc-1.45.1-x86_64.AppImage", "x"), "Blanc");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn decifra_chromium() {
        use aes::cipher::{BlockModeEncrypt, KeyIvInit};
        use sha2::Digest;
        let key = linux::derive_key(b"peanuts");
        // chave conhecida do Chromium para "peanuts" (a mesma do yt-dlp)
        assert_eq!(hex::encode(key), "fd621fe5a2b402539dfa147ca9272778");
        let enc = |plain: &[u8]| {
            let pad = 16 - plain.len() % 16;
            let mut buf = plain.to_vec();
            buf.extend(std::iter::repeat_n(pad as u8, pad));
            let n = buf.len();
            cbc::Encryptor::<aes::Aes128>::new(&key.into(), &[b' '; 16].into())
                .encrypt_padded::<aes::cipher::block_padding::NoPadding>(&mut buf, n)
                .unwrap();
            [b"v10".as_slice(), &buf].concat()
        };
        let d = linux::Decryptor::with_keys(key, None);
        assert_eq!(d.decrypt(".twitch.tv", &enc(b"tok123")), "tok123");
        // versão nova: SHA-256 do domínio antes do valor
        let mut v = sha2::Sha256::digest(b".twitch.tv").to_vec();
        v.extend_from_slice(b"tok456");
        assert_eq!(d.decrypt(".twitch.tv", &enc(&v)), "tok456");
        // v11 sem a senha do chaveiro: vazio
        let mut v11 = enc(b"x");
        v11[..3].copy_from_slice(b"v11");
        assert_eq!(d.decrypt(".twitch.tv", &v11), "");
    }

    /// Lê de verdade os navegadores Chromium desta máquina (só tamanhos), para provar a decifragem.
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore]
    fn chromium_de_verdade() {
        let h = telespec_core::config::home();
        for (root, key) in [
            (h.join(".config/chromium"), "chromium"),
            (h.join(".var/app/org.chromium.Chromium/config/chromium"), "chromium"),
            (h.join(".var/app/com.google.Chrome/config/google-chrome"), "chrome"),
            (h.join(".var/app/com.microsoft.Edge/config/microsoft-edge"), "edge"),
        ] {
            if !root.is_dir() {
                continue;
            }
            let (n, s) = linux::chromium_root_sessions(&root, key);
            let yt: usize = s.youtube.len();
            let ok = s.youtube.values().chain([&s.twitch, &s.kick]).all(|v| v.chars().all(|c| c.is_ascii_graphic()));
            println!("  valores legíveis (ASCII): {ok}; nomes youtube: {:?}", s.youtube.keys().collect::<Vec<_>>());
            println!(
                "{}: {n} bancos; twitch {} / kick {} / youtube {yt} cookies (bruto, antes do filtro SAPISID)",
                root.strip_prefix(&h).unwrap_or(&root).display(),
                s.twitch.len(),
                s.kick.len()
            );
        }
    }

    /// Lê de verdade o navegador padrão desta máquina (mostra só o que achou e os tamanhos).
    #[test]
    #[ignore]
    fn navegador_de_verdade() {
        println!("navegador padrão: {} ({})", default_browser_name(), default_browser_id());
        let t0 = std::time::Instant::now();
        match read_default_browser_sessions() {
            Ok(s) => {
                let show = |v: &str| if v.is_empty() { "não".to_string() } else { format!("sim ({} caracteres)", v.len()) };
                println!("twitch: {}", show(&s.twitch));
                println!("kick: {}", show(&s.kick));
                let mut names: Vec<_> = s.youtube.iter().map(|(k, v)| format!("{k}:{}", v.len())).collect();
                names.sort();
                println!("youtube: {} cookies [{}]", s.youtube.len(), names.join(", "));
            }
            Err(e) => println!("erro: {e}"),
        }
        println!("tempo: {:?}", t0.elapsed());
    }
}
