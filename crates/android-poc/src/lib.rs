//! NeatLive on Android phones: home (recommended rooms per platform), the
//! room in portrait, and the room in landscape fullscreen. The screens come
//! from ui/phone.slint, which reuses the desktop's theme and components.
//!
//! Build: cargo apk build -p neat-live-android --release --target aarch64-linux-android
//! (needs ANDROID_HOME, ANDROID_NDK_ROOT and libmpv.so from
//! tools/build-libmpv-android.sh in third_party/mpv-android).
#![cfg(target_os = "android")]

mod java;

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use live_core::{
    DanmakuEvent, LiveAnchorItem, LiveCategory, LiveMessage, LivePlayQuality, LiveRoomDetail, LiveRoomItem, LiveSite,
    LiveSubCategory, LiveSuperChat, PageResult,
};
use mpv_player::{Event, Player};
use neat_shared::fmt::{format_online, merge_key, name_hue, short_name, tint_for};
use neat_shared::sync;
use neat_shared::images;
use neat_shared::lines::preferred_quality;
use neat_shared::shield::Shield;
use neat_shared::store::{now_secs, Follow, HistoryEntry, Store};
use slint::android::android_activity::WindowManagerFlags;
use slint::{ComponentHandle, Image, Model, ModelRc, SharedString, VecModel};

slint::include_modules!();

const LANES: usize = 32;
/// Same words within this long from other people join one chat line.
const MERGE_MS: i64 = 10_000;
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

// The three lists of rooms: home, the open area, search results.
const HOME: usize = 0;
const AREA: usize = 1;
const SEARCH: usize = 2;

/// What a feed lists.
#[derive(Clone)]
enum Source {
    Recommend,
    Area(LiveSubCategory),
    Rooms(String),
    Anchors(String),
}

enum Fetched {
    Rooms(PageResult<LiveRoomItem>),
    Anchors(PageResult<LiveAnchorItem>),
}

/// A list of rooms (or, for a streamer search, anchors) loaded a page at a time.
struct Feed {
    cards: Rc<VecModel<Card>>,
    items: RefCell<Vec<LiveRoomItem>>,
    rows: Rc<VecModel<Entry>>,
    anchors: RefCell<Vec<LiveAnchorItem>>,
    site: RefCell<Option<Arc<dyn LiveSite>>>,
    source: RefCell<Source>,
    page: Cell<u32>,
    has_more: Cell<bool>,
    loading: Cell<bool>,
    gen: Arc<AtomicU64>,
}

impl Feed {
    fn new() -> Self {
        Self {
            cards: Rc::new(VecModel::default()),
            items: RefCell::default(),
            rows: Rc::new(VecModel::default()),
            anchors: RefCell::default(),
            site: RefCell::default(),
            source: RefCell::new(Source::Recommend),
            page: Cell::new(0),
            has_more: Cell::new(false),
            loading: Cell::new(false),
            gen: Arc::default(),
        }
    }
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
    feeds: [Feed; 3],
    // 分类: each platform's groups, asked once.
    cats: RefCell<HashMap<String, Vec<LiveCategory>>>,
    cat_gen: Arc<AtomicU64>,
    subs: Rc<VecModel<AreaTile>>,
    pics_gen: Arc<AtomicU64>,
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
    // Saved data.
    store: RefCell<Store>,
    /// The open room: its site id and what we knew when opening it.
    current: RefCell<Option<(String, LiveRoomItem)>>,
    follow_rows: Rc<VecModel<Entry>>,
    /// The follows in the order shown (live first).
    follow_order: RefCell<Vec<Follow>>,
    /// Per (site, room): live or not, and the current title.
    follow_state: RefCell<HashMap<(String, String), (bool, String)>>,
    follows_gen: Arc<AtomicU64>,
    history_rows: Rc<VecModel<Entry>>,
    rows_gen: Arc<AtomicU64>,
    shield: RefCell<Shield>,
    /// Reconnect attempts since the stream last played.
    retries: Cell<u32>,
    retry_timer: slint::Timer,
    /// The window is gone (app in the background, not in a small window).
    hidden: Cell<bool>,
    events_timer: slint::Timer,
    // 扫码登录 (Bilibili and Douyu).
    qr_timer: slint::Timer,
    qr_gen: Cell<u64>,
    qr_site: Cell<&'static str>,
    qr_key: RefCell<String>,
    qr_text: RefCell<String>,
    qr_polling: Cell<bool>,
    // Douyin and Kuaishou: their QR login runs inside their page, loaded hidden.
    qr_from_page: Cell<bool>,
    /// Where the QR page goes back to: 我的 (0) or the account page (6).
    qr_return: Cell<i32>,
    /// How the login under way is done: "qr" or "web".
    login_via: Cell<&'static str>,
    /// Per account row: its check state (as acc-state) and when it was last checked.
    acc: RefCell<[(i32, i64); 4]>,
    /// The account page's row, if open.
    acc_row: Cell<usize>,
    acc_face_gen: Cell<u64>,
    douyu_qr: Arc<tokio::sync::Mutex<Option<live_core::sites::douyu::login::QrSession>>>,
    // 醒目留言: shown cards and, per card, its id and time span (ms).
    scs: Rc<VecModel<Sc>>,
    sc_times: RefCell<Vec<(String, i64, i64)>>,
    /// Chat merging: per merge key, when it was first said and by whom.
    said: RefCell<HashMap<String, (i64, HashSet<String>)>>,
    /// The follow a long press opened the group sheet for (site, room).
    held_follow: RefCell<Option<(String, String)>>,
    // 局域网同步.
    lan: RefCell<Option<Arc<sync::Lan>>>,
    lan_devices: Rc<VecModel<SyncDevice>>,
    sync_stage: RefCell<Option<(sync::Kind, bool, Vec<serde_json::Value>)>>,
    sync_waiting: RefCell<VecDeque<Offer>>,
    // 更多: how the picture fills its box, a frame to read back at the next
    // draw, and when the sleep timer stops playback.
    fit: Cell<mpv_player::Fit>,
    capture_wanted: Cell<bool>,
    // The video's rectangle last told to the picture-in-picture window.
    pip_rect: Cell<(i32, i32, i32, i32)>,
    sleep_at: Cell<Option<std::time::Instant>>,
    sleep_timer: slint::Timer,
}

/// A finished transfer waiting for 导入 or 忽略.
struct Offer {
    from: String,
    kind: sync::Kind,
    items: Vec<serde_json::Value>,
    overwrite: bool,
}

/// Saves a frame to the phone's pictures and says how it went.
fn save_shot(frame: mpv_player::Frame) {
    let millis = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis());
    let ok = java::save_frame(&frame.rgba, frame.width, frame.height, &format!("NeatLive_{millis}.jpg"));
    on_ui(move |app| app.toast(if ok { "已保存到相册" } else { "截图保存失败" }));
}

#[unsafe(no_mangle)]
fn android_main(android: slint::android::AndroidApp) {
    android_logger::init_once(android_logger::Config::default().with_max_level(log::LevelFilter::Info).with_tag("neatlive"));
    std::panic::set_hook(Box::new(|info| log::error!("panic: {info}")));
    hand_vm_to_ffmpeg(&android);
    // Before the store loads: it decrypts saved logins with the Keystore.
    java::init(&android);
    let cjk = use_system_cjk_font();
    if let Some(dir) = android.internal_data_path() {
        match system_ca_bundle(&dir) {
            Some(path) => {
                let _ = CA_FILE.set(path);
            }
            None => log::error!("no system CA certificates found; HTTPS streams will fail"),
        }
    }
    slint::android::init(android.clone()).unwrap();

    let ui = PhoneApp::new().unwrap();
    if let Some(family) = cjk {
        ui.global::<Theme>().set_ui_font(family.into());
    }
    let sites = live_core::all_sites();
    let data_dir = android.internal_data_path();
    let app = Rc::new(App {
        ui: ui.as_weak(),
        android,
        feeds: [Feed::new(), Feed::new(), Feed::new()],
        cats: RefCell::default(),
        cat_gen: Arc::default(),
        subs: Rc::new(VecModel::default()),
        pics_gen: Arc::default(),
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
        store: RefCell::new(match data_dir {
            Some(dir) => Store::load_in(&dir),
            None => Store::in_memory(),
        }),
        current: RefCell::default(),
        follow_rows: Rc::new(VecModel::default()),
        follow_order: RefCell::default(),
        follow_state: RefCell::default(),
        follows_gen: Arc::default(),
        history_rows: Rc::new(VecModel::default()),
        rows_gen: Arc::default(),
        shield: RefCell::default(),
        retries: Cell::new(0),
        retry_timer: slint::Timer::default(),
        hidden: Cell::new(false),
        events_timer: slint::Timer::default(),
        qr_timer: slint::Timer::default(),
        qr_gen: Cell::new(0),
        qr_site: Cell::new("bilibili"),
        qr_key: RefCell::default(),
        qr_text: RefCell::default(),
        qr_polling: Cell::new(false),
        qr_from_page: Cell::new(false),
        qr_return: Cell::new(0),
        login_via: Cell::new("qr"),
        acc: RefCell::new([(0, 0); 4]),
        acc_row: Cell::new(0),
        acc_face_gen: Cell::new(0),
        douyu_qr: Arc::default(),
        scs: Rc::new(VecModel::default()),
        sc_times: RefCell::default(),
        said: RefCell::default(),
        held_follow: RefCell::default(),
        lan: RefCell::default(),
        lan_devices: Rc::new(VecModel::default()),
        sync_stage: RefCell::default(),
        sync_waiting: RefCell::default(),
        fit: Cell::default(),
        capture_wanted: Cell::new(false),
        pip_rect: Cell::new((0, 0, 0, 0)),
        sleep_at: Cell::new(None),
        sleep_timer: slint::Timer::default(),
        sites,
    });
    APP.with(|a| *a.borrow_mut() = Some(app.clone()));

    let names: Vec<SharedString> = app.sites.iter().map(|s| short_name(s.id()).into()).collect();
    ui.set_sites(ModelRc::new(VecModel::from(names)));
    ui.set_cards(app.feeds[HOME].cards.clone().into());
    ui.set_area_cards(app.feeds[AREA].cards.clone().into());
    ui.set_search_cards(app.feeds[SEARCH].cards.clone().into());
    ui.set_search_rows(app.feeds[SEARCH].rows.clone().into());
    ui.set_subs(app.subs.clone().into());
    ui.set_danmaku(app.dm.clone().into());
    ui.set_chat(app.chat.clone().into());
    ui.set_home_status("正在加载…".into());
    ui.set_follows(app.follow_rows.clone().into());
    ui.set_history(app.history_rows.clone().into());
    ui.set_version(env!("CARGO_PKG_VERSION").into());
    if let Some(name) = java::device_name() {
        sync::set_device_name(name);
    }
    ui.set_super_chats(app.scs.clone().into());
    ui.set_lan_devices(app.lan_devices.clone().into());
    app.show_settings();
    app.restore_accounts();
    let a = app.clone();
    ui.on_dm_changed(move || a.save_dm_settings());
    ui.on_gesture_begin(|bright| if bright { java::brightness() } else { java::volume() });
    ui.on_gesture_set(|bright, v| if bright { java::set_brightness(v) } else { java::set_volume(v) });
    let a = app.clone();
    ui.on_pick_follow_group(move |_| a.rebuild_follows());
    let a = app.clone();
    ui.on_follow_menu(move |i| a.follow_menu(i as usize));
    let a = app.clone();
    ui.on_move_follow(move |t| a.move_follow(t));
    let a = app.clone();
    ui.on_add_group(move |name| a.add_group(name.trim()));
    let a = app.clone();
    ui.on_unfollow_held(move || a.unfollow_held());
    let a = app.clone();
    ui.on_set_lan(move |on| a.set_lan(on));
    let a = app.clone();
    ui.on_lan_rescan(move || a.lan_rescan());
    let a = app.clone();
    ui.on_lan_send(move |addr| a.lan_send(addr.to_string()));
    let a = app.clone();
    ui.on_answer_offer(move |yes| a.answer_offer(yes));
    let a = app.clone();
    ui.on_set_shield_on(move |on| a.set_setting(|s| s.shield_on = on));
    let a = app.clone();
    ui.on_add_shield(move |users, text| a.edit_shield(users, Some(text.to_string()), None));
    let a = app.clone();
    ui.on_remove_shield(move |users, i| a.edit_shield(users, None, Some(i as usize)));
    let a = app.clone();
    ui.on_set_quality_pref(move |i| a.set_setting(|s| s.quality_pref = i));
    let a = app.clone();
    ui.on_set_hwdec(move |on| {
        a.set_setting(|s| s.hwdec = on);
        HWDEC.store(on, Ordering::Relaxed);
        if let Some(p) = a.player.borrow().as_ref() {
            let _ = p.set_property(c"hwdec", if on { "auto-safe" } else { "no" });
        }
    });
    neat_shared::store::set_reporter(|msg| on_ui(move |app| app.toast(&msg)));

    let a = app.clone();
    ui.on_select_site(move |_| a.load_home());
    let a = app.clone();
    ui.on_refresh(move || a.load_home());
    let a = app.clone();
    ui.on_load_more(move || a.load_more(HOME));
    let a = app.clone();
    ui.on_open_room(move |i| a.open_card(HOME, i as usize));
    let a = app.clone();
    ui.on_cat_select_site(move |_| a.show_categories());
    let a = app.clone();
    ui.on_select_group(move |_| a.show_subs());
    let a = app.clone();
    ui.on_open_area(move |i| a.open_area(i as usize));
    let a = app.clone();
    ui.on_area_more(move || a.load_more(AREA));
    let a = app.clone();
    ui.on_area_refresh(move || a.restart_feed(AREA));
    let a = app.clone();
    ui.on_open_area_room(move |i| a.open_card(AREA, i as usize));
    let a = app.clone();
    ui.on_do_search(move || a.search());
    let a = app.clone();
    ui.on_search_more(move || a.load_more(SEARCH));
    let a = app.clone();
    ui.on_search_verify_open(move || a.search_verify());
    ui.on_open_link(|i| {
        java::open_url(match i {
            0 => "https://github.com/Trovoy/NeatLive",
            _ => "https://github.com/Trovoy/NeatLive/blob/main/THIRD_PARTY_NOTICES.md",
        })
    });
    let a = app.clone();
    ui.on_search_login_open(move || {
        a.qr_return.set(2);
        a.qr_open("douyin");
    });
    let a = app.clone();
    ui.on_open_search_room(move |i| a.open_card(SEARCH, i as usize));
    let a = app.clone();
    ui.on_open_search_anchor(move |i| a.open_search_anchor(i as usize));
    let a = app.clone();
    ui.on_follow_search_anchor(move |i| a.follow_search_anchor(i as usize));
    let a = app.clone();
    ui.on_leave_room(move || a.leave_room());
    let a = app.clone();
    ui.on_toggle_pause(move || a.toggle_pause());
    let a = app.clone();
    ui.on_screenshot(move || a.screenshot());
    let a = app.clone();
    ui.on_set_sleep(move |minutes| a.set_sleep(minutes));
    let a = app.clone();
    ui.on_set_ratio(move |i| a.set_ratio(i));
    let a = app.clone();
    ui.on_reload(move || {
        a.stop_retry();
        a.replay();
    });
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
    ui.on_toggle_follow(move || a.toggle_follow());
    let a = app.clone();
    ui.on_open_follow(move |i| a.open_follow(i as usize));
    let a = app.clone();
    ui.on_open_history(move |i| a.open_history(i as usize));
    let a = app.clone();
    ui.on_refresh_follows(move || a.refresh_follow_status());
    let a = app.clone();
    ui.on_clear_history(move || {
        a.store.borrow_mut().clear_history();
        a.rebuild_history();
        a.toast("观看记录已清空");
    });
    let a = app.clone();
    ui.on_nav_changed(move |n| match n {
        1 => {
            a.rebuild_follows();
            a.refresh_follow_status();
        }
        2 => {
            if a.ui.upgrade().is_some_and(|u| u.get_groups().row_count() == 0) {
                a.show_categories();
            }
        }
        3 => a.rebuild_history(),
        _ => {}
    });
    let a = app.clone();
    ui.on_account(move |i| a.account_tapped(i as usize));
    let a = app.clone();
    ui.on_qr_refresh(move || a.qr_start());
    let a = app.clone();
    ui.on_qr_close(move || a.qr_close());
    let a = app.clone();
    ui.on_qr_save(move || a.qr_save());
    let a = app.clone();
    ui.on_qr_web(move || a.qr_web());
    let a = app.clone();
    ui.on_logout(move |i| a.logout(i as usize));
    let a = app.clone();
    ui.on_acc_check(move || a.check_accounts(Some(a.acc_row.get()), true));
    let a = app.clone();
    ui.on_acc_relogin(move || {
        a.qr_return.set(6);
        a.qr_open(ACCOUNT_SITES[a.acc_row.get()]);
    });
    let a = app.clone();
    ui.on_acc_logout(move || {
        if let Some(ui) = a.ui.upgrade() {
            ui.set_logout_site(a.acc_row.get() as i32);
            ui.set_sheet(4);
        }
    });
    let a = app.clone();
    ui.on_set_pip(move |on| {
        a.set_setting(|s| s.pip = on);
        java::set_pip_wanted(on && a.room.borrow().is_some());
    });
    let a = app.clone();
    ui.on_soon(move |what| a.toast(&format!("{what}还在做")));

    install_renderer(&ui, app.clone());
    let a = app.clone();
    app.events_timer.start(slint::TimerMode::Repeated, Duration::from_millis(250), move || {
        while let Some(e) = java::take_event() {
            a.java_event(e);
        }
    });

    // Drop danmaku that has scrolled off.
    let a = app.clone();
    let sweep = slint::Timer::default();
    sweep.start(slint::TimerMode::Repeated, Duration::from_secs(1), move || {
        let Some(ui) = a.ui.upgrade() else { return };
        let now = ui.get_now_ms();
        let gone = ui.get_dm_duration() + 500;
        while a.dm.row_count() > 0 && now - a.dm.row_data(0).unwrap().start > gone {
            a.dm.remove(0);
        }
        a.tick_super_chats();
    });

    app.load_home();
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

    // ---------- Feeds: home, an area, search ----------

    fn load_home(&self) {
        self.start_feed(HOME, self.site(), Source::Recommend, "正在加载…");
    }

    fn set_feed_status(&self, k: usize, text: &str) {
        let Some(ui) = self.ui.upgrade() else { return };
        match k {
            HOME => ui.set_home_status(text.into()),
            AREA => ui.set_area_status(text.into()),
            _ => ui.set_search_status(text.into()),
        }
    }

    /// Starts a feed over: which site, what to list.
    fn start_feed(&self, k: usize, site: Arc<dyn LiveSite>, source: Source, status: &str) {
        let f = &self.feeds[k];
        f.gen.fetch_add(1, Ordering::SeqCst);
        f.cards.clear();
        f.rows.clear();
        f.items.borrow_mut().clear();
        f.anchors.borrow_mut().clear();
        f.page.set(0);
        f.has_more.set(true);
        f.loading.set(false);
        *f.site.borrow_mut() = Some(site);
        *f.source.borrow_mut() = source;
        if let Some(ui) = self.ui.upgrade() {
            match k {
                HOME => ui.set_home_epoch(ui.get_home_epoch() + 1),
                AREA => ui.set_area_epoch(ui.get_area_epoch() + 1),
                _ => {
                    ui.set_search_epoch(ui.get_search_epoch() + 1);
                    ui.set_search_count("".into());
                }
            }
        }
        self.set_feed_status(k, status);
        self.load_more(k);
    }

    /// The same list again, from its first page.
    fn restart_feed(&self, k: usize) {
        let f = &self.feeds[k];
        let Some(site) = f.site.borrow().clone() else { return };
        let source = f.source.borrow().clone();
        self.start_feed(k, site, source, "正在加载…");
    }

    fn load_more(&self, k: usize) {
        let f = &self.feeds[k];
        if f.loading.get() || !f.has_more.get() {
            return;
        }
        let Some(site) = f.site.borrow().clone() else { return };
        f.loading.set(true);
        let page = f.page.get() + 1;
        let source = f.source.borrow().clone();
        let gen = f.gen.load(Ordering::SeqCst);
        rt().spawn(async move {
            let r = match &source {
                Source::Recommend => site.recommend_rooms(page).await.map(Fetched::Rooms),
                Source::Area(sub) => site.category_rooms(sub, page).await.map(Fetched::Rooms),
                Source::Rooms(q) => site.search_rooms(q, page).await.map(Fetched::Rooms),
                Source::Anchors(q) => site.search_anchors(q, page).await.map(Fetched::Anchors),
            };
            on_ui(move |app| {
                let f = &app.feeds[k];
                if f.gen.load(Ordering::SeqCst) != gen {
                    return;
                }
                f.loading.set(false);
                match r {
                    Ok(Fetched::Rooms(p)) => {
                        f.page.set(page);
                        f.has_more.set(p.has_more && !p.items.is_empty());
                        app.add_cards(k, p.items, gen);
                    }
                    Ok(Fetched::Anchors(p)) => {
                        f.page.set(page);
                        f.has_more.set(p.has_more && !p.items.is_empty());
                        app.add_anchors(p.items, gen);
                    }
                    Err(e) => {
                        log::error!("feed {k} page {page}: {e:#}");
                        if page == 1 && k == SEARCH && e.is::<live_core::sites::douyin::NeedsVerify>() {
                            if let Some(ui) = app.ui.upgrade() {
                                ui.set_search_verify(true);
                            }
                        }
                        if page == 1 && k == SEARCH && e.is::<live_core::sites::douyin::NeedsLogin>() {
                            if let Some(ui) = app.ui.upgrade() {
                                ui.set_search_login(true);
                            }
                        }
                        if page == 1 {
                            // A site's own reason (in Chinese: login needed, a
                            // captcha) says more than the generic line.
                            let own = e.to_string();
                            let text = match k {
                                HOME | AREA => "加载失败，点右上角刷新重试",
                                _ if !own.is_ascii() => own.as_str(),
                                _ => "搜索失败，换个关键词或稍后再试",
                            };
                            app.set_feed_status(k, text);
                        }
                    }
                }
                if k == SEARCH {
                    app.show_search_count();
                }
            });
        });
    }

    fn add_cards(&self, k: usize, items: Vec<LiveRoomItem>, gen: u64) {
        let f = &self.feeds[k];
        let mut have = f.items.borrow_mut();
        for it in items {
            // Pages overlap on some sites; skip rooms already shown.
            if have.iter().any(|h| h.room_id == it.room_id) {
                continue;
            }
            let idx = have.len();
            f.cards.push(Card {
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
                rt().spawn(async move {
                    let Some(px) = images::load(&url, if avatar { 96 } else { 480 }).await else { return };
                    on_ui(move |app| {
                        let f = &app.feeds[k];
                        if f.gen.load(Ordering::SeqCst) != gen || idx >= f.cards.row_count() {
                            return;
                        }
                        let mut c = f.cards.row_data(idx).unwrap();
                        let img = Image::from_rgba8(px);
                        if avatar {
                            c.avatar = img;
                            c.has_avatar = true;
                        } else {
                            c.cover = img;
                            c.has_cover = true;
                        }
                        f.cards.set_row_data(idx, c);
                    });
                });
            }
            have.push(it);
        }
        if have.is_empty() {
            self.set_feed_status(
                k,
                match k {
                    HOME => "这里暂时没有直播",
                    AREA => "这个分区现在没有人在播",
                    _ => "没有找到相关的直播间",
                },
            );
        }
    }

    fn add_anchors(&self, list: Vec<LiveAnchorItem>, gen: u64) {
        let f = &self.feeds[SEARCH];
        let site_id = f.site.borrow().as_ref().map(|s| s.id().to_string()).unwrap_or_default();
        let site = short_name(&site_id);
        let mut have = f.anchors.borrow_mut();
        for a in list {
            if have.iter().any(|h| h.room_id == a.room_id) {
                continue;
            }
            let idx = have.len();
            f.rows.push(Entry {
                title: a.user_name.clone().into(),
                sub: format!("{site} · 房间号 {}", a.room_id).into(),
                initial: initial(&a.user_name).into(),
                tint: tint_for(&a.user_name),
                live: if a.live_status { 1 } else { 2 },
                followed: self.store.borrow().is_following(&site_id, &a.room_id),
                ..Default::default()
            });
            if !a.avatar.is_empty() {
                let url = a.avatar.clone();
                rt().spawn(async move {
                    let Some(px) = images::load(&url, 132).await else { return };
                    on_ui(move |app| {
                        let f = &app.feeds[SEARCH];
                        if f.gen.load(Ordering::SeqCst) != gen || idx >= f.rows.row_count() {
                            return;
                        }
                        let mut e = f.rows.row_data(idx).unwrap();
                        e.avatar = Image::from_rgba8(px);
                        e.has_avatar = true;
                        f.rows.set_row_data(idx, e);
                    });
                });
            }
            have.push(a);
        }
        if have.is_empty() {
            self.set_feed_status(SEARCH, "没有找到相关的主播");
        }
    }

    fn open_card(&self, k: usize, i: usize) {
        let f = &self.feeds[k];
        let Some(item) = f.items.borrow().get(i).cloned() else { return };
        let Some(site) = f.site.borrow().clone() else { return };
        self.open(site, item);
    }

    // ---------- 我的 and 屏蔽词 ----------

    /// Shows the saved settings on 我的 and 屏蔽词.
    fn show_settings(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let s = self.store.borrow().data.settings.clone();
        ui.set_shield_on(s.shield_on);
        ui.set_quality_pref(s.quality_pref.clamp(0, 2));
        ui.set_hwdec(s.hwdec);
        HWDEC.store(s.hwdec, Ordering::Relaxed);
        ui.set_pip_on(s.pip);
        self.show_ratio(match s.aspect {
            1 => 2,
            2 => 1,
            n => n.clamp(0, 4),
        });
        let or = |v: i32, d: i32| if v > 0 { v } else { d };
        ui.set_dm_font(or(s.dm_font_px, 18).clamp(12, 28) as f32);
        ui.set_dm_opacity(or(s.dm_opacity_pct, 80).clamp(20, 100) as f32);
        ui.set_dm_speed(or(s.dm_speed_pct, 100).clamp(50, 200) as f32);
        ui.set_dm_area(match or(s.dm_area_pct, 50) {
            ..=25 => 0,
            26..=50 => 1,
            51..=75 => 2,
            _ => 3,
        });
        ui.set_dm_stroke(s.dm_stroke);
        ui.set_dm_auto(s.dm_on);
        *self.shield.borrow_mut() = Shield::build(&s.shield_words, &s.shield_users);
        self.show_shield_lists();
    }

    /// The two lists, and the chips wrapped into rows across the screen.
    fn show_shield_lists(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let s = &self.store.borrow().data.settings;
        let width = ui.window().size().width as f32 / ui.window().scale_factor() - 32.0;
        for users in [false, true] {
            let list = if users { &s.shield_users } else { &s.shield_words };
            let names: Vec<SharedString> = list.iter().map(SharedString::from).collect();
            let (chips, height) = wrap_chips(list, width);
            if users {
                ui.set_shield_users(ModelRc::new(VecModel::from(names)));
                ui.set_shield_user_chips(ModelRc::new(VecModel::from(chips)));
                ui.set_shield_users_height(height);
            } else {
                ui.set_shield_words(ModelRc::new(VecModel::from(names)));
                ui.set_shield_word_chips(ModelRc::new(VecModel::from(chips)));
                ui.set_shield_words_height(height);
            }
        }
    }

    fn edit_shield(&self, users: bool, add: Option<String>, remove: Option<usize>) {
        {
            let mut store = self.store.borrow_mut();
            let s = &mut store.data.settings;
            let list = if users { &mut s.shield_users } else { &mut s.shield_words };
            if let Some(t) = add.map(|t| t.trim().to_string()).filter(|t| !t.is_empty()) {
                if list.contains(&t) {
                    drop(store);
                    self.toast("已经在列表里了");
                    return;
                }
                list.push(t);
            }
            if let Some(i) = remove.filter(|&i| i < list.len()) {
                list.remove(i);
            }
            *self.shield.borrow_mut() = Shield::build(&s.shield_words, &s.shield_users);
            store.save();
        }
        // What is already on screen goes too.
        if self.store.borrow().data.settings.shield_on {
            let shield = self.shield.borrow();
            for i in (0..self.chat.row_count()).rev() {
                let l = self.chat.row_data(i).unwrap();
                if !l.system && shield.blocks(&l.user, &l.text) {
                    self.chat.remove(i);
                }
            }
            self.held.borrow_mut().retain(|l| l.system || !shield.blocks(&l.user, &l.text));
        }
        self.show_shield_lists();
    }

    fn save_dm_settings(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        self.set_setting(|s| {
            s.dm_font_px = ui.get_dm_font().round() as i32;
            s.dm_opacity_pct = ui.get_dm_opacity().round() as i32;
            s.dm_speed_pct = ui.get_dm_speed().round() as i32;
            s.dm_area_pct = [25, 50, 75, 100][ui.get_dm_area().clamp(0, 3) as usize];
            s.dm_stroke = ui.get_dm_stroke();
            s.dm_on = ui.get_dm_auto();
        });
        // Lanes keep what is in them: new items wait for their lane to clear.
        // Items in lanes past a smaller area are hidden (phone.slint).
    }

    // ------------------------------------------------------------ 醒目留言

    fn add_super_chat(&self, s: LiveSuperChat) {
        let now = now_ms();
        if s.end_time > 0 && s.end_time <= now {
            return;
        }
        let id = s.id.clone().unwrap_or_else(|| format!("{}\u{1}{}\u{1}{}", s.user_name, s.message, s.start_time));
        if self.sc_times.borrow().iter().any(|(i, ..)| *i == id) {
            return;
        }
        let card = Sc {
            user: s.user_name.clone().into(),
            text: s.message.into(),
            price: format!("¥{}", s.price).into(),
            initial: initial(&s.user_name).into(),
            tint: tint_for(&s.user_name),
            left: 1.0,
        };
        // Newest first.
        self.sc_times.borrow_mut().insert(0, (id, s.start_time, s.end_time));
        self.scs.insert(0, card);
        self.tick_super_chats();
    }

    /// Shrink each card's bar with its remaining time; drop finished ones.
    fn tick_super_chats(&self) {
        if self.scs.row_count() == 0 {
            return;
        }
        let now = now_ms();
        let mut times = self.sc_times.borrow_mut();
        for i in (0..times.len()).rev() {
            let (_, start, end) = times[i];
            if end > 0 && end <= now {
                times.remove(i);
                self.scs.remove(i);
                continue;
            }
            let left = if end > start && end > 0 { (end - now) as f32 / (end - start) as f32 } else { 1.0 };
            if let Some(mut c) = self.scs.row_data(i) {
                if (c.left - left).abs() > 0.001 {
                    c.left = left.clamp(0.0, 1.0);
                    self.scs.set_row_data(i, c);
                }
            }
        }
    }

    // ------------------------------------------------------------ chat merging

    /// The same words from someone else within MERGE_MS add to the earlier
    /// line's count instead of a new line; the same person repeating
    /// themself adds nothing. True when the message was absorbed.
    fn merge_chat(&self, user: &str, text: &str) -> bool {
        let key = merge_key(text);
        if key.is_empty() {
            return false;
        }
        let now = now_ms();
        let mut said = self.said.borrow_mut();
        said.retain(|_, (at, _)| now - *at < MERGE_MS);
        let Some((_, who)) = said.get_mut(&key) else {
            said.insert(key, (now, HashSet::from([user.to_string()])));
            return false;
        };
        if !who.insert(user.to_string()) {
            return true;
        }
        let same = |l: &Line| !l.system && merge_key(&l.text) == key;
        if let Some(l) = self.held.borrow_mut().iter_mut().rev().take(60).find(|l| same(l)) {
            l.count = l.count.max(1) + 1;
            return true;
        }
        let n = self.chat.row_count();
        for i in (n.saturating_sub(60)..n).rev() {
            let Some(mut l) = self.chat.row_data(i) else { continue };
            if same(&l) {
                l.count = l.count.max(1) + 1;
                self.chat.set_row_data(i, l);
                return true;
            }
        }
        false
    }

    // ------------------------------------------------------------ follow groups

    /// The chips: 全部, each group, then 未分组 (when anything is in one).
    fn follow_filter(&self) -> (Vec<SharedString>, Option<String>) {
        let store = self.store.borrow();
        let d = &store.data;
        if d.tags.is_empty() {
            return (vec![], None);
        }
        let count = |t: &str| d.follows.iter().filter(|f| f.tag == t).count();
        let mut chips = vec![format!("全部 {}", d.follows.len()).into()];
        chips.extend(d.tags.iter().map(|t| format!("{t} {}", count(t)).into()));
        chips.push(format!("未分组 {}", d.follows.iter().filter(|f| f.tag.is_empty() || !d.tags.contains(&f.tag)).count()).into());
        let pick = self.ui.upgrade().map_or(0, |u| u.get_follow_chip()) as usize;
        let tag = match pick {
            0 => None,
            i if i <= d.tags.len() => Some(d.tags[i - 1].clone()),
            _ => Some(String::new()),
        };
        (chips, tag)
    }

    fn follow_menu(&self, i: usize) {
        let Some(f) = self.follow_order.borrow().get(i).cloned() else { return };
        let Some(ui) = self.ui.upgrade() else { return };
        let tags = self.store.borrow().data.tags.clone();
        ui.set_move_tag(tags.iter().position(|t| *t == f.tag).map_or(-1, |p| p as i32));
        ui.set_tags(ModelRc::new(VecModel::from(tags.into_iter().map(SharedString::from).collect::<Vec<_>>())));
        ui.set_move_name(f.user_name.clone().into());
        *self.held_follow.borrow_mut() = Some((f.site, f.room_id));
        ui.set_sheet(6);
    }

    fn move_follow(&self, t: i32) {
        let Some((site, room)) = self.held_follow.borrow().clone() else { return };
        {
            let mut store = self.store.borrow_mut();
            let tag = usize::try_from(t).ok().and_then(|i| store.data.tags.get(i).cloned()).unwrap_or_default();
            store.set_tag(&site, &room, &tag);
            store.save();
        }
        self.rebuild_follows();
    }

    fn add_group(&self, name: &str) {
        if name.is_empty() {
            return;
        }
        let index = {
            let mut store = self.store.borrow_mut();
            store.add_tag(name);
            store.data.tags.iter().position(|t| t == name)
        };
        if let Some(i) = index {
            self.move_follow(i as i32);
        }
    }

    fn unfollow_held(&self) {
        let Some((site, room)) = self.held_follow.borrow_mut().take() else { return };
        {
            let mut store = self.store.borrow_mut();
            store.unfollow(&site, &room);
            store.save();
        }
        if let (Some(ui), Some((s, item))) = (self.ui.upgrade(), self.current.borrow().as_ref()) {
            if *s == site && item.room_id == room {
                ui.set_followed(false);
            }
        }
        self.rebuild_follows();
        self.toast("已取消关注");
    }

    // ------------------------------------------------------------ 局域网同步

    fn set_lan(&self, on: bool) {
        let Some(ui) = self.ui.upgrade() else { return };
        self.lan_devices.set_vec(Vec::new());
        java::set_multicast(on);
        if !on {
            self.lan.borrow_mut().take();
            self.sync_stage.borrow_mut().take();
            self.sync_waiting.borrow_mut().clear();
            ui.set_lan_self("".into());
            ui.set_lan_status("".into());
            return;
        }
        let addrs = sync::local_addresses();
        ui.set_lan_self(
            format!(
                "本机：{}{}",
                sync::device_name(),
                if addrs.is_empty() { String::new() } else { format!(" · {}", addrs.join("、")) }
            )
            .into(),
        );
        ui.set_lan_status("正在开启…".into());
        let on_device: Arc<dyn Fn(sync::Device) + Send + Sync> = Arc::new(|d| on_ui(move |app| app.lan_device_found(d)));
        let on_receive: Arc<dyn Fn(sync::Received) + Send + Sync> = Arc::new(|r| on_ui(move |app| app.sync_received(r)));
        rt().spawn(async move {
            let result = sync::Lan::start("0.0.0.0", sync::HTTP_PORT, on_device, on_receive).await;
            on_ui(move |app| {
                let Some(ui) = app.ui.upgrade() else { return };
                match result {
                    Ok(lan) if ui.get_lan_on() => {
                        *app.lan.borrow_mut() = Some(Arc::new(lan));
                        ui.set_lan_status("".into());
                    }
                    Ok(_) => {}
                    Err(e) => {
                        ui.set_lan_on(false);
                        java::set_multicast(false);
                        ui.set_lan_status(format!("局域网同步开不了：{e:#}").into());
                    }
                }
            });
        });
    }

    fn lan_device_found(&self, d: sync::Device) {
        if self.lan.borrow().is_none() || self.lan_devices.iter().any(|x| x.address.as_str() == d.address) {
            return;
        }
        let kind = match d.platform.as_str() {
            "android" => "安卓",
            "ios" => "iPhone / iPad",
            "windows" => "Windows",
            "macos" => "Mac",
            "linux" => "Linux",
            other => other,
        };
        self.lan_devices.push(SyncDevice {
            name: if d.name.is_empty() { d.address.clone().into() } else { d.name.into() },
            detail: format!("{kind} · {}", d.address).into(),
            address: d.address.into(),
        });
    }

    fn lan_rescan(&self) {
        self.lan_devices.set_vec(Vec::new());
        if let Some(lan) = self.lan.borrow().clone() {
            rt().spawn(async move { lan.hello().await });
        }
    }

    fn lan_send(&self, address: String) {
        let Some(ui) = self.ui.upgrade() else { return };
        let overwrite = ui.get_sync_overwrite();
        let payload: Vec<(sync::Kind, Vec<serde_json::Value>)> = {
            let store = self.store.borrow();
            [sync::Kind::Follow, sync::Kind::Tag, sync::Kind::History, sync::Kind::Shield]
                .into_iter()
                .map(|k| (k, sync::export(&store.data, k)))
                .collect()
        };
        ui.set_lan_status(format!("正在发送给 {address}…").into());
        rt().spawn(async move {
            let mut sent = vec![];
            let mut err = None;
            for (kind, items) in payload {
                match sync::lan_send(&address, kind, items, overwrite).await {
                    Ok(n) => sent.push(format!("{} {n} 条", kind.label())),
                    Err(e) => {
                        err = Some(format!("发送{}失败：{e:#}", kind.label()));
                        break;
                    }
                }
            }
            let msg = err.unwrap_or_else(|| format!("已发送：{}", sent.join("、")));
            on_ui(move |app| {
                if let Some(ui) = app.ui.upgrade() {
                    ui.set_lan_status(msg.into());
                }
            });
        });
    }

    fn sync_received(&self, r: sync::Received) {
        if self.lan.borrow().as_ref().map(|l| l.session().to_string()) != Some(r.session.clone()) {
            return;
        }
        let (kind, last) = (r.kind, r.last);
        let mut stage = self.sync_stage.borrow_mut();
        if r.index <= 1 {
            *stage = Some((r.kind, r.overwrite, Vec::new()));
        }
        match stage.as_mut() {
            Some((k, _, items)) if *k == r.kind => items.extend(r.items),
            _ => return,
        }
        if !last {
            return;
        }
        let Some((_, overwrite, items)) = stage.take() else { return };
        drop(stage);
        self.sync_waiting.borrow_mut().push_back(Offer { from: r.from, kind, items, overwrite });
        self.offer_next();
    }

    /// Ask about the oldest waiting transfer, unless a sheet is open.
    fn offer_next(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        if ui.get_sheet() != 0 {
            return;
        }
        let waiting = self.sync_waiting.borrow();
        let Some(o) = waiting.front() else { return };
        ui.set_offer_title(format!("{} 发来 {} 条{}", o.from, o.items.len(), o.kind.label()).into());
        ui.set_offer_body(
            if o.overwrite {
                format!("对方选了覆盖：导入后，这台手机上原有的{}会被替换。", o.kind.label())
            } else {
                format!("合并到这台手机已有的{}里，不会删除已有的。", o.kind.label())
            }
            .into(),
        );
        ui.set_sheet(8);
    }

    fn answer_offer(&self, yes: bool) {
        let Some(o) = self.sync_waiting.borrow_mut().pop_front() else { return };
        let msg = if yes {
            let n = sync::import(&mut self.store.borrow_mut(), o.kind, &o.items, o.overwrite);
            self.store.borrow().save();
            self.show_settings();
            self.rebuild_follows();
            self.rebuild_history();
            format!("已导入{} {n} 条", o.kind.label())
        } else {
            format!("已忽略 {} 发来的{}", o.from, o.kind.label())
        };
        if let Some(ui) = self.ui.upgrade() {
            ui.set_lan_status(msg.clone().into());
        }
        self.toast(&msg);
        slint::Timer::single_shot(Duration::from_millis(300), || on_ui(|app| app.offer_next()));
    }

    fn set_setting(&self, f: impl FnOnce(&mut neat_shared::store::Settings)) {
        let mut store = self.store.borrow_mut();
        f(&mut store.data.settings);
        store.save();
    }

    /// Whether a chat message is hidden by 屏蔽词.
    fn blocked(&self, user: &str, text: &str) -> bool {
        self.store.borrow().data.settings.shield_on && self.shield.borrow().blocks(user, text)
    }

    // ---------- Search ----------

    fn search(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let q = ui.get_search_text().trim().to_string();
        if q.is_empty() {
            return;
        }
        let i = (ui.get_search_site() as usize).min(self.sites.len() - 1);
        let source = if ui.get_search_anchors() { Source::Anchors(q) } else { Source::Rooms(q) };
        ui.set_search_verify(false);
        ui.set_search_login(false);
        self.start_feed(SEARCH, self.sites[i].clone(), source, "正在搜索…");
    }

    /// Douyin's captcha, on its own page with this login.
    fn search_verify(&self) {
        let cookie = self.store.borrow().data.settings.douyin_cookie.clone();
        if cookie.is_empty() {
            return;
        }
        let q = self.ui.upgrade().map(|u| u.get_search_text().trim().to_string()).unwrap_or_default();
        let kw: String = q.bytes().map(|b| if b.is_ascii_alphanumeric() { (b as char).to_string() } else { format!("%{b:02X}") }).collect();
        let url = format!("https://www.douyin.com/search/{kw}?type=live");
        java::open_verify("douyin", "抖音验证", &url, &cookie, DESKTOP_UA);
    }

    /// Back from the captcha page: keep what it set, then search again.
    fn verified(&self, cookie: String) {
        if cookie.contains("sessionid=") {
            if let Some(s) = self.site_by_id("douyin") {
                s.set_account(&cookie, 0);
            }
            self.set_setting(|s| s.douyin_cookie = cookie);
        }
        self.search();
    }

    fn show_search_count(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let f = &self.feeds[SEARCH];
        let n = f.items.borrow().len() + f.anchors.borrow().len();
        let site = f.site.borrow().as_ref().map(|s| short_name(s.id())).unwrap_or_default();
        let text = if n == 0 { String::new() } else { format!("{site} · {n}{} 个结果", if f.has_more.get() { "+" } else { "" }) };
        ui.set_search_count(text.into());
    }

    fn open_search_anchor(&self, i: usize) {
        let f = &self.feeds[SEARCH];
        let Some(a) = f.anchors.borrow().get(i).cloned() else { return };
        let Some(site) = f.site.borrow().as_ref().map(|s| s.id().to_string()) else { return };
        // Douyin gives a room only while the streamer is live.
        if a.room_id.is_empty() {
            self.toast("主播没在直播");
            return;
        }
        self.open_saved(&site, &a.room_id, &a.user_name, "", &a.avatar, "");
    }

    fn follow_search_anchor(&self, i: usize) {
        let f = &self.feeds[SEARCH];
        let Some(a) = f.anchors.borrow().get(i).cloned() else { return };
        let Some(site) = f.site.borrow().as_ref().map(|s| s.id().to_string()) else { return };
        // Douyin gives a room only while the streamer is live.
        if a.room_id.is_empty() || a.room_id.contains(':') {
            self.toast("抖音主播要在直播时进直播间关注");
            return;
        }
        let on = self.store.borrow_mut().toggle_follow(Follow {
            site,
            room_id: a.room_id.clone(),
            user_name: a.user_name.clone(),
            avatar: a.avatar.clone(),
            added_at: now_secs(),
            tag: String::new(),
        });
        self.sync_search_follows();
        self.rebuild_follows();
        self.toast(if on { "已关注" } else { "已取消关注" });
    }

    /// Marks streamer search results that are (no longer) followed.
    fn sync_search_follows(&self) {
        let f = &self.feeds[SEARCH];
        let Some(site) = f.site.borrow().as_ref().map(|s| s.id().to_string()) else { return };
        let anchors = f.anchors.borrow();
        let store = self.store.borrow();
        for (i, a) in anchors.iter().enumerate() {
            let Some(mut e) = f.rows.row_data(i) else { continue };
            let on = store.is_following(&site, &a.room_id);
            if e.followed != on {
                e.followed = on;
                f.rows.set_row_data(i, e);
            }
        }
    }

    // ---------- 分类 ----------

    fn cat_site(&self) -> Arc<dyn LiveSite> {
        let i = self.ui.upgrade().map_or(0, |u| u.get_cat_site()) as usize;
        self.sites[i.min(self.sites.len() - 1)].clone()
    }

    /// Shows the chosen platform's groups and areas, asking the site once.
    fn show_categories(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let site = self.cat_site();
        let gen = self.cat_gen.fetch_add(1, Ordering::SeqCst) + 1;
        if self.cats.borrow().contains_key(site.id()) {
            self.show_groups();
            return;
        }
        ui.set_groups(ModelRc::default());
        self.subs.clear();
        ui.set_cat_status("正在加载分区…".into());
        rt().spawn(async move {
            let r = site.categories().await;
            on_ui(move |app| {
                if app.cat_gen.load(Ordering::SeqCst) != gen {
                    return;
                }
                match r {
                    Ok(c) => {
                        app.cats.borrow_mut().insert(site.id().to_string(), c);
                        app.show_groups();
                    }
                    Err(e) => {
                        log::error!("categories: {e:#}");
                        if let Some(ui) = app.ui.upgrade() {
                            ui.set_cat_status("分区加载失败，切换一下平台重试".into());
                        }
                    }
                }
            });
        });
    }

    fn show_groups(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let site = self.cat_site();
        let names: Vec<SharedString> =
            self.cats.borrow().get(site.id()).map(|c| c.iter().map(|g| g.name.clone().into()).collect()).unwrap_or_default();
        if ui.get_group() as usize >= names.len() {
            ui.set_group(0);
        }
        ui.set_groups(ModelRc::new(VecModel::from(names)));
        self.show_subs();
    }

    fn show_subs(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let site = self.cat_site();
        let subs: Vec<LiveSubCategory> = self
            .cats
            .borrow()
            .get(site.id())
            .and_then(|c| c.get(ui.get_group() as usize).map(|g| g.children.clone()))
            .unwrap_or_default();
        let gen = self.pics_gen.fetch_add(1, Ordering::SeqCst) + 1;
        self.subs.set_vec(
            subs.iter()
                .map(|s| AreaTile {
                    name: s.name.clone().into(),
                    initial: initial(&s.name).into(),
                    tint: tint_for(&s.name),
                    ..Default::default()
                })
                .collect::<Vec<_>>(),
        );
        ui.set_cat_status(if subs.is_empty() { "这一类下没有分区" } else { "" }.into());
        for (i, s) in subs.into_iter().enumerate() {
            let Some(url) = s.pic.filter(|p| !p.is_empty()) else { continue };
            let url = if url.starts_with("//") { format!("https:{url}") } else { url };
            rt().spawn(async move {
                let Some(px) = images::load(&url, 156).await else { return };
                on_ui(move |app| {
                    if app.pics_gen.load(Ordering::SeqCst) != gen || i >= app.subs.row_count() {
                        return;
                    }
                    let mut t = app.subs.row_data(i).unwrap();
                    t.pic = Image::from_rgba8(px);
                    t.has_pic = true;
                    app.subs.set_row_data(i, t);
                });
            });
        }
    }

    fn open_area(&self, i: usize) {
        let Some(ui) = self.ui.upgrade() else { return };
        let site = self.cat_site();
        let g = ui.get_group() as usize;
        let Some((group, sub)) = self
            .cats
            .borrow()
            .get(site.id())
            .and_then(|c| c.get(g))
            .and_then(|g| g.children.get(i).map(|s| (g.name.clone(), s.clone())))
        else {
            return;
        };
        ui.set_area_sub(format!("{} · {group}", short_name(site.id())).into());
        ui.set_area(sub.name.clone().into());
        self.start_feed(AREA, site, Source::Area(sub), "正在加载…");
    }

    // ---------- Room ----------

    fn open_follow(&self, i: usize) {
        let Some(f) = self.follow_order.borrow().get(i).cloned() else { return };
        let title = self.follow_state.borrow().get(&(f.site.clone(), f.room_id.clone())).map(|s| s.1.clone()).unwrap_or_default();
        self.open_saved(&f.site, &f.room_id, &f.user_name, &title, &f.avatar, "");
    }

    fn open_history(&self, i: usize) {
        let Some(h) = self.store.borrow().data.history.get(i).cloned() else { return };
        self.open_saved(&h.site, &h.room_id, &h.user_name, &h.title, &h.avatar, &h.cover);
    }

    fn open_saved(&self, site: &str, room_id: &str, user: &str, title: &str, avatar: &str, cover: &str) {
        let Some(s) = self.sites.iter().find(|s| s.id() == site).cloned() else {
            self.toast("这个平台还不支持");
            return;
        };
        self.open(
            s,
            LiveRoomItem {
                room_id: room_id.into(),
                title: title.into(),
                cover: cover.into(),
                user_name: user.into(),
                avatar: avatar.into(),
                online: 0,
                area: String::new(),
            },
        );
    }

    fn open(&self, site: Arc<dyn LiveSite>, item: LiveRoomItem) {
        let Some(ui) = self.ui.upgrade() else { return };
        *self.current.borrow_mut() = Some((site.id().to_string(), item.clone()));
        if ui.get_page() != 1 {
            ui.set_back_page(ui.get_page());
        }
        ui.set_followed(self.store.borrow().is_following(site.id(), &item.room_id));
        let gen = self.room_gen.fetch_add(1, Ordering::SeqCst) + 1;
        self.dm.clear();
        self.chat.clear();
        self.held.borrow_mut().clear();
        self.said.borrow_mut().clear();
        self.scs.clear();
        self.sc_times.borrow_mut().clear();
        self.lanes.borrow_mut().fill((i32::MIN, 0.0));
        ui.set_dm_on(self.store.borrow().data.settings.dm_on);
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
        java::set_pip_paused(false);
        ui.set_chat_frozen(false);
        ui.set_room_tab(0);
        ui.set_menu(0);
        ui.set_chrome_shown(true);
        ui.set_status("正在打开直播间…".into());
        ui.set_page(1);
        // The screen stays on while a room is open.
        window_flags(&self.android, WindowManagerFlags::KEEP_SCREEN_ON, WindowManagerFlags::empty());
        self.stop_retry();
        java::set_pip_wanted(self.store.borrow().data.settings.pip);

        let room_gen = self.room_gen.clone();
        let id = item.room_id.clone();
        let pref = self.store.borrow().data.settings.quality_pref;
        rt().spawn(async move {
            let r: anyhow::Result<(LiveRoomDetail, Vec<LivePlayQuality>, live_core::LivePlayUrl, usize)> = async {
                let d = site.room_detail(&id).await?;
                if !d.status {
                    anyhow::bail!("主播已下播");
                }
                let qs = site.play_qualities(&d).await?;
                let qi = preferred_quality(qs.len(), pref);
                let q = qs.get(qi).ok_or_else(|| anyhow::anyhow!("没有可用的清晰度"))?;
                let p = site.play_urls(&d, q).await?;
                Ok((d, qs, p, qi))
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
                    Ok((d, qs, p, qi)) => {
                        ui.set_quality(qi as i32);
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
                        app.store.borrow_mut().record_history(HistoryEntry {
                            site: site.id().to_string(),
                            room_id: d.room_id.clone(),
                            user_name: d.user_name.clone(),
                            title: d.title.clone(),
                            avatar: d.user_avatar.clone(),
                            cover: d.cover.clone(),
                            watched_at: now_secs(),
                        });
                        // A search result may have opened it by another id.
                        ui.set_followed(app.store.borrow().is_following(site.id(), &d.room_id));
                        if let Some((_, cur)) = app.current.borrow_mut().as_mut() {
                            cur.room_id = d.room_id.clone();
                            cur.user_name = d.user_name.clone();
                            cur.avatar = d.user_avatar.clone();
                            cur.title = d.title.clone();
                        }
                        app.start_danmaku(&site, &d, gen);
                        // 醒目留言 already running when we came in.
                        let (s2, d2) = (site.clone(), d.clone());
                        rt().spawn(async move {
                            let Ok(list) = s2.super_chats(&d2).await else { return };
                            on_ui(move |app| {
                                if app.room_gen.load(Ordering::SeqCst) == gen {
                                    for s in list {
                                        app.add_super_chat(s);
                                    }
                                }
                            });
                        });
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
                if self.blocked(&user_name, &message) {
                    return;
                }
                if ui.get_dm_on() {
                    // Same speed for every item, as in phone.slint: an item
                    // can only start in a lane once the last one there has
                    // fully entered the screen; with no free lane it is skipped.
                    let now = ui.get_now_ms();
                    let speed = (ui.get_video_w() + 300.0) / ui.get_dm_duration() as f32;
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
                if self.merge_chat(&user_name, &message) {
                    return;
                }
                let hue = name_hue(&user_name);
                self.push_line(Line { user: user_name.into(), text: message.into(), hue, system: false, count: 1 });
            }
            DanmakuEvent::Message(LiveMessage::Online(n)) => {
                if let Some(r) = self.room.borrow().as_ref() {
                    ui.set_room_meta(meta(r.site.id(), r.detail.category_name.as_deref().unwrap_or(""), n).into());
                }
            }
            DanmakuEvent::Message(LiveMessage::SuperChat(s)) => self.add_super_chat(s),
            DanmakuEvent::Message(_) => {}
        }
    }

    /// Adds a chat line; while scrolling is paused, lines wait and come in
    /// together once it resumes.
    fn push_line(&self, l: Line) {
        let frozen = self.ui.upgrade().is_some_and(|u| u.get_chat_frozen() || u.get_chat_still());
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

    fn toggle_follow(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let Some((site, item)) = self.current.borrow().clone() else { return };
        let on = self.store.borrow_mut().toggle_follow(Follow {
            site,
            room_id: item.room_id,
            user_name: item.user_name,
            avatar: item.avatar,
            added_at: now_secs(),
            tag: String::new(),
        });
        ui.set_followed(on);
        self.toast(if on { "已关注" } else { "已取消关注" });
        self.rebuild_follows();
        self.sync_search_follows();
    }

    // ---------- Follows and history ----------

    /// Lists the follows: live first, then not yet known, then offline,
    /// each in the order they were followed.
    fn rebuild_follows(&self) {
        let (chips, tag) = self.follow_filter();
        if let Some(ui) = self.ui.upgrade() {
            if chips.is_empty() {
                ui.set_follow_chip(0);
            }
            ui.set_follow_chips(ModelRc::new(VecModel::from(chips)));
        }
        let state = self.follow_state.borrow();
        let mut order = {
            let store = self.store.borrow();
            let tags = &store.data.tags;
            store
                .data
                .follows
                .iter()
                .filter(|f| match &tag {
                    None => true,
                    Some(t) if t.is_empty() => f.tag.is_empty() || !tags.contains(&f.tag),
                    Some(t) => f.tag == *t,
                })
                .cloned()
                .collect::<Vec<_>>()
        };
        let rank = |f: &Follow| match state.get(&(f.site.clone(), f.room_id.clone())) {
            Some((true, _)) => 0,
            None => 1,
            Some((false, _)) => 2,
        };
        order.sort_by_key(|f| rank(f));
        let rows: Vec<Entry> = order
            .iter()
            .map(|f| {
                let st = state.get(&(f.site.clone(), f.room_id.clone()));
                let title = st.map(|s| s.1.clone()).filter(|t| !t.is_empty());
                Entry {
                    title: f.user_name.clone().into(),
                    sub: match title {
                        Some(t) => format!("{} · {t}", short_name(&f.site)),
                        None => short_name(&f.site).to_string(),
                    }
                    .into(),
                    initial: initial(&f.user_name).into(),
                    tint: tint_for(&f.user_name),
                    live: match st {
                        Some((true, _)) => 1,
                        Some((false, _)) => 2,
                        None => 0,
                    },
                    ..Default::default()
                }
            })
            .collect();
        let live = rows.iter().filter(|r| r.live == 1).count();
        if let Some(ui) = self.ui.upgrade() {
            let summary = if order.is_empty() { String::new() } else { format!("{} 个关注 · {live} 个在播", order.len()) };
            ui.set_follow_summary(summary.into());
        }
        let avatars: Vec<String> = order.iter().map(|f| f.avatar.clone()).collect();
        drop(state);
        *self.follow_order.borrow_mut() = order;
        self.follow_rows.set_vec(rows);
        self.load_row_avatars(true, avatars);
    }

    fn rebuild_history(&self) {
        let now = now_secs();
        let list = self.store.borrow().data.history.clone();
        let rows: Vec<Entry> = list
            .iter()
            .map(|h| Entry {
                title: if h.title.is_empty() { h.user_name.clone() } else { h.title.clone() }.into(),
                sub: format!("{} · {} · {}", h.user_name, short_name(&h.site), ago(now - h.watched_at)).into(),
                initial: initial(&h.user_name).into(),
                tint: tint_for(&h.user_name),
                ..Default::default()
            })
            .collect();
        self.history_rows.set_vec(rows);
        self.load_row_avatars(false, list.into_iter().map(|h| h.avatar).collect());
    }

    fn load_row_avatars(&self, follows: bool, urls: Vec<String>) {
        let gen = self.rows_gen.fetch_add(1, Ordering::SeqCst) + 1;
        for (i, url) in urls.into_iter().enumerate() {
            if url.is_empty() {
                continue;
            }
            rt().spawn(async move {
                let Some(px) = images::load(&url, 132).await else { return };
                on_ui(move |app| {
                    if app.rows_gen.load(Ordering::SeqCst) != gen {
                        return;
                    }
                    let rows = if follows { &app.follow_rows } else { &app.history_rows };
                    if let Some(mut e) = rows.row_data(i) {
                        e.avatar = Image::from_rgba8(px);
                        e.has_avatar = true;
                        rows.set_row_data(i, e);
                    }
                });
            });
        }
    }

    /// Asks each site whether the followed rooms are live, six at a time,
    /// and keeps fresher names and avatars.
    fn refresh_follow_status(&self) {
        let follows = self.store.borrow().data.follows.clone();
        if follows.is_empty() {
            return;
        }
        let gen = self.follows_gen.fetch_add(1, Ordering::SeqCst) + 1;
        if let Some(ui) = self.ui.upgrade() {
            ui.set_follows_refreshing(true);
        }
        let sites = self.sites.clone();
        rt().spawn(async move {
            let mut results = Vec::new();
            for chunk in follows.chunks(6) {
                let mut set = tokio::task::JoinSet::new();
                for f in chunk {
                    let Some(site) = sites.iter().find(|s| s.id() == f.site).cloned() else { continue };
                    let (site_id, room_id) = (f.site.clone(), f.room_id.clone());
                    set.spawn(async move {
                        let d = site.room_detail(&room_id).await.ok();
                        let live = match &d {
                            Some(d) => Some(d.status),
                            None => site.live_status(&room_id).await.ok(),
                        };
                        (site_id, room_id, live, d.map(|d| (d.title, d.user_name, d.user_avatar)))
                    });
                }
                while let Some(r) = set.join_next().await {
                    if let Ok(r) = r {
                        results.push(r);
                    }
                }
            }
            on_ui(move |app| {
                if app.follows_gen.load(Ordering::SeqCst) != gen {
                    return;
                }
                {
                    let mut state = app.follow_state.borrow_mut();
                    let mut store = app.store.borrow_mut();
                    let mut changed = false;
                    for (site, room, live, info) in results {
                        let title = info.as_ref().map(|i| i.0.clone()).unwrap_or_default();
                        if let Some(live) = live {
                            state.insert((site.clone(), room.clone()), (live, title));
                        }
                        let Some((_, name, avatar)) = info else { continue };
                        if let Some(f) = store.data.follows.iter_mut().find(|f| f.site == site && f.room_id == room) {
                            if !name.is_empty() && f.user_name != name {
                                f.user_name = name;
                                changed = true;
                            }
                            if !avatar.is_empty() && f.avatar != avatar {
                                f.avatar = avatar;
                                changed = true;
                            }
                        }
                    }
                    if changed {
                        store.save();
                    }
                }
                if let Some(ui) = app.ui.upgrade() {
                    ui.set_follows_refreshing(false);
                }
                app.rebuild_follows();
            });
        });
    }

    fn leave_room(&self) {
        self.current.borrow_mut().take();
        if self.ui.upgrade().is_some_and(|u| u.get_nav() == 3) {
            self.rebuild_history();
        }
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
            ui.set_page(ui.get_back_page());
        }
        self.set_fullscreen(false);
        window_flags(&self.android, WindowManagerFlags::empty(), WindowManagerFlags::KEEP_SCREEN_ON);
        self.stop_retry();
        java::set_pip_wanted(false);
        java::set_brightness(-1.0);
    }

    // ------------------------------------------------------------ accounts

    fn site_by_id(&self, id: &str) -> Option<Arc<dyn LiveSite>> {
        self.sites.iter().find(|s| s.id() == id).cloned()
    }

    /// Saved logins go to their sites at startup.
    fn restore_accounts(&self) {
        let s = self.store.borrow().data.settings.clone();
        for (id, cookie, uid) in [
            ("bilibili", &s.bili_cookie, s.bili_uid),
            ("douyu", &s.douyu_cookie, 0),
            ("douyin", &s.douyin_cookie, 0),
            ("kuaishou", &s.kuaishou_cookie, 0),
        ] {
            if !cookie.is_empty() {
                if let Some(site) = self.site_by_id(id) {
                    site.set_account(cookie, uid);
                }
            }
        }
        self.show_accounts();
        self.check_accounts(None, false);
    }

    fn cookie_of(&self, id: &str) -> String {
        let s = &self.store.borrow().data.settings;
        match id {
            "bilibili" => s.bili_cookie.clone(),
            "douyu" => s.douyu_cookie.clone(),
            "douyin" => s.douyin_cookie.clone(),
            _ => s.kuaishou_cookie.clone(),
        }
    }

    /// The name shown for a logged-in account, if the platform told us.
    fn account_name(&self, i: usize) -> String {
        let s = &self.store.borrow().data.settings;
        let id = ACCOUNT_SITES[i];
        let saved = s.accounts.get(id).map(|a| a.name.clone()).unwrap_or_default();
        match id {
            "bilibili" if !s.bili_name.is_empty() => s.bili_name.clone(),
            "douyu" if saved.is_empty() => live_core::sites::douyu::login::nickname(&s.douyu_cookie),
            _ => saved,
        }
    }

    /// Ask the platforms whether saved logins still work. Only a clear
    /// "expired" changes anything; an unclear answer keeps the login.
    fn check_accounts(&self, only: Option<usize>, by_user: bool) {
        for (i, id) in ACCOUNT_SITES.iter().copied().enumerate() {
            if only.is_some_and(|o| o != i) {
                continue;
            }
            let cookie = self.cookie_of(id);
            if cookie.is_empty() {
                continue;
            }
            self.acc.borrow_mut()[i].0 = 3;
            rt().spawn(async move {
                let r = live_core::account::check(id, &cookie).await;
                on_ui(move |app| app.check_done(i, &cookie, r, by_user));
            });
        }
        self.show_accounts();
        self.acc_fill();
    }

    fn check_done(&self, i: usize, cookie: &str, r: anyhow::Result<live_core::account::Check>, by_user: bool) {
        use live_core::account::Check;
        let id = ACCOUNT_SITES[i];
        // Logged out or in again meanwhile: this answer is about an old login.
        if self.cookie_of(id) != cookie {
            return;
        }
        let checked = (now_secs(), self.acc.borrow()[i].1);
        match r {
            Ok(Check::Valid { name, face, uid, cookie: renewed }) => {
                if let Some(c) = &renewed {
                    if let Some(s) = self.site_by_id(id) {
                        s.set_account(c, uid);
                    }
                }
                self.set_setting(|s| {
                    if let Some(c) = renewed {
                        match id {
                            "douyu" => s.douyu_cookie = c,
                            "douyin" => s.douyin_cookie = c,
                            "kuaishou" => s.kuaishou_cookie = c,
                            _ => s.bili_cookie = c,
                        }
                    }
                    if id == "bilibili" {
                        if !name.is_empty() {
                            s.bili_name = name.clone();
                        }
                        if !face.is_empty() {
                            s.bili_face = face.clone();
                        }
                    }
                    let a = s.accounts.entry(id.to_string()).or_default();
                    if !name.is_empty() {
                        a.name = name;
                    }
                    if !face.is_empty() {
                        a.face = face;
                    }
                });
                self.acc.borrow_mut()[i] = (1, checked.0);
            }
            Ok(Check::Expired) => {
                self.acc.borrow_mut()[i] = (2, checked.0);
                if !by_user {
                    self.toast(&format!("{}登录已失效", ACCOUNT_NAMES[i]));
                }
            }
            Err(e) => {
                log::warn!("[account] {id} check: {e:#}");
                self.acc.borrow_mut()[i] = (4, checked.1);
                if by_user {
                    self.toast("校验失败，稍后再试");
                }
            }
        }
        self.show_accounts();
        self.acc_fill();
    }

    /// Open the account page for a logged-in row.
    fn acc_open(&self, i: usize) {
        let Some(ui) = self.ui.upgrade() else { return };
        self.acc_row.set(i);
        self.acc_face_gen.set(self.acc_face_gen.get() + 1);
        ui.set_acc_has_face(false);
        ui.set_page(6);
        self.acc_fill();
        let face = {
            let s = &self.store.borrow().data.settings;
            let id = ACCOUNT_SITES[i];
            let saved = s.accounts.get(id).map(|a| a.face.clone()).unwrap_or_default();
            if id == "bilibili" && !s.bili_face.is_empty() { s.bili_face.clone() } else { saved }
        };
        if face.is_empty() {
            return;
        }
        let gen = self.acc_face_gen.get();
        rt().spawn(async move {
            let Some(px) = images::load(&face, 156).await else { return };
            on_ui(move |app| {
                if app.acc_face_gen.get() != gen {
                    return;
                }
                if let Some(ui) = app.ui.upgrade() {
                    ui.set_acc_face(Image::from_rgba8(px));
                    ui.set_acc_has_face(true);
                }
            });
        });
    }

    /// Fill the account page from what is known now.
    fn acc_fill(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        if ui.get_page() != 6 {
            return;
        }
        let i = self.acc_row.get();
        let id = ACCOUNT_SITES[i];
        let site = ACCOUNT_NAMES[i];
        let name = match self.account_name(i) {
            n if n.is_empty() => format!("{site}用户"),
            n => n,
        };
        let (state, at) = self.acc.borrow()[i];
        let ago = |at: i64| match now_secs() - at {
            d if d < 60 => "刚刚校验".to_string(),
            d if d < 3600 => format!("{} 分钟前校验", d / 60),
            d => format!("{} 小时前校验", d / 3600),
        };
        let line = match state {
            1 => format!("登录有效 · {}", ago(at)),
            2 => format!("登录已失效 · {}", ago(at)),
            3 => "正在校验…".to_string(),
            4 => "未能校验".to_string(),
            _ => "已登录".to_string(),
        };
        let info = {
            let s = &self.store.borrow().data.settings;
            let a = s.accounts.get(id).cloned().unwrap_or_default();
            let mut rows = Vec::new();
            match a.via.as_str() {
                "qr" => rows.push(("登录方式", "扫码登录".to_string())),
                "web" => rows.push(("登录方式", "网页登录".to_string())),
                _ => {}
            }
            if a.login_at > 0 {
                rows.push(("登录时间", sync::local_minute(a.login_at)));
            }
            if id == "douyu" && !live_core::sites::douyu::login::cookie_value(&s.douyu_cookie, "LTP0").is_empty() {
                rows.push(("续期", "到期会自动续期".to_string()));
            }
            rows.into_iter()
                .map(|(k, v)| KeyValue { key: k.into(), value: v.into() })
                .collect::<Vec<_>>()
        };
        ui.set_acc_title(format!("{site}账号").into());
        ui.set_acc_name(name.clone().into());
        ui.set_acc_initial(name.chars().next().map(String::from).unwrap_or_default().into());
        ui.set_acc_tint(tint_for(&name));
        ui.set_acc_state(state);
        ui.set_acc_line(line.into());
        ui.set_acc_info(ModelRc::new(VecModel::from(info)));
    }

    fn show_accounts(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let s = self.store.borrow().data.settings.clone();
        let one = |cookie: &str, name: String| -> SharedString {
            if cookie.is_empty() {
                "未登录".into()
            } else if name.is_empty() {
                "已登录".into()
            } else {
                format!("已登录：{name}").into()
            }
        };
        let acc = *self.acc.borrow();
        let cookies = [&s.bili_cookie, &s.douyu_cookie, &s.douyin_cookie, &s.kuaishou_cookie];
        let expired: Vec<bool> = (0..4).map(|i| !cookies[i].is_empty() && acc[i].0 == 2).collect();
        let rows: Vec<SharedString> = (0..4)
            .map(|i| if expired[i] { "登录已失效".into() } else { one(cookies[i], self.account_name(i)) })
            .collect();
        ui.set_accounts(ModelRc::new(VecModel::from(rows)));
        ui.set_accounts_expired(ModelRc::new(VecModel::from(expired)));
    }

    /// Tapping an account row: log in, or (when logged in) ask to log out.
    fn account_tapped(&self, i: usize) {
        let id = ACCOUNT_SITES[i];
        let logged = {
            let s = &self.store.borrow().data.settings;
            !match id {
                "bilibili" => &s.bili_cookie,
                "douyu" => &s.douyu_cookie,
                "douyin" => &s.douyin_cookie,
                _ => &s.kuaishou_cookie,
            }
            .is_empty()
        };
        if logged {
            self.acc_open(i);
            return;
        }
        self.qr_return.set(0);
        self.qr_open(id);
    }

    // ------------------------------------------------------------ 扫码登录

    fn qr_open(&self, site: &'static str) {
        let Some(ui) = self.ui.upgrade() else { return };
        self.qr_site.set(site);
        ui.set_qr_title(login_page(site).title.into());
        ui.set_qr_app(
            match site {
                "bilibili" => "哔哩哔哩",
                "douyu" => "斗鱼",
                "douyin" => "抖音",
                _ => "快手",
            }
            .into(),
        );
        ui.set_page(5);
        self.login_via.set("qr");
        let from_page = matches!(site, "douyin" | "kuaishou");
        self.qr_from_page.set(from_page);
        if from_page {
            // The page warms up (the site's own scripts set up the browser
            // the API expects), then its script asks for a code.
            self.qr_reset("正在获取二维码…");
            let page = java::Login {
                script: if site == "douyin" { DOUYIN_QR_JS } else { KUAISHOU_QR_JS },
                url: if site == "douyin" { DOUYIN_QR_URL } else { login_page(site).url },
                ..login_page(site)
            };
            java::open_login_hidden(site, &page);
        } else {
            self.qr_start();
        }
    }

    /// A QR code picture from the hidden page.
    fn qr_page_picture(&self, site: &str, path: String) {
        let Some(ui) = self.ui.upgrade() else { return };
        if ui.get_page() != 5 || self.qr_site.get() != site {
            return;
        }
        match slint::Image::load_from_path(std::path::Path::new(&path)) {
            Ok(img) => {
                ui.set_qr_image(img);
                ui.set_qr_ready(true);
                ui.set_qr_expired(false);
                ui.set_qr_scanned(false);
                ui.set_qr_status("等待扫码".into());
                *self.qr_text.borrow_mut() = path;
            }
            Err(e) => log::warn!("qr picture: {e}"),
        }
    }

    /// News from the hidden page's QR login.
    fn qr_page_news(&self, site: &str, json: &str) {
        let Some(ui) = self.ui.upgrade() else { return };
        if ui.get_page() != 5 || self.qr_site.get() != site {
            return;
        }
        let v: serde_json::Value = serde_json::from_str(json).unwrap_or_default();
        match v["t"].as_str().unwrap_or("") {
            "scanned" => {
                ui.set_qr_scanned(true);
                ui.set_qr_status(format!("已扫码，请在{}里确认", ui.get_qr_app()).into());
            }
            "confirmed" => ui.set_qr_status("已确认，正在登录…".into()),
            "log" => log::info!("{site} qr: {}", v["msg"].as_str().unwrap_or("")),
            "expired" => {
                ui.set_qr_expired(true);
                ui.set_qr_scanned(false);
                ui.set_qr_status("二维码已过期".into());
            }
            // The site wants more than a scan (a new phone gets an SMS check):
            // finish on its page.
            "verify" => {
                ui.set_qr_status("需要验证，请在网页上登录".into());
                java::show_login(OPEN_LOGIN_JS);
            }
            "error" => {
                log::warn!("{site} qr: {}", v["msg"]);
                ui.set_qr_expired(true);
                ui.set_qr_status(format!("获取二维码失败：{}", v["msg"].as_str().unwrap_or("")).into());
            }
            _ => {}
        }
    }

    fn qr_reset(&self, status: &str) {
        let Some(ui) = self.ui.upgrade() else { return };
        ui.set_qr_ready(false);
        ui.set_qr_expired(false);
        ui.set_qr_scanned(false);
        ui.set_qr_status(status.into());
    }

    fn qr_start(&self) {
        if self.qr_from_page.get() {
            self.qr_reset("正在获取二维码…");
            java::eval_login("window.__nlQr && window.__nlQr.start()");
            return;
        }
        self.qr_timer.stop();
        let gen = self.qr_gen.get() + 1;
        self.qr_gen.set(gen);
        self.qr_reset("正在获取二维码…");
        let site = self.qr_site.get();
        let slot = self.douyu_qr.clone();
        rt().spawn(async move {
            // (text to encode, key to poll with; Douyu keeps its session in the slot)
            let result = if site == "bilibili" {
                live_core::sites::bilibili::login::generate().await
            } else {
                match live_core::sites::douyu::login::QrSession::start().await {
                    Ok((session, url)) => {
                        *slot.lock().await = Some(session);
                        Ok((url, String::new()))
                    }
                    Err(e) => Err(e),
                }
            };
            on_ui(move |app| {
                if app.qr_gen.get() != gen {
                    return;
                }
                let Some(ui) = app.ui.upgrade() else { return };
                match result.and_then(|(text, key)| Ok((qr_image(&text)?, text, key))) {
                    Ok((img, text, key)) => {
                        ui.set_qr_image(img);
                        ui.set_qr_ready(true);
                        ui.set_qr_status("等待扫码".into());
                        *app.qr_text.borrow_mut() = text;
                        *app.qr_key.borrow_mut() = key;
                        app.qr_polling.set(false);
                        app.qr_timer.start(slint::TimerMode::Repeated, Duration::from_secs(2), || on_ui(|app| app.qr_poll()));
                    }
                    Err(e) => {
                        ui.set_qr_expired(true);
                        ui.set_qr_status(format!("获取二维码失败：{e:#}").into());
                    }
                }
            });
        });
    }

    fn qr_poll(&self) {
        if self.qr_polling.replace(true) {
            return;
        }
        let (gen, site) = (self.qr_gen.get(), self.qr_site.get());
        let key = self.qr_key.borrow().clone();
        let slot = self.douyu_qr.clone();
        rt().spawn(async move {
            use live_core::sites::{bilibili::login as bl, douyu::login as dl};
            // Both sites' answers, as one shape: Ok(None) waiting, Ok(Some(..)) a change.
            let result: anyhow::Result<(bool, bool, Option<String>)> = if site == "bilibili" {
                bl::poll(&key).await.map(|p| match p {
                    bl::Poll::Waiting => (false, false, None),
                    bl::Poll::Scanned => (true, false, None),
                    bl::Poll::Expired => (false, true, None),
                    bl::Poll::Done(c) => (true, false, Some(c)),
                })
            } else {
                let r = match slot.lock().await.as_mut() {
                    Some(s) => s.poll().await,
                    None => Ok(dl::Poll::Expired),
                };
                r.map(|p| match p {
                    dl::Poll::Waiting => (false, false, None),
                    dl::Poll::Scanned => (true, false, None),
                    dl::Poll::Expired => (false, true, None),
                    dl::Poll::Done(c) => (true, false, Some(c)),
                })
            };
            on_ui(move |app| {
                app.qr_polling.set(false);
                if app.qr_gen.get() != gen {
                    return;
                }
                let Some(ui) = app.ui.upgrade() else { return };
                match result {
                    Ok((_, _, Some(cookie))) => {
                        app.qr_close();
                        app.login_done(site, cookie);
                    }
                    Ok((_, true, None)) => {
                        app.qr_timer.stop();
                        ui.set_qr_expired(true);
                        ui.set_qr_scanned(false);
                        ui.set_qr_status("二维码已过期".into());
                    }
                    Ok((true, _, None)) => {
                        ui.set_qr_scanned(true);
                        ui.set_qr_status(format!("已扫码，请在{}里确认", ui.get_qr_app()).into());
                    }
                    Ok(_) => {}
                    // Douyu's confirmation failures are final; a dropped poll is retried.
                    Err(e) if e.to_string().contains('请') => {
                        app.qr_timer.stop();
                        ui.set_qr_expired(true);
                        ui.set_qr_status(format!("{e}").into());
                    }
                    Err(e) => log::warn!("qr poll: {e:#}"),
                }
            });
        });
    }

    fn qr_close(&self) {
        if self.qr_from_page.replace(false) {
            java::close_login();
        }
        self.qr_timer.stop();
        self.qr_gen.set(self.qr_gen.get() + 1);
        if let Some(ui) = self.ui.upgrade() {
            if ui.get_page() == 5 {
                ui.set_page(self.qr_return.get());
                self.acc_fill();
                // Logged in from a search that needed it: search again.
                if self.qr_return.get() == 2 && ui.get_search_login() && !self.store.borrow().data.settings.douyin_cookie.is_empty() {
                    self.search();
                }
            }
        }
    }

    fn qr_save(&self) {
        let text = self.qr_text.borrow().clone();
        let name = format!("NeatLive-{}-login-{}.png", self.qr_site.get(), now_ms() / 1000);
        if self.qr_from_page.get() {
            if java::save_picture(&text, &name) {
                self.toast("已保存到相册，在 App 的扫一扫里从相册选它");
            } else {
                self.toast("保存失败，可以直接截图");
            }
            return;
        }
        let Ok(code) = qrcode::QrCode::new(text.as_bytes()) else { return };
        let n = code.width();
        let dark: Vec<u8> = code.to_colors().iter().map(|c| u8::from(*c == qrcode::Color::Dark)).collect();
        if java::save_qr(&dark, n, &name) {
            self.toast("已保存到相册，在 App 的扫一扫里从相册选它");
        } else {
            self.toast("保存失败，可以直接截图");
        }
    }

    /// The same site's web login instead.
    fn qr_web(&self) {
        self.login_via.set("web");
        if self.qr_from_page.get() {
            java::show_login(OPEN_LOGIN_JS);
            return;
        }
        let site = self.qr_site.get();
        self.qr_close();
        java::open_login(site, &login_page(site));
    }

    fn login_done(&self, site: &str, cookie: String) {
        if cookie.is_empty() {
            self.toast("没有登录");
            return;
        }
        if site == "bilibili" {
            rt().spawn(async move {
                let r = live_core::sites::bilibili::login::account(&cookie).await;
                on_ui(move |app| match r {
                    Ok(Some(acc)) => {
                        if let Some(s) = app.site_by_id("bilibili") {
                            s.set_account(&cookie, acc.uid);
                        }
                        app.set_setting(|s| {
                            s.bili_cookie = cookie;
                            s.bili_uid = acc.uid;
                            s.bili_name = acc.name;
                            s.bili_face = acc.face;
                        });
                        app.logged_in(0);
                        app.toast("哔哩哔哩已登录");
                    }
                    Ok(None) => app.toast("哔哩哔哩没有登录成功，再试一次"),
                    Err(e) => app.toast(&format!("登录检查失败：{e:#}")),
                });
            });
            return;
        }
        if let Some(s) = self.site_by_id(site) {
            s.set_account(&cookie, 0);
        }
        let name = short_name(site);
        self.set_setting(|s| match site {
            "douyu" => s.douyu_cookie = cookie,
            "douyin" => s.douyin_cookie = cookie,
            _ => s.kuaishou_cookie = cookie,
        });
        let i = ACCOUNT_SITES.iter().position(|x| *x == site).unwrap_or(3);
        self.logged_in(i);
        self.toast(&format!("{name}已登录"));
        // Douyin and Kuaishou tell who it is only when asked.
        if matches!(site, "douyin" | "kuaishou") {
            self.check_accounts(Some(i), false);
        }
    }

    /// A fresh login: remember when and how, and that it works.
    fn logged_in(&self, i: usize) {
        let via = self.login_via.get();
        self.set_setting(|s| {
            let a = s.accounts.entry(ACCOUNT_SITES[i].to_string()).or_default();
            *a = neat_shared::store::AccountInfo { login_at: now_secs(), via: via.into(), ..Default::default() };
        });
        self.acc.borrow_mut()[i] = (1, now_secs());
        self.show_accounts();
        self.acc_fill();
        if let Some(ui) = self.ui.upgrade() {
            if ui.get_page() == 6 && self.acc_row.get() == i {
                self.acc_open(i);
            }
        }
    }

    fn logout(&self, i: usize) {
        let id = ACCOUNT_SITES[i];
        if let Some(s) = self.site_by_id(id) {
            s.set_account("", 0);
        }
        self.set_setting(|s| match id {
            "bilibili" => {
                s.bili_cookie.clear();
                s.bili_uid = 0;
                s.bili_name.clear();
                s.bili_face.clear();
            }
            "douyu" => s.douyu_cookie.clear(),
            "douyin" => s.douyin_cookie.clear(),
            _ => s.kuaishou_cookie.clear(),
        });
        java::clear_web_cookies(id);
        self.set_setting(|s| {
            s.accounts.remove(id);
        });
        self.acc.borrow_mut()[i] = (0, 0);
        if let Some(ui) = self.ui.upgrade() {
            if ui.get_page() == 6 {
                ui.set_page(0);
            }
        }
        self.show_accounts();
        self.toast("已退出登录");
    }

    fn stop_retry(&self) {
        self.retries.set(0);
        self.retry_timer.stop();
    }

    /// The stream broke off: try again after a growing pause, every second
    /// try with fresh addresses (they expire), and give up after six.
    fn stream_lost(&self, why: &str) {
        let Some(ui) = self.ui.upgrade() else { return };
        if ui.get_page() != 1 || self.room.borrow().is_none() || ui.get_paused() || self.hidden.get() {
            return;
        }
        ui.set_playing(false);
        let n = self.retries.get() + 1;
        if n > 6 {
            ui.set_status(format!("{why}，点刷新重试").into());
            return;
        }
        self.retries.set(n);
        let wait = [1, 2, 4, 6, 10, 15][n as usize - 1];
        ui.set_status(format!("{why}，{wait} 秒后重连（第 {n} 次）").into());
        let gen = self.room_gen.load(Ordering::SeqCst);
        self.retry_timer.start(slint::TimerMode::SingleShot, Duration::from_secs(wait), move || {
            on_ui(move |app| {
                if app.room_gen.load(Ordering::SeqCst) != gen {
                    return;
                }
                if let Some(ui) = app.ui.upgrade() {
                    ui.set_status("正在重连…".into());
                    if n % 2 == 0 {
                        app.pick_quality(ui.get_quality() as usize);
                    } else {
                        app.replay();
                    }
                }
            });
        });
    }

    fn java_event(&self, e: Vec<String>) {
        let Some(ui) = self.ui.upgrade() else { return };
        match e.first().map(String::as_str) {
            Some("pip") => {
                let on = e.get(1).is_some_and(|v| v == "1");
                ui.set_pip(on);
                if on {
                    ui.set_menu(0);
                    ui.set_sheet(0);
                }
            }
            Some("verified") => {
                let cookie = e.get(2).cloned().unwrap_or_default();
                self.verified(cookie);
            }
            Some("login") => {
                let site = e.get(1).cloned().unwrap_or_default();
                let cookie = e.get(2).cloned().unwrap_or_default();
                // The hidden page is done; so is the QR page using it.
                if self.qr_from_page.get() && self.qr_site.get() == site.as_str() {
                    self.qr_from_page.set(false);
                    self.qr_close();
                }
                self.login_done(&site, cookie);
            }
            // 扫码登录 picked in a web login.
            Some("qr") => match e.get(1).map(String::as_str) {
                Some("bilibili") => self.qr_open("bilibili"),
                Some("douyu") => self.qr_open("douyu"),
                _ => {}
            },
            Some("qrimg") => self.qr_page_picture(&e[1], e.get(2).cloned().unwrap_or_default()),
            Some("qrpage") => self.qr_page_news(&e[1], e.get(2).map_or("", String::as_str)),
            Some("log") => log::info!("java: {}", e[1..].join(" ")),
            Some("pip-play") => self.toggle_pause(),
            _ => {}
        }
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
        java::set_pip_paused(false);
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
        java::set_pip_paused(paused);
        if let Some(p) = self.player.borrow().as_ref() {
            let _ = p.set_pause(paused);
        }
    }

    /// 截图: the frame at the stream's own size when mpv can give it, else
    /// the frame as drawn (frames the hardware decoder hands straight to the
    /// screen can't be read back by mpv).
    fn screenshot(&self) {
        let Some(snap) = self.player.borrow().as_ref().map(|p| p.snapshotter()) else { return };
        std::thread::spawn(move || match snap.grab() {
            Ok(frame) => save_shot(frame),
            Err(e) => {
                log::info!("screenshot-raw: {e:#}; reading the drawn frame");
                on_ui(|app| {
                    app.capture_wanted.set(true);
                    if let Some(ui) = app.ui.upgrade() {
                        ui.window().request_redraw();
                    }
                });
            }
        });
    }

    /// 画面比例: 适应, 填满, 拉伸, 16:9, 4:3. Saved in settings as `aspect`,
    /// which the desktop app shares for 0 fit, 1 stretch, 2 fill.
    fn set_ratio(&self, i: i32) {
        let aspect = match i {
            1 => 2,
            2 => 1,
            n => n.clamp(0, 4),
        };
        self.set_setting(|s| s.aspect = aspect);
        self.show_ratio(i);
    }

    fn show_ratio(&self, i: i32) {
        use mpv_player::Fit;
        let fit = match i {
            1 => Fit::Fill,
            2 => Fit::Stretch,
            3 => Fit::Aspect(16, 9),
            4 => Fit::Aspect(4, 3),
            _ => Fit::Fit,
        };
        self.fit.set(fit);
        if let Some(p) = self.player.borrow().as_ref() {
            p.set_fit(fit);
        }
        if let Some(ui) = self.ui.upgrade() {
            ui.set_ratio(i);
            ui.window().request_redraw();
        }
    }

    /// 定时关闭: playback stops after `minutes`; 0 turns it off.
    fn set_sleep(&self, minutes: i32) {
        let Some(ui) = self.ui.upgrade() else { return };
        ui.set_sleep_minutes(minutes);
        if minutes <= 0 {
            self.sleep_at.set(None);
            self.sleep_timer.stop();
            ui.set_sleep_left("".into());
            return;
        }
        self.sleep_at.set(Some(std::time::Instant::now() + Duration::from_secs(minutes as u64 * 60)));
        self.sleep_tick();
        self.sleep_timer.start(slint::TimerMode::Repeated, Duration::from_secs(1), || {
            APP.with(|a| {
                if let Some(app) = a.borrow().as_ref() {
                    app.sleep_tick();
                }
            })
        });
    }

    fn sleep_tick(&self) {
        let (Some(at), Some(ui)) = (self.sleep_at.get(), self.ui.upgrade()) else { return };
        let left = at.saturating_duration_since(std::time::Instant::now()).as_secs();
        if left == 0 {
            self.set_sleep(0);
            if self.room.borrow().is_some() {
                self.leave_room();
                self.toast("定时关闭：已停止播放");
            }
            return;
        }
        ui.set_sleep_left(format!("剩余 {}:{:02}", left / 60, left % 60).into());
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
        // Fullscreen hides the status bar and the gesture bar.
        let full = WindowManagerFlags::FULLSCREEN;
        if on {
            window_flags(&self.android, full, WindowManagerFlags::empty());
        } else {
            window_flags(&self.android, WindowManagerFlags::empty(), full);
        }
        java::set_immersive(on);
    }
}

/// Window flags go through Java (see java::set_window_flags): android-activity's
/// own setter deadlocks against input delivery.
fn window_flags(_app: &slint::android::AndroidApp, add: WindowManagerFlags, remove: WindowManagerFlags) {
    java::set_window_flags(add.bits(), remove.bits());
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

/// The 账号 rows in 我的, in order.
const ACCOUNT_SITES: [&str; 4] = ["bilibili", "douyu", "douyin", "kuaishou"];
const ACCOUNT_NAMES: [&str; 4] = ["哔哩哔哩", "斗鱼", "抖音", "快手"];

/// A desktop browser: the platforms' computer login pages offer password
/// and SMS login, which their phone pages hand off to their own apps.
/// Douyin search must claim the same browser as its login page.
const DESKTOP_UA: &str = live_core::sites::douyin::SEARCH_UA;

/// Clicks the page's own "登录" button until a login dialog shows (Kuaishou
/// opens on its live page without one).
const OPEN_LOGIN_JS: &str = r#"(function () {
  if (window.top !== window || window.__nlLogin) return;
  window.__nlLogin = 1;
  var tries = 0;
  var timer = setInterval(function () {
    tries++;
    // Stop once a login form shows (words of one hidden in the page don't count).
    var leaves = Array.prototype.filter.call(document.querySelectorAll('button,a,div,span,p'), function (e) {
      return e.childElementCount === 0 && e.offsetParent !== null;
    });
    var open = leaves.some(function (e) { return /APP登录|扫码登录|扫一扫|验证码登录|密码登录/.test(e.textContent); });
    if (tries > 40 || open) { clearInterval(timer); return; }
    var hit = leaves.find(function (e) { return e.textContent.trim() === '登录'; });
    if (hit) hit.click();
  }, 500);
})();"#;

/// Runs in the hidden page, after the site's own scripts have warmed it up:
/// asks the site's QR login API (from the page, so its checks see a normal
/// browser) and reports back through NeatLiveQr.post as JSON lines:
/// NeatLiveQr.qr(picture), then {t:"scanned"} {t:"expired"} {t:"verify"} {t:"error",msg}.
/// Once confirmed the page carries the login cookies; the app's cookie watch
/// finishes from there.
/// Douyin's own login page: it shows a QR code to a wide window, checks
/// the scan itself and goes on to the site once confirmed.
const DOUYIN_QR_URL: &str = "https://www.douyin.com/login_page?service=https%3A%2F%2Fwww.douyin.com";

/// Hands that page's QR code and its state to the app.
const DOUYIN_QR_JS: &str = r#"(function () {
  if (window.top !== window || window.__nlQr) return;
  var say = function (o) { if (window.NeatLiveQr) NeatLiveQr.post(JSON.stringify(o)); };
  var last = '', state = '', seen = false;
  function tell(s) { if (s !== state) { state = s; say({ t: s }); } }
  window.__nlQr = { start: function () { location.reload(); } };
  setInterval(function () {
    if (!window.NeatLiveQr || !document.body) return;
    var body = document.body.innerText;
    if (/身份验证|安全验证|短信验证/.test(body)) { tell('verify'); return; }
    var img = Array.prototype.find.call(document.images, function (e) {
      var b = e.getBoundingClientRect();
      return (e.src || '').indexOf('data:image') === 0 && b.width >= 100 && Math.abs(b.width - b.height) < 4;
    });
    if (!img) return;
    seen = true;
    if (img.src !== last) { last = img.src; state = ''; NeatLiveQr.qr(img.src); }
    var p = img;
    for (var i = 0; i < 5 && p.parentElement; i++) p = p.parentElement;
    var text = p.innerText || '';
    if (/失效|过期|刷新/.test(text)) tell('expired');
    else if (/扫码成功|已扫码|确认登录|请在手机上确认/.test(text)) tell('scanned');
  }, 800);
})();"#;

const KUAISHOU_QR_JS: &str = r#"(function () {
  if (window.top !== window || window.__nlQr) return;
  var say = function (o) { if (window.NeatLiveQr) NeatLiveQr.post(JSON.stringify(o)); };
  var id = 'https://id.kuaishou.com';
  var sid = 'kuaishou.live.web';
  var gen = 0;
  function post(path, body) {
    return fetch(id + path, { method: 'POST', credentials: 'include', body: new URLSearchParams(body) }).then(function (r) { return r.json(); });
  }
  function start() {
    var g = ++gen;
    post('/rest/c/infra/ks/qr/start', { sid: sid }).then(function (j) {
      if (g !== gen) return;
      if (j.result !== 1 || !j.imageData) { say({ t: 'error', msg: j.error_msg || '没有拿到二维码' }); return; }
      NeatLiveQr.qr('data:image/png;base64,' + j.imageData);
      wait(g, j, '/rest/c/infra/ks/qr/scanResult', function () {
        say({ t: 'scanned' });
        wait(g, j, '/rest/c/infra/ks/qr/acceptResult', function (a) {
          say({ t: 'confirmed' });
          post('/pass/kuaishou/login/qr/callback', { qrToken: a.qrToken, sid: sid }).then(function (c) {
            // Names only: the values are the login.
            say({ t: 'log', msg: 'callback ' + c.result + ' ' + Object.keys(c).join(',') });
            if (c.result !== 1) { say({ t: 'error', msg: c.error_msg || ('登录没有完成 ' + c.result) }); return; }
            // The login lives on id.kuaishou.com; the live site gets its own
            // cookies by trading the site's auth token.
            var at = c[sid + '.at'] || c.authToken;
            if (!at) { location.reload(); return; }
            return fetch('/rest/infra/sts?' + new URLSearchParams({ authToken: at, sid: sid, followUrl: location.href }), { credentials: 'include' })
              .then(function (r) {
                say({ t: 'log', msg: 'sts ' + r.status + ' userId cookie ' + (document.cookie.indexOf('userId=') >= 0) });
                location.reload();
              });
          }).catch(function (e) { say({ t: 'error', msg: String(e.message || e) }); });
        });
      });
    }).catch(function (e) { if (g === gen) say({ t: 'error', msg: String(e.message || e) }); });
  }
  // Both answer once something happens or after a long wait; ask again until the code expires.
  function wait(g, qr, path, then) {
    if (g !== gen) return;
    if (qr.expireTime && Date.now() > qr.expireTime) { say({ t: 'expired' }); return; }
    post(path, { qrLoginToken: qr.qrLoginToken, qrLoginSignature: qr.qrLoginSignature, sid: sid }).then(function (j) {
      if (g !== gen) return;
      if (j.result !== 1 && j.result !== 0) say({ t: 'log', msg: path.split('/').pop() + ' ' + j.result });
      if (j.result === 1) { then(j); return; }
      if (j.result === 707 || /过期|失效/.test(j.error_msg || '')) { say({ t: 'expired' }); return; }
      setTimeout(function () { wait(g, qr, path, then); }, 1000);
    }).catch(function () { setTimeout(function () { wait(g, qr, path, then); }, 2000); });
  }
  window.__nlQr = { start: start };
  if (document.cookie.indexOf('userId=') < 0) setTimeout(start, 2500);
})();"#;

fn login_page(site: &str) -> java::Login {
    let base = java::Login { title: "", url: "", cookie_urls: "", done_key: "", user_agent: DESKTOP_UA, script: "" };
    match site {
        "bilibili" => java::Login {
            title: "登录哔哩哔哩",
            // The phone page: password and SMS login on one narrow screen.
            url: "https://passport.bilibili.com/h5-app/passport/login",
            cookie_urls: "https://www.bilibili.com/ https://passport.bilibili.com/ https://m.bilibili.com/",
            done_key: "SESSDATA",
            user_agent: "",
            ..base
        },
        "douyu" => java::Login {
            title: "登录斗鱼",
            // The site's own login dialog offers phone login; the passport
            // page alone shows only a QR code.
            url: "https://m.douyu.com/",
            cookie_urls: "https://www.douyu.com/ https://m.douyu.com/ https://passport.douyu.com/",
            user_agent: "",
            done_key: "acf_auth",
            script: OPEN_LOGIN_JS,
            ..base
        },
        "douyin" => java::Login {
            title: "登录抖音",
            url: "https://www.douyin.com/",
            cookie_urls: "https://live.douyin.com/ https://www.douyin.com/",
            done_key: "sessionid",
            script: OPEN_LOGIN_JS,
            ..base
        },
        _ => java::Login {
            title: "登录快手",
            url: "https://live.kuaishou.com/",
            cookie_urls: "https://live.kuaishou.com/",
            done_key: "userId",
            script: OPEN_LOGIN_JS,
            ..base
        },
    }
}

/// A QR code as a crisp image, 6 px a module, no quiet zone (the page draws
/// a white frame).
fn qr_image(text: &str) -> anyhow::Result<slint::Image> {
    let code = qrcode::QrCode::new(text.as_bytes())?;
    let n = code.width();
    let scale = 6usize;
    let size = n * scale;
    let mut buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(size as u32, size as u32);
    let colors = code.to_colors();
    let px = buf.make_mut_slice();
    for y in 0..size {
        for x in 0..size {
            let v = if colors[(y / scale) * n + x / scale] == qrcode::Color::Dark { 0x11 } else { 0xFF };
            px[y * size + x] = slint::Rgba8Pixel { r: v, g: v, b: v, a: 255 };
        }
    }
    Ok(slint::Image::from_rgba8(buf))
}

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

/// 硬件解码 as set in 我的, for the player made later on the render thread.
static HWDEC: AtomicBool = AtomicBool::new(true);

/// Places chips (text plus the × button, 34 tall, 8 apart) in rows across
/// `width`; returns their places and the total height. Widths are
/// estimated like the danmaku's: CJK one em, ASCII about 0.6 em at 14 px.
fn wrap_chips(list: &[String], width: f32) -> (Vec<ShieldItem>, f32) {
    let mut out = Vec::new();
    let (mut x, mut y) = (0.0f32, 0.0f32);
    for t in list {
        let text: f32 = t.chars().map(|c| if c.is_ascii() { 0.62 } else { 1.0 }).sum::<f32>() * 14.0;
        let w = (text + 48.0).min(width);
        if x > 0.0 && x + w > width {
            x = 0.0;
            y += 42.0;
        }
        out.push(ShieldItem { text: t.into(), x, y });
        x += w + 8.0;
    }
    (out, if list.is_empty() { 0.0 } else { y + 34.0 })
}

/// The phone's trusted CA certificates as one PEM file, for mpv's HTTPS.
static CA_FILE: OnceLock<String> = OnceLock::new();

/// mpv checks HTTPS certificates, but its TLS library (mbedtls) only reads
/// one bundle file and Android keeps its CAs one file each. Gather the
/// system's into files/cacert.pem (rewritten each start, so it follows
/// system updates) and return its path.
fn system_ca_bundle(dir: &std::path::Path) -> Option<String> {
    const BEGIN: &str = "-----BEGIN CERTIFICATE-----";
    const END: &str = "-----END CERTIFICATE-----";
    // Android 14+ updates its CAs through this module; older versions keep them in /system.
    for src in ["/apex/com.android.conscrypt/cacerts", "/system/etc/security/cacerts"] {
        let Ok(entries) = std::fs::read_dir(src) else { continue };
        let mut pem = String::new();
        let mut count = 0;
        for e in entries.flatten() {
            let Ok(text) = std::fs::read_to_string(e.path()) else { continue };
            // Each file holds the PEM block, then a readable dump of it: keep the block.
            let mut rest = text.as_str();
            while let Some(b) = rest.find(BEGIN) {
                let Some(len) = rest[b..].find(END) else { break };
                pem.push_str(&rest[b..b + len + END.len()]);
                pem.push('\n');
                count += 1;
                rest = &rest[b + len + END.len()..];
            }
        }
        if count == 0 {
            continue;
        }
        let path = dir.join("cacert.pem");
        if let Err(e) = std::fs::create_dir_all(dir).and_then(|_| std::fs::write(&path, pem)) {
            log::error!("writing CA bundle: {e}");
            return None;
        }
        log::info!("{count} CA certificates from {src}");
        return path.to_str().map(str::to_owned);
    }
    None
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
                if let Some(p) = app.player.borrow().as_ref().filter(|p| !p.attached()) {
                    // Back on screen: draw with the new window, and start the
                    // stream again (it stood still while away).
                    if let slint::GraphicsAPI::NativeOpenGL { get_proc_address } = api {
                        if let Err(e) = p.attach_gl(get_proc_address) {
                            log::error!("mpv attach: {e:#}");
                        }
                    }
                    let _ = p.set_property(c"vid", "auto");
                    app.hidden.set(false);
                    let a = app.clone();
                    slint::Timer::single_shot(Duration::ZERO, move || {
                        if a.room.borrow().is_some() && a.ui.upgrade().is_some_and(|u| !u.get_paused()) {
                            a.replay();
                        }
                    });
                }
                if app.player.borrow().is_none() {
                    let slint::GraphicsAPI::NativeOpenGL { get_proc_address } = api else {
                        ui.set_status("渲染接口不是 OpenGL，无法播放".into());
                        return;
                    };
                    match Player::new(get_proc_address) {
                        Ok(p) => {
                            if !HWDEC.load(Ordering::Relaxed) {
                                let _ = p.set_property(c"hwdec", "no");
                            }
                            if let Some(ca) = CA_FILE.get() {
                                if let Err(e) = p.set_property(c"tls-ca-file", ca) {
                                    log::error!("tls-ca-file: {e:#}");
                                }
                            }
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
                            p.set_fit(app.fit.get());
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
                // In the window already: the hint is for going in.
                if !ui.get_tiny() && w > 0 && h > 0 && app.pip_rect.get() != (x, y, x + w, y + h) {
                    app.pip_rect.set((x, y, x + w, y + h));
                    java::set_pip_video((0, 0), (x, y, x + w, y + h));
                }
                if let Some(p) = app.player.borrow().as_ref() {
                    if w > 0 && h > 0 {
                        if let Err(e) = p.render_into(x, y, w, h, size.height as i32) {
                            log::error!("render: {e:#}");
                        }
                        if app.capture_wanted.take() {
                            match p.capture() {
                                Ok(frame) => {
                                    std::thread::spawn(move || save_shot(frame));
                                }
                                Err(e) => {
                                    let msg = format!("截图失败：{e:#}");
                                    on_ui(move |app| app.toast(&msg));
                                }
                            }
                        }
                    }
                }
            }
            slint::RenderingState::RenderingTeardown => {
                // The window is going away (the app left the screen). mpv
                // stays; only its drawing goes, and the sound stops until
                // the app is back.
                app.hidden.set(true);
                app.retry_timer.stop();
                if let Some(p) = app.player.borrow().as_ref() {
                    p.detach_gl();
                    let _ = p.stop();
                }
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
                    self.stop_retry();
                    if ui.get_page() == 1 {
                        ui.set_playing(true);
                    }
                }
                Event::VideoSize { width, height } => {
                    let hw = self.player.borrow().as_ref().and_then(|p| p.get_string(c"hwdec-current")).unwrap_or_default();
                    log::info!("video {width}x{height} hwdec-current={hw}");
                    java::set_pip_video((width as i32, height as i32), self.pip_rect.get());
                }
                Event::Error(s) => {
                    log::error!("player: {s}");
                    self.stream_lost("播放出错");
                }
                Event::EndOfFile => self.stream_lost("连接中断"),
                _ => {}
            }
        }
    }
}

// ---------- Formatting (the rest is in neat_shared::fmt) ----------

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

/// How long ago, as a phone says it: 刚刚, 5 分钟前, 3 小时前, 2 天前, then
/// the date (12-03).
fn ago(secs: i64) -> String {
    match secs {
        s if s < 60 => "刚刚".into(),
        s if s < 3600 => format!("{} 分钟前", s / 60),
        s if s < 86400 => format!("{} 小时前", s / 3600),
        s if s < 7 * 86400 => format!("{} 天前", s / 86400),
        s => {
            // Civil date from days since 1970 (Howard Hinnant's algorithm), UTC+8.
            let days = (now_secs() - s + 8 * 3600).div_euclid(86400);
            let z = days + 719_468;
            let era = z.div_euclid(146_097);
            let doe = z - era * 146_097;
            let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
            let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
            let mp = (5 * doy + 2) / 153;
            let d = doy - (153 * mp + 2) / 5 + 1;
            let m = if mp < 10 { mp + 3 } else { mp - 9 };
            format!("{m:02}-{d:02}")
        }
    }
}

fn initial(name: &str) -> String {
    name.chars().next().map(|c| c.to_uppercase().collect()).unwrap_or_default()
}

