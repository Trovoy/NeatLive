//! Async image loading with a small in-memory cache. Images are downscaled on
//! decode so a page of covers stays a few MB of RAM.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use slint::{Rgba8Pixel, SharedPixelBuffer};

pub type Pixels = SharedPixelBuffer<Rgba8Pixel>;

const MAX_ENTRIES: usize = 120;

fn cache() -> &'static Mutex<HashMap<String, Pixels>> {
    static CACHE: OnceLock<Mutex<HashMap<String, Pixels>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Fetch, decode and downscale to at most `max_w` pixels wide.
pub async fn load(url: &str, max_w: u32) -> Option<Pixels> {
    if url.is_empty() {
        return None;
    }
    let key = format!("{max_w}|{url}");
    if let Some(p) = cache().lock().unwrap().get(&key) {
        return Some(p.clone());
    }
    // Debug aid: local pictures, for the demo data (SIMPLELIVE_DEMO).
    #[cfg(debug_assertions)]
    if let Some(path) = url.strip_prefix("file:///") {
        let bytes = std::fs::read(path).ok()?;
        return tokio::task::spawn_blocking(move || decode(&bytes, max_w)).await.ok()?;
    }
    let url = if url.starts_with("//") { format!("https:{url}") } else { url.to_string() };
    let bytes = live_core::http::client().get(&url).send().await.ok()?.bytes().await.ok()?;
    let pixels = tokio::task::spawn_blocking(move || decode(&bytes, max_w)).await.ok()??;
    let mut c = cache().lock().unwrap();
    if c.len() >= MAX_ENTRIES {
        c.clear();
    }
    c.insert(key, pixels.clone());
    Some(pixels)
}

fn decode(bytes: &[u8], max_w: u32) -> Option<Pixels> {
    let img = image::load_from_memory(bytes).ok()?;
    let img = if img.width() > max_w {
        img.resize(max_w, u32::MAX, image::imageops::FilterType::Triangle)
    } else {
        img
    };
    let rgba = img.to_rgba8();
    Some(SharedPixelBuffer::clone_from_slice(rgba.as_raw(), rgba.width(), rgba.height()))
}

/// Shared handle so async tasks can drop results that arrive for a page the
/// user has already left.
#[derive(Clone, Default)]
pub struct Generation(Arc<std::sync::atomic::AtomicU64>);

impl Generation {
    pub fn bump(&self) -> u64 {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1
    }
    pub fn current(&self) -> u64 {
        self.0.load(std::sync::atomic::Ordering::SeqCst)
    }
}
