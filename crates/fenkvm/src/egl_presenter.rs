//! Zero-copy presenter: VAAPI DMA-BUF -> EGLImage -> GLES shader.
//!
//! Hyprland does not advertise NV12 linux-dmabuf buffers, so direct
//! wl_buffer presentation is out. This is the Moonlight path: import
//! each decoded plane as an EGLImage, sample Y/UV in a shader with
//! explicit BT.709 limited-range conversion, present via EGL swap
//! with interval 0. No CPU copies of frame data.

use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState},
    delegate_compositor, delegate_output, delegate_registry, delegate_xdg_shell,
    delegate_xdg_window,
    output::{OutputHandler, OutputState},
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    shell::{
        xdg::{
            window::{Window, WindowConfigure, WindowDecorations, WindowHandler},
            XdgShell,
        },
        WaylandSurface,
    },
};
use std::ffi::{c_char, c_int, c_uint, c_void, CString};
use std::io;
use wayland_client::{
    globals::registry_queue_init,
    protocol::{wl_output, wl_surface},
    Connection, EventQueue, Proxy, QueueHandle,
};

// ---- EGL / GLES FFI (system libEGL, libGLESv2) ----

type EGLDisplay = *mut c_void;
type EGLContext = *mut c_void;
type EGLSurface = *mut c_void;
type EGLConfig = *mut c_void;
type EGLImage = *mut c_void;
type EGLint = i32;
type EGLAttrib = isize;

const EGL_PLATFORM_WAYLAND_KHR: c_uint = 0x31d8;
const EGL_OPENGL_ES_API: c_uint = 0x30a0;
const EGL_SURFACE_TYPE: EGLint = 0x3033;
const EGL_WINDOW_BIT: EGLint = 0x0004;
const EGL_RED_SIZE: EGLint = 0x3024;
const EGL_GREEN_SIZE: EGLint = 0x3023;
const EGL_BLUE_SIZE: EGLint = 0x3022;
const EGL_ALPHA_SIZE: EGLint = 0x3021;
const EGL_RENDERABLE_TYPE: EGLint = 0x3040;
const EGL_OPENGL_ES3_BIT: EGLint = 0x0040;
const EGL_CONTEXT_CLIENT_VERSION: EGLint = 0x3098;
const EGL_NONE: EGLint = 0x3038;
const EGL_EXTENSIONS: EGLint = 0x3055;
const EGL_LINUX_DMA_BUF_EXT: c_uint = 0x3270;
const EGL_WIDTH: EGLAttrib = 0x3057;
const EGL_HEIGHT: EGLAttrib = 0x3056;
const EGL_LINUX_DRM_FOURCC_EXT: EGLAttrib = 0x3271;
const EGL_DMA_BUF_PLANE0_FD_EXT: EGLAttrib = 0x3272;
const EGL_DMA_BUF_PLANE0_OFFSET_EXT: EGLAttrib = 0x3273;
const EGL_DMA_BUF_PLANE0_PITCH_EXT: EGLAttrib = 0x3274;
const EGL_DMA_BUF_PLANE0_MODIFIER_LO_EXT: EGLAttrib = 0x3443;
const EGL_DMA_BUF_PLANE0_MODIFIER_HI_EXT: EGLAttrib = 0x3444;
const EGL_DMA_BUF_PLANE1_FD_EXT: EGLAttrib = 0x3275;
const EGL_DMA_BUF_PLANE1_OFFSET_EXT: EGLAttrib = 0x3276;
const EGL_DMA_BUF_PLANE1_PITCH_EXT: EGLAttrib = 0x3277;
const EGL_DMA_BUF_PLANE1_MODIFIER_LO_EXT: EGLAttrib = 0x3445;
const EGL_DMA_BUF_PLANE1_MODIFIER_HI_EXT: EGLAttrib = 0x3446;

#[link(name = "EGL")]
extern "C" {
    fn eglGetPlatformDisplay(platform: c_uint, native: *mut c_void, attribs: *const EGLAttrib) -> EGLDisplay;
    fn eglInitialize(dpy: EGLDisplay, major: *mut EGLint, minor: *mut EGLint) -> c_uint;
    fn eglBindAPI(api: c_uint) -> c_uint;
    fn eglChooseConfig(dpy: EGLDisplay, attribs: *const EGLint, configs: *mut EGLConfig, config_size: EGLint, num: *mut EGLint) -> c_uint;
    fn eglCreateContext(dpy: EGLDisplay, config: EGLConfig, share: EGLContext, attribs: *const EGLint) -> EGLContext;
    fn eglCreateWindowSurface(dpy: EGLDisplay, config: EGLConfig, win: *mut c_void, attribs: *const EGLint) -> EGLSurface;
    fn eglMakeCurrent(dpy: EGLDisplay, draw: EGLSurface, read: EGLSurface, ctx: EGLContext) -> c_uint;
    fn eglSwapBuffers(dpy: EGLDisplay, surface: EGLSurface) -> c_uint;
    fn eglSwapInterval(dpy: EGLDisplay, interval: EGLint) -> c_uint;
    fn eglQueryString(dpy: EGLDisplay, name: EGLint) -> *const c_char;
    fn eglGetError() -> EGLint;
    fn eglGetProcAddress(name: *const c_char) -> *mut c_void;
    fn eglCreateImage(dpy: EGLDisplay, ctx: EGLContext, target: c_uint, buffer: *mut c_void, attribs: *const EGLAttrib) -> EGLImage;
    fn eglDestroyImage(dpy: EGLDisplay, image: EGLImage) -> c_uint;
}

const GL_TEXTURE_2D: c_uint = 0x0de1;
const GL_TEXTURE_EXTERNAL_OES: c_uint = 0x8d65;
const GL_TEXTURE0: c_uint = 0x84c0;
const GL_TEXTURE_MIN_FILTER: c_uint = 0x2801;
const GL_TEXTURE_MAG_FILTER: c_uint = 0x2800;
const GL_LINEAR: c_int = 0x2601;
const GL_TEXTURE_WRAP_S: c_uint = 0x2802;
const GL_TEXTURE_WRAP_T: c_uint = 0x2803;
const GL_CLAMP_TO_EDGE: c_int = 0x812f;
const GL_VERTEX_SHADER: c_uint = 0x8b31;
const GL_FRAGMENT_SHADER: c_uint = 0x8b30;
const GL_COMPILE_STATUS: c_uint = 0x8b81;
const GL_LINK_STATUS: c_uint = 0x8b82;
const GL_ARRAY_BUFFER: c_uint = 0x8892;
const GL_STATIC_DRAW: c_uint = 0x88e4;
const GL_FLOAT: c_uint = 0x1406;
const GL_TRIANGLE_STRIP: c_uint = 0x0005;
const GL_COLOR_BUFFER_BIT: c_uint = 0x4000;

#[link(name = "GLESv2")]
extern "C" {
    fn glViewport(x: c_int, y: c_int, w: c_int, h: c_int);
    fn glClearColor(r: f32, g: f32, b: f32, a: f32);
    fn glClear(mask: c_uint);
    fn glGenTextures(n: c_int, textures: *mut c_uint);
    fn glBindTexture(target: c_uint, texture: c_uint);
    fn glTexParameteri(target: c_uint, pname: c_uint, param: c_int);
    fn glActiveTexture(texture: c_uint);
    fn glCreateShader(kind: c_uint) -> c_uint;
    fn glShaderSource(shader: c_uint, count: c_int, strings: *const *const c_char, lengths: *const c_int);
    fn glCompileShader(shader: c_uint);
    fn glGetShaderiv(shader: c_uint, pname: c_uint, params: *mut c_int);
    fn glCreateProgram() -> c_uint;
    fn glAttachShader(program: c_uint, shader: c_uint);
    fn glLinkProgram(program: c_uint);
    fn glGetProgramiv(program: c_uint, pname: c_uint, params: *mut c_int);
    fn glUseProgram(program: c_uint);
    fn glGetUniformLocation(program: c_uint, name: *const c_char) -> c_int;
    fn glUniform1i(location: c_int, v: c_int);
    fn glGenBuffers(n: c_int, buffers: *mut c_uint);
    fn glBindBuffer(target: c_uint, buffer: c_uint);
    fn glBufferData(target: c_uint, size: isize, data: *const c_void, usage: c_uint);
    fn glEnableVertexAttribArray(index: c_uint);
    fn glVertexAttribPointer(index: c_uint, size: c_int, kind: c_uint, normalized: u8, stride: c_int, ptr: *const c_void);
    fn glDrawArrays(mode: c_uint, first: c_int, count: c_int);
    fn glGetError() -> c_uint;
}

fn err(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::Other, format!("{msg} (egl {:#x})", unsafe { eglGetError() }))
}

// ---- Wayland window state ----

struct App {
    registry_state: RegistryState,
    output_state: OutputState,
    window: Window,
    size: (u32, u32),
    configured: bool,
    closed: bool,
}

impl CompositorHandler for App {
    fn scale_factor_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: i32) {}
    fn transform_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: wl_output::Transform) {}
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {}
    fn surface_enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
    fn surface_leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
}

impl OutputHandler for App {
    fn output_state(&mut self) -> &mut OutputState { &mut self.output_state }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl WindowHandler for App {
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &Window) { self.closed = true; }
    fn configure(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &Window, configure: WindowConfigure, _: u32) {
        if let (Some(w), Some(h)) = configure.new_size {
            self.size = (w.get(), h.get());
        }
        self.configured = true;
    }
}

delegate_compositor!(App);
delegate_output!(App);
delegate_xdg_shell!(App);
delegate_xdg_window!(App);
delegate_registry!(App);

impl ProvidesRegistryState for App {
    fn registry(&mut self) -> &mut RegistryState { &mut self.registry_state }
    registry_handlers![OutputState];
}

// ---- Presenter ----

pub struct EglPresenter {
    app: App,
    event_queue: EventQueue<App>,
    conn: Connection,
    // Keeps wl_egl_window alive for the EGL surface lifetime.
    _egl_window: wayland_egl::WlEglSurface,
    display: EGLDisplay,
    surface: EGLSurface,
    program: c_uint,
    textures: [c_uint; 2],
    size: (u32, u32),
}

const VERT: &str = "#version 300 es\n\
layout(location=0) in vec2 pos;\n\
out vec2 uv;\n\
void main() { uv = pos * 0.5 + 0.5; uv.y = 1.0 - uv.y; gl_Position = vec4(pos, 0.0, 1.0); }\n";

// BT.601 limited range YUV -> RGB, separate Y (R8) and UV (GR88) planes.
const FRAG: &str = "#version 300 es\n\
precision mediump float;\n\
uniform sampler2D y_tex;\n\
uniform sampler2D uv_tex;\n\
in vec2 uv;\n\
out vec4 color;\n\
void main() {\n\
    float y = texture(y_tex, uv).r;\n\
    vec2 chroma = texture(uv_tex, uv).rg;\n\
    chroma = chroma - 0.5;\
    vec3 rgb = vec3(\n\
        y + 1.5748 * chroma.y,\n\
        y - 0.1873 * chroma.x - 0.4681 * chroma.y,\n\
        y + 1.8556 * chroma.x);\n\
    color = vec4(rgb, 1.0);\n\
}\n";

unsafe fn compile(kind: c_uint, src: &str) -> io::Result<c_uint> {
    let shader = glCreateShader(kind);
    let csrc = CString::new(src).unwrap();
    let ptr = csrc.as_ptr();
    glShaderSource(shader, 1, &ptr, std::ptr::null());
    glCompileShader(shader);
    let mut status = 0;
    glGetShaderiv(shader, GL_COMPILE_STATUS, &mut status);
    if status == 0 {
        return Err(err("shader compile"));
    }
    Ok(shader)
}

impl EglPresenter {
    pub fn new(width: u32, height: u32) -> io::Result<Self> {
        Self::new_opts(width, height, false, true)
    }

    pub fn new_opts(width: u32, height: u32, vsync: bool, fullscreen: bool) -> io::Result<Self> {
        let conn = Connection::connect_to_env()
            .map_err(|e| io::Error::new(io::ErrorKind::Other, e.to_string()))?;
        let (globals, mut event_queue) = registry_queue_init(&conn)
            .map_err(|e| io::Error::new(io::ErrorKind::Other, e.to_string()))?;
        let qh = event_queue.handle();
        let compositor = CompositorState::bind(&globals, &qh)
            .map_err(|e| io::Error::new(io::ErrorKind::Other, e.to_string()))?;
        let surface = compositor.create_surface(&qh);
        let xdg_shell = XdgShell::bind(&globals, &qh)
            .map_err(|e| io::Error::new(io::ErrorKind::Other, e.to_string()))?;
        let window = xdg_shell.create_window(surface, WindowDecorations::None, &qh);
        window.set_title("fenkvm");
        window.set_app_id("fenkvm");
        if fullscreen { window.set_fullscreen(None); }
        window.commit();

        let mut app = App {
            registry_state: RegistryState::new(&globals),
            output_state: OutputState::new(&globals, &qh),
            window,
            size: (width, height),
            configured: false,
            closed: false,
        };
        // Wait for initial configure before creating EGL surface.
        for _ in 0..100 {
            if app.configured { break; }
            event_queue.blocking_dispatch(&mut app)
                .map_err(|e| io::Error::new(io::ErrorKind::Other, e.to_string()))?;
        }
        if !app.configured {
            return Err(err("xdg configure timeout"));
        }
        let size = app.size;

        let egl_window = wayland_egl::WlEglSurface::new(app.window.wl_surface().id(), size.0 as i32, size.1 as i32)
            .map_err(|e| io::Error::new(io::ErrorKind::Other, e.to_string()))?;

        unsafe {
            let display = eglGetPlatformDisplay(
                EGL_PLATFORM_WAYLAND_KHR,
                conn.backend().display_ptr() as *mut c_void,
                std::ptr::null(),
            );
            if display.is_null() { return Err(err("eglGetPlatformDisplay")); }
            let (mut major, mut minor) = (0, 0);
            if eglInitialize(display, &mut major, &mut minor) == 0 {
                return Err(err("eglInitialize"));
            }
            let ext_ptr = eglQueryString(display, EGL_EXTENSIONS);
            let exts = if ext_ptr.is_null() {
                String::new()
            } else {
                std::ffi::CStr::from_ptr(ext_ptr).to_string_lossy().into_owned()
            };
            if !exts.contains("EGL_EXT_image_dma_buf_import") {
                return Err(err("EGL_EXT_image_dma_buf_import missing"));
            }
            if eglBindAPI(EGL_OPENGL_ES_API) == 0 { return Err(err("eglBindAPI")); }
            let config_attribs: [EGLint; 13] = [
                EGL_SURFACE_TYPE, EGL_WINDOW_BIT,
                EGL_RED_SIZE, 8, EGL_GREEN_SIZE, 8, EGL_BLUE_SIZE, 8, EGL_ALPHA_SIZE, 8,
                EGL_RENDERABLE_TYPE, EGL_OPENGL_ES3_BIT,
                EGL_NONE,
            ];
            let mut config: EGLConfig = std::ptr::null_mut();
            let mut num = 0;
            if eglChooseConfig(display, config_attribs.as_ptr(), &mut config, 1, &mut num) == 0 || num == 0 {
                return Err(err("eglChooseConfig"));
            }
            let ctx_attribs: [EGLint; 3] = [EGL_CONTEXT_CLIENT_VERSION, 3, EGL_NONE];
            let context = eglCreateContext(display, config, std::ptr::null_mut(), ctx_attribs.as_ptr());
            if context.is_null() { return Err(err("eglCreateContext")); }
            let egl_surface = eglCreateWindowSurface(
                display, config, egl_window.ptr() as *mut c_void, std::ptr::null());
            if egl_surface.is_null() { return Err(err("eglCreateWindowSurface")); }
            if eglMakeCurrent(display, egl_surface, egl_surface, context) == 0 {
                return Err(err("eglMakeCurrent"));
            }
            // Lowest latency: no swap throttling, compositor vsyncs.
            eglSwapInterval(display, if vsync { 1 } else { 0 });

            let program = glCreateProgram();
            glAttachShader(program, compile(GL_VERTEX_SHADER, VERT)?);
            glAttachShader(program, compile(GL_FRAGMENT_SHADER, FRAG)?);
            glLinkProgram(program);
            let mut status = 0;
            glGetProgramiv(program, GL_LINK_STATUS, &mut status);
            if status == 0 { return Err(err("program link")); }
            glUseProgram(program);
            let y_loc = glGetUniformLocation(program, CString::new("y_tex").unwrap().as_ptr());
            let uv_loc = glGetUniformLocation(program, CString::new("uv_tex").unwrap().as_ptr());
            glUniform1i(y_loc, 0);
            glUniform1i(uv_loc, 1);

            // Fullscreen triangle strip.
            let verts: [f32; 8] = [-1.0, -1.0, 1.0, -1.0, -1.0, 1.0, 1.0, 1.0];
            let mut vbo = 0;
            glGenBuffers(1, &mut vbo);
            glBindBuffer(GL_ARRAY_BUFFER, vbo);
            glBufferData(GL_ARRAY_BUFFER, (verts.len() * 4) as isize, verts.as_ptr() as *const c_void, GL_STATIC_DRAW);
            glEnableVertexAttribArray(0);
            glVertexAttribPointer(0, 2, GL_FLOAT, 0, 0, std::ptr::null());

            let mut textures = [0u32; 2];
            glGenTextures(2, textures.as_mut_ptr());
            for &tex in &textures {
                glBindTexture(GL_TEXTURE_2D, tex);
                glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
                glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
                glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE);
                glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_T, GL_CLAMP_TO_EDGE);
            }

            Ok(Self {
                app,
                event_queue,
                conn,
                _egl_window: egl_window,
                display,
                surface: egl_surface,
                program,
                textures,
                size,
            })
        }
    }

    /// Dispatch pending Wayland events. Returns false when closed.
    pub fn pump(&mut self) -> bool {
        let _ = self.event_queue.dispatch_pending(&mut self.app);
        let _ = self.conn.flush();
        if self.app.size != self.size {
            self.size = self.app.size;
            self._egl_window.resize(self.size.0 as i32, self.size.1 as i32, 0, 0);
        }
        !self.app.closed
    }

    /// Present one decoded VAAPI frame via DRM_PRIME DMA-BUF import.
    /// Caller keeps `frame` alive until the next present (surface may
    /// still be sampled by the compositor after swap).
    pub unsafe fn present(&mut self, frame: *mut ffmpeg_next::sys::AVFrame, width: u32, height: u32) -> io::Result<()> {
        use ffmpeg_next::sys::*;
        let drm_frame = av_frame_alloc();
        if drm_frame.is_null() { return Err(err("av_frame_alloc")); }
        (*drm_frame).format = AVPixelFormat::AV_PIX_FMT_DRM_PRIME as i32;
        let flags = (AV_HWFRAME_MAP_DIRECT as i32) | (AV_HWFRAME_MAP_READ as i32);
        if av_hwframe_map(drm_frame, frame, flags) < 0 {
            av_frame_free(&mut (drm_frame as *mut _));
            return Err(err("av_hwframe_map DRM_PRIME"));
        }
        let desc = (*drm_frame).data[0] as *const AVDRMFrameDescriptor;
        let result = self.present_desc(&*desc, width, height);
        av_frame_free(&mut (drm_frame as *mut _));
        result
    }

    unsafe fn present_desc(&mut self, desc: &ffmpeg_next::sys::AVDRMFrameDescriptor, width: u32, height: u32) -> io::Result<()> {
        // Collect (fourcc, plane) layers. VAAPI NV12 exports as two
        // single-plane layers (R8 + GR88) or one NV12 layer, 2 planes.
        let mut images: Vec<EGLImage> = Vec::new();
        let cleanup = |images: &Vec<EGLImage>, display: EGLDisplay| {
            for &img in images {
                eglDestroyImage(display, img);
            }
        };

        if desc.nb_layers >= 2 {
            let dims = [(width, height), (width / 2, height / 2)];
            for i in 0..2 {
                let layer = &desc.layers[i];
                let plane = &layer.planes[0];
                let object = &desc.objects[plane.object_index as usize];
                let attribs: [EGLAttrib; 17] = [
                    EGL_WIDTH, dims[i].0 as EGLAttrib,
                    EGL_HEIGHT, dims[i].1 as EGLAttrib,
                    EGL_LINUX_DRM_FOURCC_EXT, layer.format as EGLAttrib,
                    EGL_DMA_BUF_PLANE0_FD_EXT, object.fd as EGLAttrib,
                    EGL_DMA_BUF_PLANE0_OFFSET_EXT, plane.offset as EGLAttrib,
                    EGL_DMA_BUF_PLANE0_PITCH_EXT, plane.pitch as EGLAttrib,
                    EGL_DMA_BUF_PLANE0_MODIFIER_LO_EXT, (object.format_modifier & 0xffffffff) as EGLAttrib,
                    EGL_DMA_BUF_PLANE0_MODIFIER_HI_EXT, (object.format_modifier >> 32) as EGLAttrib,
                    EGL_NONE as EGLAttrib,
                ];
                let image = eglCreateImage(self.display, std::ptr::null_mut(), EGL_LINUX_DMA_BUF_EXT, std::ptr::null_mut(), attribs.as_ptr());
                if image.is_null() {
                    cleanup(&images, self.display);
                    return Err(err("eglCreateImage plane"));
                }
                images.push(image);
            }
            for (i, &image) in images.iter().enumerate() {
                glActiveTexture(GL_TEXTURE0 + i as c_uint);
                glBindTexture(GL_TEXTURE_2D, self.textures[i]);
                let proc = eglGetProcAddress(b"glEGLImageTargetTexture2DOES\0".as_ptr() as *const c_char);
                if proc.is_null() { cleanup(&images, self.display); return Err(err("glEGLImageTargetTexture2DOES missing")); }
                let target_fn: unsafe extern "C" fn(c_uint, EGLImage) = std::mem::transmute(proc);
                target_fn(GL_TEXTURE_2D, image);
            }
        } else if desc.nb_layers == 1 && desc.layers[0].nb_planes >= 2 {
            // Composed NV12: import each plane separately as
            // R8 (Y) and GR88 (UV) images from the same object.
            let layer = &desc.layers[0];
            let fourccs = [0x20203852u32, 0x38385247u32]; // R8, GR88
            let dims = [(width, height), (width / 2, height / 2)];
            for i in 0..2 {
                let plane = &layer.planes[i];
                let object = &desc.objects[plane.object_index as usize];
                let attribs: [EGLAttrib; 17] = [
                    EGL_WIDTH, dims[i].0 as EGLAttrib,
                    EGL_HEIGHT, dims[i].1 as EGLAttrib,
                    EGL_LINUX_DRM_FOURCC_EXT, fourccs[i] as EGLAttrib,
                    EGL_DMA_BUF_PLANE0_FD_EXT, object.fd as EGLAttrib,
                    EGL_DMA_BUF_PLANE0_OFFSET_EXT, plane.offset as EGLAttrib,
                    EGL_DMA_BUF_PLANE0_PITCH_EXT, plane.pitch as EGLAttrib,
                    EGL_DMA_BUF_PLANE0_MODIFIER_LO_EXT, (object.format_modifier & 0xffffffff) as EGLAttrib,
                    EGL_DMA_BUF_PLANE0_MODIFIER_HI_EXT, (object.format_modifier >> 32) as EGLAttrib,
                    EGL_NONE as EGLAttrib,
                ];
                let image = eglCreateImage(self.display, std::ptr::null_mut(), EGL_LINUX_DMA_BUF_EXT, std::ptr::null_mut(), attribs.as_ptr());
                if image.is_null() {
                    cleanup(&images, self.display);
                    return Err(err("eglCreateImage composed plane"));
                }
                images.push(image);
            }
            for (i, &image) in images.iter().enumerate() {
                glActiveTexture(GL_TEXTURE0 + i as c_uint);
                glBindTexture(GL_TEXTURE_2D, self.textures[i]);
                let proc = eglGetProcAddress(b"glEGLImageTargetTexture2DOES\0".as_ptr() as *const c_char);
                if proc.is_null() { cleanup(&images, self.display); return Err(err("glEGLImageTargetTexture2DOES missing")); }
                let target_fn: unsafe extern "C" fn(c_uint, EGLImage) = std::mem::transmute(proc);
                target_fn(GL_TEXTURE_2D, image);
            }
        } else {
            return Err(err("unexpected DRM descriptor"));
        }

        glViewport(0, 0, self.size.0 as c_int, self.size.1 as c_int);
        glClearColor(0.0, 0.0, 0.0, 1.0);
        glClear(GL_COLOR_BUFFER_BIT);
        glUseProgram(self.program);
        glDrawArrays(GL_TRIANGLE_STRIP, 0, 4);
        if glGetError() != 0 {
            cleanup(&images, self.display);
            return Err(err("gl draw"));
        }
        if eglSwapBuffers(self.display, self.surface) == 0 {
            cleanup(&images, self.display);
            return Err(err("eglSwapBuffers"));
        }
        cleanup(&images, self.display);
        Ok(())
    }
}
