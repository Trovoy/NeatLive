//! cargo run -p live-core --example status -- <site> <arg>...
//!
//! `<room>` prints status + detail, `?kw` searches anchors, `+rec` lists
//! recommendations, `+cat` lists categories (and rooms of the first one),
//! `!<room>` resolves play URLs and reads danmaku for a few seconds.
use std::time::Duration;

#[tokio::main]
async fn main() {
    let mut args = std::env::args().skip(1);
    let site_id = args.next().expect("site");
    let site = live_core::all_sites().into_iter().find(|s| s.id() == site_id).expect("site id");
    for arg in args {
        if let Some(kw) = arg.strip_prefix('?') {
            match site.search_anchors(kw, 1).await {
                Ok(p) => p.items.iter().take(5).for_each(|a| println!("anchor {} {} live={}", a.room_id, a.user_name, a.live_status)),
                Err(e) => println!("search error: {e:#}"),
            }
            continue;
        }
        if arg == "+rec" {
            match site.recommend_rooms(1).await {
                Ok(p) => {
                    println!("rec: {} items, more={}", p.items.len(), p.has_more);
                    for r in p.items.iter().take(4) {
                        println!("  {} | {} | {} | online={} avatar={}", r.room_id, r.user_name, r.title, r.online, !r.avatar.is_empty());
                    }
                }
                Err(e) => println!("rec error: {e:#}"),
            }
            continue;
        }
        if arg == "+cat" {
            match site.categories().await {
                Ok(cats) => {
                    for c in cats.iter().take(6) {
                        println!("cat {} ({} subs) pic={}", c.name, c.children.len(), c.children.first().and_then(|s| s.pic.clone()).unwrap_or_default());
                    }
                    if let Some(sub) = cats.first().and_then(|c| c.children.get(1)) {
                        match site.category_rooms(sub, 1).await {
                            Ok(p) => println!("  {} rooms: {}", sub.name, p.items.len()),
                            Err(e) => println!("  {} error: {e:#}", sub.name),
                        }
                    }
                }
                Err(e) => println!("cat error: {e:#}"),
            }
            continue;
        }
        if let Some(room) = arg.strip_prefix('!') {
            let detail = match site.room_detail(room).await {
                Ok(d) => d,
                Err(e) => {
                    println!("detail error: {e:#}");
                    continue;
                }
            };
            println!("{} live={} title={} online={}", detail.user_name, detail.status, detail.title, detail.online);
            match site.play_qualities(&detail).await {
                Ok(qs) => {
                    println!("qualities: {:?}", qs.iter().map(|q| q.quality.as_str()).collect::<Vec<_>>());
                    if let Some(q) = qs.first() {
                        match site.play_urls(&detail, q).await {
                            Ok(u) => println!("url: {}", u.urls.first().map(|s| &s[..s.len().min(120)]).unwrap_or("")),
                            Err(e) => println!("url error: {e:#}"),
                        }
                    }
                }
                Err(e) => println!("quality error: {e:#}"),
            }
            match site.danmaku(&detail) {
                Ok(mut s) => {
                    let deadline = tokio::time::Instant::now() + Duration::from_secs(12);
                    let mut n = 0;
                    while let Ok(Some(ev)) = tokio::time::timeout_at(deadline, s.rx.recv()).await {
                        match ev {
                            live_core::DanmakuEvent::Message(live_core::LiveMessage::Chat { user_name, message, .. }) => {
                                n += 1;
                                if n <= 5 {
                                    println!("  chat {user_name}: {message}");
                                }
                            }
                            live_core::DanmakuEvent::Message(live_core::LiveMessage::Online(o)) => println!("  online {o}"),
                            live_core::DanmakuEvent::Connected => println!("  danmaku connected"),
                            live_core::DanmakuEvent::Disconnected(r) => println!("  danmaku dropped: {r}"),
                            _ => {}
                        }
                    }
                    println!("  {n} chats in 12s");
                }
                Err(e) => println!("danmaku error: {e:#}"),
            }
            continue;
        }
        let status = site.live_status(&arg).await;
        let detail = site.room_detail(&arg).await.map(|d| (d.status, d.user_name, d.title));
        println!("{arg}: live_status={status:?} detail={detail:?}");
    }
}
