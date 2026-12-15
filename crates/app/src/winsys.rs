//! Small Windows-only helpers: the debug log file and the per-app GPU preference.

use std::path::PathBuf;

pub fn log_dir() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(|d| PathBuf::from(d).join("NeatLive").join("logs"))
}

/// Send everything written to stderr (the app's own diagnostics) to a dated
/// log file, through a filter that blanks out what could identify an account:
/// URL query strings and values that look like cookies, tokens or keys. Users
/// share these logs when reporting problems.
#[cfg(windows)]
pub fn start_log() -> anyhow::Result<PathBuf> {
    use std::io::Write;
    use std::os::windows::io::IntoRawHandle;
    extern "system" {
        fn SetStdHandle(which: u32, handle: *mut core::ffi::c_void) -> i32;
    }
    const STD_ERROR_HANDLE: u32 = -12i32 as u32;
    let dir = log_dir().ok_or_else(|| anyhow::anyhow!("找不到 APPDATA"))?;
    std::fs::create_dir_all(&dir)?;
    let (y, m, d, h, mi, s) = crate::local_time();
    let path = dir.join(format!("simplelive-{y:04}{m:02}{d:02}.log"));
    let mut file = std::fs::OpenOptions::new().create(true).append(true).open(&path)?;
    writeln!(file, "==== {y:04}-{m:02}-{d:02} {h:02}:{mi:02}:{s:02} NeatLive {} 启动 ====", env!("CARGO_PKG_VERSION"))?;
    let (reader, writer) = std::io::pipe()?;
    if unsafe { SetStdHandle(STD_ERROR_HANDLE, writer.into_raw_handle()) } == 0 {
        anyhow::bail!("无法重定向日志");
    }
    std::thread::Builder::new().name("log".into()).spawn(move || {
        use std::io::BufRead;
        for line in std::io::BufReader::new(reader).split(b'\n').map_while(Result::ok) {
            let line = redact(&String::from_utf8_lossy(&line));
            let _ = writeln!(file, "{}", line.trim_end_matches('\r'));
        }
    })?;
    Ok(path)
}

/// Blank out URL query strings and secret-looking values in a log line.
pub fn redact(line: &str) -> String {
    use std::sync::OnceLock;
    static QUERY: OnceLock<regex::Regex> = OnceLock::new();
    static SECRET: OnceLock<regex::Regex> = OnceLock::new();
    let query = QUERY.get_or_init(|| regex::Regex::new(r"(?i)\b((?:https?|wss?|rtmp)://[^\s?#\x22'<>]+)\?[^\s\x22'<>]*").unwrap());
    let secret = SECRET.get_or_init(|| {
        regex::Regex::new(
            r"(?i)\b(cookie|set-cookie|authorization|token|[a-z_]*token|sessdata|sessionid[a-z_]*|sid_guard|uid_tt|bili_jct|acf_[a-z_]+|passtoken|ttwid|msToken|a_bogus|x-bogus|signature|sign|wsSecret|key|secret|password|passwd|pwd)(\x22?\s*[=:]\s*\x22?)[^\s;&,\x22']+",
        )
        .unwrap()
    });
    let s = query.replace_all(line, "$1?…");
    secret.replace_all(&s, "$1$2…").into_owned()
}

#[cfg(test)]
mod tests {
    #[test]
    fn redacts_queries_and_secrets() {
        let l = super::redact("GET https://api.example.com/x?uid=1&key=abc failed; Cookie: SESSDATA=zz9; token=\x22q1\x22 room 123");
        assert!(!l.contains("abc") && !l.contains("zz9") && !l.contains("q1"), "{l}");
        assert!(l.contains("https://api.example.com/x?…") && l.contains("room 123"), "{l}");
    }
}

#[cfg(not(windows))]
pub fn start_log() -> anyhow::Result<PathBuf> {
    anyhow::bail!("only on Windows")
}

#[cfg(windows)]
mod gpu {
    use std::os::windows::ffi::OsStrExt;
    type Hkey = isize;
    const HKEY_CURRENT_USER: Hkey = 0x8000_0001u32 as i32 as isize;
    const REG_SZ: u32 = 1;
    const RRF_RT_REG_SZ: u32 = 2;
    #[link(name = "advapi32")]
    extern "system" {
        fn RegSetKeyValueW(key: Hkey, sub: *const u16, name: *const u16, ty: u32, data: *const u8, len: u32) -> i32;
        fn RegDeleteKeyValueW(key: Hkey, sub: *const u16, name: *const u16) -> i32;
        fn RegGetValueW(key: Hkey, sub: *const u16, name: *const u16, flags: u32, ty: *mut u32, data: *mut u8, len: *mut u32) -> i32;
    }
    fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
        s.encode_wide().chain(Some(0)).collect()
    }
    const KEY: &str = "Software\\Microsoft\\DirectX\\UserGpuPreferences";

    fn exe() -> Option<Vec<u16>> {
        std::env::current_exe().ok().map(|p| wide(p.as_os_str()))
    }

    /// 0 system default, 1 power saving, 2 high performance.
    pub fn get() -> i32 {
        let Some(name) = exe() else { return 0 };
        let key = wide(KEY.as_ref());
        let mut buf = [0u16; 128];
        let mut len = (buf.len() * 2) as u32;
        let r = unsafe { RegGetValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), RRF_RT_REG_SZ, std::ptr::null_mut(), buf.as_mut_ptr().cast(), &mut len) };
        if r != 0 {
            return 0;
        }
        let text = String::from_utf16_lossy(&buf[..(len as usize / 2).saturating_sub(1)]);
        text.split(';')
            .find_map(|p| p.trim().strip_prefix("GpuPreference="))
            .and_then(|v| v.parse().ok())
            .filter(|v| (0..=2).contains(v))
            .unwrap_or(0)
    }

    pub fn set(pref: i32) -> bool {
        let Some(name) = exe() else { return false };
        let key = wide(KEY.as_ref());
        if pref <= 0 {
            let r = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr()) };
            return r == 0 || r == 2; // ERROR_FILE_NOT_FOUND: nothing to remove
        }
        let data = wide(format!("GpuPreference={pref};").as_ref());
        let r = unsafe {
            RegSetKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), REG_SZ, data.as_ptr().cast(), (data.len() * 2) as u32)
        };
        r == 0
    }

    /// Windows "app mode": true when apps should be dark.
    pub fn system_dark() -> Option<bool> {
        const RRF_RT_REG_DWORD: u32 = 0x10;
        let key = wide("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize".as_ref());
        let name = wide("AppsUseLightTheme".as_ref());
        let mut v: u32 = 0;
        let mut len = 4u32;
        let r = unsafe {
            RegGetValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), RRF_RT_REG_DWORD, std::ptr::null_mut(), (&mut v as *mut u32).cast(), &mut len)
        };
        (r == 0).then_some(v == 0)
    }
}

#[cfg(windows)]
pub use gpu::system_dark;

#[cfg(not(windows))]
pub fn system_dark() -> Option<bool> {
    None
}

#[cfg(windows)]
pub use gpu::{get as gpu_preference, set as set_gpu_preference};

#[cfg(not(windows))]
pub fn gpu_preference() -> i32 {
    0
}
#[cfg(not(windows))]
pub fn set_gpu_preference(_: i32) -> bool {
    false
}

/// Windows notifications, sent as NeatLive: its name and icon in the
/// notification, not those of another program.
#[cfg(windows)]
mod toast {
    use std::os::windows::ffi::OsStrExt;
    type Hkey = isize;
    const HKEY_CURRENT_USER: Hkey = 0x8000_0001u32 as i32 as isize;
    const REG_SZ: u32 = 1;
    #[link(name = "advapi32")]
    extern "system" {
        fn RegSetKeyValueW(key: Hkey, sub: *const u16, name: *const u16, ty: u32, data: *const u8, len: u32) -> i32;
    }
    fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
        s.encode_wide().chain(Some(0)).collect()
    }

    // Windows keeps what it first learns of an id: this one has always had
    // its name and icon. (io.github.trovoy.NeatLive went out once without.)
    const APP_ID: &str = "io.github.trovoy.NeatLive.Desktop";
    static ICON: &[u8] = include_bytes!("../assets/icon-256.png");

    /// The sender Windows shows: a name and an icon under the app's id
    /// (HKCU\Software\Classes\AppUserModelId), the icon a file next to the
    /// unpacked libmpv. Done on each call, so a moved or cleaned-up icon
    /// comes back.
    fn register() -> bool {
        let Some(dir) = std::env::var_os("LOCALAPPDATA").map(|d| std::path::PathBuf::from(d).join("NeatLive")) else {
            return false;
        };
        let icon = dir.join("notify-icon.png");
        if std::fs::read(&icon).ok().as_deref() != Some(ICON) {
            if std::fs::create_dir_all(&dir).and_then(|_| std::fs::write(&icon, ICON)).is_err() {
                return false;
            }
        }
        let key = wide(format!("Software\\Classes\\AppUserModelId\\{APP_ID}").as_ref());
        let set = |name: &str, value: &std::ffi::OsStr| {
            let (name, data) = (wide(name.as_ref()), wide(value));
            unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), REG_SZ, data.as_ptr().cast(), (data.len() * 2) as u32) == 0 }
        };
        set("DisplayName", "NeatLive".as_ref()) && set("IconUri", icon.as_os_str())
    }

    pub fn notify(title: String, body: String) {
        std::thread::spawn(move || {
            use tauri_winrt_notification::Toast;
            let id = if register() { APP_ID } else { Toast::POWERSHELL_APP_ID };
            if let Err(e) = Toast::new(id).title(&title).text1(&body).show() {
                eprintln!("[notify] {e:?}");
            }
        });
    }
}

#[cfg(windows)]
pub use toast::notify;

#[cfg(not(windows))]
pub fn notify(_: String, _: String) {}
