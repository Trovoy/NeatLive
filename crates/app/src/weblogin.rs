//! Sign in on a platform's own web page.
//!
//! Douyin and Kuaishou guard their login APIs with bot checks, so instead of
//! calling them we open the official page in a small WebView2 window (built
//! into Windows). The user scans the QR code there, any extra verification
//! happens on the official page, and once the login cookie appears we hand the
//! cookies back and close.
//!
//! The window runs in a child process (`NeatLive.exe --web-login <site>`) so its
//! event loop never touches the main window's. The cookie goes to stdout.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalPosition};
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::window::{Window, WindowId};
#[cfg(windows)]
use wry::WebViewBuilderExtWindows;
use wry::{WebContext, WebView, WebViewBuilder};

pub const ARG: &str = "--web-login";

struct Target {
    /// Page the window opens.
    url: &'static str,
    /// Cookies the app needs are the ones sent to this address.
    cookie_url: &'static str,
    /// Present (non-empty) once the user is logged in.
    done_key: &'static str,
    title: &'static str,
    /// Opens the page's login dialog when it doesn't show one by itself.
    open_login: bool,
}

fn target(site: &str) -> Option<Target> {
    match site {
        "douyin" => Some(Target {
            url: "https://www.douyin.com/",
            cookie_url: "https://live.douyin.com/",
            done_key: "sessionid",
            title: "登录抖音：用抖音 App 扫码，登录后窗口会自动关闭（没看到二维码就点右上角的“登录”）",
            open_login: false,
        }),
        "kuaishou" => Some(Target {
            url: "https://live.kuaishou.com/",
            cookie_url: "https://live.kuaishou.com/",
            done_key: "userId",
            title: "登录快手：用快手 App 扫码，登录后窗口会自动关闭（没看到二维码就点右上角的“登录”）",
            open_login: true,
        }),
        _ => None,
    }
}

/// Runs in every page before its own scripts: keeps videos silent, since the
/// home pages start playing live streams on their own.
const MUTE_JS: &str = r#"(function () {
  var hush = function (v) { try { v.muted = true; v.volume = 0; } catch (e) {} };
  var play = HTMLMediaElement.prototype.play;
  HTMLMediaElement.prototype.play = function () { hush(this); return play.apply(this, arguments); };
  var all = function () { document.querySelectorAll('video,audio').forEach(hush); };
  document.addEventListener('DOMContentLoaded', function () {
    all();
    new MutationObserver(all).observe(document.documentElement, { childList: true, subtree: true });
  });
  document.addEventListener('volumechange', function (e) { if (!e.target.muted) hush(e.target); }, true);
})();"#;

/// Clicks the page's own "登录" button once, after the page has drawn it.
const OPEN_LOGIN_JS: &str = r#"(function () {
  if (window.top !== window) return;
  // The button can exist before the page has hooked it up, so keep clicking
  // until a login dialog (anything mentioning 扫码 / APP登录) shows up.
  var tries = 0;
  var timer = setInterval(function () {
    tries++;
    var text = document.body ? document.body.innerText : '';
    if (tries > 40 || /APP登录|扫码登录|扫一扫/.test(text)) { clearInterval(timer); return; }
    var hit = Array.prototype.find.call(document.querySelectorAll('button,a,div,span'), function (e) {
      return e.childElementCount === 0 && e.textContent.trim() === '登录' && e.offsetParent !== null;
    });
    if (hit) {
      ['mousedown', 'mouseup', 'click'].forEach(function (t) {
        hit.dispatchEvent(new MouseEvent(t, { bubbles: true, cancelable: true, view: window }));
      });
    }
  }, 500);
})();"#;
pub fn supported(site: &str) -> bool {
    target(site).is_some()
}

/// Where the login window keeps its browser profile, one per site.
pub fn profile_dir(site: &str) -> Option<PathBuf> {
    let base = std::env::var_os("APPDATA")?;
    Some(PathBuf::from(base).join("NeatLive").join("webview").join(site))
}

/// Forget the browser login (after "退出登录"), so the next login starts fresh.
pub fn forget(site: &str) {
    if let Some(dir) = profile_dir(site) {
        let _ = std::fs::remove_dir_all(dir);
    }
}

struct LoginApp {
    target: Target,
    context: WebContext,
    window: Option<Window>,
    webview: Option<WebView>,
    next_poll: Instant,
    cookie: Option<String>,
    error: Option<String>,
}

impl LoginApp {
    fn poll(&mut self) -> bool {
        let Some(webview) = &self.webview else { return false };
        let Ok(cookies) = webview.cookies_for_url(self.target.cookie_url) else { return false };
        let logged_in = cookies.iter().any(|c| c.name() == self.target.done_key && !c.value().is_empty());
        if !logged_in {
            return false;
        }
        let mut seen = std::collections::HashSet::new();
        let pairs: Vec<String> = cookies
            .iter()
            .filter(|c| seen.insert(c.name().to_string()))
            .map(|c| format!("{}={}", c.name(), c.value()))
            .collect();
        self.cookie = Some(pairs.join("; "));
        true
    }
}

impl ApplicationHandler for LoginApp {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let mut attrs = Window::default_attributes()
            .with_title(self.target.title)
            .with_inner_size(LogicalSize::new(1280.0, 820.0));
        // Same debug aid as the main window: place it (e.g. off to the side while testing).
        if let Some((x, y)) = std::env::var("SIMPLELIVE_POS").ok().and_then(|v| {
            let (x, y) = v.split_once(',')?;
            Some((x.trim().parse::<i32>().ok()?, y.trim().parse::<i32>().ok()?))
        }) {
            attrs = attrs.with_position(PhysicalPosition::new(x, y));
        }
        let window = match event_loop.create_window(attrs) {
            Ok(w) => w,
            Err(e) => {
                self.error = Some(format!("打不开登录窗口：{e}"));
                event_loop.exit();
                return;
            }
        };
        let built = WebViewBuilder::new_with_web_context(&mut self.context)
            .with_autoplay(false)
            // Chromium's own switch: the whole login browser makes no sound.
            // (Setting args replaces wry's defaults, so they are repeated here.)
            .with_additional_browser_args(
                "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection --mute-audio",
            )
            .with_initialization_script(MUTE_JS);
        let built = if self.target.open_login { built.with_initialization_script(OPEN_LOGIN_JS) } else { built };
        let built = built.with_url(self.target.url).build(&window);
        match built {
            Ok(w) => self.webview = Some(w),
            Err(e) => {
                self.error = Some(format!("打不开网页（系统里可能缺少 WebView2）：{e}"));
                event_loop.exit();
                return;
            }
        }
        self.window = Some(window);
        self.next_poll = Instant::now() + Duration::from_secs(1);
        event_loop.set_control_flow(ControlFlow::WaitUntil(self.next_poll));
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::Resized(size) => {
                if let Some(w) = &self.webview {
                    let _ = w.set_bounds(wry::Rect {
                        position: winit::dpi::Position::Physical(PhysicalPosition::new(0, 0)).into(),
                        size: winit::dpi::Size::Physical(size).into(),
                    });
                }
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if Instant::now() >= self.next_poll {
            if self.poll() {
                event_loop.exit();
                return;
            }
            self.next_poll = Instant::now() + Duration::from_secs(1);
        }
        event_loop.set_control_flow(ControlFlow::WaitUntil(self.next_poll));
    }
}

/// Child-process entry: show the login page and print the cookie when done.
/// Prints `COOKIE <value>` on success, `ERROR <text>` on failure, nothing if closed.
pub fn run(site: &str) -> i32 {
    let Some(target) = target(site) else {
        println!("ERROR 不支持这个平台");
        return 2;
    };
    let event_loop = match EventLoop::new() {
        Ok(l) => l,
        Err(e) => {
            println!("ERROR {e}");
            return 1;
        }
    };
    let mut app = LoginApp {
        target,
        context: WebContext::new(profile_dir(site)),
        window: None,
        webview: None,
        next_poll: Instant::now(),
        cookie: None,
        error: None,
    };
    let _ = event_loop.run_app(&mut app);
    // Drop the page before the process ends so WebView2 flushes its profile.
    app.webview.take();
    match (app.cookie, app.error) {
        (Some(c), _) => {
            println!("COOKIE {c}");
            0
        }
        (None, Some(e)) => {
            println!("ERROR {e}");
            1
        }
        _ => 0,
    }
}
