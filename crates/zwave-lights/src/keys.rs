//! Who may talk to whom: our service and the program each have a certificate, from a root that was made
//! only for these two. rustls checks them, on both sides, with its own rules. Nothing here decides.
//!
//! Each side has one file with the root, its own certificate and its own key. The root's own key was
//! thrown away when they were made, so nobody can make a third.

use std::fs::File;
use std::hash::{BuildHasher as _, BuildHasherDefault, DefaultHasher};
use std::io::Read as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::sync::Arc;

use tokio_rustls::rustls::client::Resumption;
use tokio_rustls::rustls::crypto::aws_lc_rs;
use tokio_rustls::rustls::pki_types::pem::PemObject as _;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer};
use tokio_rustls::rustls::server::{NoServerSessionStorage, WebPkiClientVerifier};
use tokio_rustls::rustls::version::TLS13;
use tokio_rustls::rustls::{ClientConfig, RootCertStore, ServerConfig};
use zeroize::Zeroizing;

/// What our service is called in its certificate, wherever it listens.
pub const HOUSE: &str = "house";
/// And the program in its own.
#[cfg(feature = "program")]
const LIGHTS: &str = "zwave-lights";
/// More than this isn't such a file.
const MAX: u16 = 16 * 1024;
const WRONG: &str = "it should hold the root's certificate, then its own, then its key, as `zwave-lights new-keys` made it";

/// What is in such a file. It is wiped when nobody needs it any more.
fn text(file: &Path) -> Result<Zeroizing<Vec<u8>>, String> {
    let open = File::open(file).map_err(|error| error.to_string())?;
    let about = open.metadata().map_err(|error| error.to_string())?;
    if about.permissions().mode() & 0o077 != 0 {
        return Err("other users may read it: chmod 600".into());
    }
    // Room for all of it from the start, so nothing is left behind where it grew.
    let mut text = Zeroizing::new(Vec::with_capacity(usize::from(MAX) + 1));
    let read = open.take(MAX.into()).read_to_end(&mut text);
    read.map_err(|error| error.to_string())?;
    Ok(text)
}

/// A number for a text, to see whether it is still the same one. It says nothing about what is in there.
#[must_use]
pub fn number(text: &[u8]) -> u64 {
    BuildHasherDefault::<DefaultHasher>::default().hash_one(text)
}

/// The number of a file with keys.
///
/// # Errors
/// When it can't be read, or others can.
pub fn seen(file: &Path) -> Result<u64, String> {
    Ok(number(&text(file)?))
}

/// One side's file.
struct Keys {
    root: Arc<RootCertStore>,
    own: Vec<CertificateDer<'static>>,
    key: PrivateKeyDer<'static>,
}

impl Keys {
    fn read(file: &Path) -> Result<Self, String> {
        let text = text(file)?;
        let certificates: Result<Vec<_>, _> = CertificateDer::pem_slice_iter(&text).collect();
        let Ok([root, own]) = certificates.map_err(|_| ()).and_then(|all| {
            let all: Result<[CertificateDer<'static>; 2], _> = all.try_into();
            all.map_err(|_| ())
        }) else {
            return Err(WRONG.into());
        };
        let mut roots = RootCertStore::empty();
        roots.add(root).map_err(|_| WRONG)?;
        let key = PrivateKeyDer::from_pem_slice(&text).map_err(|_| WRONG)?;
        Ok(Self {
            root: Arc::new(roots),
            own: vec![own],
            key,
        })
    }
}

/// How our service answers a call. It speaks TLS 1.3 only, and only with somebody whose certificate is
/// from the same root.
///
/// # Errors
/// When the file isn't right. The error never quotes it.
pub fn answer(file: &Path) -> Result<ServerConfig, String> {
    let keys = Keys::read(file)?;
    let crypto = Arc::new(aws_lc_rs::default_provider());
    let who = WebPkiClientVerifier::builder_with_provider(keys.root, Arc::clone(&crypto)).build();
    let mut config = ServerConfig::builder_with_provider(crypto)
        .with_protocol_versions(&[&TLS13])
        .map_err(|error| error.to_string())?
        .with_client_cert_verifier(who.map_err(|error| error.to_string())?)
        .with_single_cert(keys.own, keys.key)
        .map_err(|_| WRONG)?;
    // Every connection shows its certificate again.
    config.session_storage = Arc::new(NoServerSessionStorage {});
    config.send_tls13_tickets = 0;
    Ok(config)
}

/// How the program calls our service.
///
/// # Errors
/// The same.
pub fn call(file: &Path) -> Result<ClientConfig, String> {
    let keys = Keys::read(file)?;
    let mut config = ClientConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
        .with_protocol_versions(&[&TLS13])
        .map_err(|error| error.to_string())?
        .with_root_certificates(keys.root)
        .with_client_auth_cert(keys.own, keys.key)
        .map_err(|_| WRONG)?;
    config.resumption = Resumption::disabled();
    Ok(config)
}

/// Makes the files for both sides in a folder: `house.pem` and `zwave-lights.pem`. It never replaces one.
///
/// They don't run out. A computer whose clock is wrong would lose its lights, and whoever shouldn't get in
/// any more needs new files anyway.
///
/// # Errors
/// When a file is there already, or can't be written.
#[cfg(feature = "program")]
pub fn make(folder: &Path) -> Result<(), String> {
    use rcgen::{
        BasicConstraints, CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer,
        KeyPair, KeyUsagePurpose,
    };
    use std::fs::OpenOptions;
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;

    let wrong = |error: rcgen::Error| error.to_string();
    let named = |name: &str| {
        let mut about = CertificateParams::new([name.to_owned()]).map_err(wrong)?;
        about.distinguished_name.push(DnType::CommonName, name);
        Ok::<_, String>(about)
    };
    let mut about = CertificateParams::default();
    about.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    about.key_usages = vec![KeyUsagePurpose::KeyCertSign];
    let key = KeyPair::generate().map_err(wrong)?;
    let root = about.self_signed(&key).map_err(wrong)?;
    let issuer = Issuer::new(about, key);
    for (name, may) in [
        (HOUSE, ExtendedKeyUsagePurpose::ServerAuth),
        (LIGHTS, ExtendedKeyUsagePurpose::ClientAuth),
    ] {
        let mut about = named(name)?;
        about.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        about.extended_key_usages = vec![may];
        let key = KeyPair::generate().map_err(wrong)?;
        let own = about.signed_by(&key, &issuer).map_err(wrong)?;
        let text = [root.pem(), own.pem(), key.serialize_pem()].concat();
        let file = folder.join(format!("{name}.pem"));
        let saved = (OpenOptions::new().write(true).create_new(true).mode(0o600))
            .open(&file)
            .and_then(|mut file| {
                file.write_all(text.as_bytes())?;
                file.sync_all()
            });
        saved.map_err(|error| format!("{}: {error}", file.display()))?;
    }
    Ok(())
}
