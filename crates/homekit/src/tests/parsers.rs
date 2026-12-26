//! Random and damaged input. The seed is fixed, so a failure comes back.

use std::sync::atomic::Ordering::Relaxed;

use ed25519_dalek::Signer;
use serde_json::{Value, json};
use x25519_dalek::{PublicKey, StaticSecret};

use super::{
    CODE, Folder, LIGHT, LOCK, Mood, Rig, controller::Person, controller::request, create_state,
};
use crate::{
    Property, Refusal, SetupCode, State,
    crypto::{Refused, derive_key, seal},
    frames::Direction,
    http::take_request,
    pairing::{Access, Setup, Verify, manage},
    store::{Pairing, Store},
    tlv::{self, Tlv, encode},
};

/// Xorshift. It only has to be varied, not secret.
struct Random(std::sync::atomic::AtomicU64);

impl Random {
    fn new(seed: u64) -> Self {
        Self(seed.into())
    }

    fn below(&self, end: usize) -> usize {
        let mut x = self.0.load(Relaxed);
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0.store(x, Relaxed);
        usize::try_from(x >> 33).unwrap() % end
    }

    fn byte(&self) -> u8 {
        u8::try_from(self.below(256)).unwrap()
    }

    fn bytes(&self, most: usize) -> Vec<u8> {
        (0..self.below(most + 1)).map(|_| self.byte()).collect()
    }

    /// Something that was right once.
    fn damage(&self, good: &[u8]) -> Vec<u8> {
        let mut bytes = good.to_vec();
        for _ in 0..=self.below(3) {
            let at = self.below(bytes.len().max(1));
            match self.below(5) {
                0 => bytes.truncate(at),
                1 if at < bytes.len() => bytes[at] = self.byte(),
                2 if at < bytes.len() => bytes[at] ^= 1 << self.below(8),
                3 if at < bytes.len() => drop(bytes.remove(at)),
                _ => bytes.insert(at.min(bytes.len()), self.byte()),
            }
        }
        bytes
    }
}

#[test]
fn tlv_comes_back_as_it_was_and_garbage_is_refused() {
    let random = Random::new(1);
    for _ in 0..2000 {
        let items: Vec<(u8, Vec<u8>)> = (0..5).map(|kind| (kind, random.bytes(700))).collect();
        let slices: Vec<(u8, &[u8])> = items
            .iter()
            .map(|(kind, value)| (*kind, value.as_slice()))
            .collect();
        let bytes = encode(&slices);
        let parsed = Tlv::parse(&bytes).unwrap();
        assert!(
            items
                .iter()
                .all(|(kind, value)| parsed.get(*kind) == Some(value))
        );
        assert!(Tlv::parse(&bytes[..bytes.len() - 1]).is_none() || items[4].1.is_empty());
        let _ = Tlv::parse(&random.damage(&bytes));
        let _ = Tlv::parse(&random.bytes(100));
    }
    // The same type twice, split by another one or not.
    for twice in [
        &[6, 1, 1, 6, 1, 3][..],
        &[6, 1, 1, 0, 1, 0, 6, 1, 3],
        &[6],
        &[6, 2, 1],
    ] {
        assert!(Tlv::parse(twice).is_none(), "{twice:?}");
    }
}

#[test]
fn damaged_requests_and_frames_dont_panic() {
    let random = Random::new(2);
    let good = request(
        "PUT",
        "/characteristics?id=2.11",
        br#"{"characteristics":[]}"#,
    );
    let secret = [7; 32];
    let frames = Direction::from_controller(&secret)
        .unwrap()
        .seal(&[1; 1500])
        .unwrap();
    for _ in 0..20_000 {
        let mut bytes = random.damage(&good);
        let size = bytes.len();
        match take_request(&mut bytes, 100) {
            Ok(Some(request)) => assert!(request.body.len() <= 100 && bytes.len() < size),
            Ok(None) => assert_eq!(bytes.len(), size),
            Err(Refused) => {}
        }
        let _ = take_request(&mut random.bytes(200), 100);
    }
    for _ in 0..2000 {
        let damaged = random.damage(&frames);
        let mut plain = Vec::new();
        let mut whole = Direction::from_controller(&secret).unwrap();
        let ended = whole.open(&mut damaged.clone(), &mut plain).is_err() || plain.len() < 1500;
        assert!(
            ended || damaged.starts_with(&frames),
            "a damaged frame was taken for a good one"
        );
        assert!(plain.iter().all(|byte| *byte == 1));
    }
}

#[test]
fn damaged_pairing_messages_let_nobody_in() {
    let random = Random::new(3);
    let folder = Folder::new();
    create_state(&folder.state_file()).unwrap();
    let access = Access::new(
        Store::open(&folder.state_file()).unwrap(),
        SetupCode::new(CODE).unwrap(),
    );
    let long = [9; 384];
    let messages = [
        encode(&[
            (tlv::STATE, &[3]),
            (tlv::PUBLIC_KEY, &long),
            (tlv::PROOF, &[1; 64]),
        ]),
        encode(&[(tlv::STATE, &[5]), (tlv::ENCRYPTED, &[1; 150])]),
        encode(&[(tlv::STATE, &[1]), (tlv::PUBLIC_KEY, &[9; 32])]),
        encode(&[(tlv::STATE, &[3]), (tlv::ENCRYPTED, &[1; 120])]),
    ];
    let (mut setup, mut verify) = (Setup::default(), Verify::default());
    for round in 0..4000 {
        let message = random.damage(&messages[round % messages.len()]);
        if let Some(answer) = setup.handle(&access, &message) {
            assert!(!answer.pairings_changed);
        }
        if let Some((_, verified)) = verify.handle(&access, &message) {
            assert!(verified.is_none());
        }
        let _ = setup.handle(&access, &random.bytes(60));
    }
    assert!(!access.store().paired());

    // An admin's own messages, damaged: they may do something, but never leave it without an admin.
    let owner = Person::new("owner");
    let owner = Pairing {
        id: owner.id.clone(),
        key: owner.public(),
        admin: true,
    };
    access.store().add(owner.clone()).unwrap();
    let friend = Person::new("friend").public();
    let add = encode(&[
        (tlv::STATE, &[1]),
        (tlv::METHOD, &[3]),
        (tlv::IDENTIFIER, b"friend"),
        (tlv::PUBLIC_KEY, &friend),
        (tlv::PERMISSIONS, &[1]),
    ]);
    for _ in 0..300 {
        let _ = manage(&access, &owner, &random.damage(&add));
    }
    assert!(
        access
            .store()
            .pairing("owner")
            .is_some_and(|known| *known == owner)
    );
}

/// Anyone can encrypt the last message of pair-verify right. Only what is in it lets someone in.
#[test]
fn damage_inside_the_encryption_lets_nobody_in() {
    let random = Random::new(5);
    let folder = Folder::new();
    create_state(&folder.state_file()).unwrap();
    let access = Access::new(
        Store::open(&folder.state_file()).unwrap(),
        SetupCode::new(CODE).unwrap(),
    );
    let owner = Person::new("owner");
    let pairing = Pairing {
        id: owner.id.clone(),
        key: owner.public(),
        admin: true,
    };
    access.store().add(pairing).unwrap();
    let mut verify = Verify::default();
    let mut good = 0;
    for round in 0..1500 {
        let secret = StaticSecret::from([7; 32]);
        let ours = PublicKey::from(&secret).to_bytes();
        let m1 = encode(&[(tlv::STATE, &[1]), (tlv::PUBLIC_KEY, &ours)]);
        let m2 = Tlv::parse(&verify.handle(&access, &m1).unwrap().0.tlv).unwrap();
        let theirs: [u8; 32] = m2.get(tlv::PUBLIC_KEY).unwrap().try_into().unwrap();
        let shared = secret.diffie_hellman(&PublicKey::from(theirs));
        let (salt, info) = ("Pair-Verify-Encrypt-Salt", "Pair-Verify-Encrypt-Info");
        let key = derive_key(shared.as_bytes(), salt, info).unwrap();
        let signature = owner
            .key
            .sign(&[&ours, b"owner".as_slice(), &theirs].concat());
        let inside = encode(&[
            (tlv::IDENTIFIER, b"owner"),
            (tlv::SIGNATURE, &signature.to_bytes()),
        ]);
        let sent = if round % 100 == 0 {
            inside.clone()
        } else {
            random.damage(&inside)
        };
        let sealed = seal(&key, *b"PV-Msg03", b"", &sent).unwrap();
        let m3 = encode(&[(tlv::STATE, &[3]), (tlv::ENCRYPTED, &sealed)]);
        let (_, verified) = verify.handle(&access, &m3).unwrap();
        good += u32::from(sent == inside);
        // Something unknown at the end is fine. The name and the signature must be whole.
        let whole = Tlv::parse(&sent).is_some_and(|items| {
            items.get(tlv::IDENTIFIER) == Some(b"owner")
                && items.get(tlv::SIGNATURE) == Some(&signature.to_bytes())
        });
        assert_eq!(verified.is_some(), whole, "{sent:?}");
    }
    assert!(good >= 15);
}

/// However it all falls together, what a controller was last told is so, or it was told an error.
#[tokio::test]
async fn a_controller_always_ends_up_with_the_truth() {
    let rig = Rig::new().await;
    let random = Random::new(6);
    let owner = rig.let_in("owner", true);
    let mut line = rig.session(&owner).await;
    let value = |json: &Value| json["characteristics"][0]["value"].as_bool();
    // What it believes, and what it follows.
    let (mut told, mut follows): (Option<bool>, bool) = (None, false);
    let mut heard = 0;
    for step in 0..700 {
        let now = {
            let states = rig.toys.states.lock().unwrap();
            states[&(LIGHT, Property::On)] == State::On(true)
        };
        match random.below(20) {
            0..6 => {
                // Someone else, or the switch on the wall. Sometimes it goes back at once.
                let mut on = now;
                for _ in 0..=random.below(2) {
                    on = !on;
                    let state = State::On(on);
                    let place = (LIGHT, Property::On);
                    rig.toys.states.lock().unwrap().insert(place, state);
                    rig.bridge.changed(LIGHT, state).unwrap();
                }
            }
            6..9 => {
                let (_, answer) = line.get("/characteristics?id=2.11").await;
                heard += line.events.len(); // they came before the answer
                line.events.clear();
                told = value(&answer);
            }
            9..12 => {
                let on = random.below(2) == 1;
                let works = line.write((LIGHT, 11), json!(on)).await == 0;
                told = if works { Some(on) } else { None };
                if works {
                    rig.bridge.changed(LIGHT, State::On(on)).unwrap();
                }
            }
            12..15 => {
                follows = random.below(4) > 0;
                let body =
                    json!({ "characteristics": [{ "aid": LIGHT, "iid": 11, "ev": follows }] });
                line.json("PUT", "/characteristics", &body).await;
            }
            15 => {
                line = rig.session(&owner).await;
                (told, follows) = (None, false);
            }
            _ => {
                // It drops out, or it is back. Whoever runs the devices says so.
                let mut moods = rig.toys.moods.lock().unwrap();
                if moods.remove(&LIGHT).is_none() {
                    moods.insert(LIGHT, Mood::Refuses(Refusal::Unreachable));
                } else {
                    rig.bridge.changed(LIGHT, State::On(now)).unwrap();
                }
            }
        }
        // Another answer shows that everything before it has arrived.
        line.get("/characteristics?id=3.21").await;
        line.get("/characteristics?id=3.21").await;
        while let Some(event) = line.events.pop_front() {
            heard += 1;
            told = value(&event);
        }
        let states = rig.toys.states.lock().unwrap();
        let truth = states[&(LIGHT, Property::On)] == State::On(true);
        if let (true, Some(told)) = (follows, told) {
            assert_eq!(told, truth, "after step {step}");
        }
    }
    assert!(heard > 30, "{heard}");
}

#[tokio::test]
async fn a_running_bridge_survives_garbage() {
    let rig = Rig::new().await;
    let random = Random::new(4);
    for _ in 0..150 {
        rig.line().await.send_raw(&random.bytes(600)).await;
    }
    let owner = rig.let_in("owner", true);
    let mut line = rig.session(&owner).await;
    let good = json!({ "characteristics": [
        { "aid": LIGHT, "iid": 12, "value": 40, "ev": true }, { "aid": LOCK, "iid": 62, "value": 0 },
    ] });
    let good = good.to_string();
    for _ in 0..1500 {
        line.send("PUT", "/characteristics", &random.damage(good.as_bytes()))
            .await;
        let status = line.reply().await.unwrap().0;
        assert!([204, 207, 400].contains(&status), "{status}");
        let path = random.damage(b"/characteristics?id=2.11,5.62&ev=1&meta=1");
        if path.iter().all(u8::is_ascii_graphic) {
            line.send("GET", str::from_utf8(&path).unwrap(), b"").await;
            if line.reply().await.is_none() {
                line = rig.session(&owner).await; // it wasn't HTTP any more
            }
        }
    }
    assert!(
        rig.toys.writes().iter().all(|(id, _)| *id == LIGHT),
        "only a timed write moves the bolt"
    );
    rig.bridge.changed(LIGHT, State::On(true)).unwrap();
}
