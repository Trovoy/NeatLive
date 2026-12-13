//! IPTV playlists (M3U or the "name,url" TXT format). Not a website: each
//! channel's stream URL doubles as its room id, so follows and history work.

use std::collections::HashMap;
use std::sync::{LazyLock, RwLock};

use anyhow::{bail, Context, Result};
use async_trait::async_trait;
use regex::Regex;
use serde_json::Value;

use crate::danmaku::DanmakuSession;
use crate::http::client;
use crate::model::*;
use crate::site::LiveSite;

pub const DEFAULT_GROUP: &str = "未分组";

#[derive(Debug, Clone, PartialEq)]
pub struct Channel {
    pub name: String,
    pub group: String,
    pub logo: String,
    pub url: String,
}

/// Parse an M3U playlist, or the TXT format with "分组,#genre#" headers.
/// `base` resolves relative entries of a remote playlist.
pub fn parse(content: &str, base: Option<&str>) -> Vec<Channel> {
    static ATTR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"([a-zA-Z0-9-]+)="([^"]*)""#).unwrap());
    let base = base.and_then(|b| url::Url::parse(b).ok());
    let resolve = |s: &str| -> String {
        let s = s.trim();
        if s.is_empty() || s.contains("://") {
            return s.to_string();
        }
        base.as_ref().and_then(|b| b.join(s).ok()).map(|u| u.to_string()).unwrap_or_else(|| s.to_string())
    };
    let content = content.trim_start_matches('\u{feff}');
    let mut out = Vec::new();
    if !content.contains("#EXTM3U") && content.contains("#genre#") {
        let mut group = DEFAULT_GROUP.to_string();
        for line in content.lines().map(str::trim).filter(|l| !l.is_empty()) {
            if line.ends_with("#genre#") {
                group = line.trim_end_matches("#genre#").trim_end_matches([',', '，', ' ']).trim().to_string();
                continue;
            }
            let Some((name, url)) = line.split_once([',', '，']) else { continue };
            // One line may list several sources separated by '#'; keep the first.
            let url = resolve(url.split('#').next().unwrap_or(""));
            if name.trim().is_empty() || url.is_empty() {
                continue;
            }
            out.push(Channel { name: name.trim().into(), group: group.clone(), logo: String::new(), url });
        }
        return out;
    }
    let mut attrs: HashMap<String, String> = HashMap::new();
    let mut name = String::new();
    let mut grp = String::new();
    for line in content.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if line.starts_with("#EXTINF") {
            attrs = ATTR.captures_iter(line).map(|c| (c[1].to_string(), c[2].to_string())).collect();
            // The name follows the last comma outside quotes.
            let mut quoted = false;
            let mut comma = None;
            for (i, ch) in line.char_indices() {
                match ch {
                    '"' => quoted = !quoted,
                    ',' if !quoted => comma = Some(i),
                    _ => {}
                }
            }
            name = comma.map(|i| line[i + 1..].trim().to_string()).unwrap_or_default();
            continue;
        }
        if let Some(g) = line.strip_prefix("#EXTGRP:") {
            grp = g.trim().to_string();
            continue;
        }
        if line.starts_with('#') {
            continue;
        }
        let url = resolve(line);
        let group = attrs
            .get("group-title")
            .map(|g| g.trim().to_string())
            .filter(|g| !g.is_empty())
            .or_else(|| (!grp.is_empty()).then(|| grp.clone()))
            .unwrap_or_else(|| DEFAULT_GROUP.to_string());
        out.push(Channel {
            name: if name.is_empty() { url.clone() } else { std::mem::take(&mut name) },
            group,
            logo: resolve(attrs.get("tvg-logo").map(String::as_str).unwrap_or("")),
            url,
        });
        attrs.clear();
        grp.clear();
    }
    out
}

/// Read a playlist from an http(s) URL or a local file path.
pub async fn load(source: &str) -> Result<Vec<Channel>> {
    let (text, base) = if source.starts_with("http://") || source.starts_with("https://") {
        let resp = client()
            .get(source)
            .header("user-agent", "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0 Safari/537.36")
            .send()
            .await
            .context("下载直播源失败")?
            .error_for_status()
            .context("直播源地址打不开")?;
        (resp.text().await?, Some(source))
    } else {
        let bytes = tokio::fs::read(source).await.context("读取直播源文件失败")?;
        (String::from_utf8_lossy(&bytes).into_owned(), None)
    };
    let channels = parse(&text, base);
    if channels.is_empty() {
        bail!("没有从这个直播源里读到频道，确认一下是 m3u 或 txt 格式");
    }
    Ok(channels)
}

/// Plays channels through the regular room page.
#[derive(Default)]
pub struct Iptv {
    known: RwLock<HashMap<String, Channel>>,
}

impl Iptv {
    pub fn new() -> Self {
        Self::default()
    }

    /// Remember names/logos so a room opened by URL can show them.
    pub fn remember(&self, channels: &[Channel]) {
        if let Ok(mut k) = self.known.write() {
            for c in channels {
                k.insert(c.url.clone(), c.clone());
            }
        }
    }
}

fn empty_page<T>() -> Result<PageResult<T>> {
    Ok(PageResult { has_more: false, items: vec![] })
}

#[async_trait]
impl LiveSite for Iptv {
    fn id(&self) -> &'static str {
        "iptv"
    }

    fn name(&self) -> &'static str {
        "电视"
    }

    async fn categories(&self) -> Result<Vec<LiveCategory>> {
        Ok(vec![])
    }

    async fn category_rooms(&self, _: &LiveSubCategory, _: u32) -> Result<PageResult<LiveRoomItem>> {
        empty_page()
    }

    async fn recommend_rooms(&self, _: u32) -> Result<PageResult<LiveRoomItem>> {
        empty_page()
    }

    async fn search_rooms(&self, _: &str, _: u32) -> Result<PageResult<LiveRoomItem>> {
        empty_page()
    }

    async fn search_anchors(&self, _: &str, _: u32) -> Result<PageResult<LiveAnchorItem>> {
        empty_page()
    }

    async fn room_detail(&self, room_id: &str) -> Result<LiveRoomDetail> {
        let c = self.known.read().ok().and_then(|k| k.get(room_id).cloned()).unwrap_or(Channel {
            name: "电视频道".into(),
            group: String::new(),
            logo: String::new(),
            url: room_id.into(),
        });
        Ok(LiveRoomDetail {
            room_id: room_id.into(),
            title: c.name.clone(),
            cover: String::new(),
            user_name: c.name,
            user_avatar: c.logo,
            online: 0,
            introduction: String::new(),
            notice: String::new(),
            status: true,
            url: String::new(),
            category_id: None,
            category_name: (!c.group.is_empty()).then_some(c.group),
            category_parent_id: None,
            category_parent_name: None,
            category_pic: None,
            data: Value::Null,
            danmaku_data: Value::Null,
        })
    }

    async fn live_status(&self, _: &str) -> Result<bool> {
        Ok(true)
    }

    async fn play_qualities(&self, _: &LiveRoomDetail) -> Result<Vec<LivePlayQuality>> {
        Ok(vec![LivePlayQuality { quality: "直播源".into(), data: Value::Null }])
    }

    async fn play_urls(&self, detail: &LiveRoomDetail, _: &LivePlayQuality) -> Result<LivePlayUrl> {
        Ok(LivePlayUrl { urls: vec![detail.room_id.clone()], headers: HashMap::new() })
    }

    fn danmaku(&self, _: &LiveRoomDetail) -> Result<DanmakuSession> {
        bail!("电视频道没有弹幕")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn m3u_with_attrs_and_relative_urls() {
        let text = "#EXTM3U\n#EXTINF:-1 tvg-id=\"cctv1\" tvg-logo=\"logo/1.png\" group-title=\"央视\",CCTV-1 综合\nhttp://x/1.m3u8\n#EXTINF:-1,无分组, 台\n#EXTGRP:地方\nlive/2.m3u8\n";
        let c = parse(text, Some("https://host/list/a.m3u"));
        assert_eq!(c.len(), 2);
        assert_eq!(c[0].name, "CCTV-1 综合");
        assert_eq!(c[0].group, "央视");
        assert_eq!(c[0].logo, "https://host/list/logo/1.png");
        assert_eq!(c[1].name, "台");
        assert_eq!(c[1].group, "地方");
        assert_eq!(c[1].url, "https://host/list/live/2.m3u8");
    }

    #[test]
    fn txt_with_genres() {
        let text = "央视频道,#genre#\nCCTV1,http://a/1.m3u8#http://b/1.m3u8\n卫视，#genre#\n湖南卫视,http://a/hn.m3u8\n坏行\n";
        let c = parse(text, None);
        assert_eq!(c.len(), 2);
        assert_eq!(c[0], Channel { name: "CCTV1".into(), group: "央视频道".into(), logo: String::new(), url: "http://a/1.m3u8".into() });
        assert_eq!(c[1].group, "卫视");
    }
}
