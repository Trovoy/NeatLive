//! 快手直播. Ported from simple_live_core/lib/src/kuaishou_site.dart.
//!
//! Lists, rooms and playback work anonymously. Danmaku needs the user's own
//! cookie: the token endpoint only answers logged-in sessions.

use anyhow::{bail, ensure, Context, Result};
use async_trait::async_trait;
use serde_json::{json, Value};

use std::io::Read;
use std::time::Duration;

use crate::danmaku::{self, DanmakuSession, Frame, WsSpec};
use crate::proto::{Reader, Writer};
use crate::http::{self, client, JsonExt};
use crate::model::*;
use crate::site::LiveSite;

const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36";
const BASE: &str = "https://live.kuaishou.com";
const GROUPS: [(&str, &str); 8] =
    [("1", "热门"), ("2", "网游"), ("3", "单机"), ("4", "手游"), ("5", "棋牌"), ("6", "娱乐"), ("7", "综合"), ("8", "文化")];

pub struct Kuaishou;

impl Kuaishou {
    pub fn new() -> Self {
        Kuaishou
    }
}

impl Default for Kuaishou {
    fn default() -> Self {
        Self::new()
    }
}

/// The user's live.kuaishou.com cookie, pasted after logging in in a browser.
static USER_COOKIE: std::sync::RwLock<String> = std::sync::RwLock::new(String::new());

fn user_cookie() -> String {
    USER_COOKIE.read().unwrap().clone()
}

/// The Kww header the danmaku endpoints want, derived from the kwfv1 cookie.
fn kww(cookie: &str) -> String {
    cookie
        .split(';')
        .filter_map(|p| p.trim().strip_prefix("kwfv1="))
        .find(|v| !v.trim().is_empty())
        .map(|v| format!("{}###ssrc", urlencoding::decode(v.trim()).map(|d| d.into_owned()).unwrap_or_else(|_| v.trim().to_string())))
        .unwrap_or_default()
}

fn ws_urls(v: &Value) -> Vec<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|u| u.as_str())
        .filter(|u| !u.is_empty())
        .map(String::from)
        .collect()
}

/// Danmaku token and servers for a live stream; needs a logged-in cookie.
async fn websocket_info(room_id: &str, stream_id: &str) -> Result<(String, Vec<String>)> {
    let mut req = get("/live_api/liveroom/websocketinfo")
        .query(&[("liveStreamId", stream_id)])
        .header("Referer", format!("{BASE}/u/{room_id}"))
        .header("Sec-Fetch-Dest", "empty")
        .header("Sec-Fetch-Mode", "cors");
    let k = kww(&user_cookie());
    if !k.is_empty() {
        req = req.header("Kww", k);
    }
    let v = http::get_json(req).await?;
    let data = &v["data"];
    let urls = ws_urls(if data["websocketUrls"].is_null() { &data["webSocketAddresses"] } else { &data["websocketUrls"] });
    Ok((data.str_of("token"), urls))
}

/// Outer frame: 1 = payload type, 2 = compression, 3 = payload.
fn socket_message(kind: u64, payload: &[u8]) -> Vec<u8> {
    let mut w = Writer::default();
    w.u64(1, kind).bytes(3, payload);
    w.0
}

fn decode_socket(buf: &[u8]) -> Vec<LiveMessage> {
    let (mut kind, mut compression, mut payload) = (0, 0, &[][..]);
    for (f, v) in Reader::new(buf) {
        match f {
            1 => kind = v.u64(),
            2 => compression = v.u64(),
            3 => payload = v.bytes(),
            _ => {}
        }
    }
    let unzipped;
    let payload = match compression {
        2 => {
            let mut out = Vec::new();
            if flate2::read::GzDecoder::new(payload).read_to_end(&mut out).is_err() {
                return vec![];
            }
            unzipped = out;
            &unzipped[..]
        }
        // 3 is AES, which the original doesn't handle either.
        3 => return vec![],
        _ => payload,
    };
    if kind != 310 {
        return vec![];
    }
    // SCWebFeedPush: field 5 repeats CommentFeed.
    Reader::new(payload)
        .filter(|(f, _)| *f == 5)
        .filter_map(|(_, v)| comment(v.bytes()))
        .collect()
}

fn comment(buf: &[u8]) -> Option<LiveMessage> {
    let (mut user, mut text, mut color, mut hidden) = (String::new(), String::new(), Rgb::WHITE, false);
    for (f, v) in Reader::new(buf) {
        match f {
            2 => {
                user = Reader::new(v.bytes()).find(|(f, _)| *f == 2).map(|(_, n)| n.str()).unwrap_or_default();
            }
            3 => text = v.str(),
            6 => {
                let hex = v.str();
                let hex = hex.trim().trim_start_matches('#');
                if hex.len() == 6 {
                    color = i64::from_str_radix(hex, 16).map(Rgb::from_int).unwrap_or(Rgb::WHITE);
                }
            }
            7 => hidden = v.u64() == 2,
            _ => {}
        }
    }
    (!hidden && !text.is_empty()).then_some(LiveMessage::Chat { user_name: user, message: text, color })
}

fn get(path: &str) -> reqwest::RequestBuilder {
    let req = client()
        .get(format!("{BASE}{path}"))
        .header("User-Agent", UA)
        .header("Accept", "application/json, text/plain, */*")
        .header("Referer", format!("{BASE}/"));
    let c = user_cookie();
    if c.trim().is_empty() { req } else { req.header("Cookie", c) }
}

/// "1.2万" / "3456" / 3456 → number.
fn parse_count(v: &Value) -> i64 {
    match v {
        Value::Number(n) => n.as_i64().unwrap_or(0),
        Value::String(s) => {
            let s = s.trim();
            let (num, scale) = match s.strip_suffix('万').or_else(|| s.strip_suffix('w')) {
                Some(n) => (n, 10_000.0),
                None => (s, 1.0),
            };
            num.trim().parse::<f64>().map(|n| (n * scale) as i64).unwrap_or(0)
        }
        _ => 0,
    }
}

fn cover_url(poster: &str) -> String {
    let lower = poster.to_ascii_lowercase();
    let is_image = [".jpg", ".jpeg", ".png", ".webp", ".gif"].iter().any(|e| lower.split('?').next().unwrap_or("").ends_with(e));
    if poster.is_empty() || is_image {
        poster.to_string()
    } else {
        format!("{poster}.jpg")
    }
}

fn title_of(room: &Value) -> String {
    [&room["caption"], &room["title"], &room["liveStream"]["caption"], &room["gameInfo"]["name"], &room["author"]["name"]]
        .iter()
        .map(|v| v.as_str().unwrap_or_default().trim().to_string())
        .find(|s| !s.is_empty())
        .unwrap_or_default()
}

fn room_item(item: &Value, poster: &Value) -> LiveRoomItem {
    let author = &item["author"];
    LiveRoomItem {
        room_id: author.str_of("id"),
        area: item["gameInfo"].str_of("name"),
        title: title_of(item),
        cover: cover_url(poster.as_str().unwrap_or_default()),
        user_name: author.str_of("name"),
        avatar: author.str_of("avatar"),
        online: parse_count(&item["watchingCount"]),
    }
}

fn check(v: &Value) -> Result<&Value> {
    let data = &v["data"];
    let code = data.i64_of("result");
    if code != 0 && code != 1 && data["list"].is_null() {
        let msg = data.str_of("error_msg");
        bail!("快手接口暂时不可用{}", if msg.is_empty() { String::new() } else { format!("：{msg}") });
    }
    Ok(data)
}

async fn sub_categories(group: &str) -> Vec<LiveSubCategory> {
    let mut out = Vec::new();
    for page in 1..=10 {
        let req = get("/live_api/category/data").query(&[("type", group), ("page", &page.to_string()), ("size", "30")]);
        let Ok(v) = http::get_json(req).await else { break };
        let list = v["data"]["list"].as_array().cloned().unwrap_or_default();
        for item in &list {
            out.push(LiveSubCategory {
                id: item.str_of("id"),
                name: item.str_of("name"),
                parent_id: group.to_string(),
                pic: Some(item.str_of("iconUrl")).filter(|s| !s.is_empty()).or_else(|| Some(item.str_of("poster"))),
            });
        }
        if list.len() < 30 {
            break;
        }
    }
    out
}

/// `window.__INITIAL_STATE__` of a room page, with `undefined` made JSON.
fn initial_state(html: &str) -> Result<Value> {
    let marker = "window.__INITIAL_STATE__=";
    let start = html.find(marker).context("快手页面结构变了，暂时打不开")? + marker.len();
    let rest = &html[start..];
    let rest = &rest[..rest.find("</script>").unwrap_or(rest.len())];
    let fixed = rest.replace(":undefined", ":null").replace(",undefined", ",null").replace("[undefined", "[null");
    let mut stream = serde_json::Deserializer::from_str(&fixed).into_iter::<Value>();
    Ok(stream.next().context("快手页面数据为空")??)
}

#[async_trait]
impl LiveSite for Kuaishou {
    fn set_account(&self, cookie: &str, _uid: i64) {
        *USER_COOKIE.write().unwrap() = cookie.trim().to_string();
    }

    fn id(&self) -> &'static str {
        "kuaishou"
    }
    fn name(&self) -> &'static str {
        "快手直播"
    }

    async fn categories(&self) -> Result<Vec<LiveCategory>> {
        let subs = futures_util::future::join_all(GROUPS.iter().map(|(id, _)| sub_categories(id))).await;
        let out: Vec<LiveCategory> = GROUPS
            .iter()
            .zip(subs)
            .filter(|(_, s)| !s.is_empty())
            .map(|((id, name), children)| LiveCategory { id: id.to_string(), name: name.to_string(), children })
            .collect();
        ensure!(!out.is_empty(), "快手分类暂时获取不到");
        Ok(out)
    }

    async fn category_rooms(&self, category: &LiveSubCategory, page: u32) -> Result<PageResult<LiveRoomItem>> {
        let api = if category.id.len() < 7 { "/live_api/gameboard/list" } else { "/live_api/non-gameboard/list" };
        let req = get(api).query(&[
            ("filterType", "0"),
            ("pageSize", "20"),
            ("gameId", category.id.as_str()),
            ("page", &page.to_string()),
        ]);
        let v = http::get_json(req).await?;
        let data = check(&v)?;
        let items: Vec<LiveRoomItem> = data["list"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|i| room_item(i, &i["poster"]))
            .filter(|r| !r.room_id.is_empty())
            .collect();
        Ok(PageResult { has_more: items.len() >= 20, items })
    }

    async fn recommend_rooms(&self, page: u32) -> Result<PageResult<LiveRoomItem>> {
        if page > 1 {
            return Ok(PageResult { has_more: false, items: vec![] });
        }
        let v = http::get_json(get("/live_api/home/list")).await?;
        let data = check(&v)?;
        let mut items = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for group in data["list"].as_array().into_iter().flatten() {
            for sub in group["gameLiveInfo"].as_array().into_iter().flatten() {
                for live in sub["liveInfo"].as_array().into_iter().flatten() {
                    let r = room_item(live, &live["poster"]);
                    if !r.room_id.is_empty() && seen.insert(r.room_id.clone()) {
                        items.push(r);
                    }
                }
            }
        }
        items.sort_by_key(|r| std::cmp::Reverse(r.online));
        Ok(PageResult { has_more: false, items })
    }

    async fn search_rooms(&self, keyword: &str, page: u32) -> Result<PageResult<LiveRoomItem>> {
        // The live-stream search needs a login; the author search doesn't.
        let anchors = self.search_anchors(keyword, page).await?;
        Ok(PageResult {
            has_more: anchors.has_more,
            items: anchors
                .items
                .into_iter()
                .filter(|a| a.live_status)
                .map(|a| LiveRoomItem {
                    title: format!("{} 的直播间", a.user_name),
                    room_id: a.room_id,
                    area: String::new(),
                    cover: String::new(),
                    avatar: a.avatar,
                    user_name: a.user_name,
                    online: 0,
                })
                .collect(),
        })
    }

    async fn search_anchors(&self, keyword: &str, page: u32) -> Result<PageResult<LiveAnchorItem>> {
        let req = get("/live_api/search/author")
            .query(&[("keyword", keyword), ("page", &page.to_string()), ("lssid", "")])
            .header("Referer", format!("{BASE}/search?keyword={}", urlencoding::encode(keyword)));
        let v = http::get_json(req).await?;
        let data = check(&v)?;
        let items: Vec<LiveAnchorItem> = data["list"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|a| LiveAnchorItem {
                room_id: a.str_of("id"),
                user_name: a.str_of("name"),
                avatar: a.str_of("avatar"),
                live_status: a["living"].as_bool().unwrap_or(false),
            })
            .filter(|a| !a.room_id.is_empty())
            .collect();
        Ok(PageResult { has_more: !items.is_empty(), items })
    }

    async fn room_detail(&self, room_id: &str) -> Result<LiveRoomDetail> {
        let room_id = room_id.trim();
        let req = get(&format!("/u/{room_id}"))
            .header("Accept", "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8");
        let html = http::get_text(req).await?;
        let state = initial_state(&html)?;
        let rooms = state["liveroom"]["playList"].as_array().cloned().unwrap_or_default();
        // Prefer the entry for this author that is live.
        let room = rooms
            .iter()
            .filter(|r| r["author"].str_of("id") == room_id || rooms.len() == 1)
            .max_by_key(|r| r["isLiving"].as_bool().unwrap_or(false) || !r["liveStream"].str_of("id").is_empty());
        let Some(room) = room else {
            ensure!(html.contains("liveroom"), "没有找到这个快手直播间");
            return Ok(LiveRoomDetail {
                room_id: room_id.to_string(),
                title: String::new(),
                cover: String::new(),
                user_name: String::new(),
                user_avatar: String::new(),
                online: 0,
                introduction: String::new(),
                notice: String::new(),
                status: false,
                url: format!("{BASE}/u/{room_id}"),
                category_id: None,
                category_name: None,
                category_parent_id: None,
                category_parent_name: None,
                category_pic: None,
                data: Value::Null,
                danmaku_data: Value::Null,
            });
        };
        let author = &room["author"];
        let stream = &room["liveStream"];
        let live = room["isLiving"].as_bool().unwrap_or(false) || !stream.str_of("id").is_empty();
        let game = &room["gameInfo"];
        let author_id = Some(author.str_of("id")).filter(|s| !s.is_empty()).unwrap_or_else(|| room_id.to_string());
        let stream_id = stream.str_of("id");
        // Danmaku credentials: on the page for logged-in visitors, otherwise
        // from the websocketinfo endpoint (which also wants a login).
        let ws = &room["websocketInfo"];
        let mut token = Some(state["liveroom"].str_of("token")).filter(|t| !t.is_empty()).unwrap_or_else(|| ws.str_of("token"));
        let mut urls = ws_urls(&state["liveroom"]["websocketUrls"]);
        if urls.is_empty() {
            urls = ws_urls(if ws["websocketUrls"].is_null() { &ws["webSocketAddresses"] } else { &ws["websocketUrls"] });
        }
        if live && !stream_id.is_empty() && (token.is_empty() || urls.is_empty()) && !user_cookie().trim().is_empty() {
            if let Ok((t, u)) = websocket_info(&author_id, &stream_id).await {
                if token.is_empty() {
                    token = t;
                }
                if urls.is_empty() {
                    urls = u;
                }
            }
        }
        Ok(LiveRoomDetail {
            room_id: Some(author.str_of("id")).filter(|s| !s.is_empty()).unwrap_or_else(|| room_id.to_string()),
            title: title_of(room),
            cover: cover_url(&stream.str_of("poster")),
            user_name: author.str_of("name"),
            user_avatar: author.str_of("avatar"),
            online: if live { parse_count(if room["watchingCount"].is_null() { &game["watchingCount"] } else { &room["watchingCount"] }) } else { 0 },
            introduction: author.str_of("description"),
            notice: String::new(),
            status: live,
            url: format!("{BASE}/u/{room_id}"),
            category_id: Some(game.str_of("id")).filter(|s| !s.is_empty()),
            category_name: Some(game.str_of("name")).filter(|s| !s.is_empty()),
            category_parent_id: None,
            category_parent_name: None,
            category_pic: None,
            data: if live { stream["playUrls"].clone() } else { Value::Null },
            danmaku_data: json!({
                "room_id": author_id,
                "live_stream_id": stream_id,
                "token": token,
                "urls": urls,
                "exp_tag": stream.str_of("expTag"),
                "attach": room.str_of("expTag"),
            }),
        })
    }

    async fn live_status(&self, room_id: &str) -> Result<bool> {
        Ok(self.room_detail(room_id).await?.status)
    }

    async fn play_qualities(&self, detail: &LiveRoomDetail) -> Result<Vec<LivePlayQuality>> {
        // playUrls is {h264: {...}} on room pages and [{...}] in lists.
        let set = if detail.data.is_array() { &detail.data[0] } else { &detail.data["h264"] };
        let mut reps: Vec<Value> = set["adaptationSet"]["representation"].as_array().cloned().unwrap_or_default();
        reps.sort_by_key(|r| std::cmp::Reverse(r.i64_of("level")));
        Ok(reps
            .iter()
            .filter(|r| !r.str_of("url").is_empty())
            .map(|r| LivePlayQuality { quality: r.str_of("name"), data: json!([r.str_of("url")]) })
            .collect())
    }

    async fn play_urls(&self, _detail: &LiveRoomDetail, quality: &LivePlayQuality) -> Result<LivePlayUrl> {
        let urls: Vec<String> = serde_json::from_value(quality.data.clone()).unwrap_or_default();
        ensure!(!urls.is_empty(), "没有可用的播放地址");
        let mut headers = std::collections::HashMap::new();
        headers.insert("User-Agent".to_string(), UA.to_string());
        headers.insert("Referer".to_string(), format!("{BASE}/"));
        Ok(LivePlayUrl { urls, headers, ..Default::default() })
    }

    fn danmaku(&self, detail: &LiveRoomDetail) -> Result<DanmakuSession> {
        let d = &detail.danmaku_data;
        let token = d.str_of("token");
        let urls: Vec<String> = ws_urls(&d["urls"]);
        let stream_id = d.str_of("live_stream_id");
        if token.is_empty() || urls.is_empty() || stream_id.is_empty() {
            if user_cookie().trim().is_empty() {
                bail!("快手弹幕需要登录：请在 设置 → 账号 里配置快手 Cookie");
            }
            bail!("快手没有给出弹幕凭证，Cookie 可能已失效，请重新配置");
        }
        let page_id: String = {
            const CHARS: &[u8] = b"useandom-26T198340PX75pxJACKVERYMINDBUSHWOLF_GQZbfghjklqvwyzrict";
            let mut rng = rand::rng();
            (0..16).map(|_| CHARS[rand::Rng::random_range(&mut rng, 0..CHARS.len())] as char).collect()
        };
        let mut join = Writer::default();
        join.str(1, &token).str(2, &stream_id).u64(3, 0).u64(4, 0);
        for (field, v) in [(5, d.str_of("exp_tag")), (6, d.str_of("attach")), (7, page_id)] {
            if !v.is_empty() {
                join.str(field, &v);
            }
        }
        let mut headers = vec![
            ("User-Agent".to_string(), UA.to_string()),
            ("Origin".to_string(), BASE.to_string()),
            ("Referer".to_string(), format!("{BASE}/u/{}", d.str_of("room_id"))),
        ];
        let c = user_cookie();
        if !c.trim().is_empty() {
            headers.push(("Cookie".into(), c));
        }
        Ok(danmaku::spawn(WsSpec {
            url: urls[0].clone(),
            headers,
            join: vec![Frame::Binary(socket_message(200, &join.0))],
            heartbeat: Some((
                Duration::from_secs(20),
                Frame::Fresh(std::sync::Arc::new(|| {
                    let mut w = Writer::default();
                    w.u64(1, http::now_ms() as u64);
                    socket_message(1, &w.0)
                })),
            )),
            decode: Box::new(decode_socket),
            replies: None,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comment_feed_decodes() {
        let mut user = Writer::default();
        user.str(2, "观众");
        let mut feed = Writer::default();
        feed.bytes(2, &user.0).str(3, "你好").str(6, "#FF8000");
        let mut hidden = Writer::default();
        hidden.bytes(2, &user.0).str(3, "藏起来").u64(7, 2);
        let mut push = Writer::default();
        push.bytes(5, &feed.0).bytes(5, &hidden.0);
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        std::io::Write::write_all(&mut gz, &push.0).unwrap();
        let mut outer = Writer::default();
        outer.u64(1, 310).u64(2, 2).bytes(3, &gz.finish().unwrap());
        let msgs = decode_socket(&outer.0);
        assert_eq!(msgs.len(), 1);
        match &msgs[0] {
            LiveMessage::Chat { user_name, message, color } => {
                assert_eq!((user_name.as_str(), message.as_str()), ("观众", "你好"));
                assert_eq!((color.0, color.1, color.2), (255, 128, 0));
            }
            _ => panic!(),
        }
        assert_eq!(kww("a=1; kwfv1=x%2By"), "x+y###ssrc");
    }

    #[test]
    fn counts_and_covers() {
        assert_eq!(parse_count(&json!("1.5万")), 15000);
        assert_eq!(parse_count(&json!("321")), 321);
        assert_eq!(parse_count(&json!(7)), 7);
        assert_eq!(cover_url("https://a/b~1"), "https://a/b~1.jpg");
        assert_eq!(cover_url("https://a/b.webp"), "https://a/b.webp");
    }

    #[test]
    fn initial_state_with_undefined() {
        let html = r#"<script>window.__INITIAL_STATE__={"a":undefined,"b":[1,undefined],"c":"x;y"};(function(){})</script>"#;
        let v = initial_state(html).unwrap();
        assert!(v["a"].is_null());
        assert_eq!(v["c"], "x;y");
    }
}
