use anyhow::Result;
use async_trait::async_trait;

use crate::danmaku::DanmakuSession;
use crate::model::*;

/// One live-streaming platform.
#[async_trait]
pub trait LiveSite: Send + Sync {
    fn id(&self) -> &'static str;
    fn name(&self) -> &'static str;

    async fn categories(&self) -> Result<Vec<LiveCategory>>;
    async fn category_rooms(&self, category: &LiveSubCategory, page: u32)
        -> Result<PageResult<LiveRoomItem>>;
    async fn recommend_rooms(&self, page: u32) -> Result<PageResult<LiveRoomItem>>;
    async fn search_rooms(&self, keyword: &str, page: u32) -> Result<PageResult<LiveRoomItem>>;
    async fn search_anchors(&self, keyword: &str, page: u32)
        -> Result<PageResult<LiveAnchorItem>>;

    async fn room_detail(&self, room_id: &str) -> Result<LiveRoomDetail>;
    async fn live_status(&self, room_id: &str) -> Result<bool>;
    async fn play_qualities(&self, detail: &LiveRoomDetail) -> Result<Vec<LivePlayQuality>>;
    async fn play_urls(&self, detail: &LiveRoomDetail, quality: &LivePlayQuality)
        -> Result<LivePlayUrl>;

    async fn super_chats(&self, _detail: &LiveRoomDetail) -> Result<Vec<LiveSuperChat>> {
        Ok(vec![])
    }

    /// Use an account for later requests. An empty cookie logs out.
    fn set_account(&self, _cookie: &str, _uid: i64) {}

    /// Connect to the room's danmaku stream. Dropping the session disconnects.
    fn danmaku(&self, detail: &LiveRoomDetail) -> Result<DanmakuSession>;
}
