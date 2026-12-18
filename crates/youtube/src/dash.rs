//! Ponte DASH ao vivo do YouTube -> HLS local, para o mpv tocar 1440p e 4K.
//!
//! O YouTube só entrega as lives acima de 1080p em DASH (VP9), em segmentos numerados:
//! `<url do formato>&sq=N`. Cada segmento é independente (traz o próprio cabeçalho WebM/MP4) e o
//! número do mais novo vem no cabeçalho X-Head-Seqnum (é o que o yt-dlp faz). Este servidor local
//! monta, a cada pedido do mpv:
//!
//! ```text
//! /yt/<sessão>/master.m3u8  -> uma qualidade de vídeo + o áudio (grupo "a")
//! /yt/<sessão>/v.m3u8       -> os últimos segmentos de vídeo (live: sem ENDLIST)
//! /yt/<sessão>/a.m3u8       -> os mesmos números de segmento, do áudio
//! ```
//!
//! Só as playlists passam por aqui; os segmentos vêm direto do YouTube. Quando o link do
//! YouTube expira (403), a sessão pede links novos (callback `refresh`) sozinha.

use crate::api::{UA, net_kind, num, vs};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;
use telespec_core::util::{Res, now, rand_u64};

/// segmentos na playlist (o mpv começa `live_start()` antes do fim)
pub const WINDOW: i64 = 30;
/// no máx. uma consulta do segmento mais novo por segundo
pub const HEAD_CACHE: f64 = 1.0;
/// segundos atrás do "ao vivo": lives de latência ultrabaixa têm pedaços de 1 s, e começar só
/// 3 pedaços atrás (padrão do mpv) travava a cada atraso do YouTube
pub const FOLGA: f64 = 10.0;
/// quanto uma playlist espera pelos links novos (cabe na folga; o yt-dlp leva uns 3 s)
const REFRESH_WAIT: Duration = Duration::from_secs(9);
/// intervalo mínimo entre duas renovações, se os links novos também forem recusados
const REFRESH_GAP: f64 = 5.0;

/// Pede links novos dos formatos DASH (ex.: `resolve(info).dash`) quando os atuais expiram.
pub type Refresh = Arc<dyn Fn() -> Res<Vec<Value>> + Send + Sync>;

#[derive(Default)]
struct Links {
    video_url: String,
    audio_url: String,
    duration: f64,
    width: i64,
    height: i64,
    bandwidth: i64,
}

struct Head {
    head: i64,
    head_at: f64,
    refreshing: bool,
    /// fim da última renovação
    refreshed_at: f64,
}

/// Uma live aberta na ponte (uma qualidade de vídeo + o áudio).
pub struct DashSession {
    pub id: String,
    video_id: String,
    audio_id: String,
    refresh_fn: Refresh,
    links: Mutex<Links>,
    head: Mutex<Head>,
    /// avisa o fim de uma renovação
    refreshed: Condvar,
    http: reqwest::blocking::Client,
}

fn hex_id() -> String {
    format!("{:016x}{:016x}", rand_u64(), rand_u64())
}

impl DashSession {
    fn new(formats: &[Value], video_id: &str, audio_id: &str, refresh: Refresh) -> Arc<Self> {
        let s = Arc::new(DashSession {
            id: hex_id(),
            video_id: video_id.to_string(),
            audio_id: audio_id.to_string(),
            refresh_fn: refresh,
            links: Mutex::new(Links::default()),
            head: Mutex::new(Head { head: 0, head_at: 0.0, refreshing: false, refreshed_at: 0.0 }),
            refreshed: Condvar::new(),
            http: reqwest::blocking::Client::builder()
                .user_agent(UA)
                .timeout(Duration::from_secs(10))
                .build()
                .expect("cliente HTTP"),
        });
        s.set_formats(formats);
        s
    }

    fn set_formats(&self, formats: &[Value]) {
        let by_id = |id: &str| formats.iter().find(|f| !id.is_empty() && vs(&f["format_id"]) == id);
        let (v, a) = (by_id(&self.video_id), by_id(&self.audio_id));
        let main = v.or(a);
        let mut l = self.links.lock().unwrap();
        l.video_url = v.map(|f| vs(&f["url"])).unwrap_or_default();
        l.audio_url = a.map(|f| vs(&f["url"])).unwrap_or_default();
        let td = main.map(|f| num(&f["target_duration"])).unwrap_or(0.0);
        l.duration = if td != 0.0 { td } else { 5.0 };
        l.width = main.map(|f| num(&f["width"]) as i64).unwrap_or(0);
        l.height = main.map(|f| num(&f["height"]) as i64).unwrap_or(0);
        let abr = a.map(|f| num(&f["abr"])).unwrap_or(0.0);
        l.bandwidth = (v.map(|f| num(&f["tbr"])).unwrap_or(0.0) * 1000.0 + (if abr != 0.0 { abr } else { 128.0 }) * 1000.0) as i64;
    }

    // ---------- segmento mais novo

    fn probe(self: &Arc<Self>, url: &str) -> Option<i64> {
        let r = match self.http.head(url).send() {
            Ok(r) => r,
            Err(e) => {
                log::info!("cabeçalho do segmento: {}", net_kind(&e));
                return None;
            }
        };
        let code = r.status().as_u16();
        // antes de olhar o número: o 403 de link recusado TAMBÉM traz o X-Head-Seqnum. O YouTube recusa
        // parte das sessões ~30 s depois de abrir, e sem renovar a live parava de vez
        if matches!(code, 403 | 404 | 410) {
            log::info!("links do YouTube recusados ({code}): pedindo novos");
            self.refresh_async();
        }
        let seq = r.headers().get("X-Head-Seqnum").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
        if !seq.is_empty() && seq.chars().all(|c| c.is_ascii_digit()) {
            // alguns clientes dão 500 no HEAD mas mandam o número
            return seq.parse().ok();
        }
        log::info!("sem X-Head-Seqnum ({code})");
        None
    }

    /// Número do segmento mais novo (cache de HEAD_CACHE s).
    pub fn head(self: &Arc<Self>) -> i64 {
        {
            let h = self.head.lock().unwrap();
            if now() - h.head_at < HEAD_CACHE && h.head != 0 {
                return h.head;
            }
        }
        let url = {
            let l = self.links.lock().unwrap();
            if l.video_url.is_empty() { l.audio_url.clone() } else { l.video_url.clone() }
        };
        let seq = self.probe(&url);
        let mut h = self.head.lock().unwrap();
        if let Some(s) = seq {
            h.head = s.max(h.head);
            h.head_at = now();
        }
        h.head
    }

    fn refresh_async(self: &Arc<Self>) {
        {
            let mut h = self.head.lock().unwrap();
            if h.refreshing || now() - h.refreshed_at < REFRESH_GAP {
                return;
            }
            h.refreshing = true;
        }
        let me = self.clone();
        std::thread::spawn(move || {
            match (me.refresh_fn)() {
                Ok(fmts) => {
                    // sem a qualidade que está tocando, os links velhos ainda são melhores que nenhum
                    let tem = |id: &str| id.is_empty() || fmts.iter().any(|f| vs(&f["format_id"]) == id);
                    if tem(&me.video_id) && tem(&me.audio_id) {
                        me.set_formats(&fmts);
                        log::info!("links do YouTube renovados");
                    } else {
                        log::info!("renovar links: a qualidade atual não veio");
                    }
                }
                Err(e) => log::info!("renovar links: {e}"),
            }
            let mut h = me.head.lock().unwrap();
            h.refreshing = false;
            h.refreshed_at = now();
            drop(h);
            me.refreshed.notify_all();
        });
    }

    /// Quantos segmentos antes do fim o mpv deve começar (~FOLGA segundos, 3 no mínimo).
    pub fn live_start(&self) -> i64 {
        let d = (self.links.lock().unwrap().duration as i64).max(1);
        let n = (FOLGA as i64 + d - 1) / d; // divisão arredondando para cima
        (WINDOW - 1).min(n.max(3))
    }

    // ---------- playlists

    /// Playlist mestre (vídeo + grupo de áudio, ou só áudio).
    pub fn master(&self) -> String {
        let l = self.links.lock().unwrap();
        let mut lines = vec!["#EXTM3U".to_string(), "#EXT-X-VERSION:3".to_string()];
        if l.video_url.is_empty() {
            // só áudio
            lines.push(format!("#EXT-X-STREAM-INF:BANDWIDTH={},CODECS=\"mp4a.40.2\"", l.bandwidth));
            lines.push("a.m3u8".into());
            return lines.join("\n") + "\n";
        }
        let mut audio = "";
        if !l.audio_url.is_empty() {
            lines.push(r#"#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID="a",NAME="audio",DEFAULT=YES,AUTOSELECT=YES,URI="a.m3u8""#.into());
            audio = r#",AUDIO="a""#;
        }
        lines.push(format!("#EXT-X-STREAM-INF:BANDWIDTH={},RESOLUTION={}x{}{audio}", l.bandwidth, l.width, l.height));
        lines.push("v.m3u8".into());
        lines.join("\n") + "\n"
    }

    /// Playlist de mídia ("v" ou "a"): os últimos WINDOW segmentos. None = ainda sem dados.
    pub fn media(self: &Arc<Self>, which: &str) -> Option<String> {
        let head = self.head();
        // links recusados: espera os novos, senão o mpv pularia os segmentos (403)
        let _ = self.refreshed.wait_timeout_while(self.head.lock().unwrap(), REFRESH_WAIT, |h| h.refreshing).unwrap();
        let (base, d) = {
            let l = self.links.lock().unwrap();
            (if which == "v" { l.video_url.clone() } else { l.audio_url.clone() }, l.duration)
        };
        if base.is_empty() || head == 0 {
            return None;
        }
        let first = (head - WINDOW + 1).max(0);
        let mut lines = vec![
            "#EXTM3U".to_string(),
            "#EXT-X-VERSION:3".to_string(),
            format!("#EXT-X-TARGETDURATION:{}", (d + 0.999) as i64),
            format!("#EXT-X-MEDIA-SEQUENCE:{first}"),
        ];
        for sq in first..=head {
            lines.push(format!("#EXTINF:{d:.3},"));
            lines.push(format!("{base}&sq={sq}"));
        }
        Some(lines.join("\n") + "\n")
    }
}

type Sessions = Arc<Mutex<HashMap<String, Arc<DashSession>>>>;

/// Servidor local (127.0.0.1, porta livre) que serve as playlists HLS das sessões DASH.
pub struct DashBridge {
    server: Arc<tiny_http::Server>,
    pub port: u16,
    sessions: Sessions,
}

fn handle(req: tiny_http::Request, sessions: &Sessions) {
    let url = req.url().to_string();
    let path = url.split('?').next().unwrap_or("");
    let parts: Vec<&str> = path.trim_matches('/').split('/').collect();
    let mut body = None;
    if parts.len() == 3 && parts[0] == "yt" {
        let sess = sessions.lock().unwrap().get(parts[1]).cloned();
        if let Some(sess) = sess {
            body = match parts[2] {
                "master.m3u8" => Some(sess.master()),
                "v.m3u8" => sess.media("v"),
                "a.m3u8" => sess.media("a"),
                _ => None,
            };
        }
    }
    log::debug!("ponte DASH: GET {path} -> {}", if body.is_some() { 200 } else { 404 });
    let _ = match body {
        None => req.respond(tiny_http::Response::empty(404)),
        Some(b) => {
            let h1 = tiny_http::Header::from_bytes("Content-Type", "application/vnd.apple.mpegurl").unwrap();
            let h2 = tiny_http::Header::from_bytes("Cache-Control", "no-cache").unwrap();
            // sempre com Content-Length: acima de 32 KB o tiny_http mandaria "chunked", e a playlist
            // de vídeo passa disso (links longos); ver o reconnect em src/mpv.rs
            req.respond(tiny_http::Response::from_string(b).with_chunked_threshold(usize::MAX).with_header(h1).with_header(h2))
        }
    };
}

impl DashBridge {
    /// Abre o servidor local (uma thread por pedido, como o ThreadingHTTPServer do Palco).
    pub fn new() -> Res<DashBridge> {
        let server = Arc::new(tiny_http::Server::http("127.0.0.1:0").map_err(|e| format!("não deu para abrir a ponte DASH: {e}"))?);
        let port = server.server_addr().to_ip().map(|a| a.port()).unwrap_or(0);
        let sessions: Sessions = Arc::default();
        let (srv, sess) = (server.clone(), sessions.clone());
        std::thread::Builder::new()
            .name("ytdash".into())
            .spawn(move || {
                for req in srv.incoming_requests() {
                    let sess = sess.clone();
                    std::thread::spawn(move || handle(req, &sess));
                }
            })
            .map_err(|e| format!("não deu para abrir a ponte DASH: {e}"))?;
        Ok(DashBridge { server, port, sessions })
    }

    /// Abre uma sessão; devolve a URL do master.m3u8 local para o mpv.
    pub fn open(&self, formats: &[Value], video_id: &str, audio_id: &str, refresh: Refresh) -> String {
        let sess = DashSession::new(formats, video_id, audio_id, refresh);
        let id = sess.id.clone();
        self.sessions.lock().unwrap().insert(id.clone(), sess);
        format!("http://127.0.0.1:{}/yt/{id}/master.m3u8", self.port)
    }

    /// Folga (segmentos antes do fim) da sessão desta URL; 3 se não achar.
    pub fn live_start(&self, url: &str) -> i64 {
        let parts: Vec<&str> = url.split('/').collect();
        if parts.len() < 3 {
            return 3;
        }
        let id = parts[parts.len() - 2];
        self.sessions.lock().unwrap().get(id).map(|s| s.live_start()).unwrap_or(3)
    }

    /// Fecha a sessão desta URL.
    pub fn close(&self, url: &str) {
        let parts: Vec<&str> = url.split('/').collect();
        if parts.len() >= 2 {
            self.sessions.lock().unwrap().remove(parts[parts.len() - 2]);
        }
    }

    /// Fecha tudo e para o servidor.
    pub fn shutdown(&self) {
        self.sessions.lock().unwrap().clear();
        self.server.unblock();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn playlists() {
        let fmts = vec![
            json!({"format_id": "313", "url": "https://v?x=1", "width": 3840, "height": 2160, "tbr": 20000, "target_duration": 1}),
            json!({"format_id": "140", "url": "https://a?x=1", "abr": 128}),
        ];
        let bridge = DashBridge::new().unwrap();
        let url = bridge.open(&fmts, "313", "140", Arc::new(|| Ok(Vec::new())));
        assert!(url.starts_with("http://127.0.0.1:") && url.ends_with("/master.m3u8"));
        // pedaços de 1 s: começa 10 pedaços antes do fim
        assert_eq!(bridge.live_start(&url), 10);
        assert_eq!(bridge.live_start("x"), 3);
        let master = reqwest::blocking::get(&url).unwrap().text().unwrap();
        assert!(master.contains("RESOLUTION=3840x2160,AUDIO=\"a\""), "{master}");
        assert!(master.contains("BANDWIDTH=20128000"));
        // playlist de mídia com o número do segmento já conhecido (sem ir ao YouTube)
        let id = url.split('/').nth_back(1).unwrap().to_string();
        let sess = bridge.sessions.lock().unwrap().get(&id).cloned().unwrap();
        *sess.head.lock().unwrap() = Head { head: 100, head_at: now() + 60.0, refreshing: false, refreshed_at: 0.0 };
        let v = reqwest::blocking::get(url.replace("master", "v")).unwrap().text().unwrap();
        assert!(v.contains("#EXT-X-MEDIA-SEQUENCE:71"));
        assert!(v.contains("https://v?x=1&sq=100"));
        assert!(v.contains("#EXTINF:1.000,"));
        // links longos (> 32 KB de playlist): tem de vir com Content-Length, nunca "chunked"
        sess.links.lock().unwrap().video_url = format!("https://v?x={}", "1".repeat(2000));
        let r = reqwest::blocking::get(url.replace("master", "v")).unwrap();
        assert!(r.headers().get("transfer-encoding").is_none());
        assert!(r.content_length().unwrap() > 32 * 1024);
        bridge.close(&url);
        assert_eq!(reqwest::blocking::get(&url).unwrap().status().as_u16(), 404);
        bridge.shutdown();
    }

    /// Link recusado (403, mas com o número do segmento): a playlist já sai com os links novos.
    #[test]
    fn renova_links_recusados() {
        let yt = Arc::new(tiny_http::Server::http("127.0.0.1:0").unwrap());
        let base = format!("http://127.0.0.1:{}", yt.server_addr().to_ip().unwrap().port());
        let srv = yt.clone();
        std::thread::spawn(move || {
            for req in srv.incoming_requests() {
                let code = if req.url().starts_with("/velho") { 403 } else { 200 };
                let h = tiny_http::Header::from_bytes("X-Head-Seqnum", "50").unwrap();
                let _ = req.respond(tiny_http::Response::empty(code).with_header(h));
            }
        });
        let fmts = |n: &str| {
            vec![
                json!({"format_id": "299", "url": format!("{base}/{n}?v=1"), "target_duration": 5}),
                json!({"format_id": "140", "url": format!("{base}/{n}?a=1")}),
            ]
        };
        let novos = fmts("novo");
        let s = DashSession::new(
            &fmts("velho"),
            "299",
            "140",
            Arc::new(move || {
                std::thread::sleep(Duration::from_millis(300));
                Ok(novos.clone())
            }),
        );
        let v = s.media("v").unwrap();
        assert!(v.contains("/novo?v=1&sq=50") && !v.contains("velho"), "{v}");
        assert!(s.media("a").unwrap().contains("/novo?a=1&sq=50"));
        yt.unblock();
    }

    #[test]
    #[ignore]
    fn rede_ponte_com_live_real() {
        let l = crate::api::top_streams("", "").unwrap();
        let res = crate::api::resolve(&l[0]).unwrap();
        let v = crate::api::variants(&res).unwrap();
        let parts: Vec<&str> = v[0].url.split(':').collect();
        assert_eq!(parts[0], "ytdash");
        let bridge = DashBridge::new().unwrap();
        let info = l[0].clone();
        let url = bridge.open(&res.dash, parts[1], parts[2], Arc::new(move || crate::api::resolve(&info).map(|r| r.dash)));
        println!("master: {url} (live_start={})", bridge.live_start(&url));
        println!("{}", reqwest::blocking::get(&url).unwrap().text().unwrap());
        let media = reqwest::blocking::get(url.replace("master", "v")).unwrap().text().unwrap();
        let lines: Vec<&str> = media.lines().collect();
        println!("v.m3u8: {} linhas; {}", lines.len(), lines.iter().take(4).copied().collect::<Vec<_>>().join(" | "));
        let seg = lines.last().unwrap();
        let r = reqwest::blocking::Client::new().get(*seg).header("Range", "bytes=0-1023").send().unwrap();
        println!("segmento mais novo: {}", r.status());
        assert!(lines.len() > 10 && r.status().is_success());
        bridge.shutdown();
    }
}
