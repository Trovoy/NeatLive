//! NeatLive release privacy regression tests. All data is synthetic.
//! Save next to main.rs and add #[cfg(test)] mod release_privacy_tests; at crate root.
//! Run cargo test --locked -p neat-live release_privacy_tests
//! The local storage checks are proposed privacy requirements for credential-bearing URLs.

use crate::store::{Follow, HistoryEntry, IptvSource, Store};
use crate::sync::{export, import, Kind};
use serde_json::json;

const CHANNEL: &str = "https://example.invalid/live?key=DEMO_CHANNEL_91";
const PLAYLIST: &str = "https://example.invalid/list?key=DEMO_LIST_42";

fn example() -> Store {
    let mut s = Store::in_memory();
    s.data.tags.push("TV".into());
    s.data.iptv_sources.push(IptvSource {
        name: "Demo".into(),
        url: PLAYLIST.into(),
    });
    for (site, id) in [("iptv", CHANNEL), ("huya", "123")] {
        s.data.follows.push(Follow {
            site: site.into(),
            room_id: id.into(),
            user_name: "Demo".into(),
            avatar: String::new(),
            added_at: 1_700_000_000,
            tag: "TV".into(),
        });
        s.data.history.push(HistoryEntry {
            site: site.into(),
            room_id: id.into(),
            user_name: "Demo".into(),
            title: "test".into(),
            avatar: String::new(),
            cover: String::new(),
            watched_at: 1_700_000_000,
        });
    }
    s
}

fn no_private_urls(data: &impl serde::Serialize) {
    let output = serde_json::to_string(data).unwrap();
    assert!(!output.contains("DEMO_CHANNEL_91"));
    assert!(!output.contains("DEMO_LIST_42"));
}

#[test]
fn backup_excludes_tv() {
    let backup = example().backup();
    no_private_urls(&backup);
    assert_eq!(backup.follows.len(), 1);
    assert_eq!(backup.history.len(), 1);
}

#[test]
fn lan_follows_exclude_tv() {
    let items = export(&example().data, Kind::Follow);
    no_private_urls(&items);
    assert_eq!(items.len(), 1);
}

#[test]
fn lan_history_excludes_tv() {
    let items = export(&example().data, Kind::History);
    no_private_urls(&items);
    assert_eq!(items.len(), 1);
}

#[test]
fn lan_groups_exclude_tv() {
    no_private_urls(&export(&example().data, Kind::Tag));
}

#[test]
fn lan_groups_keep_public_room() {
    let groups = export(&example().data, Kind::Tag);
    assert!(groups.iter().any(|g| g["userId"]
        .as_array()
        .is_some_and(|ids| ids.contains(&json!("huya_123")))));
}

#[test]
fn replace_preserves_local_tv_follow() {
    let mut s = example();
    import(
        &mut s,
        Kind::Follow,
        &[json!({"siteId":"huya","roomId":"456"})],
        true,
    );
    assert!(s
        .data
        .follows
        .iter()
        .any(|x| x.site == "iptv" && x.room_id == CHANNEL));
}

#[test]
fn replace_preserves_local_tv_history() {
    let mut s = example();
    import(
        &mut s,
        Kind::History,
        &[json!({"siteId":"huya","roomId":"456"})],
        true,
    );
    assert!(s
        .data
        .history
        .iter()
        .any(|x| x.site == "iptv" && x.room_id == CHANNEL));
}

#[test]
fn local_channels_omit_plain_secret() {
    let mut s = example();
    s.data.iptv_sources.clear();
    no_private_urls(&s.data);
}

#[test]
fn local_playlists_omit_plain_secret() {
    let mut s = example();
    s.data.history.clear();
    s.data.follows.clear();
    no_private_urls(&s.data);
}

#[test]
fn backup_excludes_login_and_dav() {
    let mut s = example();
    s.data.settings.bili_cookie = "DEMO_SESSION".into();
    s.data.settings.dav_pass = "DEMO_DAV".into();
    let text = serde_json::to_string(&s.backup()).unwrap();
    assert!(!text.contains("DEMO_SESSION") && !text.contains("DEMO_DAV"));
}
