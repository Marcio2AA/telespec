//! FFI mínima do libmpv (client.h + render_gl.h) — só o que a prova de conceito usa.
//!
//! Cada tile tem um `Player`: um mpv com `vo=libmpv` que desenha, pela API de render
//! OpenGL, numa textura do próprio app; o Slint mostra essa textura como uma imagem comum.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::ptr;

#[repr(C)]
pub struct MpvHandle {
    _p: [u8; 0],
}
#[repr(C)]
pub struct MpvRenderCtx {
    _p: [u8; 0],
}

#[repr(C)]
struct RenderParam {
    ty: c_int,
    data: *mut c_void,
}

type GetProcAddress = unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_void;

#[repr(C)]
struct OpenGLInitParams {
    get_proc_address: Option<GetProcAddress>,
    ctx: *mut c_void,
}

#[repr(C)]
struct OpenGLFbo {
    fbo: c_int,
    w: c_int,
    h: c_int,
    internal_format: c_int,
}

#[repr(C)]
pub struct Event {
    pub event_id: c_int,
    pub error: c_int,
    pub reply_userdata: u64,
    pub data: *mut c_void,
}

#[repr(C)]
pub struct EventProperty {
    pub name: *const c_char,
    pub format: c_int,
    pub data: *mut c_void,
}

#[repr(C)]
pub struct EventLogMessage {
    pub prefix: *const c_char,
    pub level: *const c_char,
    pub text: *const c_char,
}

#[repr(C)]
pub struct EventEndFile {
    pub reason: c_int,
    pub error: c_int,
}

pub const FORMAT_NONE: c_int = 0;
pub const FORMAT_STRING: c_int = 1;
pub const FORMAT_FLAG: c_int = 3;
pub const FORMAT_INT64: c_int = 4;
pub const FORMAT_DOUBLE: c_int = 5;

pub const EVENT_NONE: c_int = 0;
pub const EVENT_SHUTDOWN: c_int = 1;
pub const EVENT_LOG_MESSAGE: c_int = 2;
pub const EVENT_END_FILE: c_int = 7;
pub const EVENT_FILE_LOADED: c_int = 8;
pub const EVENT_PLAYBACK_RESTART: c_int = 21;
pub const EVENT_PROPERTY_CHANGE: c_int = 22;

pub const END_FILE_REASON_EOF: c_int = 0;
pub const END_FILE_REASON_ERROR: c_int = 4;

const RENDER_PARAM_INVALID: c_int = 0;
const RENDER_PARAM_API_TYPE: c_int = 1;
const RENDER_PARAM_OPENGL_INIT_PARAMS: c_int = 2;
const RENDER_PARAM_OPENGL_FBO: c_int = 3;
const RENDER_PARAM_FLIP_Y: c_int = 4;
const RENDER_PARAM_WL_DISPLAY: c_int = 9;
const RENDER_PARAM_BLOCK_FOR_TARGET_TIME: c_int = 12;
const RENDER_UPDATE_FRAME: u64 = 1;

const GL_RGBA8: c_int = 0x8058;

unsafe extern "C" {
    fn mpv_client_api_version() -> std::os::raw::c_ulong;
    fn mpv_create() -> *mut MpvHandle;
    fn mpv_initialize(h: *mut MpvHandle) -> c_int;
    fn mpv_terminate_destroy(h: *mut MpvHandle);
    fn mpv_set_option_string(h: *mut MpvHandle, name: *const c_char, data: *const c_char) -> c_int;
    fn mpv_command(h: *mut MpvHandle, args: *mut *const c_char) -> c_int;
    fn mpv_set_property_string(h: *mut MpvHandle, name: *const c_char, data: *const c_char) -> c_int;
    fn mpv_observe_property(h: *mut MpvHandle, ud: u64, name: *const c_char, format: c_int) -> c_int;
    fn mpv_wait_event(h: *mut MpvHandle, timeout: f64) -> *mut Event;
    fn mpv_set_wakeup_callback(h: *mut MpvHandle, cb: Option<extern "C" fn(*mut c_void)>, d: *mut c_void);
    fn mpv_error_string(err: c_int) -> *const c_char;
    fn mpv_get_property_string(h: *mut MpvHandle, name: *const c_char) -> *mut c_char;
    fn mpv_free(data: *mut c_void);
    fn mpv_request_log_messages(h: *mut MpvHandle, min_level: *const c_char) -> c_int;
    fn mpv_render_context_create(res: *mut *mut MpvRenderCtx, h: *mut MpvHandle, params: *mut RenderParam) -> c_int;
    fn mpv_render_context_set_update_callback(
        ctx: *mut MpvRenderCtx,
        cb: Option<extern "C" fn(*mut c_void)>,
        d: *mut c_void,
    );
    fn mpv_render_context_update(ctx: *mut MpvRenderCtx) -> u64;
    fn mpv_render_context_render(ctx: *mut MpvRenderCtx, params: *mut RenderParam) -> c_int;
    fn mpv_render_context_report_swap(ctx: *mut MpvRenderCtx);
    fn mpv_render_context_free(ctx: *mut MpvRenderCtx);
}

fn err_str(code: c_int) -> String {
    unsafe { CStr::from_ptr(mpv_error_string(code)) }.to_string_lossy().into_owned()
}

fn cs(s: &str) -> CString {
    CString::new(s).unwrap_or_default()
}

/// Avisos que o mpv manda das threads dele: o app reage na thread da interface.
pub trait Notify: Send + Sync + 'static {
    fn wakeup(&self, id: usize);
    fn frame(&self, id: usize);
}

static mut NOTIFY: Option<&'static dyn Notify> = None;

pub fn set_notify(n: &'static dyn Notify) {
    unsafe { NOTIFY = Some(n) };
}

extern "C" fn on_wakeup(d: *mut c_void) {
    #[allow(static_mut_refs)]
    if let Some(n) = unsafe { NOTIFY } {
        n.wakeup(d as usize);
    }
}

extern "C" fn on_update(d: *mut c_void) {
    #[allow(static_mut_refs)]
    if let Some(n) = unsafe { NOTIFY } {
        n.frame(d as usize);
    }
}

unsafe extern "C" fn gpa_trampoline(ctx: *mut c_void, name: *const c_char) -> *mut c_void {
    let f = unsafe { &*(ctx as *const &dyn Fn(&CStr) -> *const c_void) };
    f(unsafe { CStr::from_ptr(name) }) as *mut c_void
}

pub struct Player {
    pub id: usize,
    h: *mut MpvHandle,
    rctx: *mut MpvRenderCtx,
}

/// Valor de uma propriedade observada.
pub enum Prop {
    Flag(bool),
    Int(i64),
    Double(f64),
    Str(String),
    None,
}

pub enum PlayerEvent {
    Log(String),
    Prop(String, Prop),
    FileLoaded,
    PlaybackRestart,
    EndFile { error: bool, msg: String },
}

impl Player {
    pub fn new(id: usize, volume: f64) -> Result<Self, String> {
        let h = unsafe { mpv_create() };
        if h.is_null() {
            return Err("mpv_create falhou".into());
        }
        let p = Player { id, h, rctx: ptr::null_mut() };
        let vol = format!("{volume:.0}");
        // Linux: decodifica na GPU sem cópia (VAAPI -> textura GL, com o display do Wayland).
        // Windows/macOS: sem esse display a textura da GPU não chega ao OpenGL do Slint (no Windows o
        // quadro ficava roxo e liso): decodifica na GPU e copia para a RAM, como o Palco fazia.
        let hwdec = std::env::var("TELESPEC_HWDEC")
            .unwrap_or_else(|_| if cfg!(target_os = "linux") { "auto-safe" } else { "auto-copy-safe" }.into());
        let debug = std::env::var_os("TELESPEC_DEBUG").is_some();
        for (k, v) in [
            ("vo", "libmpv"),
            ("hwdec", hwdec.as_str()),
            ("config", "no"),
            ("load-scripts", "no"),
            ("ytdl", "no"),
            ("osc", "no"),
            ("idle", "yes"),
            ("keep-open", "no"),
            ("input-default-bindings", "no"),
            ("input-vo-keyboard", "no"),
            ("terminal", "no"),
            ("audio-client-name", "telespec"),
            ("volume", vol.as_str()),
            // lives; vídeos gravados e shorts vão sem cache (opção do loadfile)
            ("cache", "yes"),
            ("network-timeout", "100"),
            // live não precisa do cache padrão de 150 MiB
            ("demuxer-max-bytes", "32MiB"),
            ("demuxer-max-back-bytes", "8MiB"),
            // sem "stream-lavf-o=reconnect=1": o mpv já reconecta sozinho nos arquivos diretos, e essa opção
            // vale também para as playlists e os segmentos do HLS. No ffmpeg 6.1 (o do AppImage) toda
            // resposta sem tamanho ("chunked") parecia ter caído no fim, e cada pedaço esperava
            // 0+1+3 s para "reconectar": as lives travavam e o YouTube ficava sem imagem
            // scripts embutidos que o TeleSpec não usa (cada um é uma thread parada + memória)
            ("load-stats-overlay", "no"),
            ("load-console", "no"),
            ("load-select", "no"),
            ("load-commands", "no"),
            ("load-context-menu", "no"),
            ("load-positioning", "no"),
            ("load-auto-profiles", "no"),
            // decodificação em software (quando a GPU não decodifica): quadros direto no buffer
            ("vd-lavc-dr", "yes"),
            ("vd-lavc-threads", "4"),
        ] {
            let r = unsafe { mpv_set_option_string(h, cs(k).as_ptr(), cs(v).as_ptr()) };
            if r < 0 {
                eprintln!("mpv: opção {k}={v} recusada: {}", err_str(r));
            }
        }
        let r = unsafe { mpv_initialize(h) };
        unsafe { mpv_request_log_messages(h, cs(if debug { "v" } else { "warn" }).as_ptr()) };
        if r < 0 {
            unsafe { mpv_terminate_destroy(h) };
            return Err(format!("mpv_initialize: {}", err_str(r)));
        }
        for (name, fmt) in [
            ("pause", FORMAT_FLAG),
            ("mute", FORMAT_FLAG),
            ("volume", FORMAT_DOUBLE),
            ("paused-for-cache", FORMAT_FLAG),
            ("idle-active", FORMAT_FLAG),
            ("time-pos", FORMAT_DOUBLE),
            ("duration", FORMAT_DOUBLE),
            ("dwidth", FORMAT_INT64),
            ("dheight", FORMAT_INT64),
            ("height", FORMAT_INT64),
            ("hwdec-current", FORMAT_STRING),
            ("video-codec", FORMAT_STRING),
        ] {
            unsafe { mpv_observe_property(h, 0, cs(name).as_ptr(), fmt) };
        }
        unsafe { mpv_set_wakeup_callback(h, Some(on_wakeup), id as *mut c_void) };
        Ok(p)
    }

    pub fn has_render(&self) -> bool {
        !self.rctx.is_null()
    }

    /// Cria o contexto de render. Tem de rodar com o contexto OpenGL do Slint ativo
    /// (dentro do rendering notifier).
    pub fn init_render(
        &mut self,
        gpa: &dyn Fn(&CStr) -> *const c_void,
        wl_display: *mut c_void,
    ) -> Result<(), String> {
        let gpa_ref: &dyn Fn(&CStr) -> *const c_void = gpa;
        let mut init = OpenGLInitParams {
            get_proc_address: Some(gpa_trampoline),
            ctx: &gpa_ref as *const _ as *mut c_void,
        };
        let api = cs("opengl");
        let mut params = vec![
            RenderParam { ty: RENDER_PARAM_API_TYPE, data: api.as_ptr() as *mut c_void },
            RenderParam { ty: RENDER_PARAM_OPENGL_INIT_PARAMS, data: &mut init as *mut _ as *mut c_void },
        ];
        if !wl_display.is_null() {
            // sem isso o hwdec vaapi não acha a placa no Wayland (igual ao MpvItem do Palco)
            params.push(RenderParam { ty: RENDER_PARAM_WL_DISPLAY, data: wl_display });
        }
        params.push(RenderParam { ty: RENDER_PARAM_INVALID, data: ptr::null_mut() });
        let mut rctx = ptr::null_mut();
        let r = unsafe { mpv_render_context_create(&mut rctx, self.h, params.as_mut_ptr()) };
        if r < 0 {
            return Err(format!("mpv_render_context_create: {}", err_str(r)));
        }
        self.rctx = rctx;
        unsafe { mpv_render_context_set_update_callback(rctx, Some(on_update), self.id as *mut c_void) };
        Ok(())
    }

    /// true se o mpv tem quadro novo para desenhar.
    pub fn wants_frame(&self) -> bool {
        !self.rctx.is_null() && unsafe { mpv_render_context_update(self.rctx) } & RENDER_UPDATE_FRAME != 0
    }

    pub fn render(&self, fbo: u32, w: i32, h: i32) {
        if self.rctx.is_null() {
            return;
        }
        let mut f = OpenGLFbo { fbo: fbo as c_int, w, h, internal_format: GL_RGBA8 };
        let mut flip: c_int = 0;
        // não espera a hora do quadro: com vários players na mesma thread, cada espera somaria
        let mut block: c_int = 0;
        let mut params = [
            RenderParam { ty: RENDER_PARAM_OPENGL_FBO, data: &mut f as *mut _ as *mut c_void },
            RenderParam { ty: RENDER_PARAM_FLIP_Y, data: &mut flip as *mut _ as *mut c_void },
            RenderParam { ty: RENDER_PARAM_BLOCK_FOR_TARGET_TIME, data: &mut block as *mut _ as *mut c_void },
            RenderParam { ty: RENDER_PARAM_INVALID, data: ptr::null_mut() },
        ];
        unsafe { mpv_render_context_render(self.rctx, params.as_mut_ptr()) };
    }

    pub fn report_swap(&self) {
        if !self.rctx.is_null() {
            unsafe { mpv_render_context_report_swap(self.rctx) };
        }
    }

    /// Libera o contexto de render: precisa do contexto OpenGL ativo.
    pub fn free_render(&mut self) {
        if !self.rctx.is_null() {
            unsafe { mpv_render_context_free(self.rctx) };
            self.rctx = ptr::null_mut();
        }
    }

    /// O `loadfile` aceita o argumento de índice (mpv 0.38+, API do cliente 2.3+)?
    pub fn has_index_arg(&self) -> bool {
        let v = unsafe { mpv_client_api_version() } as u64;
        v >= (2 << 16) | 3
    }

    pub fn command(&self, args: &[&str]) {
        let owned: Vec<CString> = args.iter().map(|a| cs(a)).collect();
        let mut ptrs: Vec<*const c_char> = owned.iter().map(|c| c.as_ptr()).collect();
        ptrs.push(ptr::null());
        let r = unsafe { mpv_command(self.h, ptrs.as_mut_ptr()) };
        if r < 0 {
            eprintln!("mpv {:?}: {}", args, err_str(r));
        }
    }

    /// Lê uma propriedade como texto ("" se não existir).
    pub fn get(&self, name: &str) -> String {
        let p = unsafe { mpv_get_property_string(self.h, cs(name).as_ptr()) };
        if p.is_null() {
            return String::new();
        }
        let s = unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned();
        unsafe { mpv_free(p as *mut c_void) };
        s
    }

    /// Tem alguma faixa de áudio carregada.
    pub fn has_audio_track(&self) -> bool {
        let n: usize = self.get("track-list/count").parse().unwrap_or(0);
        (0..n).any(|i| self.get(&format!("track-list/{i}/type")) == "audio")
    }

    pub fn set(&self, name: &str, value: &str) {
        unsafe { mpv_set_property_string(self.h, cs(name).as_ptr(), cs(value).as_ptr()) };
    }

    /// Esvazia a fila de eventos (chamar na thread da interface depois do wakeup).
    pub fn drain_events(&self) -> Vec<PlayerEvent> {
        let mut out = Vec::new();
        loop {
            let ev = unsafe { &*mpv_wait_event(self.h, 0.0) };
            match ev.event_id {
                EVENT_NONE => break,
                EVENT_SHUTDOWN => break,
                EVENT_FILE_LOADED => out.push(PlayerEvent::FileLoaded),
                EVENT_LOG_MESSAGE => {
                    let m = unsafe { &*(ev.data as *const EventLogMessage) };
                    let s = |p: *const c_char| unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned();
                    let text: String = s(m.text).trim_end().chars().take(300).collect();
                    out.push(PlayerEvent::Log(format!("[{}] {}: {}", s(m.prefix), s(m.level), text)));
                }
                EVENT_PLAYBACK_RESTART => out.push(PlayerEvent::PlaybackRestart),
                EVENT_END_FILE => {
                    let ef = unsafe { &*(ev.data as *const EventEndFile) };
                    let error = ef.reason == END_FILE_REASON_ERROR;
                    let msg = if error { err_str(ef.error) } else { String::new() };
                    if ef.reason == END_FILE_REASON_EOF || error {
                        out.push(PlayerEvent::EndFile { error, msg });
                    }
                }
                EVENT_PROPERTY_CHANGE => {
                    let p = unsafe { &*(ev.data as *const EventProperty) };
                    let name = unsafe { CStr::from_ptr(p.name) }.to_string_lossy().into_owned();
                    let val = unsafe {
                        match p.format {
                            FORMAT_FLAG => Prop::Flag(*(p.data as *const c_int) != 0),
                            FORMAT_INT64 => Prop::Int(*(p.data as *const i64)),
                            FORMAT_DOUBLE => Prop::Double(*(p.data as *const f64)),
                            FORMAT_STRING => {
                                let s = *(p.data as *const *const c_char);
                                Prop::Str(CStr::from_ptr(s).to_string_lossy().into_owned())
                            }
                            FORMAT_NONE => Prop::None,
                            _ => Prop::None,
                        }
                    };
                    out.push(PlayerEvent::Prop(name, val));
                }
                _ => {}
            }
        }
        out
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        // o render já tem de ter sido liberado com o contexto OpenGL ativo (free_render)
        if !self.rctx.is_null() {
            eprintln!("aviso: player {} destruído com contexto de render ainda vivo", self.id);
            self.free_render();
        }
        unsafe {
            mpv_set_wakeup_callback(self.h, None, ptr::null_mut());
            mpv_terminate_destroy(self.h);
        }
    }
}
