//! A pretend screen-time app, on this computer only. It shows what it hears about each TV. The tests
//! use it too.
//!
//! ```sh
//! cargo run -p house --example pretend-screen-time -- 7160 made-up-key
//! ```
//!
//! Type `fine`, `refuses`, `unknown`, `busy`, `moved`, `stuck`, `late` or `sometimes` to change its mood.

#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    dead_code
)]

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use http_body_util::{BodyExt as _, Empty, Limited};
use hyper::body::{Bytes, Incoming};
use hyper::header::{HeaderValue, LOCATION};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::watch;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mood {
    #[default]
    Fine,
    /// The key isn't good any more.
    Refuses,
    /// It doesn't know this TV.
    Unknown,
    Busy,
    /// It says that it lives somewhere else now.
    Moved,
    /// It never answers, and forgets what it heard.
    Stuck,
    /// It takes what it heard, but only after a while, and never answers.
    Late(Duration),
    /// It takes every third report.
    Sometimes,
}

/// What has arrived so far, such as `lagoon-tv on`.
#[derive(Clone, Debug, Default)]
pub struct Heard {
    pub taken: Vec<String>,
    pub turned_away: Vec<String>,
    /// Calls to where it said that it lives now.
    pub elsewhere: usize,
    calls: usize,
    mood: Mood,
    /// For one TV.
    moods: BTreeMap<String, Mood>,
}

#[derive(Clone)]
pub struct PretendApp {
    pub address: SocketAddr,
    heard: Arc<watch::Sender<Heard>>,
}

impl PretendApp {
    pub async fn start(port: u16, key: &str) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", port)).await.unwrap();
        let app = Self {
            address: listener.local_addr().unwrap(),
            heard: Arc::new(watch::Sender::default()),
        };
        let (serving, key) = (app.clone(), format!("Bearer {key}"));
        tokio::spawn(async move {
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                let (app, key) = (serving.clone(), key.clone());
                tokio::spawn(async move {
                    let answer = service_fn(|request| app.answer(request, &key));
                    let http = http1::Builder::new();
                    let _ = http.serve_connection(TokioIo::new(stream), answer).await;
                });
            }
        });
        app
    }

    pub fn mood(&self, mood: Mood) {
        self.heard.send_modify(|heard| heard.mood = mood);
    }

    pub fn mood_for(&self, id: &str, mood: Mood) {
        self.heard.send_modify(|heard| {
            heard.moods.insert(id.to_owned(), mood);
        });
    }

    pub fn heard(&self) -> Heard {
        self.heard.borrow().clone()
    }

    /// Waits until this is true of what it heard.
    pub async fn until(&self, enough: impl FnMut(&Heard) -> bool) -> Heard {
        let mut heard = self.heard.subscribe();
        heard.wait_for(enough).await.unwrap().clone()
    }

    fn take(&self, report: String) {
        self.heard.send_modify(|heard| heard.taken.push(report));
    }

    async fn answer(
        &self,
        request: Request<Incoming>,
        key: &str,
    ) -> Result<Response<Empty<Bytes>>, Infallible> {
        let (head, body) = request.into_parts();
        let body = Limited::new(body, 4096).collect().await.unwrap();
        let mut answer = Response::new(Empty::new());
        *answer.status_mut() = StatusCode::NOT_FOUND;
        if head.uri.path() == "/elsewhere" {
            self.heard.send_modify(|heard| heard.elsewhere += 1);
            return Ok(answer);
        }
        if head.method != Method::POST || head.uri.path() != "/tv" {
            return Ok(answer);
        }
        let Ok(body) = serde_json::from_slice::<Value>(&body.to_bytes()) else {
            *answer.status_mut() = StatusCode::BAD_REQUEST;
            return Ok(answer);
        };
        let (id, state) = (body["entityId"].as_str(), body["state"].as_str());
        let (id, state) = (id.unwrap_or_default(), state.unwrap_or_default());
        let is_right = body == json!({ "entityId": id, "state": state });
        let report = format!("{id} {state}");
        let mut mood = Mood::Fine;
        self.heard.send_modify(|heard| {
            heard.calls += 1;
            mood = *heard.moods.get(id).unwrap_or(&heard.mood);
            if mood == Mood::Sometimes {
                mood = [Mood::Fine, Mood::Busy, Mood::Stuck][heard.calls % 3];
            }
        });
        if head.headers.get("authorization").map(HeaderValue::as_bytes) != Some(key.as_bytes()) {
            mood = Mood::Refuses;
        }
        let status = match mood {
            _ if !is_right || !["on", "off"].contains(&state) => StatusCode::BAD_REQUEST,
            Mood::Fine | Mood::Sometimes => StatusCode::OK,
            Mood::Refuses => StatusCode::UNAUTHORIZED,
            Mood::Unknown => StatusCode::NOT_FOUND,
            Mood::Busy => StatusCode::SERVICE_UNAVAILABLE,
            Mood::Moved => StatusCode::TEMPORARY_REDIRECT,
            Mood::Stuck => std::future::pending().await,
            Mood::Late(after) => {
                let (app, report) = (self.clone(), report.clone());
                // Whoever called has gone by then.
                tokio::spawn(async move {
                    tokio::time::sleep(after).await;
                    app.take(report);
                });
                std::future::pending().await
            }
        };
        if status.is_success() {
            self.take(report);
        } else {
            self.heard
                .send_modify(|heard| heard.turned_away.push(report));
        }
        if status.is_redirection() {
            let to = format!("http://{}/elsewhere", self.address);
            let to = HeaderValue::from_str(&to).unwrap();
            answer.headers_mut().insert(LOCATION, to);
        }
        *answer.status_mut() = status;
        Ok(answer)
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [port, key] = args.as_slice() else {
        eprintln!("usage: pretend-screen-time PORT KEY");
        std::process::exit(2);
    };
    let app = PretendApp::start(port.parse().unwrap(), key).await;
    println!("it listens on  http://{}/tv", app.address);
    let moods = app.clone();
    std::thread::spawn(move || {
        for line in std::io::stdin().lines().map_while(Result::ok) {
            moods.mood(match line.trim() {
                "fine" => Mood::Fine,
                "refuses" => Mood::Refuses,
                "unknown" => Mood::Unknown,
                "busy" => Mood::Busy,
                "moved" => Mood::Moved,
                "stuck" => Mood::Stuck,
                "late" => Mood::Late(Duration::from_secs(15)),
                "sometimes" => Mood::Sometimes,
                _ => continue,
            });
        }
    });
    let (mut taken, mut turned_away) = (0, 0);
    loop {
        let heard = app
            .until(|heard| heard.taken.len() > taken || heard.turned_away.len() > turned_away)
            .await;
        for report in &heard.turned_away[turned_away..] {
            println!("turned away: {report}");
        }
        for report in &heard.taken[taken..] {
            println!("{report}");
        }
        (taken, turned_away) = (heard.taken.len(), heard.turned_away.len());
    }
}
