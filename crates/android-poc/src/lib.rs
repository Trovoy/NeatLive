//! NeatLive on Android phones: home (recommended rooms per platform), the
//! room in portrait, and the room in landscape fullscreen. The screens come
//! from ui/phone.slint, which reuses the desktop's theme and components.
//!
//! Build: cargo apk build -p neat-live-android --release --target aarch64-linux-android
//! (needs ANDROID_HOME, ANDROID_NDK_ROOT and libmpv.so from
//! tools/build-libmpv-android.sh in third_party/mpv-android).
#![cfg(target_os = "android")]

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use live_core::{
    DanmakuEvent, LiveAnchorItem, LiveCategory, LiveMessage, LivePlayQuality, LiveRoomDetail, LiveRoomItem, LiveSite,
    LiveSubCategory, PageResult,
};
use mpv_player::{Event, Player};
use neat_shared::fmt::{format_online, name_hue, short_name, tint_for};
use neat_shared::images;
use neat_shared::lines::preferred_quality;
use neat_shared::shield::Shield;
use neat_shared::store::{now_secs, Follow, HistoryEntry, Store};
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
}

#[unsafe(no_mangle)]
fn android_main(android: slint::android::AndroidApp) {
    android_logger::init_once(android_logger::Config::default().with_max_level(log::LevelFilter::Info).with_tag("neatlive"));
    std::panic::set_hook(Box::new(|info| log::error!("panic: {info}")));
    hand_vm_to_ffmpeg(&android);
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
    app.show_settings();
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
    ui.on_open_search_room(move |i| a.open_card(SEARCH, i as usize));
    let a = app.clone();
    ui.on_open_search_anchor(move |i| a.open_search_anchor(i as usize));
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
                        if page == 1 {
                            app.set_feed_status(
                                k,
                                match k {
                                    HOME => "加载失败，点右上角刷新重试",
                                    AREA => "加载失败，点右上角刷新重试",
                                    _ => "搜索失败，换个关键词或稍后再试",
                                },
                            );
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
        let site = f.site.borrow().as_ref().map(|s| short_name(s.id())).unwrap_or_default();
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
        self.start_feed(SEARCH, self.sites[i].clone(), source, "正在搜索…");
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
        self.open_saved(&site, &a.room_id, &a.user_name, "", &a.avatar, "");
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
                        if let Some((_, cur)) = app.current.borrow_mut().as_mut() {
                            cur.user_name = d.user_name.clone();
                            cur.avatar = d.user_avatar.clone();
                            cur.title = d.title.clone();
                        }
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
                if self.blocked(&user_name, &message) {
                    return;
                }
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
    }

    // ---------- Follows and history ----------

    /// Lists the follows: live first, then not yet known, then offline,
    /// each in the order they were followed.
    fn rebuild_follows(&self) {
        let state = self.follow_state.borrow();
        let mut order = self.store.borrow().data.follows.clone();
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

