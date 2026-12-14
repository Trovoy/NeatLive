//! NeatLive on Android phones: home (recommended rooms per platform), the
//! room in portrait, and the room in landscape fullscreen. The screens come
//! from ui/phone.slint, which reuses the desktop's theme and components.
//!
//! Build: cargo apk build -p neat-live-android --release --target aarch64-linux-android
//! (needs ANDROID_HOME, ANDROID_NDK_ROOT and libmpv.so from
//! tools/build-libmpv-android.sh in third_party/mpv-android).
#![cfg(target_os = "android")]

mod images;

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use live_core::{DanmakuEvent, LiveMessage, LivePlayQuality, LiveRoomDetail, LiveRoomItem, LiveSite};
use mpv_player::{Event, Player};
use slint::android::android_activity::WindowManagerFlags;
use slint::{ComponentHandle, Image, Model, ModelRc, SharedString, VecModel};

slint::include_modules!();

const LANES: usize = 12;
const CHAT_KEEP: usize = 200;

fn rt() -> &'static tokio::runtime::Runtime {
    static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RT.get_or_init(|| tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap())
}

/// Runs `f` on the UI thread with the app, if it still exists.
fn on_ui(f: impl FnOnce(&Rc<App>) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || APP.with(|a| {
        if let Some(app) = a.borrow().as_ref() {
            f(app);
        }
    }));
}

thread_local! {
    static APP: RefCell<Option<Rc<App>>> = const { RefCell::new(None) };
}

struct Room {
    site: Arc<dyn LiveSite>,
    detail: LiveRoomDetail,
    qualities: Vec<LivePlayQuality>,
    urls: Vec<String>,
    headers: Vec<(String, String)>,
}

struct App {
    ui: slint::Weak<PhoneApp>,
    android: slint::android::AndroidApp,
    sites: Vec<Arc<dyn LiveSite>>,
    // Home.
    cards: Rc<VecModel<Card>>,
    items: RefCell<Vec<LiveRoomItem>>,
    page: Cell<u32>,
    has_more: Cell<bool>,
    loading: Cell<bool>,
    home_gen: Arc<AtomicU64>,
    // Room.
    room: RefCell<Option<Room>>,
    room_gen: Arc<AtomicU64>,
    danmaku_task: RefCell<Option<tokio::task::JoinHandle<()>>>,
    dm: Rc<VecModel<Dm>>,
    chat: Rc<VecModel<Line>>,
    held: RefCell<VecDeque<Line>>,
    /// Per lane: when its last danmaku started and its estimated width.
    lanes: RefCell<Vec<(i32, f32)>>,
    player: Rc<RefCell<Option<Player>>>,
    pending: RefCell<Option<(String, Vec<(String, String)>)>>,
    toast_timer: slint::Timer,
}

#[unsafe(no_mangle)]
fn android_main(android: slint::android::AndroidApp) {
    android_logger::init_once(android_logger::Config::default().with_max_level(log::LevelFilter::Info).with_tag("neatlive"));
    std::panic::set_hook(Box::new(|info| log::error!("panic: {info}")));
    hand_vm_to_ffmpeg(&android);
    let cjk = use_system_cjk_font();
    slint::android::init(android.clone()).unwrap();

    let ui = PhoneApp::new().unwrap();
    if let Some(family) = cjk {
        ui.global::<Theme>().set_ui_font(family.into());
    }
    let sites = live_core::all_sites();
    let app = Rc::new(App {
        ui: ui.as_weak(),
        android,
        cards: Rc::new(VecModel::default()),
        items: RefCell::default(),
        page: Cell::new(0),
        has_more: Cell::new(true),
        loading: Cell::new(false),
        home_gen: Arc::default(),
        room: RefCell::default(),
        room_gen: Arc::default(),
        danmaku_task: RefCell::default(),
        dm: Rc::new(VecModel::default()),
        chat: Rc::new(VecModel::default()),
        held: RefCell::default(),
        lanes: RefCell::new(vec![(i32::MIN, 0.0); LANES]),
        player: Rc::default(),
        pending: RefCell::default(),
        toast_timer: slint::Timer::default(),
        sites,
    });
    APP.with(|a| *a.borrow_mut() = Some(app.clone()));

    let names: Vec<SharedString> = app.sites.iter().map(|s| short_name(s.id()).into()).collect();
    ui.set_sites(ModelRc::new(VecModel::from(names)));
    ui.set_cards(app.cards.clone().into());
    ui.set_danmaku(app.dm.clone().into());
    ui.set_chat(app.chat.clone().into());
    ui.set_home_status("正在加载…".into());

    let a = app.clone();
    ui.on_select_site(move |_| a.load_home(true));
    let a = app.clone();
    ui.on_refresh(move || a.load_home(true));
    let a = app.clone();
    ui.on_load_more(move || a.load_home(false));
    let a = app.clone();
    ui.on_open_room(move |i| a.open_room(i as usize));
    let a = app.clone();
    ui.on_leave_room(move || a.leave_room());
    let a = app.clone();
    ui.on_toggle_pause(move || a.toggle_pause());
    let a = app.clone();
    ui.on_reload(move || a.replay());
    let a = app.clone();
    ui.on_pick_quality(move |i| a.pick_quality(i as usize));
    let a = app.clone();
    ui.on_pick_line(move |i| a.pick_line(i as usize));
    let a = app.clone();
    ui.on_set_fullscreen(move |on| a.set_fullscreen(on));
    let a = app.clone();
    ui.on_clear_chat(move || {
        a.chat.clear();
        a.held.borrow_mut().clear();
    });
    let a = app.clone();
    ui.on_soon(move |what| a.toast(&format!("{what}还在做")));

    install_renderer(&ui, app.clone());

    // Drop danmaku that has scrolled off.
    let a = app.clone();
    let sweep = slint::Timer::default();
    sweep.start(slint::TimerMode::Repeated, Duration::from_secs(1), move || {
        let Some(ui) = a.ui.upgrade() else { return };
        let now = ui.get_now_ms();
        while a.dm.row_count() > 0 && now - a.dm.row_data(0).unwrap().start > 8500 {
            a.dm.remove(0);
        }
    });

    app.load_home(true);
    ui.run().unwrap();
}

impl App {
    fn site(&self) -> Arc<dyn LiveSite> {
        let i = self.ui.upgrade().map_or(0, |u| u.get_site()) as usize;
        self.sites[i.min(self.sites.len() - 1)].clone()
    }

    fn toast(&self, text: &str) {
        let Some(ui) = self.ui.upgrade() else { return };
        ui.set_toast(text.into());
        let w = self.ui.clone();
        self.toast_timer.start(slint::TimerMode::SingleShot, Duration::from_millis(1800), move || {
            if let Some(ui) = w.upgrade() {
                ui.set_toast("".into());
            }
        });
    }

    // ---------- Home ----------

    fn load_home(&self, reset: bool) {
        if reset {
            self.home_gen.fetch_add(1, Ordering::SeqCst);
            self.cards.clear();
            self.items.borrow_mut().clear();
            self.page.set(0);
            self.has_more.set(true);
            self.loading.set(false);
            if let Some(ui) = self.ui.upgrade() {
                ui.set_home_status("正在加载…".into());
            }
        }
        if self.loading.get() || !self.has_more.get() {
            return;
        }
        self.loading.set(true);
        let page = self.page.get() + 1;
        let site = self.site();
        let gen = self.home_gen.load(Ordering::SeqCst);
        rt().spawn(async move {
            let r = site.recommend_rooms(page).await;
            on_ui(move |app| {
                if app.home_gen.load(Ordering::SeqCst) != gen {
                    return;
                }
                app.loading.set(false);
                match r {
                    Ok(p) => {
                        app.page.set(page);
                        app.has_more.set(p.has_more && !p.items.is_empty());
                        app.add_cards(p.items, gen);
                    }
                    Err(e) => {
                        log::error!("recommend: {e:#}");
                        if let Some(ui) = app.ui.upgrade() {
                            ui.set_home_status("加载失败，点右上角刷新重试".into());
                        }
                    }
                }
            });
        });
    }

    fn add_cards(&self, items: Vec<LiveRoomItem>, gen: u64) {
        let mut have = self.items.borrow_mut();
        for it in items {
            // Pages overlap on some sites; skip rooms already shown.
            if have.iter().any(|h| h.room_id == it.room_id) {
                continue;
            }
            let idx = have.len();
            self.cards.push(Card {
                title: it.title.clone().into(),
                user_name: it.user_name.clone().into(),
                area: it.area.clone().into(),
                online: format_online(it.online).into(),
                initial: initial(&it.user_name).into(),
                tint: tint_for(&it.user_name),
                ..Default::default()
            });
            for (url, avatar) in [(it.cover.clone(), false), (it.avatar.clone(), true)] {
                if url.is_empty() {
                    continue;
                }
                let home_gen = self.home_gen.clone();
                rt().spawn(async move {
                    let Some(px) = images::load(&url, if avatar { 96 } else { 480 }).await else { return };
                    on_ui(move |app| {
                        if home_gen.load(Ordering::SeqCst) != gen || idx >= app.cards.row_count() {
                            return;
                        }
                        let mut c = app.cards.row_data(idx).unwrap();
                        let img = Image::from_rgba8(px);
                        if avatar {
                            c.avatar = img;
                            c.has_avatar = true;
                        } else {
                            c.cover = img;
                            c.has_cover = true;
                        }
                        app.cards.set_row_data(idx, c);
                    });
                });
            }
            have.push(it);
        }
        if have.is_empty() {
            if let Some(ui) = self.ui.upgrade() {
                ui.set_home_status("这里暂时没有直播".into());
            }
        }
    }

    // ---------- Room ----------

    fn open_room(&self, i: usize) {
        let Some(item) = self.items.borrow().get(i).cloned() else { return };
        let Some(ui) = self.ui.upgrade() else { return };
        let site = self.site();
        let gen = self.room_gen.fetch_add(1, Ordering::SeqCst) + 1;
        self.dm.clear();
        self.chat.clear();
        self.held.borrow_mut().clear();
        self.lanes.borrow_mut().fill((i32::MIN, 0.0));
        ui.set_room_title(item.title.clone().into());
        ui.set_room_user(item.user_name.clone().into());
        ui.set_room_initial(initial(&item.user_name).into());
        ui.set_room_tint(tint_for(&item.user_name));
        ui.set_room_has_avatar(false);
        ui.set_room_meta(meta(site.id(), &item.area, item.online).into());
        ui.set_room_intro("".into());
        ui.set_qualities(ModelRc::default());
        ui.set_quality(0);
        ui.set_line(0);
        ui.set_line_count(0);
        ui.set_playing(false);
        ui.set_paused(false);
        ui.set_chat_frozen(false);
        ui.set_room_tab(0);
        ui.set_menu(0);
        ui.set_chrome_shown(true);
        ui.set_status("正在打开直播间…".into());
        ui.set_page(1);
        // The screen stays on while a room is open.
        window_flags(&self.android, WindowManagerFlags::KEEP_SCREEN_ON, WindowManagerFlags::empty());

        let room_gen = self.room_gen.clone();
        let id = item.room_id.clone();
        rt().spawn(async move {
            let r: anyhow::Result<(LiveRoomDetail, Vec<LivePlayQuality>, live_core::LivePlayUrl)> = async {
                let d = site.room_detail(&id).await?;
                if !d.status {
                    anyhow::bail!("主播已下播");
                }
                let qs = site.play_qualities(&d).await?;
                let q = qs.first().ok_or_else(|| anyhow::anyhow!("没有可用的清晰度"))?;
                let p = site.play_urls(&d, q).await?;
                Ok((d, qs, p))
            }
            .await;
            if room_gen.load(Ordering::SeqCst) != gen {
                return;
            }
            let avatar = r.as_ref().ok().map(|(d, ..)| d.user_avatar.clone()).unwrap_or_default();
            on_ui(move |app| {
                if app.room_gen.load(Ordering::SeqCst) != gen {
                    return;
                }
                let Some(ui) = app.ui.upgrade() else { return };
                match r {
                    Ok((d, qs, p)) => {
                        ui.set_room_title(d.title.clone().into());
                        ui.set_room_user(d.user_name.clone().into());
                        ui.set_room_meta(
                            meta(site.id(), d.category_name.as_deref().unwrap_or(""), d.online).into(),
                        );
                        let intro = [d.introduction.trim(), d.notice.trim()].iter().filter(|s| !s.is_empty()).cloned().collect::<Vec<_>>().join("\n\n");
                        ui.set_room_intro(intro.into());
                        let names: Vec<SharedString> = qs.iter().map(|q| q.quality.clone().into()).collect();
                        ui.set_qualities(ModelRc::new(VecModel::from(names)));
                        ui.set_line_count(p.urls.len() as i32);
                        if let Some(n) = &p.notice {
                            app.toast(n);
                        }
                        let headers: Vec<(String, String)> = p.headers.into_iter().collect();
                        app.start_danmaku(&site, &d, gen);
                        *app.room.borrow_mut() = Some(Room { site, detail: d, qualities: qs, urls: p.urls, headers });
                        app.play_line(0);
                    }
                    Err(e) => {
                        log::error!("room: {e:#}");
                        ui.set_status(format!("{e:#}").into());
                    }
                }
            });
            if !avatar.is_empty() {
                if let Some(px) = images::load(&avatar, 132).await {
                    on_ui(move |app| {
                        if app.room_gen.load(Ordering::SeqCst) == gen {
                            if let Some(ui) = app.ui.upgrade() {
                                ui.set_room_avatar(Image::from_rgba8(px));
                                ui.set_room_has_avatar(true);
                            }
                        }
                    });
                }
            }
        });
    }

    fn start_danmaku(&self, site: &Arc<dyn LiveSite>, d: &LiveRoomDetail, gen: u64) {
        // The danmaku client starts its own tasks on our runtime.
        let _rt = rt().enter();
        let session = match site.danmaku(d) {
            Ok(s) => s,
            Err(e) => {
                log::error!("danmaku: {e:#}");
                self.push_line(Line { text: "弹幕连接失败".into(), system: true, ..Default::default() });
                return;
            }
        };
        let task = rt().spawn(async move {
            let mut session = session;
            while let Some(e) = session.rx.recv().await {
                on_ui(move |app| {
                    if app.room_gen.load(Ordering::SeqCst) == gen {
                        app.on_danmaku(e);
                    }
                });
            }
        });
        if let Some(old) = self.danmaku_task.borrow_mut().replace(task) {
            old.abort();
        }
    }

    fn on_danmaku(&self, e: DanmakuEvent) {
        let Some(ui) = self.ui.upgrade() else { return };
        match e {
            DanmakuEvent::Connected => {
                self.push_line(Line { text: "弹幕已连接".into(), system: true, ..Default::default() });
            }
            DanmakuEvent::Disconnected(_) => {
                self.push_line(Line { text: "弹幕断开，正在重连…".into(), system: true, ..Default::default() });
            }
            DanmakuEvent::Message(LiveMessage::Chat { user_name, message, color }) => {
                if ui.get_dm_on() {
                    // Same speed for every item, as in phone.slint: an item
                    // can only start in a lane once the last one there has
                    // fully entered the screen; with no free lane it is skipped.
                    let now = ui.get_now_ms();
                    let speed = (ui.get_video_w() + 300.0) / 8000.0;
                    let font = ui.get_dm_size();
                    let est = message.chars().map(|c| if c.is_ascii() { 0.55 } else { 1.0 }).sum::<f32>() * font;
                    let n = (ui.get_lanes().max(1) as usize).min(LANES);
                    let mut lanes = self.lanes.borrow_mut();
                    if let Some(lane) = (0..n).find(|&l| {
                        let (start, w) = lanes[l];
                        start == i32::MIN || (now - start) as f32 * speed > w + 24.0
                    }) {
                        lanes[lane] = (now, est);
                        self.dm.push(Dm {
                            text: message.clone().into(),
                            color: slint::Color::from_rgb_u8(color.0, color.1, color.2),
                            lane: lane as i32,
                            start: now,
                        });
                    }
                }
                let hue = name_hue(&user_name);
                self.push_line(Line { user: user_name.into(), text: message.into(), hue, system: false });
            }
            DanmakuEvent::Message(LiveMessage::Online(n)) => {
                if let Some(r) = self.room.borrow().as_ref() {
                    ui.set_room_meta(meta(r.site.id(), r.detail.category_name.as_deref().unwrap_or(""), n).into());
                }
            }
            DanmakuEvent::Message(_) => {}
        }
    }

    /// Adds a chat line; while scrolling is paused, lines wait and come in
    /// together once it resumes.
    fn push_line(&self, l: Line) {
        let frozen = self.ui.upgrade().is_some_and(|u| u.get_chat_frozen());
        let mut held = self.held.borrow_mut();
        held.push_back(l);
        while held.len() > CHAT_KEEP {
            held.pop_front();
        }
        if frozen {
            return;
        }
        for l in held.drain(..) {
            self.chat.push(l);
        }
        let extra = self.chat.row_count().saturating_sub(CHAT_KEEP);
        for _ in 0..extra {
            self.chat.remove(0);
        }
    }

    fn leave_room(&self) {
        self.room_gen.fetch_add(1, Ordering::SeqCst);
        if let Some(t) = self.danmaku_task.borrow_mut().take() {
            t.abort();
        }
        self.room.borrow_mut().take();
        self.pending.borrow_mut().take();
        if let Some(p) = self.player.borrow().as_ref() {
            let _ = p.stop();
        }
        self.dm.clear();
        self.chat.clear();
        if let Some(ui) = self.ui.upgrade() {
            ui.set_playing(false);
            ui.set_page(0);
        }
        self.set_fullscreen(false);
        window_flags(&self.android, WindowManagerFlags::empty(), WindowManagerFlags::KEEP_SCREEN_ON);
    }

    fn play_line(&self, i: usize) {
        let Some(ui) = self.ui.upgrade() else { return };
        let room = self.room.borrow();
        let Some(r) = room.as_ref() else { return };
        let Some(url) = r.urls.get(i).cloned() else {
            ui.set_status("没有播放地址".into());
            return;
        };
        ui.set_line(i as i32);
        ui.set_paused(false);
        if !ui.get_playing() {
            ui.set_status("正在缓冲…".into());
        }
        match self.player.borrow().as_ref() {
            Some(p) => {
                if let Err(e) = p.load(&url, &r.headers, 1) {
                    ui.set_status(format!("播放失败：{e:#}").into());
                }
            }
            None => *self.pending.borrow_mut() = Some((url, r.headers.clone())),
        }
        ui.window().request_redraw();
    }

    fn replay(&self) {
        let line = self.ui.upgrade().map_or(0, |u| u.get_line()) as usize;
        self.play_line(line);
    }

    fn toggle_pause(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let paused = !ui.get_paused();
        ui.set_paused(paused);
        if let Some(p) = self.player.borrow().as_ref() {
            let _ = p.set_pause(paused);
        }
    }

    fn pick_quality(&self, i: usize) {
        let Some(ui) = self.ui.upgrade() else { return };
        let (site, detail, q) = {
            let room = self.room.borrow();
            let Some(r) = room.as_ref() else { return };
            let Some(q) = r.qualities.get(i).cloned() else { return };
            (r.site.clone(), r.detail.clone(), q)
        };
        ui.set_quality(i as i32);
        let gen = self.room_gen.load(Ordering::SeqCst);
        rt().spawn(async move {
            let r = site.play_urls(&detail, &q).await;
            on_ui(move |app| {
                if app.room_gen.load(Ordering::SeqCst) != gen {
                    return;
                }
                match r {
                    Ok(p) => {
                        if let Some(n) = &p.notice {
                            app.toast(n);
                        }
                        if let Some(ui) = app.ui.upgrade() {
                            ui.set_line_count(p.urls.len() as i32);
                        }
                        if let Some(room) = app.room.borrow_mut().as_mut() {
                            room.urls = p.urls;
                            room.headers = p.headers.into_iter().collect();
                        }
                        app.play_line(0);
                    }
                    Err(e) => app.toast(&format!("切换清晰度失败：{e:#}")),
                }
            });
        });
    }

    fn pick_line(&self, i: usize) {
        self.play_line(i);
    }

    fn set_fullscreen(&self, on: bool) {
        if let Some(ui) = self.ui.upgrade() {
            ui.set_chrome_shown(true);
            if !on {
                ui.set_menu(0);
            }
        }
        set_orientation(&self.android, if on { ORIENTATION_SENSOR_LANDSCAPE } else { ORIENTATION_PORTRAIT });
        // Fullscreen hides the status bar; the window flag is applied by the
        // platform on its own thread.
        let full = WindowManagerFlags::FULLSCREEN;
        if on {
            window_flags(&self.android, full, WindowManagerFlags::empty());
        } else {
            window_flags(&self.android, WindowManagerFlags::empty(), full);
        }
    }
}

/// Window flags are set from another thread: android-activity holds
/// a lock while it delivers input, and setting them inside a tap handler
/// would wait on that same lock forever. Elsewhere it waits its turn.
fn window_flags(app: &slint::android::AndroidApp, add: WindowManagerFlags, remove: WindowManagerFlags) {
    let app = app.clone();
    std::thread::spawn(move || app.set_window_flags(add, remove));
}

// ActivityInfo.SCREEN_ORIENTATION_*.
const ORIENTATION_PORTRAIT: i32 = 1;
const ORIENTATION_SENSOR_LANDSCAPE: i32 = 6;

fn set_orientation(app: &slint::android::AndroidApp, o: i32) {
    let r: jni::errors::Result<()> = (|| {
        let vm = unsafe { jni::JavaVM::from_raw(app.vm_as_ptr() as *mut jni::sys::JavaVM)? };
        let mut env = vm.attach_current_thread_permanently()?;
        let activity = unsafe { jni::objects::JObject::from_raw(app.activity_as_ptr() as jni::sys::jobject) };
        env.call_method(&activity, "setRequestedOrientation", "(I)V", &[o.into()])?;
        Ok(())
    })();
    if let Err(e) = r {
        log::error!("setRequestedOrientation: {e}");
    }
}

/// Some phones' default fallback for Chinese is a font without simplified
/// characters (鱼, 区, 页 come out as boxes). Make the system's Simplified
/// Chinese font Slint's default and return its family name.
fn use_system_cjk_font() -> Option<&'static str> {
    const FONTS: [(&str, &str); 4] = [
        ("/system/fonts/NotoSansCJK-Regular.ttc", "Noto Sans CJK SC"),
        ("/system/fonts/NotoSansSC-Regular.otf", "Noto Sans SC"),
        ("/system/fonts/NotoSansHans-Regular.otf", "Noto Sans Hans"),
        ("/system/fonts/DroidSansFallbackFull.ttf", "Droid Sans Fallback"),
    ];
    let (path, family) = FONTS.into_iter().find(|(p, _)| std::path::Path::new(p).exists())?;
    // Read by Slint's font setup during init.
    unsafe { std::env::set_var("SLINT_DEFAULT_FONT", path) };
    log::info!("default font: {family}");
    Some(family)
}

/// FFmpeg's MediaCodec decoders call into Java, so it needs the app's VM
/// before the first player is made. libmpv.so exports this one FFmpeg call.
fn hand_vm_to_ffmpeg(app: &slint::android::AndroidApp) {
    unsafe {
        let Ok(lib) = libloading::Library::new("libmpv.so") else {
            log::error!("libmpv.so not found");
            return;
        };
        type SetVm = unsafe extern "C" fn(*mut std::ffi::c_void, *mut std::ffi::c_void) -> i32;
        match lib.get::<SetVm>(b"av_jni_set_java_vm\0") {
            Ok(f) => log::info!("av_jni_set_java_vm -> {}", f(app.vm_as_ptr(), std::ptr::null_mut())),
            Err(e) => log::error!("av_jni_set_java_vm missing: {e}"),
        }
        // Keep libmpv loaded for the life of the process.
        std::mem::forget(lib);
    }
}

fn install_renderer(ui: &PhoneApp, app: Rc<App>) {
    let weak = ui.as_weak();
    ui.window()
        .set_rendering_notifier(move |state, api| match state {
            slint::RenderingState::BeforeRendering => {
                let Some(ui) = weak.upgrade() else { return };
                if app.player.borrow().is_none() {
                    let slint::GraphicsAPI::NativeOpenGL { get_proc_address } = api else {
                        ui.set_status("渲染接口不是 OpenGL，无法播放".into());
                        return;
                    };
                    match Player::new(get_proc_address) {
                        Ok(p) => {
                            let w = weak.clone();
                            p.set_redraw_callback(move || {
                                let _ = w.upgrade_in_event_loop(|ui| {
                                    ui.window().request_redraw();
                                    APP.with(|a| {
                                        if let Some(app) = a.borrow().as_ref() {
                                            app.player_events(&ui);
                                        }
                                    });
                                });
                            });
                            let _ = p.set_property(c"hwdec", "mediacodec,mediacodec-copy");
                            if let Some((url, headers)) = app.pending.borrow_mut().take() {
                                if let Err(e) = p.load(&url, &headers, 1) {
                                    ui.set_status(format!("播放失败：{e:#}").into());
                                }
                            }
                            *app.player.borrow_mut() = Some(p);
                        }
                        Err(e) => {
                            log::error!("mpv: {e:#}");
                            ui.set_status(format!("播放器启动失败：{e:#}").into());
                            return;
                        }
                    }
                }
                if ui.get_page() != 1 {
                    return;
                }
                let sf = ui.window().scale_factor();
                let size = ui.window().size();
                let x = (ui.get_video_x() * sf).round() as i32;
                let y = (ui.get_video_y() * sf).round() as i32;
                let w = (ui.get_video_w() * sf).round() as i32;
                let h = (ui.get_video_h() * sf).round() as i32;
                if let Some(p) = app.player.borrow().as_ref() {
                    if w > 0 && h > 0 {
                        if let Err(e) = p.render_into(x, y, w, h, size.height as i32) {
                            log::error!("render: {e:#}");
                        }
                    }
                }
            }
            slint::RenderingState::RenderingTeardown => {
                app.player.borrow_mut().take();
            }
            _ => {}
        })
        .unwrap();
}

impl App {
    fn player_events(&self, ui: &PhoneApp) {
        let events: Vec<Event> = self
            .player
            .borrow()
            .as_ref()
            .map(|p| std::iter::from_fn(|| p.try_recv()).map(|(_, e)| e).collect())
            .unwrap_or_default();
        for e in events {
            match e {
                Event::PlaybackStarted => {
                    if ui.get_page() == 1 {
                        ui.set_playing(true);
                    }
                }
                Event::VideoSize { width, height } => {
                    let hw = self.player.borrow().as_ref().and_then(|p| p.get_string(c"hwdec-current")).unwrap_or_default();
                    log::info!("video {width}x{height} hwdec-current={hw}");
                }
                Event::Error(s) => {
                    log::error!("player: {s}");
                    if ui.get_page() == 1 {
                        ui.set_playing(false);
                        ui.set_status(format!("播放出错：{s}").into());
                    }
                }
                Event::EndOfFile => {
                    if ui.get_page() == 1 {
                        ui.set_playing(false);
                        ui.set_status("直播已结束或连接中断，点刷新重试".into());
                    }
                }
                _ => {}
            }
        }
    }
}

// ---------- Formatting, as on the desktop ----------

fn short_name(id: &str) -> &'static str {
    match id {
        "huya" => "虎牙",
        "douyu" => "斗鱼",
        "bilibili" => "B站",
        "douyin" => "抖音",
        "kuaishou" => "快手",
        _ => "其他",
    }
}

fn meta(site: &str, area: &str, online: i64) -> String {
    let mut parts = vec![short_name(site).to_string()];
    if !area.is_empty() {
        parts.push(area.to_string());
    }
    let o = format_online(online);
    if !o.is_empty() {
        parts.push(format!("{o} 人气"));
    }
    parts.join(" · ")
}

const TINTS: [u32; 8] = [0xE2A27E, 0x97B6D6, 0xB9ABDD, 0xA4CCB0, 0xDFC27A, 0xDE9CA4, 0x8FC5C8, 0xC9B597];

fn tint_for(key: &str) -> slint::Color {
    let h = key.bytes().fold(0u32, |a, b| a.wrapping_mul(31).wrapping_add(b as u32));
    let c = TINTS[(h as usize) % TINTS.len()];
    slint::Color::from_rgb_u8((c >> 16) as u8, (c >> 8) as u8, c as u8)
}

fn initial(name: &str) -> String {
    name.chars().next().map(|c| c.to_uppercase().collect()).unwrap_or_default()
}

/// Which of the six chat name colours a user gets (stable per name). FNV-1a:
/// a plain ×31 hash taken mod 6 gives most Chinese names the same colour.
fn name_hue(name: &str) -> i32 {
    let h = name.bytes().fold(0x811C_9DC5u32, |a, b| (a ^ b as u32).wrapping_mul(0x0100_0193));
    ((h as u64 * 6) >> 32) as i32
}

fn format_online(n: i64) -> String {
    let trim = |s: String| s.strip_suffix(".0").map(str::to_owned).unwrap_or(s);
    match n {
        n if n >= 100_000_000 => trim(format!("{:.1}", n as f64 / 1e8)) + "亿",
        n if n >= 10_000 => trim(format!("{:.1}", n as f64 / 1e4)) + "万",
        n if n > 0 => n.to_string(),
        _ => String::new(),
    }
}
