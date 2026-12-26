//! The little HTTP that `HomeKit` uses: one request at a time, whole bodies, no chunks.

use crate::crypto::Refused;

const LARGEST_HEAD: usize = 8 * 1024;
const MOST_HEADERS: usize = 32;

pub(crate) struct Request {
    pub(crate) method: String,
    pub(crate) path: String,
    pub(crate) query: String,
    pub(crate) body: Vec<u8>,
}

/// Takes the first request off `received`, or returns `None` until it is whole. An error means the rest
/// can't be trusted either, and the connection must close.
pub(crate) fn take_request(
    received: &mut Vec<u8>,
    largest_body: usize,
) -> Result<Option<Request>, Refused> {
    let mut headers = [httparse::EMPTY_HEADER; MOST_HEADERS];
    let mut head = httparse::Request::new(&mut headers);
    let head_size = match head.parse(received).map_err(|_| Refused)? {
        httparse::Status::Complete(size) if size <= LARGEST_HEAD => size,
        httparse::Status::Partial if received.len() <= LARGEST_HEAD => return Ok(None),
        _ => return Err(Refused),
    };

    let mut body_size = None;
    for header in head.headers.iter() {
        if header.name.eq_ignore_ascii_case("transfer-encoding") {
            return Err(Refused);
        }
        if header.name.eq_ignore_ascii_case("content-length") {
            let digits = str::from_utf8(header.value)
                .ok()
                .filter(|text| text.bytes().all(|b| b.is_ascii_digit()));
            let size: usize = digits.and_then(|text| text.parse().ok()).ok_or(Refused)?;
            if size > largest_body || body_size.replace(size).is_some() {
                return Err(Refused);
            }
        }
    }

    let end = head_size + body_size.unwrap_or(0);
    let Some(body) = received.get(head_size..end) else {
        return Ok(None);
    };
    let target = head.path.ok_or(Refused)?;
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let request = Request {
        method: head.method.ok_or(Refused)?.to_owned(),
        path: path.to_owned(),
        query: query.to_owned(),
        body: body.to_vec(),
    };
    received.drain(..end);
    Ok(Some(request))
}

pub(crate) struct Response {
    status: &'static str,
    kind: &'static str,
    body: Vec<u8>,
}

impl Response {
    /// The answer to a pairing message. It is 200 for an error too: the TLV says which one.
    pub(crate) fn pairing(tlv: Vec<u8>) -> Self {
        Self {
            status: "200 OK",
            kind: "application/pairing+tlv8",
            body: tlv,
        }
    }

    pub(crate) fn json(status: &'static str, body: &serde_json::Value) -> Self {
        Self {
            status,
            kind: "application/hap+json",
            body: body.to_string().into_bytes(),
        }
    }

    pub(crate) fn empty(status: &'static str) -> Self {
        Self {
            status,
            kind: "",
            body: Vec::new(),
        }
    }

    pub(crate) fn encode(&self) -> Vec<u8> {
        self.with_start("HTTP/1.1")
    }

    /// A change, sent without having been asked.
    pub(crate) fn encode_event(&self) -> Vec<u8> {
        self.with_start("EVENT/1.0")
    }

    fn with_start(&self, protocol: &str) -> Vec<u8> {
        let mut text = format!("{protocol} {}\r\n", self.status);
        if !self.body.is_empty() {
            text += &format!(
                "Content-Type: {}\r\nContent-Length: {}\r\n",
                self.kind,
                self.body.len()
            );
        } else if !self.status.starts_with("204") {
            text += "Content-Length: 0\r\n";
        }
        text += "\r\n";
        let mut bytes = text.into_bytes();
        bytes.extend(&self.body);
        bytes
    }
}
