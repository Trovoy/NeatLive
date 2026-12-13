//! Our own window frame on Windows: the native title bar is removed (the client
//! area is extended over it) while the resize frame, shadow, rounded corners and
//! Aero Snap stay. The app draws its own window buttons and drag space.

use crate::{AppWindow, Chrome};
use slint::ComponentHandle;

#[cfg(windows)]
pub(crate) mod win {
    use std::sync::atomic::{AtomicBool, Ordering};

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct Rect {
        pub left: i32,
        pub top: i32,
        pub right: i32,
        pub bottom: i32,
    }
    #[repr(C)]
    struct Point {
        x: i32,
        y: i32,
    }

    type Proc = unsafe extern "system" fn(isize, u32, usize, isize, usize, usize) -> isize;

    #[link(name = "comctl32")]
    extern "system" {
        fn SetWindowSubclass(hwnd: isize, proc_: Proc, id: usize, data: usize) -> i32;
        fn DefSubclassProc(hwnd: isize, msg: u32, w: usize, l: isize) -> isize;
    }
    #[link(name = "user32")]
    extern "system" {
        fn IsZoomed(hwnd: isize) -> i32;
        fn GetWindowRect(hwnd: isize, r: *mut Rect) -> i32;
        fn GetDpiForWindow(hwnd: isize) -> u32;
        fn GetSystemMetricsForDpi(index: i32, dpi: u32) -> i32;
        fn SetWindowPos(hwnd: isize, after: isize, x: i32, y: i32, cx: i32, cy: i32, flags: u32) -> i32;
        fn ReleaseCapture() -> i32;
        fn PostMessageW(hwnd: isize, msg: u32, w: usize, l: isize) -> i32;
        fn ShowWindow(hwnd: isize, cmd: i32) -> i32;
        fn GetCursorPos(p: *mut Point) -> i32;
        fn ScreenToClient(hwnd: isize, p: *mut Point) -> i32;
        fn GetAsyncKeyState(key: i32) -> i16;
        fn GetClientRect(hwnd: isize, r: *mut Rect) -> i32;
        fn ClientToScreen(hwnd: isize, p: *mut Point) -> i32;
        fn MonitorFromWindow(hwnd: isize, flags: u32) -> isize;
        fn GetMonitorInfoW(mon: isize, info: *mut MonitorInfo) -> i32;
        fn GetWindowPlacement(hwnd: isize, p: *mut Placement) -> i32;
        fn IsIconic(hwnd: isize) -> i32;
        fn SetForegroundWindow(hwnd: isize) -> i32;
        fn SetWindowPlacement(hwnd: isize, p: *const Placement) -> i32;
        fn RedrawWindow(hwnd: isize, rect: *const Rect, rgn: isize, flags: u32) -> i32;
        fn GetWindowLongPtrW(hwnd: isize, index: i32) -> isize;
        fn SetWindowLongPtrW(hwnd: isize, index: i32, value: isize) -> isize;
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct Placement {
        length: u32,
        flags: u32,
        show_cmd: u32,
        min_pos: Point,
        max_pos: Point,
        normal: Rect,
    }
    impl Clone for Point {
        fn clone(&self) -> Self {
            *self
        }
    }
    impl Copy for Point {}

    #[repr(C)]
    struct MonitorInfo {
        size: u32,
        monitor: Rect,
        work: Rect,
        flags: u32,
    }

    const WM_SIZE: u32 = 0x0005;
    /// Posted by toggle_max: maximize (w = 3) or restore (w = 1) from a plain
    /// message, so the resize below can draw the new frame on the spot (inside
    /// the app's own event handling the redraw would be queued instead).
    pub const WM_APP_PLACE: u32 = 0x8000 + 0x52; // tray::MSG is 0x51
    /// One glide step; posted again after each step until it lands.
    const WM_APP_STEP: u32 = 0x8000 + 0x53;
    const GLIDE_MS: f32 = 280.0;

    /// The window gliding between sizes. Each step is its own posted message,
    /// so the resize, and the redraw it does in WM_SIZE, run outside the
    /// app's event handling: every step is drawn at its own size.
    struct Glide {
        from: Rect,
        to: Rect,
        start: std::time::Instant,
        // Progress so far (0..1).
        t: f32,
        // Runs in the window procedure once it lands.
        done: Option<Box<dyn FnOnce(isize)>>,
    }
    thread_local! {
        static GLIDE: std::cell::RefCell<Option<Glide>> = const { std::cell::RefCell::new(None) };
    }

    pub fn gliding() -> bool {
        GLIDE.with(|g| g.borrow().is_some())
    }

    /// Glide the window's content from `from` to `to` (screen pixels), then
    /// run `done` (inside the window procedure: touch Slint through
    /// invoke_from_event_loop). Every window resize animation goes through
    /// here: maximize, restore, fullscreen and the vertical stretch.
    pub fn glide(hwnd: isize, from: Rect, to: Rect, done: impl FnOnce(isize) + 'static) {
        let to_w = to.right - to.left;
        GLIDE.with(|s| *s.borrow_mut() = Some(Glide { from, to, start: std::time::Instant::now(), t: 0.0, done: Some(Box::new(done)) }));
        super::set_gliding(true, to_w);
        unsafe { PostMessageW(hwnd, WM_APP_STEP, 0, 0) };
    }

    /// Stop a glide where it is, without its `done`.
    pub fn stop_glide() {
        if GLIDE.with(|g| g.borrow_mut().take()).is_some() {
            super::set_gliding(false, 0);
        }
    }

    fn glide_step(hwnd: isize) {
        let Some((from, to, t)) = GLIDE.with(|g| {
            g.borrow_mut().as_mut().map(|g| {
                // By the clock, but never more than one frame's worth per
                // step: after a stall (the video renderer's first resize is
                // slow) it carries on from where it was instead of jumping.
                let t = (g.start.elapsed().as_secs_f32() * 1000.0 / GLIDE_MS).min(g.t + 17.0 / GLIDE_MS).min(1.0);
                g.t = t;
                (g.from, g.to, t)
            })
        }) else {
            return;
        };
        // Steps run back to back, so the app's loop, which normally moves
        // its animations on, doesn't get a turn until the glide ends: the
        // header and chat sliding away would freeze and then jump. Move them
        // on here, before this step is drawn.
        slint::platform::update_timers_and_animations();
        // Ease out: moves as soon as you click, settles gently.
        let e = 1.0 - (1.0 - t) * (1.0 - t);
        let m = |a: i32, b: i32| a + ((b - a) as f32 * e).round() as i32;
        let drawn = FRAMES.load(Ordering::SeqCst);
        set_client_rect(hwnd, Rect { left: m(from.left, to.left), top: m(from.top, to.top), right: m(from.right, to.right), bottom: m(from.bottom, to.bottom) });
        if FRAMES.load(Ordering::SeqCst) == drawn {
            // Same size as the last step (short glides, or the end of one):
            // no WM_SIZE, so draw here, or the sliding header and chat
            // would stand still. RDW_INVALIDATE | RDW_UPDATENOW
            unsafe { RedrawWindow(hwnd, std::ptr::null(), 0, 0x1 | 0x100) };
        }
        if t >= 1.0 {
            let g = GLIDE.with(|g| g.borrow_mut().take());
            super::set_gliding(false, 0);
            if let Some(done) = g.and_then(|g| g.done) {
                done(hwnd);
            }
        }
    }

    /// Frames drawn so far (counted in the rendering notifier), for the
    /// SIMPLELIVE_DEBUG_SIZE log.
    pub static FRAMES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    const WM_NCCALCSIZE: u32 = 0x0083;
    const WM_NCHITTEST: u32 = 0x0084;
    const HTCLIENT: isize = 1;
    const HTTOP: isize = 12;
    const HTTOPLEFT: isize = 13;
    const HTTOPRIGHT: isize = 14;

    pub static MAXIMIZED: AtomicBool = AtomicBool::new(false);
    /// The window style from before fullscreen; 0 when not fullscreen.
    static FULL_STYLE: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);
    /// Set while the style changes on the way into fullscreen: Windows may
    /// size the client to the whole old window (frame included) for a moment,
    /// and drawing that would show the picture 16px too wide for a frame.
    static RESTYLING: AtomicBool = AtomicBool::new(false);

    /// Cover the monitor with no frame (the content already fills it after
    /// the glide, so nothing on screen moves). Our own fullscreen rather
    /// than winit's: that one resized the window four more times afterwards,
    /// undrawn, and flashed the frame when leaving.
    pub fn enter_full(hwnd: isize) {
        unsafe {
            let style = GetWindowLongPtrW(hwnd, -16);
            if FULL_STYLE.load(Ordering::SeqCst) == 0 {
                FULL_STYLE.store(style, Ordering::SeqCst);
            }
            // without WS_CAPTION | WS_THICKFRAME: no border, shadow or resize edges
            RESTYLING.store(true, Ordering::SeqCst);
            SetWindowLongPtrW(hwnd, -16, style & !(0x00C0_0000 | 0x0004_0000));
            RESTYLING.store(false, Ordering::SeqCst);
            let m = monitor_rect(hwnd);
            // SWP_FRAMECHANGED | SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER
            SetWindowPos(hwnd, 0, m.left, m.top, m.right - m.left, m.bottom - m.top, 0x20 | 0x4 | 0x10 | 0x200);
        }
    }

    /// Leave maximized without anything moving: the window becomes a normal
    /// one at the same place, so it can glide. Returns the placement to put
    /// back with `maximize_here`.
    pub fn unzoom_here(hwnd: isize) -> Placement {
        let p = placement(hwnd);
        let from = client_rect(hwnd);
        let mut here = p;
        here.normal = to_workspace(hwnd, outer_for(hwnd, from));
        set_placement(hwnd, here, 1);
        set_client_rect(hwnd, from);
        p
    }

    /// Maximize where the window already is (its content on the work area),
    /// then put the restore rect from `p` back. Setting the placement while
    /// still normal would first move it to the restore rect: a flash.
    pub fn maximize_here(hwnd: isize, p: Placement) {
        unsafe { ShowWindow(hwnd, 3) };
        set_placement(hwnd, p, 3);
    }

    /// Put the frame back, content still covering the monitor.
    pub fn leave_full(hwnd: isize) {
        let style = FULL_STYLE.swap(0, Ordering::SeqCst);
        if style == 0 {
            return;
        }
        unsafe {
            SetWindowLongPtrW(hwnd, -16, style);
            if std::env::var_os("SIMPLELIVE_DEBUG_SIZE").is_some() {
                eprintln!("leave_full style {:#x} zoomed {}", style, IsZoomed(hwnd));
            }
            let c = monitor_rect(hwnd);
            let f = frame(hwnd);
            let top = if IsZoomed(hwnd) != 0 { f } else { 0 };
            SetWindowPos(hwnd, 0, c.left - f, c.top - top, c.right - c.left + 2 * f, c.bottom - c.top + top + f, 0x20 | 0x4 | 0x10 | 0x200);
        }
    }

    fn frame(hwnd: isize) -> i32 {
        // SM_CYSIZEFRAME = 33, SM_CXPADDEDBORDER = 92
        unsafe {
            let dpi = GetDpiForWindow(hwnd).max(96);
            GetSystemMetricsForDpi(33, dpi) + GetSystemMetricsForDpi(92, dpi)
        }
    }

    unsafe extern "system" fn proc_(hwnd: isize, msg: u32, w: usize, l: isize, _id: usize, _data: usize) -> isize {
        if let Some(r) = crate::tray::handle(hwnd, msg, w, l) {
            return r;
        }
        match msg {
            // Fullscreen: no frame at all, the content is the whole window.
            WM_NCCALCSIZE if w != 0 && FULL_STYLE.load(Ordering::SeqCst) != 0 => 0,
            WM_NCHITTEST if FULL_STYLE.load(Ordering::SeqCst) != 0 => HTCLIENT,
            WM_NCCALCSIZE if w != 0 => {
                // Let Windows size the side and bottom frame, then take the
                // caption back so the client area reaches the top edge.
                let r = l as *mut Rect;
                let top = (*r).top;
                let res = DefSubclassProc(hwnd, msg, w, l);
                (*r).top = top;
                if IsZoomed(hwnd) != 0 {
                    // A maximized window hangs over the screen edge by its frame.
                    (*r).top += frame(hwnd);
                }
                res
            }
            WM_NCHITTEST => {
                let hit = DefSubclassProc(hwnd, msg, w, l);
                if hit != HTCLIENT || IsZoomed(hwnd) != 0 {
                    return hit;
                }
                // The top resize band is now inside the client area.
                let (x, y) = ((l & 0xFFFF) as i16 as i32, ((l >> 16) & 0xFFFF) as i16 as i32);
                let mut wr = Rect { left: 0, top: 0, right: 0, bottom: 0 };
                GetWindowRect(hwnd, &mut wr);
                let f = frame(hwnd);
                if y < wr.top + f {
                    if x < wr.left + 2 * f {
                        return HTTOPLEFT;
                    }
                    if x >= wr.right - 2 * f {
                        return HTTOPRIGHT;
                    }
                    return HTTOP;
                }
                hit
            }
            // Double-click on the top or bottom edge: stretch top to bottom,
            // animated (Windows does it instantly when its own animations are off).
            0x00A3 if w == HTTOP as usize || w == 15 => {
                let _ = slint::invoke_from_event_loop(move || super::stretch_vertical(hwnd));
                0
            }
            WM_SIZE => {
                let z = IsZoomed(hwnd) != 0;
                if MAXIMIZED.swap(z, Ordering::SeqCst) != z {
                    let _ = slint::invoke_from_event_loop(move || super::set_maximized(z));
                }
                let before = FRAMES.load(Ordering::SeqCst);
                let t0 = std::time::Instant::now();
                let res = DefSubclassProc(hwnd, msg, w, l);
                let t1 = t0.elapsed();
                // Draw at the new size now, before Windows composites the
                // window: otherwise it shows the old frame in a corner of the
                // new size (and what's behind the rest) for a frame or two.
                // RDW_INVALIDATE | RDW_UPDATENOW
                if !RESTYLING.load(Ordering::SeqCst) {
                    RedrawWindow(hwnd, std::ptr::null(), 0, 0x1 | 0x100);
                }
                if std::env::var_os("SIMPLELIVE_DEBUG_SIZE").is_some() {
                    eprintln!(
                        "WM_SIZE {}x{} frames drawn during it: {} (winit {:.1}ms, total {:.1}ms)",
                        l & 0xFFFF,
                        (l >> 16) & 0xFFFF,
                        FRAMES.load(Ordering::SeqCst) - before,
                        t1.as_secs_f32() * 1000.0,
                        t0.elapsed().as_secs_f32() * 1000.0
                    );
                }
                res
            }
            WM_APP_PLACE => {
                if std::env::var_os("SIMPLELIVE_DEBUG_SIZE").is_some() {
                    eprintln!("WM_APP_PLACE {w}");
                }
                if gliding() {
                    return 0;
                }
                let p = placement(hwnd);
                let from = client_rect(hwnd);
                if w == 3 {
                    // Grow to the work area, then maximize on the spot,
                    // keeping the original restore rect.
                    glide(hwnd, from, work_rect(hwnd), move |hwnd| maximize_here(hwnd, p));
                } else if w == 1 && IsZoomed(hwnd) != 0 {
                    // Leave maximized without moving (restore to where it is
                    // now), then shrink to the restore rect.
                    let target = normal_rect(hwnd, &p);
                    let mut here = p;
                    here.normal = to_workspace(hwnd, outer_for(hwnd, from));
                    set_placement(hwnd, here, 1);
                    set_client_rect(hwnd, from);
                    glide(hwnd, from, inner_for(hwnd, target), move |hwnd| set_window_rect(hwnd, target));
                } else if w == 100 && std::env::var_os("SIMPLELIVE_DEBUG_SIZE").is_some() {
                    // Test glide (not maximized): grow by 600 x 300.
                    let to = Rect { left: from.left, top: from.top, right: from.right + 600, bottom: from.bottom + 300 };
                    glide(hwnd, from, to, |_| {});
                }
                0
            }
            WM_APP_STEP => {
                glide_step(hwnd);
                if gliding() {
                    // Next step straight away: each step is drawn as it
                    // happens and the screen shows the latest one at its
                    // next refresh, so it runs at the screen's rate (or as
                    // fast as a frame draws). Waiting for the refresh
                    // between steps halved that.
                    PostMessageW(hwnd, WM_APP_STEP, 0, 0);
                }
                0
            }
            _ => DefSubclassProc(hwnd, msg, w, l),
        }
    }

    pub fn install(hwnd: isize) {
        unsafe {
            SetWindowSubclass(hwnd, proc_, 0x51AE, 0);
            // SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE
            SetWindowPos(hwnd, 0, 0, 0, 0, 0, 0x20 | 0x2 | 0x1 | 0x4 | 0x10);
            let z = IsZoomed(hwnd) != 0;
            MAXIMIZED.store(z, Ordering::SeqCst);
        }
    }

    /// Hand the window to Windows' move loop. Returns the cursor in client pixels
    /// when the loop was started, so the app can end its own press there; None
    /// when the button is no longer down (the loop would wait for a release that
    /// already happened and swallow the next clicks).
    pub fn drag(hwnd: isize) -> Option<(i32, i32)> {
        unsafe {
            if (GetAsyncKeyState(0x01) as u16) & 0x8000 == 0 {
                return None;
            }
            let mut p = Point { x: 0, y: 0 };
            GetCursorPos(&mut p);
            ReleaseCapture();
            // WM_NCLBUTTONDOWN on the caption starts the system move loop (with snapping).
            let lp = ((p.y as u16 as isize) << 16) | (p.x as u16 as isize);
            PostMessageW(hwnd, 0x00A1, 2, lp);
            ScreenToClient(hwnd, &mut p);
            Some((p.x, p.y))
        }
    }

    pub fn show(hwnd: isize, cmd: i32) {
        unsafe {
            ShowWindow(hwnd, cmd);
        }
    }

    /// The window's content (client area) in screen pixels.
    pub fn client_rect(hwnd: isize) -> Rect {
        unsafe {
            let mut r = Rect { left: 0, top: 0, right: 0, bottom: 0 };
            GetClientRect(hwnd, &mut r);
            let mut p = Point { x: 0, y: 0 };
            ClientToScreen(hwnd, &mut p);
            Rect { left: p.x, top: p.y, right: p.x + r.right, bottom: p.y + r.bottom }
        }
    }

    fn monitor_info(hwnd: isize) -> MonitorInfo {
        unsafe {
            let z = Rect { left: 0, top: 0, right: 0, bottom: 0 };
            let mut mi = MonitorInfo { size: std::mem::size_of::<MonitorInfo>() as u32, monitor: z, work: z, flags: 0 };
            // MONITOR_DEFAULTTONEAREST
            GetMonitorInfoW(MonitorFromWindow(hwnd, 2), &mut mi);
            mi
        }
    }

    pub fn monitor_rect(hwnd: isize) -> Rect {
        monitor_info(hwnd).monitor
    }

    /// The screen minus the taskbar: where a maximized window's content goes.
    pub fn work_rect(hwnd: isize) -> Rect {
        monitor_info(hwnd).work
    }

    pub fn placement(hwnd: isize) -> Placement {
        unsafe {
            let z = Rect { left: 0, top: 0, right: 0, bottom: 0 };
            let mut p = Placement { length: std::mem::size_of::<Placement>() as u32, flags: 0, show_cmd: 0, min_pos: Point { x: 0, y: 0 }, max_pos: Point { x: 0, y: 0 }, normal: z };
            GetWindowPlacement(hwnd, &mut p);
            p
        }
    }

    /// Put the window back with `p`'s restore rect, shown as `cmd`
    /// (1 normal, 3 maximized).
    pub fn set_placement(hwnd: isize, mut p: Placement, cmd: u32) {
        p.show_cmd = cmd;
        p.flags = 0;
        unsafe { SetWindowPlacement(hwnd, &p) };
    }

    /// The restore rect in screen pixels (placement uses workspace
    /// coordinates, which are offset by a taskbar on the left or top).
    pub fn normal_rect(hwnd: isize, p: &Placement) -> Rect {
        let mi = monitor_info(hwnd);
        let (dx, dy) = (mi.work.left - mi.monitor.left, mi.work.top - mi.monitor.top);
        Rect { left: p.normal.left + dx, top: p.normal.top + dy, right: p.normal.right + dx, bottom: p.normal.bottom + dy }
    }

    /// Restore rect (screen pixels) as placement wants it.
    pub fn to_workspace(hwnd: isize, r: Rect) -> Rect {
        let mi = monitor_info(hwnd);
        let (dx, dy) = (mi.work.left - mi.monitor.left, mi.work.top - mi.monitor.top);
        Rect { left: r.left - dx, top: r.top - dy, right: r.right - dx, bottom: r.bottom - dy }
    }

    /// Content rect of a normal window placed at window rect `w`.
    pub fn inner_for(hwnd: isize, w: Rect) -> Rect {
        let f = frame(hwnd);
        Rect { left: w.left + f, top: w.top, right: w.right - f, bottom: w.bottom - f }
    }

    /// Window rect (screen pixels) whose content fills `c` in the normal state.
    pub fn outer_for(hwnd: isize, c: Rect) -> Rect {
        let f = frame(hwnd);
        Rect { left: c.left - f, top: c.top, right: c.right + f, bottom: c.bottom + f }
    }

    pub fn window_rect(hwnd: isize) -> Rect {
        let mut r = Rect { left: 0, top: 0, right: 0, bottom: 0 };
        unsafe { GetWindowRect(hwnd, &mut r) };
        r
    }

    /// Place the window so its content fills `c` (screen pixels). The invisible
    /// resize frame sits outside the content on the sides and bottom, and on top
    /// too while maximized (see WM_NCCALCSIZE above).
    pub fn set_client_rect(hwnd: isize, c: Rect) {
        unsafe {
            let f = frame(hwnd);
            let top = if IsZoomed(hwnd) != 0 { f } else { 0 };
            // SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER
            SetWindowPos(hwnd, 0, c.left - f, c.top - top, c.right - c.left + 2 * f, c.bottom - c.top + top + f, 0x4 | 0x10 | 0x200);
        }
    }

    pub fn set_topmost(hwnd: isize, on: bool) {
        // HWND_TOPMOST = -1, HWND_NOTOPMOST = -2; keep size and position, don't activate.
        unsafe { SetWindowPos(hwnd, if on { -1 } else { -2 }, 0, 0, 0, 0, 0x1 | 0x2 | 0x10) };
    }

    pub fn set_window_rect(hwnd: isize, r: Rect) {
        unsafe {
            SetWindowPos(hwnd, 0, r.left, r.top, r.right - r.left, r.bottom - r.top, 0x4 | 0x10 | 0x200);
        }
    }

    pub fn bring_back(hwnd: isize) {
        unsafe {
            // Restore if minimized, otherwise just show; then bring to the front.
            ShowWindow(hwnd, if IsIconic(hwnd) != 0 { 9 } else { 5 });
            SetForegroundWindow(hwnd);
        }
    }

    pub fn is_zoomed(hwnd: isize) -> bool {
        unsafe { IsZoomed(hwnd) != 0 }
    }

    pub fn post(hwnd: isize, msg: u32, w: usize) {
        unsafe {
            PostMessageW(hwnd, msg, w, 0);
        }
    }

    pub fn close(hwnd: isize) {
        unsafe {
            PostMessageW(hwnd, 0x0010, 0, 0);
        }
    }
}

thread_local! {
    static UI: std::cell::RefCell<Option<slint::Weak<AppWindow>>> = const { std::cell::RefCell::new(None) };
}

fn set_maximized(z: bool) {
    UI.with(|u| {
        if let Some(ui) = u.borrow().as_ref().and_then(|w| w.upgrade()) {
            ui.global::<Chrome>().set_maximized(z);
        }
    });
}

#[cfg(windows)]
fn hwnd(ui: &AppWindow) -> Option<isize> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let handle = ui.window().window_handle();
    let h = handle.window_handle().ok()?;
    match h.as_raw() {
        RawWindowHandle::Win32(w) => Some(w.hwnd.get()),
        _ => None,
    }
}

/// Keep the window above other windows (or stop doing so).
pub fn set_topmost(ui: &AppWindow, on: bool) {
    #[cfg(windows)]
    if let Some(h) = hwnd(ui) {
        win::set_topmost(h, on);
    }
}

/// Hide the window to the tray (it keeps running; the tray icon brings it back).
pub fn hide_to_tray(ui: &AppWindow) {
    #[cfg(windows)]
    if let Some(h) = hwnd(ui) {
        win::show(h, 0); // SW_HIDE
    }
}

/// Show the window again from the tray, in front.
pub fn bring_back(ui: &AppWindow) {
    #[cfg(windows)]
    if let Some(h) = hwnd(ui) {
        win::bring_back(h);
    }
}

/// Wire the window buttons; call once the window exists (inside the event loop).
pub fn install(ui: &AppWindow) {
    UI.with(|u| *u.borrow_mut() = Some(ui.as_weak()));
    let c = ui.global::<Chrome>();
    #[cfg(windows)]
    {
        if let Some(h) = hwnd(ui) {
            win::install(h);
            c.set_maximized(win::is_zoomed(h));
            crate::tray::install(h);
        }
        let w = ui.as_weak();
        let with_hwnd = move |f: fn(isize)| {
            let w = w.clone();
            move || {
                if let Some(h) = w.upgrade().and_then(|ui| hwnd(&ui)) {
                    f(h);
                }
            }
        };
        // The move loop eats the mouse-up, so end the press in Slint ourselves;
        // otherwise the drag area keeps the pointer grab and gets every later click.
        let w = ui.as_weak();
        c.on_drag(move || {
            let Some(ui) = w.upgrade() else { return };
            let Some(h) = hwnd(&ui) else { return };
            let (x, y) = match win::drag(h) {
                Some(p) => p,
                None => (0, 0),
            };
            let pos = slint::PhysicalPosition::new(x, y).to_logical(ui.window().scale_factor());
            ui.window().dispatch_event(slint::platform::WindowEvent::PointerReleased {
                position: pos,
                button: slint::platform::PointerEventButton::Left,
            });
        });
        c.on_minimize(with_hwnd(|h| win::show(h, 6)));
        c.on_toggle_max(with_hwnd(toggle_max));
        c.on_close(with_hwnd(win::close));
    }
    #[cfg(not(windows))]
    {
        let w = ui.as_weak();
        c.on_close(move || {
            if let Some(ui) = w.upgrade() {
                let _ = ui.hide();
            }
        });
        let w = ui.as_weak();
        c.on_toggle_max(move || {
            if let Some(ui) = w.upgrade() {
                let m = ui.window().is_maximized();
                ui.window().set_maximized(!m);
            }
        });
    }
}

// ------------------------------------------------------------ fullscreen

/// Where the window was before fullscreen.
#[cfg(windows)]
struct Full {
    /// Window rect before fullscreen; None when it was maximized (it stays
    /// maximized throughout, only its content rect changes).
    before: Option<win::Rect>,
    /// Content rect before fullscreen, where the shrink ends.
    content: win::Rect,
    /// It was maximized: the placement to maximize with again afterwards.
    zoomed: Option<win::Placement>,
}

#[cfg(windows)]
thread_local! {
    static FULL: std::cell::RefCell<Option<Full>> = const { std::cell::RefCell::new(None) };
}

/// Enter or leave fullscreen. With `smooth`, the window grows to cover the
/// screen (or shrinks back) instead of jumping.
pub fn set_fullscreen(ui: &AppWindow, on: bool, smooth: bool) {
    #[cfg(windows)]
    {
        let Some(h) = hwnd(ui) else { return };
        if win::gliding() {
            if smooth {
                return; // still moving
            }
            win::stop_glide();
        }
        if on {
            if ui.get_fullscreen() {
                return;
            }
            let content = win::client_rect(h);
            let before = (!win::is_zoomed(h)).then(|| win::window_rect(h));
            // A maximized window can't glide: make it a normal one in place
            // first, and maximize it again on the way back.
            let zoomed = win::is_zoomed(h).then(|| win::unzoom_here(h));
            // The header and chat slide away while the window grows.
            ui.set_fullscreen(true);
            FULL.with(|f| *f.borrow_mut() = Some(Full { before, content, zoomed }));
            let to = win::monitor_rect(h);
            if smooth {
                win::glide(h, content, to, win::enter_full);
            } else {
                win::set_client_rect(h, to);
                win::enter_full(h);
            }
        } else {
            if !ui.get_fullscreen() {
                return;
            }
            let saved = FULL.with(|f| f.borrow_mut().take());
            let from = win::monitor_rect(h);
            win::leave_full(h);
            // The header and chat slide back in while the window shrinks.
            ui.set_fullscreen(false);
            let Some(Full { before, content, zoomed }) = saved else { return };
            let land = move |h: isize| {
                if let Some(p) = zoomed {
                    win::maximize_here(h, p);
                } else if let Some(before) = before {
                    win::set_window_rect(h, before);
                }
            };
            if smooth {
                // Still busy until it lands.
                FULL.with(|f| *f.borrow_mut() = Some(Full { before: None, content, zoomed: None }));
                win::glide(h, from, content, move |h| {
                    land(h);
                    FULL.with(|f| *f.borrow_mut() = None);
                });
            } else {
                win::set_client_rect(h, content);
                land(h);
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = smooth;
        ui.window().set_fullscreen(on);
        ui.set_fullscreen(on);
    }
}

// ------------------------------------------------------------ maximize

#[cfg(windows)]
fn busy() -> bool {
    win::gliding() || FULL.with(|f| f.borrow().is_some())
}

/// Maximize or restore with the window gliding between the two sizes (the
/// glide runs in the window procedure, see WM_APP_PLACE).
#[cfg(windows)]
fn toggle_max(h: isize) {
    if busy() {
        return;
    }
    win::post(h, win::WM_APP_PLACE, if win::is_zoomed(h) { 1 } else { 3 });
}

/// Tell the card grids the window is gliding, and to what width (physical
/// pixels): they lay out for it at once (see Motion in home.slint).
fn set_gliding(on: bool, to_w_px: i32) {
    UI.with(|u| {
        if let Some(ui) = u.borrow().as_ref().and_then(|w| w.upgrade()) {
            let m = ui.global::<crate::Motion>();
            if on {
                m.set_glide_to_w(to_w_px as f32 / ui.window().scale_factor());
            }
            m.set_glide(on);
            if !on {
                // The video was stretched during the glide; draw it at its
                // real size now.
                ui.window().request_redraw();
            }
        }
    });
}

/// Stretch the window from the top to the bottom of the work area.
#[cfg(windows)]
pub(crate) fn stretch_vertical(h: isize) {
    if busy() || win::is_zoomed(h) {
        return;
    }
    let from = win::client_rect(h);
    let work = win::work_rect(h);
    let f = win::outer_for(h, from);
    // Content to the top edge, frame to the bottom edge.
    let to = win::Rect { left: from.left, top: work.top, right: from.right, bottom: work.bottom - (f.bottom - from.bottom) };
    win::glide(h, from, to, |_| {});
}
