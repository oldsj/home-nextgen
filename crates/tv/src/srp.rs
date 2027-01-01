//! SRP-6a: both ends prove that they know the code on the TV's screen without sending it.
//!
//! It is the variant that `HomeKit` has, so the numbers and the formulas are those in `crates/homekit/src/srp.rs`,
//! which is the other side. The arithmetic is crypto-bigint's, whose time doesn't depend on the numbers.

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

pub(crate) type Hash = Zeroizing<[u8; 64]>;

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

/// x, which only somebody with the code can work out.
fn from_code(user: &[u8], code: &str, salt: &[u8]) -> Zeroizing<U512> {
    let x = hash(&[salt, hash(&[user, b":", code.as_bytes()]).as_ref()]);
    Zeroizing::new(U512::from_be_slice(x.as_ref()))
}

/// Our proof, `H(H(N) xor H(g) | H(user) | salt | A | B | K)`.
fn our_proof(user: &[u8], salt: &[u8], ours: &[u8], theirs: &[u8], key: &Hash) -> Hash {
    let pairs = hash(&[bytes(N).as_ref()]).into_iter().zip(*hash(&[&[5]]));
    let group: Vec<u8> = pairs.map(|(n, g)| n ^ g).collect();
    let user = hash(&[user]);
    hash(&[&group, user.as_ref(), salt, ours, theirs, key.as_ref()])
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Problem {
    /// That isn't a public key.
    Odd,
    /// A number starts with a zero byte, which happens once in 256 times. We don't know whether the TV counts that byte.
    /// With new numbers the question goes away.
    TryAgain,
}

impl From<Refused> for Problem {
    fn from(_: Refused) -> Self {
        Self::Odd
    }
}

/// What we say about the code, and what the TV has to answer.
pub(crate) struct Guess {
    /// A
    pub(crate) public: [u8; LENGTH],
    /// M1
    pub(crate) proof: Hash,
    /// K, which the keys of the last pairing messages come from.
    key: Hash,
}

impl Guess {
    pub(crate) fn new(code: &str, salt: &[u8], theirs: &[u8]) -> Result<Self, Problem> {
        // The two numbers that depend on our secret never start with zero: then we take another secret.
        for _ in 0..16 {
            let secret = Zeroizing::new(U256::from_be_slice(random::<32>()?.as_ref()));
            match Self::with(USER, code, salt, theirs, &secret) {
                Ok(Some(guess)) => return Ok(guess),
                Ok(None) => {}
                Err(problem) => return Err(problem),
            }
        }
        Err(Problem::TryAgain)
    }

    /// `None` when this secret gives a number that starts with zero.
    pub(crate) fn with(
        user: &[u8],
        code: &str,
        salt: &[u8],
        theirs: &[u8],
        secret: &U256,
    ) -> Result<Option<Self>, Problem> {
        if theirs.len() < LENGTH || theirs.first() == Some(&0) {
            return Err(Problem::TryAgain);
        }
        let theirs: &[u8; LENGTH] = theirs.try_into().map_err(|_| Problem::Odd)?;
        let number = U3072::from_be_slice(theirs);
        // With B = 0 (or N) the secret wouldn't depend on the TV.
        if number >= *N {
            return Err(Problem::Odd);
        }

        let public = *bytes(&Element::new(&G).pow(secret).retrieve());
        let u = U512::from_be_slice(hash(&[&public, theirs]).as_ref());
        let x = from_code(user, code, salt);
        // S = (B - k * g^x) ^ (a + u * x)
        let base = Element::new(&number) - multiplier() * Element::new(&G).pow(&*x);
        let shared = Zeroizing::new(base.pow(secret) * base.pow(&u).pow(&*x));
        let shared = bytes(&Zeroizing::new(shared.retrieve()));
        if public.first() == Some(&0) || shared.first() == Some(&0) {
            return Ok(None);
        }

        let key = hash(&[shared.as_ref()]);
        let proof = our_proof(user, salt, &public, theirs, &key);
        Ok(Some(Self { public, proof, key }))
    }

    /// The TV knows the code too: `H(A | M1 | K)`. That gives K.
    pub(crate) fn check(self, proof: &[u8]) -> Result<Hash, Refused> {
        let expected = hash(&[&self.public, self.proof.as_ref(), self.key.as_ref()]);
        if bool::from(expected.as_slice().ct_eq(proof)) {
            Ok(self.key)
        } else {
            Err(Refused)
        }
    }
}

/// The TV's side, for the pretend one.
#[cfg(any(test, feature = "pretend"))]
pub(crate) mod server {
    use super::{
        Element, G, Hash, LENGTH, U256, U512, U3072, USER, bytes, from_code, hash, multiplier,
        our_proof,
    };
    use crate::crypto::{Refused, random};

    pub(crate) struct Exchange {
        pub(crate) salt: [u8; 16],
        verifier: Element,
        secret: U256,
        /// B
        pub(crate) public: [u8; LENGTH],
    }

    impl Exchange {
        pub(crate) fn start(code: &str) -> Result<Self, Refused> {
            loop {
                let salt = *random()?;
                let secret = U256::from_be_slice(random::<32>()?.as_ref());
                let verifier = Element::new(&G).pow(&*from_code(USER, code, &salt));
                let public = multiplier() * verifier + Element::new(&G).pow(&secret);
                let public = *bytes(&public.retrieve());
                if public.first() != Some(&0) {
                    return Ok(Self {
                        salt,
                        verifier,
                        secret,
                        public,
                    });
                }
            }
        }

        /// K and the TV's own proof, if the other side knows the code.
        pub(crate) fn finish(self, theirs: &[u8], proof: &[u8]) -> Result<(Hash, Hash), Refused> {
            let number: &[u8; LENGTH] = theirs.try_into().map_err(|_| Refused)?;
            let number = Element::new(&U3072::from_be_slice(number));
            let u = U512::from_be_slice(hash(&[theirs, &self.public]).as_ref());
            let shared = (number * self.verifier.pow(&u)).pow(&self.secret);
            let key = hash(&[bytes(&shared.retrieve()).as_ref()]);
            let expected = our_proof(USER, &self.salt, theirs, &self.public, &key);
            if expected.as_slice() != proof {
                return Err(Refused);
            }
            let answer = hash(&[theirs, proof, key.as_ref()]);
            Ok((key, answer))
        }
    }
}
