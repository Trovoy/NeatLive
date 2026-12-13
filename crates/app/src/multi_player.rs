//! Players for watching several rooms at once.
//!
//! Each cell of the grid gets its own mpv. They are created and drawn from
//! the same rendering hook as the room player (see `player.rs`), each one
//! into its own rectangle of the window, so the cells of the multi-room page
//! are transparent holes over the video like the room page's player area.
//! Slots are kept in grid order; the slot at index `i` draws into cell `i`.

use std::cell::{Cell, RefCell};
use std::ffi::{c_void, CStr};

use mpv_player::{Event, Player};
use slint::ComponentHandle;

use crate::AppWindow;

/// Called with the cell, the tag of the load the event belongs to, and the event.
pub type OnEvent = fn(&AppWindow, i32, u64, Event);

struct Slot {
    id: i32,
    player: Option<Player>,
    /// Stream to start once the player exists.
    pending: Option<(String, Vec<(String, String)>, u64)>,
    /// The tag of the cell's latest load.
    tag: u64,
    muted: bool,
    /// Set after a failed start so we don't retry every frame.
    failed: bool,
    /// Render size kept while the window glides (see player::steady).
    steady: std::cell::Cell<(i32, i32)>,
}

thread_local! {
    static SLOTS: RefCell<Vec<Slot>> = const { RefCell::new(Vec::new()) };
    /// Removed players, dropped in the rendering hook where GL is current.
    static DEAD: RefCell<Vec<Player>> = const { RefCell::new(Vec::new()) };
    static ON_EVENT: Cell<Option<OnEvent>> = const { Cell::new(None) };
    static VOLUME: Cell<i32> = const { Cell::new(80) };
}

pub fn set_on_event(f: OnEvent) {
    ON_EVENT.set(Some(f));
}

fn with<R>(id: i32, f: impl FnOnce(&mut Slot) -> R) -> Option<R> {
    SLOTS.with(|s| s.borrow_mut().iter_mut().find(|s| s.id == id).map(f))
}

/// Append a cell; it plays once [load] gives it a stream.
pub fn add(id: i32, muted: bool) {
    SLOTS.with(|s| {
        s.borrow_mut().push(Slot { id, player: None, pending: None, tag: 0, muted, failed: false, steady: Default::default() });
    });
}

pub fn load(ui: &AppWindow, id: i32, url: &str, headers: Vec<(String, String)>, tag: u64) {
    let refused = with(id, |s| {
        s.failed = false;
        s.tag = tag;
        match &s.player {
            Some(p) => p.load(url, &headers, tag).err(),
            None => {
                s.pending = Some((url.to_string(), headers, tag));
                None
            }
        }
    })
    .flatten();
    if let Some(e) = refused {
        report(ui, id, tag, format!("{e:#}"));
    }
    ui.window().request_redraw();
}

/// A failure outside mpv's own events, delivered like one (later, so the
/// handler never runs inside the call that caused it).
fn report(ui: &AppWindow, id: i32, tag: u64, msg: String) {
    let _ = ui.as_weak().upgrade_in_event_loop(move |ui| {
        if let Some(on_event) = ON_EVENT.get() {
            on_event(&ui, id, tag, Event::Error(msg));
        }
    });
}

pub fn stop(id: i32) {
    with(id, |s| {
        s.pending = None;
        if let Some(p) = &s.player {
            let _ = p.stop();
        }
    });
}

pub fn remove(ui: &AppWindow, id: i32) {
    SLOTS.with(|s| {
        let mut slots = s.borrow_mut();
        if let Some(i) = slots.iter().position(|s| s.id == id) {
            if let Some(p) = slots.remove(i).player {
                DEAD.with(|d| d.borrow_mut().push(p));
            }
        }
    });
    ui.window().request_redraw();
}

pub fn clear(ui: &AppWindow) {
    let players: Vec<Player> = SLOTS.with(|s| s.borrow_mut().drain(..).filter_map(|s| s.player).collect());
    DEAD.with(|d| d.borrow_mut().extend(players));
    ui.window().request_redraw();
}

pub fn set_muted(id: i32, muted: bool) {
    with(id, |s| {
        s.muted = muted;
        if let Some(p) = &s.player {
            let _ = p.set_mute(muted);
        }
    });
}

pub fn set_volume(volume: i32) {
    VOLUME.set(volume);
    SLOTS.with(|s| {
        for p in s.borrow().iter().filter_map(|s| s.player.as_ref()) {
            let _ = p.set_volume(volume.clamp(0, 100) as f64);
        }
    });
}

fn create(ui: &AppWindow, slot: &mut Slot, get_proc_address: &dyn Fn(&CStr) -> *const c_void) {
    match Player::new(get_proc_address) {
        Ok(p) => {
            let id = slot.id;
            let weak = ui.as_weak();
            p.set_redraw_callback(move || {
                let _ = weak.upgrade_in_event_loop(move |ui| {
                    ui.window().request_redraw();
                    let events: Vec<(u64, Event)> = SLOTS.with(|s| {
                        s.borrow()
                            .iter()
                            .find(|s| s.id == id)
                            .and_then(|s| s.player.as_ref())
                            .map(|p| std::iter::from_fn(|| p.try_recv()).collect())
                            .unwrap_or_default()
                    });
                    if let Some(on_event) = ON_EVENT.get() {
                        for (tag, e) in events {
                            on_event(&ui, id, tag, e);
                        }
                    }
                });
            });
            crate::player::configure(&p);
            let _ = p.set_volume(VOLUME.get().clamp(0, 100) as f64);
            let _ = p.set_mute(slot.muted);
            if let Some((url, headers, tag)) = slot.pending.take() {
                if let Err(e) = p.load(&url, &headers, tag) {
                    report(ui, slot.id, tag, format!("{e:#}"));
                }
            }
            slot.player = Some(p);
        }
        Err(e) => {
            eprintln!("[multi] player init failed: {e:#}");
            slot.failed = true;
            report(ui, slot.id, slot.tag, format!("播放器启动失败：{e}"));
        }
    }
}

/// Pixel rectangle (left, top, width, height) of grid cell `i`; must match
/// the layout in `multi.slint`.
fn cell(ui: &AppWindow, i: usize) -> (i32, i32, i32, i32) {
    let sf = ui.window().scale_factor();
    let cols = ui.get_multi_cols().max(1) as usize;
    let rows = ui.get_multi_rows().max(1) as usize;
    let gap = ui.get_multi_gap();
    let (ax, ay) = (ui.get_multi_x(), ui.get_multi_y());
    let cw = (ui.get_multi_width() - gap * (cols - 1) as f32) / cols as f32;
    let ch = (ui.get_multi_height() - gap * (rows - 1) as f32) / rows as f32;
    let (c, r) = ((i % cols) as f32, (i / cols) as f32);
    let x0 = ((ax + c * (cw + gap)) * sf).round() as i32;
    let y0 = ((ay + r * (ch + gap)) * sf).round() as i32;
    let x1 = ((ax + c * (cw + gap) + cw) * sf).round() as i32;
    let y1 = ((ay + r * (ch + gap) + ch) * sf).round() as i32;
    (x0, y0, x1 - x0, y1 - y0)
}

/// Called from the rendering hook before Slint draws, with GL current.
pub(crate) fn render(ui: &AppWindow, get_proc_address: Option<&dyn Fn(&CStr) -> *const c_void>) {
    DEAD.with(|d| d.borrow_mut().clear());
    let visible = ui.get_in_multi();
    let window_height = ui.window().size().height as i32;
    SLOTS.with(|s| {
        let mut slots = s.borrow_mut();
        for (i, slot) in slots.iter_mut().enumerate() {
            if slot.player.is_none() && slot.pending.is_some() && !slot.failed {
                match get_proc_address {
                    Some(get) => create(ui, slot, get),
                    None => slot.failed = true,
                }
            }
            if !visible {
                continue;
            }
            if let Some(p) = &slot.player {
                let (x, y, w, h) = cell(ui, i);
                let render = crate::player::steady(&slot.steady, w, h);
                if let Err(e) = p.render_scaled(x, y, w, h, render, window_height) {
                    eprintln!("[multi] render: {e:#}");
                }
            }
        }
    });
}

/// The GL context is going away: free every player now.
pub(crate) fn teardown() {
    DEAD.with(|d| d.borrow_mut().clear());
    SLOTS.with(|s| {
        for slot in s.borrow_mut().iter_mut() {
            slot.player = None;
            slot.failed = true;
        }
    });
}
