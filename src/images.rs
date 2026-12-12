//! Imagens da rede (miniaturas, avatares, emotes, insígnias): baixadas por um grupo de threads,
//! com cache em disco (~/.cache/telespec/images, como o QNetworkDiskCache de 200 MB do Palco)
//! e cache em memória na thread da interface. `slint::Image` só existe na thread da interface.

use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::sync::mpsc;
use std::sync::{Mutex, OnceLock};

type Waiter = Box<dyn FnOnce(&slint::Image)>;

thread_local! {
    static MEM: RefCell<HashMap<String, slint::Image>> = RefCell::new(HashMap::new());
    static PENDING: RefCell<HashMap<String, Vec<Waiter>>> = RefCell::new(HashMap::new());
}

static QUEUE: OnceLock<Mutex<mpsc::Sender<String>>> = OnceLock::new();
const MEM_MAX: usize = 3000;
const DISK_MAX: u64 = 200 * 1024 * 1024;

fn dir() -> PathBuf {
    telespec_core::config::cache_dir().join("images")
}

fn disk_path(url: &str) -> PathBuf {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    url.hash(&mut h);
    dir().join(format!("{:016x}", h.finish()))
}

fn queue() -> &'static Mutex<mpsc::Sender<String>> {
    QUEUE.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<String>();
        let rx = std::sync::Arc::new(Mutex::new(rx));
        let _ = std::fs::create_dir_all(dir());
        std::thread::spawn(trim_disk);
        for _ in 0..8 {
            let rx = rx.clone();
            std::thread::spawn(move || {
                loop {
                    let Ok(url) = rx.lock().unwrap().recv() else { return };
                    let bytes = fetch(&url);
                    let _ = slint::invoke_from_event_loop(move || deliver(url, bytes));
                }
            });
        }
        Mutex::new(tx)
    })
}

fn fetch(url: &str) -> Option<Vec<u8>> {
    let p = disk_path(url);
    if let Ok(b) = std::fs::read(&p) {
        return Some(b);
    }
    let r = telespec_core::util::http().get(url).send().ok()?;
    if !r.status().is_success() {
        log::debug!("imagem {url}: {}", r.status());
        return None;
    }
    let b = r.bytes().ok()?.to_vec();
    let _ = std::fs::write(&p, &b);
    Some(b)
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

fn deliver(url: String, bytes: Option<Vec<u8>>) {
    let img = bytes
        .and_then(|b| slint::Image::load_from_data(&b, None).ok())
        .unwrap_or_default();
    if img.size().width > 0 {
        MEM.with(|m| {
            let mut m = m.borrow_mut();
            if m.len() > MEM_MAX {
                m.clear();
            }
            m.insert(url.clone(), img.clone());
        });
    }
    let waiters = PENDING.with(|p| p.borrow_mut().remove(&url)).unwrap_or_default();
    for w in waiters {
        w(&img);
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
        list.push(Box::new(ready));
        list.len() == 1
    });
    if first {
        let _ = queue().lock().unwrap().send(url.to_string());
    }
    slint::Image::default()
}

/// Só a imagem da memória (sem pedir).
pub fn cached(url: &str) -> Option<slint::Image> {
    MEM.with(|m| m.borrow().get(url).cloned())
}

/// Imagem a partir de bytes já baixados (emotes que o chat baixou), guardada na memória.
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
