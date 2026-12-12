//! Proxy HLS local que bloqueia anúncios (porte da lógica do vaft/TwitchAdSolutions).
//!
//! Como funciona:
//!   * o mpv toca  http://127.0.0.1:<porta>/live/<sessão>.m3u8  (só a playlist passa aqui;
//!     os segmentos de vídeo vêm direto da CDN da Twitch);
//!   * a cada atualização baixamos a media playlist principal (playerType "popout",
//!     o mesmo que o vaft força);
//!   * se ela tiver o marcador de anúncio ("stitched"), igual ao vaft, usamos a playlist
//!     de outra sessão (playerTypes reserva) que esteja SEM anúncio;
//!   * segmentos que não são ",live" (anúncio) nunca entram na nossa playlist; se não
//!     houver reserva limpa, o anúncio é só cortado (igual ao modo "stripping" do vaft);
//!   * montamos NOSSA playlist, com numeração própria e PROGRAM-DATE-TIME, para não
//!     repetir nem pular trechos ao trocar de fonte. Assim o mpv nunca precisa recarregar.
//!
//! Diferença para o vaft: hoje a Twitch dá preroll a TODO token novo. Por isso as sessões
//! reserva são criadas ("aquecidas") logo no início: quando um midroll chega na
//! principal, as reservas já passaram do preroll delas e costumam estar limpas.

use crate::playback::{self, Variant};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;
use telespec_core::util::{Res, now, rand_string};

pub const AD_SIGNIFIER: &str = "stitched";
pub const PRIMARY_PLAYER_TYPE: &str = "popout";
/// ordem de preferência (autoplay = 360p)
pub const BACKUP_PLAYER_TYPES: [&str; 3] = ["embed", "popout", "autoplay"];
/// renova a sessão reserva a cada 15 min
const BACKUP_TTL: f64 = 15.0 * 60.0;
/// segundos para uma reserva nova passar do preroll
const BACKUP_WARMUP: f64 = 40.0;
/// no máx. 1 token novo por tipo a cada 10 s durante anúncio
const FRESH_RETRY: f64 = 10.0;
/// segmentos mantidos na nossa playlist
const WINDOW: usize = 12;
/// tempo máximo esperando a live aparecer (preroll cortado)
pub const FIRST_SEGMENT_WAIT: f64 = 90.0;

/// on_ad(ativo, descrição, horário previsto do fim do anúncio em epoch ou 0)
pub type AdCallback = Arc<dyn Fn(bool, String, f64) + Send + Sync>;

#[derive(Clone, Debug)]
struct Segment {
    seq: u64,
    duration: f64,
    title: String,
    url: String,
    pdt: Option<String>,
    map_uri: Option<String>,
    discontinuity: bool,
}

/// Segmento lido de uma media playlist.
#[derive(Clone, Debug, PartialEq)]
pub struct MediaSegment {
    pub duration: f64,
    pub title: String,
    pub url: String,
    pub pdt: Option<String>,
    pub map: Option<String>,
}

struct Backup {
    ptype: String,
    url: String,
    created: f64,
    quality: String,
    dead: AtomicBool,
}

impl Backup {
    fn dead(&self) -> bool {
        self.dead.load(Ordering::Relaxed)
    }
}

/// Data ISO 8601 ("2024-05-01T12:00:00.123Z", "+00:00"...) → epoch em segundos.
pub fn parse_ts(value: &str) -> Option<f64> {
    let v = value.trim();
    let (date, rest) = v.split_once(['T', ' '])?;
    let mut d = date.split('-');
    let (y, mo, da): (i64, i64, i64) = (d.next()?.parse().ok()?, d.next()?.parse().ok()?, d.next()?.parse().ok()?);
    if d.next().is_some() || !(1..=12).contains(&mo) || !(1..=31).contains(&da) {
        return None;
    }
    // separa o fuso (Z, +HH:MM, -HH:MM)
    let (time, off) = if let Some(t) = rest.strip_suffix(['Z', 'z']) {
        (t, 0i64)
    } else if let Some(i) = rest.rfind(['+', '-']) {
        let (t, z) = rest.split_at(i);
        let sign = if z.starts_with('-') { -1 } else { 1 };
        let z = &z[1..];
        let (zh, zm) = z.split_once(':').unwrap_or((z.get(..2)?, z.get(2..).unwrap_or("0")));
        let zm = if zm.is_empty() { "0" } else { zm };
        (t, sign * (zh.parse::<i64>().ok()? * 3600 + zm.parse::<i64>().ok()? * 60))
    } else {
        (rest, 0)
    };
    let mut t = time.split(':');
    let h: i64 = t.next()?.parse().ok()?;
    let mi: i64 = t.next().unwrap_or("0").parse().ok()?;
    let s: f64 = t.next().unwrap_or("0").parse().ok()?;
    if t.next().is_some() || h > 23 || mi > 59 || !(0.0..61.0).contains(&s) {
        return None;
    }
    // dias desde 1970-01-01 (algoritmo de Howard Hinnant)
    let yy = if mo <= 2 { y - 1 } else { y };
    let era = if yy >= 0 { yy } else { yy - 399 } / 400;
    let yoe = yy - era * 400;
    let doy = (153 * (mo + if mo > 2 { -3 } else { 9 }) + 2) / 5 + da - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    Some((days * 86400 + h * 3600 + mi * 60 - off) as f64 + s)
}

/// Retorna (target_duration, segmentos) de uma media playlist.
pub fn parse_media(text: &str) -> (f64, Vec<MediaSegment>) {
    let mut target = 6.0;
    let mut segs = Vec::new();
    let mut pdt: Option<String> = None;
    let mut map_uri: Option<String> = None;
    let mut extinf: Option<(f64, String)> = None;
    for raw in text.replace('\r', "").split('\n') {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(v) = line.strip_prefix("#EXT-X-TARGETDURATION:") {
            target = if v.is_empty() { 6.0 } else { v.parse().unwrap_or(6.0) };
        } else if let Some(v) = line.strip_prefix("#EXT-X-PROGRAM-DATE-TIME:") {
            pdt = Some(v.to_string());
        } else if line.starts_with("#EXT-X-MAP:") {
            map_uri = playback::parse_attributes(line).remove("URI");
        } else if let Some(v) = line.strip_prefix("#EXTINF:") {
            let (dur, title) = v.split_once(',').unwrap_or((v, ""));
            extinf = Some((dur.trim().parse().unwrap_or(0.0), title.to_string()));
        } else if !line.starts_with('#')
            && let Some((duration, title)) = extinf.take() {
                segs.push(MediaSegment { duration, title, url: line.to_string(), pdt: pdt.take(), map: map_uri.clone() });
            }
    }
    (target, segs)
}

/// Maior START-DATE+DURATION entre os DATERANGE de anúncio (0 se não houver).
pub fn ad_end_time(text: &str) -> f64 {
    let mut end: f64 = 0.0;
    for line in text.lines() {
        if line.starts_with("#EXT-X-DATERANGE") && line.contains(AD_SIGNIFIER) {
            let a = playback::parse_attributes(line);
            let start = a.get("START-DATE").and_then(|s| parse_ts(s));
            let dur: f64 = a.get("DURATION").and_then(|d| d.parse().ok()).unwrap_or(0.0);
            if let Some(st) = start.filter(|s| *s != 0.0) {
                end = end.max(st + dur);
            }
        }
    }
    end
}

/// O vaft testa ',live' na linha #EXTINF; anúncios têm outro título.
pub fn is_live_segment(title: &str) -> bool {
    title.starts_with("live")
}

#[derive(Default)]
struct State {
    segments: VecDeque<Segment>,
    next_seq: u64,
    disc_seq: u64,
    target: f64,
    last_pdt: Option<f64>,
    seen_urls: VecDeque<String>,
    last_source: Option<String>,
    last_map: Option<String>,
    showing_ad: bool,
    ad_mode: String,
    ad_ends: f64,
}

/// Uma live tocando pelo proxy: playlist própria + sessões reserva aquecidas.
pub struct StreamSession {
    pub id: String,
    pub login: String,
    pub variant: Variant,
    on_ad: Mutex<AdCallback>,
    state: Mutex<State>,
    backups: Mutex<Vec<Arc<Backup>>>,
    last_fresh: Mutex<HashMap<String, f64>>,
    requested_ads: Mutex<HashSet<String>>,
    last_access: Mutex<f64>,
    closed: Mutex<bool>,
    closed_cv: Condvar,
}

fn get(url: &str) -> Option<String> {
    match playback::http().get(url).send() {
        Ok(r) if r.status().as_u16() == 200 => r.text().ok(),
        Ok(_) => None,
        Err(e) => {
            log::debug!("GET falhou {url}: {e}");
            None
        }
    }
}

impl StreamSession {
    /// Cria a sessão e começa a aquecer as reservas numa thread.
    pub fn new(login: &str, variant: Variant, on_ad: AdCallback) -> Arc<Self> {
        let s = Arc::new(StreamSession {
            id: rand_string(12, b"0123456789abcdef"),
            login: login.to_string(),
            variant,
            on_ad: Mutex::new(on_ad),
            state: Mutex::new(State { target: 6.0, ..Default::default() }),
            backups: Mutex::new(Vec::new()),
            last_fresh: Mutex::new(HashMap::new()),
            requested_ads: Mutex::new(HashSet::new()),
            last_access: Mutex::new(now()),
            closed: Mutex::new(false),
            closed_cv: Condvar::new(),
        });
        let w = s.clone();
        let _ = std::thread::Builder::new().name(format!("warm-{login}")).spawn(move || w.warm_loop());
        s
    }

    /// Troca o aviso de anúncio (o app troca depois de abrir, quando já sabe a URL).
    pub fn set_on_ad(&self, cb: AdCallback) {
        *self.on_ad.lock().unwrap() = cb;
    }

    /// Já foi fechada.
    pub fn is_closed(&self) -> bool {
        *self.closed.lock().unwrap()
    }

    /// Espera até `secs` ou até fechar; true = fechou.
    fn wait_closed(&self, secs: f64) -> bool {
        let g = self.closed.lock().unwrap();
        let (g, _) = self.closed_cv.wait_timeout_while(g, Duration::from_secs_f64(secs), |c| !*c).unwrap();
        *g
    }

    fn touch(&self) {
        *self.last_access.lock().unwrap() = now();
    }

    /// Igual ao vaft: baixa 1 segmento de anúncio por atualização em prerolls.
    fn consume_one_ad(&self, text: &str) {
        if text.contains("\"MIDROLL\"") || text.contains("\"midroll\"") {
            return;
        }
        for s in parse_media(text).1 {
            if !is_live_segment(&s.title) {
                let mut req = self.requested_ads.lock().unwrap();
                if !req.contains(&s.url) {
                    req.insert(s.url.clone());
                    std::thread::spawn(move || {
                        get(&s.url);
                    });
                    break;
                }
            }
        }
    }

    // ---------- sessões reserva ----------
    fn new_backup(&self, ptype: &str) -> Option<Arc<Backup>> {
        let variants = match playback::master_playlist(&self.login, ptype) {
            Ok(t) => playback::parse_master(&t),
            Err(e) => {
                log::debug!("reserva {ptype} falhou: {e}");
                return None;
            }
        };
        let v = playback::match_variant(&variants, &self.variant)?;
        Some(Arc::new(Backup {
            ptype: ptype.into(),
            url: v.url,
            created: now(),
            quality: v.name.replace(" (source)", ""),
            dead: AtomicBool::new(false),
        }))
    }

    /// Mantém uma sessão viva de cada playerType reserva, consumindo o preroll delas.
    fn warm_loop(self: Arc<Self>) {
        while !self.is_closed() {
            let t = now();
            for ptype in BACKUP_PLAYER_TYPES {
                let newest = {
                    let b = self.backups.lock().unwrap();
                    b.iter()
                        .filter(|b| b.ptype == ptype && !b.dead())
                        .map(|b| b.created)
                        .fold(None, |a: Option<f64>, c| Some(a.map_or(c, |a| a.max(c))))
                };
                if newest.is_none_or(|c| t - c > BACKUP_TTL)
                    && let Some(nb) = self.new_backup(ptype) {
                        self.backups.lock().unwrap().push(nb);
                    }
                // descarta reservas velhas quando já há uma nova aquecida
                let mut bl = self.backups.lock().unwrap();
                let warm: Vec<Arc<Backup>> = bl
                    .iter()
                    .filter(|b| b.ptype == ptype && !b.dead() && t - b.created > BACKUP_WARMUP)
                    .cloned()
                    .collect();
                if warm.len() > 1 {
                    let mut keep = warm[0].clone();
                    for b in &warm[1..] {
                        if b.created > keep.created {
                            keep = b.clone();
                        }
                    }
                    bl.retain(|b| b.ptype != ptype || Arc::ptr_eq(b, &keep) || t - b.created <= BACKUP_WARMUP);
                }
            }
            // mantém as reservas "assistindo" (prerolls avançam e consomem 1 segmento)
            let list: Vec<Arc<Backup>> = self.backups.lock().unwrap().clone();
            for b in list {
                if self.is_closed() {
                    return;
                }
                match get(&b.url) {
                    None => b.dead.store(true, Ordering::Relaxed),
                    Some(text) if text.contains(AD_SIGNIFIER) => self.consume_one_ad(&text),
                    Some(_) => {}
                }
            }
            if self.wait_closed(8.0) {
                return;
            }
            if now() - *self.last_access.lock().unwrap() > 90.0 {
                return; // o mpv parou de pedir: sessão abandonada
            }
        }
    }

    /// Igual ao vaft: tenta as reservas na ordem; se a que existe tem anúncio, pede um token
    /// novo daquele tipo (limitado a 1 a cada FRESH_RETRY s por tipo).
    fn backup_playlist(&self) -> Option<(String, String)> {
        let t = now();
        for ptype in BACKUP_PLAYER_TYPES {
            let mut mine: Vec<Arc<Backup>> = self
                .backups
                .lock()
                .unwrap()
                .iter()
                .filter(|b| b.ptype == ptype && !b.dead())
                .cloned()
                .collect();
            mine.sort_by(|a, b| a.created.total_cmp(&b.created));
            for b in mine {
                match get(&b.url) {
                    None => b.dead.store(true, Ordering::Relaxed),
                    Some(text) if !text.contains(AD_SIGNIFIER) => {
                        let q = if b.quality.is_empty() { ptype.to_string() } else { b.quality.clone() };
                        return Some((text, q));
                    }
                    Some(_) => {}
                }
            }
            {
                let mut lf = self.last_fresh.lock().unwrap();
                if t - lf.get(ptype).copied().unwrap_or(0.0) < FRESH_RETRY {
                    continue;
                }
                lf.insert(ptype.into(), t);
            }
            let Some(nb) = self.new_backup(ptype) else { continue };
            self.backups.lock().unwrap().push(nb.clone());
            if let Some(text) = get(&nb.url).filter(|x| !x.contains(AD_SIGNIFIER)) {
                log::info!("[{}] token novo {ptype} veio sem anúncio", self.login);
                let q = if nb.quality.is_empty() { ptype.to_string() } else { nb.quality.clone() };
                return Some((text, q));
            }
        }
        None
    }

    // ---------- nossa playlist ----------
    fn ingest(st: &mut State, text: &str, source: &str) {
        let (target, segs) = parse_media(text);
        st.target = st.target.max(target);
        for s in segs {
            if !is_live_segment(&s.title) {
                continue; // segmento de anúncio
            }
            let pdt_ts = s.pdt.as_deref().and_then(parse_ts);
            if let (Some(p), Some(last)) = (pdt_ts, st.last_pdt) {
                if p <= last + 0.25 {
                    continue; // já temos esse trecho (de outra fonte)
                }
            } else if st.seen_urls.contains(&s.url) {
                continue;
            }
            let disc = st.next_seq > 0 && (st.last_source.as_deref() != Some(source) || s.map != st.last_map);
            st.segments.push_back(Segment {
                seq: st.next_seq,
                duration: s.duration,
                title: s.title.clone(),
                url: s.url.clone(),
                pdt: s.pdt.clone(),
                map_uri: s.map.clone(),
                discontinuity: disc,
            });
            st.next_seq += 1;
            st.seen_urls.push_back(s.url);
            if st.seen_urls.len() > 64 {
                st.seen_urls.pop_front();
            }
            if pdt_ts.is_some() {
                st.last_pdt = pdt_ts;
            }
            st.last_source = Some(source.to_string());
            st.last_map = s.map;
        }
        while st.segments.len() > WINDOW {
            if st.segments.pop_front().is_some_and(|s| s.discontinuity) {
                st.disc_seq += 1;
            }
        }
    }

    fn render(st: &State) -> String {
        let mut out = vec![
            "#EXTM3U".to_string(),
            "#EXT-X-VERSION:6".to_string(),
            format!("#EXT-X-TARGETDURATION:{}", (st.target + 0.999) as i64),
            format!("#EXT-X-MEDIA-SEQUENCE:{}", st.segments.front().map_or(st.next_seq, |s| s.seq)),
            format!("#EXT-X-DISCONTINUITY-SEQUENCE:{}", st.disc_seq),
        ];
        let mut cur_map: Option<&str> = None;
        for (i, s) in st.segments.iter().enumerate() {
            if s.discontinuity && i > 0 {
                out.push("#EXT-X-DISCONTINUITY".into());
            }
            if let Some(m) = s.map_uri.as_deref().filter(|m| !m.is_empty())
                && cur_map != Some(m) {
                    out.push(format!("#EXT-X-MAP:URI=\"{m}\""));
                    cur_map = Some(m);
                }
            if let Some(p) = s.pdt.as_deref().filter(|p| !p.is_empty()) {
                out.push(format!("#EXT-X-PROGRAM-DATE-TIME:{p}"));
            }
            out.push(format!("#EXTINF:{:.3},{}", s.duration, s.title));
            out.push(s.url.clone());
        }
        out.join("\n") + "\n"
    }

    fn set_ad(&self, st: &mut State, showing: bool, mode: &str, ends: f64) {
        if showing != st.showing_ad || mode != st.ad_mode || (ends - st.ad_ends).abs() > 1.0 {
            if showing && !st.showing_ad {
                log::info!("[{}] anúncio detectado — {mode}", self.login);
            } else if showing && mode != st.ad_mode {
                log::info!("[{}] {mode}", self.login);
            } else if !showing && st.showing_ad {
                log::info!("[{}] anúncio terminou", self.login);
            }
            st.showing_ad = showing;
            st.ad_mode = mode.to_string();
            st.ad_ends = ends;
            let cb = self.on_ad.lock().unwrap().clone();
            let m = mode.to_string();
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| cb(showing, m, ends))).is_err() {
                log::warn!("callback on_ad falhou");
            }
        }
    }

    /// Atualiza a playlist. Retorna false se a principal não respondeu.
    fn refresh(&self, st: &mut State) -> bool {
        let Some(text) = get(&self.variant.url) else { return false };
        if text.contains(AD_SIGNIFIER) {
            self.consume_one_ad(&text);
            if let Some((backup, quality)) = self.backup_playlist() {
                self.set_ad(st, true, &format!("live em {quality} durante o anúncio"), 0.0);
                Self::ingest(st, &backup, &format!("backup-{quality}"));
            } else {
                // o DATERANGE some da playlist no meio do anúncio: guarda o maior fim visto
                let ends = ad_end_time(&text).max(if st.showing_ad { st.ad_ends } else { 0.0 });
                self.set_ad(st, true, "pulando o anúncio", ends);
                Self::ingest(st, &text, "primary");
            }
        } else {
            if st.showing_ad {
                self.requested_ads.lock().unwrap().clear();
            }
            self.set_ad(st, false, "", 0.0);
            Self::ingest(st, &text, "primary");
        }
        true
    }

    /// Atualiza a playlist sozinho até existir o 1º segmento da live (até FIRST_SEGMENT_WAIT s).
    ///
    /// Só depois disso o mpv recebe a URL: se ele abrisse uma playlist vazia (preroll sendo
    /// cortado), desistiria; e segurar a resposta trava o render do mpv.
    pub fn wait_ready(&self) -> bool {
        self.wait_ready_for(FIRST_SEGMENT_WAIT)
    }

    /// Como wait_ready, com prazo próprio em segundos.
    pub fn wait_ready_for(&self, timeout: f64) -> bool {
        let deadline = now() + timeout;
        while !self.is_closed() {
            {
                let mut st = self.state.lock().unwrap();
                self.touch();
                let ok = self.refresh(&mut st);
                if !st.segments.is_empty() {
                    return true;
                }
                if !ok && st.next_seq == 0 {
                    return false; // a principal nem respondeu
                }
            }
            if now() > deadline || self.wait_closed(2.0) {
                return false;
            }
        }
        false
    }

    /// Nossa playlist atualizada (None se a principal não respondeu e não há nada).
    pub fn playlist(&self) -> Option<String> {
        let mut st = self.state.lock().unwrap();
        self.touch();
        let ok = self.refresh(&mut st);
        if !ok && st.segments.is_empty() {
            return None;
        }
        Some(Self::render(&st))
    }

    /// Para a sessão (as threads dela terminam sozinhas).
    pub fn close(&self) {
        *self.closed.lock().unwrap() = true;
        self.closed_cv.notify_all();
    }
}

type Sessions = Arc<Mutex<HashMap<String, Arc<StreamSession>>>>;

/// Servidor HTTP local (127.0.0.1, porta aleatória) que serve as playlists sem anúncio.
pub struct AdBlockProxy {
    sessions: Sessions,
    server: Arc<tiny_http::Server>,
    pub port: u16,
}

fn session_id(path: &str) -> String {
    let p = path.split('?').next().unwrap_or("");
    let last = p.rsplit('/').next().unwrap_or("");
    last.strip_suffix(".m3u8").unwrap_or(last).to_string()
}

impl AdBlockProxy {
    /// Abre o servidor e começa a atender (uma thread por pedido).
    pub fn new() -> Res<Self> {
        let server = tiny_http::Server::http("127.0.0.1:0")
            .map_err(|e| format!("não deu para abrir o proxy local: {e}"))?;
        let port = server.server_addr().to_ip().map(|a| a.port()).unwrap_or(0);
        let server = Arc::new(server);
        let sessions: Sessions = Arc::new(Mutex::new(HashMap::new()));
        let (srv, sess) = (server.clone(), sessions.clone());
        std::thread::Builder::new()
            .name("adproxy".into())
            .spawn(move || {
                for req in srv.incoming_requests() {
                    let sess = sess.clone();
                    std::thread::spawn(move || Self::handle(req, &sess));
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(AdBlockProxy { sessions, server, port })
    }

    fn handle(req: tiny_http::Request, sessions: &Sessions) {
        log::debug!("{} {}", req.method(), req.url());
        let sid = session_id(req.url());
        let sess = sessions.lock().unwrap().get(&sid).cloned();
        let body = if *req.method() == tiny_http::Method::Get { sess.and_then(|s| s.playlist()) } else { None };
        let _ = match body {
            None => req.respond(tiny_http::Response::empty(404)),
            Some(b) => req.respond(
                tiny_http::Response::from_string(b)
                    .with_header(tiny_http::Header::from_bytes("Content-Type", "application/vnd.apple.mpegurl").unwrap())
                    .with_header(tiny_http::Header::from_bytes("Cache-Control", "no-cache").unwrap()),
            ),
        };
    }

    /// Nova sessão para a live `login` na qualidade `variant`; devolve (URL para o mpv, sessão).
    pub fn open(&self, login: &str, variant: &Variant, on_ad: AdCallback) -> (String, Arc<StreamSession>) {
        let sess = StreamSession::new(login, variant.clone(), on_ad);
        self.sessions.lock().unwrap().insert(sess.id.clone(), sess.clone());
        (format!("http://127.0.0.1:{}/live/{}.m3u8", self.port, sess.id), sess)
    }

    /// Fecha a sessão da URL dada.
    pub fn close(&self, url: &str) {
        let sid = session_id(url);
        if let Some(s) = self.sessions.lock().unwrap().remove(&sid) {
            s.close();
        }
    }

    /// Fecha todas as sessões e para o servidor.
    pub fn shutdown(&self) {
        for s in self.sessions.lock().unwrap().drain() {
            s.1.close();
        }
        self.server.unblock();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MEDIA: &str = "#EXTM3U\n\
#EXT-X-VERSION:3\n\
#EXT-X-TARGETDURATION:6\n\
#EXT-X-MEDIA-SEQUENCE:100\n\
#EXT-X-TWITCH-ELAPSED-SECS:1000.000\n\
#EXT-X-DATERANGE:ID=\"stitched-ad-1\",CLASS=\"twitch-stitched-ad\",START-DATE=\"2024-05-01T12:00:00.000Z\",DURATION=30.000,X-TV-TWITCH-AD-ROLL-TYPE=\"PREROLL\"\n\
#EXT-X-PROGRAM-DATE-TIME:2024-05-01T12:00:00.000Z\n\
#EXTINF:2.000,Amazon|123\n\
https://ads.example/a1.ts\n\
#EXT-X-PROGRAM-DATE-TIME:2024-05-01T12:00:02.000Z\n\
#EXTINF:2.002,live\n\
https://cdn.example/s1.ts\n\
#EXT-X-PROGRAM-DATE-TIME:2024-05-01T12:00:04.002Z\n\
#EXTINF:2.002,live\n\
https://cdn.example/s2.ts\n";

    #[test]
    fn data_iso() {
        assert_eq!(parse_ts("1970-01-01T00:00:00Z"), Some(0.0));
        assert_eq!(parse_ts("2024-05-01T12:00:00.000Z"), Some(1714564800.0));
        assert_eq!(parse_ts("2024-05-01T09:00:00-03:00"), Some(1714564800.0));
        assert_eq!(parse_ts("2024-05-01T12:00:02.5+00:00"), Some(1714564802.5));
        assert_eq!(parse_ts("lixo"), None);
    }

    #[test]
    fn media() {
        let (target, segs) = parse_media(MEDIA);
        assert_eq!(target, 6.0);
        assert_eq!(segs.len(), 3);
        assert_eq!(segs[0].title, "Amazon|123");
        assert!(!is_live_segment(&segs[0].title));
        assert!(is_live_segment(&segs[1].title));
        assert_eq!(segs[1].duration, 2.002);
        assert_eq!(segs[1].pdt.as_deref(), Some("2024-05-01T12:00:02.000Z"));
        assert_eq!(segs[2].url, "https://cdn.example/s2.ts");
        assert_eq!(ad_end_time(MEDIA), 1714564830.0);
        assert_eq!(ad_end_time("#EXTM3U\n"), 0.0);
    }

    #[test]
    fn playlist_propria() {
        let mut st = State { target: 6.0, ..Default::default() };
        StreamSession::ingest(&mut st, MEDIA, "primary");
        assert_eq!(st.segments.len(), 2); // anúncio cortado
        // a mesma playlist de novo não repete nada
        StreamSession::ingest(&mut st, MEDIA, "primary");
        assert_eq!(st.segments.len(), 2);
        // trecho novo vindo da reserva: descontinuidade
        let backup = "#EXTM3U\n#EXT-X-TARGETDURATION:6\n\
#EXT-X-PROGRAM-DATE-TIME:2024-05-01T12:00:04.002Z\n#EXTINF:2.002,live\nhttps://b/s2.ts\n\
#EXT-X-PROGRAM-DATE-TIME:2024-05-01T12:00:06.004Z\n#EXTINF:2.002,live\nhttps://b/s3.ts\n";
        StreamSession::ingest(&mut st, backup, "backup-720p60");
        assert_eq!(st.segments.len(), 3);
        assert!(st.segments[2].discontinuity);
        let out = StreamSession::render(&st);
        assert!(out.starts_with("#EXTM3U\n#EXT-X-VERSION:6\n#EXT-X-TARGETDURATION:6\n#EXT-X-MEDIA-SEQUENCE:0\n"));
        assert!(out.contains("#EXT-X-DISCONTINUITY\n#EXT-X-PROGRAM-DATE-TIME:2024-05-01T12:00:06.004Z\n#EXTINF:2.002,live\nhttps://b/s3.ts\n"));
        assert!(!out.contains("ads.example"));
        // janela de 12 segmentos
        for i in 0..20 {
            let t = format!("#EXTINF:2.000,live\nhttps://c/x{i}.ts\n");
            StreamSession::ingest(&mut st, &t, "backup-720p60");
        }
        assert_eq!(st.segments.len(), WINDOW);
        assert_eq!(st.disc_seq, 1);
        assert_eq!(st.segments[0].seq, st.next_seq - WINDOW as u64);
    }

    #[test]
    fn id_da_sessao() {
        assert_eq!(session_id("/live/abc123.m3u8?x=1"), "abc123");
        assert_eq!(session_id("http://127.0.0.1:5/live/abc123.m3u8"), "abc123");
    }

    #[test]
    #[ignore]
    fn proxy_ao_vivo() {
        unsafe { std::env::set_var("TELESPEC_FRESH_DEVICE", "1") };
        let login = crate::playback::tests::live_login();
        let v = playback::parse_master(&playback::master_playlist(&login, PRIMARY_PLAYER_TYPE).unwrap());
        let proxy = AdBlockProxy::new().unwrap();
        let (url, sess) = proxy.open(&login, &v[0], Arc::new(|a, m, e| println!("on_ad {a} {m} {e}")));
        assert!(sess.wait_ready());
        let body = playback::http().get(&url).send().unwrap().text().unwrap();
        println!("{body}");
        assert!(body.contains("#EXTINF"));
        proxy.close(&url);
        assert!(sess.is_closed());
        proxy.shutdown();
    }
}
