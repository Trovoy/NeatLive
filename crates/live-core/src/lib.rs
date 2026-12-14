//! Platform clients for SimpleLive: room lists, play URLs and danmaku.

pub mod account;
pub mod danmaku;
pub mod http;
pub mod model;
pub mod proto;
pub mod site;
pub mod sites;
pub mod tars;

pub use danmaku::DanmakuSession;
pub use model::*;
pub use site::LiveSite;

/// Every supported platform, in display order.
pub fn all_sites() -> Vec<std::sync::Arc<dyn LiveSite>> {
    vec![
        std::sync::Arc::new(sites::huya::Huya::new()),
        std::sync::Arc::new(sites::douyu::Douyu::new()),
        std::sync::Arc::new(sites::bilibili::Bilibili::new()),
        std::sync::Arc::new(sites::douyin::Douyin::new()),
        std::sync::Arc::new(sites::kuaishou::Kuaishou::new()),
    ]
}
