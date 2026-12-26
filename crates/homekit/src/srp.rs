//! SRP-6a, the server's side: both ends prove they know the setup code without sending it.
//!
//! `HomeKit`'s variant has the 3072-bit group of RFC 5054, SHA-512, the user name `Pair-Setup`, and as the
//! controller's proof `H(H(N) xor H(g) | H(user) | salt | A | B | K)` with `K = H(S)`. The arithmetic is
//! crypto-bigint's, whose time doesn't depend on the numbers. Only the formulas are ours.
//!
//! The `srp` crate isn't used. Its last release (0.6.0, 2022) has another proof and a big-number library
//! that isn't constant-time. The next one is still a candidate, and a too long `A` makes it panic.

use crypto_bigint::{
    U256, U512, U3072, const_monty_form, const_monty_params, modular::ConstMontyParams,
};
use sha2::{Digest, Sha512};
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

use crate::crypto::{Refused, random};

const USER: &[u8] = b"Pair-Setup";
/// The length of N, and so of every number on the wire.
pub(crate) const LENGTH: usize = 384;

// N of the 3072-bit group in RFC 5054, appendix A.
const_monty_params!(
    Group,
    U3072,
    "FFFFFFFFFFFFFFFFC90FDAA22168C234C4C6628B80DC1CD129024E088A67CC74\
     020BBEA63B139B22514A08798E3404DDEF9519B3CD3A431B302B0A6DF25F1437\
     4FE1356D6D51C245E485B576625E7EC6F44C42E9A637ED6B0BFF5CB6F406B7ED\
     EE386BFB5A899FA5AE9F24117C4B1FE649286651ECE45B3DC2007CB8A163BF05\
     98DA48361C55D39A69163FA8FD24CF5F83655D23DCA3AD961C62F356208552BB\
     9ED529077096966D670C354E4ABC9804F1746C08CA18217C32905E462E36CE3B\
     E39E772C180E86039B2783A2EC07A28FB5C55DF06F4C52C9DE2BCBF695581718\
     3995497CEA956AE515D2261898FA051015728E5A8AAAC42DAD33170D04507A33\
     A85521ABDF1CBA64ECFB850458DBEF0A8AEA71575D060C7DB3970F85A6E1E4C7\
     ABF5AE8CDB0933D71E8C94E04A25619DCEE3D2261AD2EE6BF12FFA06D98A0864\
     D87602733EC86A64521F2B18177B200CBBE117577A615D6C770988C0BAD946E2\
     08E24FA074E5AB3143DB5BFCE0FD108E4B82D120A93AD2CAFFFFFFFFFFFFFFFF"
);
const_monty_form!(Element, Group);

const G: U3072 = U3072::from_u8(5);
const N: &U3072 = Group::PARAMS.modulus().as_ref();

type Hash = Zeroizing<[u8; 64]>;

fn hash(parts: &[&[u8]]) -> Hash {
    let mut hasher = Sha512::new();
    for part in parts {
        hasher.update(part);
    }
    Zeroizing::new(hasher.finalize().into())
}

fn bytes(number: &U3072) -> Zeroizing<[u8; LENGTH]> {
    Zeroizing::new(number.to_be_bytes().into())
}

/// `k = H(N | g)`, with g as long as N.
fn multiplier() -> Element {
    let k = hash(&[bytes(N).as_ref(), bytes(&G).as_ref()]);
    Element::new(&U512::from_be_slice(k.as_ref()).resize())
}

/// One attempt at pairing, from our public key to the controller's proof.
pub(crate) struct Exchange {
    user: &'static [u8],
    pub(crate) salt: [u8; 16],
    verifier: Zeroizing<Element>,
    secret: Zeroizing<U256>,
    /// B
    pub(crate) public: [u8; LENGTH],
}

/// Both sides know the setup code.
pub(crate) struct Proven {
    /// K, which the keys of the last pairing messages come from.
    pub(crate) key: Hash,
    /// M2, which shows the controller that we know the code too.
    pub(crate) proof: Hash,
}

impl Exchange {
    pub(crate) fn start(setup_code: &str) -> Result<Self, Refused> {
        let salt = *random()?;
        loop {
            let secret = Zeroizing::new(U256::from_be_slice(random::<32>()?.as_ref()));
            let exchange = Self::with(USER, setup_code, salt, secret);
            // Implementations disagree on whether B keeps its leading zeros, so ours has none.
            if exchange.public.first() != Some(&0) {
                return Ok(exchange);
            }
        }
    }

    pub(crate) fn with(
        user: &'static [u8],
        code: &str,
        salt: [u8; 16],
        secret: Zeroizing<U256>,
    ) -> Self {
        let x = hash(&[&salt, hash(&[user, b":", code.as_bytes()]).as_ref()]);
        let x = Zeroizing::new(U512::from_be_slice(x.as_ref()));
        let verifier = Zeroizing::new(Element::new(&G).pow(&*x));
        let public = multiplier() * *verifier + Element::new(&G).pow(&*secret);
        Self {
            user,
            salt,
            verifier,
            secret,
            public: *bytes(&public.retrieve()),
        }
    }

    /// Checks the controller's public key A and its proof M1. It takes `self`, so a guess at the code
    /// always needs a new exchange.
    pub(crate) fn finish(self, public: &[u8], proof: &[u8]) -> Result<Proven, Refused> {
        // With A = 0 (or N, 2N...) the secret would be 0, whatever the code is.
        let mut a = [0; LENGTH];
        let start = LENGTH.checked_sub(public.len()).ok_or(Refused)?;
        a.get_mut(start..).ok_or(Refused)?.copy_from_slice(public);
        let number = U3072::from_be_slice(&a);
        if number <= U3072::ONE || number >= *N {
            return Err(Refused);
        }

        let u = U512::from_be_slice(hash(&[&a, &self.public]).as_ref());
        let secret =
            Zeroizing::new((Element::new(&number) * self.verifier.pow(&u)).pow(&*self.secret));
        let secret = bytes(&Zeroizing::new(secret.retrieve()));

        // Once in 256 times a number starts with a zero byte. HAP-NodeJS and aiohomekit hash it, Apple's
        // HomeKitADK leaves it out. Both are the same guess at the code, so accept both.
        let group = hash(&[bytes(N).as_ref()]);
        let generator = hash(&[&[5]]);
        let group: Vec<u8> = group
            .iter()
            .zip(generator.iter())
            .map(|(n, g)| n ^ g)
            .collect();
        let user = hash(&[self.user]);
        let whole = (secret.as_slice(), a.as_slice());
        for (secret, short) in [whole, (trimmed(whole.0), trimmed(whole.1))] {
            let key = hash(&[secret]);
            let expected = hash(&[
                &group,
                user.as_ref(),
                &self.salt,
                short,
                &self.public,
                key.as_ref(),
            ]);
            if bool::from(expected.as_slice().ct_eq(proof)) {
                let proof = hash(&[&a, expected.as_ref(), key.as_ref()]);
                return Ok(Proven { key, proof });
            }
        }
        Err(Refused)
    }
}

fn trimmed(number: &[u8]) -> &[u8] {
    let zeros = number.iter().take_while(|byte| **byte == 0).count();
    number.get(zeros..).unwrap_or_default()
}

/// The controller's side, for the tests.
#[cfg(test)]
pub(crate) mod client {
    use super::{Element, G, Hash, LENGTH, N, USER, bytes, hash, multiplier, trimmed};
    use crypto_bigint::{U256, U512, U3072};

    pub(crate) fn modulus() -> [u8; LENGTH] {
        *bytes(N)
    }

    /// x, and what is left of B without the code: g^b, which nobody else can see.
    fn open_up(code: &str, salt: &[u8], server: &[u8]) -> (U512, Element) {
        let x = hash(&[salt, hash(&[USER, b":", code.as_bytes()]).as_ref()]);
        let x = U512::from_be_slice(x.as_ref());
        let server = Element::new(&U3072::from_be_slice(server));
        (x, server - multiplier() * Element::new(&G).pow(&x))
    }

    /// The same each time if the server's secret b is.
    pub(crate) fn trace_of_secret(code: &str, salt: &[u8], server: &[u8]) -> Vec<u8> {
        bytes(&open_up(code, salt, server).1.retrieve()).to_vec()
    }

    /// Its public key A, its proof, and K. `trim` leaves out leading zeros, as Apple's HomeKitADK does.
    pub(crate) fn prove(
        code: &str,
        salt: &[u8],
        server: &[u8],
        secret: U256,
        trim: bool,
    ) -> ([u8; LENGTH], Hash, Hash) {
        let a = *bytes(&Element::new(&G).pow(&secret).retrieve());
        let (x, base) = open_up(code, salt, server);
        let u = U512::from_be_slice(hash(&[&a, server]).as_ref());
        // S = (B - k * g^x) ^ (a + u * x)
        let shared = bytes(&(base.pow(&secret) * base.pow(&u).pow(&x)).retrieve());
        let (key, proof) = prove_with(salt, &a, server, shared.as_ref(), trim);
        (a, proof, key)
    }

    /// K and the proof for a shared secret, however it was come by.
    pub(crate) fn prove_with(
        salt: &[u8],
        a: &[u8],
        server: &[u8],
        shared: &[u8],
        trim: bool,
    ) -> (Hash, Hash) {
        let form = |number| if trim { trimmed(number) } else { number };
        let key = hash(&[form(shared)]);
        let pairs = hash(&[bytes(N).as_ref()]).into_iter().zip(*hash(&[&[5]]));
        let group: Vec<u8> = pairs.map(|(n, g)| n ^ g).collect();
        let user = hash(&[USER]);
        let proof = hash(&[&group, user.as_ref(), salt, form(a), server, key.as_ref()]);
        (key, proof)
    }
}
