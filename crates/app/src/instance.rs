//! One NeatLive per data folder. Two copies would each hold their own copy of
//! data.json, and whichever quit last would overwrite what the other saved.
//! Starting it again brings the running window forward instead.
//!
//! The running copy answers that request from its UI thread. If no answer
//! comes, it is not really running any more (a process stuck while exiting
//! can keep the lock): this copy then starts normally rather than leaving the
//! user with nothing on screen.

#[link(name = "kernel32")]
extern "system" {
    fn CreateMutexW(attrs: *const core::ffi::c_void, owner: i32, name: *const u16) -> isize;
    fn CreateEventW(attrs: *const core::ffi::c_void, manual: i32, initial: i32, name: *const u16) -> isize;
    fn OpenEventW(access: u32, inherit: i32, name: *const u16) -> isize;
    fn SetEvent(h: isize) -> i32;
    fn WaitForSingleObject(h: isize, ms: u32) -> u32;
    fn CloseHandle(h: isize) -> i32;
    fn GetLastError() -> u32;
}

const ERROR_ALREADY_EXISTS: u32 = 183;
const EVENT_MODIFY_STATE: u32 = 0x0002;
const INFINITE: u32 = 0xFFFF_FFFF;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// Named per data folder (%APPDATA%), so a copy run with another APPDATA is
/// its own instance.
fn base_name() -> String {
    let dir = std::env::var("APPDATA").unwrap_or_default().to_lowercase();
    // FNV-1a: object names can't hold backslashes.
    let hash = dir.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3));
    format!("Local\\NeatLive-{hash:016x}")
}

/// True when this is the only copy; `show` runs (on the UI thread) each time
/// another copy is started. False when one is already running: it has been
/// asked to come forward, and this copy should exit.
pub fn claim(show: impl Fn() + Send + Sync + 'static) -> bool {
    let base = base_name();
    let event_name = wide(&format!("{base}-show"));
    unsafe {
        // Auto-reset; set by the running copy once its window came forward.
        let ack = CreateEventW(std::ptr::null(), 0, 0, wide(&format!("{base}-ack")).as_ptr());
        // Held (never closed) for the life of the process.
        let mutex = CreateMutexW(std::ptr::null(), 0, wide(&base).as_ptr());
        if mutex != 0 && GetLastError() == ERROR_ALREADY_EXISTS {
            let ev = OpenEventW(EVENT_MODIFY_STATE, 0, event_name.as_ptr());
            if ev != 0 {
                SetEvent(ev);
                CloseHandle(ev);
                if ack != 0 && WaitForSingleObject(ack, 5000) == 0 {
                    return false;
                }
            }
            eprintln!("[instance] the running copy did not answer; starting anyway");
        }
        // Auto-reset: one wake per start.
        let ev = CreateEventW(std::ptr::null(), 0, 0, event_name.as_ptr());
        if ev != 0 {
            let show = std::sync::Arc::new(show);
            std::thread::spawn(move || loop {
                if WaitForSingleObject(ev, INFINITE) != 0 {
                    break;
                }
                let show = show.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    show();
                    if ack != 0 {
                        SetEvent(ack);
                    }
                });
            });
        }
    }
    true
}
