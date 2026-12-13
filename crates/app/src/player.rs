//! Glue between the room page and libmpv.
//!
//! mpv draws each frame into the window's back buffer *before* Slint paints
//! the UI on top (an "underlay"). The player area of the room page is
//! transparent while video plays, so the frame shows through there, and the
//! danmaku and popovers are ordinary Slint items above it. mpv's
//! `video-margin-ratio-*` properties keep the picture inside the player area.
//!
//! mpv is created lazily when a stream is first requested and destroyed after
//! leaving the room, so browsing pages never pays for decoders and buffers.
//! Both happen inside the rendering hook, where the GL context is current.
//! The Player lives on the UI thread only.

use std::cell::{Cell, RefCell};

use mpv_player::{Event, Player};
use slint::{ComponentHandle, GraphicsAPI, RenderingState};

use crate::AppWindow;

/// Called with the tag of the load an event belongs to.
type OnEvent = fn(&AppWindow, u64, Event);

thread_local! {
    static PLAYER: RefCell<Option<Player>> = const { RefCell::new(None) };
    /// The stream to start once the player exists.
    static PENDING: RefCell<Option<(String, Vec<(String, String)>, u64)>> = const { RefCell::new(None) };
    /// The tag of the latest load (for failures that belong to no stream).
    static TAG: Cell<u64> = const { Cell::new(0) };
    /// Whether a stream is wanted (player kept alive and frames rendered).
    static ACTIVE: Cell<bool> = const { Cell::new(false) };
    static VOLUME: Cell<(i32, bool)> = const { Cell::new((80, false)) };
    /// Set after a failed start so we don't retry every frame.
    static FAILED: Cell<bool> = const { Cell::new(false) };
    static ON_EVENT: Cell<Option<OnEvent>> = const { Cell::new(None) };
    /// mpv properties from the settings, applied to every new player.
    static OPTIONS: RefCell<Vec<(String, String)>> = const { RefCell::new(Vec::new()) };
    /// Play sound only (no video decoding).
    static AUDIO_ONLY: Cell<bool> = const { Cell::new(false) };
}

thread_local! {
    /// The video's size when the window last stood still.
    static STEADY: Cell<(i32, i32)> = const { Cell::new((0, 0)) };
}

/// The size to render a video at: its own size, except while the window is
/// gliding between sizes, when it keeps the size from before and the frame
/// is stretched onto the moving rectangle. mpv rebuilding its scalers for
/// every new size took most of each animation frame; the stretch is free.
pub(crate) fn steady_size(cell: &'static std::thread::LocalKey<Cell<(i32, i32)>>, w: i32, h: i32) -> (i32, i32) {
    cell.with(|c| steady(c, w, h))
}

pub(crate) fn steady(c: &Cell<(i32, i32)>, w: i32, h: i32) -> (i32, i32) {
    #[cfg(windows)]
    let gliding = crate::chrome::win::gliding();
    #[cfg(not(windows))]
    let gliding = false;
    let s = c.get();
    if gliding && s.0 > 0 && s.1 > 0 {
        return s;
    }
    c.set((w, h));
    (w, h)
}

fn with<R>(f: impl FnOnce(&Player) -> R) -> Option<R> {
    PLAYER.with(|p| p.borrow().as_ref().map(f))
}

/// Play `url`; its events reach the handler with `tag`.
pub fn load(ui: &AppWindow, url: &str, headers: Vec<(String, String)>, tag: u64) {
    ACTIVE.set(true);
    FAILED.set(false);
    TAG.set(tag);
    match with(|p| p.load(url, &headers, tag)) {
        Some(Ok(())) => {}
        // Refused before it reached mpv (bad URL or header, worker gone).
        Some(Err(e)) => emit(&ui.as_weak(), tag, vec![Event::Error(format!("{e:#}"))]),
        None => {
            PENDING.with(|q| *q.borrow_mut() = Some((url.to_string(), headers, tag)));
            ui.window().request_redraw();
        }
    }
}

/// Stop playback; the player itself is released on the next frame.
pub fn stop(ui: &AppWindow) {
    ACTIVE.set(false);
    PENDING.with(|q| q.borrow_mut().take());
    with(|p| p.stop());
    ui.window().request_redraw();
}

/// mpv wants 'static names; settings only change a handful of them, so
/// intern each distinct name once.
fn prop_name(name: &str) -> Option<&'static std::ffi::CStr> {
    use std::collections::HashMap;
    use std::sync::Mutex;
    static NAMES: Mutex<Option<HashMap<String, &'static std::ffi::CStr>>> = Mutex::new(None);
    let mut g = NAMES.lock().ok()?;
    let map = g.get_or_insert_with(HashMap::new);
    if let Some(c) = map.get(name) {
        return Some(c);
    }
    let c: &'static std::ffi::CStr = Box::leak(std::ffi::CString::new(name).ok()?.into_boxed_c_str());
    map.insert(name.to_string(), c);
    Some(c)
}

fn apply_options(p: &Player, opts: &[(String, String)]) {
    for (k, v) in opts {
        if let Some(name) = prop_name(k) {
            if let Err(e) = p.set_property(name, v) {
                eprintln!("[player] {k}={v}: {e:#}");
            }
        }
    }
}

/// Replace the settings-driven mpv properties (applied now and to later players).
pub fn set_options(opts: Vec<(String, String)>) {
    with(|p| apply_options(p, &opts));
    OPTIONS.with(|o| *o.borrow_mut() = opts);
}

/// Sound only saves the video decoding work; mpv keeps the choice across streams.
pub fn set_audio_only(on: bool) {
    AUDIO_ONLY.set(on);
    with(|p| p.set_property(c"vid", if on { "no" } else { "auto" }));
}

/// A handle that can grab the current frame from another thread.
pub fn snapshotter() -> Option<mpv_player::Snapshotter> {
    with(|p| p.snapshotter())
}

pub fn set_pause(paused: bool) {
    with(|p| p.set_pause(paused));
}

pub fn set_volume(volume: i32, muted: bool) {
    VOLUME.set((volume, muted));
    with(|p| {
        let _ = p.set_volume(volume.clamp(0, 100) as f64);
        let _ = p.set_mute(muted);
    });
}

/// Settings-driven mpv properties, shared with the multi-room players.
pub(crate) fn configure(p: &Player) {
    OPTIONS.with(|o| apply_options(p, &o.borrow()));
    // Debug aid: SIMPLELIVE_MPV="name=value;name=value" sets extra mpv properties.
    if let Ok(spec) = std::env::var("SIMPLELIVE_MPV") {
        for (k, v) in spec.split(';').filter_map(|kv| kv.split_once('=')) {
            if let Ok(k) = std::ffi::CString::new(k.trim()) {
                let _ = p.set_property(Box::leak(k.into_boxed_c_str()), v.trim());
            }
        }
    }
}

fn emit(weak: &slint::Weak<AppWindow>, tag: u64, events: Vec<Event>) {
    let Some(on_event) = ON_EVENT.get() else { return };
    let _ = weak.upgrade_in_event_loop(move |ui| {
        for e in events {
            on_event(&ui, tag, e);
        }
    });
}

fn create(weak: &slint::Weak<AppWindow>, get_proc_address: &dyn Fn(&std::ffi::CStr) -> *const std::ffi::c_void) {
    match Player::new(get_proc_address) {
        Ok(p) => {
            let w = weak.clone();
            p.set_redraw_callback(move || {
                let _ = w.upgrade_in_event_loop(move |ui| {
                    ui.window().request_redraw();
                    let events: Vec<(u64, Event)> =
                        with(|p| std::iter::from_fn(|| p.try_recv()).collect()).unwrap_or_default();
                    if let Some(on_event) = ON_EVENT.get() {
                        for (tag, e) in events {
                            on_event(&ui, tag, e);
                        }
                    }
                });
            });
            configure(&p);
            if AUDIO_ONLY.get() {
                let _ = p.set_property(c"vid", "no");
            }
            let (v, m) = VOLUME.get();
            let _ = p.set_volume(v as f64);
            let _ = p.set_mute(m);
            if let Some((url, headers, tag)) = PENDING.with(|q| q.borrow_mut().take()) {
                if let Err(e) = p.load(&url, &headers, tag) {
                    emit(weak, tag, vec![Event::Error(format!("{e:#}"))]);
                }
            }
            PLAYER.with(|slot| *slot.borrow_mut() = Some(p));
        }
        Err(e) => {
            eprintln!("[player] init failed: {e:#}");
            FAILED.set(true);
            emit(weak, TAG.get(), vec![Event::Error(format!("播放器启动失败：{e}"))]);
        }
    }
}

/// Install the rendering hook. `on_event` runs on the UI thread, outside of
/// rendering, for every player event.
pub fn install(ui: &AppWindow, on_event: OnEvent) -> anyhow::Result<()> {
    ON_EVENT.set(Some(on_event));
    let weak = ui.as_weak();
    ui.window().set_rendering_notifier(move |state, api| match state {
        RenderingState::BeforeRendering => {
            #[cfg(windows)]
            crate::chrome::win::FRAMES.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if let Some(ui) = weak.upgrade() {
                let proc = match api {
                    GraphicsAPI::NativeOpenGL { get_proc_address } => Some(*get_proc_address),
                    _ => None,
                };
                crate::multi_player::render(&ui, proc);
            }
            let has_player = PLAYER.with(|p| p.borrow().is_some());
            if !ACTIVE.get() {
                if has_player {
                    PLAYER.with(|slot| slot.borrow_mut().take());
                }
                return;
            }
            if !has_player && !FAILED.get() {
                match api {
                    GraphicsAPI::NativeOpenGL { get_proc_address } => create(&weak, get_proc_address),
                    _ => {
                        FAILED.set(true);
                        emit(&weak, TAG.get(), vec![Event::Error("当前显卡接口不支持视频播放".into())]);
                    }
                }
            }
            let Some(ui) = weak.upgrade() else { return };
            if !ui.get_in_room() {
                return;
            }
            let size = ui.window().size();
            let (w, h) = (size.width as f32, size.height as f32);
            if w <= 0.0 || h <= 0.0 {
                return;
            }
            let sf = ui.window().scale_factor();
            // Into the player's own rectangle, from this frame's layout. (mpv's
            // video margins apply a frame late, so while the window resized
            // the video sat at the old size with black around it.)
            let left = (ui.get_player_x() * sf).round() as i32;
            let top = (ui.get_player_y() * sf).round() as i32;
            let right = ((ui.get_player_x() + ui.get_player_width()) * sf).round() as i32;
            let bottom = ((ui.get_player_y() + ui.get_player_height()) * sf).round() as i32;
            let _ = (w, h);
            let t0 = std::time::Instant::now();
            let render = steady_size(&STEADY, right - left, bottom - top);
            with(|p| {
                if let Err(e) = p.render_scaled(left, top, right - left, bottom - top, render, size.height as i32) {
                    eprintln!("[player] render: {e:#}");
                }
            });
            if std::env::var_os("SIMPLELIVE_DEBUG_SIZE").is_some() {
                eprintln!("video {:.1}ms", t0.elapsed().as_secs_f32() * 1000.0);
            }
        }
        RenderingState::RenderingTeardown => {
            PLAYER.with(|slot| slot.borrow_mut().take());
            crate::multi_player::teardown();
        }
        _ => {}
    })?;
    Ok(())
}
