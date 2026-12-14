//! 虎牙直播. Ported from simple_live_core/lib/src/huya_site.dart.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use async_trait::async_trait;
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use md5::{Digest, Md5};
use rand::Rng;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::danmaku::{self, DanmakuSession, Frame, WsSpec};
use crate::http::{self, client, now_ms, value_i64, JsonExt};
use crate::model::*;
use crate::site::LiveSite;
use crate::tars::{self, TarsStruct, TarsValue, TarsWriter};

const PAGE_UA: &str = "Mozilla/5.0 (Linux; Android 11; Pixel 5) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/90.0.4430.91 Mobile Safari/537.36 Edg/117.0.0.0";
pub const HYSDK_UA: &str =
    "HYSDK(Windows, 30000002)_APP(pc_exe&7060000&official)_SDK(trans&2.32.3.5646)";
const WUP_URL: &str = "http://wup.huya.com";
const DANMAKU_URL: &str = "wss://cdnws.api.huya.com";

const BUSS_TYPES: [(&str, &str); 4] = [("1", "网游"), ("2", "单机"), ("8", "娱乐"), ("3", "手游")];

#[derive(Debug, Clone, Serialize, Deserialize)]
struct HuyaLine {
    line: String,
    stream_name: String,
    flv_anti_code: String,
    cdn_type: String,
    presenter_uid: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct HuyaBitRate {
    name: String,
    bit_rate: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct HuyaUrlData {
    lines: Vec<HuyaLine>,
    bit_rates: Vec<HuyaBitRate>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct HuyaDanmakuArgs {
    ayyuid: i64,
    top_sid: i64,
    sub_sid: i64,
}

pub struct Huya {
    categories_cache: Mutex<Option<(Instant, Vec<LiveCategory>)>>,
}

impl Default for Huya {
    fn default() -> Self {
        Self::new()
    }
}

impl Huya {
    pub fn new() -> Self {
        Self { categories_cache: Mutex::new(None) }
    }

    fn headers(req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        req.header("Origin", "https://m.huya.com/")
            .header("Referer", "https://m.huya.com/")
            .header("User-Agent", HYSDK_UA)
    }

    async fn sub_categories(&self, buss_type: &str) -> Result<Vec<LiveSubCategory>> {
        let v = http::get_json(
            client()
                .get("https://live.cdn.huya.com/liveconfig/game/bussLive")
                .query(&[("bussType", buss_type)]),
        )
        .await?;
        let mut out = vec![];
        for item in v["data"].as_array().into_iter().flatten() {
            let gid = match &item["gid"] {
                Value::Object(o) => o
                    .get("value")
                    .map(|v| v.as_str().map(str::to_owned).unwrap_or_else(|| v.to_string()))
                    .unwrap_or_default()
                    .split(',')
                    .next()
                    .unwrap_or_default()
                    .to_string(),
                Value::Number(n) => n.as_f64().map(|f| (f as i64).to_string()).unwrap_or_default(),
                _ => item.str_of("gid"),
            };
            out.push(LiveSubCategory {
                pic: Some(format!("https://huyaimg.msstatic.com/cdnimage/game/{gid}-MS.jpg")),
                id: gid,
                name: item.str_of("gameFullName"),
                parent_id: buss_type.to_string(),
            });
        }
        Ok(out)
    }

    async fn live_list(&self, game_id: Option<&str>, page: u32) -> Result<PageResult<LiveRoomItem>> {
        let mut q = vec![
            ("m", "LiveList".to_string()),
            ("do", "getLiveListByPage".to_string()),
            ("tagAll", "0".to_string()),
            ("page", page.to_string()),
        ];
        if let Some(g) = game_id {
            q.push(("gameId", g.to_string()));
        }
        let v = http::get_json(client().get("https://www.huya.com/cache.php").query(&q)).await?;
        let data = &v["data"];
        let items = data["datas"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|item| LiveRoomItem {
                room_id: item.str_of("profileRoom"),
                area: item.str_of("gameFullName"),
                title: non_empty(item.str_of("introduction"), || item.str_of("roomName")),
                cover: cover(item.str_of("screenshot")),
                user_name: item.str_of("nick"),
                avatar: item.str_of("avatar180"),
                online: item.i64_of("totalCount"),
            })
            .collect();
        let has_more = data.i64_of("page") < data.i64_of("totalPage");
        Ok(PageResult { has_more, items })
    }

    async fn search(&self, keyword: &str, page: u32, v: &str) -> Result<(Vec<Value>, bool, &'static str)> {
        // `start` is not an offset: the API returns the first start+rows items,
        // capped server-side. Ask for page*20 rows and slice the last page.
        const PAGE: usize = 20;
        let key: &'static str = if v == "4" { "3" } else { "1" };
        let rows = (page as usize * PAGE).to_string();
        let res = http::get_json(client().get("https://search.cdn.huya.com/").query(&[
            ("m", "Search"),
            ("do", "getSearchContent"),
            ("q", keyword),
            ("uid", "0"),
            ("v", v),
            ("typ", "-5"),
            ("livestate", "0"),
            ("rows", &rows),
            ("start", "0"),
        ]))
        .await?;
        let r = &res["response"][key];
        let docs: Vec<Value> = r["docs"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .skip((page as usize - 1) * PAGE)
            .collect();
        let has_more = r.i64_of("numFound") > (page as usize * PAGE) as i64;
        Ok((docs, has_more, key))
    }

    async fn room_info(&self, room_id: &str) -> Result<(Value, i64, i64)> {
        static RE_INIT: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"window\.HNF_GLOBAL_INIT.=.\{[\s\S]*?\}[\s\S]*?</script>").unwrap()
        });
        static RE_PREFIX: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"window\.HNF_GLOBAL_INIT.=.").unwrap());
        static RE_FUNC: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"function.*?\(.*?\).\{[\s\S]*?\}").unwrap());
        static RE_TOP: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r#"lChannelId":([0-9]+)"#).unwrap());
        static RE_SUB: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r#"lSubChannelId":([0-9]+)"#).unwrap());

        let html = http::get_text(
            client().get(format!("https://m.huya.com/{room_id}")).header("User-Agent", PAGE_UA),
        )
        .await?;
        let block = RE_INIT
            .find(&html)
            .ok_or_else(|| anyhow!("虎牙页面数据结构变更或访问受限，请稍后重试"))?
            .as_str();
        let json_text = RE_PREFIX.replace(block, "").replace("</script>", "");
        let json_text = RE_FUNC.replace_all(&json_text, "\"\"");
        let obj: Value = serde_json::from_str(json_text.trim().trim_end_matches(';'))
            .context("虎牙房间数据解析失败")?;

        let capture = |re: &Regex| {
            re.captures(&html)
                .and_then(|c| c[1].parse::<i64>().ok())
                .filter(|v| *v > 0)
        };
        let top = capture(&RE_TOP)
            .unwrap_or_else(|| first_positive_by_keys(&obj, &["lchannelid", "channelid"], 0));
        let sub = capture(&RE_SUB)
            .unwrap_or_else(|| first_positive_by_keys(&obj, &["lsubchannelid", "subchannelid"], 0));
        Ok((obj, top, sub))
    }

    async fn cdn_token(&self, stream: &str) -> Result<String> {
        let body = tars::tup_encode("liveui", "getCdnTokenInfoEx", |w| {
            w.string(0, "") // sFlvUrl
                .string(1, stream)
                .int(2, 0) // iLoopTime
                .struct_with(3, |w| user_id(w, "pc_exe&7060000&official"))
                .int(4, 66); // iAppId
        });
        let rsp = tup_post(body).await?;
        Ok(rsp.string(0)) // sFlvToken
    }

    async fn headline_messages(&self, pid: i64) -> Result<Vec<LiveSuperChat>> {
        let body = tars::tup_encode("wupui", "getHeadLineMessageBoard", |w| {
            w.int(0, pid)
                .string(1, "")
                .struct_with(2, |w| user_id(w, HYSDK_UA))
                .int(3, 0)
                .int(4, 10);
        });
        let rsp = tup_post(body).await?;
        let panel = rsp.strukt(1);
        let now = now_ms();
        let mut out = vec![];
        for item in panel.list(1) {
            let TarsValue::Struct(item) = item else { continue };
            let content = item.string(1).trim().to_string();
            let (total, countdown) = (item.int(4), item.int(5));
            let remaining = if countdown > 0 { countdown } else { total };
            if content.is_empty() || remaining <= 0 {
                continue;
            }
            let total = if total > 0 { total } else { remaining };
            let (cost, cost_pay) = (item.int(2), item.int(12));
            let price = if cost > 0 {
                cost
            } else if cost_pay > 0 {
                ((cost_pay as f64 / 100.0).round() as i64).max(1)
            } else {
                0
            };
            let end = now + remaining.max(1) * 1000;
            let user = item.strukt(0);
            out.push(LiveSuperChat {
                id: (item.int(9) > 0).then(|| item.int(9).to_string()),
                user_name: user.string(1).trim().to_string(),
                face: user.string(2),
                message: content,
                price,
                start_time: end - total.max(1) * 1000,
                end_time: end,
                background_color: "#FED7AA".into(),
                background_bottom_color: "#F97316".into(),
            });
        }
        Ok(out)
    }
}

fn user_id(w: &mut TarsWriter, ua: &str) {
    w.int(0, 0) // lUid
        .string(1, "")
        .string(2, "")
        .string(3, ua) // sHuYaUA
        .string(4, "")
        .int(5, 0)
        .string(6, "")
        .string(7, "");
}

async fn tup_post(body: Vec<u8>) -> Result<TarsStruct> {
    let resp = Huya::headers(client().post(WUP_URL))
        .header("Content-Type", "application/x-wup")
        .body(body)
        .send()
        .await?
        .error_for_status()?;
    tars::tup_decode(&resp.bytes().await?)
}

fn non_empty(s: String, fallback: impl FnOnce() -> String) -> String {
    if s.is_empty() {
        fallback()
    } else {
        s
    }
}

fn cover(mut url: String) -> String {
    if !url.contains('?') {
        url.push_str("?x-oss-process=style/w338_h190&");
    }
    url
}

fn first_positive_by_keys(v: &Value, keys: &[&str], depth: u32) -> i64 {
    if depth > 8 {
        return 0;
    }
    match v {
        Value::Object(m) => {
            for (k, val) in m {
                if keys.contains(&k.to_lowercase().as_str()) {
                    let n = value_i64(Some(val));
                    if n > 0 {
                        return n;
                    }
                }
            }
            m.values().map(|x| first_positive_by_keys(x, keys, depth + 1)).find(|n| *n > 0).unwrap_or(0)
        }
        Value::Array(a) => {
            a.iter().map(|x| first_positive_by_keys(x, keys, depth + 1)).find(|n| *n > 0).unwrap_or(0)
        }
        _ => 0,
    }
}

/// Lower 32 bits rotated left by 8, upper bits unchanged.
fn rotl64(t: i64) -> i64 {
    let low = (t as u64) & 0xFFFF_FFFF;
    let rotated = ((low << 8) | (low >> 24)) & 0xFFFF_FFFF;
    (((t as u64) & !0xFFFF_FFFFu64) | rotated) as i64
}

fn md5_hex(s: &str) -> String {
    format!("{:x}", Md5::digest(s.as_bytes()))
}

/// Turn the token returned by getCdnTokenInfoEx into the signed query string.
fn build_anti_code(stream: &str, presenter_uid: i64, anti_code: &str) -> String {
    let map: HashMap<String, String> = url::form_urlencoded::parse(anti_code.as_bytes())
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    let Some(fm_raw) = map.get("fm") else {
        return anti_code.to_string();
    };
    let ctype = map.get("ctype").cloned().unwrap_or_else(|| "huya_pc_exe".into());
    let platform_id: i64 = map.get("t").and_then(|t| t.parse().ok()).unwrap_or(0);
    let is_wap = platform_id == 103;
    let seq_id = presenter_uid + now_ms();
    let secret_hash = md5_hex(&format!("{seq_id}|{ctype}|{platform_id}"));
    let convert_uid = rotl64(presenter_uid);
    let calc_uid = if is_wap { presenter_uid } else { convert_uid };

    let fm = urlencoding::decode(fm_raw).map(|c| c.into_owned()).unwrap_or_else(|_| fm_raw.clone());
    let prefix = B64
        .decode(fm.as_bytes())
        .ok()
        .and_then(|b| String::from_utf8(b).ok())
        .unwrap_or_default()
        .split('_')
        .next()
        .unwrap_or_default()
        .to_string();
    let ws_time = map.get("wsTime").cloned().unwrap_or_default();
    let ws_secret = md5_hex(&format!("{prefix}_{calc_uid}_{stream}_{secret_hash}_{ws_time}"));

    let mut parts = vec![
        format!("wsSecret={ws_secret}"),
        format!("wsTime={ws_time}"),
        format!("seqid={seq_id}"),
        format!("ctype={ctype}"),
        "ver=1".into(),
        format!("fs={}", map.get("fs").cloned().unwrap_or_default()),
        format!("fm={}", urlencoding::encode(fm_raw)),
        format!("t={platform_id}"),
    ];
    if is_wap {
        let mut rng = rand::rng();
        let ct = ((i64::from_str_radix(&ws_time, 16).unwrap_or(0) as f64 + rng.random::<f64>()) * 1000.0) as i64;
        let uuid = ((((ct as f64) % 1e10) + rng.random::<f64>()) * 1e3 % 4294967295.0) as i64;
        parts.push(format!("uid={presenter_uid}"));
        parts.push(format!("uuid={uuid}"));
    } else {
        parts.push(format!("u={convert_uid}"));
    }
    parts.join("&")
}

fn decode_danmaku(data: &[u8]) -> Vec<LiveMessage> {
    let Ok(outer) = TarsStruct::decode(data) else { return vec![] };
    if outer.int(0) != 7 {
        return vec![];
    }
    let Ok(push) = TarsStruct::decode(outer.bytes(1)) else { return vec![] };
    match push.int(1) {
        1400 => {
            let Ok(msg) = TarsStruct::decode(push.bytes(2)) else { return vec![] };
            vec![LiveMessage::Chat {
                user_name: msg.strukt(0).string(2),
                message: msg.string(3),
                color: Rgb::from_int(msg.strukt(6).int(0)),
            }]
        }
        8006 => {
            let Ok(s) = TarsStruct::decode(push.bytes(2)) else { return vec![] };
            vec![LiveMessage::Online(s.int(0))]
        }
        _ => vec![],
    }
}

fn join_frame(ayyuid: i64, tid: i64, sid: i64) -> Vec<u8> {
    let mut inner = TarsWriter::new();
    inner
        .int(0, ayyuid)
        .bool(1, true)
        .string(2, "")
        .string(3, "")
        .int(4, tid)
        .int(5, sid)
        .int(6, 0)
        .int(7, 0);
    let mut w = TarsWriter::new();
    w.int(0, 1).bytes(1, &inner.into_bytes());
    w.into_bytes()
}

#[async_trait]
impl LiveSite for Huya {
    fn id(&self) -> &'static str {
        "huya"
    }
    fn name(&self) -> &'static str {
        "虎牙直播"
    }

    async fn categories(&self) -> Result<Vec<LiveCategory>> {
        if let Some((at, cats)) = &*self.categories_cache.lock().unwrap() {
            if at.elapsed() < Duration::from_secs(15 * 60) {
                return Ok(cats.clone());
            }
        }
        let subs = futures_util::future::try_join_all(
            BUSS_TYPES.iter().map(|(id, _)| self.sub_categories(id)),
        )
        .await?;
        let cats: Vec<LiveCategory> = BUSS_TYPES
            .iter()
            .zip(subs)
            .map(|((id, name), children)| LiveCategory {
                id: id.to_string(),
                name: name.to_string(),
                children,
            })
            .collect();
        *self.categories_cache.lock().unwrap() = Some((Instant::now(), cats.clone()));
        Ok(cats)
    }

    async fn category_rooms(&self, category: &LiveSubCategory, page: u32) -> Result<PageResult<LiveRoomItem>> {
        self.live_list(Some(&category.id), page).await
    }

    async fn recommend_rooms(&self, page: u32) -> Result<PageResult<LiveRoomItem>> {
        self.live_list(None, page).await
    }

    async fn search_rooms(&self, keyword: &str, page: u32) -> Result<PageResult<LiveRoomItem>> {
        let (docs, has_more, _) = self.search(keyword, page, "4").await?;
        let items = docs
            .iter()
            .map(|d| LiveRoomItem {
                room_id: d.str_of("room_id"),
                area: d.str_of("gameName"),
                title: non_empty(d.str_of("game_introduction"), || d.str_of("game_roomName")),
                cover: cover(d.str_of("game_screenshot")),
                user_name: d.str_of("game_nick"),
                // Room results carry the avatar as game_imgUrl; anchor results as game_avatarUrl180.
                avatar: non_empty(d.str_of("game_imgUrl"), || d.str_of("game_avatarUrl180")),
                online: d.i64_of("game_total_count"),
            })
            .collect();
        Ok(PageResult { has_more, items })
    }

    async fn search_anchors(&self, keyword: &str, page: u32) -> Result<PageResult<LiveAnchorItem>> {
        let (docs, has_more, _) = self.search(keyword, page, "1").await?;
        let items = docs
            .iter()
            .map(|d| LiveAnchorItem {
                room_id: d.str_of("room_id"),
                avatar: d.str_of("game_avatarUrl180"),
                user_name: d.str_of("game_nick"),
                live_status: d["gameLiveOn"].as_bool().unwrap_or(false),
            })
            .collect();
        Ok(PageResult { has_more, items })
    }

    async fn room_detail(&self, room_id: &str) -> Result<LiveRoomDetail> {
        let (info, top_sid, sub_sid) = self.room_info(room_id).await?;
        let live = &info["roomInfo"]["tLiveInfo"];
        let profile = &info["roomInfo"]["tProfileInfo"];
        if !live.is_object() || !profile.is_object() {
            return Err(anyhow!("没有找到这个虎牙房间，房间号可能有误"));
        }
        let presenter_uid = if top_sid > 0 { top_sid } else { sub_sid };
        let stream_info = &live["tLiveStreamInfo"];

        let lines = stream_info["vStreamInfo"]["value"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|i| !i.str_of("sFlvUrl").is_empty())
            .map(|i| HuyaLine {
                line: i.str_of("sFlvUrl"),
                stream_name: i.str_of("sStreamName"),
                flv_anti_code: i.str_of("sFlvAntiCode"),
                cdn_type: i.str_of("sCdnType"),
                presenter_uid,
            })
            .collect();
        let bit_rates = stream_info["vBitRateInfo"]["value"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|i| !i.str_of("sDisplayName").contains("HDR"))
            .map(|i| HuyaBitRate { name: i.str_of("sDisplayName"), bit_rate: i.i64_of("iBitRate") })
            .collect();

        let gid = [live.i64_of("iGid"), live.i64_of("iGameId")].into_iter().find(|v| *v > 0);
        let buss = live.i64_of("iBussType");
        let category_name = live.str_of("sGameFullName").trim().to_string();

        Ok(LiveRoomDetail {
            room_id: live.str_of("lProfileRoom"),
            title: non_empty(live.str_of("sIntroduction"), || live.str_of("sRoomName")),
            cover: live.str_of("sScreenshot"),
            user_name: profile.str_of("sNick"),
            user_avatar: profile.str_of("sAvatar180"),
            online: live.i64_of("lTotalCount"),
            introduction: live.str_of("sIntroduction"),
            notice: info.str_of("welcomeText"),
            status: info["roomInfo"].i64_of("eLiveStatus") == 2,
            url: format!("https://www.huya.com/{room_id}"),
            category_id: gid.map(|g| g.to_string()),
            category_name: (!category_name.is_empty()).then_some(category_name),
            category_parent_id: (buss > 0).then(|| buss.to_string()),
            category_parent_name: BUSS_TYPES
                .iter()
                .find(|(id, _)| *id == buss.to_string())
                .map(|(_, n)| n.to_string()),
            category_pic: gid.map(|g| format!("https://huyaimg.msstatic.com/cdnimage/game/{g}-MS.jpg")),
            data: serde_json::to_value(HuyaUrlData { lines, bit_rates })?,
            danmaku_data: serde_json::to_value(HuyaDanmakuArgs {
                ayyuid: live.i64_of("lYyid"),
                top_sid,
                sub_sid,
            })?,
        })
    }

    async fn live_status(&self, room_id: &str) -> Result<bool> {
        let (info, _, _) = self.room_info(room_id).await?;
        Ok(info["roomInfo"].i64_of("eLiveStatus") == 2)
    }

    async fn play_qualities(&self, detail: &LiveRoomDetail) -> Result<Vec<LivePlayQuality>> {
        let mut data: HuyaUrlData = serde_json::from_value(detail.data.clone())?;
        if data.bit_rates.is_empty() {
            data.bit_rates = vec![
                HuyaBitRate { name: "原画".into(), bit_rate: 0 },
                HuyaBitRate { name: "高清".into(), bit_rate: 2000 },
            ];
        }
        // Some rooms list the same quality twice (e.g. two "蓝光6M"); show it once.
        let mut seen = std::collections::HashSet::new();
        Ok(data
            .bit_rates
            .iter()
            .filter(|b| seen.insert(b.name.clone()))
            .map(|b| LivePlayQuality {
                quality: b.name.clone(),
                data: json!({ "lines": data.lines, "bit_rate": b.bit_rate }),
            })
            .collect())
    }

    async fn play_urls(&self, _detail: &LiveRoomDetail, quality: &LivePlayQuality) -> Result<LivePlayUrl> {
        let lines: Vec<HuyaLine> = serde_json::from_value(quality.data["lines"].clone())?;
        let bit_rate = quality.data.i64_of("bit_rate");
        let mut urls = vec![];
        for line in &lines {
            let token = match self.cdn_token(&line.stream_name).await {
                Ok(t) if !t.is_empty() => t,
                // Fall back to the page's own anticode if the token call fails.
                _ => line.flv_anti_code.clone(),
            };
            let anti = build_anti_code(&line.stream_name, line.presenter_uid, &token);
            let mut url = format!("{}/{}.flv?{}&codec=264", line.line, line.stream_name, anti);
            if bit_rate > 0 {
                url.push_str(&format!("&ratio={bit_rate}"));
            }
            urls.push(url);
        }
        Ok(LivePlayUrl {
            urls,
            headers: HashMap::from([("user-agent".to_string(), HYSDK_UA.to_string())]),
            ..Default::default()
        })
    }

    async fn super_chats(&self, detail: &LiveRoomDetail) -> Result<Vec<LiveSuperChat>> {
        let args: HuyaDanmakuArgs = serde_json::from_value(detail.danmaku_data.clone())?;
        let mut pids: Vec<i64> = vec![args.top_sid, args.sub_sid];
        if let Ok(r) = detail.room_id.parse::<i64>() {
            pids.push(r);
        }
        pids.retain(|p| *p > 0);
        pids.dedup();
        for pid in pids {
            match self.headline_messages(pid).await {
                Ok(m) if !m.is_empty() => return Ok(m),
                Ok(_) => {}
                Err(e) => tracing::debug!("huya headline pid={pid}: {e}"),
            }
        }
        Ok(vec![])
    }

    fn danmaku(&self, detail: &LiveRoomDetail) -> Result<DanmakuSession> {
        let a: HuyaDanmakuArgs = serde_json::from_value(detail.danmaku_data.clone())?;
        // The original client passes topSid for both tid and sid.
        let join = join_frame(a.ayyuid, a.top_sid, a.top_sid);
        Ok(danmaku::spawn(WsSpec {
            url: DANMAKU_URL.into(),
            headers: vec![],
            join: vec![Frame::Binary(join)],
            heartbeat: Some((Duration::from_secs(60), Frame::Binary(B64.decode("ABQdAAwsNgBM")?))),
            decode: Box::new(decode_danmaku),
            replies: None,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotl64_matches_dart() {
        assert_eq!(rotl64(0x1234_5678), 0x3456_7812);
        assert_eq!(rotl64(0x1_0000_00FF), 0x1_0000_FF00);
    }
}
