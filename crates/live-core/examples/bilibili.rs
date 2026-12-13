//! Smoke test against the live Bilibili API:
//!   cargo run -p live-core --example bilibili            -> first recommended room
//!   cargo run -p live-core --example bilibili -- <room>  -> that room
use anyhow::{ensure, Context, Result};
use live_core::{sites::bilibili::Bilibili, DanmakuEvent, LivePlayUrl, LiveSite};

async fn probe(lines: &LivePlayUrl) -> Result<()> {
    ensure!(!lines.urls.is_empty(), "没有播放线路");
    for url in lines.urls.iter().take(2) {
        println!("  {}", url.split('?').next().unwrap_or_default());
    }
    let mut req = live_core::http::client().get(&lines.urls[0]);
    for (name, value) in &lines.headers {
        req = req.header(name, value);
    }
    let mut resp = req.send().await.map_err(reqwest::Error::without_url)?;
    let status = resp.status();
    let mut prefix = vec![];
    while prefix.len() < 7 {
        let Some(chunk) = resp.chunk().await.map_err(reqwest::Error::without_url)? else {
            break;
        };
        prefix.extend_from_slice(&chunk[..chunk.len().min(7 - prefix.len())]);
    }
    println!(
        "  探测首条线路: HTTP {status}, 开头字节 {:?}",
        String::from_utf8_lossy(&prefix)
    );
    ensure!(
        status.is_success() && (prefix.starts_with(b"FLV") || prefix.starts_with(b"#EXTM3U")),
        "播放线路探测失败"
    );
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    let site = Bilibili::new();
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
            rec.items.first().context("推荐列表为空")?.room_id.clone()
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
    if let Some(sub) = cats.iter().flat_map(|c| &c.children).next() {
        let rooms = site.category_rooms(sub, 1).await?;
        println!("{}: {} 个房间", sub.name, rooms.items.len());
    }

    let rooms = site.search_rooms("英雄联盟", 1).await;
    let anchors = site.search_anchors("英雄联盟", 1).await;
    match &rooms {
        Ok(r) => println!("搜索“英雄联盟”: {} 个房间", r.items.len()),
        Err(e) => eprintln!("房间搜索失败: {e:#}"),
    }
    match &anchors {
        Ok(a) => println!("搜索“英雄联盟”: {} 位主播", a.items.len()),
        Err(e) => eprintln!("主播搜索失败: {e:#}"),
    }

    let d = site.room_detail(&room_id).await?;
    println!(
        "\n房间 {} | {} | {} | 直播中={} | 分类 {:?}",
        d.room_id, d.user_name, d.title, d.status, d.category_name
    );
    println!("独立开播状态: {}", site.live_status(&d.room_id).await?);

    let playback = async {
        let qs = site.play_qualities(&d).await?;
        println!(
            "清晰度: {}",
            qs.iter()
                .map(|q| q.quality.as_str())
                .collect::<Vec<_>>()
                .join(" / ")
        );
        let lines = site
            .play_urls(&d, qs.first().context("没有清晰度")?)
            .await?;
        probe(&lines).await
    }
    .await;
    if let Err(e) = &playback {
        eprintln!("播放测试失败: {e:#}");
    }
    let sc = site.super_chats(&d).await;
    match &sc {
        Ok(list) => println!("醒目留言: {} 条", list.len()),
        Err(e) => eprintln!("醒目留言获取失败: {e:#}"),
    }

    println!("\n弹幕（收 15 秒）:");
    let mut session = site.danmaku(&d)?;
    let deadline = tokio::time::sleep(std::time::Duration::from_secs(15));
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
    rooms?;
    anchors?;
    playback?;
    sc?;
    ensure!(connected, "弹幕连接失败");
    Ok(())
}
