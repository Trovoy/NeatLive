//! Local persistence: follows, watch history and settings, kept in one small
//! JSON file under %APPDATA%\NeatLive. Writes go to a temp file first and
//! are renamed into place so a crash never leaves a half-written file.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

const HISTORY_LIMIT: usize = 200;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Follow {
    pub site: String,
    /// A TV channel's id is its stream address, which may carry a private
    /// key: such ids are encrypted on disk (see secret::address).
    #[serde(with = "crate::secret::address")]
    pub room_id: String,
    pub user_name: String,
    #[serde(default)]
    pub avatar: String,
    pub added_at: i64,
    /// Follow group; empty means ungrouped.
    #[serde(default)]
    pub tag: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct IptvSource {
    pub name: String,
    /// Playlist addresses often carry a subscription key: encrypted on disk.
    #[serde(with = "crate::secret::field")]
    pub url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HistoryEntry {
    pub site: String,
    #[serde(with = "crate::secret::address")]
    pub room_id: String,
    pub user_name: String,
    pub title: String,
    #[serde(default)]
    pub avatar: String,
    #[serde(default)]
    pub cover: String,
    pub watched_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub dark: bool,
    /// Follow the Windows light/dark setting instead of `dark`.
    pub theme_follow: bool,
    pub dm_on: bool,
    pub dm_size: i32,
    pub dm_opacity: i32,
    pub dm_area: i32,
    /// Font size in px, opacity and area in percent, speed in percent of
    /// normal. 0 = not set yet: taken from the old four-step values above.
    pub dm_font_px: i32,
    pub dm_opacity_pct: i32,
    pub dm_area_pct: i32,
    pub dm_speed_pct: i32,
    pub site_index: i32,
    /// The platform last shown on the home page (index kept for old files).
    pub site_id: String,
    /// Platform ids in the user's order; missing ones go last.
    pub site_order: Vec<String>,
    pub hidden_sites: Vec<String>,
    /// Gap between pictures when watching together: 0 none, 1 small, 2 large.
    pub multi_gap: i32,
    /// Sidebar shows icons only.
    pub sidebar_collapsed: bool,
    /// The close button hides to the tray instead of quitting.
    pub close_to_tray: bool,
    /// Search finds streamers (live or not) rather than live rooms.
    pub search_anchors: bool,
    /// Which of the accent colours (settings → 外观与窗口).
    pub accent_index: i32,
    pub always_on_top: bool,
    /// Anchor avatar on the home cards.
    pub show_avatar: bool,
    /// The sidebar's 正在直播 list is folded.
    pub live_list_folded: bool,
    /// The "still running in the tray" notice was shown once.
    pub tray_hint_shown: bool,
    /// The first-close question (tray or quit) was answered with 记住.
    pub close_asked: bool,
    /// Write diagnostics to %APPDATA%\NeatLive\logs.
    pub debug_log: bool,
    pub volume: i32,
    pub muted: bool,
    /// 0 highest, 1 middle, 2 lowest.
    pub quality_pref: i32,
    pub hwdec: bool,
    /// Phone: leaving the app while watching shrinks the video into a small window.
    pub pip: bool,
    /// 0 fit, 1 stretch, 2 fill.
    pub aspect: i32,
    pub dm_stroke: bool,
    pub shield_on: bool,
    pub shield_words: Vec<String>,
    pub shield_users: Vec<String>,
    pub auto_exit: bool,
    pub auto_exit_index: i32,
    pub follow_auto: bool,
    pub follow_interval_index: i32,
    pub remember_window: bool,
    /// Physical x, y, width, height of the normal (restored) window.
    pub window: Option<(i32, i32, u32, u32)>,
    pub maximized: bool,
    pub mpv_options: String,
    /// Bilibili account cookie from QR login, with the uid/name it belongs to.
    // Cookies and the WebDAV password are encrypted on disk (secret.rs).
    #[serde(with = "crate::secret::field")]
    pub bili_cookie: String,
    pub bili_uid: i64,
    pub bili_name: String,
    pub bili_face: String,
    /// Douyu (with its LTP0 renewal pair), Douyin and Kuaishou cookies.
    #[serde(with = "crate::secret::field")]
    pub douyu_cookie: String,
    #[serde(with = "crate::secret::field")]
    pub douyin_cookie: String,
    #[serde(with = "crate::secret::field")]
    pub kuaishou_cookie: String,
    /// Per site id: who is logged in, and when and how they logged in.
    pub accounts: std::collections::BTreeMap<String, AccountInfo>,
    /// Windows notification when a followed anchor goes live.
    pub live_notify: bool,
    /// WebDAV sync target (a folder URL) and its login.
    pub dav_url: String,
    pub dav_user: String,
    #[serde(with = "crate::secret::field")]
    pub dav_pass: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            dark: true,
            theme_follow: false,
            dm_on: true,
            dm_size: 1,
            dm_opacity: 3,
            dm_area: 1,
            dm_font_px: 0,
            dm_opacity_pct: 0,
            dm_area_pct: 0,
            dm_speed_pct: 0,
            site_index: 0,
            site_id: String::new(),
            site_order: Vec::new(),
            hidden_sites: Vec::new(),
            multi_gap: 1,
            sidebar_collapsed: false,
            close_to_tray: true,
            search_anchors: false,
            accent_index: 0,
            always_on_top: false,
            show_avatar: true,
            live_list_folded: false,
            tray_hint_shown: false,
            close_asked: false,
            debug_log: false,
            volume: 80,
            muted: false,
            quality_pref: 0,
            hwdec: true,
            pip: true,
            aspect: 0,
            dm_stroke: true,
            shield_on: true,
            shield_words: Vec::new(),
            shield_users: Vec::new(),
            auto_exit: false,
            auto_exit_index: 1,
            follow_auto: true,
            follow_interval_index: 1,
            remember_window: true,
            window: None,
            maximized: false,
            mpv_options: String::new(),
            bili_cookie: String::new(),
            bili_uid: 0,
            bili_name: String::new(),
            bili_face: String::new(),
            douyu_cookie: String::new(),
            douyin_cookie: String::new(),
            kuaishou_cookie: String::new(),
            accounts: Default::default(),
            live_notify: true,
            dav_url: String::new(),
            dav_user: String::new(),
            dav_pass: String::new(),
        }
    }
}

/// A logged-in platform account, as shown on its account page.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AccountInfo {
    pub name: String,
    pub face: String,
    /// Unix seconds.
    pub login_at: i64,
    /// "qr" or "web".
    pub via: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Data {
    pub follows: Vec<Follow>,
    /// IPTV playlists: (display name, URL or file path).
    #[serde(default)]
    pub iptv_sources: Vec<IptvSource>,
    /// Follow group names, in the user's order.
    #[serde(default)]
    pub tags: Vec<String>,
    pub history: Vec<HistoryEntry>,
    pub settings: Settings,
}

static REPORTER: std::sync::OnceLock<Box<dyn Fn(String) + Send + Sync>> = std::sync::OnceLock::new();

/// How the app shows a storage problem to the user (a toast). Without one,
/// problems only go to the log.
pub fn set_reporter(f: impl Fn(String) + Send + Sync + 'static) {
    let _ = REPORTER.set(Box::new(f));
}

fn report(msg: String) {
    match REPORTER.get() {
        Some(f) => f(msg),
        None => eprintln!("{msg}"),
    }
}

pub struct Store {
    path: Option<PathBuf>,
    pub data: Data,
}

impl Store {
    /// A store that is never written to disk (tests).
    #[doc(hidden)]
    pub fn in_memory() -> Self {
        Self { path: None, data: Data::default() }
    }

    pub fn load() -> Self {
        let path = std::env::var_os("APPDATA").map(|d| {
            let dir = PathBuf::from(d);
            let path = dir.join("NeatLive").join("data.json");
            // First start after the rename: bring the data over from the old folder
            // (copied, so the old version keeps working too).
            let old = dir.join("SimpleLive").join("data.json");
            if !path.exists() && old.exists() {
                let _ = std::fs::create_dir_all(dir.join("NeatLive"));
                let _ = std::fs::copy(&old, &path);
            }
            path
        });
        let data = path.as_ref().map(|p| Self::read(p)).unwrap_or_default();
        Self { path, data }
    }

    /// The store kept as data.json in `dir` (Android: the app's files folder).
    pub fn load_in(dir: &std::path::Path) -> Self {
        let _ = std::fs::create_dir_all(dir);
        let path = dir.join("data.json");
        let data = Self::read(&path);
        Self { path: Some(path), data }
    }

    fn read(path: &std::path::Path) -> Data {
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Data::default(),
            Err(e) => {
                Self::keep_unreadable(path, &e.to_string());
                return Data::default();
            }
        };
        match serde_json::from_str(text.trim_start_matches('\u{feff}')) {
            Ok(d) => d,
            Err(e) => {
                Self::keep_unreadable(path, &e.to_string());
                Data::default()
            }
        }
    }

    /// Copy a data file that could not be read aside before anything is saved
    /// over it, and tell the user where it went. Earlier copies are kept.
    fn keep_unreadable(path: &std::path::Path, why: &str) {
        let bak = path.with_extension(format!("json.{}.bak", now_secs()));
        eprintln!("[store] {} unreadable ({why}); copied to {}", path.display(), bak.display());
        let msg = match std::fs::copy(path, &bak) {
            Ok(_) => format!("数据文件无法读取，原文件已备份为 {}", bak.file_name().unwrap_or_default().to_string_lossy()),
            Err(_) => "数据文件无法读取，也没能备份，请手动保存 %APPDATA%\\NeatLive\\data.json".to_string(),
        };
        report(msg);
    }

    pub fn save(&self) {
        let Some(path) = &self.path else { return };
        let result = (|| -> std::io::Result<()> {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            let bytes = serde_json::to_vec_pretty(&self.data)?;
            // Its own temporary file, so two writers never share one.
            let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
            std::fs::write(&tmp, &bytes)?;
            // Some sandboxed/redirected profiles refuse the rename; fall back to a direct write.
            if std::fs::rename(&tmp, path).is_err() {
                let _ = std::fs::remove_file(&tmp);
                std::fs::write(path, &bytes)?;
            }
            Ok(())
        })();
        if let Err(e) = result {
            eprintln!("[store] save failed: {e}");
            report(format!("保存失败：{e}"));
        }
    }

    pub fn is_following(&self, site: &str, room_id: &str) -> bool {
        self.data.follows.iter().any(|f| f.site == site && f.room_id == room_id)
    }

    /// Toggle a follow; returns the new state.
    pub fn toggle_follow(&mut self, f: Follow) -> bool {
        let before = self.data.follows.len();
        self.data.follows.retain(|x| !(x.site == f.site && x.room_id == f.room_id));
        let now_following = self.data.follows.len() == before;
        if now_following {
            self.data.follows.insert(0, f);
        }
        self.save();
        now_following
    }

    pub fn unfollow(&mut self, site: &str, room_id: &str) {
        self.data.follows.retain(|f| !(f.site == site && f.room_id == room_id));
        self.save();
    }

    pub fn add_tag(&mut self, name: &str) -> bool {
        let name = name.trim();
        if name.is_empty() || self.data.tags.iter().any(|t| t == name) {
            return false;
        }
        self.data.tags.push(name.to_string());
        self.save();
        true
    }

    /// Removing a group moves its anchors back to ungrouped.
    pub fn remove_tag(&mut self, index: usize) {
        if index >= self.data.tags.len() {
            return;
        }
        let name = self.data.tags.remove(index);
        for f in self.data.follows.iter_mut().filter(|f| f.tag == name) {
            f.tag.clear();
        }
        self.save();
    }

    pub fn set_tag(&mut self, site: &str, room_id: &str, tag: &str) {
        if let Some(f) = self.data.follows.iter_mut().find(|f| f.site == site && f.room_id == room_id) {
            f.tag = tag.to_string();
            self.save();
        }
    }

    pub fn record_history(&mut self, e: HistoryEntry) {
        self.data.history.retain(|x| !(x.site == e.site && x.room_id == e.room_id));
        self.data.history.insert(0, e);
        self.data.history.truncate(HISTORY_LIMIT);
        self.save();
    }

    pub fn clear_history(&mut self) {
        self.data.history.clear();
        self.save();
    }
}

/// What a backup carries: the library and shield lists. Never accounts or passwords.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Backup {
    pub app: String,
    pub version: u32,
    pub exported_at: i64,
    pub follows: Vec<Follow>,
    pub tags: Vec<String>,
    pub history: Vec<HistoryEntry>,
    pub shield_words: Vec<String>,
    pub shield_users: Vec<String>,
}

/// Counts of what a restore added.
pub struct Restored {
    pub follows: usize,
    pub history: usize,
}

impl Store {
    pub fn backup(&self) -> Backup {
        let d = &self.data;
        Backup {
            app: "NeatLive".into(),
            version: 1,
            exported_at: now_secs(),
            // TV channels are stream addresses, which can carry a private
            // source's keys: they stay on this computer.
            follows: d.follows.iter().filter(|f| crate::sync::shareable(&f.site)).cloned().collect(),
            tags: d.tags.clone(),
            history: d.history.iter().filter(|h| crate::sync::shareable(&h.site)).cloned().collect(),
            shield_words: d.settings.shield_words.clone(),
            shield_users: d.settings.shield_users.clone(),
        }
    }

    /// Merge a backup into the current data; nothing already here is removed.
    pub fn restore(&mut self, b: Backup) -> Restored {
        let d = &mut self.data;
        let mut added = 0;
        for f in b.follows {
            match d.follows.iter_mut().find(|x| x.site == f.site && x.room_id == f.room_id) {
                Some(x) => {
                    if x.tag.is_empty() && !f.tag.is_empty() {
                        x.tag = f.tag;
                    }
                }
                None => {
                    d.follows.push(f);
                    added += 1;
                }
            }
        }
        for t in b.tags.into_iter().chain(d.follows.iter().map(|f| f.tag.clone())) {
            if !t.is_empty() && !d.tags.contains(&t) {
                d.tags.push(t);
            }
        }
        let before = d.history.len();
        for h in b.history {
            match d.history.iter_mut().find(|x| x.site == h.site && x.room_id == h.room_id) {
                Some(x) if x.watched_at >= h.watched_at => {}
                Some(x) => *x = h,
                None => d.history.push(h),
            }
        }
        d.history.sort_by_key(|h| std::cmp::Reverse(h.watched_at));
        d.history.truncate(HISTORY_LIMIT);
        let history = d.history.len().saturating_sub(before);
        for w in b.shield_words {
            if !d.settings.shield_words.contains(&w) {
                d.settings.shield_words.push(w);
            }
        }
        for u in b.shield_users {
            if !d.settings.shield_users.contains(&u) {
                d.settings.shield_users.push(u);
            }
        }
        self.save();
        Restored { follows: added, history }
    }
}

pub fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn follow(site: &str, room: &str, tag: &str) -> Follow {
        Follow { site: site.into(), room_id: room.into(), user_name: room.into(), avatar: String::new(), added_at: 0, tag: tag.into() }
    }

    #[test]
    fn restore_merges_without_removing() {
        let mut store = Store { path: None, data: Data::default() };
        store.data.follows.push(follow("huya", "1", ""));
        store.data.settings.bili_cookie = "secret".into();
        let mut other = Store { path: None, data: Data::default() };
        other.data.follows = vec![follow("huya", "1", "常看"), follow("douyu", "2", "游戏")];
        other.data.tags = vec!["常看".into()];
        other.data.settings.shield_words = vec!["广告".into()];
        let b = other.backup();
        assert!(!serde_json::to_string(&store.backup()).unwrap().contains("secret"));
        // Saved, the cookie is encrypted and reads back the same.
        let disk = serde_json::to_string(&store.data).unwrap();
        assert!(!disk.contains("\"secret\""));
        let back: Data = serde_json::from_str(&disk).unwrap();
        assert_eq!(back.settings.bili_cookie, "secret");
        store.data.history.push(HistoryEntry { site: "iptv".into(), room_id: "http://tv.example/live?key=1".into(), user_name: String::new(), title: String::new(), avatar: String::new(), cover: String::new(), watched_at: 0 });
        assert!(!serde_json::to_string(&store.backup()).unwrap().contains("key=1"));
        store.data.history.clear();
        let r = store.restore(b);
        assert_eq!(r.follows, 1);
        assert_eq!(store.data.follows.len(), 2);
        assert_eq!(store.data.follows[0].tag, "常看");
        assert_eq!(store.data.tags, vec!["常看".to_string(), "游戏".to_string()]);
        assert_eq!(store.data.settings.shield_words, vec!["广告".to_string()]);
    }
}

impl Settings {
    /// Danmaku font px, opacity %, area %, speed %, from the stepless
    /// fields, or from the old four-step pickers in files saved before them.
    pub fn dm_values(&self) -> (i32, i32, i32, i32) {
        let step = |i: i32, v: [i32; 4]| v[i.clamp(0, 3) as usize];
        let or = |x: i32, d: i32| if x > 0 { x } else { d };
        (
            or(self.dm_font_px, step(self.dm_size, [16, 20, 24, 28])),
            or(self.dm_opacity_pct, step(self.dm_opacity, [40, 60, 80, 100])),
            or(self.dm_area_pct, step(self.dm_area, [25, 50, 75, 100])),
            or(self.dm_speed_pct, 100),
        )
    }
}
