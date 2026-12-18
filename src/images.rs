//! Imagens da rede (miniaturas, avatares, emotes, insígnias): baixadas por um grupo de threads,
//! com cache em disco (~/.cache/telespec/images, como o QNetworkDiskCache de 200 MB do Palco)
//! e cache em memória na thread da interface. `slint::Image` só existe na thread da interface.

use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

type Waiter = Box<dyn FnOnce(&slint::Image)>;

thread_local! {
    static MEM: RefCell<HashMap<String, slint::Image>> = RefCell::new(HashMap::new());
    static PENDING: RefCell<HashMap<String, Vec<Waiter>>> = RefCell::new(HashMap::new());
    /// falhas seguidas de cada imagem; enquanto ela espera a próxima tentativa, continua em PENDING
    static FAILS: RefCell<HashMap<String, u32>> = RefCell::new(HashMap::new());
}

/// Fila de downloads: os pedidos mais NOVOS saem primeiro (o que acabou de aparecer na tela
/// vem antes das dezenas de fotos pedidas ao abrir o app).
struct Queue {
    list: Mutex<Vec<String>>,
    cv: std::sync::Condvar,
}

static QUEUE: OnceLock<Queue> = OnceLock::new();
const MEM_MAX: usize = 3000;
const DISK_MAX: u64 = 200 * 1024 * 1024;
/// espera depois da 1ª falha; dobra a cada falha seguida, até RETRY_MAX
const RETRY_MIN: Duration = Duration::from_secs(30);
const RETRY_MAX: Duration = Duration::from_secs(600);
/// cada redesenho da tela pede a imagem de novo: guarda só alguns avisos por imagem
const WAITERS_MAX: usize = 16;

fn dir() -> PathBuf {
    telespec_core::config::cache_dir().join("images")
}

fn disk_path(url: &str) -> PathBuf {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    url.hash(&mut h);
    dir().join(format!("{:016x}", h.finish()))
}

fn queue() -> &'static Queue {
    static START: std::sync::Once = std::sync::Once::new();
    let q = QUEUE.get_or_init(|| Queue { list: Mutex::new(Vec::new()), cv: std::sync::Condvar::new() });
    START.call_once(|| {
        let _ = std::fs::create_dir_all(dir());
        std::thread::spawn(trim_disk);
        for _ in 0..8 {
            std::thread::spawn(move || {
                loop {
                    let url = {
                        let mut l = q.list.lock().unwrap();
                        loop {
                            if let Some(u) = l.pop() {
                                break u;
                            }
                            l = q.cv.wait(l).unwrap();
                        }
                    };
                    let bytes = fetch(&url);
                    let _ = slint::invoke_from_event_loop(move || deliver(url, bytes));
                }
            });
        }
    });
    q
}

/// Os bytes da imagem, ou quanto o servidor pediu para esperar (Retry-After), se pediu.
fn fetch(url: &str) -> Result<Vec<u8>, Option<Duration>> {
    let p = disk_path(url);
    if let Ok(b) = std::fs::read(&p) {
        return Ok(b);
    }
    let r = match telespec_core::util::http().get(url).send() {
        Ok(r) => r,
        Err(e) => {
            log::debug!("imagem {url}: {e}");
            return Err(None);
        }
    };
    if !r.status().is_success() {
        log::debug!("imagem {url}: {}", r.status());
        let after = r.headers().get("Retry-After").and_then(|v| v.to_str().ok()).and_then(|v| v.trim().parse().ok());
        return Err(after.map(Duration::from_secs));
    }
    let b = r.bytes().map_err(|_| None)?.to_vec();
    let _ = std::fs::write(&p, &b);
    Ok(b)
}

/// Quanto esperar depois da falha número `fails` (1 = primeira).
fn retry_delay(fails: u32, after: Option<Duration>) -> Duration {
    let d = RETRY_MIN * 2u32.pow(fails.saturating_sub(1).min(10));
    d.max(after.unwrap_or_default()).min(RETRY_MAX)
}

/// Apaga as imagens mais antigas quando o cache em disco passa de 200 MB.
fn trim_disk() {
    let Ok(rd) = std::fs::read_dir(dir()) else { return };
    let mut files: Vec<(std::time::SystemTime, u64, PathBuf)> = rd
        .flatten()
        .filter_map(|e| {
            let m = e.metadata().ok()?;
            Some((m.modified().ok()?, m.len(), e.path()))
        })
        .collect();
    let mut total: u64 = files.iter().map(|f| f.1).sum();
    if total <= DISK_MAX {
        return;
    }
    files.sort();
    for (_, len, p) in files {
        if total <= DISK_MAX * 8 / 10 {
            break;
        }
        let _ = std::fs::remove_file(p);
        total -= len;
    }
}

fn deliver(url: String, bytes: Result<Vec<u8>, Option<Duration>>) {
    let after = bytes.as_ref().err().copied().flatten();
    let img = bytes
        .ok()
        .and_then(|b| slint::Image::load_from_data(&b, None).ok())
        .unwrap_or_default();
    if img.size().width == 0 {
        // avisar agora faria a tela redesenhar e pedir de novo na hora, sem parar (a Kick respondia 429
        // a dezenas de pedidos por segundo): os avisos esperam a hora da próxima tentativa
        let _ = std::fs::remove_file(disk_path(&url)); // resposta que não é imagem
        let n = FAILS.with(|f| {
            let mut f = f.borrow_mut();
            let n = f.entry(url.clone()).or_default();
            *n += 1;
            *n
        });
        slint::Timer::single_shot(retry_delay(n, after), move || notify(&url, &slint::Image::default()));
        return;
    }
    FAILS.with(|f| f.borrow_mut().remove(&url));
    {
        MEM.with(|m| {
            let mut m = m.borrow_mut();
            if m.len() > MEM_MAX {
                m.clear();
            }
            m.insert(url.clone(), img.clone());
        });
    }
    notify(&url, &img);
}

/// Avisa quem espera a imagem. Com imagem vazia (falhou), o redesenho é que pede de novo.
fn notify(url: &str, img: &slint::Image) {
    let waiters = PENDING.with(|p| p.borrow_mut().remove(url)).unwrap_or_default();
    for w in waiters {
        w(img);
    }
}

/// A imagem, se já estiver na memória. Senão pede e chama `ready` quando chegar
/// (na thread da interface). URL vazia = imagem vazia.
pub fn get(url: &str, ready: impl FnOnce(&slint::Image) + 'static) -> slint::Image {
    if url.is_empty() {
        return slint::Image::default();
    }
    if let Some(i) = MEM.with(|m| m.borrow().get(url).cloned()) {
        return i;
    }
    let first = PENDING.with(|p| {
        let mut p = p.borrow_mut();
        let list = p.entry(url.to_string()).or_default();
        if list.len() < WAITERS_MAX {
            list.push(Box::new(ready));
            list.len() == 1
        } else {
            false
        }
    });
    if first {
        let q = queue();
        q.list.lock().unwrap().push(url.to_string());
        q.cv.notify_one();
    }
    slint::Image::default()
}

/// Só a imagem da memória (sem pedir).
pub fn cached(url: &str) -> Option<slint::Image> {
    MEM.with(|m| m.borrow().get(url).cloned())
}

/// Imagem a partir de bytes já baixados (emotes que o chat baixou), guardada na memória.
#[allow(dead_code)] // ainda sem uso na interface
pub fn from_bytes(url: &str, bytes: &[u8]) -> slint::Image {
    if let Some(i) = cached(url) {
        return i;
    }
    let img = slint::Image::load_from_data(bytes, None).unwrap_or_default();
    if img.size().width > 0 {
        MEM.with(|m| m.borrow_mut().insert(url.to_string(), img.clone()));
    }
    img
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    #[test]
    fn espera_entre_tentativas() {
        let s = Duration::from_secs;
        assert_eq!(retry_delay(1, None), s(30));
        assert_eq!(retry_delay(3, None), s(120));
        assert_eq!(retry_delay(50, None), RETRY_MAX);
        assert_eq!(retry_delay(1, Some(s(90))), s(90));
        assert_eq!(retry_delay(1, Some(s(99999))), RETRY_MAX);
    }

    /// Imagem que falha: os redesenhos não pedem de novo até a hora da próxima tentativa.
    #[test]
    fn falha_nao_vira_rajada() {
        let srv = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/falha.jpg", srv.local_addr().unwrap());
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for c in srv.incoming() {
                let mut c = c.unwrap();
                let _ = c.read(&mut [0; 2048]);
                let _ = c.write_all(b"HTTP/1.1 429 Too Many Requests\r\nRetry-After: 45\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                let _ = tx.send(());
            }
        });
        let pedido = || rx.recv_timeout(Duration::from_millis(400)).is_ok();
        assert_eq!(fetch(&url), Err(Some(Duration::from_secs(45))));
        assert!(pedido());

        let avisos = std::rc::Rc::new(std::cell::Cell::new(0));
        let redesenha = || {
            let a = avisos.clone();
            get(&url, move |_| a.set(a.get() + 1));
        };
        redesenha();
        assert!(pedido());
        deliver(url.clone(), Err(None)); // no app quem chama é o laço de eventos
        assert_eq!(avisos.get(), 0);
        for _ in 0..200 {
            redesenha();
        }
        assert!(!pedido(), "pediu de novo antes da hora");
        // chegou a hora: avisa a tela, que pede mais uma vez
        notify(&url, &slint::Image::default());
        assert_eq!(avisos.get(), WAITERS_MAX);
        redesenha();
        assert!(pedido());
        assert!(!pedido());
    }

    /// TELESPEC_IMG_DIR=<pasta> cargo test decode_cache -- --nocapture
    #[test]
    fn decode_cache() {
        let Ok(d) = std::env::var("TELESPEC_IMG_DIR") else { return };
        let (mut ok, mut bad) = (0, 0);
        for e in std::fs::read_dir(d).unwrap().flatten() {
            let b = std::fs::read(e.path()).unwrap();
            let img = slint::Image::load_from_data(&b, None);
            match img {
                Ok(i) if i.size().width > 0 => ok += 1,
                _ => {
                    bad += 1;
                    if bad < 4 {
                        println!("falhou: {:?} {:02x?}", e.path(), &b[..16.min(b.len())]);
                    }
                }
            }
        }
        println!("ok={ok} falhou={bad}");
    }
}
