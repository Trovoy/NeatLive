//! Shared WebSocket plumbing for danmaku clients: connect, send join frames,
//! heartbeat on a timer, decode incoming frames, reconnect on failure.

use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::{client::IntoClientRequest, http, Message};

use crate::model::{DanmakuEvent, LiveMessage};

/// A live danmaku connection. Receive events from `rx`; drop to disconnect.
pub struct DanmakuSession {
    pub rx: mpsc::Receiver<DanmakuEvent>,
    task: JoinHandle<()>,
}

impl DanmakuSession {
    /// A session fed by `task`, for sources that are not a WebSocket.
    #[cfg(debug_assertions)]
    pub(crate) fn from_task(rx: mpsc::Receiver<DanmakuEvent>, task: JoinHandle<()>) -> Self {
        DanmakuSession { rx, task }
    }
}

impl Drop for DanmakuSession {
    fn drop(&mut self) {
        self.task.abort();
    }
}

pub enum Frame {
    Binary(Vec<u8>),
    Text(String),
    /// Binary built at send time, for heartbeats that carry the current time.
    Fresh(std::sync::Arc<dyn Fn() -> Vec<u8> + Send + Sync>),
}

impl From<Frame> for Message {
    fn from(f: Frame) -> Self {
        match f {
            Frame::Binary(b) => Message::Binary(b.into()),
            Frame::Text(t) => Message::Text(t.into()),
            Frame::Fresh(f) => Message::Binary(f().into()),
        }
    }
}

pub struct WsSpec {
    pub url: String,
    pub headers: Vec<(String, String)>,
    /// Frames sent right after connecting (join room / auth).
    pub join: Vec<Frame>,
    pub heartbeat: Option<(Duration, Frame)>,
    /// Turns one incoming binary/text payload into zero or more messages.
    pub decode: Box<dyn Fn(&[u8]) -> Vec<LiveMessage> + Send + Sync>,
    /// Frames to send back for an incoming payload (e.g. acknowledgements).
    pub replies: Option<Box<dyn Fn(&[u8]) -> Vec<Frame> + Send + Sync>>,
}

fn clone_frame(f: &Frame) -> Frame {
    match f {
        Frame::Binary(b) => Frame::Binary(b.clone()),
        Frame::Text(t) => Frame::Text(t.clone()),
        Frame::Fresh(f) => Frame::Fresh(f.clone()),
    }
}

pub fn spawn(spec: WsSpec) -> DanmakuSession {
    let (tx, rx) = mpsc::channel(1024);
    let task = tokio::spawn(async move {
        let mut backoff = Duration::from_secs(1);
        loop {
            let reason = match run_once(&spec, &tx).await {
                Ok(()) => "连接已关闭".to_string(),
                Err(e) => e.to_string(),
            };
            if tx.is_closed() {
                return;
            }
            let _ = tx.send(DanmakuEvent::Disconnected(reason)).await;
            tokio::time::sleep(backoff).await;
            backoff = (backoff * 2).min(Duration::from_secs(30));
        }
    });
    DanmakuSession { rx, task }
}

async fn run_once(spec: &WsSpec, tx: &mpsc::Sender<DanmakuEvent>) -> anyhow::Result<()> {
    let mut req = spec.url.as_str().into_client_request()?;
    for (k, v) in &spec.headers {
        req.headers_mut().insert(
            http::HeaderName::from_bytes(k.as_bytes())?,
            http::HeaderValue::from_str(v)?,
        );
    }
    let (ws, _) = tokio_tungstenite::connect_async(req).await?;
    let (mut sink, mut stream) = ws.split();
    for f in &spec.join {
        sink.send(clone_frame(f).into()).await?;
    }
    let _ = tx.send(DanmakuEvent::Connected).await;

    let hb_period = spec
        .heartbeat
        .as_ref()
        .map(|(d, _)| *d)
        .unwrap_or(Duration::from_secs(3600));
    let mut ticker = tokio::time::interval(hb_period);
    ticker.tick().await; // first tick fires immediately

    loop {
        tokio::select! {
            _ = ticker.tick() => {
                if let Some((_, f)) = &spec.heartbeat {
                    sink.send(clone_frame(f).into()).await?;
                }
            }
            msg = stream.next() => {
                let Some(msg) = msg else { return Ok(()) };
                let payload: Vec<u8> = match msg? {
                    Message::Binary(b) => b.to_vec(),
                    Message::Text(t) => t.as_bytes().to_vec(),
                    Message::Ping(p) => { sink.send(Message::Pong(p)).await?; continue; }
                    Message::Close(_) => return Ok(()),
                    _ => continue,
                };
                if let Some(replies) = &spec.replies {
                    for f in replies(&payload) {
                        sink.send(f.into()).await?;
                    }
                }
                for m in (spec.decode)(&payload) {
                    if tx.send(DanmakuEvent::Message(m)).await.is_err() {
                        return Ok(());
                    }
                }
            }
        }
    }
}
