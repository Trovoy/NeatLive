//! Device sync, compatible with the original Simple Live app.
//!
//! * LAN: devices find each other with UDP broadcasts on port 23235 and push
//!   data to each other's small HTTP server on port 23234.
//!
//! It carries follows (with groups), watch history and danmaku shield words
//! as the original app's JSON. Account logins are never sent.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::task::JoinHandle;

use crate::store::{Backup, Data, Follow, HistoryEntry, Store};

pub const HTTP_PORT: u16 = 23234;
/// Items per request, so a big library doesn't become one huge body.
const CHUNK: usize = 500;

// ------------------------------------------------------------ data format

/// What a sync message carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Follow,
    Tag,
    History,
    Shield,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::Follow => "关注",
            Kind::Tag => "分组",
            Kind::History => "观看历史",
            Kind::Shield => "屏蔽词",
        }
    }
    fn lan_path(self) -> &'static str {
        match self {
            Kind::Follow => "follow",
            Kind::Tag => "tag",
            Kind::History => "history",
            Kind::Shield => "blocked_word",
        }
    }
    fn from_lan_path(p: &str) -> Option<Self> {
        [Kind::Follow, Kind::Tag, Kind::History, Kind::Shield].into_iter().find(|k| k.lan_path() == p)
    }
}

/// Days since 1970-01-01 for a civil date (proleptic Gregorian).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// Seconds this machine's clock is ahead of UTC. The original app writes and
/// reads its times as local wall-clock time without a zone.
fn utc_offset() -> i64 {
    let (y, mo, d, h, mi, s) = crate::clock::local_time();
    let local = days_from_civil(y.into(), mo.into(), d.into()) * 86400 + i64::from(h) * 3600 + i64::from(mi) * 60 + i64::from(s);
    let off = local - crate::store::now_secs();
    // Round to a quarter hour to drop the second that passed in between.
    (off as f64 / 900.0).round() as i64 * 900
}

/// Dart's `DateTime.toString()` form, e.g. `2026-12-13 08:04:32.000`.
/// Local "YYYY-MM-DD HH:MM" for a Unix time.
pub fn local_minute(secs: i64) -> String {
    format_time(secs + utc_offset())[..16].to_string()
}

fn format_time(secs: i64) -> String {
    let (y, m, d) = civil_from_days(secs.div_euclid(86400));
    let s = secs.rem_euclid(86400);
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}.000", s / 3600, s / 60 % 60, s % 60)
}

/// Accepts `YYYY-MM-DD[ T]HH:MM:SS…` in local time (`off` ahead of UTC), or
/// UTC when it ends in Z; anything else is "now".
fn parse_time(s: &str, off: i64) -> i64 {
    let off = if s.ends_with('Z') { 0 } else { off };
    let n = |r: std::ops::Range<usize>| s.get(r).and_then(|v| v.parse::<i64>().ok());
    match (n(0..4), n(5..7), n(8..10), n(11..13), n(14..16), n(17..19)) {
        (Some(y), Some(mo), Some(d), Some(h), Some(mi), Some(se)) => {
            days_from_civil(y, mo, d) * 86400 + h * 3600 + mi * 60 + se - off
        }
        _ => crate::store::now_secs(),
    }
}

fn str_of(v: &Value, k: &str) -> String {
    match &v[k] {
        Value::String(s) => s.trim().to_string(),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    }
}

/// Whether a room may leave this computer. TV channels are identified by
/// their stream address, which can carry a private access key: they stay
/// here, in every kind of sync (see also Store::backup).
pub fn shareable(site: &str) -> bool {
    site != "iptv"
}

/// This device's data in the original app's JSON.
pub fn export(d: &Data, kind: Kind) -> Vec<Value> {
    let off = utc_offset();
    match kind {
        Kind::Follow => d
            .follows
            .iter()
            .filter(|f| shareable(&f.site))
            .map(|f| {
                json!({
                    "id": format!("{}_{}", f.site, f.room_id),
                    "roomId": f.room_id,
                    "siteId": f.site,
                    "userName": f.user_name,
                    "face": f.avatar,
                    "addTime": format_time(f.added_at + off),
                    "tag": if f.tag.is_empty() { "全部" } else { f.tag.as_str() },
                })
            })
            .collect(),
        Kind::Tag => d
            .tags
            .iter()
            .map(|t| {
                let users: Vec<String> = d
                    .follows
                    .iter()
                    .filter(|f| &f.tag == t && shareable(&f.site))
                    .map(|f| format!("{}_{}", f.site, f.room_id))
                    .collect();
                json!({ "id": t, "tag": t, "userId": users })
            })
            .collect(),
        Kind::History => d
            .history
            .iter()
            .filter(|h| shareable(&h.site))
            .map(|h| {
                json!({
                    "id": format!("{}_{}", h.site, h.room_id),
                    "roomId": h.room_id,
                    "siteId": h.site,
                    "userName": h.user_name,
                    "face": h.avatar,
                    "updateTime": format_time(h.watched_at + off),
                })
            })
            .collect(),
        Kind::Shield => d.settings.shield_words.iter().map(|w| json!(w)).collect(),
    }
}

/// Merge (or with `overwrite`, replace) received items; returns how many arrived.
/// Replacing only replaces what could have been sent: local TV channels, and
/// the groups they are in, stay.
pub fn import(store: &mut Store, kind: Kind, items: &[Value], overwrite: bool) -> usize {
    let off = utc_offset();
    let mut b = Backup::default();
    match kind {
        Kind::Follow => {
            if overwrite {
                store.data.follows.retain(|f| !shareable(&f.site));
            }
            b.follows = items
                .iter()
                .filter_map(|v| {
                    let (site, room_id) = (str_of(v, "siteId"), str_of(v, "roomId"));
                    if site.is_empty() || room_id.is_empty() {
                        return None;
                    }
                    // The original app files ungrouped anchors under "全部".
                    let tag = str_of(v, "tag");
                    Some(Follow {
                        site,
                        room_id,
                        user_name: str_of(v, "userName"),
                        avatar: str_of(v, "face"),
                        added_at: parse_time(&str_of(v, "addTime"), off),
                        tag: if tag == "全部" { String::new() } else { tag },
                    })
                })
                .collect();
        }
        Kind::Tag => {
            if overwrite {
                let d = &mut store.data;
                let local: Vec<String> = d.follows.iter().filter(|f| !shareable(&f.site)).map(|f| f.tag.clone()).collect();
                d.tags.retain(|t| local.contains(t));
            }
            for v in items {
                let tag = str_of(v, "tag");
                if tag.is_empty() || tag == "全部" {
                    continue;
                }
                b.tags.push(tag.clone());
                // Group membership as "<site>_<room>" ids.
                if let Some(ids) = v["userId"].as_array() {
                    for id in ids.iter().filter_map(|i| i.as_str()) {
                        if let Some(f) = store.data.follows.iter_mut().find(|f| format!("{}_{}", f.site, f.room_id) == id) {
                            f.tag = tag.clone();
                        }
                    }
                }
            }
        }
        Kind::History => {
            if overwrite {
                store.data.history.retain(|h| !shareable(&h.site));
            }
            b.history = items
                .iter()
                .filter_map(|v| {
                    let (site, room_id) = (str_of(v, "siteId"), str_of(v, "roomId"));
                    if site.is_empty() || room_id.is_empty() {
                        return None;
                    }
                    Some(HistoryEntry {
                        site,
                        room_id,
                        user_name: str_of(v, "userName"),
                        title: String::new(),
                        avatar: str_of(v, "face"),
                        cover: String::new(),
                        watched_at: parse_time(&str_of(v, "updateTime"), off),
                    })
                })
                .collect();
        }
        Kind::Shield => {
            if overwrite {
                store.data.settings.shield_words.clear();
            }
            b.shield_words = items
                .iter()
                .filter_map(|v| v.as_str().map(|s| s.trim().to_string()))
                .filter(|s| !s.is_empty())
                .collect();
        }
    }
    let n = items.len();
    store.restore(b);
    n
}

/// Something that arrived from another device.
pub struct Received {
    /// The listening session it arrived on (see [Lan::session]); pieces
    /// still queued after sync was switched off are dropped by this.
    pub session: String,
    /// The sender's address.
    pub from: String,
    pub kind: Kind,
    pub items: Vec<Value>,
    pub overwrite: bool,
    /// Which piece of a multi-part transfer this is, from 1.
    pub index: usize,
    /// The last piece of a multi-part transfer.
    pub last: bool,
}

type OnReceive = Arc<dyn Fn(Received) + Send + Sync>;

fn chunks(items: Vec<Value>) -> Vec<(usize, usize, Vec<Value>)> {
    if items.is_empty() {
        return vec![(0, 0, vec![])];
    }
    let mut out = vec![];
    let mut start = 0;
    let mut it = items.into_iter().peekable();
    while it.peek().is_some() {
        let part: Vec<Value> = it.by_ref().take(CHUNK).collect();
        let end = start + part.len();
        out.push((start, end, part));
        start = end;
    }
    out
}

// ------------------------------------------------------------ LAN

/// A device that answered our broadcast.
#[derive(Clone, Debug, PartialEq)]
pub struct Device {
    pub id: String,
    pub name: String,
    pub platform: String,
    pub address: String,
}

/// This app's platform as the original app names it.
pub const PLATFORM: &str = if cfg!(target_os = "android") { "android" } else { "windows" };

static DEVICE_NAME: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// The name other devices show for this one (Android: the phone model).
pub fn set_device_name(name: String) {
    let _ = DEVICE_NAME.set(name);
}

pub fn device_name() -> String {
    if let Some(n) = DEVICE_NAME.get() {
        return n.clone();
    }
    std::env::var("COMPUTERNAME").unwrap_or_else(|_| format!("NeatLive-{PLATFORM}"))
}

/// This machine's LAN IPv4 addresses (the ones a UDP route would use).
pub fn local_addresses() -> Vec<String> {
    let mut out = vec![];
    // Connecting a UDP socket sends nothing; it only picks the outgoing interface.
    if let Ok(s) = std::net::UdpSocket::bind("0.0.0.0:0") {
        if s.connect("192.168.0.1:9").is_ok() || s.connect("10.0.0.1:9").is_ok() {
            if let Ok(a) = s.local_addr() {
                if !a.ip().is_unspecified() && !a.ip().is_loopback() {
                    out.push(a.ip().to_string());
                }
            }
        }
    }
    out
}

/// The running LAN service: UDP discovery plus the HTTP receiver.
pub struct Lan {
    id: String,
    /// The UDP port it announces on.
    udp_port: u16,
    udp: Arc<UdpSocket>,
    tasks: Vec<JoinHandle<()>>,
}

impl Drop for Lan {
    fn drop(&mut self) {
        for t in &self.tasks {
            t.abort();
        }
    }
}

fn info_json(id: &str) -> Value {
    json!({ "id": id, "type": PLATFORM, "name": device_name() })
}

impl Lan {
    /// This listening session's id.
    pub fn session(&self) -> &str {
        &self.id
    }

    /// Bind both ports. `bind` is the interface (0.0.0.0, or 127.0.0.1 for
    /// tests); `port` the HTTP port (HTTP_PORT; UDP uses the next one).
    pub async fn start(
        bind: &str,
        port: u16,
        on_device: Arc<dyn Fn(Device) + Send + Sync>,
        on_receive: OnReceive,
    ) -> Result<Self> {
        let id = format!("{:08x}", rand_u32());
        let http = TcpListener::bind((bind, port))
            .await
            .with_context(|| format!("{port} 端口被占用，请关掉其他 Simple Live 后重试"))?;
        let udp_port = port + 1;
        let udp = UdpSocket::bind((bind, udp_port))
            .await
            .with_context(|| format!("{udp_port} 端口被占用，请关掉其他 Simple Live 后重试"))?;
        udp.set_broadcast(true)?;
        let udp = Arc::new(udp);

        let mut tasks = vec![];
        {
            let id = id.clone();
            tasks.push(tokio::spawn(async move {
                // Connections live in this set, so switching sync off (which
                // aborts this task) ends the ones still open too. A few at a
                // time; more are turned away.
                let mut open = tokio::task::JoinSet::new();
                loop {
                    let Ok((stream, peer)) = http.accept().await else { continue };
                    while open.try_join_next().is_some() {}
                    if open.len() >= MAX_CONNECTIONS {
                        continue;
                    }
                    let (id, on_receive) = (id.clone(), on_receive.clone());
                    let from = peer.ip().to_string();
                    open.spawn(async move {
                        if let Err(e) = serve(stream, &id, &from, on_receive).await {
                            eprintln!("[sync] http: {e:#}");
                        }
                    });
                }
            }));
        }
        {
            let (id, udp) = (id.clone(), udp.clone());
            let to = ("255.255.255.255", udp_port);
            tasks.push(tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                loop {
                    let Ok((n, from)) = udp.recv_from(&mut buf).await else { continue };
                    let Ok(v) = serde_json::from_slice::<Value>(&buf[..n]) else { continue };
                    if str_of(&v, "id") == id {
                        continue;
                    }
                    if str_of(&v, "type") == "hello" {
                        let reply = info_json(&id).to_string();
                        let _ = udp.send_to(reply.as_bytes(), to).await;
                        // Also answer directly, in case broadcasts don't come back to it.
                        let _ = udp.send_to(reply.as_bytes(), from).await;
                        continue;
                    }
                    on_device(Device {
                        id: str_of(&v, "id"),
                        name: str_of(&v, "name"),
                        platform: str_of(&v, "type"),
                        address: from.ip().to_string(),
                    });
                }
            }));
        }
        let lan = Self { id, udp_port, udp, tasks };
        lan.hello().await;
        Ok(lan)
    }

    /// Ask every device on the network to announce itself.
    pub async fn hello(&self) {
        let msg = json!({ "id": self.id, "type": "hello" }).to_string();
        let _ = self.udp.send_to(msg.as_bytes(), ("255.255.255.255", self.udp_port)).await;
        // Announce ourselves too, so devices already listening list us.
        let info = info_json(&self.id).to_string();
        let _ = self.udp.send_to(info.as_bytes(), ("255.255.255.255", self.udp_port)).await;
    }
}

fn rand_u32() -> u32 {
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    (t.as_nanos() as u32) ^ std::process::id().rotate_left(16)
}

/// Read one HTTP/1.1 request and answer it.
const MAX_CONNECTIONS: usize = 4;

async fn serve(mut s: TcpStream, id: &str, from: &str, on_receive: OnReceive) -> Result<()> {
    const MAX_BODY: usize = 64 << 20;
    let mut buf = Vec::with_capacity(8192);
    let mut tmp = [0u8; 8192];
    let head_end = loop {
        let n = tokio::time::timeout(Duration::from_secs(15), s.read(&mut tmp)).await??;
        if n == 0 {
            bail!("connection closed");
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break p + 4;
        }
        if buf.len() > 64 << 10 {
            bail!("header too large");
        }
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
    let mut lines = head.lines();
    let mut first = lines.next().unwrap_or_default().split_whitespace();
    let (method, target) = (first.next().unwrap_or_default().to_string(), first.next().unwrap_or("/").to_string());
    let len: usize = lines
        .filter_map(|l| l.split_once(':'))
        .find(|(k, _)| k.trim().eq_ignore_ascii_case("content-length"))
        .and_then(|(_, v)| v.trim().parse().ok())
        .unwrap_or(0);
    if len > MAX_BODY {
        bail!("body too large");
    }
    let mut body = buf[head_end..].to_vec();
    while body.len() < len {
        let n = tokio::time::timeout(Duration::from_secs(30), s.read(&mut tmp)).await??;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&tmp[..n]);
    }
    let (path, query) = target.split_once('?').unwrap_or((&target, ""));
    let params: HashMap<String, String> = url::form_urlencoded::parse(query.as_bytes()).into_owned().collect();
    let num = |k: &str, d: usize| params.get(k).and_then(|v| v.parse().ok()).unwrap_or(d);

    let reply = match (method.as_str(), path) {
        ("GET", "/") => json!({
            "status": true,
            "message": "http server is running...",
            "version": format!("NeatLive {PLATFORM} v{}", env!("CARGO_PKG_VERSION")),
            "app": "Simple Live",
            "type": PLATFORM,
            "platform": PLATFORM,
        }),
        ("GET", "/info") => json!({
            "id": id,
            "type": PLATFORM,
            "name": device_name(),
            "version": env!("CARGO_PKG_VERSION"),
            "address": local_addresses().join(";"),
            "port": HTTP_PORT,
        }),
        ("POST", p) if p.starts_with("/sync/") => match Kind::from_lan_path(&p[6..]) {
            Some(kind) => match serde_json::from_slice::<Value>(&body) {
                Ok(Value::Array(items)) => {
                    on_receive(Received {
                        session: id.to_string(),
                        from: from.to_string(),
                        kind,
                        items,
                        overwrite: num("overlay", 0) == 1,
                        index: num("chunkIndex", 1),
                        last: num("chunkIndex", 1) >= num("chunkTotal", 1),
                    });
                    // Nothing changes until the person here accepts it.
                    json!({ "status": true, "message": "已送达，请在对方电脑上确认导入" })
                }
                _ => json!({ "status": false, "message": "数据格式不对" }),
            },
            // Accounts and other data this app doesn't take.
            None => json!({ "status": false, "message": "NeatLive 不接收这类数据" }),
        },
        _ => json!({ "status": false, "message": "not found" }),
    };
    let text = reply.to_string();
    let resp = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        text.len(),
        text
    );
    s.write_all(resp.as_bytes()).await?;
    s.shutdown().await.ok();
    Ok(())
}

/// Push one kind of data to a device's HTTP receiver.
pub async fn lan_send(address: &str, kind: Kind, items: Vec<Value>, overwrite: bool) -> Result<usize> {
    let host = address.trim().trim_start_matches("http://").trim_end_matches('/');
    let base = if host.contains(':') { format!("http://{host}") } else { format!("http://{host}:{HTTP_PORT}") };
    let total = items.len();
    let parts = chunks(items);
    let count = parts.len();
    let client = reqwest::Client::builder().timeout(Duration::from_secs(30)).build()?;
    for (i, (start, end, part)) in parts.into_iter().enumerate() {
        let url = format!(
            "{base}/sync/{}?overlay={}&chunkIndex={}&chunkTotal={count}&itemStart={start}&itemEnd={end}&itemTotal={total}",
            kind.lan_path(),
            u8::from(overwrite && i == 0),
            i + 1,
        );
        let resp: Value = client
            .post(&url)
            .header("content-type", "application/json")
            .body(Value::Array(part).to_string())
            .send()
            .await
            .map_err(|e| anyhow!("连不上对方：{e}"))?
            .json()
            .await
            .context("对方的回复看不懂")?;
        if resp["status"] != json!(true) {
            bail!("{}", str_of(&resp, "message"));
        }
    }
    Ok(total)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn time_round_trips_in_dart_format() {
        let t = 1_765_613_072; // 2025-12-13 08:04:32 UTC
        assert_eq!(format_time(t), "2025-12-13 08:04:32.000");
        assert_eq!(parse_time("2025-12-13 08:04:32.123456", 0), t);
        assert_eq!(parse_time("2025-12-13 16:04:32.000", 8 * 3600), t);
        assert_eq!(parse_time("2025-12-13T08:04:32Z", 8 * 3600), t);
    }

    #[test]
    fn follows_survive_the_original_format() {
        let mut d = Data::default();
        d.follows.push(Follow {
            site: "huya".into(),
            room_id: "998".into(),
            user_name: "a".into(),
            avatar: String::new(),
            added_at: 1_700_000_000,
            tag: String::new(),
        });
        let out = export(&d, Kind::Follow);
        assert_eq!(out[0]["siteId"], "huya");
        assert_eq!(out[0]["tag"], "全部");
        let mut store = Store::in_memory();
        let n = import(&mut store, Kind::Follow, &out, false);
        assert_eq!(n, 1);
        assert_eq!(store.data.follows[0].room_id, "998");
        assert_eq!(store.data.follows[0].tag, "");
        assert_eq!(store.data.follows[0].added_at, 1_700_000_000);
    }

    fn sample_follows(n: usize) -> Vec<Value> {
        (0..n)
            .map(|i| json!({"id": format!("huya_{i}"), "roomId": i.to_string(), "siteId": "huya", "userName": format!("u{i}"), "face": "", "addTime": "2025-01-01 00:00:00.000", "tag": "全部"}))
            .collect()
    }

    /// Our sender against our receiver, on loopback (no firewall prompt).
    #[tokio::test]
    async fn lan_send_reaches_the_receiver_in_chunks() {
        let got: Arc<Mutex<Vec<(Kind, usize, bool, bool)>>> = Arc::default();
        let g = got.clone();
        // Not the real ports: the original app may be listening on them.
        let _lan = Lan::start(
            "127.0.0.1",
            33234,
            Arc::new(|_| {}),
            Arc::new(move |r: Received| g.lock().unwrap().push((r.kind, r.items.len(), r.overwrite, r.last))),
        )
        .await
        .expect("ports free");
        let n = lan_send("127.0.0.1:33234", Kind::Follow, sample_follows(1201), true).await.unwrap();
        assert_eq!(n, 1201);
        lan_send("127.0.0.1:33234", Kind::Shield, vec![json!("剧透")], false).await.unwrap();
        let got = got.lock().unwrap().clone();
        assert_eq!(
            got,
            vec![
                (Kind::Follow, 500, true, false),
                (Kind::Follow, 500, false, false),
                (Kind::Follow, 201, false, true),
                (Kind::Shield, 1, false, true),
            ]
        );
    }


}
