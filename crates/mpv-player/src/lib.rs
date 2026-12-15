//! A libmpv OpenGL underlay. No native child window is created.
//!
//! * Place the x64 `libmpv-2.dll` and `cacert.pem` (for HTTPS) beside the
//!   executable. Debug builds also look in the workspace's `third_party/mpv`.
//! * Use a transparent Slint Window with the winit/FemtoVG OpenGL backend.
//!   In its rendering notifier, create a [Player] at RenderingSetup with
//!   NativeOpenGL's loader, [render](Player::render) to FBO 0 at BeforeRendering
//!   using the physical window size, and drop it at RenderingTeardown.
//!   All three operations need the **same current GL context**. Player is
//!   intentionally neither Send nor Sync.
//! * [Set a redraw callback](Player::set_redraw_callback) to schedule a Slint
//!   redraw via a weak window handle. Drain [Player::try_recv] on each redraw.
//! * [Load](Player::load), [stop](Player::stop), [pause](Player::set_pause),
//!   [volume](Player::set_volume) and [mute](Player::set_mute) queue commands
//!   in order on one worker. Their results cover validation and submission.
//!   Playback failures arrive as [Event::Error]. See `examples/underlay.rs`.

mod client;
mod gl_state;
mod offscreen;
mod ffi;
pub use ffi::set_library_path;
pub use offscreen::Fit;

use anyhow::{ensure, Context, Result};
use client::{Client, Command};
use ffi::Param;
use std::cell::RefCell;
use std::ffi::{c_char, c_void, CStr, CString};
use std::ptr;
use std::sync::{mpsc, Arc};
use std::thread::{self, JoinHandle};

/// Notifications in playback order, including initial buffering.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    PlaybackStarted,
    Buffering(bool),
    VideoSize {
        width: u32,
        height: u32,
    },
    EndOfFile,
    /// Explicit stop or replacement by another stream.
    Stopped,
    /// The stream failed (or could not be loaded at all).
    Error(String),
    /// A setting or command was refused; playback itself is unaffected, so
    /// this is no reason to reconnect.
    Warning(String),
}

/// A decoded video frame, tightly packed RGBA.
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Grabs frames from any thread (mpv's client API is thread-safe).
#[derive(Clone)]
pub struct Snapshotter(Arc<Client>);

impl Snapshotter {
    /// The current video frame at its native size, without subtitles/OSD.
    pub fn grab(&self) -> Result<Frame> {
        let c = &self.0;
        let mut args = [c"screenshot-raw".as_ptr().cast_mut(), c"video".as_ptr().cast_mut(), c"rgba".as_ptr().cast_mut()]
            .map(|s| ffi::Node { u: ffi::NodeValue { string: s }, format: ffi::FORMAT_STRING });
        let mut list = ffi::NodeList { num: args.len() as i32, values: args.as_mut_ptr(), keys: ptr::null_mut() };
        let mut input = ffi::Node { u: ffi::NodeValue { list: &mut list }, format: ffi::FORMAT_NODE_ARRAY };
        let mut out = ffi::Node { u: ffi::NodeValue { int64: 0 }, format: 0 };
        c.api.check(unsafe { (c.api.mpv_command_node)(c.handle, &mut input, &mut out) })
            .context("截图失败（可能还没有画面）")?;
        // SAFETY: on success mpv filled `out`; it is freed below on every path.
        let result = unsafe { read_frame(&out) };
        unsafe { (c.api.mpv_free_node_contents)(&mut out) };
        result
    }
}

unsafe fn read_frame(node: &ffi::Node) -> Result<Frame> {
    anyhow::ensure!(node.format == ffi::FORMAT_NODE_MAP, "截图返回格式异常");
    let list = unsafe { &*node.u.list };
    let (mut w, mut h, mut stride) = (0i64, 0i64, 0i64);
    let mut data: &[u8] = &[];
    for i in 0..list.num.max(0) as usize {
        let key = unsafe { CStr::from_ptr(*list.keys.add(i)) }.to_bytes();
        let v = unsafe { &*list.values.add(i) };
        match key {
            b"w" => w = unsafe { v.u.int64 },
            b"h" => h = unsafe { v.u.int64 },
            b"stride" => stride = unsafe { v.u.int64 },
            b"data" if v.format == ffi::FORMAT_BYTE_ARRAY => {
                let ba = unsafe { &*v.u.ba };
                data = unsafe { std::slice::from_raw_parts(ba.data.cast::<u8>(), ba.size) };
            }
            _ => {}
        }
    }
    anyhow::ensure!(w > 0 && h > 0 && stride >= w * 4, "截图尺寸异常");
    let (w, h, stride) = (w as usize, h as usize, stride as usize);
    anyhow::ensure!(data.len() >= stride * (h - 1) + w * 4, "截图数据不完整");
    let mut rgba = Vec::with_capacity(w * h * 4);
    for row in 0..h {
        rgba.extend_from_slice(&data[row * stride..row * stride + w * 4]);
    }
    // Video has no transparency; mpv may leave the padding byte at 0.
    for px in rgba.chunks_exact_mut(4) {
        px[3] = 255;
    }
    Ok(Frame { width: w as u32, height: h as u32, rgba })
}

/// Owns one mpv instance and its thread-bound OpenGL render context.
pub struct Player {
    client: Arc<Client>,
    gl: RefCell<gl_state::GlState>,
    offscreen: RefCell<offscreen::Offscreen>,
    /// Size of the frame now in the offscreen buffer (0 until one is drawn).
    drawn: std::cell::Cell<(i32, i32)>,
    /// Paused: the last frame is shown from the copy, not drawn again. With
    /// Android's hardware decoder the frame is handed back once paused, and
    /// drawing it again gives black.
    paused: std::cell::Cell<bool>,
    fit: std::cell::Cell<Fit>,
    /// Null while detached from any GL context (see detach_gl).
    render_ctx: std::cell::Cell<*mut ffi::RenderContext>,
    commands: mpsc::Sender<Command>,
    events: mpsc::Receiver<(u64, Event)>,
    worker: Option<JoinHandle<()>>,
}

unsafe extern "C" fn resolve_gl<F: Fn(&CStr) -> *const c_void>(
    ctx: *mut c_void,
    name: *const c_char,
) -> *mut c_void {
    // The loader is borrowed for the synchronous context creation only.
    let loader = unsafe { &*ctx.cast::<F>() };
    let name = unsafe { CStr::from_ptr(name) };
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| loader(name)))
        .unwrap_or(ptr::null())
        .cast_mut()
}

fn create_render_context<F: Fn(&CStr) -> *const c_void>(client: &Arc<Client>, get_proc_address: &F) -> Result<*mut ffi::RenderContext> {
    let api = &client.api;
    let init = ffi::GlInit {
        get_proc_address: resolve_gl::<F>,
        ctx: ptr::from_ref(get_proc_address).cast_mut().cast(),
    };
    let mut params = [
        Param::new(ffi::API_TYPE, c"opengl".as_ptr()),
        Param::new(ffi::GL_INIT, &init),
        Param::END,
    ];
    let mut ctx = ptr::null_mut();
    api.check(unsafe { (api.mpv_render_context_create)(&mut ctx, client.handle, params.as_mut_ptr()) })
        .context("Creating mpv OpenGL renderer")?;
    unsafe {
        (api.mpv_render_context_set_update_callback)(ctx, Some(redraw), Arc::as_ptr(client).cast_mut().cast());
    }
    Ok(ctx)
}

unsafe extern "C" fn redraw(ctx: *mut c_void) {
    // The Arc allocation stays alive until the callback is disconnected and
    // the renderer freed in Player::drop.
    unsafe { &*ctx.cast::<Client>() }.notify();
}

impl Player {
    /// Create the renderer with the current context's GL symbol resolver.
    /// It must return valid GL entry points or null for missing functions.
    pub fn new<F: Fn(&CStr) -> *const c_void>(get_proc_address: F) -> Result<Self> {
        let client = Arc::new(Client::new()?);
        let render_ctx = create_render_context(&client, &get_proc_address)?;
        let (commands, rx) = mpsc::channel();
        let (tx, events) = mpsc::channel();
        let gl = gl_state::GlState::load(&get_proc_address);
        let offscreen = RefCell::new(offscreen::Offscreen::load(&get_proc_address));
        let mut player = Self {
            client,
            gl: RefCell::new(gl),
            offscreen,
            drawn: std::cell::Cell::new((0, 0)),
            paused: std::cell::Cell::new(false),
            fit: std::cell::Cell::new(Fit::Fit),
            render_ctx: std::cell::Cell::new(render_ctx),
            commands,
            events,
            worker: None,
        };
        let client = player.client.clone();
        player.worker = Some(
            thread::Builder::new()
                .name("mpv-events".into())
                .spawn(move || client.run(rx, tx))?,
        );
        Ok(player)
    }

    /// Let go of the current GL context, which is about to be destroyed
    /// (an Android app leaving the screen). mpv keeps running: audio goes
    /// on and video is switched off until attach_gl.
    pub fn detach_gl(&self) {
        let ctx = self.render_ctx.replace(ptr::null_mut());
        if ctx.is_null() {
            return;
        }
        self.offscreen.borrow_mut().free();
        self.drawn.set((0, 0));
        unsafe {
            (self.client.api.mpv_render_context_set_update_callback)(ctx, None, ptr::null_mut());
            (self.client.api.mpv_render_context_free)(ctx);
        }
    }

    /// Draw with a new GL context (current on this thread) after detach_gl.
    /// mpv switched video off when it lost the old one: set `vid` back or
    /// load the stream again to see it.
    pub fn attach_gl<F: Fn(&CStr) -> *const c_void>(&self, get_proc_address: F) -> Result<()> {
        if !self.render_ctx.get().is_null() {
            return Ok(());
        }
        let ctx = create_render_context(&self.client, &get_proc_address)?;
        *self.gl.borrow_mut() = gl_state::GlState::load(&get_proc_address);
        *self.offscreen.borrow_mut() = offscreen::Offscreen::load(&get_proc_address);
        self.render_ctx.set(ctx);
        Ok(())
    }

    pub fn attached(&self) -> bool {
        !self.render_ctx.get().is_null()
    }

    /// Invoked from arbitrary threads for frames and events. Only schedule work
    /// here. Never call mpv, render, or wait for the UI inside this callback.
    pub fn set_redraw_callback(&self, f: impl Fn() + Send + Sync + 'static) {
        *self.client.redraw.lock().unwrap() = Some(Arc::new(f));
        self.client.notify();
    }

    /// Nonblocking. Drain until `None` to handle coalesced redraws. Each
    /// event comes with the tag of the [load](Player::load) it belongs to,
    /// so a caller can ignore late events from a stream it has replaced.
    pub fn try_recv(&self) -> Option<(u64, Event)> {
        self.events.try_recv().ok()
    }

    /// Draw even when paused or when only the Slint overlay has changed.
    /// FBO 0 is flipped vertically. A nonzero FBO uses texture orientation.
    pub fn render(&self, fbo: i32, width: i32, height: i32) -> Result<()> {
        if width <= 0 || height <= 0 || !self.attached() {
            return Ok(());
        }
        let gl = self.gl.borrow();
        let saved = gl.save();
        gl.reset();
        unsafe { (self.client.api.mpv_render_context_update)(self.render_ctx.get()) };
        let result = self.render_raw(fbo, width, height, fbo == 0);
        gl.restore(&saved);
        result
    }

    /// Draw a `width`×`height` frame into that rectangle of the window's
    /// framebuffer, `x`/`y` measured from the top-left of a window
    /// `window_height` pixels tall. Lets several players share one window;
    /// nothing outside the rectangle is touched.
    pub fn render_into(&self, x: i32, y: i32, width: i32, height: i32, window_height: i32) -> Result<()> {
        self.render_scaled(x, y, width, height, (width, height), window_height)
    }

    /// Like `render_into`, but draw the frame at `render` size and stretch
    /// it onto the rectangle. While a window is resizing, keeping one render
    /// size spares mpv rebuilding its scalers for every new size, which is
    /// most of a frame's time.
    pub fn render_scaled(&self, x: i32, y: i32, width: i32, height: i32, render: (i32, i32), window_height: i32) -> Result<()> {
        let (mut rw, mut rh) = render;
        if self.paused.get() && self.drawn.get() != (0, 0) {
            // Stretch the frame drawn before the pause onto the new size.
            (rw, rh) = self.drawn.get();
        }
        if width <= 0 || height <= 0 || rw <= 0 || rh <= 0 || !self.attached() {
            return Ok(());
        }
        let gl = self.gl.borrow();
        let saved = gl.save();
        gl.reset();
        let mut off = self.offscreen.borrow_mut();
        // The window may redraw far more often than the video changes (a
        // 240 Hz screen with scrolling danmaku over 30 fps video): unless mpv
        // has a new frame, or the size changed, copy the last one again.
        let fresh = unsafe { (self.client.api.mpv_render_context_update)(self.render_ctx.get()) } & ffi::UPDATE_FRAME != 0;
        let redraw = (fresh && !self.paused.get()) || self.drawn.get() != (rw, rh);
        let result = match off.prepare(rw, rh) {
            // Rendered upright, as for the window, so the copy needs no flip.
            Some(fbo) => (if redraw { self.render_raw(fbo as i32, rw, rh, true) } else { Ok(()) }).map(|()| {
                self.drawn.set((rw, rh));
                let v = self.client.video.load(std::sync::atomic::Ordering::Relaxed);
                off.blit_fit(0, x, window_height - y - height, width, height, ((v >> 32) as i32, v as u32 as i32), self.fit.get());
            }),
            None => Err(anyhow::anyhow!("OpenGL framebuffer objects unavailable")),
        };
        gl.restore(&saved);
        result
    }

    fn render_raw(&self, fbo: i32, width: i32, height: i32, flip: bool) -> Result<()> {
        let target = ffi::Fbo {
            fbo,
            width,
            height,
            internal_format: 0,
        };
        let flip = i32::from(flip);
        let mut params = [
            Param::new(ffi::GL_FBO, &target),
            Param::new(ffi::FLIP_Y, &flip),
            Param::new(ffi::BLOCK_FOR_TARGET_TIME, &0i32),
            Param::END,
        ];
        let api = &self.client.api;
        unsafe {
            api.check((api.mpv_render_context_render)(
                self.render_ctx.get(),
                params.as_mut_ptr(),
            ))
        }
    }

    /// How the video fills the rectangle `render_into` draws it in.
    pub fn set_fit(&self, fit: Fit) {
        self.fit.set(fit);
    }

    /// The frame on screen, as drawn (window resolution). Call with the GL
    /// context current, after `render_into`.
    pub fn capture(&self) -> Result<Frame> {
        let gl = self.gl.borrow();
        let saved = gl.save();
        let v = self.client.video.load(std::sync::atomic::Ordering::Relaxed);
        let r = self.offscreen.borrow().read(((v >> 32) as i32, v as u32 as i32));
        gl.restore(&saved);
        let (w, h, rgba) = r.context("还没有画面")?;
        Ok(Frame { width: w as u32, height: h as u32, rgba })
    }

    /// Optional timing feedback for hosts that can signal every buffer swap.
    /// Call with the same GL context current.
    pub fn report_swap(&self) {
        if self.attached() {
            unsafe { (self.client.api.mpv_render_context_report_swap)(self.render_ctx.get()) }
        }
    }

    /// Replace the current stream. Headers apply only to this load. Its
    /// events are tagged with `tag`.
    /// A new stream starts playing, even after a pause.
    pub fn load(&self, url: &str, headers: &[(String, String)], tag: u64) -> Result<()> {
        if self.paused.get() {
            self.set_pause(false)?;
        }
        ensure!(!url.trim().is_empty(), "Empty stream URL");
        self.send(Command::Load(
            CString::new(url)?,
            client::header_options(headers)?,
            tag,
        ))
    }

    /// Stop playback while keeping the renderer available.
    pub fn stop(&self) -> Result<()> {
        self.send(Command::Stop)
    }

    /// Pause or resume playback.
    pub fn set_pause(&self, paused: bool) -> Result<()> {
        self.paused.set(paused);
        self.set_flag(c"pause", paused)
    }

    /// Set volume in mpv percent (100 is unity gain).
    pub fn set_volume(&self, volume: f64) -> Result<()> {
        ensure!(volume.is_finite() && volume >= 0., "Invalid volume");
        self.send(Command::Set(c"volume", CString::new(volume.to_string())?))
    }

    /// Mute or restore audio without changing the volume level.
    pub fn set_mute(&self, muted: bool) -> Result<()> {
        self.set_flag(c"mute", muted)
    }

    /// Set any runtime mpv property from its string form, e.g.
    /// `video-margin-ratio-left` = `0.25`.
    pub fn set_property(&self, name: &'static CStr, value: &str) -> Result<()> {
        self.send(Command::Set(name, CString::new(value)?))
    }

    /// A property's current value as text, such as `hwdec-current`.
    pub fn get_string(&self, name: &CStr) -> Option<String> {
        let api = &self.client.api;
        let mut value: *mut c_char = ptr::null_mut();
        let code = unsafe {
            (api.mpv_get_property)(self.client.handle, name.as_ptr(), ffi::FORMAT_STRING, ptr::from_mut(&mut value).cast())
        };
        if code < 0 || value.is_null() {
            return None;
        }
        // SAFETY: on success mpv returned a NUL-terminated string we must free.
        let text = unsafe { CStr::from_ptr(value) }.to_string_lossy().into_owned();
        unsafe { (api.mpv_free)(value.cast()) };
        Some(text)
    }

    pub fn snapshotter(&self) -> Snapshotter {
        Snapshotter(self.client.clone())
    }

    fn set_flag(&self, name: &'static CStr, value: bool) -> Result<()> {
        self.send(Command::Set(
            name,
            if value { c"yes" } else { c"no" }.into(),
        ))
    }

    fn send(&self, command: Command) -> Result<()> {
        self.commands.send(command).context("mpv worker stopped")?;
        unsafe { (self.client.api.mpv_wakeup)(self.client.handle) };
        Ok(())
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        let _ = self.send(Command::Shutdown);
        // Free GL before waiting on a worker that might be inside mpv_command.
        self.detach_gl();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        // Client::drop now terminates mpv before its DLL is unloaded.
    }
}
