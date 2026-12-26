//! Requests to one Bond: plain HTTP to exactly the address in the settings, one connection each.
//!
//! No redirect is followed, and little is read. The token leaves this file only in a request.

use std::fmt;
use std::fs;
use std::io::Read as _;
use std::net::SocketAddrV4;
use std::os::unix::fs::PermissionsExt as _;
use std::time::Duration;

use http_body_util::{BodyExt as _, Full, Limited};
use hyper::body::Bytes;
use hyper::client::conn::http1;
use hyper::header::{CONNECTION, CONTENT_TYPE, HOST, HeaderValue};
use hyper::{Method, Request, StatusCode};
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use tokio::net::TcpStream;
use tokio::time::{Instant, timeout_at};

use crate::hub::Times;
use crate::settings::{BadSettings, Bond};

const CONNECT_WITHIN: Duration = Duration::from_secs(2);
const MAX_HEAD: usize = 16 * 1024;
const MAX_BODY: usize = 16 * 1024;
const MAX_TOKEN: u64 = 128;

/// What opens the Bond. It can't be printed: the header's `Debug` leaves out a sensitive value.
pub(crate) struct Token(HeaderValue);

/// Reads the file with a Bond's token.
///
/// # Errors
/// When it isn't there, others may read it, or there is no token in it. The error never quotes it.
pub(crate) fn read_token(bond: &Bond) -> Result<Token, BadSettings> {
    let bad = |why: &str| {
        let file = bond.token_file.display();
        BadSettings(format!("{}: {file}: {why}", bond.name))
    };
    let file = fs::File::open(&bond.token_file).map_err(|error| bad(&error.to_string()))?;
    let about = file.metadata().map_err(|error| bad(&error.to_string()))?;
    if about.permissions().mode() & 0o077 != 0 {
        return Err(bad("other users may read it: chmod 600"));
    }
    let mut text = String::new();
    let read = file.take(MAX_TOKEN).read_to_string(&mut text);
    let token = text.trim();
    if read.is_err() || token.is_empty() || !token.bytes().all(|byte| byte.is_ascii_graphic()) {
        return Err(bad("it should hold the Bond's token and nothing else"));
    }
    let mut token = HeaderValue::from_str(token).map_err(|_| bad("this can't be a token"))?;
    token.set_sensitive(true);
    Ok(Token(token))
}

/// Why a request came to nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Problem {
    /// Nothing was sent.
    NoConnection,
    /// It was sent, or part of it, and nobody knows what came of it.
    NoAnswer,
    Token,
    NoSuchDevice,
    Locked,
    Refused(StatusCode),
    /// The answer makes no sense.
    Odd,
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoConnection => f.write_str("it can't be reached"),
            Self::NoAnswer => f.write_str("it didn't answer"),
            Self::Token => f.write_str("it refuses the token"),
            Self::NoSuchDevice => f.write_str("it has no such device or action"),
            Self::Locked => f.write_str("something else has locked the device"),
            Self::Refused(status) => write!(f, "it answered {}", status.as_u16()),
            Self::Odd => f.write_str("its answer makes no sense"),
        }
    }
}

pub(crate) struct Client {
    address: SocketAddrV4,
    device: String,
    token: Token,
}

impl Client {
    pub fn new(bond: &Bond, token: Token) -> Self {
        Self {
            address: bond.http,
            device: bond.device.clone(),
            token,
        }
    }

    /// Reads something about the device: `""`, `"/state"` or `"/properties"`.
    pub async fn get(&self, what: &str, until: Instant) -> Result<Value, Problem> {
        let times = Times {
            leave_by: until,
            until,
        };
        let body = self.ask(Method::GET, what, Bytes::new(), times).await?;
        let value: Option<Value> = serde_json::from_slice(&body).ok();
        value.filter(Value::is_object).ok_or(Problem::Odd)
    }

    /// Has the device do something, once. Success is the Bond's word that it did.
    pub async fn act(
        &self,
        action: &str,
        argument: Option<u8>,
        times: Times,
    ) -> Result<(), Problem> {
        let body = argument.map_or(json!({}), |argument| json!({ "argument": argument }));
        let what = format!("/actions/{action}");
        self.ask(Method::PUT, &what, body.to_string().into(), times)
            .await
            .map(drop)
    }

    async fn ask(
        &self,
        method: Method,
        what: &str,
        body: Bytes,
        times: Times,
    ) -> Result<Bytes, Problem> {
        // Can't fail: the settings only allow digits in the ID.
        let request = Request::builder()
            .method(method)
            .uri(format!("/v2/devices/{}{what}", self.device))
            .header(HOST, self.address.ip().to_string())
            .header(CONNECTION, "close")
            .header(CONTENT_TYPE, "application/json")
            .header("bond-token", self.token.0.clone())
            .body(Full::new(body))
            .map_err(|_| Problem::Odd)?;

        let connect = TcpStream::connect(self.address);
        let connected =
            timeout_at(times.leave_by.min(Instant::now() + CONNECT_WITHIN), connect).await;
        let Ok(Ok(stream)) = connected else {
            return Err(Problem::NoConnection);
        };
        timeout_at(times.until, exchange(stream, request))
            .await
            .unwrap_or(Err(Problem::NoAnswer))
    }
}

async fn exchange(stream: TcpStream, request: Request<Full<Bytes>>) -> Result<Bytes, Problem> {
    let (mut sender, connection) = http1::Builder::new()
        .max_buf_size(MAX_HEAD)
        .handshake(TokioIo::new(stream))
        .await
        .map_err(|_| Problem::NoAnswer)?;
    let answer = async {
        let sent = sender.send_request(request).await;
        let (head, body) = sent.map_err(|_| Problem::NoAnswer)?.into_parts();
        match head.status {
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => return Err(Problem::Token),
            StatusCode::NOT_FOUND => return Err(Problem::NoSuchDevice),
            StatusCode::LOCKED => return Err(Problem::Locked),
            // A redirect too: the token goes nowhere else.
            status if !status.is_success() => return Err(Problem::Refused(status)),
            _ => {}
        }
        let body = Limited::new(body, MAX_BODY).collect().await;
        Ok(body.map_err(|_| Problem::Odd)?.to_bytes())
    };
    tokio::select! {
        answer = answer => answer,
        // The connection has to be driven. When it ends, the answer still says how.
        never = async { let _ = connection.await; std::future::pending().await } => never,
    }
}
