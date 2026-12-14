//! A stand-in for Slack's Socket Mode server on 127.0.0.1 for the feed's tests: per
//! connection it sends `script` (one frame per item, `"close"` closes), and keeps what it
//! receives. Nothing here reaches Slack.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use tokio_tungstenite::tungstenite::Message;

pub struct FakeSocket {
    pub url: String,
    pub received: Arc<Mutex<Vec<String>>>,
    pub connections: Arc<AtomicUsize>,
    /// Connections that have ended, from the server's side.
    pub closed: Arc<AtomicUsize>,
}

impl FakeSocket {
    pub async fn start(script: Vec<Value>) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}/link/?ticket=t", listener.local_addr().unwrap());
        let received = Arc::new(Mutex::new(Vec::new()));
        let connections = Arc::new(AtomicUsize::new(0));
        let closed = Arc::new(AtomicUsize::new(0));
        let (log, count, ended) = (received.clone(), connections.clone(), closed.clone());
        tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    return;
                };
                count.fetch_add(1, Ordering::SeqCst);
                let (log, script, ended) = (log.clone(), script.clone(), ended.clone());
                tokio::spawn(async move {
                    let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await else {
                        return;
                    };
                    for frame in &script {
                        if frame == "close" {
                            let _ = ws.close(None).await;
                            break;
                        }
                        let _ = ws.send(Message::Text(frame.to_string().into())).await;
                    }
                    while let Some(Ok(frame)) = ws.next().await {
                        if let Message::Text(text) = frame {
                            log.lock().unwrap().push(text.as_str().to_string());
                        }
                    }
                    ended.fetch_add(1, Ordering::SeqCst);
                });
            }
        });
        Self {
            url,
            received,
            connections,
            closed,
        }
    }
}
