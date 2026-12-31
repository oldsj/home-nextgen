//! A pretend Apple TV, on this computer only: it can be paired, put to sleep, woken and cut off.
//!
//! It behaves as people report of real ones with tvOS 26 and 27, and so it is fussy: it answers the question only after
//! both sessions are open, and tells its news only to somebody with an ID who asked for it.

use std::{
    collections::HashMap,
    io,
    net::{Ipv4Addr, SocketAddr},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use ed25519_dalek::{Signer, SigningKey};
use tokio::{
    net::{TcpListener, TcpStream},
    select,
    sync::watch,
    task::{JoinHandle, JoinSet},
};
use zeroize::Zeroizing;

use crate::{
    Keys, Place,
    crypto::{Key, agree, check_signature, derive_key, label, one_time_key, open, random, seal},
    frames::{End, Link, MESSAGE, SETUP_NEXT, SETUP_START, VERIFY_NEXT, VERIFY_START},
    keys::id,
    opack::{self, Value, map},
    srp::{Hash, server::Exchange},
    tlv::{self, Tlv},
};

/// How a TV can be, with Apple's numbers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Attention {
    Asleep = 1,
    ScreenSaver = 2,
    Awake = 3,
    Idle = 4,
    /// There is no such number yet.
    New = 9,
}

/// What goes wrong with it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trouble {
    None,
    /// The cable is out: connections end, and there are no new ones.
    CutOff,
    /// It keeps connections, and says nothing more.
    Frozen,
    /// It shows who it is, and after that it says nothing.
    Speechless,
    /// It doesn't want to say how it is.
    Refuses,
}

#[derive(Clone, Copy)]
struct World {
    attention: Attention,
    /// Whether it says so by itself.
    tells: bool,
    trouble: Trouble,
}

struct Shared {
    id: String,
    key: SigningKey,
    code: String,
    clients: Mutex<HashMap<String, [u8; 32]>>,
    world: watch::Sender<World>,
    heard: Mutex<Vec<String>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

pub struct PretendTv {
    shared: Arc<Shared>,
    address: SocketAddr,
    task: JoinHandle<()>,
}

/// Something was odd, so the connection ends.
struct Odd;

impl<T: std::fmt::Debug> From<T> for Odd {
    fn from(_: T) -> Self {
        Self
    }
}

impl PretendTv {
    /// Listens at this port of 127.0.0.1, or at any free one for 0. The TV is awake.
    ///
    /// # Errors
    /// When the port is taken.
    pub async fn start(port: u16, code: &str) -> io::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await?;
        let address = listener.local_addr()?;
        let key = random().map_err(|_| io::ErrorKind::Other)?;
        let world = World {
            attention: Attention::Awake,
            tells: true,
            trouble: Trouble::None,
        };
        let shared = Arc::new(Shared {
            id: "70766574-0000-4000-8000-000000000001".into(),
            key: SigningKey::from_bytes(&key),
            code: code.into(),
            clients: Mutex::default(),
            world: watch::channel(world).0,
            heard: Mutex::default(),
        });
        let task = tokio::spawn(accept(listener, shared.clone()));
        Ok(Self {
            shared,
            address,
            task,
        })
    }

    #[must_use]
    pub fn place(&self) -> Place {
        Place::Port(self.address)
    }

    /// Keys as if somebody had paired, without the work. `None` only when the computer has no random numbers.
    #[must_use]
    pub fn introduce(&self, name: &str) -> Option<Keys> {
        let our_key = SigningKey::from_bytes(&*random().ok()?);
        let public = our_key.verifying_key().to_bytes();
        lock(&self.shared.clients).insert(name.into(), public);
        Some(Keys {
            our_id: name.into(),
            our_key,
            tv_id: self.shared.id.clone(),
            tv_key: self.shared.key.verifying_key().to_bytes(),
        })
    }

    /// Somebody removed everyone in the TV's settings.
    pub fn forget(&self) {
        lock(&self.shared.clients).clear();
    }

    /// How many it is paired with.
    #[must_use]
    pub fn paired(&self) -> usize {
        lock(&self.shared.clients).len()
    }

    /// It falls asleep, wakes up and so on. With `tells` it says so by itself.
    pub fn set(&self, attention: Attention, tells: bool) {
        self.shared.world.send_modify(|world| {
            world.attention = attention;
            world.tells = tells;
        });
    }

    pub fn trouble(&self, trouble: Trouble) {
        self.shared
            .world
            .send_modify(|world| world.trouble = trouble);
    }

    /// The names of all messages that it got, but for those of pairing.
    #[must_use]
    pub fn heard(&self) -> Vec<String> {
        lock(&self.shared.heard).clone()
    }
}

impl Drop for PretendTv {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn accept(listener: TcpListener, shared: Arc<Shared>) {
    let mut clients = JoinSet::new();
    let mut world = shared.world.subscribe();
    loop {
        select! {
            Ok((stream, _)) = listener.accept() => {
                if world.borrow().trouble != Trouble::CutOff {
                    clients.spawn(Client::new(stream, shared.clone()).run());
                }
            }
            _ = world.changed() => {
                if world.borrow_and_update().trouble == Trouble::CutOff {
                    clients.abort_all();
                }
            }
            Some(_) = clients.join_next() => {}
        }
    }
}

/// How far a client is with showing who it is.
enum Step {
    None,
    Code(Box<Exchange>),
    Keys(Hash),
    Verify {
        secret: Key,
        key: Key,
        ours: [u8; 32],
        theirs: [u8; 32],
    },
}

struct Client {
    link: Link<TcpStream>,
    shared: Arc<Shared>,
    step: Step,
    known: bool,
    has_id: bool,
    /// The two sessions.
    open: (bool, bool),
    news: Option<String>,
}

impl Client {
    fn new(stream: TcpStream, shared: Arc<Shared>) -> Self {
        Self {
            link: Link::new(stream),
            shared,
            step: Step::None,
            known: false,
            has_id: false,
            open: (false, false),
            news: None,
        }
    }

    async fn run(mut self) -> Result<(), Odd> {
        let mut world = self.shared.world.subscribe();
        let mut told = world.borrow_and_update().attention;
        loop {
            select! {
                message = self.link.receive() => {
                    let (kind, message) = message?;
                    if world.borrow().trouble != Trouble::Frozen {
                        self.answer(kind, &message).await?;
                    }
                }
                changed = world.changed() => {
                    changed?;
                    let World { attention, tells, trouble } = *world.borrow_and_update();
                    if attention != told && tells && self.has_id && self.open.1 && !matches!(trouble, Trouble::Frozen | Trouble::Speechless)
                        && let Some(news) = &self.news
                    {
                        let news = map([
                            ("_i", Value::Text(news)),
                            ("_x", Value::Int(1234)),
                            ("_c", map([("state", Value::Int(attention as u64))])),
                            ("_t", Value::Int(1)),
                        ]);
                        self.link.send(MESSAGE, &opack::encode(&news)).await?;
                    }
                    told = attention;
                }
            }
        }
    }

    async fn answer(&mut self, kind: u8, message: &[u8]) -> Result<(), Odd> {
        let message = opack::decode(message).ok_or(Odd)?;
        if kind == MESSAGE {
            let trouble = self.shared.world.borrow().trouble;
            return match (self.known, trouble) {
                (false, _) => Err(Odd),
                (true, Trouble::Speechless) => Ok(()),
                (true, _) => self.message(&message).await,
            };
        }
        let request = Tlv::parse(message.bytes("_pd").ok_or(Odd)?).ok_or(Odd)?;
        let state = request.byte(tlv::STATE).ok_or(Odd)?;
        let step = std::mem::replace(&mut self.step, Step::None);
        let mut secret = None;
        let (back, answer) = match (kind, state, step) {
            (SETUP_START, 1, _) => (SETUP_NEXT, self.show_code()?),
            (SETUP_NEXT, 3, Step::Code(exchange)) => {
                (SETUP_NEXT, self.check_code(*exchange, &request)?)
            }
            (SETUP_NEXT, 5, Step::Keys(key)) => (SETUP_NEXT, self.swap_keys(&key, &request)?),
            (VERIFY_START, 1, _) => (VERIFY_NEXT, self.show_who_we_are(&request)?),
            (
                VERIFY_NEXT,
                3,
                Step::Verify {
                    secret: agreed,
                    key,
                    ours,
                    theirs,
                },
            ) => {
                let answer = match self.check_client(&key, &theirs, &ours, &request) {
                    Ok(()) => {
                        secret = Some(agreed);
                        tlv::encode(&[(tlv::STATE, &[4])])
                    }
                    Err(Odd) => tlv::encode(&[(tlv::STATE, &[4]), (tlv::ERROR, &[2])]),
                };
                (VERIFY_NEXT, answer)
            }
            _ => return Err(Odd),
        };
        let answer = map([("_pd", Value::Bytes(&answer))]);
        self.link.send(back, &opack::encode(&answer)).await?;
        if let Some(secret) = secret {
            self.link.encrypt(&secret, End::Tv)?;
            self.known = true;
        }
        Ok(())
    }

    fn show_code(&mut self) -> Result<Zeroizing<Vec<u8>>, Odd> {
        let exchange = Exchange::start(&self.shared.code)?;
        let answer = tlv::encode(&[
            (tlv::STATE, &[2]),
            (tlv::SALT, &exchange.salt),
            (tlv::PUBLIC_KEY, &exchange.public),
        ]);
        self.step = Step::Code(Box::new(exchange));
        Ok(answer)
    }

    fn check_code(&mut self, exchange: Exchange, request: &Tlv) -> Result<Zeroizing<Vec<u8>>, Odd> {
        let public = request.get(tlv::PUBLIC_KEY).ok_or(Odd)?;
        let proof = request.get(tlv::PROOF).ok_or(Odd)?;
        Ok(match exchange.finish(public, proof) {
            Ok((key, proof)) => {
                self.step = Step::Keys(key);
                tlv::encode(&[(tlv::STATE, &[4]), (tlv::PROOF, proof.as_ref())])
            }
            Err(_) => tlv::encode(&[(tlv::STATE, &[4]), (tlv::ERROR, &[2])]),
        })
    }

    fn swap_keys(&self, secret: &Hash, request: &Tlv) -> Result<Zeroizing<Vec<u8>>, Odd> {
        let key = |salt, info| derive_key(secret.as_ref(), salt, info);
        let session = key("Pair-Setup-Encrypt-Salt", "Pair-Setup-Encrypt-Info")?;
        let sealed = request.get(tlv::ENCRYPTED).ok_or(Odd)?;
        let items = Tlv::parse(&open(&session, label(*b"PS-Msg05"), b"", sealed)?).ok_or(Odd)?;
        let name = items.get(tlv::IDENTIFIER).ok_or(Odd)?;
        let public = items.key(tlv::PUBLIC_KEY).ok_or(Odd)?;
        let theirs = key(
            "Pair-Setup-Controller-Sign-Salt",
            "Pair-Setup-Controller-Sign-Info",
        )?;
        check_signature(
            &public,
            &[theirs.as_ref(), name, &public],
            items.get(tlv::SIGNATURE),
        )?;
        lock(&self.shared.clients).insert(id(name).ok_or(Odd)?, public);

        let ours = key(
            "Pair-Setup-Accessory-Sign-Salt",
            "Pair-Setup-Accessory-Sign-Info",
        )?;
        let us = self.shared.id.as_bytes();
        let public = self.shared.key.verifying_key().to_bytes();
        let signature = self.shared.key.sign(&[ours.as_ref(), us, &public].concat());
        let about = opack::encode(&map([("name", Value::Text("Pretend TV"))]));
        let items = tlv::encode(&[
            (tlv::IDENTIFIER, us),
            (tlv::PUBLIC_KEY, &public),
            (tlv::SIGNATURE, &signature.to_bytes()),
            (tlv::ABOUT, &about),
        ]);
        let sealed = seal(&session, label(*b"PS-Msg06"), b"", &items)?;
        Ok(tlv::encode(&[
            (tlv::STATE, &[6]),
            (tlv::ENCRYPTED, &sealed),
        ]))
    }

    fn show_who_we_are(&mut self, request: &Tlv) -> Result<Zeroizing<Vec<u8>>, Odd> {
        let theirs = request.key(tlv::PUBLIC_KEY).ok_or(Odd)?;
        let (secret, ours) = one_time_key()?;
        let secret = agree(&secret, theirs)?;
        let key = derive_key(
            secret.as_ref(),
            "Pair-Verify-Encrypt-Salt",
            "Pair-Verify-Encrypt-Info",
        )?;
        let us = self.shared.id.as_bytes();
        let signature = self.shared.key.sign(&[&ours, us, &theirs].concat());
        let items = tlv::encode(&[
            (tlv::IDENTIFIER, us),
            (tlv::SIGNATURE, &signature.to_bytes()),
        ]);
        let sealed = seal(&key, label(*b"PV-Msg02"), b"", &items)?;
        self.step = Step::Verify {
            secret,
            key,
            ours,
            theirs,
        };
        Ok(tlv::encode(&[
            (tlv::STATE, &[2]),
            (tlv::PUBLIC_KEY, &ours),
            (tlv::ENCRYPTED, &sealed),
        ]))
    }

    fn check_client(
        &self,
        key: &Key,
        theirs: &[u8; 32],
        ours: &[u8; 32],
        request: &Tlv,
    ) -> Result<(), Odd> {
        let sealed = request.get(tlv::ENCRYPTED).ok_or(Odd)?;
        let items = Tlv::parse(&open(key, label(*b"PV-Msg03"), b"", sealed)?).ok_or(Odd)?;
        let name = items.get(tlv::IDENTIFIER).ok_or(Odd)?;
        let public = *lock(&self.shared.clients)
            .get(&id(name).ok_or(Odd)?)
            .ok_or(Odd)?;
        Ok(check_signature(
            &public,
            &[theirs, name, ours],
            items.get(tlv::SIGNATURE),
        )?)
    }

    async fn message(&mut self, message: &Value<'_>) -> Result<(), Odd> {
        let name = message.text("_i").ok_or(Odd)?;
        let content = message.get("_c").ok_or(Odd)?;
        lock(&self.shared.heard).push(name.into());
        let World {
            attention, trouble, ..
        } = *self.shared.world.borrow();
        let answer = match name {
            "_systemInfo" => {
                self.has_id = content.text("_i").is_some();
                Some(map([("model", Value::Text("AppleTV14,1"))]))
            }
            "_sessionStart" => {
                self.open.0 = true;
                Some(map([("_sid", Value::Int(5555))]))
            }
            "TVRCSessionStart" => {
                self.open.1 = self.open.0;
                Some(map([("ProtocolVersionKey", Value::Text("1.2"))]))
            }
            "_interest" => {
                // A newer TV: it knows only the second name.
                if let Some(Value::List(news)) = content.get("_regEvents")
                    && news.contains(&Value::Text("TVSystemStatus"))
                {
                    self.news = Some("TVSystemStatus".into());
                }
                return Ok(());
            }
            // It doesn't say no either.
            "FetchAttentionState" if self.open != (true, true) => return Ok(()),
            "FetchAttentionState" if trouble == Trouble::Refuses => None,
            "FetchAttentionState" => Some(map([("state", Value::Int(attention as u64))])),
            // Other clients also want to touch and type. It lets them think that they can.
            "_touchStart" | "_touchStop" | "_tiStart" | "_tiStop" | "_sessionStop" => Some(map([])),
            _ => None,
        };
        let number = message.get("_x").cloned().unwrap_or(Value::Null);
        let answer = match answer {
            Some(content) => map([("_c", content), ("_t", Value::Int(3)), ("_x", number)]),
            None => map([
                ("_em", Value::Text("No request handler")),
                ("_ec", Value::Int(58822)),
                ("_ed", Value::Text("RPErrorDomain")),
                ("_t", Value::Int(3)),
                ("_x", number),
            ]),
        };
        self.link.send(MESSAGE, &opack::encode(&answer)).await?;
        Ok(())
    }
}
