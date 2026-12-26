//! Random and damaged input. The seed is fixed, so a failure comes back.

use std::sync::atomic::Ordering::Relaxed;

use serde_json::json;

use super::{
    CODE, Folder, LIGHT, LOCK, Rig, controller::Person, controller::request, create_state,
};
use crate::{
    SetupCode, State,
    crypto::Refused,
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
