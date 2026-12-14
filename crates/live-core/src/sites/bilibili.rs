//! 哔哩哔哩直播. Ported from simple_live_core/lib/src/bilibili_site.dart.

use std::collections::HashMap;
use std::io::Read;
use std::sync::LazyLock;
use std::time::Duration;

use anyhow::{ensure, Context, Result};
use async_trait::async_trait;
use flate2::read::ZlibDecoder;
use md5::{Digest, Md5};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::{Mutex, OnceCell};
use tokio::time::{sleep, Instant};

use crate::danmaku::{self, DanmakuSession, Frame, WsSpec};
use crate::http::{self, client, now_ms, value_i64, JsonExt};
use crate::model::*;
use crate::site::LiveSite;

const LIVE_API: &str = "https://api.live.bilibili.com";
const REFERER: &str = "https://live.bilibili.com/";
const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0.0.0 Safari/537.36 Edg/126.0.0.0";
const ROOM_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/115.0.0.0 Safari/537.36 Edg/115.0.1901.188";

#[derive(Serialize, Deserialize)]
struct BilibiliDanmakuArgs {
    /// Logged-in uid, 0 for guests. Must match the identity the token was issued to.
    #[serde(default)]
    uid: i64,
    #[serde(default)]
    cookie: String,
    room_id: i64,
    token: String,
    server_host: String,
    buvid: String,
}

#[derive(Default)]
pub struct Bilibili {
    buvid: OnceCell<(String, String)>,
    mixin_key: OnceCell<String>,
    /// Account cookie and uid after QR login.
    account: std::sync::RwLock<Option<(String, i64)>>,
}

impl Bilibili {
    pub fn new() -> Self {
        Self::default()
    }

    fn request(url: &str) -> reqwest::RequestBuilder {
        client()
            .get(url)
            .header("user-agent", UA)
            .header("referer", REFERER)
    }

    fn account(&self) -> Option<(String, i64)> {
        self.account.read().ok().and_then(|a| a.clone())
    }

    /// Requests carry the account cookie when logged in.
    async fn guest_request(&self, url: &str) -> reqwest::RequestBuilder {
        self.request_as(url, true).await
    }

    async fn request_as(&self, url: &str, login: bool) -> reqwest::RequestBuilder {
        let ids = self
            .buvid
            .get_or_try_init(|| async {
                let v = http::get_json(Self::request(
                    "https://api.bilibili.com/x/frontend/finger/spi",
                ))
                .await?;
                let data = &v["data"];
                let b3 = data.str_of("b_3");
                ensure!(!b3.is_empty(), "B站未返回 buvid3");
                Ok::<_, anyhow::Error>((b3, data.str_of("b_4")))
            })
            .await;
        // Keep anonymous device cookies separate from any future account cookie.
        let device = match ids {
            Ok((b3, b4)) => format!("buvid3={b3};buvid4={b4};"),
            Err(e) => {
                tracing::debug!("bilibili buvid: {e}");
                "buvid3=;buvid4=;".into()
            }
        };
        let cookie = match self.account().filter(|_| login) {
            Some((c, _)) if c.contains("buvid3=") => c,
            Some((c, _)) => format!("{};{device}", c.trim_end_matches(';')),
            None => device,
        };
        Self::request(url).header("cookie", cookie)
    }

    async fn signed_get(&self, path: &str, params: &[(&str, &str)]) -> Result<Value> {
        self.signed_get_as(path, params, true).await
    }

    async fn signed_get_as(&self, path: &str, params: &[(&str, &str)], login: bool) -> Result<Value> {
        let key = self
            .mixin_key
            .get_or_try_init(|| async {
                // Guest nav responses carry the keys even when code is -101 (not logged in).
                let req = self
                    .guest_request("https://api.bilibili.com/x/web-interface/nav")
                    .await;
                let v = http::get_json(req).await?;
                let images = &v["data"]["wbi_img"];
                mixin_key(&images.str_of("img_url"), &images.str_of("sub_url"))
            })
            .await?;
        let wts = (now_ms() / 1000).to_string();
        let rid = wbi_sign(params, &wts, key);
        let req = self
            .request_as(&format!("{LIVE_API}{path}"), login)
            .await
            .query(params)
            .query(&[("wts", wts), ("w_rid", rid)]);
        api_data(http::get_json(req).await?)
    }

    async fn get(&self, path: &str, params: &[(&str, &str)]) -> Result<Value> {
        let req = self
            .guest_request(&format!("{LIVE_API}{path}"))
            .await
            .query(params);
        api_data(http::get_json(req).await?)
    }

    async fn search(&self, kind: &str, keyword: &str, page: u32) -> Result<Value> {
        let req = self
            .guest_request("https://api.bilibili.com/x/web-interface/search/type")
            .await
            .query(&[
                ("context", ""),
                ("search_type", kind),
                ("cover_type", "user_cover"),
                ("order", ""),
                ("keyword", keyword),
                ("category_id", ""),
                ("__refresh__", ""),
                ("_extra", ""),
                ("highlight", "0"),
                ("single_column", "0"),
                ("page", &page.to_string()),
            ]);
        let mut data = api_data(http::get_json(req).await?)?;
        Ok(data.get_mut("result").map(Value::take).unwrap_or_default())
    }

    async fn play_info(&self, room_id: &str, qn: Option<i64>) -> Result<Value> {
        // Serialize requests across rooms, including retries, spacing starts by 450 ms.
        static LAST_REQUEST: Mutex<Option<Instant>> = Mutex::const_new(None);
        let (format, codec) = if qn.is_some() {
            ("0,2", "0")
        } else {
            ("0,1,2", "0,1")
        };
        let mut retries = [800, 1600].into_iter();
        loop {
            let mut last = LAST_REQUEST.lock().await;
            if let Some(at) = *last {
                tokio::time::sleep_until(at + Duration::from_millis(450)).await;
            }
            *last = Some(Instant::now());
            let mut req = self
                .guest_request(&format!(
                    "{LIVE_API}/xlive/web-room/v2/index/getRoomPlayInfo"
                ))
                .await
                .query(&[
                    ("room_id", room_id),
                    ("protocol", "0,1"),
                    ("format", format),
                    ("codec", codec),
                    ("platform", "web"),
                ]);
            if let Some(qn) = qn {
                req = req.query(&[("qn", qn)]);
            }
            let resp = req.send().await?;
            if resp.status() == reqwest::StatusCode::TOO_MANY_REQUESTS {
                if let Some(ms) = retries.next() {
                    drop(resp);
                    drop(last);
                    sleep(Duration::from_millis(ms)).await;
                    continue;
                }
            }
            let mut data = api_data(resp.error_for_status()?.json().await?)?;
            let play = data
                .pointer_mut("/playurl_info/playurl")
                .filter(|v| v.is_object())
                .context("B站播放信息响应异常，请稍后重试")?;
            return Ok(play.take());
        }
    }
}

fn api_data(mut v: Value) -> Result<Value> {
    ensure!(
        v.i64_of("code") == 0 && v.is_object(),
        "B站接口错误 {}: {}",
        v.str_of("code"),
        v.str_of("message")
    );
    Ok(v["data"].take())
}

fn mixin_key(img_url: &str, sub_url: &str) -> Result<String> {
    // Only the first 32 entries of the WBI permutation survive truncation.
    const MIXIN: [usize; 32] = [
        46, 47, 18, 2, 53, 8, 23, 32, 15, 50, 10, 31, 58, 3, 45, 35, 27, 43, 5, 49, 33, 9, 42, 19,
        29, 28, 14, 39, 12, 38, 41, 13,
    ];
    fn stem(url: &str) -> &str {
        url.rsplit('/')
            .next()
            .unwrap_or_default()
            .split('.')
            .next()
            .unwrap_or_default()
    }
    let origin = format!("{}{}", stem(img_url), stem(sub_url));
    ensure!(
        origin.is_ascii() && origin.len() >= 64,
        "B站 WBI 密钥格式异常"
    );
    Ok(MIXIN
        .iter()
        .map(|&i| origin.as_bytes()[i] as char)
        .collect())
}

fn wbi_sign(params: &[(&str, &str)], wts: &str, key: &str) -> String {
    let mut sorted = params.to_vec();
    sorted.push(("wts", wts));
    sorted.sort_unstable_by_key(|&(k, _)| k);
    let query = sorted
        .into_iter()
        .map(|(k, v)| {
            let filtered = v.replace(['!', '\'', '(', ')', '*'], "");
            let encoded = urlencoding::encode(&filtered).replace("%20", "+");
            format!("{k}={encoded}")
        })
        .collect::<Vec<_>>()
        .join("&");
    format!("{:x}", Md5::digest(format!("{query}{key}")))
}

fn items(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or_default()
}

fn image_url(url: &str, suffix: &str) -> String {
    if url.is_empty() {
        return String::new();
    }
    let scheme = if url.starts_with("//") { "https:" } else { "" };
    format!("{scheme}{url}{suffix}")
}

fn strip_highlight(s: &str) -> String {
    static EM: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"</?em\b[^>]*>").unwrap());
    EM.replace_all(s, "").into_owned()
}

fn room_item(item: &Value) -> LiveRoomItem {
    let cover = ["cover", "user_cover", "system_cover"]
        .iter()
        .find_map(|&k| item[k].as_str().filter(|s| !s.is_empty()))
        .unwrap_or_default();
    LiveRoomItem {
        room_id: item.str_of("roomid"),
        area: ["area_v2_name", "area_name"].iter().map(|&k| item.str_of(k)).find(|s| !s.is_empty()).unwrap_or_default(),
        title: item.str_of("title"),
        cover: image_url(cover, "@400w.jpg"),
        user_name: item.str_of("uname"),
        avatar: ["face", "uface"]
            .iter()
            .find_map(|&k| item[k].as_str().filter(|s| !s.is_empty()))
            .map(|f| image_url(f, "@100w.jpg"))
            .unwrap_or_default(),
        online: item.i64_of("online"),
    }
}

fn super_chat(item: &Value) -> LiveSuperChat {
    LiveSuperChat {
        id: (!item["id"].is_null()).then(|| item.str_of("id")),
        user_name: item["user_info"].str_of("uname"),
        face: image_url(&item["user_info"].str_of("face"), "@200w.jpg"),
        message: item.str_of("message"),
        price: item.i64_of("price"),
        start_time: item.i64_of("start_time").saturating_mul(1000),
        end_time: item.i64_of("end_time").saturating_mul(1000),
        background_color: item.str_of("background_color"),
        background_bottom_color: item.str_of("background_bottom_color"),
    }
}

fn parse_qualities(play: &Value) -> Result<Vec<LivePlayQuality>> {
    let names: HashMap<_, _> = items(&play["g_qn_desc"])
        .iter()
        .map(|v| (v.i64_of("qn"), v.str_of("desc")))
        .collect();
    let accepted = &play["stream"][0]["format"][0]["codec"][0]["accept_qn"];
    let qualities: Vec<_> = items(accepted)
        .iter()
        .map(|v| {
            let qn = value_i64(Some(v));
            LivePlayQuality {
                quality: names
                    .get(&qn)
                    .cloned()
                    .unwrap_or_else(|| "未知清晰度".into()),
                data: json!(qn),
            }
        })
        .collect();
    ensure!(
        !qualities.is_empty(),
        "B站暂时无法获取播放清晰度，请稍后重试"
    );
    Ok(qualities)
}

/// B站 answers a guest who asks for 原画 with 超清 (720p) and still calls the
/// request 原画. Say what is really playing.
fn lower_quality_notice(play: &Value, asked: i64, logged_in: bool) -> Option<String> {
    let got = play["stream"][0]["format"][0]["codec"][0].i64_of("current_qn");
    if got == 0 || got >= asked {
        return None;
    }
    let name = |qn: i64| {
        items(&play["g_qn_desc"]).iter().find(|v| v.i64_of("qn") == qn).map(|v| v.str_of("desc")).unwrap_or_else(|| qn.to_string())
    };
    Some(if logged_in {
        format!("B站这次只给了「{}」，没有「{}」", name(got), name(asked))
    } else {
        format!("未登录B站只能看「{}」，登录后可看「{}」", name(got), name(asked))
    })
}

fn stream_urls(play: &Value) -> Vec<String> {
    let mut urls = vec![];
    for stream in items(&play["stream"]) {
        for format in items(&stream["format"]) {
            for codec in items(&format["codec"]) {
                let base = codec.str_of("base_url");
                for line in items(&codec["url_info"]) {
                    urls.push(format!(
                        "{}{base}{}",
                        line.str_of("host"),
                        line.str_of("extra")
                    ));
                }
            }
        }
    }
    urls.sort_by_key(|url| url.contains("mcdn"));
    urls
}

#[async_trait]
impl LiveSite for Bilibili {
    fn id(&self) -> &'static str {
        "bilibili"
    }
    fn name(&self) -> &'static str {
        "哔哩哔哩直播"
    }

    async fn categories(&self) -> Result<Vec<LiveCategory>> {
        let data = self
            .get(
                "/room/v1/Area/getList",
                &[("need_entrance", "1"), ("parent_id", "0")],
            )
            .await?;
        Ok(items(&data)
            .iter()
            .map(|c| LiveCategory {
                id: c.str_of("id"),
                name: c.str_of("name"),
                children: items(&c["list"])
                    .iter()
                    .map(|s| LiveSubCategory {
                        id: s.str_of("id"),
                        name: s.str_of("name"),
                        parent_id: s.str_of("parent_id"),
                        pic: Some(image_url(&s.str_of("pic"), "@100w.png")),
                    })
                    .collect(),
            })
            .collect())
    }

    async fn category_rooms(
        &self,
        category: &LiveSubCategory,
        page: u32,
    ) -> Result<PageResult<LiveRoomItem>> {
        let data = self
            .get(
                "/room/v1/Area/getRoomList",
                &[
                    ("platform", "web"),
                    ("parent_area_id", &category.parent_id),
                    ("area_id", &category.id),
                    ("page", &page.to_string()),
                    ("page_size", "30"),
                ],
            )
            .await?;
        let rooms = items(&data);
        Ok(PageResult {
            has_more: rooms.len() >= 30,
            items: rooms.iter().map(room_item).collect(),
        })
    }

    async fn recommend_rooms(&self, page: u32) -> Result<PageResult<LiveRoomItem>> {
        let data = self
            .signed_get(
                "/xlive/web-interface/v1/second/getListByArea",
                &[
                    ("platform", "web"),
                    ("sort", "online"),
                    ("page_size", "30"),
                    ("page", &page.to_string()),
                ],
            )
            .await?;
        let rooms = data["list"].as_array().context("B站推荐列表响应异常")?;
        Ok(PageResult {
            has_more: !rooms.is_empty(),
            items: rooms.iter().map(room_item).collect(),
        })
    }

    async fn search_rooms(&self, keyword: &str, page: u32) -> Result<PageResult<LiveRoomItem>> {
        let result = self.search("live", keyword, page).await?;
        let rooms = items(&result["live_room"]);
        let items = rooms
            .iter()
            .map(|v| {
                let mut room = room_item(v);
                room.title = strip_highlight(&room.title);
                room
            })
            .collect();
        Ok(PageResult {
            has_more: rooms.len() >= 40,
            items,
        })
    }

    async fn search_anchors(&self, keyword: &str, page: u32) -> Result<PageResult<LiveAnchorItem>> {
        let result = self.search("live_user", keyword, page).await?;
        let anchors = items(&result);
        let items = anchors
            .iter()
            .map(|v| LiveAnchorItem {
                room_id: v.str_of("roomid"),
                avatar: image_url(&v.str_of("uface"), "@400w.jpg"),
                user_name: strip_highlight(&v.str_of("uname")),
                live_status: v.i64_of("is_live") == 1,
            })
            .collect();
        Ok(PageResult {
            has_more: anchors.len() >= 40,
            items,
        })
    }

    async fn room_detail(&self, room_id: &str) -> Result<LiveRoomDetail> {
        let data = self
            .signed_get(
                "/xlive/web-room/v1/index/getInfoByRoom",
                &[("room_id", room_id)],
            )
            .await?;
        let room = &data["room_info"];
        let anchor = &data["anchor_info"]["base_info"];
        let real_id = room.str_of("room_id");
        ensure!(room.i64_of("room_id") > 0, "B站房间信息响应异常");

        // Chat can be unavailable even when the room and its streams are accessible.
        let account = self.account();
        let mut chat_login = account.is_some();
        let mut chat = self
            .signed_get_as("/xlive/web-room/v1/index/getDanmuInfo", &[("id", &real_id)], chat_login)
            .await
            .unwrap_or_else(|e| {
                tracing::warn!("bilibili getDanmuInfo room={real_id}: {e}");
                Value::Null
            });
        // The logged-in request can hit risk control (-352) while guests still
        // work. Then connect as a guest: uid 0 and no account cookie, or the
        // server drops a session whose uid does not match the token.
        if chat_login && chat.is_null() {
            chat_login = false;
            chat = self
                .signed_get_as("/xlive/web-room/v1/index/getDanmuInfo", &[("id", &real_id)], false)
                .await
                .unwrap_or(Value::Null);
        }
        let (chat_uid, chat_cookie) = match account.filter(|_| chat_login) {
            Some((c, uid)) => (uid, c),
            None => (0, String::new()),
        };
        let host = items(&chat["host_list"])
            .iter()
            .find_map(|h| h["host"].as_str().filter(|s| !s.is_empty()))
            .unwrap_or("broadcastlv.chat.bilibili.com");
        let field = |key: &str| (!room[key].is_null()).then(|| room.str_of(key));
        Ok(LiveRoomDetail {
            room_id: real_id,
            title: room.str_of("title"),
            cover: room.str_of("cover"),
            user_name: anchor.str_of("uname"),
            user_avatar: image_url(&anchor.str_of("face"), "@100w.jpg"),
            online: room.i64_of("online"),
            introduction: room.str_of("description"),
            notice: String::new(),
            status: room.i64_of("live_status") == 1,
            url: format!("{REFERER}{room_id}"),
            category_id: field("area_id"),
            category_name: field("area_name"),
            category_parent_id: field("parent_area_id"),
            category_parent_name: field("parent_area_name"),
            category_pic: None,
            data: json!({"live_start_time": room["live_start_time"]}),
            danmaku_data: serde_json::to_value(BilibiliDanmakuArgs {
                uid: chat_uid,
                cookie: chat_cookie,
                room_id: room.i64_of("room_id"),
                token: chat.str_of("token"),
                server_host: host.to_string(),
                buvid: self
                    .buvid
                    .get()
                    .map(|(b3, _)| b3.clone())
                    .unwrap_or_default(),
            })?,
        })
    }

    async fn live_status(&self, room_id: &str) -> Result<bool> {
        let data = self
            .get("/room/v1/Room/get_info", &[("room_id", room_id)])
            .await?;
        Ok(data.i64_of("live_status") == 1)
    }

    async fn play_qualities(&self, detail: &LiveRoomDetail) -> Result<Vec<LivePlayQuality>> {
        let play = self.play_info(&detail.room_id, None).await?;
        parse_qualities(&play)
    }

    async fn play_urls(
        &self,
        detail: &LiveRoomDetail,
        quality: &LivePlayQuality,
    ) -> Result<LivePlayUrl> {
        let qn = quality.data.as_i64().context("B站清晰度参数异常")?;
        let play = self.play_info(&detail.room_id, Some(qn)).await?;
        Ok(LivePlayUrl {
            urls: stream_urls(&play),
            headers: HashMap::from([
                ("referer".into(), "https://live.bilibili.com".into()),
                ("user-agent".into(), ROOM_UA.into()),
            ]),
            notice: lower_quality_notice(&play, qn, self.account().is_some()),
        })
    }

    async fn super_chats(&self, detail: &LiveRoomDetail) -> Result<Vec<LiveSuperChat>> {
        let data = self
            .get(
                "/av/v1/SuperChat/getMessageList",
                &[("room_id", &detail.room_id)],
            )
            .await?;
        Ok(items(&data["list"]).iter().map(super_chat).collect())
    }

    fn set_account(&self, cookie: &str, uid: i64) {
        if let Ok(mut a) = self.account.write() {
            *a = (!cookie.is_empty() && uid > 0).then(|| (cookie.to_string(), uid));
        }
    }

    fn danmaku(&self, detail: &LiveRoomDetail) -> Result<DanmakuSession> {
        let args: BilibiliDanmakuArgs = serde_json::from_value(detail.danmaku_data.clone())?;
        ensure!(!args.token.is_empty(), "弹幕信息缺失，已跳过弹幕连接");
        Ok(danmaku::spawn(WsSpec {
            url: format!("wss://{}/sub", args.server_host),
            headers: if args.cookie.is_empty() {
                vec![]
            } else {
                vec![("cookie".into(), args.cookie.clone())]
            },
            join: vec![Frame::Binary(join_frame(&args))],
            heartbeat: Some((Duration::from_secs(60), Frame::Binary(packet(2, 0, &[])))),
            decode: Box::new(decode_danmaku),
            replies: None,
        }))
    }
}

/// QR-code login through passport.bilibili.com (the web flow).
pub mod login {
    use super::*;

    pub enum Poll {
        Waiting,
        Scanned,
        Expired,
        /// Account cookie, "name=value;" pairs.
        Done(String),
    }

    pub struct Account {
        pub uid: i64,
        pub name: String,
        pub face: String,
    }

    fn passport(url: &str) -> reqwest::RequestBuilder {
        client().get(url).header("user-agent", UA).header("referer", "https://www.bilibili.com/")
    }

    /// Returns (url to encode as QR, key to poll with).
    pub async fn generate() -> Result<(String, String)> {
        let v = http::get_json(passport(
            "https://passport.bilibili.com/x/passport-login/web/qrcode/generate",
        ))
        .await?;
        let data = api_data(v)?;
        let (url, key) = (data.str_of("url"), data.str_of("qrcode_key"));
        ensure!(!url.is_empty() && !key.is_empty(), "B站没有返回二维码");
        Ok((url, key))
    }

    pub async fn poll(key: &str) -> Result<Poll> {
        let resp = passport("https://passport.bilibili.com/x/passport-login/web/qrcode/poll")
            .query(&[("qrcode_key", key)])
            .send()
            .await?
            .error_for_status()?;
        let cookies: Vec<String> = resp
            .headers()
            .get_all("set-cookie")
            .iter()
            .filter_map(|h| h.to_str().ok())
            .filter_map(|h| h.split(';').next())
            .map(|c| c.trim().to_string())
            .filter(|c| c.contains('='))
            .collect();
        let v: Value = resp.json().await?;
        let data = api_data(v)?;
        Ok(match data.i64_of("code") {
            0 => {
                ensure!(!cookies.is_empty(), "登录成功但没有拿到 Cookie");
                Poll::Done(cookies.join(";") + ";")
            }
            86038 => Poll::Expired,
            86090 => Poll::Scanned,
            _ => Poll::Waiting,
        })
    }

    /// Checks a cookie and returns who it belongs to; None once it has expired.
    pub async fn account(cookie: &str) -> Result<Option<Account>> {
        let v = http::get_json(
            passport("https://api.bilibili.com/x/web-interface/nav").header("cookie", cookie),
        )
        .await?;
        let data = &v["data"];
        if v.i64_of("code") == -101 || data["isLogin"].as_bool() == Some(false) {
            return Ok(None);
        }
        ensure!(v.i64_of("code") == 0, "读取B站账号失败：{}", v.str_of("message"));
        Ok(Some(Account { uid: data.i64_of("mid"), name: data.str_of("uname"), face: data.str_of("face") }))
    }
}

const HEADER_LEN: usize = 16;

fn packet(operation: u32, version: u16, body: &[u8]) -> Vec<u8> {
    let len = HEADER_LEN + body.len();
    let mut out = Vec::with_capacity(len);
    out.extend_from_slice(&(len as u32).to_be_bytes());
    out.extend_from_slice(&(HEADER_LEN as u16).to_be_bytes());
    out.extend_from_slice(&version.to_be_bytes());
    out.extend_from_slice(&operation.to_be_bytes());
    out.extend_from_slice(&1u32.to_be_bytes());
    out.extend_from_slice(body);
    out
}

fn join_frame(args: &BilibiliDanmakuArgs) -> Vec<u8> {
    let auth = json!({
        "uid": args.uid, "roomid": args.room_id, "protover": 3, "buvid": args.buvid,
        "platform": "web", "type": 2, "key": args.token,
    });
    packet(7, 0, auth.to_string().as_bytes())
}

fn parse_message(body: &[u8]) -> Option<LiveMessage> {
    let v: Value = serde_json::from_slice(body).ok()?;
    match v["cmd"].as_str()? {
        cmd if cmd.contains("DANMU_MSG") => {
            let info = &v["info"];
            Some(LiveMessage::Chat {
                user_name: info[2][1].as_str()?.to_owned(),
                message: info[1].as_str()?.to_owned(),
                color: Rgb::from_int(value_i64(info[0].get(3))),
            })
        }
        "SUPER_CHAT_MESSAGE" if v["data"].is_object() => {
            Some(LiveMessage::SuperChat(super_chat(&v["data"])))
        }
        _ => None,
    }
}

fn decode_danmaku(data: &[u8]) -> Vec<LiveMessage> {
    let mut messages = vec![];
    decode_packets(data, &mut messages, true);
    messages
}

// A WebSocket frame can contain multiple packets. Compressed notifications usually
// wrap another sequence of packet headers, so walk lengths before parsing the JSON.
fn decode_packets(mut data: &[u8], messages: &mut Vec<LiveMessage>, allow_compression: bool) {
    while data.len() >= HEADER_LEN {
        let len = u32::from_be_bytes(data[0..4].try_into().unwrap()) as usize;
        let header = u16::from_be_bytes(data[4..6].try_into().unwrap()) as usize;
        let version = u16::from_be_bytes(data[6..8].try_into().unwrap());
        let op = u32::from_be_bytes(data[8..12].try_into().unwrap());
        if header < HEADER_LEN || header > len || len > data.len() {
            break;
        }
        let body = &data[header..len];
        data = &data[len..];
        match (op, version) {
            (3, _) if body.len() >= 4 => {
                let online = i32::from_be_bytes(body[..4].try_into().unwrap());
                messages.push(LiveMessage::Online(online.into()));
            }
            (5, 0 | 1) => decode_json(body, messages),
            (5, 2 | 3) if allow_compression => {
                let reader: Box<dyn Read + '_> = if version == 2 {
                    Box::new(ZlibDecoder::new(body))
                } else {
                    Box::new(brotli::Decompressor::new(body, 4096))
                };
                const MAX_SIZE: u64 = 8 * 1024 * 1024;
                let mut unpacked = vec![];
                if reader
                    .take(MAX_SIZE + 1)
                    .read_to_end(&mut unpacked)
                    .is_err()
                    || unpacked.len() as u64 > MAX_SIZE
                {
                    continue;
                }
                if unpacked.starts_with(b"{") {
                    decode_json(&unpacked, messages);
                } else {
                    decode_packets(&unpacked, messages, false);
                }
            }
            _ => {}
        }
    }
}

fn decode_json(body: &[u8], messages: &mut Vec<LiveMessage>) {
    messages.extend(
        body.split(|&b| b < 0x20)
            .filter(|s| s.starts_with(b"{"))
            .filter_map(parse_message),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn wbi_sign_matches_fixed_vectors() {
        let key = mixin_key(
            "https://i0.hdslb.com/bfs/wbi/7cd084941338484aae1ad9425b84077c.png",
            "https://i0.hdslb.com/bfs/wbi/4932caff0ff746eab6f01bf08b70ac45.png",
        )
        .unwrap();
        assert_eq!(key, "ea1db124af3c7062474693fa704f4ff8");
        let params = [("foo", "114"), ("bar", "514"), ("baz", "1919810")];
        assert_eq!(
            wbi_sign(&params, "1702204169", &key),
            "6149fdadf571698ca7e6a567265cd0ee"
        );
        let special = [("z", "42"), ("keyword", "站 +~/!'()*")];
        assert_eq!(
            wbi_sign(&special, "123", &key),
            "b5382a89597a848a046c1e6827021ef5"
        );
        assert!(mixin_key("", "").is_err());
    }

    #[test]
    fn says_when_a_guest_gets_a_lower_quality() {
        let play = |current: i64| json!({
            "g_qn_desc": [{"qn": 10000, "desc": "原画"}, {"qn": 250, "desc": "超清"}],
            "stream": [{"format": [{"codec": [{"current_qn": current}]}]}],
        });
        assert_eq!(
            lower_quality_notice(&play(250), 10000, false).as_deref(),
            Some("未登录B站只能看「超清」，登录后可看「原画」")
        );
        assert!(lower_quality_notice(&play(10000), 10000, false).is_none());
        assert!(lower_quality_notice(&play(250), 250, false).is_none());
        assert!(lower_quality_notice(&json!({}), 10000, false).is_none());
    }

    #[test]
    fn playback_preserves_quality_order_and_puts_mcdn_last() {
        let play = json!({
            "g_qn_desc": [{"qn": 400, "desc": "蓝光"}, {"qn": 10000, "desc": "原画"}],
            "stream": [{"format": [{"codec": [{
                "accept_qn": [10000, 400, 250],
                "base_url": "/room.flv",
                "url_info": [
                    {"host": "https://mcdn", "extra": "?a"},
                    {"host": "https://cdn", "extra": "?b"}
                ]
            }]}, {"codec": [{
                "base_url": "/room.m3u8",
                "url_info": [{"host": "https://hls", "extra": "?c"}]
            }]}]}]
        });
        let qualities = parse_qualities(&play).unwrap();
        assert_eq!(qualities[0].quality, "原画");
        assert_eq!(qualities[1].data, 400);
        assert_eq!(qualities[2].quality, "未知清晰度");
        assert!(parse_qualities(&json!({"stream": []})).is_err());
        assert_eq!(
            stream_urls(&play),
            [
                "https://cdn/room.flv?b",
                "https://hls/room.m3u8?c",
                "https://mcdn/room.flv?a"
            ]
        );
    }

    #[test]
    fn heartbeat_and_guest_join() {
        assert_eq!(
            packet(2, 0, &[]),
            [0, 0, 0, 16, 0, 16, 0, 0, 0, 0, 0, 2, 0, 0, 0, 1]
        );
        let join = join_frame(&BilibiliDanmakuArgs {
            room_id: 123,
            token: "令牌".into(),
            server_host: "host".into(),
            buvid: "guest".into(),
            uid: 0,
            cookie: String::new(),
        });
        assert_eq!(
            u32::from_be_bytes(join[..4].try_into().unwrap()) as usize,
            join.len()
        );
        assert_eq!(&join[4..16], &[0, 16, 0, 0, 0, 0, 0, 7, 0, 0, 0, 1]);
        let auth: Value = serde_json::from_slice(&join[16..]).unwrap();
        assert_eq!(
            auth,
            json!({"uid":0, "roomid":123, "protover":3, "buvid":"guest",
            "platform":"web", "type":2, "key":"令牌"})
        );
    }

    #[test]
    fn plain_and_compressed_packets() {
        let chat = r#"{"cmd":"DANMU_MSG:4:0","info":[[0,1,2,1193046],"你好[笑]",[123,"小明"]]}"#;
        let sc = br##"{"cmd":"SUPER_CHAT_MESSAGE","data":{"id":5,"user_info":{"uname":"a","face":"pic"},"message":"hi","price":30,"start_time":100,"end_time":160,"background_color":"#fff"}} "##;
        let mut batch = packet(5, 0, chat.as_bytes());
        batch[12..16].fill(0); // Notifications can have a zero sequence number.
        batch.extend(packet(5, 0, sc));
        let mut zlib = flate2::write::ZlibEncoder::new(vec![], flate2::Compression::default());
        zlib.write_all(&batch).unwrap();
        let zlib = zlib.finish().unwrap();
        let mut brotli = vec![];
        brotli::CompressorWriter::new(&mut brotli, 4096, 4, 22)
            .write_all(&batch)
            .unwrap();
        for frame in [batch, packet(5, 2, &zlib), packet(5, 3, &brotli)] {
            let msgs = decode_danmaku(&frame);
            assert_eq!(msgs.len(), 2);
            assert!(
                matches!(&msgs[0], LiveMessage::Chat { user_name, message, color: Rgb(18,52,86) }
                if user_name == "小明" && message == "你好[笑]")
            );
            let LiveMessage::SuperChat(sc) = &msgs[1] else {
                panic!("expected super chat")
            };
            assert_eq!((sc.start_time, sc.end_time, sc.price), (100000, 160000, 30));
            assert_eq!(sc.face, "pic@200w.jpg");
            assert_eq!(sc.background_color, "#fff");
        }
    }

    #[test]
    fn online_and_malformed_packets() {
        let mut frame = packet(8, 1, b"{}");
        frame.extend(packet(5, 2, b"bad zlib"));
        frame.extend(packet(5, 0, b"{bad json}"));
        frame.extend(packet(3, 1, &12345i32.to_be_bytes()));
        frame.extend([0; 16]);
        assert!(matches!(
            decode_danmaku(&frame).as_slice(),
            [LiveMessage::Online(12345)]
        ));
        let valid = packet(3, 1, &42i32.to_be_bytes());
        for end in 0..valid.len() {
            assert!(decode_danmaku(&valid[..end]).is_empty());
        }
    }
}
