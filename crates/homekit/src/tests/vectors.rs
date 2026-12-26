//! Known answers, none of them made with this crate.

use crypto_bigint::U256;
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use crate::{
    crypto::derive_key,
    frames::Direction,
    srp::{Exchange, client::prove},
    store::hex::encode,
};

fn unhex(text: &str) -> Vec<u8> {
    let digits: Vec<u8> = text.bytes().filter(u8::is_ascii_hexdigit).collect();
    digits
        .chunks(2)
        .map(|two| u8::from_str_radix(str::from_utf8(two).unwrap(), 16).unwrap())
        .collect()
}

/// The test vectors of section 5.5.2 of the HomeKit Accessory Protocol specification, and the two proofs, as
/// they are in Tests/HAPCryptoTest.c of Apple's HomeKitADK.
#[test]
fn srp_gives_the_answers_of_the_specification() {
    let salt = unhex("beb25379d1a8581eb5a727673a2441ee")
        .try_into()
        .unwrap();
    let secret =
        U256::from_be_hex("e487cb59d31ac550471e81f00f6928e01dda08e974a004f49e61f5d105284d20");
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
    let b = "40f57088a482d4c7733384fe0d301fddca9080ad7d4f6fdf09a01006c3cb6d562e41639ae8fa21de3b5dba7585b27558\
             9bdb279863c562807b2b99083cd1429cdbe89e25bfbd7e3cad3173b2e3c5a0b174da6d5391e6a06e465f037a40062548\
             39a56bf76da84b1c94e0ae208576156fe5c140a4ba4ffc9e38c3b07b88845fc6f7ddda93381fe0ca6084c4cd2d336e54\
             51c464ccb6ec65e7d16e548a273e826284af2559b6264274215960fff47bdd63d3aff064d6137af769661c9d4fee4738\
             2603c88eaa0980581d07758461b777e4356dda5835198b51feea308d70f75450b71675c08c7d8302fd7539dd1ff2a11c\
             b4258aa70d234436aa42b6a0615f3f915d55cc3b966b2716b36e4d1a06ce5e5d2ea3bee5a1270e8751da45b60b997b0f\
             fdb0f9962fee4f03bee780ba0a845b1d9271421783ae6601a61ea2e342e4f2e8bc935a409ead19f221bd1b74e2964dd1\
             9fc845f60efc09338b60b6b256d8cac889cca306cc370a0b18c8b886e95da0af5235fef4393020d2b7f3056904759042";
    let m1 = "5f7c14ab57ed0e94fd1d78c6b4dd09ed7e340b7e05d419a9fd760f6b35e523d1\
              310777a1ae1d2826f596f3a85116cc457c7c964d4f44ded5559da818c88b617f";
    let exchange = Exchange::with(b"alice", "password123", salt, Zeroizing::new(secret));
    assert_eq!(encode(&exchange.public), b);
    let proven = exchange.finish(&a, &unhex(m1)).unwrap();
    assert_eq!(
        encode(proven.key.as_ref()),
        "5cbc219db052138ee1148c71cd4498963d682549ce91ca24f098468f06015beb\
         6af245c2093f98c3651bca83ab8cab2b580bbf02184fefdf26142f73df95ac50"
    );
    assert_eq!(
        encode(proven.proof.as_ref()),
        "2fa0e81f5cb73b88fa0964270f321dd641f2227a5d805c40f1bfe96aaf6a19ff\
         ce8e23287965a39eab9d5a02215f89e128177ed2c4f103e655a045531bcbf7ad"
    );
}

/// Once in 256 setups S, or A, starts with a zero byte, and controllers differ on whether to hash it. Made
/// with Python's integers and hashlib: salt 00..0f, b 20..3f, code 101-48-005, and the first a that does it.
#[test]
fn srp_takes_both_ways_to_write_a_number_that_starts_with_zero() {
    // The controller's secret a, whether it leaves zeros out, then the first bytes of K, M1 and M2.
    let cases = [
        (
            "9d",
            false,
            "b3c14e5a8c8843f5",
            "34d197c34720990b",
            "7c8535786c8ca07b",
        ), // S starts with 0
        (
            "9d",
            true,
            "461d437e37134358",
            "a4310ced5c34aa0e",
            "b865e2fd6a00b726",
        ),
        (
            "6d06",
            false,
            "3b9973396e0832d8",
            "58abf6bac6e259b6",
            "36f2cb0c5ab0514f",
        ), // A does
        (
            "6d06",
            true,
            "3b9973396e0832d8",
            "f771aa0bcd6a3d8b",
            "d632d8e642f17c0b",
        ),
    ];
    let salt = std::array::from_fn(|at| u8::try_from(at).unwrap());
    let b: [u8; 32] = std::array::from_fn(|at| u8::try_from(at + 0x20).unwrap());
    for (a, trim, key, m1, m2) in cases {
        let secret = Zeroizing::new(U256::from_be_slice(&b));
        let exchange = Exchange::with(b"Pair-Setup", "101-48-005", salt, secret);
        assert!(
            encode(&Sha256::digest(exchange.public))
                .starts_with("0a54e6e8c7ac1c6e802d901958fe0c4d")
        );
        let mut secret = unhex(a);
        secret.resize(32, 0);
        let secret = U256::from_be_slice(&secret);
        let (public, proof, ours) = prove("101-48-005", &salt, &exchange.public, secret, trim);
        assert!(encode(proof.as_ref()).starts_with(m1));
        let sent = if trim {
            public
                .iter()
                .copied()
                .skip_while(|byte| *byte == 0)
                .collect()
        } else {
            public.to_vec()
        };
        let proven = exchange.finish(&sent, proof.as_ref()).unwrap();
        assert_eq!(proven.key, ours);
        assert!(encode(proven.key.as_ref()).starts_with(key));
        assert!(encode(proven.proof.as_ref()).starts_with(m2));
    }
}

/// Made with Python: HKDF from its hmac module, and ChaCha20-Poly1305 from the `cryptography` package.
#[test]
fn session_keys_and_frames_match_another_implementation() {
    let secret: [u8; 32] = std::array::from_fn(|at| u8::try_from(at).unwrap());
    let key = derive_key(&secret, "Control-Salt", "Control-Read-Encryption-Key").unwrap();
    assert_eq!(
        encode(key.as_ref()),
        "c09403ef8aa6c5045cbd8cf9bf3e665b2caed623af2be0e87c8f80f519914d3d"
    );

    let message = [[b'a'; 1024].as_slice(), b"tail"].concat();
    let sent = Direction::to_controller(&secret)
        .unwrap()
        .seal(&message)
        .unwrap();
    assert_eq!(
        encode(&sent[1042..]),
        "04006649705e8111fadd88053daa01d1ba85eae7d841"
    );
    assert_eq!(
        encode(&Sha256::digest(&sent)),
        "8ec3b82f6f83fe8b54baaccee0b06a1b342782a6c07cc578f836d06b03560f3a"
    );
    let received = Direction::from_controller(&secret)
        .unwrap()
        .seal(&message)
        .unwrap();
    assert_eq!(
        encode(&received[1042..]),
        "0400f5503cf02763188cf08cf3a28e941e097bd59ad1"
    );
}
