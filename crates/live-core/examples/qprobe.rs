//! Prints the stream URL of every quality of a room, one per line, as
//! `<quality>\t<user-agent>\t<referer>\t<url>`, for checking with ffprobe.
//!   cargo run -p live-core --example qprobe -- <site> [room]
//! Without a room, the first recommended room is used.

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let site_id = args.next().unwrap_or_else(|| "huya".into());
    let site = live_core::all_sites().into_iter().find(|s| s.id() == site_id).expect("unknown site");
    // A number instead of a room: the best quality of that many recommended rooms.
    let arg = args.next();
    let rooms: Vec<String> = match arg.as_deref().and_then(|a| a.strip_prefix("top")) {
        Some(n) => site.recommend_rooms(1).await?.items.iter().take(n.parse()?).map(|r| r.room_id.clone()).collect(),
        None => vec![match arg {
            Some(r) => r,
            None => site.recommend_rooms(1).await?.items.first().expect("no rooms").room_id.clone(),
        }],
    };
    let only_best = rooms.len() > 1;
    for room in rooms {
    let d = site.room_detail(&room).await?;
    eprintln!("{} {} | {} | live={}", site_id, d.room_id, d.user_name, d.status);
    for q in site.play_qualities(&d).await? {
        let p = site.play_urls(&d, &q).await?;
        let h = |k: &str| p.headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(k)).map(|(_, v)| v.clone()).unwrap_or_default();
        if let Some(u) = p.urls.first() {
            println!("{}\t{}\t{}\t{}", if only_best { format!("{}:{}", room, q.quality) } else { q.quality.clone() }, h("user-agent"), h("referer"), u);
        }
        if only_best {
            break;
        }
    }
    }
    Ok(())
}
