//! Atualização automática a partir das releases públicas (github.com/Marcio2AA/telespec-releases),
//! porte do updater.py + ed25519.py do Palco.
//!
//! O CI publica em cada release um manifesto `telespec-update.json` ({version, files: {tipo: {name,
//! sha256, size}}}, opcionalmente "notes") e a assinatura Ed25519 dele (`telespec-update.json.sig`,
//! hex). O app só confia no manifesto se a assinatura bater com PUBLIC_KEY, e só instala um arquivo
//! cujo SHA-256 bata com o manifesto — quem tomasse o repositório público não conseguiria mandar
//! um "update" falso.
//!
//! Instalação por tipo de pacote:
//! * windows-installer: roda o instalador do Inno Setup em modo silencioso e reabre o TeleSpec;
//! * macos-arm64: troca o TeleSpec.app pelo do .dmg novo e reabre;
//! * appimage-x86_64: troca o arquivo .AppImage e reabre;
//! * arch-x86_64: instala o .pkg.tar.zst com `pkexec pacman -U` (o pacman pede a senha) e reabre;
//! * fedora-x86_64: instala o .rpm com `pkexec dnf install` e reabre;
//! * o resto (Nix, zip portátil, código-fonte) só avisa: quem atualiza é o gerenciador de pacotes.
//!
//! Teste: TELESPEC_UPDATE_URL=<base> (no lugar de https://github.com/<repo>/releases),
//! TELESPEC_NO_UPDATE=1 desliga.

use serde_json::Value;
use sha2::Digest;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use telespec_core::Res;

/// Repositório público de onde o app se atualiza.
pub const REPO: &str = "Marcio2AA/telespec-releases";
/// Chave pública Ed25519 que assina os manifestos (própria do TeleSpec; a privada fica em
/// ~/.local/share/telespec-assinatura e no segredo TELESPEC_UPDATE_KEY do repositório).
pub const PUBLIC_KEY: [u8; 32] = hex_key("a7f255f89bbdf551d442c422410cd7b2cbc776ce81fca3c6ff21cc543b06c82f");
/// Nome do manifesto nas releases.
pub const MANIFEST: &str = "telespec-update.json";
/// Intervalo entre checagens automáticas.
pub const CHECK_EVERY: Duration = Duration::from_secs(6 * 3600);
/// Espera antes da primeira checagem automática.
pub const FIRST_CHECK: Duration = Duration::from_secs(15);

const fn hex_key(s: &str) -> [u8; 32] {
    const fn nib(c: u8) -> u8 {
        match c {
            b'0'..=b'9' => c - b'0',
            b'a'..=b'f' => c - b'a' + 10,
            _ => panic!("hex inválido"),
        }
    }
    let b = s.as_bytes();
    let mut out = [0u8; 32];
    let mut i = 0;
    while i < 32 {
        out[i] = nib(b[2 * i]) << 4 | nib(b[2 * i + 1]);
        i += 1;
    }
    out
}

/// Versão deste TeleSpec.
pub fn current_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// Atualização automática ligada (TELESPEC_NO_UPDATE não definido)?
pub fn enabled() -> bool {
    std::env::var_os("TELESPEC_NO_UPDATE").is_none()
}

fn base() -> String {
    std::env::var("TELESPEC_UPDATE_URL")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("https://github.com/{REPO}/releases"))
        .trim_end_matches('/')
        .to_string()
}

/// Página da última release (botão "Abrir página").
pub fn page_url() -> String {
    format!("https://github.com/{REPO}/releases/latest")
}

/// "1.2.3-beta" -> [1, 2, 3] (os 3 primeiros números).
fn vtuple(v: &str) -> Vec<u64> {
    let re = regex::Regex::new(r"\d+").unwrap();
    re.find_iter(v).take(3).filter_map(|m| m.as_str().parse().ok()).collect()
}

/// Confere a assinatura Ed25519 (RFC 8032) de `msg`.
pub fn verify_signature(public: &[u8; 32], msg: &[u8], sig: &[u8]) -> bool {
    use ed25519_dalek::{Signature, Verifier, VerifyingKey};
    let Ok(vk) = VerifyingKey::from_bytes(public) else { return false };
    let Ok(sig) = Signature::from_slice(sig) else { return false };
    vk.verify(msg, &sig).is_ok()
}

/// Confere a assinatura e o formato do manifesto; devolve o JSON dele.
pub fn parse_manifest(body: &[u8], sig_hex: &str) -> Res<Value> {
    let sig = hex::decode(sig_hex.trim()).unwrap_or_default();
    if !verify_signature(&PUBLIC_KEY, body, &sig) {
        return Err("assinatura do manifesto de atualização inválida".into());
    }
    let data: Value = serde_json::from_slice(body).map_err(|e| e.to_string())?;
    let has_version = match data.get("version") {
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Number(_)) => true,
        _ => false,
    };
    if !data.is_object() || !has_version {
        return Err("manifesto de atualização sem versão".into());
    }
    Ok(data)
}

fn value_str(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// Tipo de pacote que este TeleSpec sabe se atualizar sozinho ("" = só avisa).
pub fn install_kind() -> String {
    let exe = std::env::current_exe().unwrap_or_default();
    if cfg!(windows) {
        let dir = exe.parent().map(Path::to_path_buf).unwrap_or_default();
        let has_uninstaller = std::fs::read_dir(&dir)
            .into_iter()
            .flatten()
            .flatten()
            .any(|e| e.file_name().to_string_lossy().to_lowercase().starts_with("unins") && e.file_name().to_string_lossy().to_lowercase().ends_with(".exe"));
        return if has_uninstaller { "windows-installer".into() } else { String::new() }; // zip portátil
    }
    if cfg!(target_os = "macos") && cfg!(target_arch = "aarch64") && mac_app().is_some() {
        return "macos-arm64".into();
    }
    if cfg!(target_os = "linux") {
        if std::env::var_os("APPIMAGE").is_some() {
            return "appimage-x86_64".into();
        }
        if is_pacman_package(&exe) {
            return "arch-x86_64".into();
        }
        if is_rpm_package(&exe) {
            return "fedora-x86_64".into();
        }
    }
    String::new()
}

/// O executável foi instalado pelo pacman (Arch)?
fn is_pacman_package(exe: &Path) -> bool {
    owned_by("/usr/bin/pacman", "-Qqo", exe)
}

/// O executável foi instalado por um .rpm, num sistema com dnf (Fedora)?
fn is_rpm_package(exe: &Path) -> bool {
    Path::new("/usr/bin/dnf").exists() && owned_by("/usr/bin/rpm", "-qf", exe)
}

/// O gerenciador de pacotes `tool` diz que `exe` é de algum pacote?
fn owned_by(tool: &str, query: &str, exe: &Path) -> bool {
    if !Path::new(tool).exists() || !exe.starts_with("/usr/") {
        return false;
    }
    std::process::Command::new(tool)
        .arg(query)
        .arg(exe)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn mac_app() -> Option<PathBuf> {
    let p = std::env::current_exe().ok()?.canonicalize().ok()?;
    p.ancestors().find(|a| a.extension().is_some_and(|e| e == "app")).map(Path::to_path_buf)
}

/// Dica de como atualizar quando o app não sabe se atualizar sozinho.
pub fn manual_hint() -> String {
    if Path::new("/etc/NIXOS").exists() {
        return "No NixOS: nix flake update telespec e nixos-rebuild switch.".into();
    }
    if cfg!(target_os = "linux") && Path::new("/usr/bin/pacman").exists() && std::env::var_os("APPIMAGE").is_none() {
        return "Baixe o pacote novo na página e instale com o pacman.".into();
    }
    "Baixe a versão nova na página de downloads.".into()
}

#[derive(Default)]
struct Inner {
    state: String, // "", available, downloading, installing, error
    latest: String,
    progress: f64,
    message: String,
    dismissed: bool,
    manifest: Option<Value>,
    busy: bool,
}

/// Estado do atualizador (o que o Palco expunha ao QML). Compartilhe com `Arc`: os métodos
/// bloqueantes (`check`, `install`) rodam numa thread e a interface lê os getters.
pub struct Updater {
    inner: Mutex<Inner>,
    kind: String,
}

impl Default for Updater {
    fn default() -> Self {
        Self::new()
    }
}

impl Updater {
    /// Cria o atualizador (descobre o tipo de pacote; não acessa a rede).
    pub fn new() -> Self {
        Updater { inner: Mutex::new(Inner::default()), kind: install_kind() }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Versão deste app.
    pub fn current_version(&self) -> &'static str {
        current_version()
    }

    /// "", "available", "downloading", "installing" ou "error" ("" se o aviso foi dispensado).
    pub fn state(&self) -> String {
        let i = self.lock();
        if i.dismissed && i.state == "available" { String::new() } else { i.state.clone() }
    }

    /// Versão nova encontrada ("" se nenhuma).
    pub fn latest_version(&self) -> String {
        self.lock().latest.clone()
    }

    /// Notas da versão nova (campo "notes" do manifesto, se houver).
    pub fn notes(&self) -> String {
        self.lock().manifest.as_ref().and_then(|m| m.get("notes")).map(value_str).unwrap_or_default()
    }

    /// Progresso do download, de 0 a 1.
    pub fn progress(&self) -> f64 {
        self.lock().progress
    }

    /// Mensagem de erro da última tentativa de instalar.
    pub fn message(&self) -> String {
        self.lock().message.clone()
    }

    /// Tipo de pacote deste app ("" = só avisa).
    pub fn kind(&self) -> &str {
        &self.kind
    }

    /// Dá para instalar sozinho (o manifesto tem o pacote deste tipo)?
    pub fn can_install(&self) -> bool {
        !self.kind.is_empty()
            && self.lock().manifest.as_ref().and_then(|m| m.get("files")).and_then(|f| f.get(&self.kind)).is_some()
    }

    /// Dica de atualização manual.
    pub fn manual_hint(&self) -> String {
        manual_hint()
    }

    /// Procura versão nova (bloqueante). `manual`: o usuário pediu, então devolve um aviso curto
    /// para o toast. Sem release publicada (repositório inexistente), não oferece nada e não acusa erro.
    pub fn check(&self, manual: bool) -> Option<String> {
        {
            let mut i = self.lock();
            if i.busy || i.state == "downloading" || i.state == "installing" {
                return None;
            }
            i.busy = true;
        }
        let res = fetch_manifest();
        let mut i = self.lock();
        i.busy = false;
        let data = match res {
            Ok(Some(d)) => d,
            Ok(None) => {
                log::info!("checagem de atualização: nenhuma release publicada em {}", base());
                return manual.then(|| format!("Você já está na versão mais nova do TeleSpec ({}).", current_version()));
            }
            Err(e) => {
                log::info!("checagem de atualização: {e}");
                return manual.then(|| "Não deu para procurar atualizações agora.".to_string());
            }
        };
        let latest = value_str(&data["version"]);
        if vtuple(&latest) > vtuple(current_version()) {
            log::info!("atualização disponível: {latest} (tenho {})", current_version());
            if manual {
                i.dismissed = false;
            }
            i.manifest = Some(data);
            i.state = "available".into();
            i.latest = latest;
            i.message.clear();
            None
        } else if manual {
            Some(format!("Você já está na versão mais nova do TeleSpec ({}).", current_version()))
        } else {
            None
        }
    }

    /// Esconde o aviso até a próxima checagem manual (ou até reabrir o app).
    pub fn dismiss(&self) {
        let mut i = self.lock();
        i.dismissed = true;
        i.state = if i.manifest.is_some() { "available".into() } else { String::new() };
        i.message.clear();
    }

    /// Abre a página da última release no navegador.
    pub fn open_page(&self) {
        telespec_core::util::open_url(&page_url());
    }

    /// Baixa, confere e instala a versão nova (bloqueante; `progress` recebe 0..1). Ok = o app
    /// deve fechar agora (o instalador/script o reabre). Erro: estado "error" com a mensagem.
    pub fn install(&self, progress: &dyn Fn(f64)) -> Res<()> {
        let (info, version) = {
            let mut i = self.lock();
            if i.state == "downloading" || i.state == "installing" {
                return Err("a atualização já está em andamento".into());
            }
            let Some(m) = i.manifest.clone() else { return Err("nenhuma atualização disponível".into()) };
            let Some(info) = m.get("files").and_then(|f| f.get(&self.kind)).cloned() else {
                return Err("esta instalação não se atualiza sozinha".into());
            };
            i.state = "downloading".into();
            i.progress = 0.0;
            i.message.clear();
            (info, value_str(&m["version"]))
        };
        let r = self
            .download(&info, &version, progress)
            .and_then(|path| {
                {
                    let mut i = self.lock();
                    i.state = "installing".into();
                    i.progress = 1.0;
                }
                progress(1.0);
                self.apply(&path)
            });
        if let Err(e) = &r {
            log::warn!("atualização falhou: {e}");
            let mut i = self.lock();
            i.state = "error".into();
            i.message = format!("A atualização falhou: {e}");
        }
        r
    }

    fn download(&self, info: &Value, version: &str, progress: &dyn Fn(f64)) -> Res<PathBuf> {
        // nada de caminhos vindos do manifesto
        let name = Path::new(&value_str(&info["name"]))
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|n| !n.is_empty() && n != "." && n != "..")
            .ok_or("manifesto sem nome de arquivo")?;
        let url = format!("{}/download/v{version}/{name}", base());
        let appimage = self.kind == "appimage-x86_64";
        let dest_dir = if appimage {
            // no mesmo disco, para trocar com rename
            PathBuf::from(std::env::var_os("APPIMAGE").unwrap_or_default())
                .parent()
                .map(Path::to_path_buf)
                .ok_or("APPIMAGE sem pasta")?
        } else {
            let d = std::env::temp_dir().join(format!(
                "telespec-update-{}",
                telespec_core::util::rand_string(8, b"abcdefghijklmnopqrstuvwxyz0123456789")
            ));
            std::fs::create_dir_all(&d).map_err(|e| e.to_string())?;
            d
        };
        let dest = dest_dir.join(format!("{name}.baixando"));
        let client = client(60)?;
        let mut r = client.get(&url).send().map_err(|e| e.to_string())?.error_for_status().map_err(|e| e.to_string())?;
        let mut total = info.get("size").and_then(Value::as_u64).unwrap_or(0);
        if total == 0 {
            total = r.content_length().unwrap_or(0);
        }
        let mut f = std::fs::File::create(&dest).map_err(|e| e.to_string())?;
        let mut h = sha2::Sha256::new();
        let (mut got, mut last) = (0u64, -1i64);
        let mut buf = vec![0u8; 1 << 16];
        let res: Res<()> = (|| {
            loop {
                let n = r.read(&mut buf).map_err(|e| e.to_string())?;
                if n == 0 {
                    break;
                }
                f.write_all(&buf[..n]).map_err(|e| e.to_string())?;
                h.update(&buf[..n]);
                got += n as u64;
                let pct = (got * 100).checked_div(total).unwrap_or(0) as i64;
                if pct != last {
                    last = pct;
                    let p = pct as f64 / 100.0;
                    self.lock().progress = p;
                    progress(p);
                }
            }
            f.flush().map_err(|e| e.to_string())
        })();
        drop(f);
        if let Err(e) = res {
            let _ = std::fs::remove_file(&dest);
            return Err(e);
        }
        if hex::encode(h.finalize()) != value_str(&info["sha256"]).to_lowercase() {
            let _ = std::fs::remove_file(&dest);
            return Err("o arquivo baixado não confere (SHA-256)".into());
        }
        let final_path = dest.with_file_name(if appimage { format!("{name}.novo") } else { name });
        std::fs::rename(&dest, &final_path).map_err(|e| e.to_string())?;
        Ok(final_path)
    }

    fn apply(&self, path: &Path) -> Res<()> {
        match self.kind.as_str() {
            "windows-installer" => apply_windows(path),
            "macos-arm64" => apply_mac(path),
            "appimage-x86_64" => apply_appimage(path),
            "arch-x86_64" => apply_package(&["pacman", "-U", "--noconfirm"], path),
            "fedora-x86_64" => apply_package(&["dnf", "install", "-y"], path),
            other => Err(format!("tipo de pacote sem instalação automática: {other}")),
        }
    }
}

/// Checagens automáticas: a primeira 15 s depois de abrir e depois a cada 6 h. `on_change`
/// roda (na thread de checagem) depois de cada uma, para a interface reler o estado.
pub fn start_background(updater: Arc<Updater>, on_change: impl Fn() + Send + 'static) {
    if !enabled() {
        return;
    }
    std::thread::spawn(move || {
        std::thread::sleep(FIRST_CHECK);
        loop {
            updater.check(false);
            on_change();
            std::thread::sleep(CHECK_EVERY);
        }
    });
}

fn client(timeout_secs: u64) -> Res<reqwest::blocking::Client> {
    reqwest::blocking::Client::builder()
        .user_agent(telespec_core::util::BROWSER_UA)
        .timeout(Duration::from_secs(timeout_secs))
        .connect_timeout(Duration::from_secs(20))
        .build()
        .map_err(|e| e.to_string())
}

/// Baixa e confere o manifesto da última release. Ok(None) = nenhuma release (404).
fn fetch_manifest() -> Res<Option<Value>> {
    let base = base();
    let c = client(20)?;
    let get = |url: String| -> Res<Option<Vec<u8>>> {
        let r = c.get(&url).send().map_err(|e| e.to_string())?;
        if r.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let r = r.error_for_status().map_err(|e| e.to_string())?;
        Ok(Some(r.bytes().map_err(|e| e.to_string())?.to_vec()))
    };
    let Some(body) = get(format!("{base}/latest/download/{MANIFEST}"))? else { return Ok(None) };
    let Some(sig) = get(format!("{base}/latest/download/{MANIFEST}.sig"))? else { return Ok(None) };
    parse_manifest(&body, &String::from_utf8_lossy(&sig)).map(Some)
}

/// Ambiente dos processos filhos sem as variáveis do AppImage.
#[cfg_attr(not(unix), allow(dead_code))]
fn child_command(program: &str) -> std::process::Command {
    let mut c = std::process::Command::new(program);
    for k in ["APPIMAGE", "APPDIR", "ARGV0", "OWD"] {
        c.env_remove(k);
    }
    c.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    c
}

/// Reabre `target` só depois que este processo sair (proxy/porta de login liberados).
#[cfg(unix)]
fn relaunch_after_exit(target: &Path) -> Res<()> {
    use std::os::unix::process::CommandExt;
    let mut c = child_command("/bin/sh");
    c.args(["-c", r#"while kill -0 "$1" 2>/dev/null; do sleep 0.3; done; exec "$2""#, "sh"])
        .arg(std::process::id().to_string())
        .arg(target)
        .process_group(0);
    c.spawn().map(|_| ()).map_err(|e| e.to_string())
}

#[cfg(unix)]
fn apply_appimage(new: &Path) -> Res<()> {
    use std::os::unix::fs::PermissionsExt;
    let target = PathBuf::from(std::env::var_os("APPIMAGE").ok_or("APPIMAGE não definido")?);
    std::fs::set_permissions(new, std::fs::Permissions::from_mode(0o755)).map_err(|e| e.to_string())?;
    // o AppImage aberto continua montado; o arquivo novo abre no próximo início
    std::fs::rename(new, &target).map_err(|e| e.to_string())?;
    relaunch_after_exit(&target)
}

/// Arch e Fedora: o pacote já vem pronto da release (e já conferido pelo SHA-256 do manifesto
/// assinado); o gerenciador do sistema (`tool`) instala com a senha pedida pelo pkexec.
#[cfg(unix)]
fn apply_package(tool: &[&str], pkg: &Path) -> Res<()> {
    let status = std::process::Command::new("pkexec")
        .args(tool)
        .arg(pkg)
        .stdin(std::process::Stdio::null())
        .status()
        .map_err(|e| format!("não deu para rodar o pkexec: {e}"))?;
    if let Some(dir) = pkg.parent() {
        let _ = std::fs::remove_dir_all(dir);
    }
    match status.code() {
        Some(0) => {}
        Some(126) | Some(127) => return Err("a instalação foi cancelada (senha não confirmada)".into()),
        _ => return Err(format!("o {} não instalou o pacote ({status})", tool[0])),
    }
    relaunch_after_exit(&std::env::current_exe().map_err(|e| e.to_string())?)
}

#[cfg(unix)]
fn apply_mac(dmg: &Path) -> Res<()> {
    let app = mac_app();
    let writable = app.as_ref().and_then(|a| a.parent()).is_some_and(|p| {
        std::fs::metadata(p).map(|m| !m.permissions().readonly()).unwrap_or(false)
    });
    let Some(app) = app.filter(|_| writable) else {
        // sem permissão na pasta: o usuário arrasta
        let _ = std::process::Command::new("open").arg(dmg).spawn();
        return Err("sem permissão para trocar o app; o .dmg foi aberto, arraste o TeleSpec para Aplicativos".into());
    };
    let script = dmg.with_file_name("atualizar.sh");
    let text = format!(
        r#"#!/bin/sh
while kill -0 {pid} 2>/dev/null; do sleep 0.5; done
DMG='{dmg}'; DEST='{app}'
MNT=$(mktemp -d)
if ! hdiutil attach -nobrowse -readonly -mountpoint "$MNT" "$DMG" >/dev/null; then open "$DMG"; exit 1; fi
rm -rf "$DEST.novo"
if ditto "$MNT/TeleSpec.app" "$DEST.novo"; then
  rm -rf "$DEST.velho"
  mv "$DEST" "$DEST.velho" && mv "$DEST.novo" "$DEST" && rm -rf "$DEST.velho"
fi
hdiutil detach "$MNT" -quiet
xattr -dr com.apple.quarantine "$DEST" 2>/dev/null
open "$DEST"
rm -rf "$(dirname "$DMG")"
"#,
        pid = std::process::id(),
        dmg = dmg.display(),
        app = app.display()
    );
    std::fs::write(&script, text).map_err(|e| e.to_string())?;
    use std::os::unix::process::CommandExt;
    child_command("/bin/sh").arg(&script).process_group(0).spawn().map(|_| ()).map_err(|e| e.to_string())
}

#[cfg(windows)]
fn apply_windows(installer: &Path) -> Res<()> {
    use std::os::windows::process::CommandExt;
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let pid = std::process::id();
    let script = installer.with_file_name("atualizar.cmd");
    // pausa de ~1 s com ping: o "timeout" falha sem console (o cmd roda destacado, sem janela)
    let text = format!(
        "@echo off\r\n:espera\r\ntasklist /fi \"PID eq {pid}\" | find \"{pid}\" >nul && (ping -n 2 127.0.0.1 >nul & goto espera)\r\n\"{inst}\" /VERYSILENT /SUPPRESSMSGBOXES /NORESTART /CLOSEAPPLICATIONS\r\nstart \"\" \"{exe}\"\r\n",
        inst = installer.display(),
        exe = exe.display()
    );
    std::fs::write(&script, text).map_err(|e| e.to_string())?;
    const FLAGS: u32 = 0x0000_0008 | 0x0000_0200 | 0x0800_0000; // DETACHED | NEW_PROCESS_GROUP | NO_WINDOW
    std::process::Command::new("cmd").arg("/c").arg(&script).creation_flags(FLAGS).spawn().map(|_| ()).map_err(|e| e.to_string())
}

#[cfg(not(windows))]
fn apply_windows(_: &Path) -> Res<()> {
    Err("instalador do Windows fora do Windows".into())
}

#[cfg(not(unix))]
fn apply_appimage(_: &Path) -> Res<()> {
    Err("AppImage só no Linux".into())
}

#[cfg(not(unix))]
fn apply_package(_: &[&str], _: &Path) -> Res<()> {
    Err("pacotes do sistema só no Linux".into())
}

#[cfg(not(unix))]
fn apply_mac(_: &Path) -> Res<()> {
    Err(".dmg só no macOS".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versoes() {
        assert!(vtuple("1.0.1") > vtuple("1.0.0"));
        assert!(vtuple("v1.10.0") > vtuple("1.9.9"));
        assert!(vtuple("1.0") < vtuple("1.0.0"));
        assert_eq!(vtuple("0.9.11-rc1"), vec![0, 9, 11]);
    }

    #[test]
    fn chave_publica() {
        assert_eq!(hex::encode(PUBLIC_KEY), "a7f255f89bbdf551d442c422410cd7b2cbc776ce81fca3c6ff21cc543b06c82f");
        assert!(ed25519_dalek::VerifyingKey::from_bytes(&PUBLIC_KEY).is_ok());
    }

    /// Vetor de teste 2 da RFC 8032 (seção 7.1).
    #[test]
    fn ed25519_rfc8032() {
        let pk: [u8; 32] = hex::decode("3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c").unwrap().try_into().unwrap();
        let sig = hex::decode("92a009a9f0d4cab8720e820b5f642540a2b27b5416503f8fb3762223ebdb69da085ac1e43e15996e458f3613d0f11d8c387b2eaeb4302aeeb00d291612bb0c00").unwrap();
        assert!(verify_signature(&pk, &[0x72], &sig));
        assert!(!verify_signature(&pk, &[0x73], &sig));
        assert!(!verify_signature(&pk, &[0x72], &sig[..63]));
    }

    #[test]
    fn manifesto_sem_assinatura_valida() {
        let body = br#"{"files": {}, "version": "9.9.9"}"#;
        assert_eq!(parse_manifest(body, "00").unwrap_err(), "assinatura do manifesto de atualização inválida");
        assert!(parse_manifest(body, &"ab".repeat(64)).is_err());
    }

    #[test]
    fn estado_inicial() {
        let u = Updater::new();
        assert_eq!(u.state(), "");
        assert!(!u.can_install());
        assert_eq!(u.current_version(), env!("CARGO_PKG_VERSION"));
        u.dismiss();
        assert_eq!(u.state(), "");
    }

    /// O manifesto assinado de verdade do Palco (mesma chave) passa na verificação.
    #[test]
    #[ignore]
    fn manifesto_real_do_palco() {
        let base = "https://github.com/Marcio2AA/palco-releases/releases/latest/download";
        let c = client(20).unwrap();
        let body = c.get(format!("{base}/palco-update.json")).send().unwrap().bytes().unwrap();
        let sig = c.get(format!("{base}/palco-update.json.sig")).send().unwrap().text().unwrap();
        let m = parse_manifest(&body, &sig).unwrap();
        println!("versão do Palco: {}, pacotes: {:?}", m["version"], m["files"].as_object().map(|o| o.keys().collect::<Vec<_>>()));
        let mut bad = body.to_vec();
        bad[5] ^= 1;
        assert!(parse_manifest(&bad, &sig).is_err());
    }

    /// Checagem de verdade no repositório público (que ainda pode não existir: não é erro).
    #[test]
    #[ignore]
    fn checagem_de_verdade() {
        let u = Updater::new();
        println!("tipo de pacote: {:?}, dica: {}", u.kind(), u.manual_hint());
        let r = fetch_manifest();
        println!("manifesto: {:?}", r.as_ref().map(|o| o.as_ref().map(|v| v["version"].clone())));
        assert!(r.is_ok(), "{r:?}");
        let notice = u.check(true);
        println!("aviso (manual): {notice:?}; estado: {:?}, versão: {:?}", u.state(), u.latest_version());
        assert_eq!(u.check(false), None);
    }
}
