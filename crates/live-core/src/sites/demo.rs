//! Demo data for screenshots (debug builds only): every platform tab shows the
//! same made-up rooms, streamers and chat, so pictures of the app contain no
//! real streamer, viewer or broadcast.
//!
//! `dir` holds the pictures: `cover1.jpg` … `cover9.jpg` and `avatar1.png` …
//! `avatar9.png`. The video is the open movie Sintel (CC-BY 3.0, Blender
//! Foundation) unless SIMPLELIVE_DEMO_VIDEO names another file or URL.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, Result};
use async_trait::async_trait;
use tokio::sync::mpsc;

use crate::danmaku::DanmakuSession;
use crate::model::*;
use crate::site::LiveSite;

const VIDEO: &str = "https://download.blender.org/durian/movies/Sintel.2010.1080p.mkv";

/// (title, streamer, area, viewers)
const ROOMS: [(&str, &str, &str, i64); 9] = [
    ("开源电影放映之夜", "周末放映厅", "影视", 1_286_000),
    ("雪山徒步第三天，风好大", "山海旅人", "户外", 864_000),
    ("老铁匠的工坊，今天打一把剑", "炉边阿木", "手工", 523_000),
    ("深夜画画，聊聊角色设计", "铅笔与橡皮", "绘画", 318_000),
    ("古城集市随便逛逛", "北岛的猫", "旅行", 247_000),
    ("沙漠里的落日", "一颗小番茄", "户外", 182_000),
    ("老物件鉴赏：一枚铜徽章", "旧时光杂货铺", "收藏", 96_000),
    ("讲讲动画里的光影", "林间小鹿", "知识", 74_000),
    ("荒原上听歌看日出", "晚风与月", "音乐", 51_000),
];

/// (viewer, message, colour)
const CHAT: [(&str, &str, i64); 18] = [
    ("柚子汽水", "晚上好！今天放什么", 0),
    ("阿青不熬夜", "画面好清楚", 0),
    ("Echo_7", "这段音乐太好听了", 0x7ec8ff),
    ("芝士就是力量", "第一次来，已关注", 0),
    ("今天也要早睡", "小龙好可爱", 0xffd36b),
    ("山间清风", "这个镜头绝了", 0),
    ("晴天打伞", "哈哈哈哈", 0),
    ("小林同学", "666", 0),
    ("夏末蝉鸣", "666", 0),
    ("一只橘子", "666", 0),
    ("慢慢走", "666", 0),
    ("星河滚烫", "开头的雪山也太美了", 0xff9a8b),
    ("木子李", "弹幕屏蔽词挺好用的", 0),
    ("南风知我意", "同时开了三个直播间在看", 0),
    ("Echo_7", "龙飞起来了！", 0x7ec8ff),
    ("豆浆加糖", "前面的说得对", 0),
    ("七月流火", "这部片子是开源的", 0),
    ("柚子汽水", "明天还来", 0),
];

pub fn sites(dir: &str) -> Vec<Arc<dyn LiveSite>> {
    [("huya", "虎牙"), ("douyu", "斗鱼"), ("bilibili", "哔哩哔哩"), ("douyin", "抖音"), ("kuaishou", "快手")]
        .into_iter()
        .map(|(id, name)| Arc::new(Demo { id, name, dir: PathBuf::from(dir) }) as Arc<dyn LiveSite>)
        .collect()
}

struct Demo {
    id: &'static str,
    name: &'static str,
    dir: PathBuf,
}

fn file_url(dir: &Path, name: &str) -> String {
    format!("file:///{}", dir.join(name).to_string_lossy().replace('\\', "/"))
}

impl Demo {
    fn item(&self, i: usize) -> LiveRoomItem {
        let (title, user, area, online) = ROOMS[i];
        LiveRoomItem {
            room_id: format!("{}", 10001 + i),
            title: title.into(),
            cover: file_url(&self.dir, &format!("cover{}.jpg", i + 1)),
            user_name: user.into(),
            avatar: file_url(&self.dir, &format!("avatar{}.png", i + 1)),
            online,
            area: area.into(),
        }
    }

    fn index(room_id: &str) -> Result<usize> {
        match room_id.parse::<usize>() {
            Ok(n) if (10001..10001 + ROOMS.len()).contains(&n) => Ok(n - 10001),
            _ => bail!("演示模式里没有这个房间"),
        }
    }

    fn page(&self) -> PageResult<LiveRoomItem> {
        PageResult { has_more: false, items: (0..ROOMS.len()).map(|i| self.item(i)).collect() }
    }
}

#[async_trait]
impl LiveSite for Demo {
    fn id(&self) -> &'static str {
        self.id
    }
    fn name(&self) -> &'static str {
        self.name
    }

    async fn categories(&self) -> Result<Vec<LiveCategory>> {
        let children = ["户外", "手工", "绘画", "旅行", "音乐", "知识"]
            .iter()
            .map(|n| LiveSubCategory { id: n.to_string(), name: n.to_string(), parent_id: "demo".into(), pic: None })
            .collect();
        Ok(vec![LiveCategory { id: "demo".into(), name: "生活".into(), children }])
    }
    async fn category_rooms(&self, _: &LiveSubCategory, _: u32) -> Result<PageResult<LiveRoomItem>> {
        Ok(self.page())
    }
    async fn recommend_rooms(&self, _: u32) -> Result<PageResult<LiveRoomItem>> {
        Ok(self.page())
    }
    async fn search_rooms(&self, _: &str, _: u32) -> Result<PageResult<LiveRoomItem>> {
        Ok(self.page())
    }
    async fn search_anchors(&self, _: &str, _: u32) -> Result<PageResult<LiveAnchorItem>> {
        Ok(PageResult { has_more: false, items: vec![] })
    }

    async fn room_detail(&self, room_id: &str) -> Result<LiveRoomDetail> {
        let item = self.item(Self::index(room_id)?);
        Ok(LiveRoomDetail {
            room_id: item.room_id.clone(),
            title: item.title,
            cover: item.cover,
            user_name: item.user_name,
            user_avatar: item.avatar,
            online: item.online,
            introduction: "演示数据".into(),
            notice: String::new(),
            status: true,
            url: String::new(),
            category_id: None,
            category_name: Some(item.area),
            category_parent_id: None,
            category_parent_name: None,
            category_pic: None,
            data: serde_json::Value::Null,
            danmaku_data: serde_json::Value::Null,
        })
    }
    async fn live_status(&self, _: &str) -> Result<bool> {
        Ok(true)
    }
    async fn play_qualities(&self, _: &LiveRoomDetail) -> Result<Vec<LivePlayQuality>> {
        Ok(vec![LivePlayQuality { quality: "原画".into(), data: serde_json::Value::Null }])
    }
    async fn play_urls(&self, _: &LiveRoomDetail, _: &LivePlayQuality) -> Result<LivePlayUrl> {
        let url = std::env::var("SIMPLELIVE_DEMO_VIDEO").unwrap_or_else(|_| VIDEO.into());
        Ok(LivePlayUrl { urls: vec![url], headers: Default::default() })
    }

    fn danmaku(&self, _: &LiveRoomDetail) -> Result<DanmakuSession> {
        let (tx, rx) = mpsc::channel(64);
        let task = tokio::spawn(async move {
            let _ = tx.send(DanmakuEvent::Connected).await;
            for (n, (user, text, color)) in CHAT.iter().enumerate() {
                let msg = LiveMessage::Chat { user_name: user.to_string(), message: text.to_string(), color: Rgb::from_int(*color) };
                if tx.send(DanmakuEvent::Message(msg)).await.is_err() {
                    return;
                }
                // The "666" run arrives together, so the chat merges it into one line.
                let gap = if text == &"666" { 150 } else { 600 + (n % 3) as u64 * 250 };
                tokio::time::sleep(Duration::from_millis(gap)).await;
            }
            // Stay connected, quietly.
            tx.closed().await;
        });
        Ok(DanmakuSession::from_task(rx, task))
    }
}
