//! Smoke test against the live Douyu API:
//!   cargo run -p live-core --example douyu
//!   cargo run -p live-core --example douyu -- <room>
use std::time::Duration;

use anyhow::{ensure, Context, Result};
use live_core::{http, sites::douyu::Douyu, DanmakuEvent, LiveRoomDetail, LiveSite};

async fn probe(site: &Douyu, detail: &LiveRoomDetail) -> Result<()> {
    let qs = site.play_qualities(detail).await?;
    println!(
        "清晰度: {}",
        qs.iter()
            .map(|q| q.quality.as_str())
            .collect::<Vec<_>>()
            .join(" / ")
    );
    let q = qs.first().context("没有可用的清晰度")?;
    let urls = site.play_urls(detail, q).await?;
    for url in urls.urls.iter().take(2) {
        println!("  {url}");
    }
    let mut req = http::client().get(urls.urls.first().context("没有可用的播放线路")?);
    for (k, v) in &urls.headers {
        req = req.header(k, v);
    }
    let mut resp = req.send().await?;
    let status = resp.status();
    let mut prefix = Vec::new();
    while prefix.len() < 3 {
        let Some(chunk) = resp.chunk().await? else {
            break;
        };
        prefix.extend_from_slice(&chunk[..chunk.len().min(3 - prefix.len())]);
    }
    println!(
        "  探测首条线路: HTTP {status}, 开头字节 {:?}",
        String::from_utf8_lossy(&prefix)
    );
    ensure!(status.is_success() && !prefix.is_empty(), "播放探测失败");
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    let site = Douyu::new();
    let room_id = match std::env::args().nth(1) {
        Some(r) => r,
        None => {
            let rec = site.recommend_rooms(1).await?;
            println!(
                "推荐 {} 个房间 (has_more={})",
                rec.items.len(),
                rec.has_more
            );
            for r in rec.items.iter().take(5) {
                println!(
                    "  {} | {} | {} | 热度 {}",
                    r.room_id, r.user_name, r.title, r.online
                );
            }
            rec.items.first().context("没有推荐房间")?.room_id.clone()
        }
    };
    let cats = site.categories().await?;
    println!(
        "分类: {}",
        cats.iter()
            .map(|c| format!("{}({})", c.name, c.children.len()))
            .collect::<Vec<_>>()
            .join(" ")
    );
    let keyword = "英雄联盟";
    if let Some(cat) = cats
        .iter()
        .flat_map(|c| &c.children)
        .find(|c| c.name == keyword)
    {
        let rooms = site.category_rooms(cat, 1).await?;
        println!("分区“{keyword}”: {} 个房间", rooms.items.len());
    }
    let search = site.search_rooms(keyword, 1).await?;
    println!("搜索“{keyword}”: {} 个房间", search.items.len());
    let anchors = site.search_anchors(keyword, 1).await?;
    println!("搜索“{keyword}”: {} 位主播", anchors.items.len());

    let d = site.room_detail(&room_id).await?;
    println!(
        "\n房间 {} | {} | {} | 直播中={} | 分类 {:?}",
        d.room_id, d.user_name, d.title, d.status, d.category_name
    );
    println!("独立直播状态查询: {}", site.live_status(&room_id).await?);
    // Still exercise the WebSocket if an anonymous stream is unavailable.
    let playback = probe(&site, &d).await;
    if let Err(e) = &playback {
        eprintln!("播放失败: {e:#}");
    }

    println!("\n弹幕（收 15 秒）:");
    let mut session = site.danmaku(&d)?;
    let deadline = tokio::time::sleep(Duration::from_secs(15));
    tokio::pin!(deadline);
    let mut n = 0;
    let mut connected = false;
    loop {
        tokio::select! {
            _ = &mut deadline => break,
            ev = session.rx.recv() => match ev {
                Some(DanmakuEvent::Message(m)) => {
                    n += 1;
                    if n <= 20 { println!("  {m:?}"); }
                }
                Some(DanmakuEvent::Connected) => {
                    connected = true;
                    println!("  Connected");
                }
                Some(other) => println!("  {other:?}"),
                None => break,
            }
        }
    }
    println!("共收到 {n} 条消息");
    playback?;
    ensure!(connected, "弹幕连接失败");
    Ok(())
}
