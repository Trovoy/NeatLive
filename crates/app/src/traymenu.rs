//! The tray icon's right-click menu, drawn by the app (see ui/tray-menu.slint)
//! instead of Windows' own white menu. A small borderless window, placed above
//! the cursor and closed as soon as it loses focus, like a real menu.

use crate::{AnchorItem, AppWindow, Theme, TrayMenu};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::cell::RefCell;

thread_local! {
    static MENU: RefCell<Option<TrayMenu>> = const { RefCell::new(None) };
}

/// What the menu's entries do.
pub struct Actions {
    pub open: Box<dyn Fn(String, String)>,
    pub show: Box<dyn Fn()>,
    pub quit: Box<dyn Fn()>,
}

pub fn hide() {
    MENU.with(|m| {
        if let Some(m) = m.borrow().as_ref() {
            let _ = m.hide();
        }
    });
}

/// Show the menu at the cursor with the followed anchors who are live now.
pub fn show(ui: &AppWindow, follows: &[AnchorItem], actions: impl FnOnce() -> Actions) {
    let menu = MENU.with(|m| {
        let mut m = m.borrow_mut();
        if m.is_none() {
            let Ok(menu) = TrayMenu::new() else { return None };
            let a = actions();
            let open = a.open;
            menu.on_open(move |site, id| {
                hide();
                open(site.to_string(), id.to_string());
            });
            let show = a.show;
            menu.on_show_app(move || {
                hide();
                show();
            });
            let quit = a.quit;
            menu.on_quit_app(move || {
                hide();
                quit();
            });
            *m = Some(menu);
        }
        m.as_ref().map(|m| m.clone_strong())
    });
    let Some(menu) = menu else { return };
    // Globals are per window: match the main window's theme and type.
    let (from, to) = (ui.global::<Theme>(), menu.global::<Theme>());
    to.set_dark(from.get_dark());
    to.set_mix(from.get_mix());
    to.set_accent_base(from.get_accent_base());
    to.set_ui_font(from.get_ui_font());
    to.set_w_normal(from.get_w_normal());
    to.set_w_strong(from.get_w_strong());

    let live: Vec<AnchorItem> = follows.iter().filter(|a| a.live).cloned().collect();
    menu.set_live_total(live.len() as i32);
    menu.set_live(ModelRc::new(VecModel::from(live.into_iter().take(8).collect::<Vec<_>>())));
    #[cfg(windows)]
    let at = win::cursor();
    let _ = menu.show();
    // The first time, the window is only being created and has no final
    // size yet (it then landed up-left of the screen): place it now and
    // again once it is laid out, at the point that was clicked.
    #[cfg(windows)]
    {
        win::place(&menu, at, true);
        for ms in [30, 120] {
            let weak = menu.as_weak();
            slint::Timer::single_shot(std::time::Duration::from_millis(ms), move || {
                if let Some(m) = weak.upgrade() {
                    if m.window().is_visible() {
                        win::place(&m, at, false);
                    }
                }
            });
        }
    }
}

#[cfg(windows)]
mod win {
    use super::TrayMenu;
    use slint::ComponentHandle;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Rect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }
    #[repr(C)]
    struct Point {
        x: i32,
        y: i32,
    }
    #[repr(C)]
    struct MonitorInfo {
        size: u32,
        monitor: Rect,
        work: Rect,
        flags: u32,
    }
    type Proc = unsafe extern "system" fn(isize, u32, usize, isize, usize, usize) -> isize;

    #[link(name = "user32")]
    extern "system" {
        fn GetCursorPos(p: *mut Point) -> i32;
        fn MonitorFromPoint(p: Point, flags: u32) -> isize;
        fn GetMonitorInfoW(m: isize, info: *mut MonitorInfo) -> i32;
        fn GetWindowRect(hwnd: isize, r: *mut Rect) -> i32;
        fn SetWindowPos(hwnd: isize, after: isize, x: i32, y: i32, cx: i32, cy: i32, flags: u32) -> i32;
        fn GetWindowLongPtrW(hwnd: isize, index: i32) -> isize;
        fn SetWindowLongPtrW(hwnd: isize, index: i32, value: isize) -> isize;
        fn SetForegroundWindow(hwnd: isize) -> i32;
    }
    #[link(name = "comctl32")]
    extern "system" {
        fn SetWindowSubclass(hwnd: isize, proc_: Proc, id: usize, data: usize) -> i32;
        fn DefSubclassProc(hwnd: isize, msg: u32, w: usize, l: isize) -> isize;
    }

    fn hwnd(menu: &TrayMenu) -> Option<isize> {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        let handle = menu.window().window_handle();
        let h = handle.window_handle().ok()?;
        match h.as_raw() {
            RawWindowHandle::Win32(w) => Some(w.hwnd.get()),
            _ => None,
        }
    }

    unsafe extern "system" fn proc_(hwnd: isize, msg: u32, w: usize, l: isize, _id: usize, _data: usize) -> isize {
        // WM_ACTIVATE with WA_INACTIVE: clicked elsewhere, so close like a menu.
        // WM_KEYDOWN VK_ESCAPE closes it too.
        if (msg == 0x0006 && (w & 0xFFFF) == 0) || (msg == 0x0100 && w == 0x1B) {
            let _ = slint::invoke_from_event_loop(super::hide);
        }
        DefSubclassProc(hwnd, msg, w, l)
    }

    pub fn cursor() -> (i32, i32) {
        let mut p = Point { x: 0, y: 0 };
        unsafe { GetCursorPos(&mut p) };
        (p.x, p.y)
    }

    /// Above the point and ending at it (as Windows places tray menus),
    /// kept on its screen; no taskbar button; `first`: take focus.
    pub fn place(menu: &TrayMenu, at: (i32, i32), first: bool) {
        let Some(h) = hwnd(menu) else { return };
        unsafe {
            // WS_EX_TOOLWINDOW, not WS_EX_APPWINDOW: no taskbar button.
            let ex = GetWindowLongPtrW(h, -20);
            SetWindowLongPtrW(h, -20, (ex | 0x80) & !0x40000);
            static SUBCLASSED: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);
            if SUBCLASSED.swap(h, std::sync::atomic::Ordering::SeqCst) != h {
                SetWindowSubclass(h, proc_, 0x7A3E, 0);
            }
            let p = Point { x: at.0, y: at.1 };
            let mut r = Rect { left: 0, top: 0, right: 0, bottom: 0 };
            GetWindowRect(h, &mut r);
            let (w, ht) = (r.right - r.left, r.bottom - r.top);
            let mut mi = MonitorInfo { size: std::mem::size_of::<MonitorInfo>() as u32, monitor: r, work: r, flags: 0 };
            // MONITOR_DEFAULTTONEAREST
            GetMonitorInfoW(MonitorFromPoint(Point { x: p.x, y: p.y }, 2), &mut mi);
            let m = mi.monitor;
            // The panel sits 10 logical px in from the window's edges (room for
            // its shadow); let that margin hang past the cursor.
            let pad = (10.0 * menu.window().scale_factor()).round() as i32;
            let x = (p.x - w + pad).clamp(m.left - pad, m.right - w + pad);
            let y = (p.y - ht + pad).clamp(m.top - pad, m.bottom - ht + pad);
            // HWND_TOPMOST; SWP_NOSIZE | SWP_SHOWWINDOW (| SWP_NOACTIVATE later)
            SetWindowPos(h, -1, x, y, 0, 0, 0x1 | 0x40 | if first { 0 } else { 0x10 });
            if first {
                SetForegroundWindow(h);
            }
        }
    }
}
