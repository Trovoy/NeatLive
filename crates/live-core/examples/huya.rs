//! Smoke test against the live Huya API:
//!   cargo run -p live-core --example huya            -> recommend list + first room
//!   cargo run -p live-core --example huya -- <room>  -> that room
use live_core::{sites::huya::Huya, DanmakuEvent, LiveSite};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let site = Huya::new();
    let room_id = match std::env::args().nth(1) {
        Some(r) => r,
        None => {
            let rec = site.recommend_rooms(1).await?;
            println!("推荐 {} 个房间 (has_more={})", rec.items.len(), rec.has_more);
            for r in rec.items.iter().take(5) {
                println!("  {} | {} | {} | 热度 {}", r.room_id, r.user_name, r.title, r.online);
            }
            rec.items.first().expect("no rooms").room_id.clone()
        }
    };

    let cats = site.categories().await?;
    println!("分类: {}", cats.iter().map(|c| format!("{}({})", c.name, c.children.len())).collect::<Vec<_>>().join(" "));

    let search = site.search_rooms("英雄联盟", 1).await?;
    println!("搜索“英雄联盟”: {} 个房间", search.items.len());

    let d = site.room_detail(&room_id).await?;
    println!("\n房间 {} | {} | {} | 直播中={} | 分类 {:?}", d.room_id, d.user_name, d.title, d.status, d.category_name);

    let qs = site.play_qualities(&d).await?;
    println!("清晰度: {}", qs.iter().map(|q| q.quality.as_str()).collect::<Vec<_>>().join(" / "));
    if let Some(q) = qs.first() {
        let urls = site.play_urls(&d, q).await?;
        for u in urls.urls.iter().take(2) {
            println!("  {u}");
        }
        // Probe the first URL: a working FLV starts with "FLV".
        if let Some(u) = urls.urls.first() {
            let resp = live_core::http::client().get(u).header("user-agent", live_core::sites::huya::HYSDK_UA).send().await?;
            let status = resp.status();
            let mut stream = resp;
            let chunk = stream.chunk().await?.unwrap_or_default();
            println!("  探测首条线路: HTTP {status}, 开头字节 {:?}", String::from_utf8_lossy(&chunk[..chunk.len().min(3)]));
        }
    }

    let sc = site.super_chats(&d).await?;
    println!("上头条留言: {} 条", sc.len());

    println!("\n弹幕（收 15 秒）:");
    let mut session = site.danmaku(&d)?;
    let deadline = tokio::time::sleep(std::time::Duration::from_secs(15));
    tokio::pin!(deadline);
    let mut n = 0;
    loop {
        tokio::select! {
            _ = &mut deadline => break,
            ev = session.rx.recv() => match ev {
                Some(DanmakuEvent::Message(m)) => { n += 1; if n <= 20 { println!("  {m:?}"); } }
                Some(other) => println!("  {other:?}"),
                None => break,
            }
        }
    }
    println!("共收到 {n} 条消息");
    Ok(())
}
