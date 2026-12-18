//! Um player por vaga (porte do MpvItem do Palco): libmpv + estado que a interface mostra.
//! O desenho do vídeo (textura OpenGL) fica em video.rs.

use crate::mpv::{self, PlayerEvent, Prop};

/// Valor de opção do loadfile sem risco com vírgulas/"=": sintaxe %bytes%valor do mpv.
fn quote(v: &str) -> String {
    format!("%{}%{}", v.len(), v)
}

/// O que mudou depois de tratar os eventos do mpv.
#[derive(Default)]
pub struct Changes {
    pub state: bool,
    /// o tamanho do vídeo mudou (recria a textura)
    pub size: bool,
    /// erro ao abrir (o backend tenta de novo)
    pub error: Option<String>,
    /// vídeo gravado abriu sem a faixa de áudio separada
    pub audio_missing: bool,
    /// decodificado na CPU acima de 1080p: altura
    pub software_decode: Option<i64>,
    /// tocando (para a tela acordada) mudou
    pub playing_changed: bool,
}

pub struct Player {
    pub mpv: mpv::Player,
    pub paused: bool,
    pub volume: i64,
    pub muted: bool,
    pub buffering: bool,
    pub idle: bool,
    pub position: f64,
    pub duration: f64,
    pub vw: i64,
    pub vh: i64,
    pub hwdec: String,
    pub codec: String,
    height: i64,
    cpu_warned: bool,
    logged: (String, i64, String),
    want_audio: bool,
    /// id do vídeo gravado tocando agora (troca de qualidade mantém a posição)
    vod: String,
}

impl Player {

    /// `loadfile` com opções: o mpv 0.38 ganhou o argumento de índice antes das opções; o 0.37
    /// (Ubuntu 24.04, o do AppImage) só entende `loadfile <url> <modo> <opções>`.
    fn loadfile(&self, url: &str, opts: &str) {
        if self.mpv.has_index_arg() {
            self.mpv.command(&["loadfile", url, "replace", "-1", opts]);
        } else {
            self.mpv.command(&["loadfile", url, "replace", opts]);
        }
    }
    pub fn new(id: usize, volume: i64) -> Result<Self, String> {
        Ok(Player {
            mpv: mpv::Player::new(id, volume as f64)?,
            paused: false,
            volume,
            muted: false,
            buffering: false,
            idle: true,
            position: 0.0,
            duration: 0.0,
            vw: 0,
            vh: 0,
            hwdec: String::new(),
            codec: String::new(),
            height: 0,
            cpu_warned: false,
            logged: Default::default(),
            want_audio: false,
            vod: String::new(),
        })
    }

    pub fn playing(&self) -> bool {
        !self.idle && !self.paused
    }

    pub fn is_vod(&self) -> bool {
        !self.vod.is_empty()
    }

    /// Abre uma URL com as marcações que o backend põe no fim:
    /// - `#ts-vod=<id>#ts-audio=<url>`: vídeo gravado do YouTube (vídeo e áudio separados);
    ///   mesma id do que já toca (troca de qualidade/link renovado) = mesma posição;
    /// - `#ts-live-start=N`: começar N pedaços antes do "ao vivo" (ponte DASH do YouTube);
    /// - `#ts-hls-bitrate=N`: variante do master do YouTube pelo bitrate.
    pub fn load(&mut self, url: &str) {
        // o crate do YouTube marca a variante do master com a marca antiga do Palco
        let url = &url.replace("#palco-hls-bitrate=", "#ts-hls-bitrate=");
        // o "pause=no" também vai nas opções do loadfile: se o vídeo anterior parou no fim
        // (keep-open), o mpv volta a pausar antes de abrir o novo e ele não tocava sozinho
        self.mpv.set("pause", "no");
        self.cpu_warned = false;
        if let Some((u, rest)) = url.split_once("#ts-vod=") {
            let (vod, audio) = rest.split_once("#ts-audio=").unwrap_or((rest, ""));
            // no fim fica parado no último quadro; sem cache (só as lives usam)
            let mut opts = vec!["pause=no".to_string(), "keep-open=yes".to_string(), "cache=no".to_string()];
            self.want_audio = !audio.is_empty();
            if !audio.is_empty() {
                opts.push(format!("audio-file={}", quote(audio)));
            }
            if vod == self.vod && self.position > 1.0 && !self.idle {
                opts.push(format!("start={:.2}", self.position));
            } else {
                self.position = 0.0;
                self.duration = 0.0;
            }
            self.vod = vod.to_string();
            self.loadfile(u, &opts.join(","));
            return;
        }
        self.vod.clear();
        self.want_audio = false;
        self.position = 0.0;
        self.duration = 0.0;
        let (u, start) = url.split_once("#ts-live-start=").unwrap_or((url, ""));
        let (u, bitrate) = u.split_once("#ts-hls-bitrate=").unwrap_or((u, ""));
        let start = start.split('#').next().unwrap_or("");
        let mut opts = vec!["pause=no".to_string(), "cache=yes".to_string()]; // live: sem cache a Twitch trava (medido)
        // YouTube (é quem põe estas marcas): uma conexão por segmento. Reaproveitando a conexão, o
        // ffmpeg 6.1 (o do AppImage) se perde depois de uma resposta "chunked" (os segmentos mais novos
        // vêm assim) e em metade das aberturas a live ficava sem som, sem imagem ou carregando para
        // sempre. Na Twitch e na Kick isso não acontece, e conexão nova a cada 2 s só atrasaria.
        let mut lavf = Vec::new();
        if !start.is_empty() && start.chars().all(|c| c.is_ascii_digit()) {
            lavf.push(format!("live_start_index=-{start}"));
        }
        if !start.is_empty() || !bitrate.is_empty() {
            lavf.push("http_persistent=0".to_string());
            opts.push(format!("demuxer-lavf-o={}", quote(&lavf.join(","))));
        }
        let br = if !bitrate.is_empty() && bitrate.chars().all(|c| c.is_ascii_digit()) { bitrate } else { "max" };
        opts.push(format!("hls-bitrate={br}"));
        self.loadfile(u, &opts.join(","));
    }

    /// Vai para o segundo `secs` (vídeos gravados).
    pub fn seek(&self, secs: f64) {
        if self.is_vod() {
            self.mpv.command(&["seek", &format!("{:.2}", secs.max(0.0)), "absolute"]);
        }
    }

    pub fn seek_relative(&self, secs: f64) {
        if self.is_vod() {
            self.mpv.command(&["seek", &format!("{secs:.2}"), "relative"]);
        }
    }

    pub fn stop(&mut self) {
        self.vod.clear();
        self.mpv.command(&["stop"]);
    }

    pub fn toggle_pause(&self) {
        self.mpv.set("pause", if self.paused { "no" } else { "yes" });
    }

    #[allow(dead_code)] // ainda sem uso na interface
    pub fn set_paused(&self, p: bool) {
        self.mpv.set("pause", if p { "yes" } else { "no" });
    }

    #[allow(dead_code)] // ainda sem uso na interface
    pub fn toggle_mute(&self) {
        self.set_muted(!self.muted);
    }

    pub fn set_muted(&self, m: bool) {
        self.mpv.set("mute", if m { "yes" } else { "no" });
    }

    pub fn set_volume(&self, v: i64) {
        self.mpv.set("volume", &v.clamp(0, 130).to_string());
    }

    /// Trata os eventos pendentes do mpv (thread da interface).
    pub fn handle_events(&mut self) -> Changes {
        let mut c = Changes::default();
        let was_playing = self.playing();
        for ev in self.mpv.drain_events() {
            match ev {
                // as lives do YouTube repetem o cabeçalho em cada segmento: vários avisos inofensivos a cada 2 s
                PlayerEvent::Log(l) if l.contains("Found duplicated MOOV Atom") => log::debug!("mpv {}: {l}", self.mpv.id),
                PlayerEvent::Log(l) => log::info!("mpv {}: {l}", self.mpv.id),
                PlayerEvent::Prop(name, val) => {
                    c.state = true;
                    match (name.as_str(), val) {
                        ("pause", Prop::Flag(b)) => self.paused = b,
                        ("mute", Prop::Flag(b)) => self.muted = b,
                        ("volume", Prop::Double(v)) => self.volume = v.round() as i64,
                        ("paused-for-cache", Prop::Flag(b)) => self.buffering = b,
                        ("idle-active", Prop::Flag(b)) => self.idle = b,
                        ("time-pos", Prop::Double(v)) => {
                            // o mpv avisa a cada quadro: só repassa de 0,25 em 0,25 s
                            if (v - self.position).abs() >= 0.25 {
                                self.position = v;
                            } else {
                                c.state = false;
                            }
                        }
                        ("duration", Prop::Double(v)) => self.duration = v,
                        ("dwidth", Prop::Int(v)) => {
                            self.vw = v;
                            c.size = true;
                        }
                        ("dheight", Prop::Int(v)) => {
                            self.vh = v;
                            c.size = true;
                        }
                        ("dwidth" | "dheight", Prop::None) => {
                            self.vw = 0;
                            self.vh = 0;
                            c.size = true;
                        }
                        ("height", Prop::Int(v)) => {
                            self.height = v;
                            self.check_decode(&mut c);
                        }
                        ("hwdec-current", Prop::Str(s)) => {
                            self.hwdec = s;
                            self.check_decode(&mut c);
                        }
                        ("video-codec", Prop::Str(s)) => {
                            self.codec = s;
                            self.check_decode(&mut c);
                        }
                        _ => c.state = false,
                    }
                }
                PlayerEvent::FileLoaded => {
                    if self.want_audio && !self.mpv.has_audio_track() {
                        // o áudio separado do YouTube às vezes não abre (link barrado): o mpv toca
                        // só a imagem, mudo, sem erro. Avisa para o backend buscar outro
                        log::info!("vídeo gravado sem a faixa de áudio");
                        c.audio_missing = true;
                    }
                }
                PlayerEvent::PlaybackRestart => {}
                PlayerEvent::EndFile { error, msg } => {
                    if error {
                        log::info!("mpv {}: erro ao abrir ({msg})", self.mpv.id);
                        c.error = Some("o mpv não conseguiu abrir o vídeo".into());
                    }
                }
            }
        }
        c.playing_changed = was_playing != self.playing();
        c
    }

    fn check_decode(&mut self, c: &mut Changes) {
        if self.hwdec.is_empty() || self.height == 0 {
            return;
        }
        let now = (self.hwdec.clone(), self.height, self.codec.clone());
        if now != self.logged {
            log::info!(
                "vídeo {}p, decodificação: {} ({})",
                self.height,
                if self.hwdec == "no" { "CPU" } else { &self.hwdec },
                self.codec
            );
            self.logged = now;
        }
        if self.hwdec == "no" && self.height > 1080 && !self.cpu_warned {
            self.cpu_warned = true;
            c.software_decode = Some(self.height);
        }
    }
}
