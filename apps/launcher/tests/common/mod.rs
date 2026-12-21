// SPDX-License-Identifier: GPL-3.0-or-later
//! A tiny HTTP server on 127.0.0.1 for the tests: fixed routes, ETag / 304, byte
//! ranges, and a switch that cuts one response short to imitate a dropped connection.
#![allow(dead_code)]

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

#[derive(Clone, Default)]
pub struct Route {
    pub body: Vec<u8>,
    pub etag: Option<String>,
    pub content_type: &'static str,
    /// `Location` of a 302 answer; the body is not sent.
    pub redirect: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Hit {
    pub path: String,
    pub range: Option<String>,
    pub if_none_match: Option<String>,
    pub authorization: Option<String>,
    pub status: u16,
}

#[derive(Clone)]
pub struct Server {
    pub base: String,
    routes: Arc<Mutex<HashMap<String, Route>>>,
    hits: Arc<Mutex<Vec<Hit>>>,
    /// When above zero: the next full-body answer for a path containing `cut_match`
    /// stops after this many bytes although it announced the whole length.
    cut_after: Arc<AtomicUsize>,
    cut_match: Arc<Mutex<String>>,
}

impl Server {
    pub fn start() -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let server = Server {
            base: format!("http://{}", listener.local_addr().unwrap()),
            routes: Default::default(),
            hits: Default::default(),
            cut_after: Default::default(),
            cut_match: Default::default(),
        };
        let handler = server.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let handler = handler.clone();
                std::thread::spawn(move || handler.serve(stream));
            }
        });
        server
    }

    pub fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }
    pub fn route(&self, path: &str, body: impl Into<Vec<u8>>) {
        self.routes.lock().unwrap().insert(
            path.to_owned(),
            Route {
                body: body.into(),
                content_type: "application/octet-stream",
                ..Default::default()
            },
        );
    }
    pub fn route_json(&self, path: &str, body: &str, etag: &str) {
        self.routes.lock().unwrap().insert(
            path.to_owned(),
            Route {
                body: body.as_bytes().to_vec(),
                etag: Some(etag.to_owned()),
                content_type: "application/json",
                redirect: None,
            },
        );
    }
    pub fn redirect(&self, path: &str, to: &str) {
        self.routes.lock().unwrap().insert(
            path.to_owned(),
            Route {
                redirect: Some(to.to_owned()),
                ..Default::default()
            },
        );
    }
    pub fn cut_next(&self, path_contains: &str, after: usize) {
        *self.cut_match.lock().unwrap() = path_contains.to_owned();
        self.cut_after.store(after, Ordering::SeqCst);
    }
    pub fn hits(&self) -> Vec<Hit> {
        self.hits.lock().unwrap().clone()
    }
    pub fn hits_for(&self, path_contains: &str) -> Vec<Hit> {
        self.hits()
            .into_iter()
            .filter(|h| h.path.contains(path_contains))
            .collect()
    }

    fn serve(&self, mut stream: TcpStream) {
        let mut reader = BufReader::new(stream.try_clone().expect("clone"));
        let mut line = String::new();
        if reader.read_line(&mut line).is_err() {
            return;
        }
        let path = line.split_whitespace().nth(1).unwrap_or("/").to_owned();
        let mut headers = HashMap::new();
        loop {
            let mut h = String::new();
            if reader.read_line(&mut h).unwrap_or(0) == 0 || h.trim().is_empty() {
                break;
            }
            if let Some((k, v)) = h.split_once(':') {
                headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
            }
        }
        let route = self.routes.lock().unwrap().get(&path).cloned();
        let mut hit = Hit {
            path: path.clone(),
            range: headers.get("range").cloned(),
            if_none_match: headers.get("if-none-match").cloned(),
            authorization: headers.get("authorization").cloned(),
            status: 200,
        };
        let mut send = |status: u16, reason: &str, extra: &str, body: &[u8], announce: usize| {
            let head = format!(
                "HTTP/1.1 {status} {reason}\r\nContent-Length: {announce}\r\nConnection: close\r\nAccept-Ranges: bytes\r\n{extra}\r\n"
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(body);
            let _ = stream.flush();
        };
        match route {
            None => {
                hit.status = 404;
                send(404, "Not Found", "", b"", 0);
            }
            Some(Route {
                redirect: Some(to), ..
            }) => {
                hit.status = 302;
                send(302, "Found", &format!("Location: {to}\r\n"), b"", 0);
            }
            Some(route) => {
                let etag_header = route
                    .etag
                    .as_ref()
                    .map(|e| format!("ETag: {e}\r\n"))
                    .unwrap_or_default();
                if route.etag.is_some() && route.etag == hit.if_none_match {
                    hit.status = 304;
                    send(304, "Not Modified", &etag_header, b"", 0);
                } else if let Some(start) = hit
                    .range
                    .as_deref()
                    .and_then(|r| r.strip_prefix("bytes="))
                    .and_then(|r| r.strip_suffix('-'))
                    .and_then(|n| n.parse::<usize>().ok())
                {
                    if start >= route.body.len() {
                        hit.status = 416;
                        send(
                            416,
                            "Range Not Satisfiable",
                            &format!("Content-Range: bytes */{}\r\n", route.body.len()),
                            b"",
                            0,
                        );
                    } else {
                        hit.status = 206;
                        let part = &route.body[start..];
                        send(
                            206,
                            "Partial Content",
                            &format!(
                                "Content-Range: bytes {start}-{}/{}\r\n",
                                route.body.len() - 1,
                                route.body.len()
                            ),
                            part,
                            part.len(),
                        );
                    }
                } else {
                    let cut = self.cut_after.load(Ordering::SeqCst);
                    let extra = format!("Content-Type: {}\r\n{etag_header}", route.content_type);
                    if cut > 0
                        && cut < route.body.len()
                        && path.contains(self.cut_match.lock().unwrap().as_str())
                    {
                        self.cut_after.store(0, Ordering::SeqCst);
                        send(200, "OK", &extra, &route.body[..cut], route.body.len());
                    } else {
                        send(200, "OK", &extra, &route.body, route.body.len());
                    }
                }
            }
        }
        self.hits.lock().unwrap().push(hit);
    }
}

/// An empty folder for one test, under the system's temporary folder.
pub fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "larpcity-launcher-test-{tag}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

pub fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}
