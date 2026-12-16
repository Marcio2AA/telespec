//! Windows: lê a sessão logada do navegador (Firefox e família: cookies em texto puro; Chrome, Edge,
//! Brave, Vivaldi, Opera, Chromium: cookies cifrados com AES-256-GCM, chave protegida pelo DPAPI
//! do usuário). Os cookies "v20" (criptografia presa ao app, Chrome/Edge 127+) NÃO dá para ler:
//! nesses casos a mensagem manda usar o Firefox ou a Conta Google pelo app.

use super::*;
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Family {
    Firefox,
    Chromium,
}

/// (id para casar com o ProgId do navegador padrão, nome, família, "base" (R = Roaming, L = Local), subpasta)
const BROWSERS: [(&str, &str, Family, char, &str); 11] = [
    ("firefox", "Firefox", Family::Firefox, 'R', "Mozilla\\Firefox"),
    ("zen", "Zen", Family::Firefox, 'R', "zen"),
    ("librewolf", "LibreWolf", Family::Firefox, 'R', "librewolf"),
    ("floorp", "Floorp", Family::Firefox, 'R', "Floorp"),
    ("waterfox", "Waterfox", Family::Firefox, 'R', "Waterfox"),
    ("chrome", "Chrome", Family::Chromium, 'L', "Google\\Chrome\\User Data"),
    ("edge", "Edge", Family::Chromium, 'L', "Microsoft\\Edge\\User Data"),
    ("brave", "Brave", Family::Chromium, 'L', "BraveSoftware\\Brave-Browser\\User Data"),
    ("chromium", "Chromium", Family::Chromium, 'L', "Chromium\\User Data"),
    ("vivaldi", "Vivaldi", Family::Chromium, 'L', "Vivaldi\\User Data"),
    ("opera", "Opera", Family::Chromium, 'R', "Opera Software\\Opera Stable"),
];

fn root_of(b: &(&str, &str, Family, char, &str)) -> Option<PathBuf> {
    let var = if b.3 == 'R' { "APPDATA" } else { "LOCALAPPDATA" };
    let p = PathBuf::from(std::env::var_os(var)?).join(b.4);
    p.is_dir().then_some(p)
}

/// Índice (em BROWSERS) do navegador padrão, pelo ProgId do https no registro.
fn default_index() -> Option<usize> {
    use std::os::windows::process::CommandExt;
    let out = std::process::Command::new("reg")
        .args([
            "query",
            r"HKCU\Software\Microsoft\Windows\Shell\Associations\UrlAssociations\https\UserChoice",
            "/v",
            "ProgId",
        ])
        .creation_flags(0x0800_0000) // sem janela de console
        .output()
        .ok()?;
    let t = String::from_utf8_lossy(&out.stdout).to_lowercase();
    let t = t.replace("chromehtml", "chrome").replace("msedgehtm", "edge").replace("bravehtml", "brave").replace("operastable", "opera");
    BROWSERS.iter().position(|b| t.contains(b.0))
}

pub fn default_browser_name() -> String {
    default_index().map(|i| BROWSERS[i].1.to_string()).unwrap_or_else(|| "navegador padrão".into())
}

struct TempDir(PathBuf);
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Copia um arquivo aberto por outro programa (compartilhamento total, como o navegador deixa).
fn copy_shared(src: &Path, dst: &Path) -> std::io::Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    let mut f = std::fs::OpenOptions::new().read(true).share_mode(0x1 | 0x2 | 0x4).open(src)?;
    let mut o = std::fs::File::create(dst)?;
    std::io::copy(&mut f, &mut o)?;
    Ok(())
}

/// Lê o SQLite mesmo com o navegador aberto: copia o arquivo (e -wal/-shm) e abre a cópia.
fn read_locked<T>(
    db: &Path,
    query: &str,
    row: impl Fn(&rusqlite::Row) -> rusqlite::Result<T>,
) -> Result<Vec<T>, String> {
    let tmp = TempDir(std::env::temp_dir().join(format!(
        "telespec-cookies-{}-{}",
        std::process::id(),
        telespec_core::util::rand_string(8, b"abcdefghijklmnopqrstuvwxyz0123456789")
    )));
    std::fs::create_dir_all(&tmp.0).map_err(|e| e.to_string())?;
    let dst = tmp.0.join("db.sqlite");
    copy_shared(db, &dst).map_err(|e| format!("não deu para copiar os cookies (feche o navegador e tente de novo): {e}"))?;
    for suf in ["-wal", "-shm"] {
        let src = PathBuf::from(format!("{}{suf}", db.display()));
        if src.exists() {
            let _ = copy_shared(&src, Path::new(&format!("{}{suf}", dst.display())));
        }
    }
    let flags = rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let con = rusqlite::Connection::open_with_flags(&dst, flags).map_err(|e| e.to_string())?;
    con.busy_timeout(Duration::from_secs(5)).map_err(|e| e.to_string())?;
    let mut st = con.prepare(query).map_err(|e| e.to_string())?;
    let rows = st.query_map([], row).map_err(|e| e.to_string())?;
    rows.collect::<rusqlite::Result<Vec<T>>>().map_err(|e| e.to_string())
}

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

fn mtime(p: &Path) -> std::time::SystemTime {
    std::fs::metadata(p).and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH)
}

/// cookies.sqlite de todos os perfis, do menos recente ao mais recente (o último a ser lido vence).
fn firefox_dbs(root: &Path) -> Vec<PathBuf> {
    let mut dbs: Vec<PathBuf> = Vec::new();
    for base in [root.to_path_buf(), root.join("Profiles")] {
        for e in std::fs::read_dir(&base).into_iter().flatten().flatten() {
            let db = e.path().join("cookies.sqlite");
            if db.is_file() && !dbs.contains(&db) {
                dbs.push(db);
            }
        }
    }
    dbs.sort_by_key(|p| mtime(p));
    dbs
}

fn chromium_dbs(root: &Path) -> Vec<PathBuf> {
    let mut profs = vec![".".to_string(), "Default".to_string()]; // "." = Opera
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
        for name in ["Network\\Cookies", "Cookies"] {
            let db = root.join(&prof).join(name);
            if db.is_file() {
                dbs.push(db);
            }
        }
    }
    dbs
}

fn firefox_sessions(dbs: &[PathBuf]) -> Sessions {
    let mut found = Sessions::default();
    let q = format!("SELECT host, name, value FROM moz_cookies WHERE name IN ({}) ORDER BY lastAccessed", all_names_sql());
    for db in dbs {
        match read_locked(db, &q, |r| Ok((col_text(r, 0)?, col_text(r, 1)?, col_text(r, 2)?))) {
            Ok(rows) => {
                for (host, name, value) in rows {
                    put(&mut found, &host, &name, &value, false);
                }
            }
            Err(e) => log::info!("cookies de {}: {e}", db.display()),
        }
    }
    found
}

/// Desprotege com o DPAPI do usuário atual.
fn dpapi(data: &[u8]) -> Option<Vec<u8>> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{CRYPT_INTEGER_BLOB, CryptUnprotectData};
    let input = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as *mut u8 };
    let mut out = CRYPT_INTEGER_BLOB { cbData: 0, pbData: std::ptr::null_mut() };
    // SAFETY: `input` aponta para `data`, que vive durante a chamada; a saída é copiada e liberada com LocalFree.
    unsafe {
        let ok = CryptUnprotectData(&input, std::ptr::null_mut(), std::ptr::null(), std::ptr::null(), std::ptr::null(), 0, &mut out);
        if ok == 0 || out.pbData.is_null() {
            return None;
        }
        let v = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        LocalFree(out.pbData as *mut core::ffi::c_void);
        Some(v)
    }
}

/// Chave AES-256 do navegador (Local State -> os_crypt.encrypted_key, protegida pelo DPAPI).
fn chromium_key(root: &Path) -> Option<[u8; 32]> {
    use base64::Engine;
    let text = std::fs::read_to_string(root.join("Local State")).ok()?;
    let v: serde_json::Value = serde_json::from_str(&text).ok()?;
    let enc = base64::engine::general_purpose::STANDARD.decode(v["os_crypt"]["encrypted_key"].as_str()?).ok()?;
    let key = dpapi(enc.strip_prefix(b"DPAPI")?)?;
    key.try_into().ok()
}

enum Plain {
    Ok(String),
    /// cookie "v20" (criptografia presa ao app do navegador)
    AppBound,
    Fail,
}

fn decrypt(key: &[u8; 32], host: &str, enc: &[u8]) -> Plain {
    use aes_gcm::aead::{Aead, KeyInit};
    use sha2::Digest;
    if enc.starts_with(b"v20") {
        return Plain::AppBound;
    }
    if !(enc.starts_with(b"v10") || enc.starts_with(b"v11")) || enc.len() < 3 + 12 + 16 {
        return Plain::Fail;
    }
    let Ok(c) = aes_gcm::Aes256Gcm::new_from_slice(key) else { return Plain::Fail };
    let Ok(raw) = c.decrypt(aes_gcm::Nonce::from_slice(&enc[3..15]), &enc[15..]) else { return Plain::Fail };
    // bancos novos (versão 24+): 32 bytes do SHA-256 do domínio antes do valor
    let body = if raw.len() >= 32 && raw[..32] == sha2::Sha256::digest(host.as_bytes())[..] { &raw[32..] } else { &raw[..] };
    Plain::Ok(String::from_utf8_lossy(body).into_owned())
}

/// (cookies achados, havia cookies "v20" que não dá para ler)
fn chromium_sessions(root: &Path) -> (Sessions, bool) {
    let mut found = Sessions::default();
    let dbs = chromium_dbs(root);
    if dbs.is_empty() {
        return (found, false);
    }
    let key = chromium_key(root);
    let q = format!("SELECT host_key, name, encrypted_value, value FROM cookies WHERE name IN ({})", all_names_sql());
    let mut app_bound = false;
    for db in &dbs {
        let rows = match read_locked(db, &q, |r| Ok((col_text(r, 0)?, col_text(r, 1)?, col_blob(r, 2)?, col_text(r, 3)?))) {
            Ok(r) => r,
            Err(e) => {
                log::info!("cookies de {}: {e}", db.display());
                continue;
            }
        };
        for (host, name, enc, plain) in rows {
            let v = if !plain.is_empty() {
                plain
            } else {
                match key.as_ref().map(|k| decrypt(k, &host, &enc)) {
                    Some(Plain::Ok(s)) => s,
                    Some(Plain::AppBound) => {
                        app_bound = true;
                        String::new()
                    }
                    _ => String::new(),
                }
            };
            put(&mut found, &host, &name, &v, false);
        }
    }
    (found, app_bound)
}

pub fn read_default_browser_sessions() -> Res<Sessions> {
    let def = default_index();
    // o padrão primeiro; depois os outros instalados
    let mut order: Vec<usize> = def.into_iter().collect();
    order.extend((0..BROWSERS.len()).filter(|i| Some(*i) != def));
    let mut found = Sessions::default();
    let mut any_profile = false;
    let mut app_bound: Vec<&str> = Vec::new();
    for i in order {
        let b = &BROWSERS[i];
        let Some(root) = root_of(b) else { continue };
        any_profile = true;
        let got = match b.2 {
            Family::Firefox => firefox_sessions(&firefox_dbs(&root)),
            Family::Chromium => {
                let (s, ab) = chromium_sessions(&root);
                if ab && s.youtube.is_empty() {
                    app_bound.push(b.1);
                }
                s
            }
        };
        // a primeira plataforma achada vale (o padrão tem prioridade); o YouTube vem inteiro de um só navegador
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
    let found = finish(found);
    if found.is_empty() {
        if !app_bound.is_empty() {
            return Err(format!(
                "o {} protege os cookies de um jeito que o TeleSpec não consegue ler. Entre no youtube.com no Firefox e importe de novo, ou use a opção 2 (Conta Google pelo seu app)",
                app_bound.join(" e o ")
            ));
        }
        if !any_profile {
            return Err("não achei nenhum navegador com perfil (Firefox, Chrome, Edge, Brave…); abra o navegador e entre no site antes".into());
        }
    }
    Ok(found)
}
