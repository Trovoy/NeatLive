//! Async image loading with a small in-memory cache. Images are downscaled on
//! decode so a page of covers stays a few MB of RAM.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use slint::{Rgba8Pixel, SharedPixelBuffer};

pub type Pixels = SharedPixelBuffer<Rgba8Pixel>;

const MAX_ENTRIES: usize = 120;

/// Limits for pictures from the network. Covers and avatars are far smaller;
/// anything past these is refused rather than decoded, so one bad (or hostile)
/// response cannot take hundreds of MB of memory.
const MAX_BYTES: usize = 8 << 20;
const MAX_SIDE: u32 = 4096;
const MAX_DECODE_ALLOC: u64 = 64 << 20;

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
    let mut resp = live_core::http::client().get(&url).send().await.ok()?;
    if resp.content_length().is_some_and(|n| n > MAX_BYTES as u64) {
        return None;
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = resp.chunk().await.ok()? {
        if bytes.len() + chunk.len() > MAX_BYTES {
            return None;
        }
        bytes.extend_from_slice(&chunk);
    }
    let pixels = tokio::task::spawn_blocking(move || decode(&bytes, max_w)).await.ok()??;
    let mut c = cache().lock().unwrap();
    if c.len() >= MAX_ENTRIES {
        c.clear();
    }
    c.insert(key, pixels.clone());
    Some(pixels)
}

fn decode(bytes: &[u8], max_w: u32) -> Option<Pixels> {
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format().ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    limits.max_alloc = Some(MAX_DECODE_ALLOC);
    reader.limits(limits);
    let img = reader.decode().ok()?;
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

#[cfg(test)]
mod limit_tests {
    use super::*;

    fn png(w: u32, h: u32) -> Vec<u8> {
        let mut out = Vec::new();
        image::DynamicImage::new_rgb8(w, h)
            .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
            .unwrap();
        out
    }

    #[test]
    fn decodes_normal_pictures_and_refuses_huge_ones() {
        let p = decode(&png(640, 360), 320).unwrap();
        assert_eq!((p.width(), p.height()), (320, 180));
        assert!(decode(&png(5000, 10), 320).is_none());
    }
}
