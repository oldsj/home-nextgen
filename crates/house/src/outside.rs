//! Calls from the house to somebody outside it: one connection each, and always TLS, unless it stays
//! on this computer.
//!
//! All that comes back is whether it worked. Nothing that they say out there is read, and no redirect
//! is followed, so an answer can't be an order, and a key goes nowhere else.

use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;
use std::{fmt, io};

use http_body_util::Full;
use hyper::body::Bytes;
use hyper::client::conn::http1;
use hyper::header::{CONNECTION, HOST, HeaderValue};
use hyper::http::request::Builder;
use hyper::{Request, StatusCode, Uri};
use hyper_util::rt::TokioIo;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpStream, lookup_host};
use tokio::task::JoinSet;
use tokio::time::{Instant, sleep, timeout};
use tokio_rustls::TlsConnector;
use tokio_rustls::rustls::pki_types::ServerName;
use tokio_rustls::rustls::{ClientConfig, RootCertStore, crypto::aws_lc_rs};

use crate::log;

const MAX_HEAD: usize = 16 * 1024;
/// How long one of its addresses gets before the next one is tried as well.
const NEXT_ADDRESS: Duration = Duration::from_millis(300);
/// The same trouble, in the log.
const SAY_AGAIN: Duration = Duration::from_secs(60 * 60);

/// Where to call. The path can be a secret, so this can't be printed.
#[derive(Clone)]
pub(crate) struct Address {
    secure: bool,
    host: String,
    port: u16,
    /// The host and the port, as they are written.
    authority: String,
    path: String,
}

impl Address {
    /// Reads `https://somewhere.example/path`. `None` for anything else, and `http://` only works
    /// for this computer.
    pub fn parse(text: &str) -> Option<Self> {
        let uri: Uri = text.parse().ok()?;
        let authority = uri.authority()?;
        let secure = match uri.scheme_str()? {
            "https" => true,
            "http" => false,
            _ => return None,
        };
        let host = authority.host().trim_matches(['[', ']']);
        let here = host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback());
        // Somebody's name and password in it would go out with the host.
        if host.is_empty() || authority.as_str().contains('@') || !(secure || here) {
            return None;
        }
        Some(Self {
            secure,
            host: host.to_owned(),
            port: uri.port_u16().unwrap_or(if secure { 443 } else { 80 }),
            authority: authority.as_str().to_owned(),
            path: uri.path_and_query()?.as_str().to_owned(),
        })
    }
}

/// Why a call came to nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Problem {
    NoConnection,
    /// It isn't who the address says, or can't prove it. Nothing was sent.
    NotTrusted,
    /// It may have arrived.
    NoAnswer,
    Key,
    Refused(StatusCode),
}

impl Problem {
    /// The next call would only wait for the same thing.
    pub const fn is_about_the_way(self) -> bool {
        matches!(
            self,
            Self::NoConnection | Self::NotTrusted | Self::NoAnswer | Self::Key
        )
    }

    /// Somebody has to change something, here or there, before it works. Trying again soon doesn't.
    pub fn needs_a_person(self) -> bool {
        const LATER: [StatusCode; 3] = [
            StatusCode::REQUEST_TIMEOUT,
            StatusCode::TOO_EARLY,
            StatusCode::TOO_MANY_REQUESTS,
        ];
        match self {
            Self::Key => true,
            Self::Refused(status) => {
                (status.is_client_error() || status.is_redirection()) && !LATER.contains(&status)
            }
            Self::NoConnection | Self::NotTrusted | Self::NoAnswer => false,
        }
    }
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoConnection => f.write_str("it can't be reached"),
            Self::NotTrusted => f.write_str("its certificate can't be trusted"),
            Self::NoAnswer => f.write_str("it didn't answer"),
            Self::Key => f.write_str("it refuses the key"),
            Self::Refused(status) => write!(f, "it answered {}", status.as_u16()),
        }
    }
}

/// The header that shows a key. `None`: it can't be one.
pub(crate) fn bearer(key: &str) -> Option<HeaderValue> {
    let mut header = HeaderValue::from_str(&format!("Bearer {key}")).ok()?;
    header.set_sensitive(true);
    Some(header)
}

/// Says the same trouble once an hour, not every time.
#[derive(Default)]
pub(crate) struct Trouble(Option<(Problem, Instant)>);

impl Trouble {
    pub fn say(&mut self, who: impl fmt::Display, result: Result<(), Problem>) {
        let Err(problem) = result else {
            if self.0.take().is_some() {
                log(format_args!("{who}: it works again"));
            }
            return;
        };
        let known = |(said, at): &(Problem, Instant)| *said == problem && at.elapsed() < SAY_AGAIN;
        if !self.0.as_ref().is_some_and(known) {
            log(format_args!("{who}: {problem}"));
            self.0 = Some((problem, Instant::now()));
        }
    }
}

/// For how long nothing has got through.
pub(crate) struct Failing {
    too_long: Duration,
    /// The first and the last time that it failed, since it worked.
    times: Option<(Instant, Instant)>,
}

impl Failing {
    pub const fn new(too_long: Duration) -> Self {
        Self {
            too_long,
            times: None,
        }
    }

    pub fn failed(&mut self, now: Instant) {
        let since = self.since(now).unwrap_or(now);
        self.times = Some((since, now));
    }

    pub const fn worked(&mut self) {
        self.times = None;
    }

    pub fn too_long(&self, now: Instant) -> bool {
        self.since(now)
            .is_some_and(|since| now.saturating_duration_since(since) >= self.too_long)
    }

    /// `None` as well when nobody tried for a while: then nobody knows whether it still fails.
    fn since(&self, now: Instant) -> Option<Instant> {
        let (first, last) = self.times?;
        (now.saturating_duration_since(last) < self.too_long).then_some(first)
    }
}

/// The way out.
pub(crate) struct Outside {
    tls: TlsConnector,
    within: Duration,
}

impl Outside {
    /// A call takes at most this long. It trusts whom browsers trust.
    pub fn new(within: Duration) -> Option<Self> {
        let roots = webpki_roots::TLS_SERVER_ROOTS.iter().cloned().collect();
        Self::trusting(roots, within)
    }

    fn trusting(roots: RootCertStore, within: Duration) -> Option<Self> {
        let config = ClientConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions()
            .ok()?
            .with_root_certificates(roots)
            .with_no_client_auth();
        Some(Self {
            tls: TlsConnector::from(Arc::new(config)),
            within,
        })
    }

    /// Makes one call. The request has a method, and headers if it needs them.
    pub async fn call(&self, to: &Address, request: Builder, body: String) -> Result<(), Problem> {
        let request = request
            .uri(&to.path)
            .header(HOST, &to.authority)
            .header(CONNECTION, "close")
            .body(Full::new(Bytes::from(body)))
            // The address was read as one, so only a header could be wrong, and nothing was sent.
            .map_err(|_| Problem::NoConnection)?;
        let call = async {
            let connect = async {
                let addresses = lookup_host((to.host.as_str(), to.port)).await.ok()?;
                first(addresses.map(TcpStream::connect)).await
            };
            let stream = timeout(self.within / 2, connect).await;
            let stream = stream.ok().flatten().ok_or(Problem::NoConnection)?;
            if !to.secure {
                return exchange(stream, request).await;
            }
            let name = ServerName::try_from(to.host.clone()).map_err(|_| Problem::NotTrusted)?;
            let stream = self.tls.connect(name, stream).await;
            exchange(stream.map_err(|_| Problem::NotTrusted)?, request).await
        };
        timeout(self.within, call)
            .await
            .unwrap_or(Err(Problem::NoAnswer))
    }
}

/// The first of these that works. An address that never answers, such as with broken IPv6, doesn't keep
/// the others waiting.
async fn first<T: Send + 'static>(
    tries: impl Iterator<Item = impl Future<Output = io::Result<T>> + Send + 'static>,
) -> Option<T> {
    let mut running = JoinSet::new();
    for (before, one) in (0..).zip(tries) {
        running.spawn(async move {
            sleep(NEXT_ADDRESS * before).await;
            one.await.ok()
        });
    }
    while let Some(done) = running.join_next().await {
        if let Ok(Some(works)) = done {
            return Some(works);
        }
    }
    None
}

async fn exchange<S>(stream: S, request: Request<Full<Bytes>>) -> Result<(), Problem>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (mut sender, connection) = http1::Builder::new()
        .max_buf_size(MAX_HEAD)
        .handshake(TokioIo::new(stream))
        .await
        .map_err(|_| Problem::NoAnswer)?;
    let answer = async {
        let answer = sender.send_request(request).await;
        match answer.map_err(|_| Problem::NoAnswer)?.status() {
            status if status.is_success() => Ok(()),
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Err(Problem::Key),
            status => Err(Problem::Refused(status)),
        }
    };
    tokio::select! {
        answer = answer => answer,
        // The connection has to be driven. When it ends, the answer still says how.
        never = async { let _ = connection.await; std::future::pending().await } => never,
    }
}

#[cfg(test)]
mod tests {
    use hyper::Method;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::TcpListener;
    use tokio::sync::oneshot;
    use tokio_rustls::TlsAcceptor;
    use tokio_rustls::rustls::ServerConfig;
    use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer};

    use super::*;

    const WITHIN: Duration = Duration::from_secs(5);

    /// Somebody who says to be `localhost`, for one connection. Returns what they got to read.
    async fn somebody() -> (String, CertificateDer<'static>, oneshot::Receiver<String>) {
        let made = rcgen::generate_simple_self_signed(["localhost".to_owned()]).unwrap();
        let certificate = made.cert.der().clone();
        let key = PrivateKeyDer::Pkcs8(made.signing_key.serialize_der().into());
        let config = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![certificate.clone()], key)
            .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (say, heard) = oneshot::channel();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut read = vec![0; 4096];
            let mut length = 0;
            if let Ok(mut stream) = TlsAcceptor::from(Arc::new(config)).accept(stream).await {
                length = stream.read(&mut read).await.unwrap_or(0);
                let _ = stream
                    .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\n\r\n")
                    .await;
            }
            read.truncate(length);
            let _ = say.send(String::from_utf8(read).unwrap());
        });
        (format!("https://localhost:{port}/tide"), certificate, heard)
    }

    fn with_key() -> Builder {
        Request::builder()
            .method(Method::POST)
            .header("authorization", "Bearer made-up-key")
    }

    #[tokio::test]
    async fn only_somebody_with_a_trusted_certificate_gets_the_key() {
        let (address, _, heard) = somebody().await;
        let address = Address::parse(&address).unwrap();
        let outside = Outside::new(WITHIN).unwrap();
        let answer = outside.call(&address, with_key(), "hello".into()).await;
        assert_eq!(answer, Err(Problem::NotTrusted));
        assert_eq!(heard.await.unwrap(), "");

        // The same with a certificate that it trusts, or the test above would prove nothing.
        let (address, certificate, heard) = somebody().await;
        let address = Address::parse(&address).unwrap();
        let mut roots = RootCertStore::empty();
        roots.add(certificate).unwrap();
        let outside = Outside::trusting(roots, WITHIN).unwrap();
        let answer = outside.call(&address, with_key(), "hello".into()).await;
        assert_eq!(answer, Ok(()));
        assert!(heard.await.unwrap().contains("Bearer made-up-key"));
    }

    #[tokio::test(start_paused = true)]
    async fn an_address_that_never_answers_doesnt_block_the_next() {
        let address = |works: Option<bool>| async move {
            match works {
                Some(true) => Ok(()),
                Some(false) => Err(io::ErrorKind::ConnectionRefused.into()),
                None => std::future::pending().await,
            }
        };
        let within =
            |tries: Vec<Option<bool>>| timeout(WITHIN / 2, first(tries.into_iter().map(address)));
        let tries = vec![None, None, None, None, Some(false), Some(true)];
        assert_eq!(within(tries).await, Ok(Some(())));
        assert_eq!(within(vec![Some(false); 2]).await, Ok(None));
    }

    #[test]
    fn nothing_leaves_this_computer_in_the_clear() {
        for good in [
            "https://phone.example/tide",
            "https://phone.example:8443/tide?a=b",
            "https://192.0.2.7/tide",
            "http://127.0.0.1:7140/tide",
            "http://[::1]:7140/tide",
        ] {
            assert!(Address::parse(good).is_some(), "{good}");
        }
        for bad in [
            "http://phone.example/tide",
            "http://192.0.2.7/tide",
            "http://localhost/tide",
            "http://127.0.0.1.phone.example/tide",
            "https://captain:secret@phone.example/tide",
            "http://127.0.0.1@phone.example/tide",
            "ftp://phone.example/tide",
            "phone.example/tide",
            "/tide",
            "",
        ] {
            assert!(Address::parse(bad).is_none(), "{bad}");
        }
    }
}
