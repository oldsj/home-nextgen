//! What someone on the same network could try.

use std::{
    fs,
    io::ErrorKind,
    os::unix::fs::PermissionsExt,
    sync::{Mutex, Once},
    time::{Duration, Instant},
};

use ed25519_dalek::VerifyingKey;
use serde_json::json;
use tokio::{io::AsyncWriteExt, time::sleep};

use super::{CODE, FAN, Folder, LIGHT, LOCK, Mood, Rig, controller::request, limits};
use crate::{
    Error, SetupCode, State, create_beside, create_state, forget_controllers,
    server::Limits,
    srp::client::{modulus, prove_with, trace_of_secret},
    store::{Pairing, hex::encode},
    tests::controller::{Line, Person},
    tlv,
};

// Pairing errors.
const UNKNOWN: u8 = 1;
const AUTHENTICATION: u8 = 2;
const MAX_PEERS: u8 = 4;
const MAX_TRIES: u8 = 5;
const UNAVAILABLE: u8 = 6;
const BUSY: u8 = 7;

const LIGHT_ON: (u64, u64) = (LIGHT, 11);
const WRONG: &str = "031-45-154";

// Guessing the setup code.

#[tokio::test]
async fn guesses_are_counted_through_reconnects_and_restarts_and_then_end() {
    let rig = Rig::new().await;
    for _ in 0..97 {
        rig.bridge.shared.access.store().count_setup().unwrap();
    }
    // Apple's controller starts again on the same connection. That counts like any other.
    let mut line = rig.line().await;
    for _ in 0..2 {
        assert_eq!(line.prove_code(WRONG).await, Err(AUTHENTICATION));
    }
    drop(line);
    let rig = rig.restart().await;
    // The 100th. Hanging up before the answer doesn't make it free.
    let mut line = rig.line().await;
    line.pairing("/pair-setup", &[(tlv::STATE, &[1]), (tlv::METHOD, &[0])])
        .await
        .unwrap();
    let guess = [
        (tlv::STATE, [3].as_slice()),
        (tlv::PUBLIC_KEY, &[7; 384]),
        (tlv::PROOF, &[0; 64]),
    ];
    line.send("POST", "/pair-setup", &tlv::encode(&guess)).await;
    line.stream.shutdown().await.unwrap();
    while rig.bridge.shared.access.store().may_try_setup() {
        sleep(Duration::from_millis(5)).await;
    }

    let owner = Person::new("owner");
    assert_eq!(rig.line().await.set_up(&owner, CODE).await, Err(MAX_TRIES));
    let rig = rig.restart().await;
    assert_eq!(rig.line().await.set_up(&owner, CODE).await, Err(MAX_TRIES));

    // Only someone at the computer can open it again.
    let super::Rig { bridge, folder, .. } = rig;
    drop(bridge);
    forget_controllers(&folder.state_file()).unwrap();
    let rig = Rig::start(folder, limits()).await;
    rig.line().await.set_up(&owner, CODE).await.unwrap();
}

#[tokio::test]
async fn no_guess_when_it_cant_be_counted() {
    let rig = Rig::new().await;
    let folder =
        |mode| fs::set_permissions(&rig.folder.0, fs::Permissions::from_mode(mode)).unwrap();
    folder(0o500);
    let answers = (
        rig.line().await.prove_code(WRONG).await,
        rig.line().await.prove_code(CODE).await,
    );
    folder(0o700);
    assert_eq!(answers, (Err(UNKNOWN), Err(UNKNOWN)));

    // A power cut could still give this one back.
    rig.bridge.shared.access.store().sync = |_| Err(ErrorKind::Other.into());
    assert_eq!(rig.line().await.prove_code(CODE).await, Err(UNKNOWN));
}

#[tokio::test]
async fn an_exchange_is_good_for_one_guess() {
    let rig = Rig::new().await;
    let mut line = rig.line().await;
    line.pairing("/pair-setup", &[(tlv::STATE, &[1]), (tlv::METHOD, &[0])])
        .await
        .unwrap();
    let guess = [
        (tlv::STATE, [3].as_slice()),
        (tlv::PUBLIC_KEY, &[7; 384]),
        (tlv::PROOF, &[0; 64]),
    ];
    assert_eq!(
        line.pairing("/pair-setup", &guess).await.err(),
        Some(AUTHENTICATION)
    );
    assert_eq!(
        line.pairing("/pair-setup", &guess).await.err(),
        Some(UNKNOWN)
    );
    line.set_up(&Person::new("owner"), CODE).await.unwrap();
}

#[tokio::test]
async fn one_setup_at_a_time() {
    let rig = Rig::new().await;
    let start = [(tlv::STATE, [1].as_slice()), (tlv::METHOD, &[0])];
    let mut first = rig.line().await;
    first.pairing("/pair-setup", &start).await.unwrap();
    let mut second = rig.line().await;
    assert_eq!(
        second.pairing("/pair-setup", &start).await.err(),
        Some(BUSY)
    );
    drop(first);
    let owner = Person::new("owner");
    while second.set_up(&owner, CODE).await == Err(BUSY) {
        sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(rig.ids(), ["owner"]);
}

#[test]
fn setup_codes_that_everyone_tries_are_refused() {
    for digit in 0..10 {
        let digits = digit.to_string().repeat(8);
        assert!(
            SetupCode::new(&format!(
                "{}-{}-{}",
                &digits[..3],
                &digits[3..5],
                &digits[5..]
            ))
            .is_err()
        );
    }
    for code in [
        "123-45-678",
        concat!("876-54", "-321"),
        "10148005",
        "101-48-00",
        "101-48-0055",
        "101-4a-005",
        "",
    ] {
        assert!(
            matches!(SetupCode::new(code), Err(Error::SetupCode)),
            "{code}"
        );
    }
    assert!(SetupCode::new(CODE).is_ok());
}

#[tokio::test]
async fn a_setup_ends_in_time() {
    let rig = Rig::with(Limits {
        setup: Duration::from_millis(300),
        ..limits()
    })
    .await;
    let start = [(tlv::STATE, [1].as_slice()), (tlv::METHOD, &[0])];
    let mut line = rig.line().await;
    line.pairing("/pair-setup", &start).await.unwrap();
    sleep(Duration::from_millis(200)).await;
    line.pairing("/pair-setup", &start).await.unwrap(); // starting again gives no more time
    sleep(Duration::from_millis(200)).await;
    let mut next = rig.line().await;
    next.pairing("/pair-setup", &start).await.unwrap();
}

/// With A = 0 the shared secret is 0, and the proof needs no setup code.
#[tokio::test]
async fn public_keys_that_make_the_secret_known_are_refused() {
    let rig = Rig::new().await;
    let twice: Vec<u8> = {
        // 2N, a byte longer than N.
        let mut carry = 0;
        let mut out: Vec<u8> = modulus()
            .iter()
            .rev()
            .map(|byte| {
                let sum = u16::from(*byte) * 2 + carry;
                carry = sum >> 8;
                sum.to_le_bytes()[0]
            })
            .collect();
        out.push(u8::try_from(carry).unwrap());
        out.reverse();
        out
    };
    for a in [
        vec![],
        vec![0],
        vec![0; 384],
        modulus().to_vec(),
        twice,
        vec![1; 1000],
    ] {
        for trim in [false, true] {
            let mut line = rig.line().await;
            let m2 = line
                .pairing("/pair-setup", &[(tlv::STATE, &[1]), (tlv::METHOD, &[0])])
                .await
                .unwrap();
            let (salt, server) = (m2.get(tlv::SALT).unwrap(), m2.get(tlv::PUBLIC_KEY).unwrap());
            let mut padded = vec![0; 384_usize.saturating_sub(a.len())];
            padded.extend(&a);
            let (_, proof) = prove_with(salt, &padded, server, &[0; 384], trim);
            let m3 = [
                (tlv::STATE, [3].as_slice()),
                (tlv::PUBLIC_KEY, &a),
                (tlv::PROOF, proof.as_ref()),
            ];
            assert_eq!(
                line.pairing("/pair-setup", &m3).await.err(),
                Some(AUTHENTICATION),
                "{} bytes",
                a.len()
            );
        }
    }
    assert!(!rig.bridge.paired());
}

#[tokio::test]
async fn setup_is_over_once_paired() {
    let rig = Rig::new().await;
    let mut late = rig.line().await;
    late.prove_code(CODE).await.unwrap(); // it knows the code, and now waits
    let owner = rig.let_in("owner", true);
    let mut line = rig.line().await;
    assert_eq!(
        line.set_up(&Person::new("other"), CODE).await,
        Err(UNAVAILABLE)
    );
    let mut session = rig.session(&owner).await;
    assert_eq!(
        session.set_up(&Person::new("other"), CODE).await,
        Err(UNAVAILABLE)
    );
    let key = late.prove_code(CODE).await;
    assert_eq!(key, Err(UNAVAILABLE));
    assert_eq!(rig.ids(), ["owner"]);
}

#[tokio::test]
async fn a_setup_that_was_under_way_cant_add_a_second_owner() {
    let rig = Rig::new().await;
    let mut late = rig.line().await;
    let key = late.prove_code(CODE).await.unwrap();
    rig.let_in("owner", true);
    assert!(
        late.exchange_keys(&Person::new("other"), &key)
            .await
            .is_err()
    );
    assert_eq!(rig.ids(), ["owner"]);
}

#[tokio::test]
async fn setup_steps_cant_be_skipped() {
    let rig = Rig::new().await;
    let mut line = rig.line().await;
    let other = Person::new("other");
    // The last step first, with the key that an empty exchange would have.
    assert_eq!(line.exchange_keys(&other, &[0; 64]).await, Err(UNKNOWN));
    line.pairing("/pair-setup", &[(tlv::STATE, &[1]), (tlv::METHOD, &[0])])
        .await
        .unwrap();
    assert_eq!(line.exchange_keys(&other, &[0; 64]).await, Err(UNKNOWN));
    // The right code, then keys under another secret.
    line.prove_code(CODE).await.unwrap();
    assert_eq!(
        line.exchange_keys(&other, &[0; 64]).await,
        Err(AUTHENTICATION)
    );
    // Someone else's key, without its owner's proof.
    let key = line.prove_code(CODE).await.unwrap();
    let thief = Person::new("thief");
    assert_eq!(
        line.exchange_keys_as(&other, &thief.key, &key).await,
        Err(AUTHENTICATION)
    );
    assert!(!rig.bridge.paired());
}

/// Who knows one of these from last time could read or guess this time.
#[tokio::test]
async fn nothing_secret_is_used_twice() {
    let rig = Rig::with(Limits {
        pace: Duration::from_millis(400),
        ..limits()
    })
    .await;
    let mut seen = std::collections::BTreeSet::new();
    let mut line = rig.line().await;
    let began = Instant::now();
    for _ in 0..3 {
        let start = [(tlv::STATE, [1].as_slice()), (tlv::METHOD, &[0])];
        let m2 = line.pairing("/pair-setup", &start).await.unwrap();
        let (salt, server) = (m2.get(tlv::SALT).unwrap(), m2.get(tlv::PUBLIC_KEY).unwrap());
        seen.insert(trace_of_secret(CODE, salt, server));
        seen.insert(salt.to_vec());
        let m1 = [(tlv::STATE, [1].as_slice()), (tlv::PUBLIC_KEY, &[9; 32])];
        let m2 = line.pairing("/pair-verify", &m1).await.unwrap();
        seen.insert(m2.get(tlv::PUBLIC_KEY).unwrap().to_vec());
    }
    assert_eq!(seen.len(), 9);
    // And between two tries at the code there is a pause.
    assert!(began.elapsed() >= Duration::from_millis(1200));
}

// Getting a session.

/// The points of low order on Curve25519, from <https://cr.yp.to/ecdh.html#validate>. The shared secret with
/// any of them is 0.
#[tokio::test]
async fn keys_of_low_order_are_refused() {
    let rig = Rig::new().await;
    let middle = "ff".repeat(30);
    let points = [
        "00".repeat(32),
        format!("01{}", "00".repeat(31)),
        "e0eb7a7c3b41b8ae1656e3faf19fc46ada098deb9c32b1fd866205165f49b800".into(),
        "5f9c95bca3508c24b1d0b1559c83ef5b04445cc4581c8e86d8224eddd09f1157".into(),
        format!("ec{middle}7f"),
        format!("ed{middle}7f"),
        format!("ee{middle}7f"),
    ];
    for point in points {
        let bytes: Vec<u8> = (0..32)
            .map(|at| u8::from_str_radix(&point[at * 2..at * 2 + 2], 16).unwrap())
            .collect();
        let m1 = [(tlv::STATE, [1].as_slice()), (tlv::PUBLIC_KEY, &bytes)];
        assert_eq!(
            rig.line().await.pairing("/pair-verify", &m1).await.err(),
            Some(AUTHENTICATION),
            "{point}"
        );
    }
}

#[tokio::test]
async fn only_a_known_controller_with_its_own_key_gets_a_session() {
    let rig = Rig::new().await;
    let stranger = Person::new("stranger");
    assert_eq!(
        rig.line().await.verify(&stranger).await,
        Err(AUTHENTICATION)
    ); // before anyone is paired
    let owner = rig.let_in("owner", true);
    assert_eq!(
        rig.line().await.verify(&stranger).await,
        Err(AUTHENTICATION)
    );
    let thief = Person::new(&owner.id); // the right name, another key
    assert_eq!(rig.line().await.verify(&thief).await, Err(AUTHENTICATION));

    // The owner's own proof, taken from one connection and used on another.
    let taken = rig.line().await.start_verify(&owner).await.unwrap();
    let mut line = rig.line().await;
    let theirs = line.start_verify(&owner).await.unwrap();
    let m3 = |message: &[u8]| tlv::encode(&[(tlv::STATE, &[3]), (tlv::ENCRYPTED, message)]);
    line.send("POST", "/pair-verify", &m3(&taken.message)).await;
    assert_eq!(
        line.reply().await.unwrap().1,
        [6, 1, 4, 7, 1, AUTHENTICATION]
    );
    // And its proof is used up now.
    line.send("POST", "/pair-verify", &m3(&theirs.message))
        .await;
    assert_eq!(line.reply().await.unwrap().1, [6, 1, 4, 7, 1, UNKNOWN]);
    assert_eq!(line.get("/accessories").await.0, 470);
}

/// A false bridge on the network can't pass for the real one.
#[tokio::test]
async fn the_bridge_proves_who_it_is() {
    let rig = Rig::new().await;
    let owner = Person::new("owner");
    let mut line = rig.line().await;
    let bridge = line.set_up(&owner, CODE).await.unwrap();
    let (signed, proof) = line.start_verify(&owner).await.unwrap().signed;
    let bridge = VerifyingKey::from_bytes(&bridge).unwrap();
    bridge.verify_strict(&signed, &proof).unwrap();
}

/// Who a session belongs to never changes, not even for someone who could have a session too.
#[tokio::test]
async fn a_session_keeps_its_controller() {
    let rig = Rig::new().await;
    let (owner, guest) = (rig.let_in("owner", true), rig.let_in("guest", false));
    let mut line = rig.session(&guest).await;
    assert!(line.verify(&owner).await.is_err());
    let list = [(tlv::STATE, [1].as_slice()), (tlv::METHOD, &[5])];
    assert_eq!(
        line.pairing("/pairings", &list).await.err(),
        Some(AUTHENTICATION)
    );
}

#[tokio::test]
async fn nothing_works_before_verification() {
    let rig = Rig::new().await;
    let owner = rig.let_in("owner", true);
    let requests = [
        ("GET", "/accessories"),
        ("GET", "/characteristics?id=5.61"),
        ("PUT", "/characteristics"),
        ("PUT", "/prepare"),
        ("POST", "/pairings"),
        ("GET", "/"),
    ];
    let body = json!({ "characteristics": [{ "aid": LIGHT, "iid": 11, "value": true, "ev": true }], "pid": 1, "ttl": 1 });
    let mut line = rig.line().await;
    for halfway in [false, true] {
        if halfway {
            line.start_verify(&owner).await.unwrap();
        }
        for (method, path) in requests {
            let (status, answer) = line.json(method, path, &body).await;
            assert_eq!(
                (status, answer),
                (470, json!({ "status": -70401 })),
                "{method} {path}"
            );
        }
    }
    // Identify is for before pairing only.
    assert_eq!(line.json("POST", "/identify", &json!({})).await.0, 400);
    // Frames, without having proved anything.
    let halfway = line.start_verify(&owner).await.unwrap();
    line.begin_session(&halfway);
    line.send("GET", "/accessories", b"").await;
    assert!(line.hung_up().await);
    assert!(rig.toys.writes().is_empty() && rig.toys.identified.lock().unwrap().is_empty());
}

// Changing what goes over the wire.

#[tokio::test]
async fn frames_that_are_repeated_moved_changed_or_not_encrypted_end_the_session() {
    let rig = Rig::new().await;
    let owner = rig.let_in("owner", true);
    let body =
        json!({ "characteristics": [{ "aid": LIGHT, "iid": 11, "value": true }] }).to_string();
    let write = request("PUT", "/characteristics", body.as_bytes());
    let seal = |line: &mut Line| line.session.as_mut().unwrap().0.seal(&write).unwrap();

    let mut line = rig.session(&owner).await;
    let frame = seal(&mut line);
    line.send_raw(&frame).await;
    assert_eq!(line.reply().await.unwrap().0, 204);
    line.send_raw(&frame).await; // again
    assert!(line.hung_up().await);
    assert_eq!(rig.toys.writes(), [(LIGHT, State::On(true))]);

    let mut bad: Vec<(&str, Line, Vec<u8>)> = Vec::new();
    let mut line = rig.session(&owner).await;
    let _first = seal(&mut line);
    let second = seal(&mut line);
    bad.push(("the first one left out", line, second));
    for (what, at) in [
        ("its length", 0),
        ("its text", 9),
        ("its tag", frame.len() - 1),
    ] {
        let mut line = rig.session(&owner).await;
        let mut frame = seal(&mut line);
        frame[at] ^= 1;
        frame.extend([0; 2]); // so that there is enough when it claims to be longer
        bad.push((what, line, frame));
    }
    bad.push(("plain text", rig.session(&owner).await, write.clone()));
    let mut line = rig.session(&owner).await;
    let theirs = line.session.as_mut().unwrap().1.seal(&write).unwrap();
    bad.push(("the key of the other direction", line, theirs));
    let other = seal(&mut rig.session(&owner).await);
    bad.push(("another session's frame", rig.session(&owner).await, other));
    bad.push(("an empty frame", rig.session(&owner).await, vec![0; 18]));
    bad.push((
        "a frame over 1024 bytes",
        rig.session(&owner).await,
        vec![0xff, 0xff],
    ));
    for (what, mut line, bytes) in bad {
        line.send_raw(&bytes).await;
        assert!(line.hung_up().await, "{what}");
    }
    assert_eq!(rig.toys.writes().len(), 1);
}

/// Plain text that someone slips in right behind the controller's proof.
#[tokio::test]
async fn plain_text_behind_the_last_verify_message_is_not_obeyed() {
    let rig = Rig::new().await;
    let owner = rig.let_in("owner", true);
    let mut line = rig.line().await;
    let halfway = line.start_verify(&owner).await.unwrap();
    let body =
        json!({ "characteristics": [{ "aid": LIGHT, "iid": 11, "value": true }] }).to_string();
    let m3 = tlv::encode(&[(tlv::STATE, &[3]), (tlv::ENCRYPTED, &halfway.message)]);
    let both = [
        request("POST", "/pair-verify", &m3),
        request("PUT", "/characteristics", body.as_bytes()),
    ]
    .concat();
    line.send_raw(&both).await;
    assert_eq!(line.reply().await.unwrap(), (200, vec![6, 1, 4]));
    assert!(line.hung_up().await);
    assert!(rig.toys.writes().is_empty());
}

// Controllers that may do less, or nothing any more.

#[tokio::test]
async fn only_an_admin_changes_or_sees_the_controllers() {
    let rig = Rig::new().await;
    let owner = rig.let_in("owner", true);
    let guest = rig.let_in("guest", false);
    let friend = Person::new("friend");
    let public = friend.public();
    let add: [(u8, &[u8]); 5] = [
        (tlv::STATE, &[1]),
        (tlv::METHOD, &[3]),
        (tlv::IDENTIFIER, b"friend"),
        (tlv::PUBLIC_KEY, &public),
        (tlv::PERMISSIONS, &[1]),
    ];
    let own = guest.public();
    let promote: [(u8, &[u8]); 5] = [
        add[0],
        add[1],
        (tlv::IDENTIFIER, b"guest"),
        (tlv::PUBLIC_KEY, &own),
        (tlv::PERMISSIONS, &[1]),
    ];
    let remove: [(u8, &[u8]); 3] = [
        (tlv::STATE, &[1]),
        (tlv::METHOD, &[4]),
        (tlv::IDENTIFIER, b"owner"),
    ];
    let list: [(u8, &[u8]); 2] = [(tlv::STATE, &[1]), (tlv::METHOD, &[5])];

    let mut line = rig.session(&guest).await;
    assert_eq!(line.write(LIGHT_ON, json!(true)).await, 0); // it is a real controller
    for request in [add.as_slice(), &promote, &remove, &list] {
        assert_eq!(
            line.pairing("/pairings", request).await.err(),
            Some(AUTHENTICATION)
        );
    }
    assert_eq!(rig.ids(), ["owner", "guest"]);

    // An admin can. One that isn't any more can't, not even on a session from before.
    let mut admin = rig.session(&owner).await;
    admin.pairing("/pairings", &add).await.unwrap();
    let mut line = rig.session(&friend).await;
    line.send("POST", "/pairings", &tlv::encode(&list)).await;
    let mut wanted = vec![6, 1, 2];
    for (known, admin) in [(&owner, 1), (&guest, 0), (&friend, 1)] {
        if wanted.len() > 3 {
            wanted.extend([255, 0]);
        }
        let public = known.public();
        let id = known.id.as_bytes();
        wanted.extend(tlv::encode(&[
            (tlv::IDENTIFIER, id),
            (tlv::PUBLIC_KEY, &public),
            (tlv::PERMISSIONS, &[admin]),
        ]));
    }
    assert_eq!(line.reply().await.unwrap(), (200, wanted));
    let mut demote = add;
    demote[4] = (tlv::PERMISSIONS, &[0]);
    admin.pairing("/pairings", &demote).await.unwrap();
    assert_eq!(
        line.pairing("/pairings", &remove).await.err(),
        Some(AUTHENTICATION)
    );

    // Nobody takes over an ID with another key, and a key that anyone can sign for is no key.
    let other = Person::new("other").public();
    let mut takeover = add;
    takeover[3] = (tlv::PUBLIC_KEY, &other);
    assert_eq!(
        admin.pairing("/pairings", &takeover).await.err(),
        Some(UNKNOWN)
    );
    let mut weak = add;
    let one = [[1].as_slice(), &[0; 31]].concat();
    weak[2] = (tlv::IDENTIFIER, b"weak");
    weak[3] = (tlv::PUBLIC_KEY, &one);
    let long = "x".repeat(37);
    let mut odd = [add; 3];
    for (request, id) in odd.iter_mut().zip(["", "two\nlines", &long]) {
        request[2] = (tlv::IDENTIFIER, id.as_bytes());
    }
    for request in [weak].iter().chain(&odd) {
        admin.send("POST", "/pairings", &tlv::encode(request)).await;
        assert_eq!(admin.reply().await.unwrap().0, 400);
    }

    for number in rig.ids().len()..16 {
        rig.let_in(&format!("number {number}").replace(' ', "-"), false);
    }
    let public = Person::new("one-more").public();
    let more = [
        add[0],
        add[1],
        (tlv::IDENTIFIER, b"one-more"),
        (tlv::PUBLIC_KEY, &public),
        add[4],
    ];
    assert_eq!(
        admin.pairing("/pairings", &more).await.err(),
        Some(MAX_PEERS)
    );
}

#[tokio::test]
async fn a_removed_controller_is_out_at_once() {
    let rig = Rig::new().await;
    let (owner, guest) = (rig.let_in("owner", true), rig.let_in("guest", false));
    let (mut admin, mut idle, mut busy) = (
        rig.session(&owner).await,
        rig.session(&guest).await,
        rig.session(&guest).await,
    );
    let halfway = {
        let mut line = rig.line().await;
        let halfway = line.start_verify(&guest).await.unwrap();
        (line, halfway)
    };
    // It is sent before the bridge can have closed anything.
    let remove: [(u8, &[u8]); 3] = [
        (tlv::STATE, &[1]),
        (tlv::METHOD, &[4]),
        (tlv::IDENTIFIER, b"guest"),
    ];
    admin.pairing("/pairings", &remove).await.unwrap();
    let body =
        json!({ "characteristics": [{ "aid": LIGHT, "iid": 11, "value": true }] }).to_string();
    busy.send("PUT", "/characteristics", body.as_bytes()).await;
    assert!(busy.hung_up().await && idle.hung_up().await);
    let (mut line, halfway) = halfway;
    let m3 = [
        (tlv::STATE, [3].as_slice()),
        (tlv::ENCRYPTED, &halfway.message),
    ];
    assert_eq!(
        line.pairing("/pair-verify", &m3).await.err(),
        Some(AUTHENTICATION)
    );
    assert_eq!(rig.line().await.verify(&guest).await, Err(AUTHENTICATION));
    assert!(rig.toys.writes().is_empty());
    assert_eq!(admin.get("/characteristics?id=2.11").await.0, 200);

    // A request that already waits behind a slow one doesn't count any more either.
    let guest = rig.let_in("guest", false);
    let mut line = rig.session(&guest).await;
    rig.toys.moods.lock().unwrap().insert(FAN, Mood::Hangs);
    line.send("GET", "/characteristics?id=3.21", b"").await;
    line.send("PUT", "/characteristics", body.as_bytes()).await;
    sleep(Duration::from_millis(50)).await;
    admin.pairing("/pairings", &remove).await.unwrap();
    assert!(line.hung_up().await);
    assert!(rig.toys.writes().is_empty());

    // Nor does one that is under way, and letting the guest in again doesn't bring the old session back.
    let guest = rig.let_in("guest", false);
    let (mut waits, mut idle) = (rig.session(&guest).await, rig.session(&guest).await);
    let slow = Mood::Slow(Duration::from_millis(100));
    rig.toys.moods.lock().unwrap().insert(LIGHT, slow);
    waits.send("GET", "/characteristics?id=2.11", b"").await;
    sleep(Duration::from_millis(50)).await;
    rig.bridge.shared.access.store().remove("guest").unwrap();
    let again = Person {
        id: guest.id.clone(),
        key: guest.key.clone(),
    };
    rig.bridge
        .shared
        .access
        .store()
        .add(Pairing::new("guest".into(), again.public(), false))
        .unwrap();
    assert!(waits.hung_up().await);
    idle.send("GET", "/characteristics?id=2.11", b"").await;
    assert!(idle.hung_up().await);
    assert_eq!(
        rig.session(&again)
            .await
            .get("/characteristics?id=2.11")
            .await
            .0,
        200
    );
    rig.bridge.shared.access.store().remove("guest").unwrap();

    // An admin that was removed doesn't even hear who the others are.
    let second = rig.let_in("second", true);
    let mut old = rig.session(&second).await;
    rig.bridge.shared.access.store().remove("second").unwrap();
    let list = [(tlv::STATE, [1].as_slice()), (tlv::METHOD, &[5])];
    old.send("POST", "/pairings", &tlv::encode(&list)).await;
    assert!(old.hung_up().await);

    // Someone else gets the same name: that doesn't bring an old session back.
    let guest = rig.let_in("guest", false);
    let mut old = rig.session(&guest).await;
    {
        let mut store = rig.bridge.shared.access.store();
        store.remove("guest").unwrap();
        store
            .add(Pairing::new(
                "guest".into(),
                Person::new("guest").public(),
                false,
            ))
            .unwrap();
    }
    rig.bridge.shared.pairings_changed();
    assert!(old.hung_up().await);
}

#[tokio::test]
async fn without_the_last_admin_the_bridge_is_free_again() {
    let rig = Rig::new().await;
    let (owner, guest) = (rig.let_in("owner", true), rig.let_in("guest", false));
    let (mut admin, mut line) = (rig.session(&owner).await, rig.session(&guest).await);
    let remove: [(u8, &[u8]); 3] = [
        (tlv::STATE, &[1]),
        (tlv::METHOD, &[4]),
        (tlv::IDENTIFIER, b"owner"),
    ];
    admin.pairing("/pairings", &remove).await.unwrap(); // it is answered, and then it is over
    assert!(admin.hung_up().await && line.hung_up().await);
    assert!(rig.ids().is_empty());
    assert_eq!(
        rig.heard
            .0
            .lock()
            .unwrap()
            .iter()
            .map(|heard| heard.paired)
            .collect::<Vec<_>>(),
        [false, false]
    );
    rig.line()
        .await
        .set_up(&Person::new("new-owner"), CODE)
        .await
        .unwrap();
    assert!(rig.heard.0.lock().unwrap().last().unwrap().paired);
}

// Wearing the bridge out.

#[tokio::test]
async fn requests_that_are_huge_slow_or_ambiguous_end_the_connection() {
    let rig = Rig::new().await;
    let owner = rig.let_in("owner", true);
    let head = "POST /pair-setup HTTP/1.1\r\n";
    let bad = |large: usize| {
        [
            (
                "a large body",
                format!("{head}Content-Length: {large}\r\n\r\n{}", "x".repeat(large)),
            ),
            (
                "a size that isn't one",
                format!("{head}Content-Length: -1\r\n\r\n"),
            ),
            (
                "a size beyond counting",
                format!("{head}Content-Length: 99999999999999999999999\r\n\r\n"),
            ),
            (
                "two sizes",
                format!("{head}Content-Length: 3\r\nContent-Length: 0\r\n\r\n\x06\x01\x01"),
            ),
            (
                "chunks",
                format!("{head}Transfer-Encoding: chunked\r\n\r\n0\r\n\r\n"),
            ),
            (
                "a head without end",
                format!("{head}X: {}", "x".repeat(9000)),
            ),
            (
                "many headers",
                format!("{head}{}\r\n", "X: 1\r\n".repeat(40)),
            ),
            ("not HTTP", "\x16\x03\x01\x02".into()),
            ("half a head", head.into()),
            (
                "half a body",
                format!("{head}Content-Length: 10\r\n\r\nabc"),
            ),
        ]
    };
    for (what, bytes) in bad(5000) {
        let mut line = rig.line().await;
        line.send_raw(bytes.as_bytes()).await;
        assert!(line.hung_up().await, "{what}");
    }
    for (what, bytes) in bad(70_000) {
        let mut line = rig.session(&owner).await;
        let sealed = line
            .session
            .as_mut()
            .unwrap()
            .0
            .seal(bytes.as_bytes())
            .unwrap();
        line.send_raw(&sealed).await;
        assert!(line.hung_up().await, "{what}, in a session");
    }
    // Byte by byte doesn't buy time.
    let mut line = rig.line().await;
    let dripping = async {
        for byte in head.repeat(100).bytes() {
            line.send_raw(&[byte]).await;
            sleep(Duration::from_millis(20)).await;
        }
    };
    let _ = tokio::time::timeout(Duration::from_millis(700), dripping).await;
    assert!(line.hung_up().await);
}

#[tokio::test]
async fn a_session_may_be_idle_but_a_stranger_may_not() {
    let limits = Limits {
        verify: Duration::from_millis(400),
        ..limits()
    };
    let rig = Rig::with(limits).await;
    let owner = rig.let_in("owner", true);
    let (mut session, mut idle, mut busy) = (
        rig.session(&owner).await,
        rig.line().await,
        rig.line().await,
    );
    assert_eq!(idle.get("/accessories").await.0, 470);
    // This one always has a request under way.
    busy.send_raw(b"G").await;
    for _ in 0..20 {
        busy.send_raw(b"ET / HTTP/1.1\r\n\r\nG").await;
        sleep(Duration::from_millis(50)).await;
    }
    let mut answers = 0;
    while busy.reply().await.is_some() {
        answers += 1;
    }
    assert!((1..20).contains(&answers), "{answers}");
    assert!(idle.hung_up().await);
    assert_eq!(session.get("/characteristics?id=2.11").await.0, 200);
}

#[tokio::test]
async fn many_connections_shut_nobody_out() {
    let rig = Rig::with(Limits {
        strangers: 4,
        sessions: 2,
        ..limits()
    })
    .await;
    let mut failed = rig.line().await;
    assert_eq!(failed.prove_code(WRONG).await, Err(AUTHENTICATION));
    let mut setting_up = rig.line().await;
    let key = setting_up.prove_code(CODE).await.unwrap();
    let mut crowd = Vec::new();
    for _ in 0..50 {
        crowd.push(rig.line().await);
    }
    let owner = Person::new("owner");
    setting_up.exchange_keys(&owner, &key).await.unwrap(); // it wasn't pushed out
    let mut session = rig.session(&owner).await;
    assert!(crowd[0].hung_up().await && failed.hung_up().await);

    // Too many sessions: the new one ends, not the others.
    let mut second = rig.session(&owner).await;
    assert!(rig.line().await.verify(&owner).await.is_err());
    for line in [&mut session, &mut second] {
        assert_eq!(line.get("/characteristics?id=2.11").await.0, 200);
    }
    drop(second);
    while rig.bridge.shared.seats.available_permits() == 0 {
        sleep(Duration::from_millis(5)).await;
    }
    rig.session(&owner).await;
}

#[tokio::test]
async fn only_a_verified_connection_counts() {
    let rig = Rig::new().await;
    let owner = rig.let_in("owner", true);
    let (mut stranger, mut unknown) = (rig.line().await, rig.line().await);
    assert_eq!(stranger.get("/accessories").await.0, 470);
    assert!(unknown.verify(&Person::new("nobody")).await.is_err());
    assert_eq!(rig.bridge.verified(), 0);
    let session = rig.session(&owner).await;
    assert_eq!(rig.bridge.verified(), 1);
    drop(session);
    while rig.bridge.verified() > 0 {
        sleep(Duration::from_millis(5)).await;
    }
}

/// A phone needs a moment between its messages. One computer that keeps connecting mustn't push it out.
#[tokio::test]
async fn a_crowd_from_one_address_pushes_out_only_itself() {
    let rig = Rig::with(Limits {
        strangers: 4,
        ..limits()
    })
    .await;
    let mut last = 1000; // far from the bridge's own numbers
    let mut arrive = |host: u8| {
        last += 1;
        let task = tokio::spawn(std::future::pending::<()>());
        let handle = task.abort_handle();
        let from = [192, 0, 2, host].into();
        rig.bridge.shared.welcome(last, from, || handle);
        task
    };
    let (phone, tablet) = (arrive(1), arrive(2));
    let crowd: Vec<_> = (0..50).map(|_| arrive(9)).collect();
    sleep(Duration::from_millis(20)).await;
    assert!(!phone.is_finished() && !tablet.is_finished());
    let left = |tasks: &[tokio::task::JoinHandle<()>]| {
        let left = tasks.iter().map(|task| !task.is_finished());
        left.collect::<Vec<_>>()
    };
    assert_eq!(left(&crowd)[47..], [false, true, true]);
    // When nobody has more than the others, it is simply the oldest.
    let others = [arrive(3), arrive(4), arrive(5)];
    sleep(Duration::from_millis(20)).await;
    assert_eq!(left(&crowd)[49..], [true]);
    assert_eq!(left(&others), [true; 3]);
    assert!(phone.is_finished() && tablet.is_finished());
}

#[tokio::test]
async fn a_crowd_cant_end_a_session() {
    let rig = Rig::with(Limits {
        strangers: 4,
        ..limits()
    })
    .await;
    let owner = rig.let_in("owner", true);
    let mut session = rig.session(&owner).await;
    let mut crowd = Vec::new();
    for _ in 0..20 {
        crowd.push(rig.line().await);
    }
    sleep(Duration::from_millis(50)).await;
    assert_eq!(session.get("/characteristics?id=2.11").await.0, 200);
}

/// One pair-verify costs a stranger a hundred bytes, and the bridge a lot of arithmetic.
#[tokio::test]
async fn requests_of_strangers_wait_for_each_other() {
    let rig = Rig::new().await;
    let owner = rig.let_in("owner", true);
    let mut session = rig.session(&owner).await;
    let m1 = tlv::encode(&[(tlv::STATE, &[1]), (tlv::PUBLIC_KEY, &owner.public())]);
    let ten = request("POST", "/pair-verify", &m1).repeat(10);
    let flood = async |mut line: Line| {
        line.send_raw(&ten).await;
        for _ in 0..10 {
            assert_eq!(line.reply().await.unwrap().0, 200);
        }
    };
    let began = Instant::now();
    let floods = async {
        tokio::join!(
            flood(rig.line().await),
            flood(rig.line().await),
            flood(rig.line().await)
        );
        began.elapsed()
    };
    let controller = async {
        assert_eq!(session.get("/characteristics?id=2.11").await.0, 200);
        began.elapsed()
    };
    let (floods, controller) = tokio::join!(floods, controller);
    assert!(floods >= Duration::from_millis(300), "{floods:?} for 30");
    assert!(controller < floods); // it has no turn to wait for
}

/// Or the owner couldn't throw the guest out.
#[tokio::test]
async fn a_guest_cant_take_every_session() {
    let rig = Rig::with(Limits {
        sessions: 8,
        ..limits()
    })
    .await;
    let (owner, guest) = (rig.let_in("owner", true), rig.let_in("guest", false));
    let mut guests = Vec::new();
    for _ in 0..6 {
        guests.push(rig.session(&guest).await);
    }
    assert!(rig.line().await.verify(&guest).await.is_err());
    let _first = rig.session(&owner).await;
    let _second = rig.session(&owner).await;
    let mut one = guests.remove(0);
    assert_eq!(one.get("/characteristics?id=2.11").await.0, 200);
}

#[tokio::test]
async fn a_controller_that_doesnt_listen_is_cut_off() {
    let rig = Rig::new().await;
    let owner = rig.let_in("owner", true);
    let mut line = rig.session(&owner).await;
    let ask = request("GET", "/accessories", b"");
    for _ in 0..3000 {
        let sealed = line.session.as_mut().unwrap().0.seal(&ask).unwrap();
        if line.stream.try_write(&sealed).is_err() {
            break;
        }
    }
    // The bridge has filled every buffer by now, and gives up after half a second.
    let free = rig.bridge.shared.limits.sessions;
    while rig.bridge.shared.seats.available_permits() < free {
        sleep(Duration::from_millis(20)).await;
    }
}

// Secrets.

static LOGGED: Mutex<Vec<String>> = Mutex::new(Vec::new());

struct Capture;

impl log::Log for Capture {
    fn enabled(&self, _: &log::Metadata<'_>) -> bool {
        true
    }
    fn log(&self, record: &log::Record<'_>) {
        LOGGED
            .lock()
            .unwrap()
            .push(format!("{} {}", record.target(), record.args()));
    }
    fn flush(&self) {}
}

#[tokio::test]
async fn secrets_are_not_logged_or_printed() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        log::set_logger(&Capture).ok().unwrap();
        log::set_max_level(log::LevelFilter::Trace);
    });
    let rig = Rig::new().await;
    let owner = Person::new("owner-with-a-long-name");
    assert!(rig.line().await.set_up(&owner, WRONG).await.is_err());
    let bridge = rig.line().await.set_up(&owner, CODE).await.unwrap();
    let mut line = rig.session(&owner).await;
    line.write((FAN, 21), json!(1)).await;
    line.write((LOCK, 62), json!(0)).await;
    let secret = rig.bridge.shared.access.store().signing_key().to_bytes();
    let text = LOGGED.lock().unwrap().join("\n");
    assert!(
        text.contains("wrong HomeKit setup code"),
        "nothing was captured"
    );
    let secrets = [
        CODE.into(),
        WRONG.into(),
        owner.id.clone(),
        encode(&secret),
        encode(&bridge),
        encode(&owner.public()),
    ];
    for secret in secrets {
        assert!(
            !text.to_lowercase().contains(&secret),
            "{secret} is in the log"
        );
    }
    assert!(!format!("{:?}", SetupCode::new(CODE).unwrap()).contains("48"));
}

#[test]
fn a_planted_link_is_never_followed_to_a_new_file() {
    // Root may run this in a folder that the service can write to.
    let folder = Folder::new();
    create_state(&folder.state_file()).unwrap();
    let elsewhere = folder.state_file().with_file_name("elsewhere");
    let lock = folder.state_file().with_extension("json.lock");
    let _ = std::fs::remove_file(&lock);
    std::os::unix::fs::symlink(&elsewhere, &lock).unwrap();
    assert!(forget_controllers(&folder.state_file()).is_err());
    assert!(create_beside(&folder.state_file(), &lock).is_err());
    assert!(!elsewhere.exists());
}
