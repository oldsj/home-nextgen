//! What somebody on the network could try, and known answers that weren't made with this crate.

use crypto_bigint::U256;
use ed25519_dalek::{Signer, SigningKey};
use tokio::io::{AsyncWriteExt, duplex};
use zeroize::Zeroizing;

use crate::{
    Error, Keys, Why,
    crypto::{agree, derive_key, label, one_time_key, open, seal},
    frames::{End, Link, Lost, MESSAGE},
    opack::{Value, decode, encode, map},
    pairing::{Challenge, Exchange, Verify},
    srp::{Guess, LENGTH, Problem, server},
    tlv::{self, Tlv},
};

fn unhex(text: &str) -> Vec<u8> {
    let digits: Vec<u8> = text.bytes().filter(u8::is_ascii_hexdigit).collect();
    let (pairs, _) = digits.as_chunks::<2>();
    let byte = |pair: &[u8; 2]| u8::from_str_radix(str::from_utf8(pair).unwrap(), 16).unwrap();
    pairs.iter().map(byte).collect()
}

/// The test vectors of section 5.5.2 of the HomeKit Accessory Protocol specification, and the two proofs, as they are in
/// Tests/HAPCryptoTest.c of Apple's HomeKitADK. The secret is the one of RFC 5054, appendix B.
#[test]
fn srp_gives_the_answers_of_the_specification() {
    let salt = unhex("beb25379d1a8581eb5a727673a2441ee");
    let secret =
        U256::from_be_hex("60975527035cf2ad1989806f0407210bc81edc04e2762a56afd529ddda2d4393");
    let b = unhex(
        "40f57088a482d4c7733384fe0d301fddca9080ad7d4f6fdf09a01006c3cb6d562e41639ae8fa21de3b5dba7585b27558
         9bdb279863c562807b2b99083cd1429cdbe89e25bfbd7e3cad3173b2e3c5a0b174da6d5391e6a06e465f037a40062548
         39a56bf76da84b1c94e0ae208576156fe5c140a4ba4ffc9e38c3b07b88845fc6f7ddda93381fe0ca6084c4cd2d336e54
         51c464ccb6ec65e7d16e548a273e826284af2559b6264274215960fff47bdd63d3aff064d6137af769661c9d4fee4738
         2603c88eaa0980581d07758461b777e4356dda5835198b51feea308d70f75450b71675c08c7d8302fd7539dd1ff2a11c
         b4258aa70d234436aa42b6a0615f3f915d55cc3b966b2716b36e4d1a06ce5e5d2ea3bee5a1270e8751da45b60b997b0f
         fdb0f9962fee4f03bee780ba0a845b1d9271421783ae6601a61ea2e342e4f2e8bc935a409ead19f221bd1b74e2964dd1
         9fc845f60efc09338b60b6b256d8cac889cca306cc370a0b18c8b886e95da0af5235fef4393020d2b7f3056904759042",
    );
    let a = unhex(
        "fab6f5d2615d1e323512e7991cc37443f487da604ca8c9230fcb04e541dce6280b27ca4680b0374f179dc3bdc7553fe6
         2459798c701ad864a91390a28c93b644adbf9c00745b942b79f9012a21b9b78782319d83a1f8362866fbd6f46bfc0ddb
         2e1ab6e4b45a9906b82e37f05d6f97f6a3eb6e182079759c4f6847837b62321ac1b4fa68641fcb4bb98dd697a0c73641
         385f4bab25b793584cc39fc8d48d4bd867a9a3c10f8ea12170268e34fe3bbe6ff89998d60da2f3e4283cbec1393d52af
         724a57230c604e9fbce583d7613e6bffd67596ad121a8707eec46944957033686a155f644d5c5863b48f61bdbf19a53e
         ab6dad0a186b8c152e5f5d8cad4b0ef8aa4ea5008834c3cd342e5e0f167ad04592cd8bd279639398ef9e114dfaaab919
         e14e850989224ddd98576d79385d2210902e9f9b1f2d86cfa47ee244635465f71058421a0184be51dd10cc9d079e6f16
         04e7aa9b7cf7883c7d4ce12b06ebe16081e23f27a231d18432d7d1bb55c28ae21ffcf005f57528d15a88881bb3bbb7fe",
    );
    let guess = Guess::with(b"alice", "password123", &salt, &b, &secret)
        .unwrap()
        .unwrap();
    assert_eq!(guess.public.as_slice(), a);
    let m1 = "5f7c14ab57ed0e94fd1d78c6b4dd09ed7e340b7e05d419a9fd760f6b35e523d1
              310777a1ae1d2826f596f3a85116cc457c7c964d4f44ded5559da818c88b617f";
    assert_eq!(guess.proof.as_slice(), unhex(m1));
    let m2 = "2fa0e81f5cb73b88fa0964270f321dd641f2227a5d805c40f1bfe96aaf6a19ff
              ce8e23287965a39eab9d5a02215f89e128177ed2c4f103e655a045531bcbf7ad";
    let k = "5cbc219db052138ee1148c71cd4498963d682549ce91ca24f098468f06015beb
             6af245c2093f98c3651bca83ab8cab2b580bbf02184fefdf26142f73df95ac50";
    assert_eq!(guess.check(&unhex(m2)).unwrap().as_slice(), unhex(k));
}

#[test]
fn a_public_key_that_would_give_the_secret_away_is_refused() {
    let largest = [0xff; LENGTH]; // more than N
    let first_zero = [&[0], [7; LENGTH - 1].as_slice()].concat();
    for (odd, problem) in [
        (largest.to_vec(), Problem::Odd),
        ([largest.as_slice(), &[1]].concat(), Problem::Odd),
        (vec![0; LENGTH], Problem::TryAgain),
        (first_zero, Problem::TryAgain),
        (vec![7; LENGTH - 1], Problem::TryAgain),
        (Vec::new(), Problem::TryAgain),
    ] {
        assert_eq!(Guess::new("2580", &[1; 16], &odd).err(), Some(problem));
    }
}

/// Somebody in the middle of a pairing, who can answer for the TV but doesn't know the code.
#[test]
fn a_pairing_ends_when_an_answer_isnt_the_tvs() {
    let exchange = server::Exchange::start("2580").unwrap();
    let first = [
        (tlv::STATE, [2].as_slice()),
        (tlv::SALT, &exchange.salt),
        (tlv::PUBLIC_KEY, &exchange.public),
    ];
    let challenge = Challenge::read(&tlv::encode(&first)).unwrap();
    for (error, says) in [
        (2, Error::Refused),
        (3, Error::Later),
        (6, Error::Refused),
        (7, Error::Later),
    ] {
        let answer = tlv::encode(&[(tlv::STATE, &[2]), (tlv::ERROR, &[error])]);
        assert_eq!(Challenge::read(&answer).err(), Some(says));
    }

    let (_, guess) = challenge.answer("2580").unwrap();
    let made_up = tlv::encode(&[(tlv::STATE, &[4]), (tlv::PROOF, &[0; 64])]);
    assert_eq!(
        Exchange::start(guess, &made_up, "us").err(),
        Some(Error::Odd)
    );

    let (message, guess) = challenge.answer("2580").unwrap();
    let message = Tlv::parse(&message).unwrap();
    let (key, proof) = exchange
        .finish(
            message.get(tlv::PUBLIC_KEY).unwrap(),
            message.get(tlv::PROOF).unwrap(),
        )
        .unwrap();
    let answer = tlv::encode(&[(tlv::STATE, &[4]), (tlv::PROOF, proof.as_ref())]);
    let (_, pairing) = Exchange::start(guess, &answer, "us").unwrap();
    // The TV's key, but signed with another.
    let session = derive_key(
        key.as_ref(),
        "Pair-Setup-Encrypt-Salt",
        "Pair-Setup-Encrypt-Info",
    )
    .unwrap();
    let ours = derive_key(
        key.as_ref(),
        "Pair-Setup-Accessory-Sign-Salt",
        "Pair-Setup-Accessory-Sign-Info",
    )
    .unwrap();
    let public = SigningKey::from_bytes(&[1; 32]).verifying_key().to_bytes();
    let signature =
        SigningKey::from_bytes(&[2; 32]).sign(&[ours.as_ref(), b"tv", &public].concat());
    let items = tlv::encode(&[
        (tlv::IDENTIFIER, b"tv"),
        (tlv::PUBLIC_KEY, &public),
        (tlv::SIGNATURE, &signature.to_bytes()),
    ]);
    let sealed = seal(&session, label(*b"PS-Msg06"), b"", &items).unwrap();
    let answer = tlv::encode(&[(tlv::STATE, &[6]), (tlv::ENCRYPTED, &sealed)]);
    assert_eq!(pairing.finish(&answer).err(), Some(Error::Odd));
}

/// What a TV with this key and name answers, to whoever has the public key `theirs`.
fn who_is_there(signer: &SigningKey, name: &[u8], theirs: [u8; 32], swapped: bool) -> Vec<u8> {
    let (secret, public) = one_time_key().unwrap();
    let secret = agree(&secret, theirs).unwrap();
    let (first, last) = if swapped {
        (theirs, public)
    } else {
        (public, theirs)
    };
    let signature = signer.sign(&[&first, name, &last].concat());
    sealed_answer(&secret, &public, name, &signature.to_bytes())
}

fn sealed_answer(secret: &[u8; 32], public: &[u8; 32], name: &[u8], signature: &[u8]) -> Vec<u8> {
    let names = ("Pair-Verify-Encrypt-Salt", "Pair-Verify-Encrypt-Info");
    let key = derive_key(secret, names.0, names.1).unwrap();
    let items = tlv::encode(&[(tlv::IDENTIFIER, name), (tlv::SIGNATURE, signature)]);
    let sealed = seal(&key, label(*b"PV-Msg02"), b"", &items).unwrap();
    let parts = [
        (tlv::STATE, [2].as_slice()),
        (tlv::PUBLIC_KEY, public),
        (tlv::ENCRYPTED, &sealed),
    ];
    tlv::encode(&parts).to_vec()
}

/// On every connection. Until the TV has shown who it is, there is no message with our name.
#[test]
fn only_the_tv_we_paired_with_hears_who_we_are() {
    let tv = SigningKey::from_bytes(&[1; 32]);
    let stranger = SigningKey::from_bytes(&[2; 32]);
    let keys = Keys {
        our_id: "us".into(),
        our_key: SigningKey::from_bytes(&[3; 32]),
        tv_id: "tv".into(),
        tv_key: tv.verifying_key().to_bytes(),
    };
    let ask = |answer: &dyn Fn([u8; 32]) -> Vec<u8>| {
        let (message, verify) = Verify::start().unwrap();
        let theirs = Tlv::parse(&message).unwrap().key(tlv::PUBLIC_KEY).unwrap();
        verify.prove(&keys, &answer(theirs)).map(|_| ())
    };
    assert_eq!(ask(&|us| who_is_there(&tv, b"tv", us, false)), Ok(()));
    assert_eq!(
        ask(&|us| who_is_there(&stranger, b"tv", us, false)),
        Err(Why::AnotherTv)
    );
    assert_eq!(
        ask(&|us| who_is_there(&tv, b"another", us, false)),
        Err(Why::AnotherTv)
    );
    // What we would sign ourselves, sent back to us.
    assert_eq!(
        ask(&|us| who_is_there(&tv, b"tv", us, true)),
        Err(Why::AnotherTv)
    );
    // Meant for another connection.
    assert!(ask(&|_| who_is_there(&tv, b"tv", [9; 32], false)).is_err());
    // A key that makes the secret 0 for everybody, even when the TV itself has signed it.
    let zero = |us: [u8; 32]| {
        let public = [0; 32];
        let signature = tv.sign(&[public.as_slice(), b"tv", &us].concat());
        sealed_answer(&[0; 32], &public, b"tv", &signature.to_bytes())
    };
    assert_eq!(ask(&zero), Err(Why::Odd));
    // One byte changed on the way, at each place.
    let length = who_is_there(&tv, b"tv", [9; 32], false).len();
    for at in 0..length {
        let changed = ask(&|us| {
            let mut answer = who_is_there(&tv, b"tv", us, false);
            answer[at] ^= 1;
            answer
        });
        assert!(changed.is_err(), "byte {at}");
    }

    // "I don't know you", from somebody who can't know who we are. It must not make anybody pair again.
    let stranger = |_| tlv::encode(&[(tlv::STATE, &[2]), (tlv::ERROR, &[2])]).to_vec();
    assert_eq!(ask(&stranger), Err(Why::Refused));
    // The same from the TV, once it has heard who we are.
    let refused = tlv::encode(&[(tlv::STATE, &[4]), (tlv::ERROR, &[2])]);
    assert_eq!(Verify::accepted(&refused), Err(Why::NotPaired));
    assert_eq!(
        Verify::accepted(&tlv::encode(&[(tlv::STATE, &[2])])),
        Err(Why::Odd)
    );
    assert_eq!(Verify::accepted(b""), Err(Why::Odd));
}

/// One message of a TV, as it is on the wire.
async fn frame(
    link: &mut Link<tokio::io::DuplexStream>,
    wire: &mut tokio::io::DuplexStream,
) -> Vec<u8> {
    use tokio::io::AsyncReadExt;
    link.send(MESSAGE, b"hello").await.unwrap();
    let mut bytes = vec![0; 4 + 5 + 16];
    wire.read_exact(&mut bytes).await.unwrap();
    bytes
}

#[tokio::test]
async fn a_message_that_was_changed_repeated_or_left_out_ends_the_connection() {
    let secret = Zeroizing::new([7; 32]);
    let (near, mut wire) = duplex(4096);
    let mut tv = Link::new(near);
    tv.encrypt(&secret, End::Tv).unwrap();
    let first = frame(&mut tv, &mut wire).await;
    let second = frame(&mut tv, &mut wire).await;
    // Known from Python's `cryptography`: the keys, the nonce and the header as proof.
    assert_eq!(first, unhex(FIRST));
    assert_eq!(second, unhex(SECOND));

    let receive = async |frames: &[&[u8]]| {
        let (near, mut wire) = duplex(4096);
        let mut us = Link::new(near);
        us.encrypt(&secret, End::Client).unwrap();
        for frame in frames {
            wire.write_all(frame).await.unwrap();
        }
        drop(wire);
        let mut good = 0;
        loop {
            match us.receive().await {
                Ok((MESSAGE, message)) if *message == b"hello" => good += 1,
                Ok(_) => panic!("something else"),
                Err(Lost) => return good,
            }
        }
    };
    let empty = [MESSAGE, 0, 0, 0];
    assert_eq!(receive(&[&first, &empty, &second]).await, 2);
    assert_eq!(receive(&[&first, &first]).await, 1);
    assert_eq!(receive(&[&second]).await, 0);
    assert_eq!(receive(&[&first[..first.len() - 1]]).await, 0);
    for at in 0..first.len() {
        let mut changed = first.clone();
        changed[at] ^= 1;
        assert_eq!(receive(&[&changed, &second]).await, 0, "byte {at}");
    }

    // From a stranger, and longer than anything we need: it ends before the message does.
    let (near, mut wire) = duplex(4096);
    wire.write_all(&[MESSAGE, 0, 0x40, 1]).await.unwrap();
    assert_eq!(Link::new(near).receive().await.err(), Some(Lost));
}

/// The examples of pyatv's description of the format, and what our own encoder says.
#[test]
fn messages_are_read_as_others_write_them() {
    let same = Value::Text("test");
    let pointer = map([("a", Value::Bool(false)), ("b", same.clone()), ("c", same)]);
    assert_eq!(
        decode(&unhex("e34161024162447465737441 63a2")),
        Some(pointer)
    );
    let endless = Value::List(vec![Value::Text("a")]);
    assert_eq!(decode(&unhex("df416103")), Some(endless));

    // What pointers count. These answers are those of Apple's own reader (macOS 27.2).
    let texts = |all: &[&'static str]| all.iter().map(|&it| Value::Text(it)).collect();
    let small = vec![
        Value::Bytes(b"a"),
        Value::Int(1),
        Value::Text("bb"),
        Value::Text("bb"),
    ];
    let numbers = [300, 301, 301].map(Value::Int).to_vec();
    for (bytes, list) in [
        ("d4 40 426161 426262 a1", texts(&["", "aa", "bb", "bb"])),
        (
            "d4 426161 426161 426262 a1",
            texts(&["aa", "aa", "bb", "aa"]),
        ),
        ("d4 7161 3001 426262 a0", small),
        ("d4 4161 426161 426262 a0", texts(&["a", "aa", "bb", "a"])),
        ("df 312c01 312d01 c101 03", numbers.clone()),
        ("df 312c01 312d01 c20100 03", numbers.clone()),
        ("df 312c01 312d01 c3010000 03", numbers.clone()),
        ("df 312c01 312d01 c401000000 03", numbers),
        // Texts whose length is written with four and with eight bytes.
        ("d1 63 03000000 616161", texts(&["aaa"])),
        ("d1 64 0300000000000000 616161", texts(&["aaa"])),
    ] {
        assert_eq!(decode(&unhex(bytes)), Some(Value::List(list)), "{bytes}");
    }
    assert_eq!(encode(&Value::Text(&"a".repeat(300)))[..3], [0x62, 44, 1]);

    let long = "x".repeat(300);
    let bytes = [5; 700];
    for number in [
        0,
        0x27,
        0x28,
        0xff,
        0x100,
        0xffff,
        0x1_0000,
        u64::from(u32::MAX) + 1,
    ] {
        let list = Value::List(vec![Value::Int(number); 20]);
        let message = map([
            ("text", Value::Text(&long)),
            ("", Value::Text(&long[..200])),
            ("bytes", Value::Bytes(&bytes)),
            ("nothing", Value::Null),
            ("list", list),
        ]);
        assert_eq!(decode(&encode(&message)), Some(message));
    }
}

#[test]
fn odd_messages_are_no_messages() {
    // Lists in lists, a million values, a pointer to nothing, and something longer than the message.
    assert_eq!(decode(&[0xd1; 100_000]), None);
    assert_eq!(
        decode(&[&[0xdf], [0x08; 100_000].as_slice(), &[0x03]].concat()),
        None
    );
    assert_eq!(decode(&unhex("d1a0")), None);
    assert_eq!(decode(&unhex("93ffffffff00")), None);
    assert_eq!(decode(&unhex("94ffffffffffffffff00")), None);
    // Many pointers to something long stay small, because nothing is copied.
    let bomb = [
        &[0xdf, 0x92, 0xff, 0xff],
        [1; 0xffff].as_slice(),
        &[0xa0; 4000],
        &[0x03],
    ]
    .concat();
    assert!(decode(&bomb).is_some());

    let whole = encode(&map([
        ("_i", Value::Text("TVSystemStatus")),
        ("_c", map([("state", Value::Int(1))])),
        ("_x", Value::Int(77_000)),
    ]));
    for length in 0..whole.len() {
        assert_eq!(decode(&whole[..length]), None);
        assert!(Tlv::parse(&whole[..length]).is_none() || length == 0);
    }
    for at in 0..whole.len() {
        for byte in 0..=u8::MAX {
            let mut odd = whole.clone();
            odd[at] = byte;
            // Some make sense. None may panic.
            let _ = decode(&odd);
            let _ = Tlv::parse(&odd);
        }
    }
    let key = Zeroizing::new([0; 32]);
    assert!(open(&key, [0; 12], b"", &[]).is_err());
}

const FIRST: &str = "080000152c68323ff33b37fb59cee10ca4f3d1237d86fc7a6e";
const SECOND: &str = "08000015fbe1dbf527be52bc5e36e7d32c8bf94de3e134d69c";
