//! A small controller, for the tests only.

use std::{collections::VecDeque, net::SocketAddr, time::Duration};

use crypto_bigint::U256;
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    time::timeout,
};
use x25519_dalek::{PublicKey, StaticSecret};

use crate::{
    crypto::{Key, derive_key, open, random, seal},
    frames::Direction,
    srp::client,
    tlv::{self, Tlv, encode},
};

/// A controller's long-term identity.
pub(super) struct Person {
    pub(super) id: String,
    pub(super) key: SigningKey,
}

impl Person {
    pub(super) fn new(name: &str) -> Self {
        Self {
            id: name.into(),
            key: SigningKey::from_bytes(&random().unwrap()),
        }
    }

    pub(super) fn public(&self) -> [u8; 32] {
        self.key.verifying_key().to_bytes()
    }
}

/// What the bridge's TLV error says, or 0 when it closed the connection or answered nonsense.
pub(super) type Refusal = u8;

/// One connection.
pub(super) struct Line {
    pub(super) stream: TcpStream,
    pub(super) session: Option<(Direction, Direction)>,
    received: Vec<u8>,
    /// What came out of the frames and wasn't read yet: an event can come right behind an answer.
    plain: Vec<u8>,
    pub(super) events: VecDeque<Value>,
}

/// Pair-verify, up to where the controller proves who it is.
pub(super) struct Halfway {
    pub(super) message: Vec<u8>,
    secret: [u8; 32],
    /// What the bridge signed, and its signature.
    pub(super) signed: (Vec<u8>, Signature),
}

impl Line {
    pub(super) async fn open(address: SocketAddr) -> Self {
        let stream = TcpStream::connect(address).await.unwrap();
        Self {
            stream,
            session: None,
            received: Vec::new(),
            plain: Vec::new(),
            events: VecDeque::new(),
        }
    }

    pub(super) async fn send_raw(&mut self, bytes: &[u8]) {
        // The bridge may have hung up already. Then the test sees that when it reads.
        let _ = self.stream.write_all(bytes).await;
    }

    /// In frames, once there is a session.
    pub(super) async fn send(&mut self, method: &str, path: &str, body: &[u8]) {
        let mut bytes = request(method, path, body);
        if let Some((outgoing, _)) = &mut self.session {
            bytes = outgoing.seal(&bytes).unwrap();
        }
        self.send_raw(&bytes).await;
    }

    /// The next message, as its status line and body. `None` when the bridge hung up.
    async fn message(&mut self) -> Option<(String, Vec<u8>)> {
        loop {
            let plain = match &mut self.session {
                Some((_, incoming)) => {
                    incoming.open(&mut self.received, &mut self.plain).unwrap();
                    &mut self.plain
                }
                None => &mut self.received,
            };
            if let Some(end) = plain.windows(4).position(|four| four == b"\r\n\r\n") {
                let head = String::from_utf8(plain[..end].to_vec()).unwrap();
                let size = head
                    .lines()
                    .find_map(|line| line.strip_prefix("Content-Length: "));
                let size = end + 4 + size.map_or(0, |size| size.parse().unwrap());
                if plain.len() >= size {
                    let message: Vec<u8> = plain.drain(..size).collect();
                    return Some((
                        head.lines().next().unwrap().to_owned(),
                        message[end + 4..].to_vec(),
                    ));
                }
            }
            let mut chunk = [0; 4096];
            match timeout(Duration::from_secs(3), self.stream.read(&mut chunk))
                .await
                .expect("no answer in 3 s")
            {
                Ok(size @ 1..) => self.received.extend(&chunk[..size]),
                _ => return None,
            }
        }
    }

    /// The answer to the last request: its status and body. Events are kept for [`Self::event`].
    pub(super) async fn reply(&mut self) -> Option<(u16, Vec<u8>)> {
        loop {
            let (status, body) = self.message().await?;
            match status.strip_prefix("HTTP/1.1 ") {
                Some(status) => return Some((status[..3].parse().unwrap(), body)),
                None => self
                    .events
                    .push_back(serde_json::from_slice(&body).unwrap()),
            }
        }
    }

    pub(super) async fn event(&mut self) -> Value {
        if let Some(event) = self.events.pop_front() {
            return event;
        }
        let (status, body) = self.message().await.unwrap();
        assert_eq!(status, "EVENT/1.0 200 OK");
        serde_json::from_slice(&body).unwrap()
    }

    pub(super) async fn hung_up(&mut self) -> bool {
        self.reply().await.is_none()
    }

    pub(super) async fn json(&mut self, method: &str, path: &str, body: &Value) -> (u16, Value) {
        self.send(method, path, body.to_string().as_bytes()).await;
        let (status, body) = self.reply().await.unwrap();
        (status, serde_json::from_slice(&body).unwrap_or_default())
    }

    pub(super) async fn get(&mut self, path: &str) -> (u16, Value) {
        self.send("GET", path, b"").await;
        let (status, body) = self.reply().await.unwrap();
        (status, serde_json::from_slice(&body).unwrap_or_default())
    }

    /// Writes one value, and gives its status.
    pub(super) async fn write(&mut self, place: (u64, u64), value: Value) -> i64 {
        let body =
            json!({ "characteristics": [{ "aid": place.0, "iid": place.1, "value": value }] });
        let (status, body) = self.json("PUT", "/characteristics", &body).await;
        if status == 204 {
            0
        } else {
            body["characteristics"][0]["status"].as_i64().unwrap()
        }
    }

    /// A pairing message, and the answer unless it is an error.
    pub(super) async fn pairing(
        &mut self,
        path: &str,
        items: &[(u8, &[u8])],
    ) -> Result<Tlv, Refusal> {
        self.send("POST", path, &encode(items)).await;
        let Some((200, body)) = self.reply().await else {
            return Err(0);
        };
        let reply = Tlv::parse(&body).unwrap();
        let sent = items.iter().find(|item| item.0 == tlv::STATE).unwrap().1;
        assert_eq!(reply.byte(tlv::STATE), Some(sent[0] + 1));
        reply.byte(tlv::ERROR).map_or(Ok(reply), Err)
    }

    /// The whole of pair-setup. Gives the bridge's public key.
    pub(super) async fn set_up(
        &mut self,
        person: &Person,
        code: &str,
    ) -> Result<[u8; 32], Refusal> {
        let key = self.prove_code(code).await?;
        self.exchange_keys(person, &key).await
    }

    /// Pair-setup, up to where both sides know that they have the same code.
    pub(super) async fn prove_code(&mut self, code: &str) -> Result<Vec<u8>, Refusal> {
        let m2 = self
            .pairing("/pair-setup", &[(tlv::STATE, &[1]), (tlv::METHOD, &[0])])
            .await?;
        let secret = U256::from_be_slice(random::<32>().unwrap().as_ref());
        let (server, salt) = (m2.get(tlv::PUBLIC_KEY).unwrap(), m2.get(tlv::SALT).unwrap());
        let (public, proof, key) = client::prove(code, salt, server, secret, false);
        let items: [(u8, &[u8]); 3] = [
            (tlv::STATE, &[3]),
            (tlv::PUBLIC_KEY, &public),
            (tlv::PROOF, proof.as_ref()),
        ];
        self.pairing("/pair-setup", &items).await?;
        Ok(key.to_vec())
    }

    pub(super) async fn exchange_keys(
        &mut self,
        person: &Person,
        srp: &[u8],
    ) -> Result<[u8; 32], Refusal> {
        self.exchange_keys_as(person, &person.key, srp).await
    }

    /// With the proof made by a key that may not be the person's.
    pub(super) async fn exchange_keys_as(
        &mut self,
        person: &Person,
        signer: &SigningKey,
        srp: &[u8],
    ) -> Result<[u8; 32], Refusal> {
        let key = derive_key(srp, "Pair-Setup-Encrypt-Salt", "Pair-Setup-Encrypt-Info").unwrap();
        let sign = derive_key(
            srp,
            "Pair-Setup-Controller-Sign-Salt",
            "Pair-Setup-Controller-Sign-Info",
        )
        .unwrap();
        let (id, public) = (person.id.as_bytes(), person.public());
        let signature = signer
            .sign(&[sign.as_ref(), id, &public].concat())
            .to_bytes();
        let ours = encode(&[
            (tlv::IDENTIFIER, id),
            (tlv::PUBLIC_KEY, &public),
            (tlv::SIGNATURE, &signature),
        ]);
        let ours = seal(&key, *b"PS-Msg05", b"", &ours).unwrap();
        let m6 = self
            .pairing(
                "/pair-setup",
                &[(tlv::STATE, &[5]), (tlv::ENCRYPTED, &ours)],
            )
            .await?;

        let theirs = open(&key, *b"PS-Msg06", b"", m6.get(tlv::ENCRYPTED).unwrap()).unwrap();
        let theirs = Tlv::parse(&theirs).unwrap();
        let (id, public) = (
            theirs.get(tlv::IDENTIFIER).unwrap(),
            theirs.get(tlv::PUBLIC_KEY).unwrap(),
        );
        let sign = derive_key(
            srp,
            "Pair-Setup-Accessory-Sign-Salt",
            "Pair-Setup-Accessory-Sign-Info",
        )
        .unwrap();
        let signature = Signature::from_slice(theirs.get(tlv::SIGNATURE).unwrap()).unwrap();
        let public: [u8; 32] = public.try_into().unwrap();
        let bridge = VerifyingKey::from_bytes(&public).unwrap();
        bridge
            .verify(&[sign.as_ref(), id, &public].concat(), &signature)
            .unwrap();
        Ok(public)
    }

    pub(super) async fn verify(&mut self, person: &Person) -> Result<(), Refusal> {
        let halfway = self.start_verify(person).await?;
        self.pairing(
            "/pair-verify",
            &[(tlv::STATE, &[3]), (tlv::ENCRYPTED, &halfway.message)],
        )
        .await?;
        self.begin_session(&halfway);
        Ok(())
    }

    pub(super) async fn start_verify(&mut self, person: &Person) -> Result<Halfway, Refusal> {
        let secret = StaticSecret::from(*random::<32>().unwrap());
        let ours = PublicKey::from(&secret).to_bytes();
        let m2 = self
            .pairing(
                "/pair-verify",
                &[(tlv::STATE, &[1]), (tlv::PUBLIC_KEY, &ours)],
            )
            .await?;
        let theirs: [u8; 32] = m2.get(tlv::PUBLIC_KEY).unwrap().try_into().unwrap();
        let secret = secret.diffie_hellman(&PublicKey::from(theirs)).to_bytes();
        let key: Key = derive_key(
            &secret,
            "Pair-Verify-Encrypt-Salt",
            "Pair-Verify-Encrypt-Info",
        )
        .unwrap();
        let bridge = open(&key, *b"PV-Msg02", b"", m2.get(tlv::ENCRYPTED).unwrap()).unwrap();
        let bridge = Tlv::parse(&bridge).unwrap();
        let signed = [&theirs, bridge.get(tlv::IDENTIFIER).unwrap(), &ours].concat();
        let proof = Signature::from_slice(bridge.get(tlv::SIGNATURE).unwrap()).unwrap();
        let id = person.id.as_bytes();
        let signature = person.key.sign(&[&ours, id, &theirs].concat()).to_bytes();
        let items = encode(&[(tlv::IDENTIFIER, id), (tlv::SIGNATURE, &signature)]);
        Ok(Halfway {
            message: seal(&key, *b"PV-Msg03", b"", &items).unwrap(),
            secret,
            signed: (signed, proof),
        })
    }

    pub(super) fn begin_session(&mut self, halfway: &Halfway) {
        let outgoing = Direction::from_controller(&halfway.secret).unwrap();
        self.session = Some((outgoing, Direction::to_controller(&halfway.secret).unwrap()));
    }
}

pub(super) fn request(method: &str, path: &str, body: &[u8]) -> Vec<u8> {
    let head = format!(
        "{method} {path} HTTP/1.1\r\nHost: pretend\r\nContent-Length: {}\r\n\r\n",
        body.len()
    );
    [head.as_bytes(), body].concat()
}
