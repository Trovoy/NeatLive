//! Calls into MainActivity (android/java): what only Java can do. Every
//! call attaches the current thread to the VM; a Java exception is logged
//! and cleared, and the call returns its "nothing" value.

use std::sync::Mutex;

use jni::objects::{GlobalRef, JObject, JValue};
use jni::{JNIEnv, JavaVM};

// The activity of this run. Closed with Back and opened again, the app runs
// anew in the same process, with a new activity: calls go to that one.
static ACTIVITY: Mutex<Option<(JavaVM, GlobalRef)>> = Mutex::new(None);

pub fn init(app: &slint::android::AndroidApp) {
    let r: jni::errors::Result<()> = (|| {
        let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr() as *mut jni::sys::JavaVM)? };
        let activity = {
            let env = vm.attach_current_thread_permanently()?;
            let local = unsafe { JObject::from_raw(app.activity_as_ptr() as jni::sys::jobject) };
            env.new_global_ref(local)?
        };
        *ACTIVITY.lock().unwrap_or_else(|e| e.into_inner()) = Some((vm, activity));
        Ok(())
    })();
    if let Err(e) = r {
        log::error!("java init: {e}");
    }
    neat_shared::secret::set_backend(|bytes, protect| {
        let text = std::str::from_utf8(bytes).ok()?;
        let out = if protect { string_call("seal", text) } else { string_call("unseal", text) };
        out.map(String::into_bytes)
    });
    // One round trip, so a phone whose keystore misbehaves shows up in the log
    // (logins then can't be saved there).
    std::thread::spawn(|| {
        let ok = neat_shared::secret::protect("check").is_some_and(|p| neat_shared::secret::unprotect(&p) == "check");
        if ok {
            log::info!("keystore ok");
        } else {
            log::error!("keystore round trip failed; logins will not be saved");
        }
    });
}

fn call<R>(what: &str, f: impl FnOnce(&mut JNIEnv, &JObject) -> jni::errors::Result<R>) -> Option<R> {
    let (vm, activity) = {
        let a = ACTIVITY.lock().unwrap_or_else(|e| e.into_inner());
        let (vm, activity) = a.as_ref()?;
        (unsafe { JavaVM::from_raw(vm.get_java_vm_pointer()).ok()? }, activity.clone())
    };
    let mut env = vm.attach_current_thread_permanently().ok()?;
    match f(&mut env, activity.as_obj()) {
        Ok(v) => Some(v),
        Err(e) => {
            if env.exception_check().unwrap_or(false) {
                let _ = env.exception_describe();
                let _ = env.exception_clear();
            }
            log::error!("java {what}: {e}");
            None
        }
    }
}

fn get_string(env: &mut JNIEnv, v: JObject) -> jni::errors::Result<Option<String>> {
    if v.is_null() {
        return Ok(None);
    }
    let s = jni::objects::JString::from(v);
    let out: String = env.get_string(&s)?.into();
    Ok(Some(out))
}

fn string_call(method: &str, arg: &str) -> Option<String> {
    call(method, |env, a| {
        let arg = env.new_string(arg)?;
        let v = env.call_method(a, method, "(Ljava/lang/String;)Ljava/lang/String;", &[JValue::Object(&arg)])?.l()?;
        get_string(env, v)
    })
    .flatten()
}

fn void_call(method: &str, sig: &str, args: &[JValue]) {
    call(method, |env, a| env.call_method(a, method, sig, args).map(|_| ()));
}

/// The next thing that happened on the Java side, split at tabs.
pub fn take_event() -> Option<Vec<String>> {
    call("takeEvent", |env, a| {
        let v = env.call_method(a, "takeEvent", "()Ljava/lang/String;", &[])?.l()?;
        get_string(env, v)
    })
    .flatten()
    .map(|s| s.split('\t').map(str::to_string).collect())
}

/// WindowManager.LayoutParams flags. Through Java, not android-activity:
/// its setter takes a lock that input delivery holds, so calling it while
/// a key or tap is handled (leaving a room with the back gesture) hangs.
pub fn set_window_flags(add: u32, remove: u32) {
    void_call("setWindowFlags", "(II)V", &[JValue::Int(add as i32), JValue::Int(remove as i32)]);
}

/// Fullscreen video: hide the status and gesture bars until an edge swipe.
pub fn set_immersive(on: bool) {
    void_call("setImmersive", "(Z)V", &[JValue::Bool(on.into())]);
}

pub fn set_pip_wanted(on: bool) {
    void_call("setPipWanted", "(Z)V", &[JValue::Bool(on.into())]);
}

/// The video's size (0 for unchanged) and where it is in the window, for the
/// picture-in-picture window's shape and the way it grows out of the page.
pub fn set_pip_video(size: (i32, i32), rect: (i32, i32, i32, i32)) {
    let args = [size.0, size.1, rect.0, rect.1, rect.2, rect.3].map(JValue::Int);
    void_call("setPipVideo", "(IIIIII)V", &args);
}

pub fn set_pip_paused(paused: bool) {
    void_call("setPipPaused", "(Z)V", &[JValue::Bool(paused.into())]);
}

fn get_float(method: &str) -> Option<f32> {
    call(method, |env, a| env.call_method(a, method, "()F", &[])?.f())
}

pub fn brightness() -> f32 {
    get_float("getBrightness").unwrap_or(0.5)
}

/// 0..1 for this window only; below 0 follows the system again.
pub fn set_brightness(v: f32) {
    void_call("setBrightness", "(F)V", &[JValue::Float(v)]);
}

pub fn volume() -> f32 {
    get_float("getVolume").unwrap_or(0.5)
}

pub fn set_volume(v: f32) {
    void_call("setVolume", "(F)V", &[JValue::Float(v)]);
}

pub struct Login {
    pub title: &'static str,
    pub url: &'static str,
    /// Cookies sent to these (space separated) make up the account cookie.
    pub cookie_urls: &'static str,
    /// Present once logged in.
    pub done_key: &'static str,
    pub user_agent: &'static str,
    /// Run after each page loads.
    pub script: &'static str,
}

pub fn open_login(site: &str, l: &Login) {
    open_login_page(site, l, false);
}

/// Load the login page invisibly (touches pass through to the app); its
/// script reports as "qrimg" and "qrpage" events. `show_login` reveals it.
pub fn open_login_hidden(site: &str, l: &Login) {
    open_login_page(site, l, true);
}

/// Reveal the hidden login page, then run `script` in it.
pub fn show_login(script: &str) {
    call("showLogin", |env, a| {
        let s = env.new_string(script)?;
        env.call_method(a, "showLogin", "(Ljava/lang/String;)V", &[JValue::Object(&s)]).map(|_| ())
    });
}

pub fn eval_login(script: &str) {
    call("evalLogin", |env, a| {
        let s = env.new_string(script)?;
        env.call_method(a, "evalLogin", "(Ljava/lang/String;)V", &[JValue::Object(&s)]).map(|_| ())
    });
}

pub fn close_login() {
    void_call("closeLogin", "()V", &[]);
}

/// Copy a picture file into the phone's pictures.
pub fn save_picture(path: &str, name: &str) -> bool {
    call("savePicture", |env, a| {
        let (p, n) = (env.new_string(path)?, env.new_string(name)?);
        env.call_method(a, "savePicture", "(Ljava/lang/String;Ljava/lang/String;)Z", &[JValue::Object(&p), JValue::Object(&n)])?.z()
    })
    .unwrap_or(false)
}

fn open_login_page(site: &str, l: &Login, hidden: bool) {
    call("openLogin", |env, a| {
        let strs = [site, l.title, l.url, l.cookie_urls, l.done_key, l.user_agent, l.script]
            .into_iter()
            .map(|s| env.new_string(s))
            .collect::<jni::errors::Result<Vec<_>>>()?;
        let mut args: Vec<JValue> = strs.iter().map(|s| JValue::Object(s)).collect();
        args.push(JValue::Bool(hidden.into()));
        env.call_method(
            a,
            "openLogin",
            "(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Z)V",
            &args,
        )
        .map(|_| ())
    });
}

/// Logging out of a site: its web session goes.
pub fn clear_web_cookies(site: &str) {
    call("clearWebCookies", |env, a| {
        let s = env.new_string(site)?;
        env.call_method(a, "clearWebCookies", "(Ljava/lang/String;)V", &[JValue::Object(&s)]).map(|_| ())
    });
}

/// A web page, in the phone's browser.
pub fn open_url(url: &str) {
    call("openUrl", |env, a| {
        let s = env.new_string(url)?;
        env.call_method(a, "openUrl", "(Ljava/lang/String;)V", &[JValue::Object(&s)]).map(|_| ())
    });
}

/// Douyin's page with this login, to solve its captcha; reports "verified".
pub fn open_verify(site: &str, title: &str, url: &str, cookie: &str, user_agent: &str) {
    call("openVerify", |env, a| {
        let s = [site, title, url, cookie, user_agent].into_iter().map(|s| env.new_string(s)).collect::<jni::errors::Result<Vec<_>>>()?;
        let args: Vec<JValue> = s.iter().map(|s| JValue::Object(s)).collect();
        env.call_method(a, "openVerify", "(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)V", &args).map(|_| ())
    });
}

pub fn device_name() -> Option<String> {
    call("deviceName", |env, a| {
        let v = env.call_method(a, "deviceName", "()Ljava/lang/String;", &[])?.l()?;
        get_string(env, v)
    })
    .flatten()
}

pub fn set_multicast(on: bool) {
    void_call("setMulticast", "(Z)V", &[JValue::Bool(on.into())]);
}

/// Save a video frame (RGBA, top row first) to the phone's pictures.
pub fn save_frame(rgba: &[u8], width: u32, height: u32, name: &str) -> bool {
    call("saveFrame", |env, a| {
        let arr = env.byte_array_from_slice(rgba)?;
        let name = env.new_string(name)?;
        env.call_method(
            a,
            "saveFrame",
            "([BIILjava/lang/String;)Z",
            &[JValue::Object(&arr), JValue::Int(width as i32), JValue::Int(height as i32), JValue::Object(&name)],
        )?
        .z()
    })
    .unwrap_or(false)
}

/// Save a QR code (`dark` is n×n, row by row) to the phone's pictures.
pub fn save_qr(dark: &[u8], n: usize, name: &str) -> bool {
    call("saveQr", |env, a| {
        let arr = env.byte_array_from_slice(dark)?;
        let name = env.new_string(name)?;
        env.call_method(a, "saveQr", "([BILjava/lang/String;)Z", &[JValue::Object(&arr), JValue::Int(n as i32), JValue::Object(&name)])?.z()
    })
    .unwrap_or(false)
}
