//! Platform-neutral data types shared by every site.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LiveCategory {
    pub id: String,
    pub name: String,
    pub children: Vec<LiveSubCategory>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LiveSubCategory {
    pub id: String,
    pub name: String,
    pub parent_id: String,
    pub pic: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LiveRoomItem {
    pub room_id: String,
    pub title: String,
    pub cover: String,
    pub user_name: String,
    /// Streamer avatar URL; empty when the list doesn't carry one.
    #[serde(default)]
    pub avatar: String,
    pub online: i64,
    /// Category the room streams in ("英雄联盟"); empty when the list doesn't say.
    #[serde(default)]
    pub area: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LiveAnchorItem {
    pub room_id: String,
    pub avatar: String,
    pub user_name: String,
    pub live_status: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PageResult<T> {
    pub has_more: bool,
    pub items: Vec<T>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LiveRoomDetail {
    pub room_id: String,
    pub title: String,
    pub cover: String,
    pub user_name: String,
    pub user_avatar: String,
    pub online: i64,
    pub introduction: String,
    pub notice: String,
    /// true while the room is live.
    pub status: bool,
    pub url: String,
    pub category_id: Option<String>,
    pub category_name: Option<String>,
    pub category_parent_id: Option<String>,
    pub category_parent_name: Option<String>,
    pub category_pic: Option<String>,
    /// Site-specific playback data (lines, bitrates, …).
    pub data: serde_json::Value,
    /// Site-specific danmaku connection arguments.
    pub danmaku_data: serde_json::Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LivePlayQuality {
    pub quality: String,
    /// Site-specific data needed to resolve URLs for this quality.
    pub data: serde_json::Value,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LivePlayUrl {
    /// One URL per line/CDN; the player tries them in order.
    pub urls: Vec<String>,
    pub headers: HashMap<String, String>,
    /// Said to the viewer when the platform gives less than was asked for
    /// (e.g. a lower quality without a login).
    #[serde(default)]
    pub notice: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rgb(pub u8, pub u8, pub u8);

impl Rgb {
    pub const WHITE: Rgb = Rgb(255, 255, 255);

    /// 0xRRGGBB integer → colour; anything outside that range is white.
    pub fn from_int(v: i64) -> Rgb {
        if v <= 0 || v > 0xFF_FFFF {
            return Rgb::WHITE;
        }
        Rgb((v >> 16) as u8, (v >> 8) as u8, v as u8)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LiveSuperChat {
    pub id: Option<String>,
    pub user_name: String,
    pub face: String,
    pub message: String,
    pub price: i64,
    /// Unix milliseconds.
    pub start_time: i64,
    pub end_time: i64,
    pub background_color: String,
    pub background_bottom_color: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum LiveMessage {
    Chat { user_name: String, message: String, color: Rgb },
    Gift { user_name: String, message: String },
    Online(i64),
    SuperChat(LiveSuperChat),
}

#[derive(Debug, Clone)]
pub enum DanmakuEvent {
    Connected,
    Message(LiveMessage),
    /// Connection dropped; the client is reconnecting.
    Disconnected(String),
}
