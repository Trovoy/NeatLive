use crate::{ffi, Event};
use anyhow::{ensure, Context, Result};
use std::ffi::{CStr, CString};
use std::ptr;
use std::sync::{mpsc, Arc, Mutex};

type Redraw = Arc<dyn Fn() + Send + Sync>;

pub(crate) struct Client {
    pub api: ffi::Api,
    pub handle: *mut ffi::Handle,
    pub redraw: Mutex<Option<Redraw>>,
    /// Displayed video size (width << 32 | height), 0 until known.
    pub video: std::sync::atomic::AtomicU64,
}

// SAFETY: libmpv's client handle is thread-safe. Only the worker calls
// mpv_wait_event. The GL context is held separately by the thread-bound Player.
unsafe impl Send for Client {}
unsafe impl Sync for Client {}

impl Drop for Client {
    fn drop(&mut self) {
        unsafe { (self.api.mpv_terminate_destroy)(self.handle) };
    }
}

pub(crate) enum Command {
    Load(CString, CString, u64),
    Stop,
    Set(&'static CStr, CString),
    Shutdown,
}

impl Client {
    pub fn new() -> Result<Self> {
        let api = ffi::Api::load()?;
        let handle = unsafe { (api.mpv_create)() };
        ensure!(!handle.is_null(), "mpv_create failed");
        let client = Self {
            api,
            handle,
            redraw: Mutex::new(None),
            video: std::sync::atomic::AtomicU64::new(0),
        };
        let api = &client.api;
        // Builds whose HTTPS goes through curl/OpenSSL need a PEM bundle; the
        // slim schannel build (tools/build-libmpv.sh) uses the Windows store.
        let ca = ffi::runtime_file("cacert.pem")?;
        if ca.is_file() {
            let path = CString::new(ca.to_str().context("Invalid CA bundle path")?)?;
            api.check(unsafe {
                (api.mpv_set_option_string)(handle, c"tls-ca-file".as_ptr(), path.as_ptr())
            }).context("Setting mpv TLS CA bundle")?;
        }
        // Options that only switch off features (scripts, OSC, youtube-dl).
        // Builds without those features don't know them, which is fine.
        for name in [c"osc", c"load-scripts", c"ytdl"] {
            unsafe { (api.mpv_set_option_string)(handle, name.as_ptr(), c"no".as_ptr()) };
        }
        for (name, value) in [
            (c"vo", c"libmpv"),
            (c"hwdec", c"auto-safe"),
            (c"cache", c"yes"),
            (c"cache-secs", c"2"),
            (c"cache-pause-wait", c"0.25"),
            (c"demuxer-readahead-secs", c"1"),
            (c"demuxer-max-bytes", c"16MiB"),
            (c"demuxer-max-back-bytes", c"1MiB"),
            (c"demuxer-lavf-o", c"live_start_index=-1"),
            // A CDN that accepts the connection but never answers should fail, not hang.
            (c"network-timeout", c"10"),
            (c"video-timing-offset", c"0"),
            (c"keep-open", c"no"),
            (c"osd-level", c"0"),
            (c"input-default-bindings", c"no"),
            (c"input-vo-keyboard", c"no"),
            (c"input-cursor", c"no"),
            (c"input-terminal", c"no"),
        ] {
            api.check(unsafe {
                (api.mpv_set_option_string)(handle, name.as_ptr(), value.as_ptr())
            })
            .with_context(|| format!("Setting mpv option {name:?}"))?;
        }
        api.check(unsafe { (api.mpv_initialize)(handle) })
            .context("Initializing mpv")?;
        api.check(unsafe {
            (api.mpv_observe_property)(handle, 1, c"paused-for-cache".as_ptr(), ffi::FLAG)
        })
        .context("Observing mpv buffering")?;
        Ok(client)
    }

    pub fn notify(&self) {
        let callback = self.redraw.lock().unwrap().clone();
        if let Some(callback) = callback {
            // Never let application code unwind into libmpv.
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| callback()));
        }
    }

    fn execute(&self, command: Command) -> Result<()> {
        let code = unsafe {
            match command {
                Command::Load(url, options, _) => (self.api.mpv_command)(
                    self.handle,
                    [
                        c"loadfile".as_ptr(),
                        url.as_ptr(),
                        c"replace".as_ptr(),
                        c"-1".as_ptr(),
                        options.as_ptr(),
                        ptr::null(),
                    ]
                    .as_ptr(),
                ),
                Command::Stop => {
                    (self.api.mpv_command)(self.handle, [c"stop".as_ptr(), ptr::null()].as_ptr())
                }
                Command::Set(name, value) => {
                    (self.api.mpv_set_property_string)(self.handle, name.as_ptr(), value.as_ptr())
                }
                Command::Shutdown => unreachable!(),
            }
        };
        self.api.check(code)
    }

    fn dimension(&self, name: &CStr) -> Option<u32> {
        let mut value = 0i64;
        let code = unsafe {
            (self.api.mpv_get_property)(
                self.handle,
                name.as_ptr(),
                ffi::INT64,
                ptr::from_mut(&mut value).cast(),
            )
        };
        if code < 0 || value <= 0 {
            return None;
        }
        u32::try_from(value).ok()
    }

    /// The playlist entry of the file just loaded (`loadfile replace`
    /// leaves only that one).
    fn entry_id(&self) -> Option<i64> {
        let mut value = 0i64;
        let code = unsafe {
            (self.api.mpv_get_property)(self.handle, c"playlist/0/id".as_ptr(), ffi::INT64, ptr::from_mut(&mut value).cast())
        };
        (code >= 0).then_some(value)
    }

    pub fn run(&self, commands: mpsc::Receiver<Command>, events: mpsc::Sender<(u64, Event)>) {
        let emit = |tag: u64, event| {
            if events.send((tag, event)).is_ok() {
                self.notify();
            }
        };
        let mut starting = false;
        let mut buffering = false;
        let mut size = None;
        // Which load each recent playlist entry came from, and the load now
        // playing. mpv's events name the entry, so a late end of a replaced
        // stream still carries its own load's tag.
        let mut entries: std::collections::VecDeque<(i64, u64)> = Default::default();
        let mut current = 0u64;
        let tag_of = |entries: &std::collections::VecDeque<(i64, u64)>, id: i64, or: u64| {
            entries.iter().find(|e| e.0 == id).map_or(or, |e| e.1)
        };
        loop {
            for command in commands.try_iter() {
                match command {
                    Command::Shutdown => return,
                    Command::Load(url, options, tag) => match self.execute(Command::Load(url, options, tag)) {
                        Ok(()) => {
                            if let Some(id) = self.entry_id() {
                                if entries.len() >= 8 {
                                    entries.pop_front();
                                }
                                entries.push_back((id, tag));
                            }
                        }
                        Err(error) => emit(tag, Event::Error(error.to_string())),
                    },
                    other => {
                        if let Err(error) = self.execute(other) {
                            emit(current, Event::Warning(error.to_string()));
                        }
                    }
                }
            }
            // mpv_wakeup also interrupts the next wait if a command races it.
            // Event data is borrowed only until the next call on this thread.
            let event = unsafe { &*(self.api.mpv_wait_event)(self.handle, -1.0) };
            let was_buffering = buffering;
            match event.id {
                ffi::START_FILE => {
                    if !event.data.is_null() {
                        let start = unsafe { &*event.data.cast::<ffi::StartFile>() };
                        current = tag_of(&entries, start.playlist_entry_id, current);
                    }
                    starting = true;
                    buffering = true;
                    size = None;
                }
                ffi::PLAYBACK_RESTART if starting => {
                    starting = false;
                    buffering = false;
                    emit(current, Event::PlaybackStarted);
                }
                ffi::PROPERTY_CHANGE if !starting => {
                    let prop = unsafe { &*event.data.cast::<ffi::Property>() };
                    if prop.format == ffi::FLAG {
                        buffering = unsafe { *prop.data.cast::<i32>() != 0 };
                    }
                }
                ffi::VIDEO_RECONFIG => {
                    if let Some((w, h)) = self.dimension(c"dwidth").zip(self.dimension(c"dheight")) {
                        self.video.store((u64::from(w) << 32) | u64::from(h), std::sync::atomic::Ordering::Relaxed);
                    }
                    if let Some((width, height)) =
                        self.dimension(c"width").zip(self.dimension(c"height"))
                    {
                        if size != Some((width, height)) {
                            size = Some((width, height));
                            emit(current, Event::VideoSize { width, height });
                        }
                    }
                }
                ffi::END_FILE => {
                    starting = false;
                    buffering = false;
                    let end = unsafe { &*event.data.cast::<ffi::EndFile>() };
                    let tag = tag_of(&entries, end.playlist_entry_id, current);
                    match end.reason {
                        ffi::REASON_EOF => emit(tag, Event::EndOfFile),
                        ffi::REASON_STOP => emit(tag, Event::Stopped),
                        ffi::REASON_ERROR => emit(tag, Event::Error(self.api.error(end.error))),
                        _ => {}
                    }
                }
                _ => {}
            }
            if buffering != was_buffering {
                emit(current, Event::Buffering(buffering));
            }
        }
    }
}

pub(crate) fn header_options(headers: &[(String, String)]) -> Result<CString> {
    let mut fields = String::new();
    for (name, value) in headers {
        ensure!(
            !name.is_empty()
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b)),
            "Invalid HTTP header name"
        );
        ensure!(
            !value.contains(['\r', '\n', '\0']),
            "Invalid HTTP header value"
        );
        if !fields.is_empty() {
            ensure!(!fields.ends_with('\\'), "Header ends in a list escape");
            fields.push(',');
        }
        fields.push_str(name);
        fields.push_str(": ");
        fields.push_str(&value.replace(',', "\\,"));
    }
    // mpv parses two lists here. Escape commas inside each field, then use
    // byte-length quoting for the whole per-file option to keep it atomic.
    Ok(CString::new(format!(
        "http-header-fields=%{}%{fields}",
        fields.len()
    ))?)
}
