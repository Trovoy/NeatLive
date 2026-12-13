//! An offscreen framebuffer so several players can share one window: each
//! renders its whole frame into its own texture, which is then copied into
//! its rectangle of the window's framebuffer.

use std::ffi::{c_void, CStr};

type Gen = unsafe extern "system" fn(i32, *mut u32);
type Del = unsafe extern "system" fn(i32, *const u32);
type UU = unsafe extern "system" fn(u32, u32);
type TexImage = unsafe extern "system" fn(u32, i32, i32, i32, i32, i32, u32, u32, *const c_void);
type TexParam = unsafe extern "system" fn(u32, u32, i32);
type FbTex = unsafe extern "system" fn(u32, u32, u32, u32, i32);
type Blit = unsafe extern "system" fn(i32, i32, i32, i32, i32, i32, i32, i32, u32, u32);
type U = unsafe extern "system" fn(u32);
type Rect4 = unsafe extern "system" fn(i32, i32, i32, i32);
type Color4 = unsafe extern "system" fn(f32, f32, f32, f32);
const SCISSOR_TEST: u32 = 0x0C11;

const FRAMEBUFFER: u32 = 0x8D40;
const READ_FRAMEBUFFER: u32 = 0x8CA8;
const DRAW_FRAMEBUFFER: u32 = 0x8CA9;
const COLOR_ATTACHMENT0: u32 = 0x8CE0;
const TEXTURE_2D: u32 = 0x0DE1;
const RGBA8: i32 = 0x8058;
const RGBA: u32 = 0x1908;
const UNSIGNED_BYTE: u32 = 0x1401;
const TEXTURE_MIN_FILTER: u32 = 0x2801;
const TEXTURE_MAG_FILTER: u32 = 0x2800;
const LINEAR: i32 = 0x2601;
const NEAREST: u32 = 0x2600;
const COLOR_BUFFER_BIT: u32 = 0x4000;

struct Fns {
    gen_fb: Gen,
    del_fb: Del,
    gen_tex: Gen,
    del_tex: Del,
    bind_fb: UU,
    bind_tex: UU,
    tex_image: TexImage,
    tex_param: TexParam,
    fb_tex: FbTex,
    blit: Blit,
    enable: U,
    disable: U,
    scissor: Rect4,
    clear_color: Color4,
    clear: U,
}

pub(crate) struct Offscreen {
    fns: Option<Fns>,
    fbo: u32,
    tex: u32,
    // Area of the texture the current frame uses.
    size: (i32, i32),
    // Allocated texture size; only grows, so a window being resized does
    // not reallocate it (and stall) on every frame.
    cap: (i32, i32),
}

impl Offscreen {
    pub(crate) fn load(get: &dyn Fn(&CStr) -> *const c_void) -> Self {
        fn f<T>(get: &dyn Fn(&CStr) -> *const c_void, name: &CStr) -> Option<T> {
            let p = get(name);
            // SAFETY: the pointer comes from the context's own loader for this
            // exact entry point, so it has the declared signature.
            (!p.is_null()).then(|| unsafe { std::mem::transmute_copy(&p) })
        }
        let fns = (|| {
            Some(Fns {
                gen_fb: f(get, c"glGenFramebuffers")?,
                del_fb: f(get, c"glDeleteFramebuffers")?,
                gen_tex: f(get, c"glGenTextures")?,
                del_tex: f(get, c"glDeleteTextures")?,
                bind_fb: f(get, c"glBindFramebuffer")?,
                bind_tex: f(get, c"glBindTexture")?,
                tex_image: f(get, c"glTexImage2D")?,
                tex_param: f(get, c"glTexParameteri")?,
                fb_tex: f(get, c"glFramebufferTexture2D")?,
                blit: f(get, c"glBlitFramebuffer")?,
                enable: f(get, c"glEnable")?,
                disable: f(get, c"glDisable")?,
                scissor: f(get, c"glScissor")?,
                clear_color: f(get, c"glClearColor")?,
                clear: f(get, c"glClear")?,
            })
        })();
        Self { fns, fbo: 0, tex: 0, size: (0, 0), cap: (0, 0) }
    }

    /// Bind (creating or resizing as needed) and return the framebuffer to
    /// render a `w`×`h` frame into, or `None` without the needed GL calls.
    pub(crate) fn prepare(&mut self, w: i32, h: i32) -> Option<u32> {
        let f = self.fns.as_ref()?;
        unsafe {
            if self.fbo == 0 {
                (f.gen_fb)(1, &mut self.fbo);
                (f.gen_tex)(1, &mut self.tex);
                self.cap = (0, 0);
            }
            if w > self.cap.0 || h > self.cap.1 {
                // A quarter to spare, so a growing window reallocates a few
                // times rather than every frame.
                let grow = |want: i32, have: i32| if want > have { want.max(have + have / 4) } else { have };
                let (cw, ch) = (grow(w, self.cap.0), grow(h, self.cap.1));
                (f.bind_tex)(TEXTURE_2D, self.tex);
                (f.tex_image)(TEXTURE_2D, 0, RGBA8, cw, ch, 0, RGBA, UNSIGNED_BYTE, std::ptr::null());
                (f.tex_param)(TEXTURE_2D, TEXTURE_MIN_FILTER, LINEAR);
                (f.tex_param)(TEXTURE_2D, TEXTURE_MAG_FILTER, LINEAR);
                (f.bind_fb)(FRAMEBUFFER, self.fbo);
                (f.fb_tex)(FRAMEBUFFER, COLOR_ATTACHMENT0, TEXTURE_2D, self.tex, 0);
                self.cap = (cw, ch);
            }
            self.size = (w, h);
        }
        Some(self.fbo)
    }

    /// Like `blit`, but keep the picture's shape: the video (`video` is its
    /// displayed size) inside the rendered frame goes to where it would sit
    /// in the `dw`×`dh` rectangle, the rest of which is cleared to black, as
    /// mpv's own letterboxing would. Stretching the whole frame instead
    /// pulled the picture out of shape while a window resized.
    pub(crate) fn blit_fit(&self, target: u32, x: i32, y: i32, dw: i32, dh: i32, video: (i32, i32)) {
        let (w, h) = self.size;
        let (vw, vh) = video;
        let Some(f) = self.fns.as_ref() else { return };
        if (w, h) == (dw, dh) || vw <= 0 || vh <= 0 {
            return self.blit(target, x, y, dw, dh);
        }
        // The video fitted, centred, in a box.
        let fit = |bw: i32, bh: i32| {
            let s = (bw as f32 / vw as f32).min(bh as f32 / vh as f32);
            let (fw, fh) = ((vw as f32 * s).round() as i32, (vh as f32 * s).round() as i32);
            ((bw - fw) / 2, (bh - fh) / 2, fw, fh)
        };
        let (sx, sy, sw, sh) = fit(w, h);
        let (tx, ty, tw, th) = fit(dw, dh);
        unsafe {
            (f.bind_fb)(READ_FRAMEBUFFER, self.fbo);
            (f.bind_fb)(DRAW_FRAMEBUFFER, target);
            (f.enable)(SCISSOR_TEST);
            (f.scissor)(x, y, dw, dh);
            (f.clear_color)(0.0, 0.0, 0.0, 1.0);
            (f.clear)(COLOR_BUFFER_BIT);
            (f.disable)(SCISSOR_TEST);
            (f.blit)(sx, sy, sx + sw, sy + sh, x + tx, y + ty, x + tx + tw, y + ty + th, COLOR_BUFFER_BIT, LINEAR as u32);
        }
    }

    /// Copy the rendered frame onto the `dw`×`dh` rectangle at `(x, y)` (from
    /// the bottom-left) of `target`, stretched smoothly if the sizes differ.
    pub(crate) fn blit(&self, target: u32, x: i32, y: i32, dw: i32, dh: i32) {
        let Some(f) = self.fns.as_ref() else { return };
        let (w, h) = self.size;
        let filter = if (w, h) == (dw, dh) { NEAREST } else { LINEAR as u32 };
        unsafe {
            (f.bind_fb)(READ_FRAMEBUFFER, self.fbo);
            (f.bind_fb)(DRAW_FRAMEBUFFER, target);
            (f.blit)(0, 0, w, h, x, y, x + dw, y + dh, COLOR_BUFFER_BIT, filter);
        }
    }

    /// Free the GL objects; the context that created them must be current.
    pub(crate) fn free(&mut self) {
        if let (Some(f), true) = (self.fns.as_ref(), self.fbo != 0) {
            unsafe {
                (f.del_fb)(1, &self.fbo);
                (f.del_tex)(1, &self.tex);
            }
        }
        self.fbo = 0;
        self.tex = 0;
    }
}
