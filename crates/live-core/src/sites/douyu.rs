//! 斗鱼直播. Ported from simple_live_core/lib/src/douyu_site.dart.

use std::sync::{LazyLock, RwLock};
use std::time::{Duration, Instant};

use anyhow::{bail, ensure, Context, Result};
use async_trait::async_trait;
use md5::{Digest, Md5};
use rand::Rng;
use rquickjs::{context::EvalOptions, Context as JsContext, Function, Object, Runtime};
use serde_json::{json, Value};

use crate::danmaku::{self, DanmakuSession, Frame, WsSpec};
use crate::http::{self, client, now_ms, JsonExt};
use crate::model::*;
use crate::site::LiveSite;

const BASE: &str = "https://www.douyu.com";
const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0.0.0 Safari/537.36";
const SEARCH_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/114.0.0.0 Safari/537.36 Edg/114.0.1823.51";
const ROOM_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/114.0.0.0 Safari/537.36 Edg/114.0.1823.43";

// Keep anonymous requests and signatures on the same device for the process lifetime.
static DEVICE_ID: LazyLock<String> = LazyLock::new(|| hex::encode(rand::random::<[u8; 16]>()));

pub struct Douyu {
    did: &'static str,
    /// Logged-in cookie, possibly carrying LTP0 + dy_did for renewal.
    cookie: RwLock<String>,
    renewing: tokio::sync::Mutex<()>,
}

impl Default for Douyu {
    fn default() -> Self {
        Self::new()
    }
}

impl Douyu {
    pub fn new() -> Self {
        Self { did: &DEVICE_ID, cookie: RwLock::default(), renewing: tokio::sync::Mutex::new(()) }
    }

    fn cookie(&self) -> String {
        self.cookie.read().unwrap().clone()
    }

    /// Signing device id: the account's acf_did when logged in, so the
    /// signature and the cookie belong to the same device.
    fn device_did(&self) -> String {
        let c = self.cookie();
        let did = login::cookie_value(&c, "acf_did");
        if did.is_empty() { self.did.to_string() } else { did }
    }

    /// The request cookie: the account cookie without its renewal token, plus
    /// the device ids when they are missing.
    fn cookie_header(&self) -> String {
        let c = self.cookie();
        let did = self.device_did();
        let mut parts: Vec<String> = c
            .split(';')
            .map(str::trim)
            .filter(|p| !p.is_empty() && !p.to_ascii_lowercase().starts_with("ltp0="))
            .map(String::from)
            .collect();
        for k in ["dy_did", "acf_did"] {
            if login::cookie_value(&c, k).is_empty() {
                parts.push(format!("{k}={did}"));
            }
        }
        parts.join("; ")
    }

    /// Play cookies last about 7 days; trade the renewal token for a new one.
    async fn ensure_fresh_cookie(&self) {
        let c = self.cookie();
        if c.trim().is_empty() || !login::is_cookie_expired(&c) {
            return;
        }
        let (ltp0, did) = (login::cookie_value(&c, "LTP0"), login::cookie_value(&c, "dy_did"));
        if ltp0.is_empty() || did.is_empty() {
            return;
        }
        let _guard = self.renewing.lock().await;
        if self.cookie() != c {
            return; // renewed meanwhile
        }
        match login::refresh_play_cookie(&did, &ltp0).await {
            Ok(fresh) => *self.cookie.write().unwrap() = login::with_renewal(&fresh, &did, &ltp0),
            Err(e) => tracing::debug!("douyu cookie renewal: {e}"),
        }
    }

    fn headers(
        &self,
        req: reqwest::RequestBuilder,
        ua: &str,
        path: &str,
    ) -> reqwest::RequestBuilder {
        req.header("Referer", format!("{BASE}/{path}"))
            .header("User-Agent", ua)
            .header("Cookie", self.cookie_header())
    }

    async fn live_list(&self, path: &str, page: u32) -> Result<PageResult<LiveRoomItem>> {
        let v = http::get_json(client().get(format!("{BASE}/{path}/{page}"))).await?;
        let data = &v["data"];
        let items = data["rl"]
            .as_array()
            .context("斗鱼房间列表无效")?
            .iter()
            .filter(|item| item.i64_of("type") == 1)
            .map(|item| LiveRoomItem {
                room_id: item.str_of("rid"),
                area: item.str_of("c2name"),
                title: unescape(&item.str_of("rn")),
                cover: item.str_of("rs16"),
                user_name: item.str_of("nn"),
                avatar: douyu_avatar(&item.str_of("av")),
                online: item.i64_of("ol"),
            })
            .collect();
        Ok(PageResult {
            has_more: i64::from(page) < data.i64_of("pgcnt"),
            items,
        })
    }

    async fn search(&self, keyword: &str, page: u32, anchors: bool) -> Result<Value> {
        let endpoint = if anchors { "searchUser" } else { "searchShow" };
        let mut req = client()
            .get(format!("{BASE}/japi/search/api/{endpoint}"))
            .query(&[
                ("kw", keyword),
                ("page", &page.to_string()),
                ("pageSize", "20"),
            ]);
        if anchors {
            req = req.query(&[("filterType", "1")]);
        }
        let v = http::get_json(self.headers(req, SEARCH_UA, "search/")).await?;
        response_data(v, "搜索")
    }

    async fn room_info(&self, room_id: &str) -> Result<Value> {
        let req = client()
            .get(format!("{BASE}/betard/{room_id}"))
            .header("Referer", format!("{BASE}/{room_id}"))
            .header("User-Agent", ROOM_UA);
        let mut v = http::get_json(req).await?;
        if let Some(s) = v.as_str() {
            v = serde_json::from_str(s)?;
        }
        ensure!(
            !v["room"]["room_id"].is_null(),
            "斗鱼房间数据结构变更或房间不存在，请稍后重试"
        );
        Ok(v["room"].take())
    }

    async fn play_args(&self, room_id: &str) -> Result<String> {
        self.ensure_fresh_cookie().await;
        let req = client()
            .get(format!("{BASE}/swf_api/homeH5Enc"))
            .query(&[("rids", room_id)]);
        let mut v = http::get_json(self.headers(req, UA, room_id)).await?;
        let Some(Value::String(script)) = v
            .get_mut("data")
            .and_then(|data| data.get_mut(format!("room{room_id}")))
            .map(Value::take)
        else {
            bail!("斗鱼未返回播放签名脚本");
        };
        let rid = room_id.to_owned();
        let did = self.device_did();
        tokio::task::spawn_blocking(move || sign(&script, &rid, &did, now_ms())).await?
    }

    // Playback arguments expire while a room is open. Only reuse the initial
    // ones if the fresh script cannot be fetched or executed.
    async fn fresh_args(&self, detail: &LiveRoomDetail) -> Result<String> {
        match self.play_args(&detail.room_id).await {
            Ok(args) => Ok(args),
            Err(e) => match detail.data.as_str().filter(|s| !s.is_empty()) {
                Some(args) => {
                    tracing::debug!("douyu signature refresh: {e}");
                    Ok(args.to_owned())
                }
                None => Err(e).context("斗鱼播放签名刷新失败"),
            },
        }
    }

    async fn h5_play(&self, room_id: &str, body: String, qualities: bool) -> Result<Value> {
        let req = client()
            .post(format!("{BASE}/lapi/live/getH5Play/{room_id}"))
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body(body);
        let (path, action) = if qualities {
            ("", "播放质量")
        } else {
            (room_id, "播放地址")
        };
        let v = http::get_json(self.headers(req, UA, path)).await?;
        response_data(v, action)
    }
}

fn response_data(mut v: Value, action: &str) -> Result<Value> {
    let code = v.str_of("error");
    if !code.is_empty() && code != "0" {
        bail!(
            "斗鱼{action}请求失败：{}",
            v["msg"].as_str().unwrap_or(&code)
        );
    }
    ensure!(v["data"].is_object(), "斗鱼返回了无效的{action}数据");
    Ok(v["data"].take())
}

fn sign(script: &str, rid: &str, did: &str, ms: i64) -> Result<String> {
    let rt = Runtime::new()?;
    rt.set_memory_limit(4 * 1024 * 1024);
    rt.set_max_stack_size(64 * 1024);
    let start = Instant::now();
    rt.set_interrupt_handler(Some(Box::new(move || {
        start.elapsed() > Duration::from_secs(2)
    })));
    let context = JsContext::full(&rt)?;
    context.with(|ctx| {
        // The server script uses CryptoJS.MD5(text).toString() for its hex digest.
        let crypto = Object::new(ctx.clone())?;
        let md5 = Function::new(ctx.clone(), |text: String| {
            format!("{:x}", Md5::digest(text.as_bytes()))
        })?;
        crypto.set("MD5", md5)?;
        ctx.globals().set("CryptoJS", crypto)?;
        let mut options = EvalOptions::default();
        options.strict = false;
        ctx.eval_with_options::<(), _>(script, options)
            .context("斗鱼签名脚本加载失败")?;
        let signer: Function = ctx.globals().get("ub98484234")?;
        let seconds = ((ms + 500) / 1000).to_string();
        let args: String = signer
            .call((rid, did, seconds))
            .context("斗鱼播放签名失败")?;
        ensure!(!args.is_empty(), "斗鱼播放签名为空");
        Ok(args)
    })
}

fn parse_hot(hot: &str) -> i64 {
    let scale = if hot.contains('万') { 10000.0 } else { 1.0 };
    hot.replace('万', "")
        .trim()
        .parse::<f64>()
        .ok()
        .map(|n| n * scale)
        .filter(|n| n.is_finite())
        .map(|n| n.round() as i64)
        .unwrap_or(-999)
}

fn is_live(room: &Value) -> bool {
    room.i64_of("show_status") == 1 && room.i64_of("videoLoop") != 1
}

fn first(values: &[&Value], id: bool) -> Option<String> {
    values.iter().find_map(|v| {
        let s = match v {
            Value::String(s) => s.trim().to_string(),
            Value::Number(n) => n.to_string(),
            _ => return None,
        };
        if s.is_empty() || (id && matches!(s.as_str(), "0" | "-1")) {
            None
        } else {
            Some(s)
        }
    })
}

fn room_detail(room: &Value, h5: &Value, url: String, args: String) -> LiveRoomDetail {
    let category_id = first(
        &[
            &room["cate2Id"],
            &room["cate2_id"],
            &room["cate_id"],
            &h5["cate_id"],
            &room["cid1"],
        ],
        true,
    );
    let category_parent_id = first(
        &[
            &room["cate1Id"],
            &room["cate1_id"],
            &room["cid2"],
            &room["category_id"],
        ],
        true,
    )
    .filter(|id| Some(id) != category_id.as_ref());
    let category_parent_name = category_parent_id.as_ref().and_then(|_| {
        first(
            &[
                &room["cate1Name"],
                &room["cate1_name"],
                &room["parent_cate_name"],
            ],
            false,
        )
    });
    LiveRoomDetail {
        room_id: room.str_of("room_id"),
        title: unescape(&room.str_of("room_name")),
        cover: room.str_of("room_pic"),
        user_name: room.str_of("owner_name"),
        user_avatar: room.str_of("owner_avatar"),
        online: room["room_biz_all"].i64_of("hot"),
        introduction: room.str_of("show_details"),
        notice: String::new(),
        status: is_live(room),
        url,
        category_id,
        category_name: first(
            &[
                &room["cate2Name"],
                &room["second_lvl_name"],
                &h5["game_name"],
                &room["game_name"],
                &room["cate_name"],
            ],
            false,
        ),
        category_parent_id,
        category_parent_name,
        category_pic: first(
            &[
                &room["game_icon_url"],
                &h5["game_icon_url"],
                &room["game_icon"],
                &h5["game_icon"],
            ],
            false,
        ),
        data: Value::String(args),
        danmaku_data: Value::String(room.str_of("room_id")),
    }
}

fn qualities(data: &Value) -> Result<Vec<LivePlayQuality>> {
    let (Some(lines), Some(rates)) = (
        data["cdnsWithName"].as_array(),
        data["multirates"].as_array(),
    ) else {
        bail!("斗鱼返回了无效的播放质量");
    };
    let mut cdns: Vec<_> = lines.iter().map(|line| line.str_of("cdn")).collect();
    cdns.sort_by_key(|cdn| cdn.starts_with("scdn"));
    Ok(rates
        .iter()
        .map(|rate| LivePlayQuality {
            quality: rate.str_of("name"),
            data: json!({ "rate": rate.i64_of("rate"), "cdns": cdns }),
        })
        .collect())
}

fn stream_url(data: &Value) -> Result<String> {
    let (Some(base), Some(live)) = (data["rtmp_url"].as_str(), data["rtmp_live"].as_str()) else {
        bail!("斗鱼返回了无效的播放地址");
    };
    let mut url = format!("{base}/{}", html_escape::decode_html_entities(live));
    if url.contains("expire=300") && url.contains("fcdn=ws") {
        url.push_str("&expire=0");
    }
    Ok(url)
}

fn packet(body: &str) -> Vec<u8> {
    // Both lengths include the second length, type, flags and trailing NUL.
    let len = (body.len() as u32 + 9).to_le_bytes();
    let mut out = Vec::with_capacity(body.len() + 13);
    out.extend_from_slice(&len);
    out.extend_from_slice(&len);
    out.extend_from_slice(&689u16.to_le_bytes());
    out.extend_from_slice(&[0, 0]);
    out.extend_from_slice(body.as_bytes());
    out.push(0);
    out
}

fn chat(body: &str) -> Option<LiveMessage> {
    // Only top-level STT fields are needed. Split before unescaping the text.
    let mut kind = "";
    let mut dms = false;
    let mut name = "";
    let mut text = "";
    let mut col = "";
    for (key, value) in body.split('/').filter_map(|field| field.split_once("@=")) {
        match key {
            "type" => kind = value,
            "dms" => dms = true,
            "nn" => name = value,
            "txt" => text = value,
            "col" => col = value,
            _ => {}
        }
    }
    if kind != "chatmsg" || !dms {
        return None;
    }
    let unescape = |s: &str| s.replace("@S", "/").replace("@A", "@");
    Some(LiveMessage::Chat {
        user_name: unescape(name),
        message: unescape(text),
        color: match col {
            "1" => Rgb(255, 0, 0),
            "2" => Rgb(30, 135, 240),
            "3" => Rgb(122, 200, 75),
            "4" => Rgb(255, 127, 0),
            "5" => Rgb(155, 57, 244),
            "6" => Rgb(255, 105, 180),
            _ => Rgb::WHITE,
        },
    })
}

fn decode_danmaku(mut data: &[u8]) -> Vec<LiveMessage> {
    let mut out = Vec::new();
    while data.len() >= 13 {
        let len = u32::from_le_bytes(data[..4].try_into().unwrap()) as usize;
        if len < 9 || len > data.len() - 4 || data[..4] != data[4..8] {
            break;
        }
        let (frame, rest) = data.split_at(len + 4);
        data = rest;
        if let Some(body) = frame[12..].strip_suffix(&[0]) {
            if let Some(msg) = std::str::from_utf8(body).ok().and_then(chat) {
                out.push(msg);
            }
        }
    }
    out
}

#[async_trait]
impl LiveSite for Douyu {
    fn id(&self) -> &'static str {
        "douyu"
    }

    fn set_account(&self, cookie: &str, _uid: i64) {
        *self.cookie.write().unwrap() = cookie.trim().to_string();
    }
    fn name(&self) -> &'static str {
        "斗鱼直播"
    }

    async fn categories(&self) -> Result<Vec<LiveCategory>> {
        let v = http::get_json(client().get("https://m.douyu.com/api/cate/list")).await?;
        let data = &v["data"];
        let parents = data["cate1Info"].as_array().context("斗鱼分类数据无效")?;
        let subs = data["cate2Info"].as_array().context("斗鱼子分类数据无效")?;
        let mut cats = Vec::new();
        for parent in parents {
            let id = parent.str_of("cate1Id");
            let children = subs
                .iter()
                .filter(|item| item.str_of("cate1Id") == id)
                .map(|item| LiveSubCategory {
                    id: item.str_of("cate2Id"),
                    name: item.str_of("cate2Name"),
                    parent_id: id.clone(),
                    pic: item["icon"].as_str().map(str::to_owned),
                })
                .collect();
            cats.push(LiveCategory {
                id,
                name: parent.str_of("cate1Name"),
                children,
            });
        }
        cats.sort_by_key(|cat| cat.id.parse::<i64>().unwrap_or_default());
        Ok(cats)
    }

    async fn category_rooms(
        &self,
        category: &LiveSubCategory,
        page: u32,
    ) -> Result<PageResult<LiveRoomItem>> {
        self.live_list(
            &format!("gapi/rkc/directory/mixList/2_{}", category.id),
            page,
        )
        .await
    }

    async fn recommend_rooms(&self, page: u32) -> Result<PageResult<LiveRoomItem>> {
        self.live_list("japi/weblist/apinc/allpage/6", page).await
    }

    async fn search_rooms(&self, keyword: &str, page: u32) -> Result<PageResult<LiveRoomItem>> {
        let data = self.search(keyword, page, false).await?;
        let rooms = data["relateShow"]
            .as_array()
            .context("斗鱼搜索房间数据无效")?;
        let items = rooms
            .iter()
            .map(|item| LiveRoomItem {
                room_id: item.str_of("rid"),
                area: item.str_of("cateName"),
                title: unescape(&item.str_of("roomName")),
                cover: item.str_of("roomSrc"),
                user_name: item.str_of("nickName"),
                avatar: douyu_avatar(&item.str_of("avatar")),
                online: parse_hot(&item.str_of("hot")),
            })
            .collect();
        Ok(PageResult {
            has_more: !rooms.is_empty(),
            items,
        })
    }

    async fn search_anchors(&self, keyword: &str, page: u32) -> Result<PageResult<LiveAnchorItem>> {
        let data = self.search(keyword, page, true).await?;
        let users = data["relateUser"]
            .as_array()
            .context("斗鱼搜索主播数据无效")?;
        let items = users
            .iter()
            .map(|item| {
                let anchor = &item["anchorInfo"];
                LiveAnchorItem {
                    room_id: anchor.str_of("rid"),
                    avatar: anchor.str_of("avatar"),
                    user_name: anchor.str_of("nickName"),
                    live_status: anchor.i64_of("isLive") == 1 && anchor.i64_of("roomType") == 0,
                }
            })
            .collect();
        Ok(PageResult {
            has_more: !users.is_empty(),
            items,
        })
    }

    async fn room_detail(&self, room_id: &str) -> Result<LiveRoomDetail> {
        let room = self.room_info(room_id).await?;
        let req = client().get(format!("{BASE}/swf_api/h5room/{room_id}"));
        let h5 = http::get_json(self.headers(req, UA, room_id)).await?;
        let args = self.play_args(&room.str_of("room_id")).await?;
        Ok(room_detail(
            &room,
            &h5["data"],
            format!("{BASE}/{room_id}"),
            args,
        ))
    }

    async fn live_status(&self, room_id: &str) -> Result<bool> {
        Ok(is_live(&self.room_info(room_id).await?))
    }

    async fn play_qualities(&self, detail: &LiveRoomDetail) -> Result<Vec<LivePlayQuality>> {
        let args = self.fresh_args(detail).await?;
        let body = format!("{args}&cdn=&rate=-1&ver=Douyu_223061205&iar=1&ive=1&hevc=0&fa=0");
        qualities(&self.h5_play(&detail.room_id, body, true).await?)
    }

    async fn play_urls(
        &self,
        detail: &LiveRoomDetail,
        quality: &LivePlayQuality,
    ) -> Result<LivePlayUrl> {
        let args = self.fresh_args(detail).await?;
        let cdns: Vec<String> = serde_json::from_value(quality.data["cdns"].clone())?;
        let rate = quality.data.i64_of("rate");
        let mut urls = Vec::new();
        for cdn in cdns {
            let body = format!("{args}&cdn={cdn}&rate={rate}");
            urls.push(stream_url(
                &self.h5_play(&detail.room_id, body, false).await?,
            )?);
        }
        Ok(LivePlayUrl { urls, ..Default::default() })
    }

    fn danmaku(&self, detail: &LiveRoomDetail) -> Result<DanmakuSession> {
        let rid = detail.danmaku_data.as_str().context("斗鱼弹幕房间号无效")?;
        // WsSpec retains a single endpoint across reconnects. Shuffle per session.
        let port = rand::rng().random_range(8501..=8506);
        Ok(danmaku::spawn(WsSpec {
            url: format!("wss://danmuproxy.douyu.com:{port}"),
            headers: vec![],
            join: vec![
                Frame::Binary(packet(&format!("type@=loginreq/roomid@={rid}/"))),
                Frame::Binary(packet(&format!("type@=joingroup/rid@={rid}/gid@=-9999/"))),
            ],
            heartbeat: Some((
                Duration::from_secs(45),
                Frame::Binary(packet("type@=mrkl/")),
            )),
            decode: Box::new(decode_danmaku),
            replies: None,
        }))
    }
}

/// Douyu account: QR login through the Douyu app, and renewal of the
/// week-long play cookie with the long-lived LTP0 token. Ported from
/// simple_live_core/lib/src/common/douyu_passport.dart.
pub mod login {
    use std::collections::BTreeMap;
    use std::sync::OnceLock;
    use std::time::Duration;

    use anyhow::{bail, Context, Result};
    use base64::Engine;
    use serde_json::Value;

    const PASSPORT: &str = "https://passport.douyu.com";
    const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0.0.0 Safari/537.36";

    /// Credentials arrive in Set-Cookie on redirects, so redirects are followed by hand.
    fn client() -> &'static reqwest::Client {
        static C: OnceLock<reqwest::Client> = OnceLock::new();
        C.get_or_init(|| {
            reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(15))
                .build()
                .expect("http client")
        })
    }

    pub fn cookie_value(cookie: &str, name: &str) -> String {
        cookie
            .split(';')
            .filter_map(|p| p.trim().split_once('='))
            .find(|(k, _)| k.trim().eq_ignore_ascii_case(name))
            .map(|(_, v)| v.trim().to_string())
            .unwrap_or_default()
    }

    /// The play cookie plus the renewal pair, as stored by the app.
    pub fn with_renewal(cookie: &str, did: &str, ltp0: &str) -> String {
        let mut parts: Vec<&str> = cookie
            .split(';')
            .map(str::trim)
            .filter(|p| {
                let l = p.to_ascii_lowercase();
                !p.is_empty() && !l.starts_with("ltp0=") && !l.starts_with("dy_did=")
            })
            .collect();
        let tail = [format!("dy_did={did}"), format!("LTP0={ltp0}")];
        parts.extend(tail.iter().map(String::as_str));
        parts.join("; ")
    }

    /// Expired, judged by the exp of acf_jwt_token (about 7 days).
    pub fn is_cookie_expired(cookie: &str) -> bool {
        expires_at(cookie).is_none_or(|exp| crate::http::now_ms() / 1000 >= exp)
    }

    /// Unix seconds when the play cookie stops working.
    pub fn expires_at(cookie: &str) -> Option<i64> {
        let jwt = cookie_value(cookie, "acf_jwt_token");
        let payload = jwt.split('.').nth(1)?;
        let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(payload.trim_end_matches('=')).ok()?;
        serde_json::from_slice::<Value>(&bytes).ok()?["exp"].as_i64()
    }

    /// Nickname saved in the login cookie, URL-encoded by Douyu.
    pub fn nickname(cookie: &str) -> String {
        let raw = cookie_value(cookie, "acf_nickname");
        urlencoding::decode(&raw).map(|s| s.into_owned()).unwrap_or(raw)
    }

    fn absorb(jar: &mut BTreeMap<String, String>, resp: &reqwest::Response) {
        for v in resp.headers().get_all("set-cookie") {
            let Ok(v) = v.to_str() else { continue };
            let first = v.split(';').next().unwrap_or_default();
            let Some((k, val)) = first.split_once('=') else { continue };
            let (k, val) = (k.trim().to_string(), val.trim().to_string());
            let lower = v.to_ascii_lowercase();
            jar.retain(|x, _| !x.eq_ignore_ascii_case(&k));
            if val.is_empty() || val == "deleted" || lower.contains("max-age=0") {
                continue;
            }
            jar.insert(k, val);
        }
    }

    fn jar_header(jar: &BTreeMap<String, String>) -> String {
        jar.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("; ")
    }

    fn douyu_url(base: &reqwest::Url, location: &str) -> Result<reqwest::Url> {
        let next = base.join(location.trim())?;
        let host = next.host_str().unwrap_or_default();
        if next.scheme() != "https" || !(host == "douyu.com" || host.ends_with(".douyu.com")) {
            bail!("斗鱼登录地址无效");
        }
        Ok(next)
    }

    fn json_body(text: &str) -> Result<Value> {
        let t = text.trim();
        let inner = if t.starts_with('{') {
            t
        } else {
            // JSONP: callback({...});
            let open = t.find('(').context("斗鱼登录响应无效")?;
            let close = t.rfind(')').context("斗鱼登录响应无效")?;
            &t[open + 1..close]
        };
        serde_json::from_str(inner).context("斗鱼登录响应无效")
    }

    /// A pending QR login. Keep it between polls.
    #[derive(Default)]
    pub struct QrSession {
        code: String,
        jar: BTreeMap<String, String>,
    }

    pub enum Poll {
        Waiting,
        Scanned,
        Expired,
        /// The stored cookie (play cookie + renewal pair).
        Done(String),
    }

    impl QrSession {
        async fn request(&mut self, url: &str, query: &[(&str, &str)], form: Option<&[(&str, &str)]>) -> Result<Value> {
            let mut url = reqwest::Url::parse_with_params(url, query)?;
            let mut form = form;
            for _ in 0..5 {
                let req = match form {
                    Some(f) => client().post(url.clone()).form(f),
                    None => client().get(url.clone()),
                };
                let resp = req
                    .header("Referer", format!("{PASSPORT}/"))
                    .header("Origin", PASSPORT)
                    .header("User-Agent", UA)
                    .header("Cookie", jar_header(&self.jar))
                    .send()
                    .await?;
                absorb(&mut self.jar, &resp);
                if resp.status().is_redirection() {
                    let loc = resp.headers().get("location").and_then(|v| v.to_str().ok()).context("斗鱼登录跳转失败")?;
                    url = douyu_url(&url, loc)?;
                    form = None;
                    continue;
                }
                return json_body(&resp.text().await?);
            }
            bail!("斗鱼登录跳转次数过多")
        }

        /// Start a login; returns the text to show as a QR code.
        pub async fn start() -> Result<(Self, String)> {
            let mut s = Self::default();
            let dev = s.request(&format!("{PASSPORT}/lapi/did/api/get"), &[("client_id", "1"), ("callback", "slive_did")], None).await?;
            let did = dev["data"]["did"].as_str().unwrap_or_default().to_string();
            if !did.is_empty() {
                s.jar.insert("dy_did".into(), did);
            }
            let r = s
                .request(&format!("{PASSPORT}/scan/generateCode"), &[], Some(&[("client_id", "1"), ("isMultiAccount", "0")]))
                .await?;
            let (code, url) = (&r["data"]["code"], r["data"]["url"].as_str().unwrap_or_default());
            if r["error"].as_i64() != Some(0) || code.is_null() || url.is_empty() {
                bail!("斗鱼二维码生成失败，请刷新重试");
            }
            s.code = match code {
                Value::String(c) => c.clone(),
                other => other.to_string(),
            };
            Ok((s, url.to_string()))
        }

        pub async fn poll(&mut self) -> Result<Poll> {
            if self.code.is_empty() {
                return Ok(Poll::Expired);
            }
            let (code, t) = (self.code.clone(), crate::http::now_ms().to_string());
            let r = self.request(&format!("{PASSPORT}/japi/scan/auth"), &[("code", &code), ("time", &t)], None).await?;
            match r["error"].as_i64() {
                Some(-2) => Ok(Poll::Waiting),
                Some(1) => Ok(Poll::Scanned),
                Some(-1) => Ok(Poll::Expired),
                Some(0) => {
                    let url = r["data"]["url"].as_str().unwrap_or_default().to_string();
                    if url.is_empty() {
                        bail!("斗鱼没有返回登录确认地址，请刷新二维码重试");
                    }
                    let full = douyu_url(&reqwest::Url::parse(PASSPORT)?, &url)?;
                    let c = self.request(full.as_str(), &[("callback", "appClient_json_callback")], None).await?;
                    let did = self.jar.iter().find(|(k, _)| k.eq_ignore_ascii_case("dy_did")).map(|(_, v)| v.clone()).unwrap_or_default();
                    let ltp0 = self.jar.iter().find(|(k, _)| k.eq_ignore_ascii_case("LTP0")).map(|(_, v)| v.clone()).unwrap_or_default();
                    if c["error"].as_i64() != Some(0) || did.is_empty() || ltp0.is_empty() {
                        bail!("斗鱼没有返回登录凭据，请刷新二维码重试");
                    }
                    self.code.clear();
                    let play = refresh_play_cookie(&did, &ltp0).await?;
                    Ok(Poll::Done(with_renewal(&play, &did, &ltp0)))
                }
                _ => bail!("斗鱼暂时无法确认登录，请刷新重试"),
            }
        }
    }

    /// Trade LTP0 + dy_did for a fresh play cookie (the acf_* set). The
    /// cookies arrive on the second redirect, so every hop is followed by hand.
    pub async fn refresh_play_cookie(did: &str, ltp0: &str) -> Result<String> {
        let now = crate::http::now_ms().to_string();
        let mut url = reqwest::Url::parse_with_params(
            &format!("{PASSPORT}/lapi/passport/iframe/safeAuth"),
            &[("client_id", "1"), ("t", &now), ("_", &now), ("callback", "axiosJsonpCallback")],
        )?;
        let mut jar = BTreeMap::new();
        for _ in 0..6 {
            let resp = client()
                .get(url.clone())
                .header("User-Agent", UA)
                .header("Referer", "https://www.douyu.com/")
                .header("Origin", "https://www.douyu.com")
                .header("Accept", "*/*")
                .header("Cookie", format!("dy_did={did}; LTP0={ltp0}"))
                .send()
                .await
                .context("斗鱼续期请求失败")?;
            absorb(&mut jar, &resp);
            if !resp.status().is_redirection() {
                break;
            }
            let Some(loc) = resp.headers().get("location").and_then(|v| v.to_str().ok()) else { break };
            let loc = if loc.starts_with("//") { format!("https:{loc}") } else { loc.to_string() };
            url = douyu_url(&url, &loc)?;
        }
        let cookie = jar_header(&jar);
        let usable = if cookie_value(&cookie, "acf_jwt_token").is_empty() {
            !cookie_value(&cookie, "acf_uid").is_empty() && !cookie_value(&cookie, "acf_auth").is_empty()
        } else {
            !is_cookie_expired(&cookie)
        };
        if !usable {
            return Err(LoginExpired.into());
        }
        Ok(cookie)
    }

    /// The renewal token no longer buys a play cookie: the login is gone.
    #[derive(Debug)]
    pub struct LoginExpired;

    impl std::fmt::Display for LoginExpired {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("斗鱼登录已失效，请重新扫码")
        }
    }

    impl std::error::Error for LoginExpired {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_cookie_helpers() {
        use base64::Engine;
        let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(r#"{"exp":4102444800}"#);
        let play = format!("acf_uid=1; acf_jwt_token=h.{payload}.s; acf_did=abc; acf_nickname=%E9%B1%BC");
        assert!(!login::is_cookie_expired(&play));
        assert!(login::is_cookie_expired("acf_uid=1"));
        assert_eq!(login::nickname(&play), "鱼");
        let stored = login::with_renewal(&play, "d1", "L1");
        assert_eq!(login::cookie_value(&stored, "ltp0"), "L1");
        let site = Douyu::new();
        site.set_account(&stored, 0);
        let header = site.cookie_header();
        assert!(!header.contains("LTP0"), "{header}");
        assert!(header.contains("dy_did=d1") && header.contains("acf_did=abc"));
        assert_eq!(site.device_did(), "abc");
    }

    #[test]
    fn signing_uses_string_arguments_and_nearest_second() {
        let script = r#"
            function ub98484234(rid, did, tt) {
                if ([rid, did, tt].some(v => typeof v !== 'string')) throw Error();
                var v = '220120231114';
                var hash = CryptoJS.MD5(rid + did + tt + v).toString();
                return 'v=' + v + '&did=' + did + '&tt=' + tt + '&sign=' + hash;
            }
        "#;
        let did = "0123456789abcdef0123456789abcdef";
        for ms in [1_699_999_999_500, 1_700_000_000_499] {
            assert_eq!(
                sign(script, "9999", did, ms).unwrap(),
                format!(
                    "v=220120231114&did={did}&tt=1700000000&sign=e02a68c7f56c2ac21b1e9e0d9dbc5dbf"
                )
            );
        }
        assert!(sign("function ub98484234(){return ''}", "1", did, 0).is_err());
        assert!(sign("invalid script", "1", did, 0).is_err());
    }

    #[test]
    fn heartbeat_wire_format() {
        assert_eq!(
            packet("type@=mrkl/"),
            b"\x14\0\0\0\x14\0\0\0\xb1\x02\0\0type@=mrkl/\0"
        );
    }

    #[test]
    fn chat_batch_filters_and_unescapes() {
        let mut batch = packet("type@=loginres/");
        batch.extend(packet("type@=chatmsg/nn@=ignored/txt@=missing dms/"));
        let mut server = packet("type@=chatmsg/nn@=小@A鱼/txt@=a@Sb@AS/col@=2/dms@=1/");
        server[8..10].copy_from_slice(&690u16.to_le_bytes());
        batch.extend(server);
        batch.extend(packet("type@=chatmsg/nn@=test/txt@=2/dms@=0/"));
        let msgs = decode_danmaku(&batch);
        assert!(matches!(&msgs[..], [
            LiveMessage::Chat { user_name, message, color: Rgb(30, 135, 240) },
            LiveMessage::Chat { color: Rgb::WHITE, .. }
        ] if user_name == "小@鱼" && message == "a/b@S"));
    }

    #[test]
    fn invalid_packets_are_ignored() {
        let mut frame = packet("type@=chatmsg/dms@=1/txt@=test/");
        for end in 0..frame.len() {
            assert!(decode_danmaku(&frame[..end]).is_empty());
        }
        frame[4] = 0;
        assert!(decode_danmaku(&frame).is_empty());
        assert!(decode_danmaku(&[0; 16]).is_empty());
        assert!(decode_danmaku(&[255; 16]).is_empty());
    }

    #[test]
    fn category_fallbacks_and_replays() {
        let room = json!({"room_id":123, "cate2Id":"0", "cate_id":-1, "cid1":99,
            "cate1Id":42, "cate1Name":"same", "show_status":1, "videoLoop":"1"});
        let h5 = json!({"cate_id":"42", "game_name":" 游戏 "});
        let d = room_detail(&room, &h5, String::new(), String::new());
        assert_eq!(d.category_id.as_deref(), Some("42"));
        assert_eq!(d.category_name.as_deref(), Some("游戏"));
        assert!(d.category_parent_id.is_none() && d.category_parent_name.is_none());
        assert!(!d.status);
        assert_eq!(d.danmaku_data, "123");
        assert_eq!(parse_hot("2.35万"), 23500);
        assert_eq!(parse_hot("unknown"), -999);
    }

    #[test]
    fn playback_line_order_and_expiry() {
        let qs = qualities(&json!({
            "cdnsWithName": [{"cdn":"scdn1"},{"cdn":"ws"},{"cdn":"tct"}],
            "multirates": [{"name":"原画","rate":0}]
        }))
        .unwrap();
        assert_eq!(qs[0].data, json!({"rate":0,"cdns":["ws","tct","scdn1"]}));
        let url = stream_url(&json!({
            "rtmp_url":"https://example.org", "rtmp_live":"1.flv?expire=300&amp;fcdn=ws"
        }))
        .unwrap();
        assert_eq!(url, "https://example.org/1.flv?expire=300&fcdn=ws&expire=0");
    }
}

/// Douyu titles arrive HTML-escaped (`&nbsp;`, `&amp;`, ...).
fn unescape(s: &str) -> String {
    html_escape::decode_html_entities(s).replace('\u{a0}', " ")
}

/// Douyu sends either a full avatar URL or a path under its upload CDN.
fn douyu_avatar(av: &str) -> String {
    match av {
        "" => String::new(),
        a if a.starts_with("http") => a.to_string(),
        a if a.starts_with("//") => format!("https:{a}"),
        a => format!("https://apic.douyucdn.cn/upload/{}_middle.jpg", a.trim_start_matches('/')),
    }
}
