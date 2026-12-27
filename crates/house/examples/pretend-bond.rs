//! A pretend Bond with one fan and its light, on this computer only. It speaks as much of Bond's
//! Local API as the driver uses, push included. The driver's tests use it too.
//!
//! ```sh
//! cargo run -p house --example pretend-bond -- 7130 0123abcd made-up-token
//! ```
//!
//! Then type `power 1`, `speed 3`, `light 0` or `brightness 60` to play somebody with the fan's own
//! remote, or a mood: `fine`, `refuses`, `stuck`, `hangs-up`, `nonsense`, `no-fan`, `no-dim`,
//! `gone`.

#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    dead_code
)]

use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use http_body_util::{BodyExt as _, Full, Limited};
use hyper::body::{Bytes, Incoming};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::watch;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mood {
    Fine,
    /// Answers every request with an error, and does nothing.
    Refuses,
    /// Every answer is held back until the mood changes. It says what was true when it was asked.
    Stuck,
    /// Does what an order says, and hangs up without an answer.
    HangsUp,
    /// Says things about its state that can't be.
    Nonsense,
    /// The device is a fireplace: it can be turned on, and it has no speeds.
    NoFan,
    /// Says yes to a brightness, and keeps the old one.
    NoDim,
    /// Nobody is there.
    Gone,
}

struct World {
    state: Value,
    listeners: Vec<SocketAddr>,
    /// The orders that arrived, such as `SetSpeed 3`.
    orders: Vec<String>,
    looks: usize,
}

#[derive(Clone)]
pub struct PretendBond {
    pub address: SocketAddr,
    device: Arc<str>,
    token: Arc<str>,
    socket: Arc<UdpSocket>,
    mood: watch::Sender<Mood>,
    world: Arc<Mutex<World>>,
}

impl PretendBond {
    /// Port 0 takes any that is free. TCP and UDP get the same one.
    pub async fn start(port: u16, device: &str, token: &str) -> Self {
        let (listener, socket) = loop {
            let listener = TcpListener::bind(("127.0.0.1", port)).await.unwrap();
            match UdpSocket::bind(listener.local_addr().unwrap()).await {
                Ok(socket) => break (listener, socket),
                Err(error) => assert_eq!(port, 0, "{error}"),
            }
        };
        let bond = Self {
            address: listener.local_addr().unwrap(),
            device: device.into(),
            token: token.into(),
            socket: Arc::new(socket),
            mood: watch::Sender::new(Mood::Fine),
            world: Arc::new(Mutex::new(World {
                state: json!({ "power": 0, "speed": 3, "light": 0, "brightness": 80 }),
                listeners: Vec::new(),
                orders: Vec::new(),
                looks: 0,
            })),
        };
        tokio::spawn(bond.clone().serve(listener));
        tokio::spawn(bond.clone().take_subscribers());
        bond
    }

    pub fn mood(&self, mood: Mood) {
        self.mood.send_replace(mood);
    }

    /// Somebody uses the remote, and the Bond pushes it.
    pub fn change(&self, field: &str, value: u8) {
        self.change_quietly(field, value);
        self.push();
    }

    /// The same, and the push gets lost.
    pub fn change_quietly(&self, field: &str, value: u8) {
        self.world.lock().unwrap().state[field] = value.into();
    }

    pub fn orders(&self) -> Vec<String> {
        self.world.lock().unwrap().orders.clone()
    }

    /// How often somebody asked for the state.
    pub fn looks(&self) -> usize {
        self.world.lock().unwrap().looks
    }

    /// Who gets the pushes.
    pub fn listeners(&self) -> Vec<SocketAddr> {
        self.world.lock().unwrap().listeners.clone()
    }

    /// The packet that says how the fan is now.
    pub fn packet(&self) -> String {
        let (topic, state) = (
            format!("devices/{}/state", self.device),
            self.world.lock().unwrap().state.clone(),
        );
        let packet = json!({ "B": "PRETEND", "t": topic, "s": 200, "m": 0, "b": state });
        format!("{packet}\n")
    }

    fn push(&self) {
        if *self.mood.borrow() != Mood::Gone {
            self.send(&self.packet());
        }
    }

    /// Pushes anything at all.
    pub fn send(&self, packet: &str) {
        for listener in self.listeners() {
            let _ = self.socket.try_send_to(packet.as_bytes(), listener);
        }
    }

    async fn take_subscribers(self) {
        let mut packet = [0; 16];
        loop {
            let Ok((_, from)) = self.socket.recv_from(&mut packet).await else {
                continue;
            };
            if *self.mood.borrow() != Mood::Gone {
                let listeners = &mut self.world.lock().unwrap().listeners;
                if !listeners.contains(&from) {
                    listeners.push(from);
                }
                let _ = self.socket.try_send_to(b"{\"B\":\"PRETEND\"}\n", from);
            }
        }
    }

    async fn serve(self, listener: TcpListener) {
        let mut mood = self.mood.subscribe();
        let mut listener = Some(listener);
        loop {
            mood.wait_for(|mood| *mood != Mood::Gone).await.unwrap();
            let here = match listener.take() {
                Some(listener) => listener,
                None => TcpListener::bind(self.address).await.unwrap(),
            };
            loop {
                tokio::select! {
                    Ok((stream, _)) = here.accept() => {
                        tokio::spawn(self.clone().connection(stream));
                    }
                    _ = mood.wait_for(|mood| *mood == Mood::Gone) => break,
                }
            }
        }
    }

    async fn connection(self, stream: TcpStream) {
        let answer = service_fn(|request| self.answer(request));
        let _ = http1::Builder::new()
            .serve_connection(TokioIo::new(stream), answer)
            .await;
    }

    /// An error hangs up.
    async fn answer(&self, request: Request<Incoming>) -> Result<Response<Full<Bytes>>, HangUp> {
        let mood = *self.mood.borrow();
        let token = request.headers().get("bond-token");
        let (status, body) = if token.is_none_or(|token| token != &*self.token) {
            let error = json!({ "_error_id": 1, "_error_msg": "You need authentication" });
            (StatusCode::UNAUTHORIZED, error)
        } else if mood == Mood::Refuses {
            (StatusCode::INTERNAL_SERVER_ERROR, json!({}))
        } else {
            self.do_it(request, mood).await
        };
        match mood {
            Mood::HangsUp => return Err(HangUp),
            Mood::Stuck => {
                let mut mood = self.mood.subscribe();
                let _ = mood.wait_for(|mood| *mood != Mood::Stuck).await;
            }
            _ => {}
        }
        let mut response = Response::new(Full::new(Bytes::from(body.to_string())));
        *response.status_mut() = status;
        Ok(response)
    }

    async fn do_it(&self, request: Request<Incoming>, mood: Mood) -> (StatusCode, Value) {
        let (head, body) = request.into_parts();
        let body = Limited::new(body, 1024).collect().await;
        let body = body.map(http_body_util::Collected::to_bytes);
        let body: Value = serde_json::from_slice(&body.unwrap_or_default()).unwrap_or_default();
        // Like a real one, it takes an ID in capitals or without the zeros at its start.
        let id = |text: &str| u64::from_str_radix(text, 16).ok();
        let path = head.uri.path().strip_prefix("/v2/devices/");
        let path = path.unwrap_or_default();
        let (device, what) = path.split_at(path.find('/').unwrap_or(path.len()));
        if id(device).is_none() || id(device) != id(&self.device) {
            return (StatusCode::NOT_FOUND, json!({}));
        }
        match (&head.method, what) {
            (&Method::GET, "") => {
                let actions = "TurnOn TurnOff SetSpeed TurnLightOn TurnLightOff SetBrightness";
                let actions: Vec<_> = actions.split(' ').collect();
                (StatusCode::OK, json!({ "type": "CF", "actions": actions }))
            }
            (&Method::GET, "/properties") if mood == Mood::NoFan => (StatusCode::OK, json!({})),
            (&Method::GET, "/properties") => (
                StatusCode::OK,
                json!({ "max_speed": 6, "trust_state": false }),
            ),
            (&Method::GET, "/state") => {
                let mut world = self.world.lock().unwrap();
                world.looks += 1;
                let nonsense =
                    json!({ "power": "maybe", "speed": 99, "light": 1, "brightness": 101 });
                let state = world.state.clone();
                let state = if mood == Mood::Nonsense {
                    nonsense
                } else {
                    state
                };
                (StatusCode::OK, state)
            }
            (&Method::PUT, action) => {
                let action = action.strip_prefix("/actions/").unwrap_or_default();
                let done = self.act(action, body.get("argument").and_then(Value::as_u64));
                let status = if done {
                    StatusCode::OK
                } else {
                    StatusCode::BAD_REQUEST
                };
                (status, json!({}))
            }
            _ => (StatusCode::NOT_FOUND, json!({})),
        }
    }

    fn act(&self, action: &str, argument: Option<u64>) -> bool {
        {
            let mut world = self.world.lock().unwrap();
            let order = argument.map_or(action.into(), |argument| format!("{action} {argument}"));
            world.orders.push(order);
            let state = &mut world.state;
            match (action, argument) {
                ("TurnOn", _) => state["power"] = 1.into(),
                ("TurnOff", _) => state["power"] = 0.into(),
                // Zero is ignored, and too much is the most.
                ("SetSpeed" | "SetBrightness", Some(0)) => {}
                ("SetSpeed", Some(speed)) => {
                    state["power"] = 1.into();
                    state["speed"] = speed.min(6).into();
                }
                ("TurnLightOn", _) => state["light"] = 1.into(),
                ("TurnLightOff", _) => state["light"] = 0.into(),
                ("SetBrightness", _) if *self.mood.borrow() == Mood::NoDim => {}
                ("SetBrightness", Some(percent)) => state["brightness"] = percent.min(100).into(),
                _ => return false,
            }
        }
        self.push();
        true
    }
}

#[derive(Debug)]
struct HangUp;

impl std::fmt::Display for HangUp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("hanging up")
    }
}

impl std::error::Error for HangUp {}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Infallible> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [port, device, token] = args.as_slice() else {
        panic!("usage: pretend-bond PORT DEVICE TOKEN");
    };
    let port = port.parse().expect("the port is a number");
    let bond = PretendBond::start(port, device, token).await;
    eprintln!("pretend-bond: listening on {}", bond.address);
    let typed = bond.clone();
    std::thread::spawn(move || {
        for line in std::io::stdin().lines().map_while(Result::ok) {
            match line.trim().split_once(' ') {
                None => match line.trim() {
                    "fine" => typed.mood(Mood::Fine),
                    "refuses" => typed.mood(Mood::Refuses),
                    "stuck" => typed.mood(Mood::Stuck),
                    "hangs-up" => typed.mood(Mood::HangsUp),
                    "nonsense" => typed.mood(Mood::Nonsense),
                    "no-fan" => typed.mood(Mood::NoFan),
                    "no-dim" => typed.mood(Mood::NoDim),
                    "gone" => typed.mood(Mood::Gone),
                    _ => eprintln!("pretend-bond: no such mood"),
                },
                Some((field @ ("power" | "speed" | "light" | "brightness"), value))
                    if value.parse::<u8>().is_ok() =>
                {
                    typed.change(field, value.parse().unwrap());
                }
                Some(_) => {
                    eprintln!("pretend-bond: power, speed, light or brightness, and a number")
                }
            }
        }
    });
    std::future::pending().await
}
