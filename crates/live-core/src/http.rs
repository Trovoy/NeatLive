use std::sync::OnceLock;
use std::time::Duration;

use anyhow::{bail, Result};
use serde_json::Value;

pub const DEFAULT_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0.0.0 Safari/537.36";

pub fn client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            // Several platforms reject requests with no User-Agent (Huya
            // search answers 403). Sites still override it per request.
            .user_agent(DEFAULT_UA)
            .timeout(Duration::from_secs(20))
            .connect_timeout(Duration::from_secs(10))
            .build()
            .expect("build http client")
    })
}

/// GET and parse JSON regardless of the response's content type (several
/// platforms serve JSON as text/html).
pub async fn get_json(req: reqwest::RequestBuilder) -> Result<Value> {
    let text = get_text(req).await?;
    Ok(serde_json::from_str(text.trim_start_matches('\u{feff}'))?)
}

pub async fn get_text(req: reqwest::RequestBuilder) -> Result<String> {
    let resp = req.send().await?;
    let status = resp.status();
    let text = resp.text().await?;
    if !status.is_success() {
        bail!("HTTP {status}: {}", text.chars().take(200).collect::<String>());
    }
    Ok(text)
}

/// Lenient accessors for loosely-typed platform JSON.
pub trait JsonExt {
    fn str_of(&self, key: &str) -> String;
    fn i64_of(&self, key: &str) -> i64;
}

impl JsonExt for Value {
    fn str_of(&self, key: &str) -> String {
        match self.get(key) {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Null) | None => String::new(),
            Some(v) => v.to_string(),
        }
    }

    fn i64_of(&self, key: &str) -> i64 {
        value_i64(self.get(key))
    }
}

pub fn value_i64(v: Option<&Value>) -> i64 {
    match v {
        Some(Value::Number(n)) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)).unwrap_or(0),
        Some(Value::String(s)) => s.trim().parse().unwrap_or(0),
        Some(Value::Bool(b)) => *b as i64,
        _ => 0,
    }
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}
