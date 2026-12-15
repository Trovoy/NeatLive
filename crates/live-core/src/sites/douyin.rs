//! 抖音直播. Ported from simple_live_core/lib/src/douyin_site.dart.
//!
//! Most web APIs need an `a_bogus` query signature and the danmaku socket a
//! `signature`; both come from the original JavaScript, run in QuickJS.

use std::io::Read;
use std::time::{Duration, Instant};

use anyhow::{bail, ensure, Context, Result};
use async_trait::async_trait;
use flate2::read::GzDecoder;
use md5::{Digest, Md5};
use rand::Rng;
use rquickjs::{context::EvalOptions, Context as JsContext, Function, Runtime};
use serde_json::{json, Value};

use crate::danmaku::{self, DanmakuSession, Frame, WsSpec};
use crate::http::{self, client, JsonExt};
use crate::model::*;
use crate::proto::{self, Reader, Writer};
use crate::site::LiveSite;

pub(crate) const UA: &str = "Mozilla/5.0 (Windows NT 10.0; WOW64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/116.0.5845.97 Safari/537.36 Core/1.116.567.400 QQBrowser/19.7.6764.400";
/// Anonymous visitor cookie (the same one the original app ships with).
const DEFAULT_COOKIE: &str = "ttwid=1%7CB1qls3GdnZhUov9o2NxOMxxYS2ff6OSvEWbv0ytbES4%7C1680522049%7C280d802d6d478e3e78d0c807f7c487e7ffec0ae4e5fdd6a0fe74c3c6af149511";
const WS_URL: &str = "wss://webcast3-ws-web-lq.douyin.com/webcast/im/push/v2/";
const PAGE: usize = 15;

/// js/douyin_webmssdk.js, packed by build.rs.
fn webmssdk_js() -> &'static str {
    static JS: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    JS.get_or_init(|| {
        use std::io::Read;
        static PACKED: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/douyin_webmssdk.js.br"));
        let mut js = String::new();
        brotli::Decompressor::new(PACKED, 1 << 16).read_to_string(&mut js).expect("packed at build time");
        js
    })
}

pub struct Douyin;

/// The user's own www.douyin.com cookie, pasted after logging in in a browser.
/// Search needs it; room entry uses it too, like a logged-in browser would.
static USER_COOKIE: std::sync::RwLock<String> = std::sync::RwLock::new(String::new());

fn user_cookie() -> String {
    USER_COOKIE.read().unwrap().clone()
}

/// Cookie for the room enter API: the user's cookie with a ttwid guaranteed.
fn enter_cookie() -> String {
    let c = user_cookie();
    if c.trim().is_empty() {
        DEFAULT_COOKIE.to_string()
    } else if c.split(';').any(|p| p.trim().starts_with("ttwid=")) {
        c
    } else {
        format!("{}; {DEFAULT_COOKIE}", c.trim().trim_end_matches(';'))
    }
}

impl Douyin {
    pub fn new() -> Self {
        Douyin
    }
}

impl Default for Douyin {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------- signing

fn run_js<T>(script: &str, memory_mb: usize, f: impl FnOnce(&rquickjs::Ctx) -> Result<T>) -> Result<T> {
    let rt = Runtime::new()?;
    rt.set_memory_limit(memory_mb * 1024 * 1024);
    rt.set_max_stack_size(512 * 1024);
    let start = Instant::now();
    rt.set_interrupt_handler(Some(Box::new(move || start.elapsed() > Duration::from_secs(5))));
    let context = JsContext::full(&rt)?;
    context.with(|ctx| {
        let mut options = EvalOptions::default();
        options.strict = false;
        ctx.eval_with_options::<(), _>(script, options).map_err(|e| anyhow::anyhow!("{e}"))?;
        f(&ctx)
    })
}

fn random_token(len: usize) -> String {
    const CHARS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    let mut rng = rand::rng();
    (0..len).map(|_| CHARS[rng.random_range(0..CHARS.len())] as char).collect()
}

fn random_digits(len: usize) -> String {
    let mut rng = rand::rng();
    let mut s = rng.random_range(1..=9).to_string();
    for _ in 1..len {
        s.push(char::from(b'0' + rng.random_range(0..10u8)));
    }
    s
}

/// Build `base?query&msToken=…&a_bogus=…`.
fn signed_url(base: &str, params: &[(&str, String)]) -> Result<String> {
    signed_url_as(base, params, UA)
}

/// Douyin wants a captcha solved (on its own web page, with this login)
/// before it searches again.
#[derive(Debug)]
pub struct NeedsVerify;

impl std::fmt::Display for NeedsVerify {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("抖音需要先完成验证")
    }
}

impl std::error::Error for NeedsVerify {}

/// Search without a Douyin login: Douyin gives no results.
#[derive(Debug)]
pub struct NeedsLogin;

impl std::fmt::Display for NeedsLogin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("抖音搜索需要先登录抖音")
    }
}

impl std::error::Error for NeedsLogin {}

/// Search is checked against the browser that logged in: its requests
/// claim the same browser as the login page (Chrome 131 on Windows), or
/// Douyin answers with a captcha and no results.
pub const SEARCH_UA: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

fn signed_url_as(base: &str, params: &[(&str, String)], ua: &str) -> Result<String> {
    let mut pairs: Vec<(String, String)> = params.iter().map(|(k, v)| (k.to_string(), v.clone())).collect();
    pairs.push(("msToken".into(), random_token(107)));
    let query = url::form_urlencoded::Serializer::new(String::new()).extend_pairs(&pairs).finish();
    let ab = super::douyin_sign::a_bogus(&query, ua);
    let ab = url::form_urlencoded::byte_serialize(ab.as_bytes()).collect::<String>();
    Ok(format!("{base}?{query}&a_bogus={ab}"))
}

/// The danmaku socket's `signature` (X-Bogus of an md5 stub).
fn socket_signature(room_id: &str, unique_id: &str) -> Result<String> {
    let stub = format!(
        "live_id=1,aid=6383,version_code=180800,webcast_sdk_version=1.3.0,room_id={room_id},sub_room_id=,sub_channel_id=,did_rule=3,user_unique_id={unique_id},device_platform=web,device_type=,ac=,identity=audience"
    );
    let md5 = format!("{:x}", Md5::digest(stub.as_bytes()));
    run_js(webmssdk_js(), 32, |ctx| {
        let f: Function = ctx.globals().get("getMSSDKSignature")?;
        // The original retries until the signature is URL-safe.
        for _ in 0..8 {
            let s: String = f.call((md5.as_str(), UA)).map_err(|e| anyhow::anyhow!("{e}"))?;
            if !s.contains('-') && !s.contains('=') {
                return Ok(s);
            }
        }
        bail!("签名格式异常")
    })
    .context("抖音弹幕签名失败")
}

// ---------------------------------------------------------------- http

fn get(url: &str, referer: &str, cookie: &str) -> reqwest::RequestBuilder {
    client()
        .get(url)
        .header("Authority", "live.douyin.com")
        .header("Referer", referer)
        .header("User-Agent", UA)
        .header("Cookie", cookie)
}

fn check(v: &Value) -> Result<()> {
    if v.i64_of("status_code") == 444 {
        bail!("抖音访问受限（444），请稍后再试");
    }
    Ok(())
}

fn first_url(v: &Value) -> String {
    v["url_list"][0].as_str().unwrap_or_default().to_string()
}

fn parse_online(v: &Value) -> i64 {
    match v {
        Value::Number(n) => n.as_i64().unwrap_or(0),
        Value::String(s) => s.trim().parse().unwrap_or(0),
        _ => 0,
    }
}

fn room_item(item: &Value) -> LiveRoomItem {
    let room = &item["room"];
    LiveRoomItem {
        room_id: item.str_of("web_rid"),
        area: room["partition_road_map"]["partition"].str_of("title"),
        title: room.str_of("title"),
        cover: first_url(&room["cover"]),
        user_name: room["owner"].str_of("nickname"),
        avatar: first_url(&room["owner"]["avatar_thumb"]),
        online: parse_online(&room["room_view_stats"]["display_value"]),
    }
}

async fn partition_rooms(partition: &str, kind: &str, page: u32) -> Result<PageResult<LiveRoomItem>> {
    let offset = (page.max(1) as usize - 1) * PAGE;
    let params = [
        ("aid", "6383".to_string()),
        ("app_name", "douyin_web".into()),
        ("live_id", "1".into()),
        ("device_platform", "web".into()),
        ("language", "zh-CN".into()),
        ("enter_from", "link_share".into()),
        ("cookie_enabled", "true".into()),
        ("screen_width", "1980".into()),
        ("screen_height", "1080".into()),
        ("browser_language", "zh-CN".into()),
        ("browser_platform", "Win32".into()),
        ("browser_name", "Edge".into()),
        ("browser_version", "125.0.0.0".into()),
        ("browser_online", "true".into()),
        ("count", PAGE.to_string()),
        ("offset", offset.to_string()),
        ("partition", partition.to_string()),
        ("partition_type", kind.to_string()),
        ("req_from", "2".into()),
    ];
    let url = tokio::task::spawn_blocking(move || {
        signed_url("https://live.douyin.com/webcast/web/partition/detail/room/v2/", &params)
    })
    .await??;
    let v = http::get_json(get(&url, "https://live.douyin.com", DEFAULT_COOKIE)).await?;
    check(&v)?;
    let rooms = v["data"]["data"].as_array().context("抖音分区接口返回异常，可能触发了访问限制")?;
    let items: Vec<LiveRoomItem> = rooms.iter().map(room_item).filter(|r| !r.room_id.is_empty()).collect();
    Ok(PageResult { has_more: rooms.len() >= PAGE, items })
}

/// Cut `"categoryData":[…]` out of the escaped JSON embedded in the home page.
fn category_json(html: &str) -> Result<Value> {
    let marker = r#"\"categoryData\":"#;
    let start = html.find(marker).context("抖音分类数据解析失败")?;
    let open = start + html[start..].find('[').context("抖音分类数据解析失败")?;
    // Inside the page the JSON is itself a string: its quotes appear as \" and
    // a literal quote or backslash inside a value as \\\" or \\\\.
    let (mut depth, mut in_str) = (0i32, false);
    let mut end = None;
    let bytes = html.as_bytes();
    let mut i = open;
    while i < bytes.len() {
        let c = bytes[i];
        if c == b'\\' {
            match bytes.get(i + 1) {
                Some(b'"') => in_str = !in_str,
                Some(b'\\') => i += 1,
                _ => {}
            }
            i += 2;
            continue;
        }
        if in_str {
            i += 1;
            continue;
        }
        match c {
            b'[' => depth += 1,
            b']' => {
                depth -= 1;
                if depth == 0 {
                    end = Some(i + 1);
                    break;
                }
            }
            _ => {}
        }
        i += 1;
    }
    let raw = &html[open..end.context("抖音分类数据解析失败")?];
    let text = raw.replace(r#"\""#, "\"").replace(r"\/", "/").replace(r"\\", "\\");
    Ok(serde_json::from_str(&text)?)
}

/// First image URL anywhere inside a partition object.
fn partition_pic(v: &Value) -> Option<String> {
    match v {
        Value::String(s) if s.starts_with("http") || s.starts_with("//") => Some(s.clone()),
        Value::Array(a) => a.iter().find_map(partition_pic),
        Value::Object(o) => {
            for key in ["icon", "icons", "cover", "background", "avatar_thumb", "image", "image_url", "url", "url_list", "static_icon"] {
                if let Some(p) = o.get(key).and_then(partition_pic) {
                    return Some(p);
                }
            }
            o.values().find_map(partition_pic)
        }
        _ => None,
    }
}

fn partition_id(p: &Value) -> String {
    format!("{},{}", p.str_of("id_str"), p.str_of("type"))
}

/// Fetch the visitor cookies the page sets (ttwid, __ac_nonce, msToken).
async fn web_cookie(web_rid: &str) -> String {
    let mut cookie = format!("{DEFAULT_COOKIE};");
    let req = client()
        .head(format!("https://live.douyin.com/{web_rid}"))
        .header("User-Agent", UA)
        .header("Referer", format!("https://live.douyin.com/{web_rid}"))
        .header("Cookie", DEFAULT_COOKIE)
        .timeout(Duration::from_secs(5));
    if let Ok(resp) = req.send().await {
        for v in resp.headers().get_all("set-cookie") {
            let Ok(v) = v.to_str() else { continue };
            let pair = v.split(';').next().unwrap_or_default();
            if ["ttwid", "__ac_nonce", "msToken"].iter().any(|k| pair.starts_with(k)) {
                cookie.push_str(pair);
                cookie.push(';');
            }
        }
    }
    cookie
}

/// Room data from the web "enter" API (`data` object holding `data[]` and `user`).
async fn enter_room(web_rid: &str) -> Result<Value> {
    let params = [
        ("aid", "6383".to_string()),
        ("app_name", "douyin_web".into()),
        ("live_id", "1".into()),
        ("device_platform", "web".into()),
        ("language", "zh-CN".into()),
        ("browser_language", "zh-CN".into()),
        ("browser_platform", "Win32".into()),
        ("browser_name", "Chrome".into()),
        ("browser_version", "125.0.0.0".into()),
        ("web_rid", web_rid.to_string()),
    ];
    let url = tokio::task::spawn_blocking(move || {
        signed_url("https://live.douyin.com/webcast/room/web/enter/", &params)
    })
    .await??;
    let referer = format!("https://live.douyin.com/{web_rid}");
    let mut v = http::get_json(get(&url, &referer, &enter_cookie())).await?;
    check(&v)?;
    let mut data = v["data"].take();
    ensure!(data.is_object(), "抖音直播间数据为空，请稍后再试");
    let empty = data["data"].as_array().map(|a| a.is_empty()).unwrap_or(true);
    if empty {
        // Login wall: the web API hides the room, the mobile reflow API doesn't.
        let sec_uid = data["user"].str_of("sec_uid");
        ensure!(!sec_uid.is_empty(), "没有找到这个抖音直播间，房间号可能有误");
        data["data"] = json!([reflow_room(&sec_uid).await?]);
    }
    Ok(data)
}

async fn reflow_room(sec_uid: &str) -> Result<Value> {
    let req = client()
        .get("https://webcast.amemv.com/webcast/room/reflow/info/")
        .query(&[
            ("app_id", "1128"),
            ("live_id", "1"),
            ("verifyFp", ""),
            ("room_id", "2"),
            ("type_id", "0"),
            ("sec_user_id", sec_uid),
        ])
        .header("Authority", "webcast.amemv.com")
        .header("Referer", "https://webcast.amemv.com/")
        .header("User-Agent", UA);
    let mut v = http::get_json(req).await?;
    let room = v["data"]["room"].take();
    ensure!(room.as_object().map(|o| !o.is_empty()).unwrap_or(false), "抖音房间数据为空，可能主播未开播");
    Ok(room)
}

fn room_status(room: &Value) -> i64 {
    ["status", "live_status", "room_status"]
        .iter()
        .map(|k| room.i64_of(k))
        .find(|&s| s != 0)
        .unwrap_or(0)
}

// ---------------------------------------------------------------- danmaku

/// Arguments computed while loading the room, so connecting is instant.
#[derive(serde::Serialize, serde::Deserialize)]
struct DanmakuArgs {
    url: String,
    cookie: String,
    web_rid: String,
}

fn socket_url(room_id: &str, unique_id: &str, signature: &str) -> String {
    let ts = http::now_ms();
    let browser_version = UA.trim_start_matches("Mozilla/");
    let pairs = [
        ("app_name", "douyin_web".to_string()),
        ("version_code", "180800".into()),
        ("webcast_sdk_version", "1.3.0".into()),
        ("update_version_code", "1.3.0".into()),
        ("compress", "gzip".into()),
        ("resp_content_type", "protobuf".into()),
        ("cursor", format!("h-1_t-{ts}_r-1_d-1_u-1")),
        ("host", "https://live.douyin.com".into()),
        ("aid", "6383".into()),
        ("live_id", "1".into()),
        ("did_rule", "3".into()),
        ("debug", "false".into()),
        ("maxCacheMessageNumber", "20".into()),
        ("endpoint", "live_pc".into()),
        ("support_wrds", "1".into()),
        ("im_path", "/webcast/im/fetch/".into()),
        ("user_unique_id", unique_id.into()),
        ("device_platform", "web".into()),
        ("cookie_enabled", "true".into()),
        ("screen_width", "1920".into()),
        ("screen_height", "1080".into()),
        ("browser_language", "zh-CN".into()),
        ("browser_platform", "Win32".into()),
        ("browser_name", "Mozilla".into()),
        ("browser_version", browser_version.into()),
        ("browser_online", "true".into()),
        ("tz_name", "Asia/Shanghai".into()),
        ("identity", "audience".into()),
        ("room_id", room_id.into()),
        ("heartbeatDuration", "0".into()),
        ("signature", signature.into()),
    ];
    let query = url::form_urlencoded::Serializer::new(String::new()).extend_pairs(&pairs).finish();
    format!("{WS_URL}?{query}")
}

fn gunzip(b: &[u8]) -> Option<Vec<u8>> {
    if b.len() < 2 || b[0] != 0x1F || b[1] != 0x8B {
        return Some(b.to_vec());
    }
    let mut out = Vec::new();
    GzDecoder::new(b).read_to_end(&mut out).ok()?;
    Some(out)
}

/// PushFrame → (log id, decompressed Response bytes).
fn open_frame(buf: &[u8]) -> Option<(u64, Vec<u8>)> {
    let mut log_id = 0;
    let mut payload: &[u8] = &[];
    for (f, v) in Reader::new(buf) {
        match f {
            2 => log_id = v.u64(),
            8 => payload = v.bytes(),
            _ => {}
        }
    }
    if payload.is_empty() {
        return None;
    }
    Some((log_id, gunzip(payload)?))
}

/// Recently seen message ids: the server re-sends some messages.
#[derive(Default)]
struct Seen {
    ids: std::collections::VecDeque<u64>,
}

impl Seen {
    fn first_time(&mut self, id: u64) -> bool {
        if id == 0 {
            return true;
        }
        if self.ids.contains(&id) {
            return false;
        }
        if self.ids.len() >= 512 {
            self.ids.pop_front();
        }
        self.ids.push_back(id);
        true
    }
}

fn decode_danmaku(buf: &[u8], seen: &std::sync::Mutex<Seen>) -> Vec<LiveMessage> {
    let Some((_, resp)) = open_frame(buf) else { return vec![] };
    let mut out = Vec::new();
    for (f, v) in Reader::new(&resp) {
        if f != 1 {
            continue;
        }
        let msg = v.bytes();
        let id = proto::find(msg, 3).map(|i| i.u64()).unwrap_or(0);
        if !seen.lock().map(|mut s| s.first_time(id)).unwrap_or(true) {
            continue;
        }
        let method = proto::find(msg, 1).map(|m| m.str()).unwrap_or_default();
        let payload = proto::find(msg, 2).map(|p| p.bytes()).unwrap_or_default();
        match method.as_str() {
            "WebcastChatMessage" => {
                let user = proto::find(payload, 2).map(|u| u.bytes()).unwrap_or_default();
                let name = proto::find(user, 3).map(|n| n.str()).unwrap_or_default();
                let text = proto::find(payload, 3).map(|t| t.str()).unwrap_or_default();
                if !text.trim().is_empty() {
                    out.push(LiveMessage::Chat { user_name: name, message: text, color: Rgb::WHITE });
                }
            }
            "WebcastRoomUserSeqMessage" => {
                if let Some(total) = proto::find(payload, 3) {
                    out.push(LiveMessage::Online(total.u64() as i64));
                }
            }
            _ => {}
        }
    }
    out
}

/// Acknowledge frames the server asks us to (otherwise it stops pushing).
fn danmaku_replies(buf: &[u8]) -> Vec<Frame> {
    let Some((log_id, resp)) = open_frame(buf) else { return vec![] };
    let need_ack = proto::find(&resp, 9).map(|v| v.u64() != 0).unwrap_or(false);
    if !need_ack {
        return vec![];
    }
    let ext = proto::find(&resp, 5).map(|v| v.bytes().to_vec()).unwrap_or_default();
    let mut w = Writer::default();
    w.u64(2, log_id).str(7, "ack").bytes(8, &ext);
    vec![Frame::Binary(w.0)]
}

fn heartbeat_frame() -> Vec<u8> {
    let mut w = Writer::default();
    w.str(7, "hb");
    w.0
}

// ---------------------------------------------------------------- site

/// A search on www.douyin.com, as its web page asks: live rooms
/// (aweme_live) or users (aweme_user_web). Needs a login.
/// The query the web page sends with its API calls, then `extra`.
fn web_params<'a>(extra: &[(&'a str, &str)]) -> Vec<(&'a str, String)> {
    let base = [
        ("device_platform", "webapp"),
        ("aid", "6383"),
        ("channel", "channel_pc_web"),
        ("pc_client_type", "1"),
        ("version_code", "170400"),
        ("version_name", "17.4.0"),
        ("cookie_enabled", "true"),
        ("screen_width", "1920"),
        ("screen_height", "1080"),
        ("browser_language", "zh-CN"),
        ("browser_platform", "Win32"),
        ("browser_name", "Chrome"),
        ("browser_version", "131.0.0.0"),
        ("browser_online", "true"),
        ("engine_name", "Blink"),
        ("engine_version", "131.0.0.0"),
        ("os_name", "Windows"),
        ("os_version", "10"),
        ("cpu_core_num", "12"),
        ("device_memory", "8"),
        ("platform", "PC"),
        ("downlink", "10"),
        ("effective_type", "4g"),
        ("round_trip_time", "100"),
    ];
    base.iter().chain(extra).map(|(k, v)| (*k, v.to_string())).collect()
}

/// The logged-in user's own profile, as the web page asks for it. With
/// no valid login the reply has no user.
pub async fn profile_self(cookie: &str) -> Result<Value> {
    let params = web_params(&[("publish_video_strategy_type", "2"), ("source", "channel_pc_web")]);
    let req = client()
        .get(signed_url_as("https://www.douyin.com/aweme/v1/web/user/profile/self/", &params, SEARCH_UA)?)
        .header("Accept", "application/json, text/plain, */*")
        .header("Cookie", cookie)
        .header("Referer", "https://www.douyin.com/user/self")
        .header("User-Agent", SEARCH_UA);
    let text = http::get_text(req).await?;
    ensure!(!text.is_empty() && text != "blocked", "抖音暂时不让查询，请稍后再试");
    Ok(serde_json::from_str(&text)?)
}

async fn search(keyword: &str, page: u32, channel: &str, kind: &str) -> Result<Value> {
    let path = if kind == "live" { "live" } else { "discover" };
    let offset = ((page.max(1) - 1) * 10).to_string();
    // Signed like the web page. When Douyin wants a captcha solved first
    // it answers with no results and search_nil_type verify_check.
    let params = web_params(&[
        ("search_channel", channel),
        ("keyword", keyword),
        ("search_source", "switch_tab"),
        ("query_correct_type", "1"),
        ("is_filter_search", "0"),
        ("from_group_id", ""),
        ("offset", &offset),
        ("count", "10"),
    ]);
    let req = client()
        .get(signed_url_as(&format!("https://www.douyin.com/aweme/v1/web/{path}/search/"), &params, SEARCH_UA)?)
        .header("Authority", "www.douyin.com")
        .header("Accept", "application/json, text/plain, */*")
        .header("Cookie", {
            let c = user_cookie();
            if c.trim().is_empty() { web_cookie("").await } else { c }
        })
        .header("Referer", format!("https://www.douyin.com/search/{}?type={kind}", urlencoding::encode(keyword)))
        .header("User-Agent", SEARCH_UA);
    let text = http::get_text(req).await?;
    ensure!(!text.is_empty() && text != "blocked", "抖音搜索被限制，请稍后再试");
    let v: Value = serde_json::from_str(&text)?;
    if v["search_nil_info"].str_of("search_nil_type") == "verify_check" {
        return Err(NeedsVerify.into());
    }
    if v.i64_of("status_code") == 2483 {
        if user_cookie().trim().is_empty() {
            return Err(NeedsLogin.into());
        }
        bail!("抖音登录已失效，请重新登录");
    }
    Ok(v)
}

/// A search result for a live streamer: its room id, still to be turned
/// into the web room number.
const LIVE_ROOM: &str = "room:";

/// The web room number (web_rid) of a live room.
async fn web_rid_of(room_id: &str) -> Result<String> {
    let req = client()
        .get("https://webcast.amemv.com/webcast/room/reflow/info/")
        .query(&[("type_id", "0"), ("live_id", "1"), ("room_id", room_id), ("app_id", "1128")])
        .header("User-Agent", UA);
    let v: Value = serde_json::from_str(&http::get_text(req).await?)?;
    let rid = v["data"]["room"]["owner"].str_of("web_rid");
    ensure!(!rid.is_empty(), "主播已经下播了");
    Ok(rid)
}

#[async_trait]
impl LiveSite for Douyin {
    fn id(&self) -> &'static str {
        "douyin"
    }

    fn set_account(&self, cookie: &str, _uid: i64) {
        *USER_COOKIE.write().unwrap() = cookie.trim().to_string();
    }
    fn name(&self) -> &'static str {
        "抖音直播"
    }

    async fn categories(&self) -> Result<Vec<LiveCategory>> {
        let html = http::get_text(get("https://live.douyin.com/", "https://live.douyin.com", DEFAULT_COOKIE)).await?;
        let data = category_json(&html)?;
        let mut out = Vec::new();
        for item in data.as_array().into_iter().flatten() {
            let p = &item["partition"];
            let id = partition_id(p);
            let name = p.str_of("title");
            let mut children = vec![LiveSubCategory {
                id: id.clone(),
                name: format!("全部{name}"),
                parent_id: id.clone(),
                pic: partition_pic(p),
            }];
            for sub in item["sub_partition"].as_array().into_iter().flatten() {
                let sp = &sub["partition"];
                children.push(LiveSubCategory {
                    id: partition_id(sp),
                    name: sp.str_of("title"),
                    parent_id: id.clone(),
                    pic: partition_pic(sp),
                });
            }
            out.push(LiveCategory { id, name, children });
        }
        ensure!(!out.is_empty(), "抖音分类数据为空");
        Ok(out)
    }

    async fn category_rooms(&self, category: &LiveSubCategory, page: u32) -> Result<PageResult<LiveRoomItem>> {
        let (id, kind) = category.id.split_once(',').context("无效的抖音分区")?;
        partition_rooms(id, kind, page).await
    }

    async fn recommend_rooms(&self, page: u32) -> Result<PageResult<LiveRoomItem>> {
        partition_rooms("720", "1", page).await
    }

    async fn search_rooms(&self, keyword: &str, page: u32) -> Result<PageResult<LiveRoomItem>> {
        let v = search(keyword, page, "aweme_live", "live").await?;
        let mut items = Vec::new();
        for item in v["data"].as_array().into_iter().flatten() {
            let Some(raw) = item["lives"]["rawdata"].as_str() else { continue };
            let Ok(d) = serde_json::from_str::<Value>(raw) else { continue };
            items.push(LiveRoomItem {
                room_id: d["owner"].str_of("web_rid"),
                area: String::new(),
                title: d.str_of("title"),
                cover: first_url(&d["cover"]),
                user_name: d["owner"].str_of("nickname"),
                avatar: first_url(&d["owner"]["avatar_thumb"]),
                online: d["stats"].i64_of("total_user"),
            });
        }
        Ok(PageResult { has_more: items.len() >= 10, items })
    }

    /// Douyin's user search: streamers turn up whether or not they are live.
    async fn search_anchors(&self, keyword: &str, page: u32) -> Result<PageResult<LiveAnchorItem>> {
        let v = search(keyword, page, "aweme_user_web", "user").await?;
        let items: Vec<LiveAnchorItem> = v["user_list"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|u| &u["user_info"])
            .map(|u| {
                // Only a live streamer has a room to go to; its number is
                // looked up on the way in (room_detail).
                let room = u.str_of("room_id_str");
                let live = !room.is_empty() && room != "0";
                LiveAnchorItem {
                    room_id: if live { format!("{LIVE_ROOM}{room}") } else { String::new() },
                    user_name: u.str_of("nickname"),
                    avatar: first_url(&u["avatar_thumb"]),
                    live_status: live,
                }
            })
            .collect();
        Ok(PageResult { has_more: v.i64_of("has_more") == 1 && !items.is_empty(), items })
    }

    async fn room_detail(&self, room_id: &str) -> Result<LiveRoomDetail> {
        let web_rid = match room_id.trim().strip_prefix(LIVE_ROOM) {
            Some(id) => web_rid_of(id).await?,
            None => room_id.trim().to_string(),
        };
        ensure!(web_rid.len() <= 16, "请使用抖音直播间网址里的房间号");
        let data = enter_room(&web_rid).await?;
        let room = &data["data"][0];
        let live = room_status(room) == 2;
        let owner = if live || data["user"].is_null() { &room["owner"] } else { &data["user"] };
        let real_room_id = room.str_of("id_str");

        let danmaku_data = if live && !real_room_id.is_empty() {
            let cookie = web_cookie(&web_rid).await;
            let unique_id = random_digits(12);
            let rid = real_room_id.clone();
            let uid = unique_id.clone();
            let signature = tokio::task::spawn_blocking(move || socket_signature(&rid, &uid)).await??;
            let args = DanmakuArgs { url: socket_url(&real_room_id, &unique_id, &signature), cookie, web_rid: web_rid.clone() };
            serde_json::to_value(args)?
        } else {
            Value::Null
        };

        let category = {
            let partition = &room["partition_road_map"]["partition"];
            let name = partition.str_of("title");
            if name.is_empty() {
                None
            } else {
                Some((partition_id(partition), name))
            }
        };
        Ok(LiveRoomDetail {
            room_id: web_rid.clone(),
            title: room.str_of("title"),
            cover: if live { first_url(&room["cover"]) } else { String::new() },
            user_name: owner.str_of("nickname"),
            user_avatar: first_url(&owner["avatar_thumb"]),
            online: if live { parse_online(&room["room_view_stats"]["display_value"]) } else { 0 },
            introduction: owner.str_of("signature"),
            notice: String::new(),
            status: live,
            url: format!("https://live.douyin.com/{web_rid}"),
            category_id: category.as_ref().map(|c| c.0.clone()),
            category_name: category.map(|c| c.1),
            category_parent_id: None,
            category_parent_name: None,
            category_pic: None,
            data: if live { room["stream_url"].clone() } else { Value::Null },
            danmaku_data,
        })
    }

    async fn live_status(&self, room_id: &str) -> Result<bool> {
        let data = enter_room(room_id.trim()).await?;
        Ok(room_status(&data["data"][0]) == 2)
    }

    async fn play_qualities(&self, detail: &LiveRoomDetail) -> Result<Vec<LivePlayQuality>> {
        let pull = &detail.data["live_core_sdk_data"]["pull_data"];
        let list = pull["options"]["qualities"].as_array().cloned().unwrap_or_default();
        let stream_data = pull["stream_data"].as_str().unwrap_or_default();
        let mut out: Vec<(i64, String, Vec<String>)> = Vec::new();
        if stream_data.starts_with('{') {
            let data: Value = serde_json::from_str(stream_data).unwrap_or_default();
            for q in &list {
                let main = &data["data"][q.str_of("sdk_key")]["main"];
                let urls: Vec<String> =
                    ["flv", "hls"].iter().map(|k| main.str_of(k)).filter(|u| !u.is_empty()).collect();
                if !urls.is_empty() {
                    out.push((q.i64_of("level"), q.str_of("name"), urls));
                }
            }
        } else {
            let values = |key: &str| -> Vec<String> {
                detail.data[key]
                    .as_object()
                    .map(|o| o.values().filter_map(|v| v.as_str().map(String::from)).collect())
                    .unwrap_or_default()
            };
            let (flv, hls) = (values("flv_pull_url"), values("hls_pull_url_map"));
            for q in &list {
                let level = q.i64_of("level");
                let pick = |l: &Vec<String>| {
                    let i = l.len() as i64 - level;
                    (i >= 0 && (i as usize) < l.len()).then(|| l[i as usize].clone())
                };
                let urls: Vec<String> = [pick(&flv), pick(&hls)].into_iter().flatten().collect();
                if !urls.is_empty() {
                    out.push((level, q.str_of("name"), urls));
                }
            }
        }
        // Drop "inflated" tiers that point at the same stream as a lower one.
        out.sort_by_key(|q| q.0);
        let mut seen = std::collections::HashSet::new();
        out.retain(|q| match q.2.first().and_then(|u| stream_tier(u)) {
            Some(t) => seen.insert(t),
            None => true,
        });
        out.sort_by_key(|q| std::cmp::Reverse(q.0));
        Ok(out
            .into_iter()
            .map(|(_, name, urls)| LivePlayQuality { quality: name, data: json!(urls) })
            .collect())
    }

    async fn play_urls(&self, _detail: &LiveRoomDetail, quality: &LivePlayQuality) -> Result<LivePlayUrl> {
        let urls: Vec<String> = serde_json::from_value(quality.data.clone()).unwrap_or_default();
        ensure!(!urls.is_empty(), "没有可用的播放地址");
        let mut headers = std::collections::HashMap::new();
        headers.insert("User-Agent".to_string(), UA.to_string());
        headers.insert("Referer".to_string(), "https://live.douyin.com".to_string());
        Ok(LivePlayUrl { urls, headers, ..Default::default() })
    }

    fn danmaku(&self, detail: &LiveRoomDetail) -> Result<DanmakuSession> {
        let args: DanmakuArgs =
            serde_json::from_value(detail.danmaku_data.clone()).context("这个直播间暂时没有弹幕")?;
        Ok(danmaku::spawn(WsSpec {
            url: args.url,
            headers: vec![
                ("User-Agent".into(), UA.into()),
                ("Cookie".into(), args.cookie),
                ("Origin".into(), "https://live.douyin.com".into()),
                ("Referer".into(), format!("https://live.douyin.com/{}", args.web_rid)),
            ],
            join: vec![Frame::Binary(heartbeat_frame())],
            heartbeat: Some((Duration::from_secs(10), Frame::Binary(heartbeat_frame()))),
            decode: {
                let seen = std::sync::Mutex::new(Seen::default());
                Box::new(move |b| decode_danmaku(b, &seen))
            },
            replies: Some(Box::new(danmaku_replies)),
        }))
    }
}

/// Which stream tier a URL really serves (`unique_id=…_hd` → `hd`, else the path).
fn stream_tier(url: &str) -> Option<String> {
    let u = url::Url::parse(url).ok()?;
    if let Some((_, id)) = u.query_pairs().find(|(k, _)| k == "unique_id") {
        if let Some((_, tier)) = id.rsplit_once('_') {
            if !tier.is_empty() {
                return Some(tier.to_string());
            }
        }
    }
    Some(u.path().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bogus_signs() {
        let s = super::super::douyin_sign::a_bogus("aid=6383&live_id=1", UA);
        assert!(s.len() > 100, "{s}");
    }

    #[test]
    fn socket_signature_signs() {
        let s = socket_signature("7376429659866598196", "123456789012").unwrap();
        assert!(!s.is_empty() && !s.contains('-'), "{s}");
    }

    #[test]
    fn category_json_unescapes() {
        let html = r#"xx \"categoryData\":[{\"partition\":{\"id_str\":\"1\",\"type\":1,\"title\":\"A]\"}}] yy"#;
        let v = category_json(html).unwrap();
        assert_eq!(v[0]["partition"]["title"], "A]");
    }

    #[test]
    fn ack_round_trip() {
        let mut resp = Writer::default();
        resp.str(5, "ext").u64(9, 1);
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        std::io::Write::write_all(&mut gz, &resp.0).unwrap();
        let mut frame = Writer::default();
        frame.u64(2, 42).str(7, "msg").bytes(8, &gz.finish().unwrap());
        let replies = danmaku_replies(&frame.0);
        assert_eq!(replies.len(), 1);
        let Frame::Binary(b) = &replies[0] else { panic!() };
        assert_eq!(proto::find(b, 2).unwrap().u64(), 42);
        assert_eq!(proto::find(b, 8).unwrap().str(), "ext");
    }
}
