//! Desenho dos vídeos: cada vaga tem uma textura OpenGL onde o mpv desenha (render API), e o
//! Slint mostra a textura como uma imagem comum. Roda dentro do rendering notifier do Slint,
//! com o contexto OpenGL dele ativo (validado na prova de conceito slint-poc).

use crate::player::Player;
use glow::HasContext;
use raw_window_handle::{HasDisplayHandle, RawDisplayHandle};
use std::ffi::c_void;
use std::num::NonZeroU32;

#[derive(Default)]
struct Tex {
    tex: Option<glow::NativeTexture>,
    fbo: Option<glow::NativeFramebuffer>,
    w: i32,
    h: i32,
    rendered: bool,
}

pub struct Video {
    gl: Option<glow::Context>,
    wl_display: *mut c_void,
    texs: Vec<Tex>,
    /// tamanho (px físicos) em que cada vaga aparece na tela; 0 = ainda não informado
    pub tile_size: Vec<(i32, i32)>,
    /// limite quando a interface não informou o tamanho da vaga
    pub max_size: (i32, i32),
}

impl Video {
    pub fn new(slots: usize) -> Self {
        Video {
            gl: None,
            wl_display: std::ptr::null_mut(),
            texs: (0..slots).map(|_| Tex::default()).collect(),
            tile_size: vec![(0, 0); slots],
            max_size: (1920, 1080),
        }
    }

    pub fn setup(&mut self, api: &slint::GraphicsAPI<'_>, window: &slint::Window) {
        let slint::GraphicsAPI::NativeOpenGL { get_proc_address } = api else {
            log::warn!("o renderizador não é OpenGL: o vídeo não vai aparecer");
            return;
        };
        let gl = unsafe { glow::Context::from_loader_function_cstr(|s| get_proc_address(s)) };
        unsafe {
            let s = |p| gl.get_parameter_string(p);
            let (vendor, renderer, version) = (s(glow::VENDOR), s(glow::RENDERER), s(glow::VERSION));
            log::info!("OpenGL: {vendor} | {renderer} | {version}");
        }
        self.gl = Some(gl);
        if let Ok(dh) = window.window_handle().display_handle()
            && let RawDisplayHandle::Wayland(w) = dh.as_raw()
        {
            self.wl_display = w.display.as_ptr();
        }
    }

    /// Renderizador por software (driver genérico): avisa o usuário, como o Palco fazia.
    pub fn is_software(&self) -> bool {
        let Some(gl) = &self.gl else { return false };
        let r = unsafe { format!("{} {}", gl.get_parameter_string(glow::VENDOR), gl.get_parameter_string(glow::RENDERER)) }
            .to_lowercase();
        ["llvmpipe", "softpipe", "gdi generic", "basic render", "swiftshader", "software rasterizer"]
            .iter()
            .any(|k| r.contains(k))
    }

    fn target(&self, i: usize, vw: i64, vh: i64) -> (i32, i32) {
        let (tw, th) = match self.tile_size.get(i) {
            Some(&(w, h)) if w > 0 && h > 0 => (w as f32, h as f32),
            _ => (self.max_size.0 as f32, self.max_size.1 as f32),
        };
        let (vw, vh) = (vw as f32, vh as f32);
        let s = (tw / vw).min(th / vh);
        (((vw * s).round() as i32).max(16), ((vh * s).round() as i32).max(16))
    }

    /// Desenha os quadros novos. Devolve as vagas cuja imagem (textura) mudou e precisa ser
    /// entregue de novo à interface.
    pub fn render(&mut self, api: &slint::GraphicsAPI<'_>, players: &mut [Option<&mut Player>]) -> Vec<(usize, slint::Image)> {
        let slint::GraphicsAPI::NativeOpenGL { get_proc_address } = api else { return vec![] };
        let mut out = Vec::new();
        let targets: Vec<(i32, i32)> = players
            .iter()
            .enumerate()
            .map(|(i, p)| match p {
                Some(p) if p.vw > 0 && p.vh > 0 => self.target(i, p.vw, p.vh),
                _ => (0, 0),
            })
            .collect();
        let Some(gl) = self.gl.as_ref() else { return out };
        let saved = unsafe { GlState::save(gl) };
        for (i, p) in players.iter_mut().enumerate() {
            let Some(p) = p else { continue };
            if !p.mpv.has_render()
                && let Err(e) = p.mpv.init_render(*get_proc_address, self.wl_display)
            {
                log::warn!("vaga {i}: {e}");
                continue;
            }
            let wants = p.mpv.wants_frame();
            let (w, h) = targets[i];
            if w <= 0 || h <= 0 {
                continue;
            }
            let t = &mut self.texs[i];
            let mut recreated = false;
            if t.w != w || t.h != h || t.tex.is_none() {
                unsafe {
                    if let Some(f) = t.fbo.take() {
                        gl.delete_framebuffer(f);
                    }
                    if let Some(x) = t.tex.take() {
                        gl.delete_texture(x);
                    }
                    let tex = gl.create_texture().expect("textura");
                    gl.bind_texture(glow::TEXTURE_2D, Some(tex));
                    gl.tex_image_2d(
                        glow::TEXTURE_2D,
                        0,
                        glow::RGBA8 as i32,
                        w,
                        h,
                        0,
                        glow::RGBA,
                        glow::UNSIGNED_BYTE,
                        glow::PixelUnpackData::Slice(None),
                    );
                    for (k, v) in [
                        (glow::TEXTURE_MIN_FILTER, glow::LINEAR),
                        (glow::TEXTURE_MAG_FILTER, glow::LINEAR),
                        (glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE),
                        (glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE),
                    ] {
                        gl.tex_parameter_i32(glow::TEXTURE_2D, k, v as i32);
                    }
                    let fbo = gl.create_framebuffer().expect("fbo");
                    gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
                    gl.framebuffer_texture_2d(glow::FRAMEBUFFER, glow::COLOR_ATTACHMENT0, glow::TEXTURE_2D, Some(tex), 0);
                    gl.clear_color(0.0, 0.0, 0.0, 1.0);
                    gl.clear(glow::COLOR_BUFFER_BIT);
                    t.tex = Some(tex);
                    t.fbo = Some(fbo);
                }
                t.w = w;
                t.h = h;
                recreated = true;
                let img = unsafe {
                    slint::BorrowedOpenGLTextureBuilder::new_gl_2d_rgba_texture(t.tex.unwrap().0, (w as u32, h as u32).into())
                        .build()
                };
                out.push((i, img));
            }
            if wants || recreated {
                p.mpv.render(t.fbo.unwrap().0.get(), w, h);
                t.rendered = true;
            }
        }
        unsafe { saved.restore(gl) };
        out
    }

    pub fn after_render(&mut self, players: &mut [Option<&mut Player>]) {
        for (i, p) in players.iter_mut().enumerate() {
            if let Some(p) = p
                && self.texs[i].rendered
            {
                p.mpv.report_swap();
                self.texs[i].rendered = false;
            }
        }
    }

    /// Libera a textura da vaga (o vídeo parou). Precisa do OpenGL ativo: chame no notifier.
    pub fn drop_texture(&mut self, i: usize) -> bool {
        let Some(gl) = &self.gl else { return false };
        let t = &mut self.texs[i];
        let had = t.tex.is_some();
        unsafe {
            if let Some(f) = t.fbo.take() {
                gl.delete_framebuffer(f);
            }
            if let Some(x) = t.tex.take() {
                gl.delete_texture(x);
            }
        }
        t.w = 0;
        t.h = 0;
        had
    }

    pub fn teardown(&mut self, players: &mut [Option<&mut Player>]) {
        for p in players.iter_mut().flatten() {
            p.mpv.free_render();
        }
        for i in 0..self.texs.len() {
            self.drop_texture(i);
        }
        self.gl = None;
    }
}

/// Estado do OpenGL que o femtovg espera encontrar como deixou.
struct GlState {
    fbo: i32,
    viewport: [i32; 4],
    program: i32,
    vao: i32,
    array_buffer: i32,
    active_tex: i32,
    tex2d: i32,
    blend: bool,
    scissor: bool,
    stencil: bool,
    depth: bool,
    cull: bool,
    unpack_align: i32,
}

impl GlState {
    unsafe fn save(gl: &glow::Context) -> Self {
        unsafe {
            let mut viewport = [0; 4];
            gl.get_parameter_i32_slice(glow::VIEWPORT, &mut viewport);
            GlState {
                fbo: gl.get_parameter_i32(glow::FRAMEBUFFER_BINDING),
                viewport,
                program: gl.get_parameter_i32(glow::CURRENT_PROGRAM),
                vao: gl.get_parameter_i32(glow::VERTEX_ARRAY_BINDING),
                array_buffer: gl.get_parameter_i32(glow::ARRAY_BUFFER_BINDING),
                active_tex: gl.get_parameter_i32(glow::ACTIVE_TEXTURE),
                tex2d: gl.get_parameter_i32(glow::TEXTURE_BINDING_2D),
                blend: gl.is_enabled(glow::BLEND),
                scissor: gl.is_enabled(glow::SCISSOR_TEST),
                stencil: gl.is_enabled(glow::STENCIL_TEST),
                depth: gl.is_enabled(glow::DEPTH_TEST),
                cull: gl.is_enabled(glow::CULL_FACE),
                unpack_align: gl.get_parameter_i32(glow::UNPACK_ALIGNMENT),
            }
        }
    }

    unsafe fn restore(&self, gl: &glow::Context) {
        let nz = |v: i32| NonZeroU32::new(v as u32);
        unsafe {
            gl.bind_framebuffer(glow::FRAMEBUFFER, nz(self.fbo).map(glow::NativeFramebuffer));
            gl.viewport(self.viewport[0], self.viewport[1], self.viewport[2], self.viewport[3]);
            gl.use_program(nz(self.program).map(glow::NativeProgram));
            gl.bind_vertex_array(nz(self.vao).map(glow::NativeVertexArray));
            gl.bind_buffer(glow::ARRAY_BUFFER, nz(self.array_buffer).map(glow::NativeBuffer));
            gl.active_texture(self.active_tex as u32);
            gl.bind_texture(glow::TEXTURE_2D, nz(self.tex2d).map(glow::NativeTexture));
            let set = |cap, on: bool| if on { gl.enable(cap) } else { gl.disable(cap) };
            set(glow::BLEND, self.blend);
            set(glow::SCISSOR_TEST, self.scissor);
            set(glow::STENCIL_TEST, self.stencil);
            set(glow::DEPTH_TEST, self.depth);
            set(glow::CULL_FACE, self.cull);
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, self.unpack_align);
        }
    }
}
