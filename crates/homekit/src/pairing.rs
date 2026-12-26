//! Who may in: pair-setup (once, with the setup code), pair-verify (for every connection), and the list of
//! controllers. This is plain logic: bytes in, bytes out, no network.

use std::{
    mem,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use ed25519_dalek::{Signature, Signer, VerifyingKey};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use x25519_dalek::{PublicKey, SharedSecret, StaticSecret};
use zeroize::Zeroizing;

use crate::{
    SetupCode,
    crypto::{Key, Refused, derive_key, open, random, seal},
    srp::{Exchange, Proven},
    store::{NotAdded, Pairing, Store},
    tlv::{self, Tlv},
};

/// What a pairing error may say, from table 5-5 of the specification.
#[derive(Clone, Copy)]
enum Error {
    Unknown = 1,
    /// A wrong setup code, signature or key. It doesn't say which.
    Authentication = 2,
    MaxPeers = 4,
    MaxTries = 5,
    Unavailable = 6,
    Busy = 7,
}

impl From<Refused> for Error {
    fn from(_: Refused) -> Self {
        Self::Authentication
    }
}

impl From<std::io::Error> for Error {
    fn from(_: std::io::Error) -> Self {
        Self::Unknown
    }
}

/// The answer to a pairing message.
pub(crate) struct Answer {
    pub(crate) tlv: Vec<u8>,
    /// The list of controllers is another one now.
    pub(crate) pairings_changed: bool,
}

fn answer(state: u8, result: Result<Vec<u8>, Error>, pairings_changed: bool) -> Answer {
    let mut tlv = tlv::encode(&[(tlv::STATE, &[state])]);
    match result {
        Ok(items) => tlv.extend(items),
        Err(error) => tlv.extend(tlv::encode(&[(tlv::ERROR, &[error as u8])])),
    }
    Answer {
        tlv,
        pairings_changed,
    }
}

pub(crate) struct Access {
    store: Mutex<Store>,
    code: SetupCode,
    /// One setup at a time.
    turn: Arc<Semaphore>,
}

impl Access {
    pub(crate) fn new(store: Store, code: SetupCode) -> Self {
        Self {
            store: Mutex::new(store),
            code,
            turn: Arc::new(Semaphore::new(1)),
        }
    }

    pub(crate) fn store(&self) -> MutexGuard<'_, Store> {
        self.store.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Still a controller, and it was never removed meanwhile.
    pub(crate) fn knows(&self, controller: &Pairing) -> bool {
        self.store()
            .pairing(&controller.id)
            .is_some_and(|known| known.is_still(controller))
    }
}

/// Pair-setup on one connection.
#[derive(Default)]
pub(crate) struct Setup {
    step: SetupStep,
    turn: Option<OwnedSemaphorePermit>,
}

#[derive(Default)]
enum SetupStep {
    #[default]
    None,
    /// We sent our public key.
    Started(Box<Exchange>),
    /// The controller knows the code.
    Proven(Box<Proven>),
}

impl Setup {
    /// It is this connection's turn to set up.
    pub(crate) fn busy(&self) -> bool {
        self.turn.is_some()
    }

    /// `None` means that it wasn't a pair-setup message.
    pub(crate) fn handle(&mut self, access: &Access, body: &[u8]) -> Option<Answer> {
        let request = Tlv::parse(body)?;
        let state = request.byte(tlv::STATE)?;
        // The step is taken: after any mistake it starts all over.
        let result = match (state, mem::take(&mut self.step)) {
            (1, _) => self.start(access, &request),
            (3, SetupStep::Started(exchange)) => self.check_code(access, *exchange, &request),
            (5, SetupStep::Proven(proven)) => finish_setup(access, &proven, &request),
            (3 | 5, _) => Err(Error::Unknown),
            _ => return None,
        };
        if state == 5 || result.is_err() {
            self.turn = None;
        }
        let paired = state == 5 && result.is_ok();
        Some(answer(state + 1, result, paired))
    }

    fn start(&mut self, access: &Access, request: &Tlv) -> Result<Vec<u8>, Error> {
        {
            let store = access.store();
            if store.paired() {
                return Err(Error::Unavailable);
            }
            if !store.may_try_setup() {
                return Err(Error::MaxTries);
            }
        }
        // 1 asks for Apple's authentication chip too. Without one the same answer is right.
        if !matches!(request.byte(tlv::METHOD), Some(0 | 1)) {
            return Err(Error::Unknown);
        }
        if self.turn.is_none() {
            let turn = Arc::clone(&access.turn).try_acquire_owned();
            self.turn = Some(turn.map_err(|_| Error::Busy)?);
        }
        let exchange = Exchange::start(access.code.text())?;
        let reply = tlv::encode(&[
            (tlv::PUBLIC_KEY, &exchange.public),
            (tlv::SALT, &exchange.salt),
        ]);
        self.step = SetupStep::Started(Box::new(exchange));
        Ok(reply)
    }

    fn check_code(
        &mut self,
        access: &Access,
        exchange: Exchange,
        request: &Tlv,
    ) -> Result<Vec<u8>, Error> {
        let public = request.get(tlv::PUBLIC_KEY).ok_or(Error::Unknown)?;
        let proof = request.get(tlv::PROOF).ok_or(Error::Unknown)?;
        access.store().count_setup()?;
        let proven = exchange
            .finish(public, proof)
            .inspect_err(|_| log::warn!("a wrong HomeKit setup code"))?;
        let reply = tlv::encode(&[(tlv::PROOF, proven.proof.as_ref())]);
        self.step = SetupStep::Proven(Box::new(proven));
        Ok(reply)
    }
}

/// The controller and the bridge give each other their long-term keys, under the key that SRP made.
fn finish_setup(access: &Access, proven: &Proven, request: &Tlv) -> Result<Vec<u8>, Error> {
    let srp = proven.key.as_ref();
    let key = derive_key(srp, "Pair-Setup-Encrypt-Salt", "Pair-Setup-Encrypt-Info")?;
    let theirs = open(
        &key,
        *b"PS-Msg05",
        b"",
        request.get(tlv::ENCRYPTED).ok_or(Error::Unknown)?,
    )?;
    let theirs = Tlv::parse(&theirs).ok_or(Error::Authentication)?;
    let id = theirs.get(tlv::IDENTIFIER).ok_or(Error::Authentication)?;
    let public = theirs.get(tlv::PUBLIC_KEY).ok_or(Error::Authentication)?;
    let pairing = controller(id, public, true).ok_or(Error::Authentication)?;
    let signer = derive_key(
        srp,
        "Pair-Setup-Controller-Sign-Salt",
        "Pair-Setup-Controller-Sign-Info",
    )?;
    check_signature(
        &pairing,
        &[signer.as_ref(), id, public],
        theirs.get(tlv::SIGNATURE),
    )?;

    let mut store = access.store();
    let ours = store.signing_key();
    let (device_id, public) = (
        store.device_id().as_bytes().to_owned(),
        ours.verifying_key().to_bytes(),
    );
    let signer = derive_key(
        srp,
        "Pair-Setup-Accessory-Sign-Salt",
        "Pair-Setup-Accessory-Sign-Info",
    )?;
    let message = Zeroizing::new([signer.as_ref(), &device_id, &public].concat());
    let signature = ours.sign(&message).to_bytes();
    let items = [
        (tlv::IDENTIFIER, device_id.as_slice()),
        (tlv::PUBLIC_KEY, &public),
        (tlv::SIGNATURE, &signature),
    ];
    let sealed = seal(&key, *b"PS-Msg06", b"", &tlv::encode(&items))?;
    // Last, so that nothing is saved for a setup that didn't work out.
    store.add_first(pairing)?;
    log::info!("HomeKit is set up");
    Ok(tlv::encode(&[(tlv::ENCRYPTED, &sealed)]))
}

/// Pair-verify on one connection.
#[derive(Default)]
pub(crate) struct Verify(Option<Box<Verifying>>);

struct Verifying {
    secret: SharedSecret,
    key: Key,
    ours: [u8; 32],
    theirs: [u8; 32],
}

/// A controller that proved who it is, and the secret that its session's keys come from.
pub(crate) struct Verified {
    pub(crate) controller: Pairing,
    pub(crate) secret: SharedSecret,
}

impl Verify {
    /// `None` means that it wasn't a pair-verify message.
    pub(crate) fn handle(
        &mut self,
        access: &Access,
        body: &[u8],
    ) -> Option<(Answer, Option<Verified>)> {
        let request = Tlv::parse(body)?;
        let state = request.byte(tlv::STATE)?;
        let mut verified = None;
        let result = match (state, self.0.take()) {
            (1, _) => self.start(access, &request),
            (3, Some(started)) => finish_verify(access, *started, &request).map(|it| {
                verified = Some(it);
                Vec::new()
            }),
            (3, None) => Err(Error::Unknown),
            _ => return None,
        };
        Some((answer(state + 1, result, false), verified))
    }

    fn start(&mut self, access: &Access, request: &Tlv) -> Result<Vec<u8>, Error> {
        let theirs: Option<[u8; 32]> = request
            .get(tlv::PUBLIC_KEY)
            .and_then(|key| key.try_into().ok());
        let theirs = theirs.ok_or(Error::Unknown)?;
        let secret = StaticSecret::from(*random::<32>()?);
        let ours = PublicKey::from(&secret).to_bytes();
        let secret = secret.diffie_hellman(&PublicKey::from(theirs));
        // With one of the few keys of low order the secret would be 0, whoever we are.
        if !secret.was_contributory() {
            return Err(Error::Authentication);
        }
        let key = derive_key(
            secret.as_bytes(),
            "Pair-Verify-Encrypt-Salt",
            "Pair-Verify-Encrypt-Info",
        )?;

        let store = access.store();
        let device_id = store.device_id().as_bytes();
        let signature = store
            .signing_key()
            .sign(&[&ours, device_id, &theirs].concat())
            .to_bytes();
        let items = tlv::encode(&[(tlv::IDENTIFIER, device_id), (tlv::SIGNATURE, &signature)]);
        let sealed = seal(&key, *b"PV-Msg02", b"", &items)?;
        self.0 = Some(Box::new(Verifying {
            secret,
            key,
            ours,
            theirs,
        }));
        Ok(tlv::encode(&[
            (tlv::PUBLIC_KEY, &ours),
            (tlv::ENCRYPTED, &sealed),
        ]))
    }
}

fn finish_verify(access: &Access, started: Verifying, request: &Tlv) -> Result<Verified, Error> {
    let Verifying {
        secret,
        key,
        ours,
        theirs,
    } = started;
    let sealed = request.get(tlv::ENCRYPTED).ok_or(Error::Unknown)?;
    let items = Tlv::parse(&open(&key, *b"PV-Msg03", b"", sealed)?).ok_or(Error::Authentication)?;
    let id = items.get(tlv::IDENTIFIER).ok_or(Error::Authentication)?;
    let controller = str::from_utf8(id)
        .ok()
        .and_then(|id| access.store().pairing(id).cloned());
    let controller = controller.ok_or(Error::Authentication)?;
    check_signature(
        &controller,
        &[&theirs, id, &ours],
        items.get(tlv::SIGNATURE),
    )?;
    Ok(Verified { controller, secret })
}

/// `/pairings`: an admin adds, removes or lists controllers. `None` means that it wasn't such a message.
pub(crate) fn manage(access: &Access, by: &Pairing, body: &[u8]) -> Option<Answer> {
    let request = Tlv::parse(body)?;
    let (Some(1), Some(method)) = (request.byte(tlv::STATE), request.byte(tlv::METHOD)) else {
        return None;
    };
    let mut store = access.store();
    // What it may do now, not when it connected.
    if !store
        .pairing(&by.id)
        .is_some_and(|known| known.is_still(by) && known.admin)
    {
        return Some(answer(2, Err(Error::Authentication), false));
    }
    let before = store.pairings().to_vec();
    let result = match method {
        3 => add(&mut store, &request)?,
        4 => {
            let id = str::from_utf8(request.get(tlv::IDENTIFIER)?).ok()?;
            store.remove(id).map_err(Error::from).map(|()| Vec::new())
        }
        5 => return Some(answer(2, Ok(list(&store)), false)),
        _ => return None,
    };
    // Not the same as whether it went well: see `Store::change`.
    let changed = store.pairings() != before;
    if changed {
        log::info!(
            "HomeKit's controllers changed, there are {} now",
            store.pairings().len()
        );
    }
    Some(answer(2, result, changed))
}

fn add(store: &mut Store, request: &Tlv) -> Option<Result<Vec<u8>, Error>> {
    let admin = match request.byte(tlv::PERMISSIONS)? {
        0 => false,
        1 => true,
        _ => return None,
    };
    let pairing = controller(
        request.get(tlv::IDENTIFIER)?,
        request.get(tlv::PUBLIC_KEY)?,
        admin,
    )?;
    let added = store.add(pairing).map_err(|error| match error {
        NotAdded::Full => Error::MaxPeers,
        NotAdded::Taken | NotAdded::NotSaved => Error::Unknown,
    });
    Some(added.map(|()| Vec::new()))
}

fn list(store: &Store) -> Vec<u8> {
    let mut items = Vec::new();
    for pairing in store.pairings() {
        if !items.is_empty() {
            items.extend(tlv::encode(&[(tlv::SEPARATOR, b"")]));
        }
        items.extend(tlv::encode(&[
            (tlv::IDENTIFIER, pairing.id.as_bytes()),
            (tlv::PUBLIC_KEY, &pairing.key),
            (tlv::PERMISSIONS, &[pairing.admin.into()]),
        ]));
    }
    items
}

/// `None` for an ID or a key that no real controller has. Theirs are UUIDs.
fn controller(id: &[u8], key: &[u8], admin: bool) -> Option<Pairing> {
    let id = str::from_utf8(id)
        .ok()
        .filter(|id| (1..=36).contains(&id.len()))?;
    let key: [u8; 32] = key.try_into().ok()?;
    let weak = VerifyingKey::from_bytes(&key).ok()?.is_weak();
    (!weak && id.bytes().all(|byte| byte.is_ascii_graphic()))
        .then(|| Pairing::new(id.to_owned(), key, admin))
}

fn check_signature(by: &Pairing, message: &[&[u8]], signature: Option<&[u8]>) -> Result<(), Error> {
    let signature = signature
        .and_then(|bytes| Signature::from_slice(bytes).ok())
        .ok_or(Error::Authentication)?;
    let key = VerifyingKey::from_bytes(&by.key).map_err(|_| Error::Authentication)?;
    key.verify_strict(&Zeroizing::new(message.concat()), &signature)
        .map_err(|_| Error::Authentication)
}
