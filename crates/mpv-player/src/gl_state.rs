//! Keep mpv and the host renderer out of each other's OpenGL state.
//!
//! Renderers such as Skia cache GL state (bound framebuffer, program,
//! textures, blend/stencil/scissor settings, ...) between draws. mpv changes
//! that state while rendering, so after mpv's frame the host's cache would be
//! wrong and its own drawing breaks. Hosts like femtovg instead leave state
//! behind (a stencil test, UNPACK_ROW_LENGTH) that masks or skews mpv's frame.
//!
//! [GlState::save] snapshots what either side may depend on, [GlState::reset]
//! hands mpv clean defaults, and [GlState::restore] puts everything back so
//! the host sees exactly the state it left.

use std::ffi::{c_void, CStr};

type GetIntegerv = unsafe extern "system" fn(u32, *mut i32);
type GetFloatv = unsafe extern "system" fn(u32, *mut f32);
type GetBooleanv = unsafe extern "system" fn(u32, *mut u8);
type IsEnabled = unsafe extern "system" fn(u32) -> u8;
type Cap = unsafe extern "system" fn(u32);
type U = unsafe extern "system" fn(u32);
type UU = unsafe extern "system" fn(u32, u32);
type UI = unsafe extern "system" fn(u32, i32);
type UUUU = unsafe extern "system" fn(u32, u32, u32, u32);
type UUIU = unsafe extern "system" fn(u32, u32, i32, u32);
type IIII = unsafe extern "system" fn(i32, i32, i32, i32);
type FFFF = unsafe extern "system" fn(f32, f32, f32, f32);
type BBBB = unsafe extern "system" fn(u8, u8, u8, u8);
type B = unsafe extern "system" fn(u8);

const TEXTURE_UNITS: u32 = 16;

const CAPS: [u32; 10] = [
    0x0BE2, // BLEND
    0x0B44, // CULL_FACE
    0x0B71, // DEPTH_TEST
    0x0C11, // SCISSOR_TEST
    0x0B90, // STENCIL_TEST
    0x0BD0, // DITHER
    0x8DB9, // FRAMEBUFFER_SRGB
    0x809D, // MULTISAMPLE
    0x8037, // POLYGON_OFFSET_FILL
    0x8D69, // PRIMITIVE_RESTART_FIXED_INDEX
];

const PIXEL_STORE: [(u32, i32); 8] = [
    (0x0CF2, 0), // UNPACK_ROW_LENGTH
    (0x0CF3, 0), // UNPACK_SKIP_ROWS
    (0x0CF4, 0), // UNPACK_SKIP_PIXELS
    (0x0CF5, 4), // UNPACK_ALIGNMENT
    (0x0D02, 0), // PACK_ROW_LENGTH
    (0x0D03, 0), // PACK_SKIP_ROWS
    (0x0D04, 0), // PACK_SKIP_PIXELS
    (0x0D05, 4), // PACK_ALIGNMENT
];

const DRAW_FRAMEBUFFER: u32 = 0x8CA9;
const READ_FRAMEBUFFER: u32 = 0x8CA8;
const ARRAY_BUFFER: u32 = 0x8892;
const PIXEL_PACK_BUFFER: u32 = 0x88EB;
const PIXEL_UNPACK_BUFFER: u32 = 0x88EC;
const TEXTURE0: u32 = 0x84C0;
const TEXTURE_2D: u32 = 0x0DE1;
const TEXTURE_RECTANGLE: u32 = 0x84F5;
const FRONT: u32 = 0x0404;
const BACK: u32 = 0x0405;

#[derive(Default)]
pub(crate) struct Saved {
    caps: [bool; CAPS.len()],
    draw_fb: i32,
    read_fb: i32,
    program: i32,
    vao: i32,
    array_buffer: i32,
    pack_buffer: i32,
    unpack_buffer: i32,
    active_texture: i32,
    textures: [(i32, i32, i32); TEXTURE_UNITS as usize],
    viewport: [i32; 4],
    scissor: [i32; 4],
    blend_func: [i32; 4],
    blend_eq: [i32; 2],
    blend_color: [f32; 4],
    color_mask: [u8; 4],
    clear_color: [f32; 4],
    depth_mask: u8,
    stencil: [[i32; 7]; 2],
    front_face: i32,
    cull_face: i32,
    pixel_store: [i32; PIXEL_STORE.len()],
}

pub(crate) struct GlState {
    get_i: Option<GetIntegerv>,
    get_f: Option<GetFloatv>,
    get_b: Option<GetBooleanv>,
    is_enabled: Option<IsEnabled>,
    enable: Option<Cap>,
    disable: Option<Cap>,
    bind_framebuffer: Option<UU>,
    use_program: Option<U>,
    bind_vertex_array: Option<U>,
    bind_buffer: Option<UU>,
    active_texture: Option<U>,
    bind_texture: Option<UU>,
    bind_sampler: Option<UU>,
    viewport: Option<IIII>,
    scissor: Option<IIII>,
    blend_func: Option<UUUU>,
    blend_eq: Option<UU>,
    blend_color: Option<FFFF>,
    color_mask: Option<BBBB>,
    clear_color: Option<FFFF>,
    depth_mask: Option<B>,
    stencil_func: Option<UUIU>,
    stencil_op: Option<UUUU>,
    stencil_mask: Option<UU>,
    front_face: Option<U>,
    cull_face: Option<U>,
    pixel_store: Option<UI>,
}

impl GlState {
    pub(crate) fn load(get: &dyn Fn(&CStr) -> *const c_void) -> Self {
        macro_rules! f {
            ($name:literal) => {{
                let p = get($name);
                // SAFETY: the pointer comes from the context's own loader for
                // this exact entry point, so it has the declared signature.
                (!p.is_null()).then(|| unsafe { std::mem::transmute_copy(&p) })
            }};
        }
        Self {
            get_i: f!(c"glGetIntegerv"),
            get_f: f!(c"glGetFloatv"),
            get_b: f!(c"glGetBooleanv"),
            is_enabled: f!(c"glIsEnabled"),
            enable: f!(c"glEnable"),
            disable: f!(c"glDisable"),
            bind_framebuffer: f!(c"glBindFramebuffer"),
            use_program: f!(c"glUseProgram"),
            bind_vertex_array: f!(c"glBindVertexArray"),
            bind_buffer: f!(c"glBindBuffer"),
            active_texture: f!(c"glActiveTexture"),
            bind_texture: f!(c"glBindTexture"),
            bind_sampler: f!(c"glBindSampler"),
            viewport: f!(c"glViewport"),
            scissor: f!(c"glScissor"),
            blend_func: f!(c"glBlendFuncSeparate"),
            blend_eq: f!(c"glBlendEquationSeparate"),
            blend_color: f!(c"glBlendColor"),
            color_mask: f!(c"glColorMask"),
            clear_color: f!(c"glClearColor"),
            depth_mask: f!(c"glDepthMask"),
            stencil_func: f!(c"glStencilFuncSeparate"),
            stencil_op: f!(c"glStencilOpSeparate"),
            stencil_mask: f!(c"glStencilMaskSeparate"),
            front_face: f!(c"glFrontFace"),
            cull_face: f!(c"glCullFace"),
            pixel_store: f!(c"glPixelStorei"),
        }
    }

    fn int(&self, pname: u32) -> i32 {
        let mut v = 0;
        if let Some(get) = self.get_i {
            unsafe { get(pname, &mut v) };
        }
        v
    }

    fn ints<const N: usize>(&self, pname: u32) -> [i32; N] {
        let mut v = [0; N];
        if let Some(get) = self.get_i {
            unsafe { get(pname, v.as_mut_ptr()) };
        }
        v
    }

    fn floats(&self, pname: u32) -> [f32; 4] {
        let mut v = [0.0; 4];
        if let Some(get) = self.get_f {
            unsafe { get(pname, v.as_mut_ptr()) };
        }
        v
    }

    pub(crate) fn save(&self) -> Saved {
        let mut s = Saved::default();
        unsafe {
            if let Some(is) = self.is_enabled {
                for (i, cap) in CAPS.iter().enumerate() {
                    s.caps[i] = is(*cap) != 0;
                }
            }
            s.draw_fb = self.int(0x8CA6);
            s.read_fb = self.int(0x8CAA);
            s.program = self.int(0x8B8D);
            s.vao = self.int(0x85B5);
            s.array_buffer = self.int(0x8894);
            s.pack_buffer = self.int(0x88ED);
            s.unpack_buffer = self.int(0x88EF);
            s.active_texture = self.int(0x84E0);
            if let Some(active) = self.active_texture {
                for u in 0..TEXTURE_UNITS {
                    active(TEXTURE0 + u);
                    s.textures[u as usize] = (self.int(0x8069), self.int(0x84F6), self.int(0x8919));
                }
                active(s.active_texture as u32);
            }
            s.viewport = self.ints(0x0BA2);
            s.scissor = self.ints(0x0C10);
            s.blend_func = [self.int(0x80C9), self.int(0x80C8), self.int(0x80CB), self.int(0x80CA)];
            s.blend_eq = [self.int(0x8009), self.int(0x883D)];
            s.blend_color = self.floats(0x8005);
            if let Some(get) = self.get_b {
                get(0x0C23, s.color_mask.as_mut_ptr());
                get(0x0B72, &mut s.depth_mask);
            }
            s.clear_color = self.floats(0x0C22);
            s.stencil[0] = [0x0B92, 0x0B97, 0x0B93, 0x0B94, 0x0B95, 0x0B96, 0x0B98].map(|p| self.int(p));
            s.stencil[1] = [0x8800, 0x8CA3, 0x8CA4, 0x8801, 0x8802, 0x8803, 0x8CA5].map(|p| self.int(p));
            s.front_face = self.int(0x0B46);
            s.cull_face = self.int(0x0B45);
            for (i, (pname, _)) in PIXEL_STORE.iter().enumerate() {
                s.pixel_store[i] = self.int(*pname);
            }
        }
        s
    }

    /// Hand mpv a clean slate: no tests or blending, default unpacking.
    pub(crate) fn reset(&self) {
        unsafe {
            if let Some(disable) = self.disable {
                for cap in CAPS {
                    disable(cap);
                }
            }
            if let Some(f) = self.color_mask {
                f(1, 1, 1, 1);
            }
            if let Some(f) = self.use_program {
                f(0);
            }
            if let Some(f) = self.bind_vertex_array {
                f(0);
            }
            if let Some(bind) = self.bind_buffer {
                bind(PIXEL_UNPACK_BUFFER, 0);
                bind(PIXEL_PACK_BUFFER, 0);
            }
            if let Some(f) = self.active_texture {
                f(TEXTURE0);
            }
            if let Some(store) = self.pixel_store {
                for (pname, value) in PIXEL_STORE {
                    store(pname, value);
                }
            }
        }
    }

    pub(crate) fn restore(&self, s: &Saved) {
        unsafe {
            if let (Some(enable), Some(disable)) = (self.enable, self.disable) {
                for (i, cap) in CAPS.iter().enumerate() {
                    if s.caps[i] { enable(*cap) } else { disable(*cap) }
                }
            }
            if let Some(f) = self.bind_framebuffer {
                f(DRAW_FRAMEBUFFER, s.draw_fb as u32);
                f(READ_FRAMEBUFFER, s.read_fb as u32);
            }
            if let Some(f) = self.use_program {
                f(s.program as u32);
            }
            if let Some(f) = self.bind_vertex_array {
                f(s.vao as u32);
            }
            if let Some(bind) = self.bind_buffer {
                bind(ARRAY_BUFFER, s.array_buffer as u32);
                bind(PIXEL_PACK_BUFFER, s.pack_buffer as u32);
                bind(PIXEL_UNPACK_BUFFER, s.unpack_buffer as u32);
            }
            if let (Some(active), Some(bind)) = (self.active_texture, self.bind_texture) {
                for u in 0..TEXTURE_UNITS {
                    let (t2d, trect, sampler) = s.textures[u as usize];
                    active(TEXTURE0 + u);
                    bind(TEXTURE_2D, t2d as u32);
                    bind(TEXTURE_RECTANGLE, trect as u32);
                    if let Some(bs) = self.bind_sampler {
                        bs(u, sampler as u32);
                    }
                }
                active(s.active_texture as u32);
            }
            if let Some(f) = self.viewport {
                f(s.viewport[0], s.viewport[1], s.viewport[2], s.viewport[3]);
            }
            if let Some(f) = self.scissor {
                f(s.scissor[0], s.scissor[1], s.scissor[2], s.scissor[3]);
            }
            if let Some(f) = self.blend_func {
                let b = s.blend_func.map(|v| v as u32);
                f(b[0], b[1], b[2], b[3]);
            }
            if let Some(f) = self.blend_eq {
                f(s.blend_eq[0] as u32, s.blend_eq[1] as u32);
            }
            if let Some(f) = self.blend_color {
                let c = s.blend_color;
                f(c[0], c[1], c[2], c[3]);
            }
            if let Some(f) = self.color_mask {
                let m = s.color_mask;
                f(m[0], m[1], m[2], m[3]);
            }
            if let Some(f) = self.clear_color {
                let c = s.clear_color;
                f(c[0], c[1], c[2], c[3]);
            }
            if let Some(f) = self.depth_mask {
                f(s.depth_mask);
            }
            for (face, st) in [(FRONT, s.stencil[0]), (BACK, s.stencil[1])] {
                // [func, ref, value mask, fail, pass-depth-fail, pass-depth-pass, write mask]
                if let Some(f) = self.stencil_func {
                    f(face, st[0] as u32, st[1], st[2] as u32);
                }
                if let Some(f) = self.stencil_op {
                    f(face, st[3] as u32, st[4] as u32, st[5] as u32);
                }
                if let Some(f) = self.stencil_mask {
                    f(face, st[6] as u32);
                }
            }
            if let Some(f) = self.front_face {
                f(s.front_face as u32);
            }
            if let Some(f) = self.cull_face {
                f(s.cull_face as u32);
            }
            if let Some(store) = self.pixel_store {
                for (i, (pname, _)) in PIXEL_STORE.iter().enumerate() {
                    store(*pname, s.pixel_store[i]);
                }
            }
        }
    }
}
