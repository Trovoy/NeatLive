//! Notification-area (tray) icon on Windows, through the plain Shell API.
//! Messages for it arrive at the main window (see chrome.rs), so no extra
//! window or library is needed.

#[cfg(windows)]
mod win {
    use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering};

    #[repr(C)]
    struct NotifyIconData {
        size: u32,
        hwnd: isize,
        id: u32,
        flags: u32,
        callback: u32,
        icon: isize,
        tip: [u16; 128],
        state: u32,
        state_mask: u32,
        info: [u16; 256],
        version: u32,
        info_title: [u16; 64],
        info_flags: u32,
        guid: [u8; 16],
        balloon_icon: isize,
    }
    #[repr(C)]
    struct Point {
        x: i32,
        y: i32,
    }

    #[link(name = "shell32")]
    extern "system" {
        fn Shell_NotifyIconW(msg: u32, data: *mut NotifyIconData) -> i32;
    }
    #[link(name = "user32")]
    extern "system" {
        fn LoadImageW(inst: isize, name: usize, kind: u32, cx: i32, cy: i32, flags: u32) -> isize;
        fn GetSystemMetrics(i: i32) -> i32;
        fn CreatePopupMenu() -> isize;
        fn AppendMenuW(menu: isize, flags: u32, id: usize, text: *const u16) -> i32;
        fn SetMenuDefaultItem(menu: isize, item: u32, by_pos: u32) -> i32;
        fn TrackPopupMenu(menu: isize, flags: u32, x: i32, y: i32, r: i32, hwnd: isize, rect: *const u8) -> i32;
        fn DestroyMenu(menu: isize) -> i32;
        fn GetCursorPos(p: *mut Point) -> i32;
        fn SetForegroundWindow(hwnd: isize) -> i32;
        fn PostMessageW(hwnd: isize, msg: u32, w: usize, l: isize) -> i32;
        fn RegisterWindowMessageW(name: *const u16) -> u32;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetModuleHandleW(name: *const u16) -> isize;
    }

    /// Our callback message (WM_APP + 0x51).
    pub const MSG: u32 = 0x8000 + 0x51;
    const ID_SHOW: usize = 1;
    const ID_QUIT: usize = 2;

    static HWND: AtomicIsize = AtomicIsize::new(0);
    static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn data(hwnd: isize) -> NotifyIconData {
        let mut d: NotifyIconData = unsafe { std::mem::zeroed() };
        d.size = std::mem::size_of::<NotifyIconData>() as u32;
        d.hwnd = hwnd;
        d.id = 1;
        d
    }

    fn add(hwnd: isize) {
        unsafe {
            let mut d = data(hwnd);
            // NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP
            d.flags = 0x1 | 0x2 | 0x4 | 0x80;
            d.callback = MSG;
            // The app icon from the exe's resources (id 1), at the tray's size.
            // SM_CXSMICON = 49; IMAGE_ICON = 1; LR_SHARED = 0x8000
            let s = GetSystemMetrics(49);
            d.icon = LoadImageW(GetModuleHandleW(std::ptr::null()), 1, 1, s, s, 0x8000);
            for (i, c) in "NeatLive".encode_utf16().enumerate() {
                d.tip[i] = c;
            }
            Shell_NotifyIconW(0, &mut d); // NIM_ADD
            d.version = 4; // NOTIFYICON_VERSION_4
            Shell_NotifyIconW(4, &mut d); // NIM_SETVERSION
        }
    }

    pub fn install(hwnd: isize) {
        HWND.store(hwnd, Ordering::SeqCst);
        let m = unsafe { RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()) };
        TASKBAR_CREATED.store(m, Ordering::SeqCst);
        add(hwnd);
    }

    pub fn remove() {
        let hwnd = HWND.swap(0, Ordering::SeqCst);
        if hwnd != 0 {
            let mut d = data(hwnd);
            unsafe { Shell_NotifyIconW(2, &mut d) }; // NIM_DELETE
        }
    }

    /// Handle a message for the tray icon; Some(result) when it was ours.
    pub fn handle(hwnd: isize, msg: u32, _w: usize, l: isize) -> Option<isize> {
        if msg != 0 && msg == TASKBAR_CREATED.load(Ordering::SeqCst) {
            // Explorer restarted: put the icon back.
            if HWND.load(Ordering::SeqCst) != 0 {
                add(hwnd);
            }
            return None;
        }
        if msg != MSG {
            return None;
        }
        // Version 4: the event is in the low word of lParam.
        match (l & 0xFFFF) as u32 {
            // WM_LBUTTONUP, NIN_SELECT, NIN_KEYSELECT
            0x0202 | 0x0400 | 0x0401 => {
                let _ = slint::invoke_from_event_loop(super::show_window);
            }
            // WM_CONTEXTMENU (sent on right-click with version 4): the app's own
            // menu when one is set up, else Windows' menu below.
            0x007B | 0x0205 if super::has_menu() => {
                let _ = slint::invoke_from_event_loop(super::open_menu);
            }
            0x007B | 0x0205 => unsafe {
                let menu = CreatePopupMenu();
                AppendMenuW(menu, 0, ID_SHOW, wide("显示 NeatLive").as_ptr());
                AppendMenuW(menu, 0x800, 0, std::ptr::null()); // separator
                AppendMenuW(menu, 0, ID_QUIT, wide("退出").as_ptr());
                SetMenuDefaultItem(menu, ID_SHOW as u32, 0);
                let mut p = Point { x: 0, y: 0 };
                GetCursorPos(&mut p);
                // Required so the menu closes when clicking elsewhere.
                SetForegroundWindow(hwnd);
                // TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON
                let cmd = TrackPopupMenu(menu, 0x100 | 0x80 | 0x2, p.x, p.y, 0, hwnd, std::ptr::null()) as usize;
                PostMessageW(hwnd, 0, 0, 0);
                DestroyMenu(menu);
                match cmd {
                    ID_SHOW => {
                        let _ = slint::invoke_from_event_loop(super::show_window);
                    }
                    ID_QUIT => {
                        let _ = slint::invoke_from_event_loop(super::quit);
                    }
                    _ => {}
                }
            },
            _ => {}
        }
        Some(0)
    }
}

#[cfg(windows)]
pub use win::{handle, install, remove};

thread_local! {
    static ON_SHOW: std::cell::RefCell<Option<Box<dyn Fn()>>> = const { std::cell::RefCell::new(None) };
    static ON_QUIT: std::cell::RefCell<Option<Box<dyn Fn()>>> = const { std::cell::RefCell::new(None) };
    static ON_MENU: std::cell::RefCell<Option<Box<dyn Fn()>>> = const { std::cell::RefCell::new(None) };
}

/// What right-clicking the icon shows (the app's own menu).
pub fn on_menu(f: impl Fn() + 'static) {
    ON_MENU.with(|s| *s.borrow_mut() = Some(Box::new(f)));
}

fn has_menu() -> bool {
    ON_MENU.with(|s| s.borrow().is_some())
}

fn open_menu() {
    ON_MENU.with(|s| {
        if let Some(f) = s.borrow().as_ref() {
            f();
        }
    });
}

/// What clicking the icon and its 退出 item do.
pub fn on_events(show: impl Fn() + 'static, quit: impl Fn() + 'static) {
    ON_SHOW.with(|s| *s.borrow_mut() = Some(Box::new(show)));
    ON_QUIT.with(|s| *s.borrow_mut() = Some(Box::new(quit)));
}

/// Bring the window forward, as clicking the icon does.
pub fn show() {
    show_window();
}

fn show_window() {
    ON_SHOW.with(|s| {
        if let Some(f) = s.borrow().as_ref() {
            f();
        }
    });
}

fn quit() {
    ON_QUIT.with(|s| {
        if let Some(f) = s.borrow().as_ref() {
            f();
        }
    });
}
