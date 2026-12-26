//! A pretend message service and a pretend watcher in one, on this computer only. It shows the texts
//! that would reach a phone, and every "still here". The tests of the warnings use it too.
//!
//! ```sh
//! cargo run -p house --example pretend-phone -- 7140 made-up-key
//! ```
//!
//! Type `fine`, `refuses`, `busy`, `moved` or `stuck` to change its mood.

#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    dead_code
)]

use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;

use http_body_util::{BodyExt as _, Empty, Limited};
use hyper::body::{Bytes, Incoming};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use tokio::net::TcpListener;
use tokio::sync::watch;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mood {
    #[default]
    Fine,
    /// The key isn't good any more.
    Refuses,
    /// It answers that it has no time.
    Busy,
    /// It says that it lives somewhere else now.
    Moved,
    /// It never answers.
    Stuck,
}

/// What has arrived so far.
#[derive(Clone, Debug, Default)]
pub struct Heard {
    pub mood: Mood,
    /// The priority and the text, such as `5 Kelp sink: there is water.`
    pub texts: Vec<String>,
    pub still_here: usize,
    /// Texts that it didn't take.
    pub turned_away: usize,
}

#[derive(Clone)]
pub struct PretendPhone {
    pub address: SocketAddr,
    heard: Arc<watch::Sender<Heard>>,
}

impl PretendPhone {
    pub async fn start(port: u16, key: &str) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", port)).await.unwrap();
        let phone = Self {
            address: listener.local_addr().unwrap(),
            heard: Arc::new(watch::Sender::default()),
        };
        let (serving, key) = (phone.clone(), format!("Bearer {key}"));
        tokio::spawn(async move {
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                let (phone, key) = (serving.clone(), key.clone());
                tokio::spawn(async move {
                    let answer = service_fn(|request| phone.answer(request, &key));
                    let http = http1::Builder::new();
                    let _ = http.serve_connection(TokioIo::new(stream), answer).await;
                });
            }
        });
        phone
    }

    pub fn mood(&self, mood: Mood) {
        self.heard.send_modify(|heard| heard.mood = mood);
    }

    pub fn heard(&self) -> Heard {
        self.heard.borrow().clone()
    }

    /// Waits until this is true of what it heard.
    pub async fn until(&self, enough: impl FnMut(&Heard) -> bool) -> Heard {
        let mut heard = self.heard.subscribe();
        heard.wait_for(enough).await.unwrap().clone()
    }

    async fn answer(
        &self,
        request: Request<Incoming>,
        key: &str,
    ) -> Result<Response<Empty<Bytes>>, Infallible> {
        let (head, body) = request.into_parts();
        let body = Limited::new(body, 4096).collect().await.unwrap();
        let text = String::from_utf8(body.to_bytes().to_vec()).unwrap();
        let header = |name| head.headers.get(name).and_then(|it| it.to_str().ok());
        let mood = self.heard.borrow().mood;
        if mood == Mood::Stuck {
            std::future::pending::<()>().await;
        }
        let status = match (&head.method, head.uri.path()) {
            (&Method::GET, "/still-here") => {
                self.heard.send_modify(|heard| heard.still_here += 1);
                StatusCode::OK
            }
            (&Method::POST, "/tide-cottage") => {
                let status = match mood {
                    _ if header("authorization") != Some(key) => StatusCode::FORBIDDEN,
                    Mood::Refuses => StatusCode::FORBIDDEN,
                    Mood::Busy => StatusCode::SERVICE_UNAVAILABLE,
                    Mood::Moved => StatusCode::TEMPORARY_REDIRECT,
                    Mood::Fine | Mood::Stuck => StatusCode::OK,
                };
                let priority = header("priority").unwrap_or("none");
                self.heard.send_modify(|heard| {
                    if status.is_success() {
                        heard.texts.push(format!("{priority} {text}"));
                    } else {
                        heard.turned_away += 1;
                    }
                });
                status
            }
            _ => StatusCode::NOT_FOUND,
        };
        let mut answer = Response::new(Empty::new());
        *answer.status_mut() = status;
        Ok(answer)
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [port, key] = args.as_slice() else {
        eprintln!("usage: pretend-phone PORT KEY");
        std::process::exit(2);
    };
    let phone = PretendPhone::start(port.parse().unwrap(), key).await;
    println!("texts go to  http://{}/tide-cottage", phone.address);
    println!("the watcher is  http://{}/still-here", phone.address);
    let moods = phone.clone();
    std::thread::spawn(move || {
        for line in std::io::stdin().lines().map_while(Result::ok) {
            moods.mood(match line.trim() {
                "fine" => Mood::Fine,
                "refuses" => Mood::Refuses,
                "busy" => Mood::Busy,
                "moved" => Mood::Moved,
                "stuck" => Mood::Stuck,
                _ => continue,
            });
        }
    });
    let (mut texts, mut still_here, mut turned_away) = (0, 0, 0);
    loop {
        let heard = phone
            .until(|heard| {
                heard.texts.len() > texts
                    || heard.still_here > still_here
                    || heard.turned_away > turned_away
            })
            .await;
        for text in &heard.texts[texts..] {
            println!("text: {text}");
        }
        if heard.still_here > still_here {
            println!("still here");
        }
        if heard.turned_away > turned_away {
            println!("turned a text away");
        }
        (texts, still_here) = (heard.texts.len(), heard.still_here);
        turned_away = heard.turned_away;
    }
}
