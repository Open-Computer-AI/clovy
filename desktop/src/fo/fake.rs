//! A stand-in for Wajo on 127.0.0.1: answers by what a test's handler says and records
//! each request. A streamed answer sends its pieces as the test hands them over. Nothing
//! here reaches Wajo.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::thread;

use crate::dot::fake::Seen;

pub enum Answer {
    Json(u16, serde_json::Value),
    /// Any bytes, with this status.
    Raw(u16, Vec<u8>),
    /// A 200 NDJSON reply, each piece written as it arrives; it ends when the sender drops.
    Stream(Receiver<Vec<u8>>),
}

type Handler = dyn Fn(&Seen) -> Answer + Send + Sync;

pub struct Wajo {
    pub origin: String,
    seen: Arc<Mutex<Vec<Seen>>>,
}

impl Wajo {
    pub fn new(handler: impl Fn(&Seen) -> Answer + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let handler: Arc<Handler> = Arc::new(handler);
        let log = seen.clone();
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let handler = handler.clone();
                let log = log.clone();
                thread::spawn(move || {
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut first = String::new();
                    if reader.read_line(&mut first).unwrap_or(0) == 0 {
                        return;
                    }
                    let mut parts = first.split_whitespace();
                    let method = parts.next().unwrap_or("").to_string();
                    let target = parts.next().unwrap_or("").to_string();
                    let mut headers: Vec<(String, String)> = Vec::new();
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                            break;
                        }
                        if let Some((name, value)) = line.trim_end().split_once(':') {
                            headers.push((name.trim().to_ascii_lowercase(), value.trim().into()));
                        }
                    }
                    let length = headers
                        .iter()
                        .find(|(name, _)| name == "content-length")
                        .and_then(|(_, value)| value.parse::<usize>().ok())
                        .unwrap_or(0);
                    let mut body = vec![0; length];
                    let _ = reader.read_exact(&mut body);
                    let request = Seen {
                        method,
                        target,
                        headers,
                        body: String::from_utf8_lossy(&body).into_owned(),
                    };
                    log.lock().unwrap().push(request.clone());
                    let mut stream = stream;
                    let (status, body) = match handler(&request) {
                        Answer::Json(status, value) => (status, value.to_string().into_bytes()),
                        Answer::Raw(status, bytes) => (status, bytes),
                        Answer::Stream(pieces) => {
                            let _ = stream.write_all(
                                b"HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nConnection: close\r\n\r\n",
                            );
                            let _ = stream.flush();
                            for piece in pieces {
                                if stream
                                    .write_all(&piece)
                                    .and_then(|()| stream.flush())
                                    .is_err()
                                {
                                    return;
                                }
                            }
                            return;
                        }
                    };
                    let head = format!(
                        "HTTP/1.1 {status} Fake\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(&body);
                    let _ = stream.flush();
                });
            }
        });
        Self { origin, seen }
    }

    pub fn seen(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }
}

/// The first value of `name` in a request's query, or "".
pub fn query(seen: &Seen, name: &str) -> String {
    crate::dot::routes::query_value(seen.target.split_once('?').map(|(_, q)| q), name)
}
