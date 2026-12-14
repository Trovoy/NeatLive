//! ABI subset from third_party/mpv/include/mpv/{client,render,render_gl}.h.
use anyhow::{ensure, Context, Result};
use libloading::Library;
use std::ffi::{c_char, c_void, CStr};

pub enum Handle {}
pub enum RenderContext {}

/// mpv_render_context_update: a new frame is ready to draw.
pub const UPDATE_FRAME: u64 = 1;
pub const FLAG: i32 = 3;
pub const INT64: i32 = 4;
pub const START_FILE: i32 = 6;
pub const END_FILE: i32 = 7;
pub const VIDEO_RECONFIG: i32 = 17;
pub const PLAYBACK_RESTART: i32 = 21;
pub const PROPERTY_CHANGE: i32 = 22;
pub const REASON_EOF: i32 = 0;
pub const REASON_STOP: i32 = 2;
pub const REASON_ERROR: i32 = 4;

pub const FORMAT_STRING: i32 = 1;
pub const FORMAT_NODE_ARRAY: i32 = 7;
pub const FORMAT_NODE_MAP: i32 = 8;
pub const FORMAT_BYTE_ARRAY: i32 = 9;

#[repr(C)]
#[derive(Clone, Copy)]
pub union NodeValue {
    pub string: *mut c_char,
    pub flag: i32,
    pub int64: i64,
    pub double: f64,
    pub list: *mut NodeList,
    pub ba: *mut ByteArray,
}

#[repr(C)]
pub struct Node {
    pub u: NodeValue,
    pub format: i32,
}

#[repr(C)]
pub struct NodeList {
    pub num: i32,
    pub values: *mut Node,
    pub keys: *mut *mut c_char,
}

#[repr(C)]
pub struct ByteArray {
    pub data: *mut c_void,
    pub size: usize,
}

#[repr(C)]
pub struct RawEvent {
    pub id: i32,
    error: i32,
    userdata: u64,
    pub data: *mut c_void,
}

#[repr(C)]
pub struct Property {
    name: *const c_char,
    pub format: i32,
    pub data: *mut c_void,
}

// The leading fields of mpv_event_end_file.
#[repr(C)]
pub struct EndFile {
    pub reason: i32,
    pub error: i32,
    pub playlist_entry_id: i64,
}

// mpv_event_start_file.
#[repr(C)]
pub struct StartFile {
    pub playlist_entry_id: i64,
}

#[repr(C)]
pub struct GlInit {
    pub get_proc_address: unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_void,
    pub ctx: *mut c_void,
}

#[repr(C)]
pub struct Fbo {
    pub fbo: i32,
    pub width: i32,
    pub height: i32,
    pub internal_format: i32,
}

pub const API_TYPE: i32 = 1;
pub const GL_INIT: i32 = 2;
pub const GL_FBO: i32 = 3;
pub const FLIP_Y: i32 = 4;
pub const BLOCK_FOR_TARGET_TIME: i32 = 12;

#[repr(C)]
pub struct Param(i32, *mut c_void);

impl Param {
    pub const END: Self = Self(0, std::ptr::null_mut());
    pub fn new<T>(kind: i32, value: *const T) -> Self {
        Self(kind, value.cast_mut().cast())
    }
}

type Update = unsafe extern "C" fn(*mut c_void);

static LIBRARY: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();

/// Load libmpv from this file instead of looking beside the executable
/// (the app unpacks its bundled copy and points here). Call before the
/// first player is created.
pub fn set_library_path(path: std::path::PathBuf) {
    let _ = LIBRARY.set(path);
}

pub fn runtime_file(name: &str) -> Result<std::path::PathBuf> {
    let path = std::env::current_exe()?.with_file_name(name);
    if cfg!(debug_assertions) && !path.exists() {
        let bundled = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../third_party/mpv").join(name);
        if bundled.is_file() {
            return Ok(bundled);
        }
    }
    Ok(path)
}

// Resolve symbols once. Every function pointer lives alongside its owning DLL.
macro_rules! api {
    ($($name:ident($($arg:ty),*) $(-> $ret:ty)?;)+) => {
        pub struct Api {
            $(pub $name: unsafe extern "C" fn($($arg),*) $(-> $ret)?,)+
            _dll: Library,
        }

        impl Api {
            pub fn load() -> Result<Self> {
                // Android installs the app's native libraries where the
                // system loader finds them by name.
                #[cfg(target_os = "android")]
                let path = std::path::PathBuf::from("libmpv.so");
                #[cfg(not(target_os = "android"))]
                let path = match LIBRARY.get() {
                    Some(p) => p.clone(),
                    None => runtime_file("libmpv-2.dll")?,
                };
                // SAFETY: load only from these explicit locations, using the mpv 2 ABI.
                unsafe {
                    let dll = Library::new(&path).with_context(|| format!(
                        "Cannot load {}. Place the x64 libmpv-2.dll beside the executable.",
                        path.display()
                    ))?;
                    Ok(Self {
                        $($name: *dll.get(concat!(stringify!($name), "\0").as_bytes())
                            .context(concat!("Missing libmpv symbol ", stringify!($name)))?,)+
                        _dll: dll,
                    })
                }
            }
        }
    }
}

api! {
    mpv_create() -> *mut Handle;
    mpv_initialize(*mut Handle) -> i32;
    mpv_terminate_destroy(*mut Handle);
    mpv_error_string(i32) -> *const c_char;
    mpv_set_option_string(*mut Handle, *const c_char, *const c_char) -> i32;
    mpv_command(*mut Handle, *const *const c_char) -> i32;
    mpv_command_node(*mut Handle, *mut Node, *mut Node) -> i32;
    mpv_free_node_contents(*mut Node);
    mpv_free(*mut c_void);
    mpv_set_property_string(*mut Handle, *const c_char, *const c_char) -> i32;
    mpv_get_property(*mut Handle, *const c_char, i32, *mut c_void) -> i32;
    mpv_observe_property(*mut Handle, u64, *const c_char, i32) -> i32;
    mpv_wait_event(*mut Handle, f64) -> *const RawEvent;
    mpv_wakeup(*mut Handle);
    mpv_render_context_create(*mut *mut RenderContext, *mut Handle, *mut Param) -> i32;
    mpv_render_context_set_update_callback(*mut RenderContext, Option<Update>, *mut c_void);
    mpv_render_context_update(*mut RenderContext) -> u64;
    mpv_render_context_render(*mut RenderContext, *mut Param) -> i32;
    mpv_render_context_report_swap(*mut RenderContext);
    mpv_render_context_free(*mut RenderContext);
}

impl Api {
    pub fn error(&self, code: i32) -> String {
        // mpv_error_string returns a static, non-null C string.
        unsafe { CStr::from_ptr((self.mpv_error_string)(code)) }
            .to_string_lossy()
            .into_owned()
    }

    pub fn check(&self, code: i32) -> Result<()> {
        ensure!(code >= 0, "{}", self.error(code));
        Ok(())
    }
}
