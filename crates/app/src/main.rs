#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod images;
mod multi_player;
mod player;
mod store;
mod chrome;
mod lines;
mod settings_index;
mod tray;
mod sync;
mod weblogin;
mod instance;
mod secret;
mod bundled_mpv;
mod traymenu;
mod winsys;
#[cfg(test)]
mod release_privacy_tests;

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use live_core::sites::{bilibili, iptv};
use live_core::{
    DanmakuEvent, LiveCategory, LiveMessage, LivePlayQuality, LiveRoomDetail, LiveRoomItem, LiveSite,
    LiveSubCategory, Rgb,
};
use slint::{Color, ComponentHandle, Image, Model, ModelRc, SharedString, VecModel, Weak};
use tokio::runtime::Runtime;
use tokio::task::JoinHandle;

use images::Generation;
use mpv_player::Event;
use store::{Follow, HistoryEntry, Store};

slint::include_modules!();

/// Lines kept in the chat list (also how far back the wheel can scroll).
/// Every line is laid out each frame a new one slides in, so more than
/// this made new lines arrive less smoothly.
const CHAT_LIMIT: usize = 150;
/// Lines kept while the list is held still; older ones are dropped.
const BACKLOG_LIMIT: usize = 2000;
/// The same words within this long become one line with a count.
const MERGE_MS: i32 = 10_000;
const LANES: usize = 32;

enum Feed {
    Recommend,
    Search(String),
    /// A sub-category of the home platform, with the index of its group.
    Category(usize, LiveSubCategory),
}

/// A complete transfer from another device, waiting to be accepted.
struct SyncOffer {
    from: String,
    kind: sync::Kind,
    items: Vec<serde_json::Value>,
    /// The sender asked to replace what is here (only done if accepted so).
    overwrite: bool,
}

impl SyncOffer {
    fn what(&self) -> String {
        format!("{} {} 条", self.kind.label(), self.items.len())
    }
}

struct RoomState {
    site: Arc<dyn LiveSite>,
    detail: LiveRoomDetail,
    qualities: Vec<LivePlayQuality>,
    urls: Vec<String>,
    headers: Vec<(String, String)>,
    danmaku_task: Option<JoinHandle<()>>,
    /// Per lane: (start ms, estimated width px) of the newest item.
    lanes: Vec<(i32, f32)>,
}

impl Drop for RoomState {
    fn drop(&mut self) {
        if let Some(t) = self.danmaku_task.take() {
            t.abort();
        }
    }
}

struct App {
    ui: Weak<AppWindow>,
    rt: Runtime,
    sites: Vec<Arc<dyn LiveSite>>,
    /// The platforms shown as tabs (home, categories), in the user's order.
    shown: RefCell<Vec<Arc<dyn LiveSite>>>,
    rooms: Rc<VecModel<RoomItem>>,
    chat: Rc<VecModel<ChatMsg>>,
    /// Chat that arrived while scrolling was paused.
    chat_backlog: RefCell<Vec<ChatMsg>>,
    danmaku: Rc<VecModel<DanmakuItem>>,
    follows: Rc<VecModel<AnchorItem>>,
    /// Streamer search results (home page, search, “主播”).
    anchors: Rc<VecModel<AnchorItem>>,
    history: Rc<VecModel<AnchorItem>>,
    feed: RefCell<Feed>,
    page: RefCell<u32>,
    home_gen: Generation,
    room_gen: Generation,
    room: RefCell<Option<RoomState>>,
    /// The room being shown (platform and id), kept from the moment it is
    /// opened: refreshing uses it, never the home page's platform, and works
    /// even when the room's detail failed to load.
    room_target: RefCell<Option<(Arc<dyn LiveSite>, String)>>,
    store: RefCell<Store>,
    /// Automatic reconnect attempts since playback last started.
    retries: Cell<u32>,
    follows_gen: Generation,
    // Categories page
    cat_rooms: Rc<VecModel<RoomItem>>,
    cat_page: RefCell<u32>,
    cat_gen: Generation,
    /// Site id the tree belongs to, and the tree (groups with children only).
    cat_tree: RefCell<(String, Vec<LiveCategory>)>,
    /// Category trees for the home page's chips, by platform id.
    home_cats: RefCell<std::collections::HashMap<String, Vec<LiveCategory>>>,
    home_cats_loading: RefCell<std::collections::HashSet<String>>,
    home_cat_width: Cell<f32>,
    cat_tree_gen: Generation,
    cat_subs: Rc<VecModel<SubCat>>,
    cat_sub: RefCell<Option<LiveSubCategory>>,
    // Settings-driven behaviour
    shield: RefCell<Shield>,
    shield_words: Rc<VecModel<SharedString>>,
    shield_users: Rc<VecModel<SharedString>>,
    exit_timer: slint::Timer,
    follow_timer: slint::Timer,
    super_chats: Rc<VecModel<ScItem>>,
    toast_timer: slint::Timer,
    qr_timer: slint::Timer,
    qr_gen: Cell<u64>,
    qr_key: RefCell<String>,
    qr_polling: Cell<bool>,
    /// The QR dialog is logging in to Douyu rather than Bilibili.
    qr_douyu: Cell<bool>,
    douyu_qr: Arc<tokio::sync::Mutex<Option<live_core::sites::douyu::login::QrSession>>>,
    iptv: Arc<iptv::Iptv>,
    tv_channels: RefCell<Vec<iptv::Channel>>,
    tv_view: Rc<VecModel<SubCat>>,
    tv_gen: Cell<u64>,
    /// URL of the playlist currently shown.
    tv_loaded: RefCell<String>,
    follow_filter: Rc<RefCell<FollowFilter>>,
    follow_view: Rc<slint::FilterModel<Rc<VecModel<AnchorItem>>, Box<dyn Fn(&AnchorItem) -> bool>>>,
    /// Live state per followed room from the last check; None before the first one.
    known_live: RefCell<Option<std::collections::HashMap<(String, String), bool>>>,
    // Multi-room viewing
    /// Followed rooms ticked for watching together, as (site, room id).
    picked: RefCell<Vec<(String, String)>>,
    multi: RefCell<Vec<MultiRoom>>,
    multi_tiles: Rc<VecModel<MultiTile>>,
    multi_next: Cell<i32>,
    /// Counts stream loads so a connect watchdog only fires for its own load.
    load_seq: Cell<u64>,
    /// The load the single-room watchdog is waiting on; events from any
    /// other load are stale and ignored.
    room_load: Cell<u64>,
    /// Counts quality picks: only the latest pick's addresses get played.
    quality_pick: Cell<u64>,
    /// Paused with the space key; resuming reloads the stream.
    paused: Cell<bool>,
    // Device sync
    lan: RefCell<Option<Arc<sync::Lan>>>,
    /// Pieces of a LAN transfer so far: (kind, overwrite, items). Nothing is
    /// changed until the last piece is in, so a transfer cut off half-way
    /// (or an overwrite whose later pieces never come) leaves the data as it was.
    sync_stage: RefCell<Option<(sync::Kind, bool, Vec<serde_json::Value>)>>,
    /// Recent message batches (time, count), for the messages-per-second note.
    chat_rate: RefCell<std::collections::VecDeque<(std::time::Instant, usize)>>,
    /// For each recently sent wording, when it started and who has sent it.
    chat_people: RefCell<std::collections::HashMap<String, (i32, std::collections::HashSet<String>)>>,
    /// Complete transfers waiting for the person to accept them, oldest first.
    sync_waiting: RefCell<std::collections::VecDeque<SyncOffer>>,
    lan_devices: Rc<VecModel<SyncDevice>>,
}

/// One cell of the multi-room page.
struct MultiRoom {
    id: i32,
    site: Arc<dyn LiveSite>,
    room_id: String,
    urls: Vec<String>,
    headers: Vec<(String, String)>,
    line: usize,
    retries: u32,
    /// Bumped on refresh so stale lookups are dropped.
    gen: u64,
    /// The load its connect watchdog waits on.
    load_seq: u64,
}

/// Most rooms watched together; each one decodes its own stream.
const MULTI_LIMIT: usize = 9;

/// Danmaku filter built from the keyword and user lists.
#[derive(Default)]
struct Shield {
    words: Vec<Matcher>,
    users: std::collections::HashSet<String>,
}

enum Matcher {
    Plain(String),
    Re(regex::Regex),
}

impl Shield {
    fn build(words: &[String], users: &[String]) -> Shield {
        let words = words
            .iter()
            .filter_map(|w| match w.strip_prefix('/').and_then(|r| r.strip_suffix('/')) {
                Some(re) if !re.is_empty() => regex::Regex::new(re).ok().map(Matcher::Re),
                _ => Some(Matcher::Plain(w.to_lowercase())),
            })
            .collect();
        Shield { words, users: users.iter().cloned().collect() }
    }

    fn blocks(&self, user: &str, text: &str) -> bool {
        if self.users.contains(user) {
            return true;
        }
        if self.words.is_empty() {
            return false;
        }
        let lower = text.to_lowercase();
        self.words.iter().any(|m| match m {
            Matcher::Plain(w) => lower.contains(w.as_str()),
            Matcher::Re(re) => re.is_match(text),
        })
    }
}

const AUTO_EXIT_MINUTES: [u64; 5] = [30, 60, 90, 120, 180];
const FOLLOW_INTERVAL_MINUTES: [u64; 5] = [5, 10, 20, 30, 60];

fn pick(table: &[u64], index: i32) -> u64 {
    table[(index.max(0) as usize).min(table.len() - 1)]
}

/// mpv properties for the current playback preferences.
fn player_options(ui: &AppWindow) -> Vec<(String, String)> {
    let p = ui.global::<Prefs>();
    let mut v: Vec<(String, String)> = vec![
        ("hwdec".into(), if p.get_hwdec() { "auto-safe" } else { "no" }.into()),
        ("keepaspect".into(), if p.get_aspect() == 1 { "no" } else { "yes" }.into()),
        ("panscan".into(), if p.get_aspect() == 2 { "1.0" } else { "0.0" }.into()),
    ];
    for line in p.get_mpv_options().lines() {
        let line = line.trim();
        if line.starts_with('#') {
            continue;
        }
        if let Some((k, val)) = line.split_once('=') {
            let k = k.trim().trim_start_matches("--");
            if !k.is_empty() {
                v.push((k.to_string(), val.trim().to_string()));
            }
        }
    }
    v
}

/// Index of the preferred quality in a best-first list.
fn preferred_quality(count: usize, pref: i32) -> usize {
    match (count, pref) {
        (0, _) => 0,
        (n, 1) => n / 2,
        (n, 2) => n - 1,
        _ => 0,
    }
}

/// True when a point lies on some connected monitor.
#[cfg(windows)]
fn on_screen(x: i32, y: i32) -> bool {
    #[repr(C)]
    struct Point {
        x: i32,
        y: i32,
    }
    #[link(name = "user32")]
    unsafe extern "system" {
        fn MonitorFromPoint(pt: Point, flags: u32) -> isize;
    }
    // MONITOR_DEFAULTTONULL = 0
    unsafe { MonitorFromPoint(Point { x, y }, 0) != 0 }
}

#[cfg(not(windows))]
fn on_screen(_x: i32, _y: i32) -> bool {
    true
}

/// Which room grid a feed request fills.
#[derive(Clone, Copy, PartialEq)]
enum Pane {
    Home,
    Cat,
}

fn pane_flags(ui: &AppWindow, p: Pane) -> (bool, bool) {
    match p {
        Pane::Home => (ui.get_loading(), ui.get_has_more()),
        Pane::Cat => (ui.get_cat_loading(), ui.get_cat_has_more()),
    }
}

fn set_pane_loading(ui: &AppWindow, p: Pane, v: bool) {
    match p {
        Pane::Home => ui.set_loading(v),
        Pane::Cat => ui.set_cat_loading(v),
    }
}

fn set_pane_has_more(ui: &AppWindow, p: Pane, v: bool) {
    match p {
        Pane::Home => ui.set_has_more(v),
        Pane::Cat => ui.set_cat_has_more(v),
    }
}

fn set_pane_error(ui: &AppWindow, p: Pane, e: SharedString) {
    match p {
        Pane::Home => ui.set_error(e),
        Pane::Cat => ui.set_cat_error(e),
    }
}

thread_local! {
    static APP: RefCell<Option<Rc<App>>> = const { RefCell::new(None) };
}

/// Run `f` on the UI thread with the app state (used from async tasks).
fn on_ui(f: impl FnOnce(&App, &AppWindow) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || {
        let app = APP.with(|a| a.borrow().clone());
        if let Some(app) = app {
            if let Some(ui) = app.ui.upgrade() {
                f(&app, &ui);
            }
        }
    });
}

fn short_name(id: &str) -> &'static str {
    match id {
        "huya" => "虎牙",
        "douyu" => "斗鱼",
        "bilibili" => "B站",
        "douyin" => "抖音",
        "kuaishou" => "快手",
        "iptv" => "电视",
        _ => "其他",
    }
}

const TINTS: [u32; 8] = [0xE2A27E, 0x97B6D6, 0xB9ABDD, 0xA4CCB0, 0xDFC27A, 0xDE9CA4, 0x8FC5C8, 0xC9B597];

fn tint_for(key: &str) -> Color {
    let h = key.bytes().fold(0u32, |a, b| a.wrapping_mul(31).wrapping_add(b as u32));
    let c = TINTS[(h as usize) % TINTS.len()];
    Color::from_rgb_u8((c >> 16) as u8, (c >> 8) as u8, c as u8)
}

/// Accent colours offered in settings (same order as Accents in settings.slint).
const ACCENTS: [u32; 6] = [0xFF9053, 0xEE728A, 0xB299FF, 0x719AFF, 0x43C5B0, 0x87CA68];

/// Whether Noto Sans SC is installed, for everyone or for this user.
fn noto_installed() -> bool {
    let mut dirs = vec![std::path::PathBuf::from(
        std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into()),
    )
    .join("Fonts")];
    if let Ok(l) = std::env::var("LOCALAPPDATA") {
        dirs.push(std::path::Path::new(&l).join("Microsoft\\Windows\\Fonts"));
    }
    dirs.iter().any(|d| {
        std::fs::read_dir(d).map_or(false, |rd| {
            rd.flatten().any(|e| {
                let n = e.file_name().to_string_lossy().to_lowercase();
                n.starts_with("notosanssc") || n.starts_with("noto sans sc")
            })
        })
    })
}

fn accent_color(i: i32) -> Color {
    let c = ACCENTS[i.clamp(0, ACCENTS.len() as i32 - 1) as usize];
    Color::from_rgb_u8((c >> 16) as u8, (c >> 8) as u8, c as u8)
}

/// Which of the six chat name colours a user gets (stable per name). FNV-1a,
/// scaled by its high bits: a plain ×31 hash taken mod 6 gave most Chinese
/// names the same colour.
fn name_hue(name: &str) -> i32 {
    let h = name.bytes().fold(0x811C_9DC5u32, |a, b| (a ^ b as u32).wrapping_mul(0x0100_0193));
    ((h as u64 * 6) >> 32) as i32
}

fn format_online(n: i64) -> String {
    match n {
        n if n >= 100_000_000 => trim_zero(format!("{:.1}", n as f64 / 1e8)) + "亿",
        n if n >= 10_000 => trim_zero(format!("{:.1}", n as f64 / 1e4)) + "万",
        n if n > 0 => n.to_string(),
        _ => String::new(),
    }
}

fn trim_zero(s: String) -> String {
    s.strip_suffix(".0").map(str::to_owned).unwrap_or(s)
}

/// Local wall-clock time: (year, month, day, hour, minute, second).
fn local_time() -> (u16, u16, u16, u16, u16, u16) {
    #[cfg(windows)]
    {
        #[repr(C)]
        struct SystemTime {
            year: u16,
            month: u16,
            dow: u16,
            day: u16,
            hour: u16,
            minute: u16,
            second: u16,
            ms: u16,
        }
        extern "system" {
            fn GetLocalTime(st: *mut SystemTime);
        }
        let mut st = SystemTime { year: 0, month: 0, dow: 0, day: 0, hour: 12, minute: 0, second: 0, ms: 0 };
        unsafe { GetLocalTime(&mut st) };
        (st.year, st.month, st.day, st.hour, st.minute, st.second)
    }
    #[cfg(not(windows))]
    {
        (1970, 1, 1, 12, 0, 0)
    }
}

/// A QR code as a crisp image (one module = 6 px, no quiet zone: the dialog draws a white frame).
fn qr_image(text: &str) -> anyhow::Result<Image> {
    let code = qrcode::QrCode::new(text.as_bytes())?;
    let n = code.width();
    let scale = 6usize;
    let size = n * scale;
    let mut buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(size as u32, size as u32);
    let colors = code.to_colors();
    let px = buf.make_mut_slice();
    for y in 0..size {
        for x in 0..size {
            let dark = colors[(y / scale) * n + x / scale] == qrcode::Color::Dark;
            let v = if dark { 0x11 } else { 0xFF };
            px[y * size + x] = slint::Rgba8Pixel { r: v, g: v, b: v, a: 255 };
        }
    }
    Ok(Image::from_rgba8(buf))
}

/// Where screenshots go: Pictures\NeatLive.
fn screenshot_dir() -> std::path::PathBuf {
    let home = std::env::var_os("USERPROFILE").map(std::path::PathBuf::from).unwrap_or_default();
    home.join("Pictures").join("NeatLive")
}

/// A file name piece that Windows accepts.
fn safe_name(s: &str) -> String {
    let cleaned: String = s
        .chars()
        .map(|c| if "\\/:*?\"<>|".contains(c) || c.is_control() { '_' } else { c })
        .collect();
    let cleaned = cleaned.trim().trim_end_matches('.').to_string();
    if cleaned.is_empty() { "直播".into() } else { cleaned.chars().take(40).collect() }
}

/// Profile text without HTML markup (some sites send rich-text intros).
/// Brings a string list model in line with `list` by single-row edits, so rows
/// that did not change keep their UI instances (and don't replay their fade-in).
/// Colours the native Windows 11 title bar to match the app (no-op on older Windows).
#[cfg(windows)]
fn style_title_bar(ui: &AppWindow, bg: Color, fg: Color, border: Color, dark: bool) -> bool {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    #[link(name = "dwmapi")]
    extern "system" {
        fn DwmSetWindowAttribute(hwnd: isize, attr: u32, value: *const std::ffi::c_void, size: u32) -> i32;
    }
    let handle = ui.window().window_handle();
    let Ok(h) = handle.window_handle() else { return false };
    let RawWindowHandle::Win32(w) = h.as_raw() else { return false };
    let hwnd = w.hwnd.get();
    let colorref = |c: Color| c.red() as u32 | (c.green() as u32) << 8 | (c.blue() as u32) << 16;
    // The theme's border is see-through; DWM ignores alpha and would paint it
    // solid (white in dark mode), so lay it over the background first.
    let a = border.alpha() as f32 / 255.0;
    let over = |f: u8, b: u8| (f as f32 * a + b as f32 * (1.0 - a)).round() as u8;
    let border = Color::from_rgb_u8(over(border.red(), bg.red()), over(border.green(), bg.green()), over(border.blue(), bg.blue()));
    const DARK_MODE: u32 = 20;
    const BORDER: u32 = 34;
    const CAPTION: u32 = 35;
    const TEXT: u32 = 36;
    // SAFETY: hwnd is our live top-level window; each value is a 4-byte int as DWM expects.
    unsafe {
        let d = dark as i32;
        DwmSetWindowAttribute(hwnd, DARK_MODE, &d as *const i32 as _, 4);
        for (attr, c) in [(CAPTION, bg), (TEXT, fg), (BORDER, border)] {
            let v = colorref(c);
            DwmSetWindowAttribute(hwnd, attr, &v as *const u32 as _, 4);
        }
    }
    true
}

#[cfg(not(windows))]
fn style_title_bar(_: &AppWindow, _: Color, _: Color, _: Color, _: bool) -> bool {
    true
}

fn sync_strings(model: &VecModel<SharedString>, list: &[String]) {
    let mut i = 0;
    while i < list.len() || i < model.row_count() {
        if i >= list.len() {
            model.remove(i);
        } else if i >= model.row_count() {
            model.push(list[i].as_str().into());
            i += 1;
        } else if model.row_data(i).as_deref() == Some(list[i].as_str()) {
            i += 1;
        } else if model.row_count() > list.len() {
            model.remove(i);
        } else {
            model.set_row_data(i, list[i].as_str().into());
            i += 1;
        }
    }
}

fn plain_text(s: &str) -> String {
    static TAG: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"(?i)<br\s*/?>|</p>|<[^>]+>").unwrap());
    let text = TAG.replace_all(s, |c: &regex::Captures| {
        let t = c[0].to_ascii_lowercase();
        if t.starts_with("<br") || t == "</p>" { "\n".to_string() } else { String::new() }
    });
    let text = text
        .replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&");
    let lines: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    lines.join("\n")
}

fn open_in_browser(url: &str) {
    if url.starts_with("https://") || url.starts_with("http://") {
        let _ = std::process::Command::new("rundll32").args(["url.dll,FileProtocolHandler", url]).spawn();
    }
}

fn greeting() -> &'static str {
    #[cfg(windows)]
    {
        let hour = local_time().3;
        return match hour {
            5..=10 => "早上好",
            11..=13 => "中午好",
            14..=17 => "下午好",
            _ => "晚上好",
        };
    }
    #[allow(unreachable_code)]
    "你好"
}

fn to_room_item(r: &LiveRoomItem) -> RoomItem {
    RoomItem {
        room_id: r.room_id.clone().into(),
        title: r.title.clone().into(),
        user_name: r.user_name.clone().into(),
        online: format_online(r.online).into(),
        area: r.area.clone().into(),
        cover: Image::default(),
        has_cover: false,
        initial: r.user_name.chars().next().map(|c| c.to_string()).unwrap_or_default().into(),
        tint: tint_for(&r.user_name),
        avatar: Image::default(),
        has_avatar: false,
    }
}

/// The error says this platform needs a login (e.g. Douyin search).
fn needs_login(e: &anyhow::Error) -> bool {
    let s = format!("{e:#}");
    s.contains("需要登录") || s.contains("Cookie")
}

fn anchor_item(site: &str, room_id: &str, user_name: &str, subtitle: &str, live: bool) -> AnchorItem {
    AnchorItem {
        site: site.into(),
        site_name: short_name(site).into(),
        room_id: room_id.into(),
        user_name: user_name.into(),
        subtitle: subtitle.into(),
        avatar: Image::default(),
        has_avatar: false,
        initial: user_name.chars().next().map(|c| c.to_string()).unwrap_or_default().into(),
        tint: tint_for(user_name),
        live,
        tag: SharedString::new(),
        picked: false,
        followed: false,
    }
}

/// Windows toast for anchors that just went live.
fn notify_live(names: Vec<String>) {
    if names.is_empty() {
        return;
    }
    let (title, body) = if names.len() == 1 {
        (format!("{} 开播了", names[0]), "打开 NeatLive 去看看".to_string())
    } else {
        (format!("{} 位关注的主播开播了", names.len()), names.join("、"))
    };
    std::thread::spawn(move || {
        use tauri_winrt_notification::Toast;
        if let Err(e) = Toast::new(Toast::POWERSHELL_APP_ID).title(&title).text1(&body).show() {
            eprintln!("[notify] {e:?}");
        }
    });
}

/// For WebDAV: follows redirects only while they stay on https, so the
/// login is never sent in the clear.
fn dav_client() -> reqwest::Result<reqwest::Client> {
    let policy = reqwest::redirect::Policy::custom(|a| {
        if a.url().scheme() != "https" {
            a.error("WebDAV 服务器要求跳到非 https 地址，已停止")
        } else if a.previous().len() >= 5 {
            a.stop()
        } else {
            a.follow()
        }
    });
    reqwest::Client::builder().timeout(Duration::from_secs(20)).redirect(policy).build()
}

fn dav_check(status: reqwest::StatusCode) -> anyhow::Result<()> {
    match status.as_u16() {
        200..=299 => Ok(()),
        401 | 403 => anyhow::bail!("用户名或密码不对"),
        code => anyhow::bail!("服务器返回 {code}"),
    }
}

/// Which follows the follow page shows.
#[derive(Clone, PartialEq)]
enum FollowFilter {
    All,
    Live,
    Tag(String),
}

/// "刚刚 / 5 分钟前 / 3 小时前 / 2 天前"
fn ago(ts: i64) -> String {
    let d = (store::now_secs() - ts).max(0);
    match d {
        0..60 => "刚刚".into(),
        60..3600 => format!("{} 分钟前", d / 60),
        3600..86400 => format!("{} 小时前", d / 3600),
        _ => format!("{} 天前", d / 86400),
    }
}

fn rgb(c: Rgb) -> Color {
    Color::from_rgb_u8(c.0, c.1, c.2)
}

impl App {
    fn site(&self, ui: &AppWindow) -> Arc<dyn LiveSite> {
        let shown = self.shown.borrow();
        let i = (ui.get_site_index().max(0) as usize).min(shown.len() - 1);
        shown[i].clone()
    }

    /// Platforms in the saved order, and which are shown.
    fn ordered_sites(&self) -> Vec<(Arc<dyn LiveSite>, bool)> {
        let s = &self.store.borrow().data.settings;
        let mut all = self.sites.clone();
        let pos = |id: &str| s.site_order.iter().position(|x| x == id).unwrap_or(usize::MAX);
        all.sort_by_key(|x| pos(x.id()));
        all.into_iter().map(|x| {
            let on = !s.hidden_sites.iter().any(|h| h == x.id());
            (x, on)
        }).collect()
    }

    /// Rebuild the platform tabs after the order or visibility changed.
    fn apply_site_order(&self, ui: &AppWindow) {
        let current = self.shown.borrow().get(ui.get_site_index().max(0) as usize).map(|x| x.id());
        let cat_current = self.shown.borrow().get(ui.get_cat_site_index().max(0) as usize).map(|x| x.id());
        let ordered = self.ordered_sites();
        let mut shown: Vec<_> = ordered.iter().filter(|(_, on)| *on).map(|(x, _)| x.clone()).collect();
        if shown.is_empty() {
            shown = vec![ordered[0].0.clone()];
        }
        let names: Vec<SharedString> = shown.iter().map(|x| short_name(x.id()).into()).collect();
        ui.set_site_names(ModelRc::new(VecModel::from(names)));
        let rows: Vec<SiteRow> = ordered
            .iter()
            .map(|(x, on)| SiteRow { name: short_name(x.id()).into(), shown: *on })
            .collect();
        ui.global::<Prefs>().set_site_rows(ModelRc::new(VecModel::from(rows)));
        let find = |id: Option<&str>| id.and_then(|id| shown.iter().position(|x| x.id() == id));
        let home = find(current);
        let cat = find(cat_current);
        *self.shown.borrow_mut() = shown;
        match home {
            Some(i) => ui.set_site_index(i as i32),
            None => {
                ui.set_site_index(0);
                *self.feed.borrow_mut() = Feed::Recommend;
                self.reload_feed(ui);
            }
        }
        match cat {
            Some(i) => ui.set_cat_site_index(i as i32),
            None => {
                ui.set_cat_site_index(0);
                self.cat_tree.borrow_mut().1.clear();
            }
        }
    }

    fn site_move(&self, ui: &AppWindow, index: usize, delta: i32) {
        let mut order: Vec<String> = self.ordered_sites().iter().map(|(x, _)| x.id().to_string()).collect();
        let to = index as i32 + delta;
        if index >= order.len() || to < 0 || to as usize >= order.len() {
            return;
        }
        order.swap(index, to as usize);
        {
            let mut store = self.store.borrow_mut();
            store.data.settings.site_order = order;
            store.save();
        }
        self.apply_site_order(ui);
    }

    fn site_toggle(&self, ui: &AppWindow, index: usize, on: bool) {
        let ordered = self.ordered_sites();
        let Some((site, _)) = ordered.get(index) else { return };
        let id = site.id().to_string();
        let shown_count = ordered.iter().filter(|(_, s)| *s).count();
        {
            let mut store = self.store.borrow_mut();
            let hidden = &mut store.data.settings.hidden_sites;
            hidden.retain(|h| h != &id);
            // Keep at least one platform.
            if !on && shown_count > 1 {
                hidden.push(id);
            }
            store.save();
        }
        self.apply_site_order(ui);
    }

    // ------------------------------------------------------------ home feed

    fn reload_feed(&self, ui: &AppWindow) {
        self.home_gen.bump();
        self.rooms.set_vec(Vec::new());
        self.anchors.set_vec(Vec::new());
        ui.set_error_login(false);
        *self.page.borrow_mut() = 0;
        ui.set_has_more(true);
        ui.set_error(SharedString::new());
        ui.set_section_title(match &*self.feed.borrow() {
            Feed::Recommend => "推荐直播".into(),
            Feed::Search(k) => format!("搜索：{k}").into(),
            Feed::Category(..) => "分区直播".into(),
        });
        match &*self.feed.borrow() {
            Feed::Category(g, sub) => {
                ui.set_home_cat_group(*g as i32);
                ui.set_home_cat_sub(sub.name.clone().into());
            }
            _ => {
                ui.set_home_cat_group(-1);
                ui.set_home_cat_sub(SharedString::new());
            }
        }
        ui.set_home_searching(matches!(&*self.feed.borrow(), Feed::Search(_)));
        self.show_home_cats(ui);
        ui.set_loading(false);
        self.load_more(ui);
    }

    fn pane_rooms(&self, p: Pane) -> &Rc<VecModel<RoomItem>> {
        match p {
            Pane::Home => &self.rooms,
            Pane::Cat => &self.cat_rooms,
        }
    }

    fn pane_gen(&self, p: Pane) -> &Generation {
        match p {
            Pane::Home => &self.home_gen,
            Pane::Cat => &self.cat_gen,
        }
    }

    fn pane_page(&self, p: Pane) -> &RefCell<u32> {
        match p {
            Pane::Home => &self.page,
            Pane::Cat => &self.cat_page,
        }
    }

    fn load_more(&self, ui: &AppWindow) {
        self.load_more_in(ui, Pane::Home);
    }

    fn load_more_in(&self, ui: &AppWindow, pane: Pane) {
        let (loading, has_more) = pane_flags(ui, pane);
        if loading || !has_more {
            return;
        }
        enum Req {
            Recommend,
            Search(String),
            Category(LiveSubCategory),
        }
        if pane == Pane::Home && ui.get_home_anchor_mode() {
            if let Feed::Search(k) = &*self.feed.borrow() {
                self.load_more_anchors(ui, k.clone());
                return;
            }
        }
        let (site, req) = match pane {
            Pane::Home => (
                self.site(ui),
                match &*self.feed.borrow() {
                    Feed::Recommend => Req::Recommend,
                    Feed::Search(k) => Req::Search(k.clone()),
                    Feed::Category(_, sub) => Req::Category(sub.clone()),
                },
            ),
            Pane::Cat => {
                let Some(sub) = self.cat_sub.borrow().clone() else { return };
                (self.cat_site(ui), Req::Category(sub))
            }
        };
        set_pane_loading(ui, pane, true);
        let page = *self.pane_page(pane).borrow() + 1;
        let gen = self.pane_gen(pane).current();
        self.rt.spawn(async move {
            let res = match &req {
                Req::Recommend => site.recommend_rooms(page).await,
                Req::Search(k) => site.search_rooms(k, page).await,
                Req::Category(c) => site.category_rooms(c, page).await,
            };
            on_ui(move |app, ui| {
                if app.pane_gen(pane).current() != gen {
                    return;
                }
                set_pane_loading(ui, pane, false);
                match res {
                    Ok(r) => {
                        *app.pane_page(pane).borrow_mut() = page;
                        set_pane_has_more(ui, pane, r.has_more && !r.items.is_empty());
                        let rooms = app.pane_rooms(pane);
                        let start = rooms.row_count();
                        for item in &r.items {
                            rooms.push(to_room_item(item));
                        }
                        app.load_covers(pane, start, r.items, gen);
                    }
                    Err(e) => {
                        set_pane_has_more(ui, pane, false);
                        if pane == Pane::Home {
                            ui.set_error_login(needs_login(&e));
                        }
                        set_pane_error(ui, pane, format!("加载失败：{e}").into());
                    }
                }
            });
        });
    }

    /// One more page of streamer results. Live streamers go first.
    fn load_more_anchors(&self, ui: &AppWindow, keyword: String) {
        let site = self.site(ui);
        ui.set_loading(true);
        let page = *self.page.borrow() + 1;
        let gen = self.home_gen.current();
        self.rt.spawn(async move {
            let res = site.search_anchors(&keyword, page).await;
            on_ui(move |app, ui| {
                if app.home_gen.current() != gen {
                    return;
                }
                ui.set_loading(false);
                match res {
                    Ok(r) => {
                        *app.page.borrow_mut() = page;
                        ui.set_has_more(r.has_more && !r.items.is_empty());
                        let site_id = site.id();
                        let mut all: Vec<AnchorItem> = app.anchors.iter().collect();
                        let store = app.store.borrow();
                        for a in &r.items {
                            // Platforms repeat a streamer now and then across pages.
                            if a.room_id.is_empty() || all.iter().any(|x| x.room_id == a.room_id.as_str()) {
                                continue;
                            }
                            let mut item = anchor_item(site_id, &a.room_id, &a.user_name, &format!("房间号 {}", a.room_id), a.live_status);
                            item.followed = store.is_following(site_id, &a.room_id);
                            all.push(item);
                        }
                        drop(store);
                        all.sort_by_key(|a| !a.live);
                        app.anchors.set_vec(all);
                        app.load_search_avatars(r.items, gen);
                    }
                    Err(e) => {
                        ui.set_has_more(false);
                        ui.set_error_login(needs_login(&e));
                        ui.set_error(format!("加载失败：{e}").into());
                    }
                }
            });
        });
    }

    fn load_search_avatars(&self, items: Vec<live_core::LiveAnchorItem>, gen: u64) {
        for item in items.into_iter().filter(|a| !a.avatar.is_empty()) {
            let live = self.home_gen.clone();
            self.rt.spawn(async move {
                if live.current() != gen {
                    return;
                }
                let Some(px) = images::load(&item.avatar, 96).await else { return };
                on_ui(move |app, _| {
                    if app.home_gen.current() != gen {
                        return;
                    }
                    // Rows move when the list is re-sorted: find this one by room.
                    let row = app.anchors.iter().position(|a| a.room_id == item.room_id.as_str());
                    if let Some((row, mut a)) = row.and_then(|r| app.anchors.row_data(r).map(|a| (r, a))) {
                        a.avatar = Image::from_rgba8(px);
                        a.has_avatar = true;
                        app.anchors.set_row_data(row, a);
                    }
                });
            });
        }
    }

    /// Follow or unfollow a streamer from the search results.
    fn follow_anchor(&self, ui: &AppWindow, a: AnchorItem) {
        let f = Follow {
            site: a.site.to_string(),
            room_id: a.room_id.to_string(),
            user_name: a.user_name.to_string(),
            avatar: String::new(),
            added_at: store::now_secs(),
            tag: String::new(),
        };
        let now = self.store.borrow_mut().toggle_follow(f);
        self.refresh_library(ui);
        self.show_toast(ui, if now { format!("已关注 {}", a.user_name) } else { format!("已取消关注 {}", a.user_name) });
    }

    /// Mark search results that are (no longer) followed.
    fn sync_anchor_follows(&self) {
        let store = self.store.borrow();
        for i in 0..self.anchors.row_count() {
            let Some(mut a) = self.anchors.row_data(i) else { continue };
            let f = store.is_following(&a.site, &a.room_id);
            if a.followed != f {
                a.followed = f;
                self.anchors.set_row_data(i, a);
            }
        }
    }

    fn load_covers(&self, pane: Pane, start: usize, items: Vec<LiveRoomItem>, gen: u64) {
        for (i, item) in items.into_iter().enumerate() {
            let row = start + i;
            let live = self.pane_gen(pane).clone();
            self.rt.spawn(async move {
                // Skip the work once the user has moved on to another list.
                if live.current() != gen {
                    return;
                }
                // Cover first (it's the bigger visual), then the small avatar.
                let cover = images::load(&item.cover, 480).await;
                if live.current() != gen {
                    return;
                }
                let avatar = if item.avatar.is_empty() { None } else { images::load(&item.avatar, 64).await };
                if cover.is_none() && avatar.is_none() {
                    return;
                }
                on_ui(move |app, _| {
                    if app.pane_gen(pane).current() != gen {
                        return;
                    }
                    let rooms = app.pane_rooms(pane);
                    if let Some(mut r) = rooms.row_data(row) {
                        if r.room_id.as_str() == item.room_id {
                            if let Some(px) = cover {
                                r.cover = Image::from_rgba8(px);
                                r.has_cover = true;
                            }
                            if let Some(px) = avatar {
                                r.avatar = Image::from_rgba8(px);
                                r.has_avatar = true;
                            }
                            rooms.set_row_data(row, r);
                        }
                    }
                });
            });
        }
    }

    /// Show the home platform's category chips, fetching the tree once per platform.
    fn show_home_cats(&self, ui: &AppWindow) {
        let site = self.site(ui);
        let id = site.id().to_string();
        if self.home_cats.borrow().contains_key(&id) {
            self.layout_home_cats(ui);
            return;
        }
        ui.set_home_cat_chips(ModelRc::default());
        if !self.home_cats_loading.borrow_mut().insert(id.clone()) {
            return;
        }
        self.rt.spawn(async move {
            let res = site.categories().await;
            on_ui(move |app, ui| {
                app.home_cats_loading.borrow_mut().remove(&id);
                let Ok(tree) = res else { return };
                let tree: Vec<LiveCategory> = tree.into_iter().filter(|g| !g.children.is_empty()).collect();
                app.home_cats.borrow_mut().insert(id.clone(), tree);
                if app.site(ui).id() == id {
                    app.show_home_cats(ui);
                }
            });
        });
    }

    /// Place the chips in rows that fit the page width (chip widths are estimated
    /// from the text, so every chip gets a fixed width).
    fn layout_home_cats(&self, ui: &AppWindow) {
        let id = self.site(ui).id().to_string();
        let cats = self.home_cats.borrow();
        let Some(tree) = cats.get(&id) else {
            ui.set_home_cat_chips(ModelRc::default());
            return;
        };
        let active = match &*self.feed.borrow() {
            Feed::Category(g, sub) => Some((*g, sub.name.clone())),
            _ => None,
        };
        let text_w = |s: &str| s.chars().map(|c| if c.is_ascii() { 7.6 } else { 13.4 }).sum::<f32>();
        let avail = self.home_cat_width.get().max(300.0);
        let (gap, row_h) = (8.0, 38.0);
        let (mut x, mut y) = (0.0f32, 0.0f32);
        let mut chips = Vec::new();
        let mut place = |label: String, group: i32, menu: bool| {
            let w = (text_w(&label) + 26.0 + if menu { 16.0 } else { 0.0 }).ceil();
            if x > 0.0 && x + w > avail {
                x = 0.0;
                y += row_h;
            }
            chips.push(HomeCat { label: label.into(), group, x, y, w });
            x += w + gap;
        };
        place("推荐".into(), -1, false);
        for (i, g) in tree.iter().enumerate() {
            let label = match &active {
                Some((ag, sub)) if *ag == i => format!("{} · {}", g.name, sub),
                _ => g.name.clone(),
            };
            place(label, i as i32, true);
        }
        let height = chips.last().map(|c| c.y + 30.0).unwrap_or(0.0);
        ui.set_home_cat_height(height);
        ui.set_home_cat_chips(ModelRc::new(VecModel::from(chips)));
    }

    fn home_cat_opening(&self, ui: &AppWindow, group: usize) {
        let id = self.site(ui).id().to_string();
        let names: Vec<SharedString> = self
            .home_cats
            .borrow()
            .get(&id)
            .and_then(|t| t.get(group))
            .map(|g| g.children.iter().map(|c| c.name.clone().into()).collect())
            .unwrap_or_default();
        ui.set_home_cat_subs(ModelRc::new(VecModel::from(names)));
    }

    fn home_cat_picked(&self, ui: &AppWindow, group: usize, sub: usize) {
        let id = self.site(ui).id().to_string();
        let Some(pick) = self.home_cats.borrow().get(&id).and_then(|t| t.get(group)).and_then(|g| g.children.get(sub)).cloned()
        else {
            return;
        };
        *self.feed.borrow_mut() = Feed::Category(group, pick);
        self.reload_feed(ui);
    }

    // ------------------------------------------------------------ categories

    fn cat_site(&self, ui: &AppWindow) -> Arc<dyn LiveSite> {
        let shown = self.shown.borrow();
        let i = (ui.get_cat_site_index().max(0) as usize).min(shown.len() - 1);
        shown[i].clone()
    }

    /// Called whenever the page is shown: loads the tree once per site.
    fn show_categories(&self, ui: &AppWindow) {
        let site = self.cat_site(ui);
        let loaded = {
            let t = self.cat_tree.borrow();
            t.0 == site.id() && !t.1.is_empty()
        };
        if !loaded && !ui.get_cat_subs_loading() {
            self.load_categories(ui);
        }
    }

    fn load_categories(&self, ui: &AppWindow) {
        let site = self.cat_site(ui);
        let gen = self.cat_tree_gen.bump();
        *self.cat_tree.borrow_mut() = (site.id().to_string(), Vec::new());
        self.cat_subs.set_vec(Vec::new());
        ui.set_cat_groups(ModelRc::default());
        ui.set_cat_subs_error(SharedString::new());
        ui.set_cat_subs_loading(true);
        self.rt.spawn(async move {
            let res = site.categories().await;
            on_ui(move |app, ui| {
                if app.cat_tree_gen.current() != gen {
                    return;
                }
                ui.set_cat_subs_loading(false);
                match res {
                    Ok(tree) => {
                        let tree: Vec<LiveCategory> = tree.into_iter().filter(|g| !g.children.is_empty()).collect();
                        if tree.is_empty() {
                            ui.set_cat_subs_error("这个平台没有返回分类".into());
                            return;
                        }
                        let names: Vec<SharedString> = tree.iter().map(|g| g.name.clone().into()).collect();
                        ui.set_cat_groups(ModelRc::new(VecModel::from(names)));
                        app.cat_tree.borrow_mut().1 = tree;
                        app.show_group(ui, 0);
                        // Debug aid: SIMPLELIVE_CAT=<n> opens the n-th sub-category once loaded.
                        if let Some(n) = std::env::var("SIMPLELIVE_CAT").ok().and_then(|v| v.parse().ok()) {
                            app.open_sub(ui, n);
                        }
                    }
                    Err(e) => ui.set_cat_subs_error(format!("分类加载失败：{e}").into()),
                }
            });
        });
    }

    fn show_group(&self, ui: &AppWindow, index: usize) {
        let gen = self.cat_tree_gen.bump();
        ui.set_cat_group_index(index as i32);
        let children = match self.cat_tree.borrow().1.get(index) {
            Some(g) => g.children.clone(),
            None => return,
        };
        self.cat_subs.set_vec(
            children
                .iter()
                .map(|c| SubCat {
                    name: c.name.clone().into(),
                    pic: Image::default(),
                    has_pic: false,
                    initial: c.name.chars().next().map(|c| c.to_string()).unwrap_or_default().into(),
                    tint: tint_for(&c.name),
                })
                .collect::<Vec<_>>(),
        );
        for (row, c) in children.into_iter().enumerate() {
            let Some(pic) = c.pic.filter(|p| !p.is_empty()) else { continue };
            self.rt.spawn(async move {
                let Some(px) = images::load(&pic, 112).await else { return };
                on_ui(move |app, _| {
                    if app.cat_tree_gen.current() != gen {
                        return;
                    }
                    if let Some(mut s) = app.cat_subs.row_data(row) {
                        s.pic = Image::from_rgba8(px);
                        s.has_pic = true;
                        app.cat_subs.set_row_data(row, s);
                    }
                });
            });
        }
    }

    fn open_sub(&self, ui: &AppWindow, index: usize) {
        let sub = {
            let t = self.cat_tree.borrow();
            let g = ui.get_cat_group_index().max(0) as usize;
            t.1.get(g).and_then(|g| g.children.get(index)).cloned()
        };
        let Some(sub) = sub else { return };
        ui.set_cat_current(sub.name.clone().into());
        *self.cat_sub.borrow_mut() = Some(sub);
        self.reload_cat_rooms(ui);
    }

    fn reload_cat_rooms(&self, ui: &AppWindow) {
        self.cat_gen.bump();
        self.cat_rooms.set_vec(Vec::new());
        *self.cat_page.borrow_mut() = 0;
        ui.set_cat_has_more(true);
        ui.set_cat_error(SharedString::new());
        ui.set_cat_loading(false);
        self.load_more_in(ui, Pane::Cat);
    }

    fn close_sub(&self, ui: &AppWindow) {
        self.cat_gen.bump();
        self.cat_rooms.set_vec(Vec::new());
        *self.cat_sub.borrow_mut() = None;
        ui.set_cat_current(SharedString::new());
        ui.set_cat_loading(false);
    }

    // ------------------------------------------------------------ room

    fn site_by_id(&self, id: &str) -> Option<Arc<dyn LiveSite>> {
        if id == "iptv" {
            return Some(self.iptv.clone());
        }
        self.sites.iter().find(|s| s.id() == id).cloned()
    }

    // ------------------------------------------------------------ IPTV

    fn tv_sources_changed(&self, ui: &AppWindow) {
        let names: Vec<SharedString> =
            self.store.borrow().data.iptv_sources.iter().map(|s| SharedString::from(s.name.as_str())).collect();
        ui.set_tv_sources(ModelRc::new(VecModel::from(names)));
    }

    fn tv_shown(&self, ui: &AppWindow) {
        self.tv_sources_changed(ui);
        let n = self.store.borrow().data.iptv_sources.len();
        if n == 0 {
            self.tv_channels.borrow_mut().clear();
            self.tv_view.set_vec(Vec::new());
            ui.set_tv_groups(ModelRc::default());
            ui.set_tv_error(SharedString::new());
            return;
        }
        let index = (ui.get_tv_source_index().max(0) as usize).min(n - 1);
        let url = self.store.borrow().data.iptv_sources[index].url.clone();
        if *self.tv_loaded.borrow() != url {
            self.load_tv(ui, index as i32);
        }
    }

    fn load_tv(&self, ui: &AppWindow, index: i32) {
        let Some(src) = self.store.borrow().data.iptv_sources.get(index.max(0) as usize).cloned() else { return };
        let gen = self.tv_gen.get() + 1;
        self.tv_gen.set(gen);
        ui.set_tv_source_index(index);
        ui.set_tv_loading(true);
        ui.set_tv_error(SharedString::new());
        ui.set_tv_groups(ModelRc::default());
        self.tv_view.set_vec(Vec::new());
        self.tv_channels.borrow_mut().clear();
        *self.tv_loaded.borrow_mut() = src.url.clone();
        self.rt.spawn(async move {
            let result = iptv::load(&src.url).await;
            on_ui(move |app, ui| {
                if app.tv_gen.get() != gen {
                    return;
                }
                ui.set_tv_loading(false);
                match result {
                    Ok(channels) => {
                        app.iptv.remember(&channels);
                        let mut groups: Vec<String> = Vec::new();
                        for c in &channels {
                            if !groups.contains(&c.group) {
                                groups.push(c.group.clone());
                            }
                        }
                        ui.set_tv_groups(ModelRc::new(VecModel::from(
                            groups.iter().map(SharedString::from).collect::<Vec<_>>(),
                        )));
                        *app.tv_channels.borrow_mut() = channels;
                        app.show_tv_group(ui, 0);
                    }
                    Err(e) => {
                        app.tv_loaded.borrow_mut().clear();
                        ui.set_tv_error(format!("{e:#}").into());
                    }
                }
            });
        });
    }

    /// The channels of one group, with their logos loading in.
    fn shown_channels(&self, ui: &AppWindow) -> Vec<iptv::Channel> {
        let group = ui.get_tv_groups().row_data(ui.get_tv_group_index().max(0) as usize);
        self.tv_channels
            .borrow()
            .iter()
            .filter(|c| group.as_ref().is_none_or(|g| c.group == g.as_str()))
            .cloned()
            .collect()
    }

    fn show_tv_group(&self, ui: &AppWindow, index: i32) {
        ui.set_tv_group_index(index);
        let gen = self.tv_gen.get() + 1;
        self.tv_gen.set(gen);
        let shown = self.shown_channels(ui);
        self.tv_view.set_vec(
            shown
                .iter()
                .map(|c| SubCat {
                    name: c.name.as_str().into(),
                    pic: Image::default(),
                    has_pic: false,
                    initial: c.name.chars().next().map(|c| c.to_string()).unwrap_or_default().into(),
                    tint: tint_for(&c.name),
                })
                .collect::<Vec<_>>(),
        );
        for (i, c) in shown.into_iter().enumerate().filter(|(_, c)| !c.logo.is_empty()) {
            self.rt.spawn(async move {
                if let Some(px) = images::load(&c.logo, 112).await {
                    on_ui(move |app, _| {
                        if app.tv_gen.get() != gen {
                            return;
                        }
                        if let Some(mut s) = app.tv_view.row_data(i) {
                            s.pic = Image::from_rgba8(px);
                            s.has_pic = true;
                            app.tv_view.set_row_data(i, s);
                        }
                    });
                }
            });
        }
    }

    fn tv_open(&self, ui: &AppWindow, index: i32) {
        if let Some(c) = self.shown_channels(ui).get(index.max(0) as usize) {
            self.open_room_on(ui, self.iptv.clone(), c.url.clone());
        }
    }

    fn tv_add(&self, ui: &AppWindow, url: String) {
        let url = url.trim().trim_matches('"').to_string();
        let remote = url.starts_with("http://") || url.starts_with("https://");
        if !remote && !std::path::Path::new(&url).is_file() {
            ui.set_tv_add_error("请填写 http:// 或 https:// 开头的地址".into());
            return;
        }
        let name = if remote {
            url::Url::parse(&url).ok().and_then(|u| u.host_str().map(str::to_string)).unwrap_or_else(|| "直播源".into())
        } else {
            std::path::Path::new(&url).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "本地直播源".into())
        };
        let index = {
            let mut store = self.store.borrow_mut();
            let list = &mut store.data.iptv_sources;
            let i = match list.iter().position(|s| s.url == url) {
                Some(i) => i,
                None => {
                    list.push(store::IptvSource { name, url });
                    list.len() - 1
                }
            };
            store.save();
            i
        };
        ui.set_tv_add_error(SharedString::new());
        ui.set_tv_adding(false);
        self.tv_sources_changed(ui);
        self.load_tv(ui, index as i32);
    }

    fn tv_add_file(&self, ui: &AppWindow) {
        if let Some(path) = rfd::FileDialog::new()
            .set_title("选择直播源文件")
            .add_filter("直播源", &["m3u", "m3u8", "txt"])
            .pick_file()
        {
            self.tv_add(ui, path.to_string_lossy().into_owned());
        }
    }

    fn tv_remove(&self, ui: &AppWindow) {
        let i = ui.get_tv_source_index().max(0) as usize;
        {
            let mut store = self.store.borrow_mut();
            if i < store.data.iptv_sources.len() {
                store.data.iptv_sources.remove(i);
                store.save();
            }
        }
        self.tv_loaded.borrow_mut().clear();
        ui.set_tv_source_index(0);
        self.tv_shown(ui);
    }

    fn open_room(&self, ui: &AppWindow, room_id: String) {
        let site = self.site(ui);
        self.open_room_on(ui, site, room_id);
    }

    fn open_room_on(&self, ui: &AppWindow, site: Arc<dyn LiveSite>, room_id: String) {
        let gen = self.room_gen.bump();
        *self.room_target.borrow_mut() = Some((site.clone(), room_id.clone()));
        ui.set_room_key(format!("{}:{}", site.id(), room_id).into());
        self.paused.set(false);
        ui.invoke_focus_keys();
        self.arm_exit_timer(ui, true);
        *self.room.borrow_mut() = None;
        self.chat.set_vec(Vec::new());
        self.chat_backlog.borrow_mut().clear();
        ui.set_chat_paused(false);
        ui.set_chat_new(0);
        self.danmaku.set_vec(Vec::new());
        player::stop(ui);
        self.retries.set(0);
        ui.set_playing(false);
        ui.set_following(self.store.borrow().is_following(site.id(), &room_id));
        ui.set_in_room(true);
        ui.set_room_title("加载中…".into());
        ui.set_room_user(SharedString::new());
        self.super_chats.set_vec(Vec::new());
        ui.set_room_intro(SharedString::new());
        ui.set_room_notice(SharedString::new());
        ui.set_room_category(SharedString::new());
        ui.set_room_url(SharedString::new());
        ui.set_room_site(short_name(site.id()).into());
        ui.set_room_meta(short_name(site.id()).into());
        ui.set_room_status("连接中".into());
        ui.set_room_live(false);
        ui.set_room_has_avatar(false);
        ui.set_room_has_cover(false);
        ui.set_player_message("正在获取直播信息…".into());
        ui.set_player_busy(true);
        ui.set_qualities(ModelRc::default());
        ui.set_lines(ModelRc::default());
        ui.set_line_hints(ModelRc::default());

        self.rt.spawn(async move {
            let result = async {
                let detail = site.room_detail(&room_id).await?;
                // Offline rooms have nothing to play; don't ask.
                let qualities = if detail.status { site.play_qualities(&detail).await } else { Ok(Vec::new()) };
                anyhow::Ok((detail, qualities))
            }
            .await;
            let site2 = site.clone();
            on_ui(move |app, ui| {
                if app.room_gen.current() != gen {
                    return;
                }
                let (detail, qualities) = match result {
                    Ok(v) => {
                        ui.set_room_key(format!("{}:{}", site2.id(), v.0.room_id).into());
                        v
                    }
                    Err(e) => {
                        ui.set_room_title("打开失败".into());
                        ui.set_room_status("打开失败".into());
                        ui.set_player_message(format!("{e}").into());
                        ui.set_player_busy(false);
                        return;
                    }
                };
                ui.set_room_title(if detail.title.is_empty() {
                    format!("{} 的直播间", detail.user_name).into()
                } else {
                    detail.title.clone().into()
                });
                ui.set_room_user(detail.user_name.clone().into());
                ui.set_room_intro(plain_text(&detail.introduction).into());
                ui.set_room_notice(plain_text(&detail.notice).into());
                ui.set_room_category(detail.category_name.clone().unwrap_or_default().into());
                ui.set_room_url(detail.url.clone().into());
                app.load_super_chats(site2.clone(), detail.clone(), gen);
                let mut meta = short_name(site2.id()).to_string();
                if let Some(c) = &detail.category_name {
                    meta.push_str(" · ");
                    meta.push_str(c);
                }
                if detail.online > 0 {
                    meta.push_str(&format!(" · {} 人气", format_online(detail.online)));
                }
                ui.set_room_meta(meta.into());
                ui.set_room_live(detail.status);
                ui.set_room_status(if detail.status { "直播中" } else { "未开播" }.into());
                // Every way out of loading ends the spinner: an error or an
                // empty list says so here instead of waiting forever.
                let (qualities, quality_error) = match qualities {
                    Ok(q) if q.is_empty() && detail.status => (q, Some("没有可用的清晰度".to_string())),
                    Ok(q) => (q, None),
                    Err(e) => (Vec::new(), Some(format!("获取清晰度失败：{e}"))),
                };
                let names: Vec<SharedString> = qualities.iter().map(|q| q.quality.clone().into()).collect();
                ui.set_qualities(ModelRc::new(VecModel::from(names)));
                let qi = preferred_quality(qualities.len(), ui.global::<Prefs>().get_quality_pref());
                ui.set_quality_index(qi as i32);
                match &quality_error {
                    Some(e) => {
                        ui.set_player_message(format!("{e}，点左下角刷新重试").into());
                        ui.set_player_busy(false);
                    }
                    None => {
                        ui.set_player_message(if detail.status { "正在获取播放地址…" } else { "主播暂未开播" }.into());
                        ui.set_player_busy(detail.status);
                    }
                }

                app.load_room_images(&detail, gen);
                ui.set_following(app.store.borrow().is_following(site2.id(), &detail.room_id));
                app.store.borrow_mut().record_history(HistoryEntry {
                    site: site2.id().to_string(),
                    room_id: detail.room_id.clone(),
                    user_name: detail.user_name.clone(),
                    title: detail.title.clone(),
                    avatar: detail.user_avatar.clone(),
                    cover: detail.cover.clone(),
                    watched_at: store::now_secs(),
                });
                // site.danmaku() spawns its socket task, so it needs the runtime context.
                let _rt = app.rt.enter();
                let danmaku_task = match site2.danmaku(&detail) {
                    Ok(session) => Some(app.rt.spawn(pump_danmaku(session, gen))),
                    Err(e) => {
                        app.push_chat("系统", &format!("弹幕连接失败：{e}"), muted(ui));
                        None
                    }
                };
                let live = detail.status;
                *app.room.borrow_mut() = Some(RoomState {
                    site: site2,
                    detail,
                    qualities,
                    urls: vec![],
                    headers: vec![],
                    danmaku_task,
                    lanes: vec![(i32::MIN, 0.0); LANES],
                });
                if live && quality_error.is_none() {
                    app.select_quality(ui, qi);
                }
            });
        });
    }

    fn load_room_images(&self, d: &LiveRoomDetail, gen: u64) {
        let (avatar, cover) = (d.user_avatar.clone(), d.cover.clone());
        self.rt.spawn(async move {
            if let Some(px) = images::load(&avatar, 96).await {
                on_ui(move |app, ui| {
                    if app.room_gen.current() == gen {
                        ui.set_room_avatar(Image::from_rgba8(px));
                        ui.set_room_has_avatar(true);
                    }
                });
            }
            if let Some(px) = images::load(&cover, 960).await {
                on_ui(move |app, ui| {
                    if app.room_gen.current() == gen {
                        ui.set_room_cover(Image::from_rgba8(px));
                        ui.set_room_has_cover(true);
                    }
                });
            }
        });
    }

    fn select_quality(&self, ui: &AppWindow, index: usize) {
        let Some((site, detail, quality)) = self.room.borrow().as_ref().and_then(|r| {
            r.qualities.get(index).map(|q| (r.site.clone(), r.detail.clone(), q.clone()))
        }) else {
            return;
        };
        ui.set_quality_index(index as i32);
        let gen = self.room_gen.current();
        // A slower answer to an earlier pick must not replace this one.
        let pick = self.quality_pick.get() + 1;
        self.quality_pick.set(pick);
        self.rt.spawn(async move {
            let res = site.play_urls(&detail, &quality).await;
            on_ui(move |app, ui| {
                if app.room_gen.current() != gen || app.quality_pick.get() != pick {
                    return;
                }
                match res {
                    Ok(p) if !p.urls.is_empty() => {
                        let names: Vec<SharedString> = (1..=p.urls.len()).map(|i| format!("线路 {i}").into()).collect();
                        let hints: Vec<SharedString> = lines::hints(&p.urls).into_iter().map(Into::into).collect();
                        ui.set_lines(ModelRc::new(VecModel::from(names)));
                        ui.set_line_hints(ModelRc::new(VecModel::from(hints)));
                        ui.set_line_index(0);
                        if let Some(r) = app.room.borrow_mut().as_mut() {
                            r.urls = p.urls;
                            r.headers = p.headers.into_iter().collect();
                        }
                        app.play_current(ui);
                        if let Some(n) = p.notice {
                            app.show_toast_for(ui, n, Duration::from_secs(6));
                        }
                    }
                    Ok(_) => {
                        ui.set_player_busy(false);
                        ui.set_player_message("没有可用的播放线路".into());
                    }
                    Err(e) => {
                        ui.set_player_busy(false);
                        ui.set_player_message(format!("获取播放地址失败：{e}").into());
                    }
                }
            });
        });
    }

    fn room_shortcut(&self, ui: &AppWindow, action: &str) {
        let set_volume = |v: i32, m: bool| {
            ui.set_volume(v);
            ui.set_muted(m);
            player::set_volume(v, m);
        };
        match action {
            "fullscreen" => ui.invoke_fullscreen_toggled(),
            "refresh" => ui.invoke_refresh_room(),
            "danmaku" => {
                let on = !ui.get_danmaku_on();
                ui.set_danmaku_on(on);
                self.show_toast(ui, if on { "弹幕已打开" } else { "弹幕已关闭" }.into());
            }
            "mute" => {
                let m = !ui.get_muted();
                set_volume(ui.get_volume(), m);
                self.show_toast(ui, if m { "已静音".into() } else { format!("音量 {}%", ui.get_volume()) });
            }
            "volume-up" | "volume-down" => {
                let step = if action == "volume-up" { 5 } else { -5 };
                let v = (ui.get_volume() + step).clamp(0, 100);
                set_volume(v, false);
                self.show_toast(ui, format!("音量 {v}%"));
            }
            "chat" if ui.get_fullscreen() => {
                let on = !ui.get_side_in_full();
                ui.set_side_in_full(on);
                self.show_toast(ui, if on { "已显示侧栏，按 C 收起" } else { "已收起侧栏" }.into());
            }
            "chat" => {
                let hidden = !ui.get_chat_hidden();
                ui.set_chat_hidden(hidden);
                self.show_toast(ui, if hidden { "已收起聊天区，按 C 展开" } else { "已展开聊天区" }.into());
            }
            "pause" => {
                if self.paused.get() {
                    // A live stream can't resume where it stopped; reload it.
                    self.play_current(ui);
                } else if ui.get_playing() {
                    self.paused.set(true);
                    ui.set_paused(true);
                    player::set_pause(true);
                    ui.set_player_message("已暂停，按空格继续".into());
                }
            }
            _ => {}
        }
    }

    fn play_current(&self, ui: &AppWindow) {
        self.paused.set(false);
        ui.set_paused(false);
        let line = ui.get_line_index().max(0) as usize;
        let target = self.room.borrow().as_ref().and_then(|r| r.urls.get(line).map(|u| (u.clone(), r.headers.clone())));
        if let Some((url, headers)) = target {
            ui.set_playing(false);
            ui.set_player_message("正在连接…".into());
            ui.set_player_busy(true);
            let seq = self.connect_watchdog(None);
            player::load(ui, &url, headers, seq);
        }
    }

    /// Some CDNs accept the connection and then send nothing. If a load hasn't
    /// produced a picture after 15 s, treat it like any other failure.
    /// Returns the new load's number, which tags that load's events.
    fn connect_watchdog(&self, multi_id: Option<i32>) -> u64 {
        let seq = self.load_seq.get() + 1;
        self.load_seq.set(seq);
        match multi_id {
            None => self.room_load.set(seq),
            Some(id) => {
                if let Some(m) = self.multi.borrow_mut().iter_mut().find(|m| m.id == id) {
                    m.load_seq = seq;
                }
            }
        }
        let gen = self.room_gen.current();
        slint::Timer::single_shot(Duration::from_secs(15), move || {
            on_ui(move |app, ui| {
                let timeout = Event::Error("连接超时".into());
                match multi_id {
                    None => {
                        if app.room_gen.current() == gen && ui.get_in_room() && !ui.get_playing() && app.room_load.get() == seq {
                            player::stop(ui);
                            app.on_player_event(ui, seq, timeout);
                        }
                    }
                    Some(id) => {
                        let stuck = app.multi.borrow().iter().any(|m| m.id == id && m.load_seq == seq);
                        let playing = (0..app.multi_tiles.row_count())
                            .filter_map(|i| app.multi_tiles.row_data(i))
                            .any(|t| t.id == id && t.playing);
                        if stuck && !playing {
                            multi_player::stop(id);
                            app.on_multi_event(ui, id, seq, timeout);
                        }
                    }
                }
            });
        });
        seq
    }

    fn on_player_event(&self, ui: &AppWindow, tag: u64, e: Event) {
        if let Event::Warning(m) = &e {
            // A setting mpv refused: switching lines wouldn't help.
            eprintln!("[player] {m}");
            return;
        }
        // Late events from a stream that has since been replaced.
        if !ui.get_in_room() || tag != self.room_load.get() {
            return;
        }
        match e {
            Event::PlaybackStarted => {
                self.retries.set(0);
                ui.set_playing(true);
                ui.set_player_busy(false);
                ui.set_player_message(SharedString::new());
            }
            Event::Buffering(true) => {
                ui.set_player_busy(true);
                ui.set_player_message(if ui.get_playing() { "缓冲中…" } else { "正在连接…" }.into())
            }
            Event::Buffering(false) => {
                if ui.get_playing() {
                    ui.set_player_busy(false);
                    ui.set_player_message(SharedString::new());
                }
            }
            Event::EndOfFile | Event::Error(_) => {
                let was_playing = ui.get_playing();
                let why = match &e {
                    Event::Error(m) if was_playing => format!("播放中断：{m}"),
                    Event::Error(m) => format!("连接失败：{m}"),
                    _ => "直播流已断开".to_string(),
                };
                ui.set_playing(false);
                // A line that never started: move on to the next one first.
                let line = ui.get_line_index().max(0) as usize;
                let lines = self.room.borrow().as_ref().map_or(0, |r| r.urls.len());
                if !was_playing && line + 1 < lines {
                    ui.set_line_index((line + 1) as i32);
                    self.play_current(ui);
                    let names = ui.get_lines();
                    let name = |i: usize| names.row_data(i).map(|n| n.to_string()).unwrap_or_else(|| format!("线路 {}", i + 1));
                    ui.set_player_message(format!("{} {why}，换到{}…", name(line), name(line + 1)).into());
                    return;
                }
                let n = self.retries.get();
                if n < 3 {
                    self.retries.set(n + 1);
                    ui.set_player_busy(true);
                    ui.set_player_message(format!("{why}，正在重连…").into());
                    let gen = self.room_gen.current();
                    // Only if nothing else (a line or quality the user picked,
                    // a refresh) has loaded a stream since.
                    let load = self.room_load.get();
                    slint::Timer::single_shot(Duration::from_secs(2), move || {
                        on_ui(move |app, ui| {
                            if app.room_gen.current() == gen && app.room_load.get() == load {
                                app.play_current(ui);
                            }
                        });
                    });
                } else {
                    ui.set_player_busy(false);
                    ui.set_player_message(format!("{why}，点左下角刷新重试").into());
                }
            }
            Event::Stopped | Event::VideoSize { .. } | Event::Warning(_) => {}
        }
    }

    fn leave_room(&self, ui: &AppWindow) {
        self.room_gen.bump();
        self.exit_timer.stop();
        *self.room.borrow_mut() = None;
        player::stop(ui);
        self.chat.set_vec(Vec::new());
        self.chat_backlog.borrow_mut().clear();
        ui.set_chat_paused(false);
        ui.set_chat_new(0);
        self.danmaku.set_vec(Vec::new());
        if ui.get_fullscreen() {
            chrome::set_fullscreen(ui, false, false);
        }
        ui.set_playing(false);
        ui.set_player_busy(false);
        ui.set_in_room(false);
        self.refresh_library(ui);
    }

    // ------------------------------------------------------------ follows & history

    fn toggle_follow(&self, ui: &AppWindow) {
        let Some((f, live, title)) = self.room.borrow().as_ref().map(|r| {
            (
                Follow {
                    site: r.site.id().to_string(),
                    room_id: r.detail.room_id.clone(),
                    user_name: r.detail.user_name.clone(),
                    avatar: r.detail.user_avatar.clone(),
                    added_at: store::now_secs(),
                    tag: String::new(),
                },
                r.detail.status,
                r.detail.title.clone(),
            )
        }) else {
            return;
        };
        let (site, room_id) = (f.site.clone(), f.room_id.clone());
        let now = self.store.borrow_mut().toggle_follow(f);
        ui.set_following(now);
        // Update the lists now, with the live state this room already told
        // us: otherwise a new follow showed as offline until the next refresh.
        self.refresh_library(ui);
        if now {
            let mut items: Vec<AnchorItem> = self.follows.iter().collect();
            if let Some(a) = items.iter_mut().find(|a| a.site == site.as_str() && a.room_id == room_id.as_str()) {
                a.live = live;
                a.subtitle = match (live, title.trim().is_empty()) {
                    (true, false) => title.as_str().into(),
                    (true, true) => "直播中".into(),
                    (false, _) => "未开播".into(),
                };
            }
            items.sort_by_key(|a| !a.live);
            if let Some(known) = self.known_live.borrow_mut().as_mut() {
                known.insert((site, room_id), live);
            }
            self.follows.set_vec(items);
            self.apply_picks();
            self.update_follow_note(ui);
        }
    }

    /// Rebuild both lists from the store (keeps already known live states).
    fn refresh_library(&self, ui: &AppWindow) {
        let store = self.store.borrow();
        let live: std::collections::HashMap<(String, String), bool> = self
            .follows
            .iter()
            .map(|a| ((a.site.to_string(), a.room_id.to_string()), a.live))
            .collect();
        let mut follows: Vec<AnchorItem> = store
            .data
            .follows
            .iter()
            .map(|f| {
                let is_live = live.get(&(f.site.clone(), f.room_id.clone())).copied().unwrap_or(false);
                let mut a = anchor_item(&f.site, &f.room_id, &f.user_name, if is_live { "直播中" } else { "" }, is_live);
                a.tag = f.tag.as_str().into();
                a
            })
            .collect();
        follows.sort_by_key(|a| !a.live);
        self.follows.set_vec(follows);
        self.apply_picks();
        self.follow_view.reset();
        drop(store);
        self.sync_anchor_follows();
        let store = self.store.borrow();
        let history: Vec<AnchorItem> = store
            .data
            .history
            .iter()
            .map(|h| anchor_item(&h.site, &h.room_id, &h.user_name, &if h.title.trim().is_empty() { ago(h.watched_at) } else { format!("{} · {}", h.title, ago(h.watched_at)) }, false))
            .collect();
        self.history.set_vec(history);
        self.update_follow_note(ui);
        self.load_anchor_avatars();
    }

    fn update_follow_note(&self, ui: &AppWindow) {
        let total = self.follows.row_count();
        let live = self.follows.iter().filter(|a| a.live).count();
        ui.set_follow_note(if total == 0 { String::new() } else { format!("{live} 位正在直播 · 共 {total} 位") }.into());
        ui.set_has_follows(total > 0);
        let tags = self.store.borrow().data.tags.clone();
        let mut labels: Vec<SharedString> = vec!["全部".into(), format!("直播中 {live}").into()];
        for t in &tags {
            let n = self.follows.iter().filter(|a| a.tag.as_str() == t).count();
            labels.push(format!("{t} {n}").into());
        }
        ui.set_follow_filter_labels(ModelRc::new(VecModel::from(labels)));
        let index = match &*self.follow_filter.borrow() {
            FollowFilter::All => 0,
            FollowFilter::Live => 1,
            FollowFilter::Tag(t) => tags.iter().position(|x| x == t).map(|p| p as i32 + 2).unwrap_or(0),
        };
        ui.set_follow_filter(index);
    }

    fn set_follow_filter(&self, ui: &AppWindow, index: i32) {
        let tags = self.store.borrow().data.tags.clone();
        let f = match index {
            1 => FollowFilter::Live,
            i if i >= 2 => tags.get(i as usize - 2).map(|t| FollowFilter::Tag(t.clone())).unwrap_or(FollowFilter::All),
            _ => FollowFilter::All,
        };
        *self.follow_filter.borrow_mut() = f;
        self.follow_view.reset();
        self.update_follow_note(ui);
    }

    fn tags_changed(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let tags = self.store.borrow().data.tags.clone();
        let gone = matches!(&*self.follow_filter.borrow(), FollowFilter::Tag(t) if !tags.contains(t));
        if gone {
            *self.follow_filter.borrow_mut() = FollowFilter::All;
        }
        let current = ui.global::<Prefs>().get_tags();
        match current.as_any().downcast_ref::<VecModel<SharedString>>() {
            Some(model) => sync_strings(model, &tags),
            None => ui.global::<Prefs>().set_tags(ModelRc::new(VecModel::from(
                tags.iter().map(SharedString::from).collect::<Vec<_>>(),
            ))),
        }
        self.refresh_library(&ui);
    }

    fn load_anchor_avatars(&self) {
        let store = self.store.borrow();
        let mut urls: Vec<(String, String, String)> = store
            .data
            .follows
            .iter()
            .map(|f| (f.site.clone(), f.room_id.clone(), f.avatar.clone()))
            .chain(store.data.history.iter().map(|h| (h.site.clone(), h.room_id.clone(), h.avatar.clone())))
            .filter(|(_, _, a)| !a.is_empty())
            .collect();
        urls.dedup();
        for (site, room_id, url) in urls {
            self.rt.spawn(async move {
                if let Some(px) = images::load(&url, 96).await {
                    on_ui(move |app, _ui| {
                        for model in [&app.follows, &app.history] {
                            for i in 0..model.row_count() {
                                if let Some(mut a) = model.row_data(i) {
                                    if a.site == site.as_str() && a.room_id == room_id.as_str() && !a.has_avatar {
                                        a.avatar = Image::from_rgba8(px.clone());
                                        a.has_avatar = true;
                                        model.set_row_data(i, a);
                                    }
                                }
                            }
                        }
                    });
                }
            });
        }
    }

    /// Ask each site whether the followed rooms are live, a few at a time.
    fn refresh_follow_status(&self, ui: &AppWindow) {
        let gen = self.follows_gen.bump();
        let follows = self.store.borrow().data.follows.clone();
        if follows.is_empty() {
            return;
        }
        ui.set_follows_refreshing(true);
        let sites = self.sites.clone();
        self.rt.spawn(async move {
            let mut results = Vec::new();
            for chunk in follows.chunks(6) {
                let mut set = tokio::task::JoinSet::new();
                for f in chunk {
                    let Some(site) = sites.iter().find(|s| s.id() == f.site).cloned() else { continue };
                    let (site_id, room_id) = (f.site.clone(), f.room_id.clone());
                    set.spawn(async move {
                        // The full detail also gives the current title, name and avatar.
                        let d = site.room_detail(&room_id).await.ok();
                        // None when the site could not be reached: keep what we knew.
                        let live = match &d {
                            Some(d) => Some(d.status),
                            None => site.live_status(&room_id).await.ok(),
                        };
                        let info = d.map(|d| (d.title, d.user_name, d.user_avatar));
                        (site_id, room_id, live, info)
                    });
                }
                while let Some(r) = set.join_next().await {
                    if let Ok(r) = r {
                        results.push(r);
                    }
                }
            }
            on_ui(move |app, ui| {
                if app.follows_gen.current() != gen {
                    return;
                }
                // Remember fresher names/avatars for next start.
                {
                    let mut store = app.store.borrow_mut();
                    let mut changed = false;
                    for (site, room, _, info) in &results {
                        let Some((_, name, avatar)) = info else { continue };
                        if let Some(f) = store.data.follows.iter_mut().find(|f| &f.site == site && &f.room_id == room) {
                            if (!name.is_empty() && &f.user_name != name) || (!avatar.is_empty() && &f.avatar != avatar) {
                                if !name.is_empty() {
                                    f.user_name = name.clone();
                                }
                                if !avatar.is_empty() {
                                    f.avatar = avatar.clone();
                                }
                                changed = true;
                            }
                        }
                    }
                    if changed {
                        store.save();
                    }
                }
                let mut items: Vec<AnchorItem> = app.follows.iter().collect();
                for a in items.iter_mut() {
                    let Some((_, _, live, info)) =
                        results.iter().find(|(s, r, _, _)| a.site == s.as_str() && a.room_id == r.as_str())
                    else {
                        continue;
                    };
                    let Some(live) = live else { continue };
                    a.live = *live;
                    let title = info.as_ref().map(|i| i.0.as_str()).unwrap_or("");
                    a.subtitle = match (*live, title.is_empty()) {
                        (true, false) => title.into(),
                        (true, true) => "直播中".into(),
                        (false, _) => "未开播".into(),
                    };
                    if let Some((_, name, _)) = info {
                        if !name.is_empty() {
                            a.user_name = name.as_str().into();
                        }
                    }
                }
                items.sort_by_key(|a| !a.live);
                // Notify for rooms that were seen offline last time and are live now.
                let now: std::collections::HashMap<(String, String), bool> = items
                    .iter()
                    .map(|a| ((a.site.to_string(), a.room_id.to_string()), a.live))
                    .collect();
                let before = app.known_live.borrow_mut().replace(now.clone());
                if let Some(before) = before {
                    if ui.global::<Prefs>().get_live_notify() && ui.global::<Prefs>().get_follow_auto() {
                        let names: Vec<String> = items
                            .iter()
                            .filter(|a| a.live && before.get(&(a.site.to_string(), a.room_id.to_string())) == Some(&false))
                            .map(|a| a.user_name.to_string())
                            .collect();
                        notify_live(names);
                    }
                }
                // A room that couldn't be checked (network hiccup) is tried again soon,
                // rather than waiting for the next auto refresh.
                if results.iter().any(|(_, _, live, _)| live.is_none()) {
                    slint::Timer::single_shot(Duration::from_secs(30), || {
                        on_ui(|app, ui| app.refresh_follow_status(ui));
                    });
                }
                app.follows.set_vec(items);
                app.apply_picks();
                app.follow_view.reset();
                ui.set_follows_refreshing(false);
                app.update_follow_note(ui);
                app.load_anchor_avatars();
            });
        });
    }

    // ------------------------------------------------------------ danmaku

    // ------------------------------------------------------------ accounts

    fn bilibili(&self) -> Option<Arc<dyn LiveSite>> {
        self.site_by_id("bilibili")
    }

    /// Show the saved account at once, then check in the background that it still works.
    fn bili_restore(&self, ui: &AppWindow) {
        let s = self.store.borrow().data.settings.clone();
        if s.bili_cookie.is_empty() || s.bili_uid <= 0 {
            return;
        }
        if let Some(site) = self.bilibili() {
            site.set_account(&s.bili_cookie, s.bili_uid);
        }
        self.show_bili_account(ui, &s.bili_name, &s.bili_face);
        let cookie = s.bili_cookie.clone();
        self.rt.spawn(async move {
            match bilibili::login::account(&cookie).await {
                Ok(Some(acc)) => on_ui(move |app, ui| app.bili_save(ui, cookie, acc)),
                Ok(None) => on_ui(|app, _| app.bili_logout()),
                // Offline or rate limited: keep the saved login.
                Err(e) => eprintln!("[bilibili] account check: {e}"),
            }
        });
    }

    fn show_bili_account(&self, ui: &AppWindow, name: &str, face: &str) {
        let p = ui.global::<Prefs>();
        p.set_bili_logged(true);
        p.set_bili_name(name.into());
        p.set_bili_has_face(false);
        let face = face.to_string();
        self.rt.spawn(async move {
            if let Some(px) = images::load(&face, 64).await {
                on_ui(move |_, ui| {
                    let p = ui.global::<Prefs>();
                    p.set_bili_face(Image::from_rgba8(px));
                    p.set_bili_has_face(true);
                });
            }
        });
    }

    fn bili_save(&self, ui: &AppWindow, cookie: String, acc: bilibili::login::Account) {
        if let Some(site) = self.bilibili() {
            site.set_account(&cookie, acc.uid);
        }
        self.show_bili_account(ui, &acc.name, &acc.face);
        let mut store = self.store.borrow_mut();
        let s = &mut store.data.settings;
        s.bili_cookie = cookie;
        s.bili_uid = acc.uid;
        s.bili_name = acc.name;
        s.bili_face = acc.face;
        store.save();
    }

    fn bili_logout(&self) {
        if let Some(site) = self.bilibili() {
            site.set_account("", 0);
        }
        {
            let mut store = self.store.borrow_mut();
            let s = &mut store.data.settings;
            s.bili_cookie.clear();
            s.bili_uid = 0;
            s.bili_name.clear();
            s.bili_face.clear();
            store.save();
        }
        if let Some(ui) = self.ui.upgrade() {
            let p = ui.global::<Prefs>();
            p.set_bili_logged(false);
            p.set_bili_name(SharedString::new());
            p.set_bili_has_face(false);
        }
    }

    fn qr_start(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        self.qr_timer.stop();
        self.qr_douyu.set(false);
        ui.global::<Prefs>().set_qr_site("哔哩哔哩".into());
        let gen = self.qr_gen.get() + 1;
        self.qr_gen.set(gen);
        let p = ui.global::<Prefs>();
        p.set_qr_open(true);
        p.set_qr_ready(false);
        p.set_qr_expired(false);
        p.set_qr_status("正在获取二维码…".into());
        self.rt.spawn(async move {
            let result = bilibili::login::generate().await;
            on_ui(move |app, ui| {
                if app.qr_gen.get() != gen {
                    return;
                }
                let p = ui.global::<Prefs>();
                match result.and_then(|(url, key)| Ok((qr_image(&url)?, key))) {
                    Ok((img, key)) => {
                        p.set_qr_image(img);
                        p.set_qr_ready(true);
                        p.set_qr_status("等待扫码".into());
                        *app.qr_key.borrow_mut() = key;
                        app.qr_polling.set(false);
                        app.qr_timer.start(slint::TimerMode::Repeated, Duration::from_secs(2), || {
                            on_ui(|app, _| app.qr_poll());
                        });
                    }
                    Err(e) => {
                        p.set_qr_expired(true);
                        p.set_qr_status(format!("获取二维码失败：{e}").into());
                    }
                }
            });
        });
    }

    fn qr_poll(&self) {
        if self.qr_polling.replace(true) {
            return;
        }
        let gen = self.qr_gen.get();
        let key = self.qr_key.borrow().clone();
        self.rt.spawn(async move {
            let result = bilibili::login::poll(&key).await;
            on_ui(move |app, ui| {
                app.qr_polling.set(false);
                if app.qr_gen.get() != gen {
                    return;
                }
                let p = ui.global::<Prefs>();
                use bilibili::login::Poll;
                match result {
                    Ok(Poll::Waiting) => {}
                    Ok(Poll::Scanned) => p.set_qr_status("已扫码，请在手机上点确认".into()),
                    Ok(Poll::Expired) => {
                        app.qr_timer.stop();
                        p.set_qr_expired(true);
                        p.set_qr_status("二维码已过期".into());
                    }
                    Ok(Poll::Done(cookie)) => {
                        app.qr_timer.stop();
                        p.set_qr_status("登录成功，正在读取账号…".into());
                        app.rt.spawn(async move {
                            let acc = bilibili::login::account(&cookie).await;
                            on_ui(move |app, ui| {
                                if app.qr_gen.get() != gen {
                                    return;
                                }
                                let p = ui.global::<Prefs>();
                                match acc {
                                    Ok(Some(acc)) => {
                                        app.bili_save(ui, cookie, acc);
                                        app.qr_close();
                                    }
                                    Ok(None) => {
                                        p.set_qr_expired(true);
                                        p.set_qr_status("登录没有生效，请重新扫码".into());
                                    }
                                    Err(e) => {
                                        p.set_qr_expired(true);
                                        p.set_qr_status(format!("{e}").into());
                                    }
                                }
                            });
                        });
                    }
                    // A dropped poll is retried on the next tick.
                    Err(e) => eprintln!("[bilibili] qr poll: {e}"),
                }
            });
        });
    }

    fn qr_close(&self) {
        self.qr_timer.stop();
        self.qr_gen.set(self.qr_gen.get() + 1);
        if let Some(ui) = self.ui.upgrade() {
            ui.global::<Prefs>().set_qr_open(false);
        }
    }

    // ------------------------------------------------------------ room extras

    fn add_super_chat(&self, sc: &live_core::LiveSuperChat) {
        let dup = (0..self.super_chats.row_count()).any(|i| {
            self.super_chats
                .row_data(i)
                .map(|r| r.user.as_str() == sc.user_name && r.text.as_str() == sc.message)
                .unwrap_or(false)
        });
        if !dup {
            // Newest first.
            self.super_chats.insert(
                0,
                ScItem { user: sc.user_name.clone().into(), text: sc.message.clone().into(), price: format!("¥{}", sc.price).into() },
            );
        }
    }

    fn load_super_chats(&self, site: Arc<dyn LiveSite>, detail: LiveRoomDetail, gen: u64) {
        self.rt.spawn(async move {
            let Ok(list) = site.super_chats(&detail).await else { return };
            on_ui(move |app, _| {
                if app.room_gen.current() != gen {
                    return;
                }
                for sc in list.iter().rev() {
                    app.add_super_chat(sc);
                }
            });
        });
    }

    fn show_toast(&self, ui: &AppWindow, text: String) {
        self.show_toast_for(ui, text, Duration::from_millis(2600));
    }

    fn show_toast_for(&self, ui: &AppWindow, text: String, time: Duration) {
        ui.set_toast(text.into());
        self.toast_timer.start(slint::TimerMode::SingleShot, time, || {
            on_ui(|_, ui| ui.set_toast(SharedString::new()));
        });
    }

    fn screenshot(&self, ui: &AppWindow) {
        let Some(snap) = player::snapshotter() else {
            self.show_toast(ui, "还没有画面，稍后再试".into());
            return;
        };
        let (y, mo, d, h, mi, s) = local_time();
        let name = format!("{}_{y:04}{mo:02}{d:02}_{h:02}{mi:02}{s:02}.png", safe_name(&ui.get_room_user()));
        std::thread::spawn(move || {
            let result = (|| -> anyhow::Result<std::path::PathBuf> {
                let frame = snap.grab()?;
                let dir = screenshot_dir();
                std::fs::create_dir_all(&dir)?;
                let path = dir.join(name);
                let img = image::RgbaImage::from_raw(frame.width, frame.height, frame.rgba)
                    .ok_or_else(|| anyhow::anyhow!("截图数据异常"))?;
                image::DynamicImage::ImageRgba8(img).to_rgb8().save(&path)?;
                Ok(path)
            })();
            on_ui(move |app, ui| match result {
                Ok(path) => app.show_toast(ui, format!("截图已保存到 图片\\NeatLive\\{}", path.file_name().unwrap_or_default().to_string_lossy())),
                Err(e) => app.show_toast(ui, format!("截图失败：{e}")),
            });
        });
    }

    // ------------------------------------------------------------ settings

    /// (Re)start the auto-exit countdown when entering a room, or stop it.
    fn arm_exit_timer(&self, ui: &AppWindow, in_room: bool) {
        let p = ui.global::<Prefs>();
        if !(in_room && p.get_auto_exit()) {
            self.exit_timer.stop();
            return;
        }
        let mins = pick(&AUTO_EXIT_MINUTES, p.get_auto_exit_index());
        self.exit_timer.start(slint::TimerMode::SingleShot, Duration::from_secs(mins * 60), || {
            on_ui(|app, ui| {
                app.record_window(ui);
                let _ = slint::quit_event_loop();
            });
        });
    }

    fn arm_follow_timer(&self, ui: &AppWindow) {
        let p = ui.global::<Prefs>();
        if !p.get_follow_auto() {
            self.follow_timer.stop();
            return;
        }
        let mins = pick(&FOLLOW_INTERVAL_MINUTES, p.get_follow_interval_index());
        self.follow_timer.start(slint::TimerMode::Repeated, Duration::from_secs(mins * 60), || {
            on_ui(|app, ui| app.refresh_follow_status(ui));
        });
    }

    /// Remember the normal window geometry (not fullscreen/maximized sizes).
    fn record_window(&self, ui: &AppWindow) {
        let w = ui.window();
        let mut store = self.store.borrow_mut();
        let s = &mut store.data.settings;
        if ui.get_fullscreen() {
            return;
        }
        s.maximized = w.is_maximized();
        if !s.maximized && !w.is_minimized() {
            let (pos, size) = (w.position(), w.size());
            s.window = Some((pos.x, pos.y, size.width, size.height));
        }
    }

    // ------------------------------------------------------------ backup & sync

    fn set_sync_status(&self, text: &str, busy: bool) {
        if let Some(ui) = self.ui.upgrade() {
            let p = ui.global::<Prefs>();
            p.set_sync_status(text.into());
            p.set_sync_busy(busy);
        }
    }

    fn backup_json(&self) -> String {
        serde_json::to_string_pretty(&self.store.borrow().backup()).unwrap_or_default()
    }

    /// Merge a backup and refresh everything that shows its data.
    fn apply_backup(&self, text: &str) -> anyhow::Result<String> {
        let b: store::Backup = serde_json::from_str(text.trim_start_matches('\u{feff}'))?;
        // Backups made before the rename say "SimpleLive".
        anyhow::ensure!(b.app == "NeatLive" || b.app == "SimpleLive", "这不是 NeatLive 的备份文件");
        let done = self.store.borrow_mut().restore(b);
        {
            let store = self.store.borrow();
            let s = &store.data.settings;
            self.shield_words.set_vec(s.shield_words.iter().map(SharedString::from).collect::<Vec<_>>());
            self.shield_users.set_vec(s.shield_users.iter().map(SharedString::from).collect::<Vec<_>>());
            *self.shield.borrow_mut() = Shield::build(&s.shield_words, &s.shield_users);
        }
        self.tags_changed();
        Ok(format!("已合并：新增 {} 位关注、{} 条历史", done.follows, done.history))
    }

    fn export_data(&self) {
        let (y, m, d, ..) = local_time();
        let Some(path) = rfd::FileDialog::new()
            .set_title("导出 NeatLive 数据")
            .set_file_name(format!("NeatLive-备份-{y:04}{m:02}{d:02}.json"))
            .add_filter("JSON", &["json"])
            .save_file()
        else {
            return;
        };
        match std::fs::write(&path, self.backup_json()) {
            Ok(()) => self.set_sync_status("已导出", false),
            Err(e) => self.set_sync_status(&format!("导出失败：{e}"), false),
        }
    }

    fn import_data(&self) {
        let Some(path) = rfd::FileDialog::new()
            .set_title("导入 NeatLive 数据")
            .add_filter("JSON", &["json"])
            .pick_file()
        else {
            return;
        };
        let result = std::fs::read_to_string(&path)
            .map_err(anyhow::Error::from)
            .and_then(|t| self.apply_backup(&t));
        match result {
            Ok(msg) => self.set_sync_status(&msg, false),
            Err(e) => self.set_sync_status(&format!("导入失败：{e}"), false),
        }
    }

    /// (folder URL ending in "NeatLive/", user, password) from the settings page.
    fn dav_target(&self) -> Option<(String, String, String)> {
        let ui = self.ui.upgrade()?;
        let p = ui.global::<Prefs>();
        let url = p.get_dav_url().trim().to_string();
        if !url.starts_with("https://") {
            // The login goes along with every request: never in the clear.
            let msg = if url.starts_with("http://") { "WebDAV 地址要以 https:// 开头，http 会把密码明文发出去" } else { "请先填写以 https:// 开头的 WebDAV 地址" };
            self.set_sync_status(msg, false);
            return None;
        }
        // Remember what was typed even if the app is killed later.
        {
            let mut store = self.store.borrow_mut();
            let s = &mut store.data.settings;
            s.dav_url = url.clone();
            s.dav_user = p.get_dav_user().to_string();
            s.dav_pass = p.get_dav_pass().to_string();
            store.save();
        }
        let base = format!("{}/NeatLive/", url.trim_end_matches('/'));
        Some((base, p.get_dav_user().to_string(), p.get_dav_pass().to_string()))
    }

    fn dav_upload(&self) {
        let Some((dir, user, pass)) = self.dav_target() else { return };
        self.set_sync_status("正在上传…", true);
        let body = self.backup_json();
        self.rt.spawn(async move {
            let result = async {
                let client = dav_client()?;
                // The folder may already exist (405); any other failure shows up on PUT.
                let _ = client
                    .request(reqwest::Method::from_bytes(b"MKCOL")?, &dir)
                    .basic_auth(&user, Some(&pass))
                    .send()
                    .await;
                let resp = client
                    .put(format!("{dir}backup.json"))
                    .basic_auth(&user, Some(&pass))
                    .header("content-type", "application/json")
                    .body(body)
                    .send()
                    .await?;
                dav_check(resp.status())?;
                anyhow::Ok(())
            }
            .await;
            on_ui(move |app, _| match result {
                Ok(()) => {
                    let (_, _, _, h, mi, _) = local_time();
                    app.set_sync_status(&format!("已上传（{h:02}:{mi:02}）"), false);
                }
                Err(e) => app.set_sync_status(&format!("上传失败：{e}"), false),
            });
        });
    }

    fn dav_download(&self) {
        let Some((dir, user, pass)) = self.dav_target() else { return };
        self.set_sync_status("正在下载…", true);
        self.rt.spawn(async move {
            let result = async {
                let client = dav_client()?;
                let mut resp = client
                    .get(format!("{dir}backup.json"))
                    .basic_auth(&user, Some(&pass))
                    .send()
                    .await?;
                if resp.status() == reqwest::StatusCode::NOT_FOUND {
                    // Uploaded before the rename: the folder was called SimpleLive.
                    let old = dir.trim_end_matches('/').trim_end_matches("NeatLive").to_string() + "SimpleLive/backup.json";
                    resp = client.get(old).basic_auth(&user, Some(&pass)).send().await?;
                }
                if resp.status() == reqwest::StatusCode::NOT_FOUND {
                    anyhow::bail!("云端还没有备份，先在另一台电脑上传");
                }
                dav_check(resp.status())?;
                anyhow::Ok(resp.text().await?)
            }
            .await;
            on_ui(move |app, _| match result.and_then(|t| app.apply_backup(&t)) {
                Ok(msg) => app.set_sync_status(&msg, false),
                Err(e) => app.set_sync_status(&format!("恢复失败：{e}"), false),
            });
        });
    }

    fn edit_shield(&self, users: bool, add: Option<String>, remove: Option<usize>) {
        let mut store = self.store.borrow_mut();
        let s = &mut store.data.settings;
        let list = if users { &mut s.shield_users } else { &mut s.shield_words };
        if let Some(t) = add.map(|t| t.trim().to_string()).filter(|t| !t.is_empty()) {
            if !list.contains(&t) {
                list.push(t);
            }
        }
        if let Some(i) = remove.filter(|&i| i < list.len()) {
            list.remove(i);
        }
        let model = if users { &self.shield_users } else { &self.shield_words };
        sync_strings(model, list);
        *self.shield.borrow_mut() = Shield::build(&s.shield_words, &s.shield_users);
        store.save();
    }

    fn push_chat(&self, user: &str, text: &str, color: Color) {
        self.add_chat(ChatMsg { user: user.into(), text: text.into(), color, hue: name_hue(user), count: 1, ..Default::default() });
    }

    /// Adds a chat line. Ordinary words someone already sent in the last
    /// few seconds add to that line's count instead of a new line. While
    /// the list is held still (paused, or the pointer is on it) new lines
    /// wait in the backlog.
    fn add_chat(&self, mut msg: ChatMsg) {
        let Some(ui) = self.ui.upgrade() else { return };
        let held = ui.get_chat_held();
        if !msg.key.is_empty() && self.merge_chat(&msg, held) {
            return;
        }
        if held {
            let mut b = self.chat_backlog.borrow_mut();
            b.push(msg);
            if b.len() > BACKLOG_LIMIT {
                b.remove(0);
            }
            ui.set_chat_new(b.len() as i32);
            return;
        }
        if msg.count < 1 {
            msg.count = 1;
        }
        if self.chat.row_count() >= CHAT_LIMIT {
            self.chat.remove(0);
        }
        self.chat.push(msg);
    }

    /// Count `msg` on a recent line with the same words; false if none.
    fn merge_chat(&self, msg: &ChatMsg, held: bool) -> bool {
        // Who already said these words lately: the count is people, not
        // messages, and one person repeating themself adds nothing.
        let mut people = self.chat_people.borrow_mut();
        people.retain(|_, (at, _)| msg.at - *at < MERGE_MS);
        if people.get(msg.key.as_str()).is_some_and(|(_, who)| who.contains(msg.user.as_str())) {
            return true;
        }
        let add = msg.count.max(1);
        let mut found = false;
        let fresh = |m: &ChatMsg| m.key == msg.key && msg.at - m.at < MERGE_MS;
        if held {
            let mut b = self.chat_backlog.borrow_mut();
            if let Some(m) = b.iter_mut().rev().find(|m| fresh(m)) {
                m.count += add;
                found = true;
            }
        }
        if !found {
            let n = self.chat.row_count();
            for i in (0..n).rev() {
                let Some(mut m) = self.chat.row_data(i) else { continue };
                if msg.at - m.at >= MERGE_MS {
                    break;
                }
                if m.key == msg.key {
                    m.count += add;
                    self.chat.set_row_data(i, m);
                    found = true;
                    break;
                }
            }
        }
        let entry = people.entry(msg.key.to_string()).or_insert_with(|| (msg.at, Default::default()));
        entry.1.insert(msg.user.to_string());
        found
    }

    /// The list moves again: show what arrived meanwhile.
    fn flush_chat(&self) {
        let backlog = std::mem::take(&mut *self.chat_backlog.borrow_mut());
        if let Some(ui) = self.ui.upgrade() {
            ui.set_chat_new(0);
        }
        // Only the newest fit the list anyway.
        let skip = backlog.len().saturating_sub(CHAT_LIMIT);
        for msg in backlog.into_iter().skip(skip) {
            self.add_chat(msg);
        }
    }

    /// Drop danmaku that has scrolled fully off the left edge. Once none is
    /// left, nothing moves and the window stops redrawing every frame.
    fn drop_old_danmaku(&self, ui: &AppWindow) {
        if self.danmaku.row_count() == 0 {
            return;
        }
        let now = ui.get_now_ms();
        let ttl = ((ui.get_player_width() + 1400.0) / ui.get_dm_speed()) as i32;
        while self.danmaku.row_count() > 0 && now - self.danmaku.row_data(0).map(|d| d.start).unwrap_or(now) > ttl {
            self.danmaku.remove(0);
        }
    }

    fn on_messages(&self, ui: &AppWindow, msgs: Vec<LiveMessage>) {
        let now = ui.get_now_ms();
        let speed = ui.get_dm_speed();
        let max_lanes = (ui.get_dm_max_lanes().max(1) as usize).min(LANES);
        let font = 20.0f32;

        self.drop_old_danmaku(ui);

        // Messages per second over the last few seconds, for the "busy" note.
        {
            let t = std::time::Instant::now();
            let mut r = self.chat_rate.borrow_mut();
            r.push_back((t, msgs.len()));
            while r.front().is_some_and(|(at, _)| t.duration_since(*at) > Duration::from_secs(3)) {
                r.pop_front();
            }
            let rate = r.iter().map(|(_, n)| n).sum::<usize>() / 3;
            ui.set_chat_rate(rate as i32);
            // On at 20 a second, off again only below 12.
            ui.set_chat_busy(if ui.get_chat_busy() { rate >= 12 } else { rate >= 20 });
        }
        // Names of the anchors you follow, to mark when they speak.
        let followed: std::collections::HashSet<String> =
            self.store.borrow().data.follows.iter().map(|f| f.user_name.clone()).filter(|n| !n.is_empty()).collect();

        let mut room = self.room.borrow_mut();
        for m in msgs {
            match m {
                LiveMessage::Chat { user_name, message, color } => {
                    if ui.global::<Prefs>().get_shield_on() && self.shield.borrow().blocks(&user_name, &message) {
                        continue;
                    }
                    let text_color = if color == Rgb::WHITE { ui_text(ui) } else { rgb(color) };
                    let star = followed.contains(&user_name);
                    self.add_chat(ChatMsg {
                        hue: name_hue(&user_name),
                        // A followed person's words are never folded into a count.
                        key: if star { SharedString::new() } else { merge_key(&message).into() },
                        at: now,
                        star,
                        user: user_name.into(),
                        text: message.clone().into(),
                        color: text_color,
                        count: 1,
                        ..Default::default()
                    });
                    if let Some(r) = room.as_mut() {
                        let est = message.chars().map(|c| if c.is_ascii() { 0.55 } else { 1.0 }).sum::<f32>() * font;
                        // First lane whose last item has fully entered the screen.
                        let free = (0..max_lanes).find(|&l| {
                            let (start, w) = r.lanes[l];
                            start == i32::MIN || (now - start) as f32 * speed > w + 24.0
                        });
                        if let Some(lane) = free {
                            r.lanes[lane] = (now, est);
                            self.danmaku.push(DanmakuItem {
                                text: message.into(),
                                color: rgb(color),
                                lane: lane as i32,
                                start: now,
                            });
                        }
                    }
                }
                LiveMessage::SuperChat(sc) => {
                    self.add_super_chat(&sc);
                    self.add_chat(ChatMsg {
                        hue: name_hue(&sc.user_name),
                        user: sc.user_name.into(),
                        text: sc.message.clone().into(),
                        price: format!("¥{}", sc.price).into(),
                        color: ui_text(ui),
                        super_chat: true,
                        count: 1,
                        at: now,
                        ..Default::default()
                    });
                }
                LiveMessage::Online(n) => {
                    if let Some(r) = room.as_ref() {
                        let mut meta = short_name(r.site.id()).to_string();
                        if let Some(c) = &r.detail.category_name {
                            meta.push_str(" · ");
                            meta.push_str(c);
                        }
                        meta.push_str(&format!(" · {} 人气", format_online(n)));
                        ui.set_room_meta(meta.into());
                    }
                }
                LiveMessage::Gift { .. } => {}
            }
        }
    }
}

/// What counts as "the same words" for merging: no spaces or case, and any
/// run of one character cut to two, so ？？？ and ？？？？？, 666 and 6666,
/// 哈哈哈 and 哈哈哈哈哈 are one line.
fn merge_key(text: &str) -> String {
    let mut out = String::new();
    let (mut last, mut run) = (None, 0);
    for c in text.chars().filter(|c| !c.is_whitespace()).flat_map(char::to_lowercase) {
        if Some(c) == last {
            run += 1;
        } else {
            last = Some(c);
            run = 1;
        }
        if run <= 2 {
            out.push(c);
        }
    }
    // Map full- and half-width question and exclamation marks together.
    out.replace('?', "？").replace('!', "！")
}

fn muted(ui: &AppWindow) -> Color {
    ui.global::<Theme>().get_muted()
}

fn ui_text(ui: &AppWindow) -> Color {
    ui.global::<Theme>().get_text()
}

/// Forward danmaku to the UI in 100 ms batches to keep wake-ups low.
async fn pump_danmaku(mut session: live_core::DanmakuSession, gen: u64) {
    let mut batch = Vec::new();
    let mut tick = tokio::time::interval(Duration::from_millis(100));
    loop {
        tokio::select! {
            ev = session.rx.recv() => match ev {
                Some(DanmakuEvent::Message(m)) => batch.push(m),
                Some(DanmakuEvent::Connected) => on_ui(move |app, ui| {
                    if app.room_gen.current() == gen { app.push_chat("系统", "弹幕已连接", muted(ui)); }
                }),
                Some(DanmakuEvent::Disconnected(why)) => on_ui(move |app, ui| {
                    if app.room_gen.current() == gen { app.push_chat("系统", &format!("弹幕断开，正在重连（{why}）"), muted(ui)); }
                }),
                None => return,
            },
            _ = tick.tick() => {
                if !batch.is_empty() {
                    let msgs = std::mem::take(&mut batch);
                    on_ui(move |app, ui| {
                        if app.room_gen.current() == gen { app.on_messages(ui, msgs); }
                    });
                }
            }
        }
    }
}

impl App {
    /// Mark the ticked rooms in the follow list.
    fn apply_picks(&self) {
        let picked = self.picked.borrow();
        for i in 0..self.follows.row_count() {
            let Some(mut a) = self.follows.row_data(i) else { continue };
            let on = picked.iter().any(|(s, r)| a.site.as_str() == s && a.room_id.as_str() == r);
            if a.picked != on {
                a.picked = on;
                self.follows.set_row_data(i, a);
            }
        }
    }

    fn toggle_pick(&self, ui: &AppWindow, site: &str, room_id: &str) {
        {
            let mut picked = self.picked.borrow_mut();
            if let Some(i) = picked.iter().position(|(s, r)| s == site && r == room_id) {
                picked.remove(i);
            } else if picked.len() < MULTI_LIMIT {
                picked.push((site.to_string(), room_id.to_string()));
            }
            ui.set_follow_picked(picked.len() as i32);
        }
        self.apply_picks();
    }

    fn cancel_pick(&self, ui: &AppWindow) {
        self.picked.borrow_mut().clear();
        ui.set_follow_picked(0);
        ui.set_follow_picking(false);
        self.apply_picks();
    }

    fn watch_picked(&self, ui: &AppWindow) {
        let rooms: Vec<(String, String, String)> = self
            .picked
            .borrow()
            .iter()
            .map(|(site, room)| {
                let name = self
                    .follows
                    .iter()
                    .find(|a| a.site.as_str() == site && a.room_id.as_str() == room)
                    .map(|a| a.user_name.to_string())
                    .unwrap_or_else(|| room.clone());
                (site.clone(), room.clone(), name)
            })
            .collect();
        self.cancel_pick(ui);
        self.open_multi(ui, rooms);
    }

    /// Open the multi-room page with these (site, room id, name) entries.
    fn open_multi(&self, ui: &AppWindow, rooms: Vec<(String, String, String)>) {
        self.leave_multi(ui);
        for (i, (site_id, room_id, name)) in rooms.into_iter().take(MULTI_LIMIT).enumerate() {
            let Some(site) = self.site_by_id(&site_id) else { continue };
            let id = self.multi_next.get();
            self.multi_next.set(id + 1);
            // Only the first room starts with sound.
            let muted = i > 0 || ui.get_muted();
            multi_player::add(id, muted);
            self.multi_tiles.push(MultiTile {
                id,
                site_name: short_name(&site_id).into(),
                name: name.into(),
                title: SharedString::new(),
                info: SharedString::new(),
                message: "正在获取直播信息".into(),
                busy: true,
                playing: false,
                muted,
            });
            self.multi.borrow_mut().push(MultiRoom {
                id,
                site,
                room_id,
                urls: vec![],
                headers: vec![],
                line: 0,
                retries: 0,
                gen: 0,
                load_seq: 0,
            });
            self.multi_resolve(id);
        }
        self.multi_regrid(ui);
        ui.set_in_multi(true);
    }

    /// The page picks its own grid shape; the players just need a fresh frame.
    fn multi_regrid(&self, ui: &AppWindow) {
        ui.window().request_redraw();
    }

    fn leave_multi(&self, ui: &AppWindow) {
        multi_player::clear(ui);
        self.multi.borrow_mut().clear();
        self.multi_tiles.set_vec(Vec::new());
        ui.set_in_multi(false);
    }

    fn multi_tile(&self, id: i32, f: impl FnOnce(&mut MultiTile)) {
        if let Some(i) = self.multi_tiles.iter().position(|t| t.id == id) {
            let mut t = self.multi_tiles.row_data(i).unwrap();
            f(&mut t);
            self.multi_tiles.set_row_data(i, t);
        }
    }

    /// Look up the room and its stream, then start playing (also used to refresh).
    fn multi_resolve(&self, id: i32) {
        let Some((site, room_id, gen)) = self.multi.borrow_mut().iter_mut().find(|m| m.id == id).map(|m| {
            m.gen += 1;
            m.retries = 0;
            (m.site.clone(), m.room_id.clone(), m.gen)
        }) else {
            return;
        };
        multi_player::stop(id);
        self.multi_tile(id, |t| {
            t.playing = false;
            t.busy = true;
            t.message = "正在获取直播信息".into();
        });
        let pref = self.ui.upgrade().map(|ui| ui.global::<Prefs>().get_quality_pref()).unwrap_or(0);
        self.rt.spawn(async move {
            let result = async {
                let detail = site.room_detail(&room_id).await?;
                if !detail.status {
                    return anyhow::Ok((detail, None));
                }
                let qualities = site.play_qualities(&detail).await?;
                let qi = preferred_quality(qualities.len(), pref);
                let Some(quality) = qualities.get(qi).cloned() else {
                    anyhow::bail!("没有可用的清晰度");
                };
                let urls = site.play_urls(&detail, &quality).await?;
                Ok((detail, Some((quality.quality, urls))))
            }
            .await;
            on_ui(move |app, ui| {
                let current = app.multi.borrow().iter().any(|m| m.id == id && m.gen == gen);
                if !current {
                    return;
                }
                match result {
                    Err(e) => app.multi_tile(id, |t| {
                        t.busy = false;
                        t.message = format!("打开失败：{e}").into();
                    }),
                    Ok((detail, stream)) => {
                        app.multi_tile(id, |t| {
                            t.name = detail.user_name.clone().into();
                            t.title = detail.title.clone().into();
                        });
                        match stream {
                            None => app.multi_tile(id, |t| {
                                t.busy = false;
                                t.message = "主播暂未开播".into();
                            }),
                            Some((_, p)) if p.urls.is_empty() => app.multi_tile(id, |t| {
                                t.busy = false;
                                t.message = "没有可用的播放线路".into();
                            }),
                            Some((quality, p)) => {
                                if let Some(m) = app.multi.borrow_mut().iter_mut().find(|m| m.id == id) {
                                    m.urls = p.urls;
                                    m.headers = p.headers.into_iter().collect();
                                    m.line = 0;
                                }
                                app.multi_tile(id, |t| t.info = quality.into());
                                app.multi_play(ui, id);
                            }
                        }
                    }
                }
            });
        });
    }

    fn multi_play(&self, ui: &AppWindow, id: i32) {
        let target = self.multi.borrow().iter().find(|m| m.id == id).and_then(|m| {
            let name = format!("线路 {}", m.line + 1);
            m.urls.get(m.line).map(|u| (u.clone(), m.headers.clone(), name, m.urls.len()))
        });
        let Some((url, headers, line_name, lines)) = target else { return };
        self.multi_tile(id, |t| {
            t.playing = false;
            t.busy = true;
            t.message = "正在连接".into();
            let quality = t.info.split(" · ").next().unwrap_or_default().to_string();
            t.info = if lines > 1 { format!("{quality} · {line_name}") } else { quality }.into();
        });
        let seq = self.connect_watchdog(Some(id));
        multi_player::load(ui, id, &url, headers, seq);
    }

    fn on_multi_event(&self, ui: &AppWindow, id: i32, tag: u64, e: Event) {
        if let Event::Warning(m) = &e {
            eprintln!("[multi {id}] {m}");
            return;
        }
        // Only the cell's latest load counts.
        if !self.multi.borrow().iter().any(|m| m.id == id && m.load_seq == tag) {
            return;
        }
        match e {
            Event::PlaybackStarted => {
                if let Some(m) = self.multi.borrow_mut().iter_mut().find(|m| m.id == id) {
                    m.retries = 0;
                }
                self.multi_tile(id, |t| {
                    t.playing = true;
                    t.busy = false;
                    t.message = SharedString::new();
                });
            }
            Event::Buffering(on) => self.multi_tile(id, |t| {
                if !t.playing {
                    t.busy = true;
                } else if on {
                    t.message = "缓冲中".into();
                } else {
                    t.message = SharedString::new();
                }
            }),
            Event::EndOfFile | Event::Error(_) => {
                let why = match &e {
                    Event::Error(m) => format!("播放中断：{m}"),
                    _ => "直播流已断开".to_string(),
                };
                // Try the next line, then reconnect a few times, then give up.
                let next = self.multi.borrow_mut().iter_mut().find(|m| m.id == id).map(|m| {
                    if m.line + 1 < m.urls.len() {
                        m.line += 1;
                        Some(true)
                    } else if m.retries < 3 {
                        m.retries += 1;
                        m.line = 0;
                        Some(false)
                    } else {
                        None
                    }
                });
                match next {
                    Some(Some(true)) => self.multi_play(ui, id),
                    Some(Some(false)) => {
                        self.multi_tile(id, |t| {
                            t.playing = false;
                            t.busy = true;
                            t.message = format!("{why}，正在重连").into();
                        });
                        slint::Timer::single_shot(Duration::from_secs(2), move || {
                            on_ui(move |app, ui| {
                                // Unless the cell was refreshed or reloaded since.
                                if app.multi.borrow().iter().any(|m| m.id == id && m.load_seq == tag) {
                                    app.multi_play(ui, id);
                                }
                            });
                        });
                    }
                    Some(None) => self.multi_tile(id, |t| {
                        t.playing = false;
                        t.busy = false;
                        t.message = format!("{why}，鼠标移上来点刷新重试").into();
                    }),
                    None => {}
                }
            }
            Event::Stopped | Event::VideoSize { .. } | Event::Warning(_) => {}
        }
    }

    fn multi_toggle_mute(&self, id: i32) {
        let mut muted = false;
        self.multi_tile(id, |t| {
            t.muted = !t.muted;
            muted = t.muted;
        });
        multi_player::set_muted(id, muted);
    }

    fn multi_remove(&self, ui: &AppWindow, id: i32) {
        multi_player::remove(ui, id);
        self.multi.borrow_mut().retain(|m| m.id != id);
        if let Some(i) = self.multi_tiles.iter().position(|t| t.id == id) {
            self.multi_tiles.remove(i);
        }
        if self.multi_tiles.row_count() == 0 {
            self.leave_multi(ui);
        } else {
            self.multi_regrid(ui);
        }
    }

    fn multi_open_single(&self, ui: &AppWindow, id: i32) {
        let target = self.multi.borrow().iter().find(|m| m.id == id).map(|m| (m.site.clone(), m.room_id.clone()));
        if let Some((site, room_id)) = target {
            self.leave_multi(ui);
            self.open_room_on(ui, site, room_id);
        }
    }
}

impl App {
    fn set_device_status(&self, text: &str, busy: bool) {
        if let Some(ui) = self.ui.upgrade() {
            let p = ui.global::<Prefs>();
            p.set_device_status(text.into());
            p.set_device_busy(busy);
        }
    }

    /// Refresh everything that shows synced data.
    fn synced_data_changed(&self, ui: &AppWindow) {
        {
            let store = self.store.borrow();
            let s = &store.data.settings;
            sync_strings(&self.shield_words, &s.shield_words);
            *self.shield.borrow_mut() = Shield::build(&s.shield_words, &s.shield_users);
        }
        self.tags_changed();
        self.refresh_library(ui);
    }

    fn sync_received(&self, ui: &AppWindow, r: sync::Received) {
        // Queued before sync was switched off (or from an earlier session).
        if self.lan.borrow().as_ref().map(|l| l.session().to_string()) != Some(r.session.clone()) {
            return;
        }
        let (kind, last) = (r.kind, r.last);
        let mut stage = self.sync_stage.borrow_mut();
        if r.index <= 1 {
            // A new transfer; whatever an unfinished one left is dropped.
            *stage = Some((r.kind, r.overwrite, Vec::new()));
        }
        match stage.as_mut() {
            Some((k, _, items)) if *k == r.kind => items.extend(r.items),
            // A later piece with no start (or of another kind): ignore it.
            _ => return,
        }
        if !last {
            return;
        }
        let Some((_, overwrite, items)) = stage.take() else { return };
        drop(stage);
        // Complete: hold it until the person here accepts it.
        let offer = SyncOffer { from: r.from, kind, items, overwrite };
        let what = offer.what();
        self.sync_waiting.borrow_mut().push_back(offer);
        let body = format!("{} 发来{}，打开 NeatLive 确认是否导入", self.sync_waiting.borrow().back().map_or("", |o| o.from.as_str()), what);
        self.set_device_status(&body, false);
        std::thread::spawn(move || {
            use tauri_winrt_notification::Toast;
            let _ = Toast::new(Toast::POWERSHELL_APP_ID).title("NeatLive 同步").text1(&body).show();
        });
        self.sync_ask_next(ui);
    }

    /// Show the oldest waiting transfer, unless one is already showing.
    fn sync_ask_next(&self, ui: &AppWindow) {
        if ui.get_sync_ask_shown() {
            return;
        }
        let waiting = self.sync_waiting.borrow();
        let Some(o) = waiting.front() else { return };
        ui.set_sync_ask_from(o.from.clone().into());
        ui.set_sync_ask_what(o.what().into());
        ui.set_sync_ask_can_replace(o.overwrite);
        ui.set_sync_ask_replace(false);
        ui.set_sync_ask_shown(true);
    }

    fn sync_ask_done(&self, ui: &AppWindow, accept: bool, replace: bool) {
        let Some(o) = self.sync_waiting.borrow_mut().pop_front() else { return };
        let msg = if accept {
            let n = sync::import(&mut self.store.borrow_mut(), o.kind, &o.items, replace && o.overwrite);
            self.synced_data_changed(ui);
            format!("已导入{} {} 条{}", o.kind.label(), n, if replace && o.overwrite { "，替换了原有数据" } else { "，已合并" })
        } else {
            format!("已拒绝 {} 发来的{}", o.from, o.kind.label())
        };
        self.set_device_status(&msg, false);
        // The next one, after this dialog has gone.
        slint::Timer::single_shot(Duration::from_millis(250), || on_ui(|app, ui| app.sync_ask_next(ui)));
    }

    fn lan_toggled(&self, ui: &AppWindow, on: bool) {
        self.lan_devices.set_vec(Vec::new());
        if !on {
            self.lan.borrow_mut().take();
            self.sync_stage.borrow_mut().take();
            // Transfers not yet accepted are dropped with the session.
            self.sync_waiting.borrow_mut().clear();
            ui.set_sync_ask_shown(false);
            self.set_device_status("", false);
            return;
        }
        let p = ui.global::<Prefs>();
        let addrs = sync::local_addresses();
        // The original phone app scans "ip:port;ip:port".
        let qr_text = addrs.iter().map(|a| format!("{a}:{}", sync::HTTP_PORT)).collect::<Vec<_>>().join(";");
        match (!qr_text.is_empty()).then(|| qr_image(&qr_text)) {
            Some(Ok(img)) => {
                p.set_lan_qr(img);
                p.set_lan_qr_ready(true);
            }
            _ => p.set_lan_qr_ready(false),
        }
        p.set_lan_self(
            format!(
                "本机：{}{}",
                sync::device_name(),
                if addrs.is_empty() { String::new() } else { format!(" · 地址 {}", addrs.join("、")) }
            )
            .into(),
        );
        // Debug aid: SIMPLELIVE_SYNC_BIND=127.0.0.1 keeps the ports on this machine.
        let bind = std::env::var("SIMPLELIVE_SYNC_BIND").unwrap_or_else(|_| "0.0.0.0".into());
        let on_device: Arc<dyn Fn(sync::Device) + Send + Sync> =
            Arc::new(|d| on_ui(move |app, _ui| app.lan_device_found(d)));
        let on_receive: Arc<dyn Fn(sync::Received) + Send + Sync> =
            Arc::new(|r| on_ui(move |app, ui| app.sync_received(ui, r)));
        self.set_device_status("正在开启…", false);
        self.rt.spawn(async move {
            // Debug aid: SIMPLELIVE_SYNC_PORT moves the ports (UDP is the next one).
            let port = std::env::var("SIMPLELIVE_SYNC_PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(sync::HTTP_PORT);
            let result = sync::Lan::start(&bind, port, on_device, on_receive).await;
            on_ui(move |app, ui| match result {
                Ok(lan) => {
                    if ui.global::<Prefs>().get_lan_on() {
                        *app.lan.borrow_mut() = Some(Arc::new(lan));
                        app.set_device_status("", false);
                    }
                }
                Err(e) => {
                    ui.global::<Prefs>().set_lan_on(false);
                    app.set_device_status(&format!("局域网同步开不了：{e:#}"), false);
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
            self.rt.spawn(async move { lan.hello().await });
        }
    }

    /// Everything this device sends, in the order the original app sends it.
    fn sync_payload(&self, with_tags: bool) -> Vec<(sync::Kind, Vec<serde_json::Value>)> {
        let store = self.store.borrow();
        let mut kinds = vec![sync::Kind::Follow];
        if with_tags {
            kinds.push(sync::Kind::Tag);
        }
        kinds.extend([sync::Kind::History, sync::Kind::Shield]);
        kinds.into_iter().map(|k| (k, sync::export(&store.data, k))).collect()
    }

    fn sent_summary(sent: &[(sync::Kind, usize)]) -> String {
        let parts: Vec<String> = sent.iter().map(|(k, n)| format!("{} {n} 条", k.label())).collect();
        format!("已发送：{}", parts.join("、"))
    }

    fn lan_send(&self, ui: &AppWindow, address: String) {
        let overwrite = ui.global::<Prefs>().get_sync_overwrite();
        let payload = self.sync_payload(true);
        self.set_device_status(&format!("正在发送给 {address}…"), true);
        self.rt.spawn(async move {
            let mut sent = vec![];
            let mut err = None;
            for (kind, items) in payload {
                match sync::lan_send(&address, kind, items, overwrite).await {
                    Ok(n) => sent.push((kind, n)),
                    Err(e) => {
                        err = Some(format!("发送{}失败：{e:#}", kind.label()));
                        break;
                    }
                }
            }
            on_ui(move |app, _ui| match err {
                Some(e) => app.set_device_status(&e, false),
                None => app.set_device_status(&App::sent_summary(&sent), false),
            });
        });
    }

}

impl App {
    /// One summary line per account; "" when it isn't set.
    fn account_summary(site: &str, cookie: &str) -> String {
        if cookie.trim().is_empty() {
            return String::new();
        }
        match site {
            "douyu" => {
                let name = live_core::sites::douyu::login::nickname(cookie);
                let who = if name.is_empty() { "已登录".to_string() } else { format!("已登录：{name}") };
                let renew = !live_core::sites::douyu::login::cookie_value(cookie, "LTP0").is_empty();
                format!("{who}{}", if renew { "，到期会自动续期" } else { "" })
            }
            "douyin" if !live_core::sites::douyu::login::cookie_value(cookie, "sessionid").is_empty() => "已登录".to_string(),
            "kuaishou" if !live_core::sites::douyu::login::cookie_value(cookie, "userId").is_empty() => "已登录".to_string(),
            _ => format!("已配置 Cookie（{} 个字段）", cookie.split(';').filter(|p| p.contains('=')).count()),
        }
    }

    fn account_cookie(&self, site: &str) -> String {
        let store = self.store.borrow();
        let s = &store.data.settings;
        match site {
            "douyu" => s.douyu_cookie.clone(),
            "douyin" => s.douyin_cookie.clone(),
            "kuaishou" => s.kuaishou_cookie.clone(),
            _ => String::new(),
        }
    }

    /// Hand the cookie to the site, save it and refresh the settings row.
    fn account_set(&self, site: &str, cookie: String) {
        if cookie.is_empty() && weblogin::supported(site) {
            // Logging out also forgets the login window's browser session.
            weblogin::forget(site);
        }
        if let Some(s) = self.site_by_id(site) {
            s.set_account(&cookie, 0);
        }
        let summary = Self::account_summary(site, &cookie);
        {
            let mut store = self.store.borrow_mut();
            let s = &mut store.data.settings;
            match site {
                "douyu" => s.douyu_cookie = cookie,
                "douyin" => s.douyin_cookie = cookie,
                "kuaishou" => s.kuaishou_cookie = cookie,
                _ => return,
            }
            store.save();
        }
        if let Some(ui) = self.ui.upgrade() {
            let p = ui.global::<Prefs>();
            match site {
                "douyu" => p.set_douyu_account(summary.into()),
                "douyin" => p.set_douyin_account(summary.into()),
                _ => p.set_kuaishou_account(summary.into()),
            }
        }
    }

    fn accounts_restore(&self) {
        for site in ["douyu", "douyin", "kuaishou"] {
            let c = self.account_cookie(site);
            if !c.is_empty() {
                self.account_set(site, c);
            }
        }
    }

    /// Accepts a bare cookie, a "Cookie: …" header line, or a copied header block.
    fn normalize_cookie(text: &str) -> String {
        let mut lines: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
        if let Some(l) = lines.iter().find(|l| l.to_ascii_lowercase().starts_with("cookie:")) {
            lines = vec![l];
        }
        let joined = lines.join("; ");
        let body = match joined.split_once(':') {
            Some((k, v)) if k.trim().eq_ignore_ascii_case("cookie") => v,
            _ => joined.as_str(),
        };
        body.split(';')
            .map(str::trim)
            .filter(|p| p.contains('='))
            .collect::<Vec<_>>()
            .join("; ")
    }

    fn cookie_save(&self, ui: &AppWindow, text: &str) {
        let p = ui.global::<Prefs>();
        let site = p.get_cookie_site().to_string();
        let cookie = Self::normalize_cookie(text);
        if cookie.is_empty() {
            p.set_cookie_error("这不像 Cookie：应该是一串 名字=值; 名字=值 的内容".into());
            return;
        }
        if site == "douyu" && live_core::sites::douyu::login::cookie_value(&cookie, "acf_uid").is_empty() {
            p.set_cookie_error("这段 Cookie 里没有斗鱼的登录信息（acf_uid），请确认已经登录，并且复制的是 www.douyu.com 的 Cookie".into());
            return;
        }
        self.account_set(&site, cookie);
        p.set_cookie_error(SharedString::new());
        p.set_cookie_site(SharedString::new());
    }

    /// Open the platform's own login page in a WebView2 window (a child process)
    /// and take the cookies once the user has logged in there.
    fn web_login(&self, ui: &AppWindow, site: String) {
        let p = ui.global::<Prefs>();
        if !p.get_web_login_site().is_empty() || !weblogin::supported(&site) {
            return;
        }
        let exe = match std::env::current_exe() {
            Ok(e) => e,
            Err(_) => return,
        };
        p.set_web_login_site(site.clone().into());
        std::thread::spawn(move || {
            let mut cmd = std::process::Command::new(exe);
            #[cfg(windows)]
            {
                // CREATE_NO_WINDOW: no console window for the child in debug builds.
                use std::os::windows::process::CommandExt;
                cmd.creation_flags(0x0800_0000);
            }
            let out = cmd
                .args([weblogin::ARG, site.as_str()])
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null())
                .output();
            let text = out.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
            let line = text.lines().rev().find(|l| l.starts_with("COOKIE ") || l.starts_with("ERROR ")).unwrap_or("").to_string();
            on_ui(move |app, ui| {
                ui.global::<Prefs>().set_web_login_site(SharedString::new());
                if let Some(c) = line.strip_prefix("COOKIE ") {
                    app.account_set(&site, App::normalize_cookie(c));
                    app.show_toast(ui, "登录成功".into());
                } else if let Some(e) = line.strip_prefix("ERROR ") {
                    app.show_toast(ui, e.to_string());
                }
            });
        });
    }

    fn cookie_open_web(&self, ui: &AppWindow) {
        let url = match ui.global::<Prefs>().get_cookie_site().as_str() {
            "douyu" => "https://www.douyu.com/",
            "douyin" => "https://www.douyin.com/",
            _ => "https://live.kuaishou.com/",
        };
        let _ = std::process::Command::new("explorer.exe").arg(url).spawn();
    }

    // ------------------------------------------------------------ Douyu QR login

    fn douyu_qr_start(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        self.qr_timer.stop();
        self.qr_douyu.set(true);
        let gen = self.qr_gen.get() + 1;
        self.qr_gen.set(gen);
        let p = ui.global::<Prefs>();
        p.set_qr_site("斗鱼".into());
        p.set_qr_open(true);
        p.set_qr_ready(false);
        p.set_qr_expired(false);
        p.set_qr_status("正在获取二维码…".into());
        let slot = self.douyu_qr.clone();
        self.rt.spawn(async move {
            let result = live_core::sites::douyu::login::QrSession::start().await;
            let result = match result {
                Ok((session, url)) => {
                    *slot.lock().await = Some(session);
                    Ok(url)
                }
                Err(e) => Err(e),
            };
            on_ui(move |app, ui| {
                if app.qr_gen.get() != gen {
                    return;
                }
                let p = ui.global::<Prefs>();
                match result.and_then(|url| qr_image(&url)) {
                    Ok(img) => {
                        p.set_qr_image(img);
                        p.set_qr_ready(true);
                        p.set_qr_status("等待扫码".into());
                        app.qr_polling.set(false);
                        app.qr_timer.start(slint::TimerMode::Repeated, Duration::from_secs(2), || {
                            on_ui(|app, _| app.douyu_qr_poll());
                        });
                    }
                    Err(e) => {
                        p.set_qr_expired(true);
                        p.set_qr_status(format!("获取二维码失败：{e}").into());
                    }
                }
            });
        });
    }

    fn douyu_qr_poll(&self) {
        if self.qr_polling.replace(true) {
            return;
        }
        let gen = self.qr_gen.get();
        let slot = self.douyu_qr.clone();
        self.rt.spawn(async move {
            let result = match slot.lock().await.as_mut() {
                Some(s) => s.poll().await,
                None => Ok(live_core::sites::douyu::login::Poll::Expired),
            };
            on_ui(move |app, ui| {
                app.qr_polling.set(false);
                if app.qr_gen.get() != gen {
                    return;
                }
                let p = ui.global::<Prefs>();
                use live_core::sites::douyu::login::Poll;
                match result {
                    Ok(Poll::Waiting) => {}
                    Ok(Poll::Scanned) => p.set_qr_status("已扫码，请在手机上点确认".into()),
                    Ok(Poll::Expired) => {
                        app.qr_timer.stop();
                        p.set_qr_expired(true);
                        p.set_qr_status("二维码已过期".into());
                    }
                    Ok(Poll::Done(cookie)) => {
                        app.qr_timer.stop();
                        app.account_set("douyu", cookie);
                        app.qr_close();
                    }
                    Err(e) => {
                        // Confirmation failures are final; a dropped poll is retried.
                        if e.to_string().contains("请") {
                            app.qr_timer.stop();
                            p.set_qr_expired(true);
                            p.set_qr_status(format!("{e}").into());
                        } else {
                            eprintln!("[douyu] qr poll: {e}");
                        }
                    }
                }
            });
        });
    }
}

fn main() -> anyhow::Result<()> {
    // Child process for Douyin / Kuaishou web login (see weblogin.rs).
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some(weblogin::ARG) {
        std::process::exit(weblogin::run(args.get(2).map(String::as_str).unwrap_or("")));
    }
    // Before the data is read: a second copy would save over the first's changes.
    if !instance::claim(tray::show) {
        return Ok(());
    }
    bundled_mpv::install();
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build()?;
    let ui = AppWindow::new()?;

    let store = Store::load();
    let settings = store.data.settings.clone();
    if settings.debug_log {
        if let Err(e) = winsys::start_log() {
            eprintln!("debug log: {e}");
        }
    }
    let start_dark = if settings.theme_follow { winsys::system_dark().unwrap_or(settings.dark) } else { settings.dark };
    ui.global::<Theme>().set_dark(start_dark);
    if !noto_installed() {
        // Trial type falls back to YaHei, which only has regular and bold.
        let t = ui.global::<Theme>();
        t.set_ui_font("Microsoft YaHei UI".into());
        t.set_w_normal(400);
        t.set_w_strong(700);
        t.set_w_search(400);
    }
    // Start already blended to the saved theme so launch does not animate.
    ui.global::<Theme>().set_mix(if start_dark { 1.0 } else { 0.0 });
    ui.global::<Prefs>().set_theme_follow(settings.theme_follow);
    ui.global::<Prefs>().set_sidebar_collapsed(settings.sidebar_collapsed);
    ui.global::<Prefs>().set_close_to_tray(settings.close_to_tray);
    {
        let p = ui.global::<Prefs>();
        let i = settings.accent_index.clamp(0, ACCENTS.len() as i32 - 1);
        p.set_accent_index(i);
        ui.global::<Theme>().set_accent_base(accent_color(i));
        p.set_always_on_top(settings.always_on_top);
        p.set_show_avatar(settings.show_avatar);
        p.set_live_list_folded(settings.live_list_folded);
    }
    // Follow the Windows light/dark setting while that option is on.
    let follow_system = {
        let weak = ui.as_weak();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            if ui.global::<Prefs>().get_theme_follow() {
                if let Some(dark) = winsys::system_dark() {
                    if ui.global::<Theme>().get_dark() != dark {
                        ui.global::<Theme>().set_dark(dark);
                    }
                }
            }
        }
    };
    // Debug aid: SIMPLELIVE_DEBUG_FPS prints frames drawn per second.
    let fps_timer = slint::Timer::default();
    #[cfg(windows)]
    if std::env::var_os("SIMPLELIVE_DEBUG_FPS").is_some() {
        let last = Cell::new(0u32);
        fps_timer.start(slint::TimerMode::Repeated, Duration::from_secs(1), move || {
            let n = chrome::win::FRAMES.load(std::sync::atomic::Ordering::SeqCst);
            eprintln!("fps {}", n.wrapping_sub(last.replace(n)));
        });
    }
    let theme_timer = slint::Timer::default();
    theme_timer.start(slint::TimerMode::Repeated, Duration::from_secs(2), follow_system.clone());
    ui.global::<Prefs>().on_theme_follow_changed(follow_system);
    ui.set_danmaku_on(settings.dm_on);
    {
        let (font, opacity, area, speed) = settings.dm_values();
        ui.set_dm_size(font.clamp(16, 28));
        ui.set_dm_opacity(opacity.clamp(40, 100));
        ui.set_dm_area(area.clamp(25, 100));
        // Speed moves in steps of 0.1×.
        ui.set_dm_rate(((speed + 5) / 10 * 10).clamp(50, 150));
    }
    ui.set_volume(settings.volume);
    // Debug aid: SIMPLELIVE_MUTE=1 starts muted without touching the saved setting.
    let test_mute = std::env::var_os("SIMPLELIVE_MUTE").is_some();
    ui.set_muted(settings.muted || test_mute);
    player::set_volume(settings.volume, settings.muted || test_mute);

    #[allow(unused_mut)]
    let mut sites = live_core::all_sites();
    // Debug aid: SIMPLELIVE_DEMO=<folder of pictures> shows made-up rooms and
    // chat on every platform tab, for screenshots without real people in them.
    #[cfg(debug_assertions)]
    if let Ok(dir) = std::env::var("SIMPLELIVE_DEMO") {
        sites = live_core::sites::demo::sites(&dir);
    }
    ui.set_greeting(greeting().into());

    let follows_model: Rc<VecModel<AnchorItem>> = Rc::new(VecModel::default());
    let follow_filter = Rc::new(RefCell::new(FollowFilter::All));
    let app = Rc::new(App {
        ui: ui.as_weak(),
        rt,
        shown: RefCell::new(sites.clone()),
        sites,
        rooms: Rc::new(VecModel::default()),
        chat: Rc::new(VecModel::default()),
        chat_backlog: RefCell::new(Vec::new()),
        danmaku: Rc::new(VecModel::default()),
        feed: RefCell::new(Feed::Recommend),
        page: RefCell::new(0),
        home_gen: Generation::default(),
        room_gen: Generation::default(),
        room: RefCell::new(None),
        room_target: RefCell::new(None),
        follows: follows_model.clone(),
        anchors: Rc::new(VecModel::default()),
        history: Rc::new(VecModel::default()),
        store: RefCell::new(store),
        retries: Cell::new(0),
        follows_gen: Generation::default(),
        cat_rooms: Rc::new(VecModel::default()),
        cat_page: RefCell::new(0),
        cat_gen: Generation::default(),
        cat_tree: RefCell::new((String::new(), Vec::new())),
        home_cats: RefCell::default(),
        home_cats_loading: RefCell::default(),
        home_cat_width: Cell::new(0.0),
        cat_tree_gen: Generation::default(),
        cat_subs: Rc::new(VecModel::default()),
        cat_sub: RefCell::new(None),
        shield: RefCell::new(Shield::build(&settings.shield_words, &settings.shield_users)),
        shield_words: Rc::new(VecModel::from(
            settings.shield_words.iter().map(SharedString::from).collect::<Vec<_>>(),
        )),
        shield_users: Rc::new(VecModel::from(
            settings.shield_users.iter().map(SharedString::from).collect::<Vec<_>>(),
        )),
        exit_timer: slint::Timer::default(),
        follow_timer: slint::Timer::default(),
        super_chats: Rc::new(VecModel::default()),
        toast_timer: slint::Timer::default(),
        qr_timer: slint::Timer::default(),
        qr_gen: Cell::new(0),
        qr_key: RefCell::new(String::new()),
        qr_polling: Cell::new(false),
        qr_douyu: Cell::new(false),
        douyu_qr: Arc::default(),
        iptv: Arc::new(iptv::Iptv::new()),
        tv_channels: RefCell::new(Vec::new()),
        tv_view: Rc::new(VecModel::default()),
        tv_gen: Cell::new(0),
        tv_loaded: RefCell::new(String::new()),
        follow_filter: follow_filter.clone(),
        follow_view: Rc::new(slint::FilterModel::new(follows_model.clone(), {
            let f = follow_filter.clone();
            Box::new(move |a: &AnchorItem| match &*f.borrow() {
                FollowFilter::All => true,
                FollowFilter::Live => a.live,
                FollowFilter::Tag(t) => a.tag.as_str() == t,
            }) as Box<dyn Fn(&AnchorItem) -> bool>
        })),
        known_live: RefCell::new(None),
        picked: RefCell::new(Vec::new()),
        multi: RefCell::new(Vec::new()),
        multi_tiles: Rc::new(VecModel::default()),
        multi_next: Cell::new(1),
        load_seq: Cell::new(0),
        room_load: Cell::new(0),
        quality_pick: Cell::new(0),
        paused: Cell::new(false),
        lan: RefCell::new(None),
        sync_stage: RefCell::new(None),
        chat_rate: RefCell::new(Default::default()),
        chat_people: RefCell::new(Default::default()),
        sync_waiting: RefCell::new(Default::default()),
        lan_devices: Rc::new(VecModel::default()),
    });
    {
        let p = ui.global::<Prefs>();
        p.set_lan_devices(ModelRc::from(app.lan_devices.clone()));
        let a = app.clone();
        p.on_lan_toggled(move |on| {
            if let Some(ui) = a.ui.upgrade() {
                a.lan_toggled(&ui, on);
            }
        });
        let a = app.clone();
        p.on_lan_rescan(move || a.lan_rescan());
        let a = app.clone();
        {
            let a = app.clone();
            ui.on_sync_ask_done(move |ok, replace| {
                if let Some(ui) = a.ui.upgrade() {
                    a.sync_ask_done(&ui, ok, replace);
                }
            });
        }
        p.on_lan_send(move |addr| {
            if let Some(ui) = a.ui.upgrade() {
                a.lan_send(&ui, addr.trim().to_string());
            }
        });
    }
    ui.set_multi_tiles(ModelRc::from(app.multi_tiles.clone()));
    multi_player::set_volume(settings.volume);
    ui.set_super_chats(ModelRc::from(app.super_chats.clone()));
    ui.on_open_url(|u| open_in_browser(&u));
    {
        let p = ui.global::<Prefs>();
        p.set_quality_pref(settings.quality_pref);
        p.set_hwdec(settings.hwdec);
        p.set_aspect(settings.aspect);
        p.set_dm_stroke(settings.dm_stroke);
        p.set_shield_on(settings.shield_on);
        p.set_auto_exit(settings.auto_exit);
        p.set_auto_exit_index(settings.auto_exit_index);
        p.set_follow_auto(settings.follow_auto);
        p.set_follow_interval_index(settings.follow_interval_index);
        p.set_remember_window(settings.remember_window);
        p.set_live_notify(settings.live_notify);
        p.set_dav_url(settings.dav_url.as_str().into());
        p.set_dav_user(settings.dav_user.as_str().into());
        p.set_dav_pass(settings.dav_pass.as_str().into());
        p.set_tags(ModelRc::new(VecModel::from(
            app.store.borrow().data.tags.iter().map(SharedString::from).collect::<Vec<_>>(),
        )));
        p.set_mpv_options(settings.mpv_options.clone().into());
        p.set_version(env!("CARGO_PKG_VERSION").into());
        p.set_shield_words(ModelRc::from(app.shield_words.clone()));
        p.set_shield_users(ModelRc::from(app.shield_users.clone()));
        let a = app.clone();
        p.on_player_changed(move || {
            if let Some(ui) = a.ui.upgrade() {
                player::set_options(player_options(&ui));
            }
        });
        let a = app.clone();
        p.on_timers_changed(move || {
            if let Some(ui) = a.ui.upgrade() {
                a.arm_exit_timer(&ui, ui.get_in_room());
                a.arm_follow_timer(&ui);
            }
        });
        let a = app.clone();
        p.on_add_word(move |t| a.edit_shield(false, Some(t.to_string()), None));
        let a = app.clone();
        p.on_remove_word(move |i| a.edit_shield(false, None, Some(i.max(0) as usize)));
        let a = app.clone();
        p.on_add_user(move |t| a.edit_shield(true, Some(t.to_string()), None));
        let a = app.clone();
        p.on_remove_user(move |i| a.edit_shield(true, None, Some(i.max(0) as usize)));
        let a = app.clone();
        p.on_bili_login(move || a.qr_start());
        let a = app.clone();
        p.on_qr_refresh(move || if a.qr_douyu.get() { a.douyu_qr_start() } else { a.qr_start() });
        let a = app.clone();
        p.on_douyu_login(move || a.douyu_qr_start());
        let a = app.clone();
        p.on_account_clear(move |site| a.account_set(&site, String::new()));
        let a = app.clone();
        p.on_web_login(move |site| {
            if let Some(ui) = a.ui.upgrade() {
                a.web_login(&ui, site.to_string());
            }
        });
        let a = app.clone();
        p.on_cookie_edit(move |site| {
            if let Some(ui) = a.ui.upgrade() {
                let p = ui.global::<Prefs>();
                p.set_cookie_error(SharedString::new());
                p.set_cookie_site(site);
            }
        });
        let a = app.clone();
        p.on_cookie_save(move |text| {
            if let Some(ui) = a.ui.upgrade() {
                a.cookie_save(&ui, &text);
            }
        });
        let a = app.clone();
        p.on_cookie_open_web(move || {
            if let Some(ui) = a.ui.upgrade() {
                a.cookie_open_web(&ui);
            }
        });
        let a = app.clone();
        p.on_qr_close(move || a.qr_close());
        let a = app.clone();
        p.on_bili_logout(move || a.bili_logout());
        let a = app.clone();
        p.on_export_data(move || a.export_data());
        let a = app.clone();
        p.on_import_data(move || a.import_data());
        let a = app.clone();
        p.on_dav_upload(move || a.dav_upload());
        let a = app.clone();
        p.on_dav_download(move || a.dav_download());
    }
    {
        // Platform tabs: saved order and visibility, then the last-used one.
        let start = app
            .sites
            .iter()
            .position(|x| x.id() == settings.site_id)
            .unwrap_or((settings.site_index.max(0) as usize).min(app.sites.len() - 1));
        ui.set_site_index(start as i32);
        ui.set_cat_site_index(start as i32);
        app.apply_site_order(&ui);
        let p = ui.global::<Prefs>();
        p.set_multi_gap(settings.multi_gap.clamp(0, 2));
        p.set_gpu_pref(winsys::gpu_preference());
        p.set_debug_log(settings.debug_log);
        if settings.debug_log {
            p.set_log_status("正在记录，日志在 %APPDATA%\\NeatLive\\logs".into());
        }
        let a = app.clone();
        p.on_gpu_pref_changed(move || {
            if let Some(ui) = a.ui.upgrade() {
                let pref = ui.global::<Prefs>().get_gpu_pref();
                if !winsys::set_gpu_preference(pref) {
                    a.show_toast(&ui, "显卡偏好没能保存".into());
                }
            }
        });
        let a = app.clone();
        p.on_debug_log_changed(move |on| {
            let Some(ui) = a.ui.upgrade() else { return };
            {
                let mut store = a.store.borrow_mut();
                store.data.settings.debug_log = on;
                store.save();
            }
            let p = ui.global::<Prefs>();
            if on {
                match winsys::start_log() {
                    Ok(_) => p.set_log_status("正在记录，日志在 %APPDATA%\\NeatLive\\logs".into()),
                    Err(e) => p.set_log_status(format!("开不了日志：{e}").into()),
                }
            } else {
                p.set_log_status("已关闭，下次启动起不再记录".into());
            }
        });
        p.on_open_log_folder(|| {
            if let Some(dir) = winsys::log_dir() {
                let _ = std::fs::create_dir_all(&dir);
                let _ = std::process::Command::new("explorer.exe").arg(dir).spawn();
            }
        });
        let a = app.clone();
        p.on_multi_gap_changed(move || {
            if let Some(ui) = a.ui.upgrade() {
                let mut store = a.store.borrow_mut();
                store.data.settings.multi_gap = ui.global::<Prefs>().get_multi_gap();
                store.save();
            }
        });
        let a = app.clone();
        p.on_site_move(move |i, d| {
            if let Some(ui) = a.ui.upgrade() {
                a.site_move(&ui, i.max(0) as usize, d);
            }
        });
        let a = app.clone();
        p.on_site_toggle(move |i, on| {
            if let Some(ui) = a.ui.upgrade() {
                a.site_toggle(&ui, i.max(0) as usize, on);
            }
        });
    }
    app.bili_restore(&ui);
    app.accounts_restore();
    player::set_options(player_options(&ui));
    app.arm_follow_timer(&ui);
    if settings.remember_window {
        if let Some((x, y, w, h)) = settings.window {
            // Skip a spot that is no longer on any monitor (e.g. a monitor that's switched off).
            if w >= 400 && h >= 300 && on_screen(x + 80, y + 16) {
                ui.window().set_position(slint::PhysicalPosition::new(x, y));
                ui.window().set_size(slint::PhysicalSize::new(w, h));
            }
        }
        if settings.maximized {
            ui.window().set_maximized(true);
        }
    }
    {
        let a = app.clone();
        ui.window().on_close_requested(move || {
            let Some(ui) = a.ui.upgrade() else { return slint::CloseRequestResponse::HideWindow };
            a.record_window(&ui);
            // Not decided yet: ask (once, if they tick 记住).
            if !a.store.borrow().data.settings.close_asked {
                ui.set_close_ask_tray(ui.global::<Prefs>().get_close_to_tray());
                ui.set_close_ask_shown(true);
                return slint::CloseRequestResponse::KeepWindowShown;
            }
            if !ui.global::<Prefs>().get_close_to_tray() {
                return slint::CloseRequestResponse::HideWindow;
            }
            // Keep running in the tray; say so once.
            chrome::hide_to_tray(&ui);
            let first = {
                let mut store = a.store.borrow_mut();
                let first = !store.data.settings.tray_hint_shown;
                if first {
                    store.data.settings.tray_hint_shown = true;
                    store.save();
                }
                first
            };
            if first {
                use tauri_winrt_notification::Toast;
                let _ = Toast::new(Toast::POWERSHELL_APP_ID)
                    .title("NeatLive 在后台运行")
                    .text1("点任务栏右下角的图标可以打开。想点关闭就退出，可以在设置 → 窗口里改。")
                    .show();
            }
            slint::CloseRequestResponse::KeepWindowShown
        });
        {
            let a = app.clone();
            ui.on_close_ask_done(move |go, to_tray, remember| {
                let Some(ui) = a.ui.upgrade() else { return };
                if !go {
                    return;
                }
                ui.global::<Prefs>().set_close_to_tray(to_tray);
                {
                    let mut store = a.store.borrow_mut();
                    let s = &mut store.data.settings;
                    s.close_to_tray = to_tray;
                    s.close_asked = remember;
                    // They just chose the tray; no need to tell them it's there.
                    s.tray_hint_shown |= to_tray;
                    store.save();
                }
                if to_tray {
                    chrome::hide_to_tray(&ui);
                } else {
                    let _ = slint::quit_event_loop();
                }
            });
        }
        {
            let a = app.clone();
            tray::on_menu(move || {
                let Some(ui) = a.ui.upgrade() else { return };
                let follows: Vec<AnchorItem> = a.follows.iter().collect();
                let a2 = a.clone();
                traymenu::show(&ui, &follows, move || {
                    let (a3, a4) = (a2.clone(), a2.clone());
                    traymenu::Actions {
                        open: Box::new(move |site, id| {
                            if let Some(ui) = a2.ui.upgrade() {
                                chrome::bring_back(&ui);
                                ui.invoke_open_anchor(site.into(), id.into());
                            }
                        }),
                        show: Box::new(move || {
                            if let Some(ui) = a3.ui.upgrade() {
                                chrome::bring_back(&ui);
                            }
                        }),
                        quit: Box::new(move || {
                            if let Some(ui) = a4.ui.upgrade() {
                                a4.record_window(&ui);
                            }
                            let _ = slint::quit_event_loop();
                        }),
                    }
                });
            });
        }
        let a = app.clone();
        tray::on_events(
            {
                let a = a.clone();
                move || {
                    if let Some(ui) = a.ui.upgrade() {
                        chrome::bring_back(&ui);
                    }
                }
            },
            move || {
                if let Some(ui) = a.ui.upgrade() {
                    a.record_window(&ui);
                }
                let _ = slint::quit_event_loop();
            },
        );
    }
    ui.set_cat_rooms(ModelRc::from(app.cat_rooms.clone()));
    ui.set_cat_subs(ModelRc::from(app.cat_subs.clone()));
    ui.set_follows(ModelRc::from(app.follow_view.clone()));
    ui.set_live_follows(ModelRc::new(slint::FilterModel::new(app.follows.clone(), |a: &AnchorItem| a.live)));
    {
        let a = app.clone();
        ui.on_follow_filter_changed(move |i| {
            if let Some(ui) = a.ui.upgrade() {
                a.set_follow_filter(&ui, i);
            }
        });
        let a = app.clone();
        ui.on_follow_set_tag(move |site, id, tag| {
            a.store.borrow_mut().set_tag(&site, &id, &tag);
            for i in 0..a.follows.row_count() {
                if let Some(mut r) = a.follows.row_data(i) {
                    if r.site == site && r.room_id == id {
                        r.tag = tag.clone();
                        a.follows.set_row_data(i, r);
                    }
                }
            }
            a.follow_view.reset();
            if let Some(ui) = a.ui.upgrade() {
                a.update_follow_note(&ui);
            }
        });
        let a = app.clone();
        ui.on_unfollow(move |site, id| {
            a.store.borrow_mut().unfollow(&site, &id);
            if let Some(ui) = a.ui.upgrade() {
                a.refresh_library(&ui);
            }
        });
        let p = ui.global::<Prefs>();
        let a = app.clone();
        p.on_add_tag(move |t| {
            if a.store.borrow_mut().add_tag(&t) {
                a.tags_changed();
            }
        });
        let a = app.clone();
        p.on_remove_tag(move |i| {
            a.store.borrow_mut().remove_tag(i.max(0) as usize);
            a.tags_changed();
        });
    }
    ui.set_history(ModelRc::from(app.history.clone()));
    ui.set_rooms(ModelRc::from(app.rooms.clone()));
    ui.set_search_anchors(ModelRc::from(app.anchors.clone()));
    ui.set_home_anchor_mode(settings.search_anchors);
    ui.set_chat(ModelRc::from(app.chat.clone()));
    ui.set_danmaku(ModelRc::from(app.danmaku.clone()));
    APP.with(|a| *a.borrow_mut() = Some(app.clone()));

    let with = |f: fn(&App, &AppWindow)| {
        let app = app.clone();
        move || {
            if let Some(ui) = app.ui.upgrade() {
                f(&app, &ui);
            }
        }
    };

    // When the chat goes quiet, clear the danmaku that has left the screen.
    let danmaku_timer = slint::Timer::default();
    danmaku_timer.start(slint::TimerMode::Repeated, Duration::from_secs(1), with(|app, ui| app.drop_old_danmaku(ui)));

    ui.on_load_more(with(|app, ui| app.load_more(ui)));
    {
        let p = ui.global::<Prefs>();
        let w = ui.as_weak();
        p.on_always_on_top_changed(move || {
            if let Some(ui) = w.upgrade() {
                chrome::set_topmost(&ui, ui.global::<Prefs>().get_always_on_top());
            }
        });
        let w = ui.as_weak();
        p.on_settings_search(move |q| {
            let Some(ui) = w.upgrade() else { return };
            let p = ui.global::<Prefs>();
            let q = q.trim().to_lowercase();
            let hits: Vec<bool> = settings_index::PAGES
                .iter()
                .map(|t| q.is_empty() || q.split_whitespace().all(|w| t.to_lowercase().contains(w)))
                .collect();
            let cur = p.get_settings_page().max(0) as usize;
            if !hits.get(cur).copied().unwrap_or(false) {
                if let Some(i) = hits.iter().position(|&h| h) {
                    p.set_settings_page(i as i32);
                }
            }
            p.set_settings_hits(ModelRc::new(VecModel::from(hits)));
        });
    }
    ui.on_chat_clear(with(|app, _| {
        app.chat.set_vec(Vec::new());
        app.chat_backlog.borrow_mut().clear();
    }));
    ui.on_chat_pause_changed(with(|app, ui| {
        if !ui.get_chat_held() {
            app.flush_chat();
        }
    }));
    ui.on_screenshot(with(|app, ui| app.screenshot(ui)));
    ui.set_tv_channels(ModelRc::from(app.tv_view.clone()));
    ui.on_tv_shown(with(|app, ui| app.tv_shown(ui)));
    ui.on_tv_add_file(with(|app, ui| app.tv_add_file(ui)));
    ui.on_tv_remove_source(with(|app, ui| app.tv_remove(ui)));
    ui.on_tv_retry(with(|app, ui| app.load_tv(ui, ui.get_tv_source_index())));
    {
        let a = app.clone();
        ui.on_tv_source_selected(move |i| {
            if let Some(ui) = a.ui.upgrade() {
                a.load_tv(&ui, i);
            }
        });
        let a = app.clone();
        ui.on_tv_group_selected(move |i| {
            if let Some(ui) = a.ui.upgrade() {
                a.show_tv_group(&ui, i);
            }
        });
        let a = app.clone();
        ui.on_tv_channel_open(move |i| {
            if let Some(ui) = a.ui.upgrade() {
                a.tv_open(&ui, i);
            }
        });
        let a = app.clone();
        ui.on_tv_add_url(move |u| {
            if let Some(ui) = a.ui.upgrade() {
                a.tv_add(&ui, u.to_string());
            }
        });
    }
    ui.on_audio_only_toggled(with(|_, ui| {
        let on = !ui.get_audio_only();
        ui.set_audio_only(on);
        player::set_audio_only(on);
        // A live stream only shows video again from its next keyframe; reconnecting is quicker and sure.
        if !on && ui.get_playing() {
            ui.invoke_refresh_room();
        }
    }));
    ui.on_categories_shown(with(|app, ui| app.show_categories(ui)));
    ui.on_cat_load_more(with(|app, ui| app.load_more_in(ui, Pane::Cat)));
    ui.on_cat_back(with(|app, ui| app.close_sub(ui)));
    ui.on_cat_retry(with(|app, ui| {
        if ui.get_cat_current().is_empty() {
            app.load_categories(ui);
        } else {
            app.reload_cat_rooms(ui);
        }
    }));
    {
        let app = app.clone();
        ui.on_cat_site_selected(move |i| {
            let Some(ui) = app.ui.upgrade() else { return };
            if ui.get_cat_site_index() == i && !app.cat_tree.borrow().1.is_empty() {
                return;
            }
            ui.set_cat_site_index(i);
            app.close_sub(&ui);
            app.load_categories(&ui);
        });
    }
    {
        let app = app.clone();
        ui.on_cat_group_selected(move |i| {
            if let Some(ui) = app.ui.upgrade() {
                app.show_group(&ui, i.max(0) as usize);
            }
        });
    }
    {
        let app = app.clone();
        ui.on_cat_sub_selected(move |i| {
            if let Some(ui) = app.ui.upgrade() {
                app.open_sub(&ui, i.max(0) as usize);
            }
        });
    }
    ui.on_retry(with(|app, ui| app.reload_feed(ui)));
    {
        let app = app.clone();
        ui.on_home_cat_width(move |w| {
            if (app.home_cat_width.get() - w).abs() < 0.5 {
                return;
            }
            app.home_cat_width.set(w);
            if let Some(ui) = app.ui.upgrade() {
                app.layout_home_cats(&ui);
            }
        });
    }
    ui.on_home_cat_recommend(with(|app, ui| {
        *app.feed.borrow_mut() = Feed::Recommend;
        app.reload_feed(ui);
    }));
    {
        let app2 = app.clone();
        let app = app.clone();
        ui.on_home_cat_opening(move |g| {
            if let Some(ui) = app.ui.upgrade() {
                app.home_cat_opening(&ui, g.max(0) as usize);
            }
        });
        ui.on_home_cat_picked(move |g, s| {
            if let Some(ui) = app2.ui.upgrade() {
                app2.home_cat_picked(&ui, g.max(0) as usize, s.max(0) as usize);
            }
        });
    }
    {
        let app = app.clone();
        ui.on_site_selected(move |i| {
            let Some(ui) = app.ui.upgrade() else { return };
            ui.set_site_index(i);
            // A search carries over to the newly picked platform.
            if !matches!(&*app.feed.borrow(), Feed::Search(_)) {
                *app.feed.borrow_mut() = Feed::Recommend;
            }
            app.reload_feed(&ui);
        });
    }
    {
        let app = app.clone();
        ui.on_search(move |k| {
            let Some(ui) = app.ui.upgrade() else { return };
            let k = k.trim().to_string();
            if k.is_empty() {
                *app.feed.borrow_mut() = Feed::Recommend;
                app.reload_feed(&ui);
            } else if let Some((site, id)) = room_id_from_input(&k) {
                match site.and_then(|s| app.site_by_id(s)) {
                    Some(site) => app.open_room_on(&ui, site, id),
                    None => app.open_room(&ui, id),
                }
            } else {
                *app.feed.borrow_mut() = Feed::Search(k);
                app.reload_feed(&ui);
            }
        });
    }
    {
        let app = app.clone();
        ui.on_anchor_mode_changed(move |_| {
            let Some(ui) = app.ui.upgrade() else { return };
            app.reload_feed(&ui);
        });
    }
    {
        let app = app.clone();
        ui.on_follow_anchor(move |a| {
            if let Some(ui) = app.ui.upgrade() {
                app.follow_anchor(&ui, a);
            }
        });
    }
    {
        let app = app.clone();
        ui.on_open_room(move |id| {
            if let Some(ui) = app.ui.upgrade() {
                app.open_room(&ui, id.to_string());
            }
        });
    }
    ui.on_back(with(|app, ui| app.leave_room(ui)));
    ui.on_follow_toggled(with(|app, ui| app.toggle_follow(ui)));
    ui.on_refresh_follows(with(|app, ui| app.refresh_follow_status(ui)));
    ui.on_clear_history(with(|app, ui| {
        app.store.borrow_mut().clear_history();
        app.refresh_library(ui);
    }));
    {
        let app = app.clone();
        ui.on_open_anchor(move |site, id| {
            let Some(ui) = app.ui.upgrade() else { return };
            if let Some(site) = app.site_by_id(&site) {
                app.open_room_on(&ui, site, id.to_string());
            }
        });
    }
    {
        let app = app.clone();
        ui.on_room_shortcut(move |action| {
            if let Some(ui) = app.ui.upgrade() {
                app.room_shortcut(&ui, &action);
            }
        });
    }
    ui.on_volume_changed(|v, m| {
        player::set_volume(v, m);
        multi_player::set_volume(v);
    });
    // Multi-room viewing
    ui.on_follow_pick_cancel(with(|app, ui| app.cancel_pick(ui)));
    ui.on_follow_watch_picked(with(|app, ui| app.watch_picked(ui)));
    ui.on_multi_back(with(|app, ui| app.leave_multi(ui)));
    ui.on_multi_refresh_all(with(|app, _ui| {
        let ids: Vec<i32> = app.multi.borrow().iter().map(|m| m.id).collect();
        for id in ids {
            app.multi_resolve(id);
        }
    }));
    {
        let a = app.clone();
        ui.on_follow_toggle_pick(move |site, id| {
            if let Some(ui) = a.ui.upgrade() {
                a.toggle_pick(&ui, &site, &id);
            }
        });
        let a = app.clone();
        ui.on_multi_refresh(move |id| a.multi_resolve(id));
        let a = app.clone();
        ui.on_multi_toggle_mute(move |id| a.multi_toggle_mute(id));
        let a = app.clone();
        ui.on_multi_remove(move |id| {
            if let Some(ui) = a.ui.upgrade() {
                a.multi_remove(&ui, id);
            }
        });
        let a = app.clone();
        ui.on_multi_open_single(move |id| {
            if let Some(ui) = a.ui.upgrade() {
                a.multi_open_single(&ui, id);
            }
        });
    }
    multi_player::set_on_event(|ui, id, tag, e| {
        let app = APP.with(|a| a.borrow().clone());
        if let Some(app) = app {
            app.on_multi_event(ui, id, tag, e);
        }
    });
    ui.on_fullscreen_toggled(with(|_app, ui| {
        let on = !ui.get_fullscreen();
        chrome::set_fullscreen(ui, on, true);
        if on {
            ui.invoke_focus_keys();
        }
    }));
    ui.on_refresh_room(with(|app, ui| {
        // Same platform as the room on screen; the detail's id when known
        // (some sites give a canonical one), else the id it was opened with.
        let target = app.room_target.borrow().clone();
        let detail_id = app.room.borrow().as_ref().map(|r| r.detail.room_id.clone());
        if let Some((site, id)) = target {
            app.open_room_on(ui, site, detail_id.unwrap_or(id));
        }
    }));
    {
        let app = app.clone();
        ui.on_cat_open_room(move |id| {
            if let Some(ui) = app.ui.upgrade() {
                let site = app.cat_site(&ui);
                app.open_room_on(&ui, site, id.to_string());
            }
        });
    }
    {
        let app = app.clone();
        ui.on_quality_picked(move |i| {
            if let Some(ui) = app.ui.upgrade() {
                app.select_quality(&ui, i.max(0) as usize);
            }
        });
    }
    {
        let app = app.clone();
        ui.on_line_picked(move |i| {
            if let Some(ui) = app.ui.upgrade() {
                ui.set_line_index(i);
                app.play_current(&ui);
            }
        });
    }

    player::install(&ui, |ui, tag, e| {
        let app = APP.with(|a| a.borrow().clone());
        if let Some(app) = app {
            app.on_player_event(ui, tag, e);
        }
    })?;
    app.reload_feed(&ui);
    app.refresh_library(&ui);
    app.refresh_follow_status(&ui);
    {
        let weak = ui.as_weak();
        ui.on_title_bar(move |bg, fg, border, dark| {
            if let Some(ui) = weak.upgrade() {
                style_title_bar(&ui, bg, fg, border, dark);
            }
        });
    }
    // The native window appears some time after the event loop starts: retry until it exists.
    let title_bar_timer = Rc::new(slint::Timer::default());
    {
        let weak = ui.as_weak();
        let timer = Rc::downgrade(&title_bar_timer);
        let tries = Cell::new(0);
        title_bar_timer.start(slint::TimerMode::Repeated, Duration::from_millis(50), move || {
            let Some(ui) = weak.upgrade() else { return };
            let t = ui.global::<Theme>();
            tries.set(tries.get() + 1);
            let ready = style_title_bar(&ui, t.get_panel(), t.get_text(), t.get_border(), t.get_mix() > 0.5);
            if ready {
                chrome::install(&ui);
                // Debug: show a tooltip at a given spot (hover can't be
                // simulated in a background test window).
                if let Ok(v) = std::env::var("SIMPLELIVE_DEBUG_TIP") {
                    let w = ui.as_weak();
                    slint::Timer::single_shot(std::time::Duration::from_secs(12), move || {
                        let Some(ui) = w.upgrade() else { return };
                        let p: Vec<f32> = v.split(',').filter_map(|x| x.parse().ok()).collect();
                        if p.len() == 5 {
                            let t = ui.global::<Tip>();
                            t.set_text("返回 (Esc)".into());
                            t.set_ax(p[0]);
                            t.set_ay(p[1]);
                            t.set_aw(p[2]);
                            t.set_ah(p[3]);
                            t.set_side(p[4] as i32);
                            t.set_shown(true);
                        }
                    });
                }
                if ui.global::<Prefs>().get_always_on_top() {
                    chrome::set_topmost(&ui, true);
                }
            }
            if ready || tries.get() > 100 {
                if let Some(timer) = timer.upgrade() {
                    timer.stop();
                }
            }
        });
    }
    // Debug aid: SIMPLELIVE_POS=x,y places the window (e.g. on a second monitor).
    if let Some((x, y)) = std::env::var("SIMPLELIVE_POS").ok().and_then(|v| {
        let (x, y) = v.split_once(',')?;
        Some((x.trim().parse::<i32>().ok()?, y.trim().parse::<i32>().ok()?))
    }) {
        ui.window().set_position(slint::PhysicalPosition::new(x, y));
    }
    // Debug aid: SIMPLELIVE_BACK_AFTER=<secs> leaves the room after that long.
    if let Some(secs) = std::env::var("SIMPLELIVE_BACK_AFTER").ok().and_then(|v| v.parse().ok()) {
        slint::Timer::single_shot(Duration::from_secs(secs), || on_ui(|app, ui| app.leave_room(ui)));
    }
    // Debug aid: SIMPLELIVE_SITE=<site id> picks the platform (e.g. for SIMPLELIVE_OPEN).
    if let Ok(id) = std::env::var("SIMPLELIVE_SITE") {
        let pos = app.shown.borrow().iter().position(|s| s.id() == id);
        if let Some(i) = pos {
            ui.set_site_index(i as i32);
            ui.set_cat_site_index(i as i32);
            app.reload_feed(&ui);
        }
    }
    // Debug aid: SIMPLELIVE_NAV=<page index> starts on that sidebar page.
    if let Some(n) = std::env::var("SIMPLELIVE_NAV").ok().and_then(|v| v.parse().ok()) {
        ui.set_nav(n);
        if n == 2 {
            app.show_categories(&ui);
        }
    }
    // Debug aid: SIMPLELIVE_SEARCH=<keyword> starts with that search.
    if let Ok(k) = std::env::var("SIMPLELIVE_SEARCH") {
        ui.invoke_search(k.into());
    }
    // Debug aid: SIMPLELIVE_MULTI=site:room,site:room opens those rooms together.
    if let Ok(spec) = std::env::var("SIMPLELIVE_MULTI") {
        let rooms = spec
            .split(',')
            .filter_map(|p| p.split_once(':'))
            .map(|(s, r)| (s.trim().to_string(), r.trim().to_string(), r.trim().to_string()))
            .collect();
        app.open_multi(&ui, rooms);
    }
    // Debug aid: SIMPLELIVE_OPEN=<room id> opens that room on start.
    if let Ok(id) = std::env::var("SIMPLELIVE_OPEN") {
        // With SIMPLELIVE_SITE=iptv the value is a stream URL played as a TV channel.
        if std::env::var("SIMPLELIVE_SITE").as_deref() == Ok("iptv") {
            app.open_room_on(&ui, app.iptv.clone(), id);
        } else {
            app.open_room(&ui, id);
        }
    }
    ui.run()?;
    #[cfg(windows)]
    tray::remove();
    {
        let mut store = app.store.borrow_mut();
        let s = &mut store.data.settings;
        s.dark = ui.global::<Theme>().get_dark();
        s.theme_follow = ui.global::<Prefs>().get_theme_follow();
        s.sidebar_collapsed = ui.global::<Prefs>().get_sidebar_collapsed();
        s.close_to_tray = ui.global::<Prefs>().get_close_to_tray();
        s.search_anchors = ui.get_home_anchor_mode();
        s.accent_index = ui.global::<Prefs>().get_accent_index();
        s.always_on_top = ui.global::<Prefs>().get_always_on_top();
        s.show_avatar = ui.global::<Prefs>().get_show_avatar();
        s.live_list_folded = ui.global::<Prefs>().get_live_list_folded();
        s.dm_on = ui.get_danmaku_on();
        s.dm_font_px = ui.get_dm_size();
        s.dm_opacity_pct = ui.get_dm_opacity();
        s.dm_area_pct = ui.get_dm_area();
        s.dm_speed_pct = ui.get_dm_rate();
        s.volume = ui.get_volume();
        if !test_mute {
            s.muted = ui.get_muted();
        }
        s.site_index = ui.get_site_index();
        s.site_id = app.site(&ui).id().to_string();
        let p = ui.global::<Prefs>();
        s.quality_pref = p.get_quality_pref();
        s.hwdec = p.get_hwdec();
        s.aspect = p.get_aspect();
        s.dm_stroke = p.get_dm_stroke();
        s.shield_on = p.get_shield_on();
        s.auto_exit = p.get_auto_exit();
        s.auto_exit_index = p.get_auto_exit_index();
        s.follow_auto = p.get_follow_auto();
        s.follow_interval_index = p.get_follow_interval_index();
        s.remember_window = p.get_remember_window();
        s.live_notify = p.get_live_notify();
        s.dav_url = p.get_dav_url().trim().to_string();
        s.dav_user = p.get_dav_user().to_string();
        s.dav_pass = p.get_dav_pass().to_string();
        s.mpv_options = p.get_mpv_options().to_string();
        store.save();
    }
    APP.with(|a| a.borrow_mut().take());
    // Everything is saved. Leave now, without the normal exit path: on some
    // systems (NVIDIA OpenGL driver) unloading the driver at exit waits
    // forever, leaving a window-less process behind that holds the exe and the
    // single-instance lock, so NeatLive could not be started again.
    finish();
}

#[cfg(windows)]
fn finish() -> ! {
    extern "system" {
        fn GetCurrentProcess() -> isize;
        fn TerminateProcess(process: isize, code: u32) -> i32;
    }
    use std::io::Write;
    let _ = std::io::stderr().flush();
    unsafe { TerminateProcess(GetCurrentProcess(), 0) };
    std::process::exit(0)
}

#[cfg(not(windows))]
fn finish() -> ! {
    std::process::exit(0)
}

/// A bare room number or a room URL opens that room directly.
/// A bare room number, or a room link (whose site is taken from its host).
fn room_id_from_input(s: &str) -> Option<(Option<&'static str>, String)> {
    if !s.is_empty() && s.chars().all(|c| c.is_ascii_digit()) {
        return Some((None, s.to_string()));
    }
    let rest = s.strip_prefix("https://").or_else(|| s.strip_prefix("http://"))?;
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    let site = [
        ("huya.com", "huya"),
        ("douyu.com", "douyu"),
        ("bilibili.com", "bilibili"),
        ("douyin.com", "douyin"),
        ("kuaishou.com", "kuaishou"),
    ]
    .iter()
    .find(|(h, _)| host == *h || host.ends_with(&format!(".{h}")))
    .map(|(_, id)| *id);
    let path = path.split(['?', '#']).next()?.trim_end_matches('/');
    let last = path.rsplit('/').next()?;
    let ok = !last.is_empty() && last.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    ok.then(|| (site, last.to_string()))
}

#[cfg(test)]
mod merge_tests {
    use super::merge_key;

    #[test]
    fn repeats_share_a_key() {
        assert_eq!(merge_key("？？？"), merge_key("？？？？？"));
        assert_eq!(merge_key("???"), merge_key("？？？？"));
        assert_eq!(merge_key("666"), merge_key("6666666"));
        assert_eq!(merge_key("哈哈哈"), merge_key("哈 哈哈哈哈"));
        assert_ne!(merge_key("666"), merge_key("66 6 7"));
        assert_ne!(merge_key("黑豹赢了"), merge_key("黑豹输了"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chinese_names_get_different_colours() {
        let names = ["岚藏", "神也闲云野鹤", "忠州入秦庭", "羡慕私了", "盘盘", "小明", "路君", "星空-1", "小懒猫", "同类丶"];
        let hues: std::collections::HashSet<i32> = names.iter().map(|n| name_hue(n)).collect();
        assert!(hues.len() >= 4, "only {} colours for {} names", hues.len(), names.len());
        assert!(hues.iter().all(|h| (0..6).contains(h)));
        assert_eq!(name_hue("岚藏"), name_hue("岚藏"));
    }

    #[test]
    fn pasted_cookies_are_normalized() {
        assert_eq!(App::normalize_cookie("a=1; b=2"), "a=1; b=2");
        assert_eq!(App::normalize_cookie("Cookie: a=1;b=2;"), "a=1; b=2");
        assert_eq!(App::normalize_cookie("accept: */*\ncookie: a=1; b=x=y\nreferer: z"), "a=1; b=x=y");
        assert_eq!(App::normalize_cookie("a=1;\nb=2"), "a=1; b=2");
        assert_eq!(App::normalize_cookie("hello"), "");
    }

    #[test]
    fn sync_strings_edits_in_place() {
        let m = VecModel::from(vec![SharedString::from("a"), "b".into(), "c".into()]);
        let get = |m: &VecModel<SharedString>| m.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        sync_strings(&m, &["a".into(), "c".into()]);
        assert_eq!(get(&m), ["a", "c"]);
        sync_strings(&m, &["a".into(), "c".into(), "d".into()]);
        assert_eq!(get(&m), ["a", "c", "d"]);
        sync_strings(&m, &["x".into()]);
        assert_eq!(get(&m), ["x"]);
        sync_strings(&m, &[]);
        assert!(get(&m).is_empty());
    }

    #[test]
    fn shield_matches_words_regex_and_users() {
        let s = Shield::build(
            &["广告".into(), "/\\d{6,}/".into(), "ABC".into()],
            &["spammer".into()],
        );
        assert!(s.blocks("a", "看广告了"));
        assert!(s.blocks("a", "加群 1234567"));
        assert!(!s.blocks("a", "12345"));
        assert!(s.blocks("a", "abc 大小写不敏感"));
        assert!(s.blocks("spammer", "正常内容"));
        assert!(!s.blocks("someone", "正常内容"));
    }

    #[test]
    fn bad_regex_is_ignored() {
        let s = Shield::build(&["/[/".into()], &[]);
        assert!(!s.blocks("a", "[ anything"));
    }

    #[test]
    fn plain_text_strips_markup() {
        assert_eq!(plain_text("<p><br></p>"), "");
        assert_eq!(plain_text("<p>你好&amp;欢迎</p><p>第二行</p>"), "你好&欢迎\n第二行");
        assert_eq!(plain_text("  普通文本  "), "普通文本");
    }

    #[test]
    fn room_links() {
        assert_eq!(room_id_from_input("998"), Some((None, "998".into())));
        assert_eq!(room_id_from_input("https://www.huya.com/998"), Some((Some("huya"), "998".into())));
        assert_eq!(
            room_id_from_input("https://live.douyin.com/738144878498?from=x"),
            Some((Some("douyin"), "738144878498".into()))
        );
        assert_eq!(room_id_from_input("https://live.kuaishou.com/u/fansha-999"), Some((Some("kuaishou"), "fansha-999".into())));
        assert_eq!(room_id_from_input("https://live.bilibili.com/22908869/"), Some((Some("bilibili"), "22908869".into())));
        assert_eq!(room_id_from_input("王者"), None);
    }

    #[test]
    fn quality_preference() {
        assert_eq!(preferred_quality(0, 2), 0);
        assert_eq!(preferred_quality(4, 0), 0);
        assert_eq!(preferred_quality(4, 1), 2);
        assert_eq!(preferred_quality(4, 2), 3);
    }
}
