//! The Internet Printing Protocol's wire format (RFC 8010) and the HTTP/1.1 framing it travels
//! in (RFC 9112), as a printer reads requests and writes responses. A scanner's eSCL
//! ([`crate::escl`]) travels in the same HTTP.
//!
//! A request is a version, an operation id, a request id, attribute groups, and the document
//! data after the end-of-attributes tag (RFC 8010 §3.1). Attributes are a value tag, a name
//! and a value, each with a two-byte length; a further value of the same attribute has an
//! empty name (§3.1.5).

use agent_hardware_core::find;
use std::collections::VecDeque;

/// Delimiter tags (RFC 8010 §3.5.1).
pub const OPERATION_GROUP: u8 = 0x01;
pub const JOB_GROUP: u8 = 0x02;
pub const END_OF_ATTRIBUTES: u8 = 0x03;
pub const PRINTER_GROUP: u8 = 0x04;
pub const UNSUPPORTED_GROUP: u8 = 0x05;

/// Value tags (RFC 8010 §3.5.2).
pub const INTEGER: u8 = 0x21;
pub const BOOLEAN: u8 = 0x22;
pub const ENUM: u8 = 0x23;
pub const RESOLUTION: u8 = 0x32;
pub const RANGE: u8 = 0x33;
pub const BEGIN_COLLECTION: u8 = 0x34;
pub const END_COLLECTION: u8 = 0x37;
pub const TEXT: u8 = 0x41;
pub const NAME: u8 = 0x42;
pub const KEYWORD: u8 = 0x44;
pub const URI: u8 = 0x45;
pub const URI_SCHEME: u8 = 0x46;
pub const CHARSET: u8 = 0x47;
pub const LANGUAGE: u8 = 0x48;
pub const MIME: u8 = 0x49;
pub const MEMBER_NAME: u8 = 0x4A;

/// Status codes (RFC 8011 §5.4.15).
pub mod status {
    pub const OK: u16 = 0x0000;
    pub const OK_IGNORED: u16 = 0x0001;
    pub const BAD_REQUEST: u16 = 0x0400;
    pub const NOT_POSSIBLE: u16 = 0x0404;
    pub const NOT_FOUND: u16 = 0x0406;
    pub const TOO_LARGE: u16 = 0x0408;
    pub const FORMAT_NOT_SUPPORTED: u16 = 0x040A;
    pub const OPERATION_NOT_SUPPORTED: u16 = 0x0501;
    pub const VERSION_NOT_SUPPORTED: u16 = 0x0503;
}

/// One attribute as read: its value tag, name, and each value's bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attr {
    pub tag: u8,
    pub name: String,
    pub values: Vec<Vec<u8>>,
}

impl Attr {
    pub fn text(&self) -> Option<String> {
        self.values.first().map(|v| String::from_utf8_lossy(v).into_owned())
    }

    pub fn texts(&self) -> Vec<String> {
        self.values.iter().map(|v| String::from_utf8_lossy(v).into_owned()).collect()
    }

    /// An integer, enum or boolean value.
    pub fn int(&self) -> Option<i32> {
        let v = self.values.first()?;
        match v.len() {
            4 => Some(i32::from_be_bytes([v[0], v[1], v[2], v[3]])),
            1 => Some(i32::from(v[0])),
            _ => None,
        }
    }
}

/// A request: its header and attributes, by group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub version: [u8; 2],
    pub operation: u16,
    pub request_id: u32,
    pub groups: Vec<(u8, Vec<Attr>)>,
}

impl Request {
    /// Parse a request; with it, the document data that follows its attributes.
    pub fn parse(b: &[u8]) -> Option<(Request, &[u8])> {
        let header = b.get(..8)?;
        let mut r = Request {
            version: [header[0], header[1]],
            operation: u16::from_be_bytes([header[2], header[3]]),
            request_id: u32::from_be_bytes([header[4], header[5], header[6], header[7]]),
            groups: Vec::new(),
        };
        let mut at = 8;
        loop {
            let tag = *b.get(at)?;
            at += 1;
            if tag == END_OF_ATTRIBUTES {
                return Some((r, &b[at..]));
            }
            if tag < 0x10 {
                r.groups.push((tag, Vec::new()));
                continue;
            }
            let len = |at: usize| Some(u16::from_be_bytes([*b.get(at)?, *b.get(at + 1)?]) as usize);
            let name_len = len(at)?;
            let name = b.get(at + 2..at + 2 + name_len)?;
            at += 2 + name_len;
            let value_len = len(at)?;
            let value = b.get(at + 2..at + 2 + value_len)?.to_vec();
            at += 2 + value_len;
            let (_, attrs) = r.groups.last_mut()?;
            match attrs.last_mut() {
                // A further value of the attribute before it, or a member inside a collection
                // (whose structure this does not keep: no operation here reads a collection).
                Some(last) if name.is_empty() => last.values.push(value),
                _ => attrs.push(Attr { tag, name: String::from_utf8_lossy(name).into_owned(), values: vec![value] }),
            }
        }
    }

    /// The first attribute named `name` in a group with tag `group`.
    pub fn attr(&self, group: u8, name: &str) -> Option<&Attr> {
        self.groups.iter().filter(|(g, _)| *g == group).flat_map(|(_, a)| a).find(|a| a.name == name)
    }

    pub fn op(&self, name: &str) -> Option<&Attr> {
        self.attr(OPERATION_GROUP, name)
    }
}

/// Builds a response: the header, then attributes group by group.
pub struct Writer {
    buf: Vec<u8>,
}

impl Writer {
    /// A response to `request` with `status`, and its operation attributes: the charset and
    /// language every response starts with (RFC 8011 §4.1.4.2).
    pub fn new(request: &Request, status: u16) -> Writer {
        let mut buf = Vec::with_capacity(4096);
        // The version the client spoke, where this printer speaks it.
        let version = if request.version[0] == 1 { [1, 1] } else { [2, 0] };
        buf.extend_from_slice(&version);
        buf.extend_from_slice(&status.to_be_bytes());
        buf.extend_from_slice(&request.request_id.to_be_bytes());
        let mut w = Writer { buf };
        w.group(OPERATION_GROUP);
        w.attr(CHARSET, "attributes-charset", b"utf-8");
        w.attr(LANGUAGE, "attributes-natural-language", b"en");
        w
    }

    pub fn group(&mut self, tag: u8) {
        self.buf.push(tag);
    }

    /// One value; an empty `name` adds it to the attribute before.
    pub fn attr(&mut self, tag: u8, name: &str, value: &[u8]) {
        self.buf.push(tag);
        self.buf.extend_from_slice(&(name.len() as u16).to_be_bytes());
        self.buf.extend_from_slice(name.as_bytes());
        self.buf.extend_from_slice(&(value.len() as u16).to_be_bytes());
        self.buf.extend_from_slice(value);
    }

    /// An attribute with one value or more of the same tag.
    pub fn attrs<V: AsRef<[u8]>>(&mut self, tag: u8, name: &str, values: &[V]) {
        for (i, v) in values.iter().enumerate() {
            self.attr(tag, if i == 0 { name } else { "" }, v.as_ref());
        }
    }

    pub fn strs(&mut self, tag: u8, name: &str, values: &[&str]) {
        self.attrs(tag, name, values);
    }

    pub fn str(&mut self, tag: u8, name: &str, value: &str) {
        self.attr(tag, name, value.as_bytes());
    }

    pub fn int(&mut self, name: &str, v: i32) {
        self.attr(INTEGER, name, &v.to_be_bytes());
    }

    pub fn ints(&mut self, tag: u8, name: &str, values: &[i32]) {
        let v: Vec<[u8; 4]> = values.iter().map(|v| v.to_be_bytes()).collect();
        self.attrs(tag, name, &v);
    }

    pub fn enm(&mut self, name: &str, v: i32) {
        self.attr(ENUM, name, &v.to_be_bytes());
    }

    pub fn bool(&mut self, name: &str, v: bool) {
        self.attr(BOOLEAN, name, &[v as u8]);
    }

    pub fn range(&mut self, name: &str, lo: i32, hi: i32) {
        let mut v = lo.to_be_bytes().to_vec();
        v.extend_from_slice(&hi.to_be_bytes());
        self.attr(RANGE, name, &v);
    }

    /// A resolution in dots per inch (units 3, RFC 8010 §3.9).
    pub fn dpi(&mut self, name: &str, dpi: i32) {
        let mut v = dpi.to_be_bytes().to_vec();
        v.extend_from_slice(&dpi.to_be_bytes());
        v.push(3);
        self.attr(RESOLUTION, name, &v);
    }

    /// A collection value (RFC 8010 §3.1.6): `members` writes its members with
    /// [`Writer::member`]. An empty `name` makes it a further value.
    pub fn collection(&mut self, name: &str, members: impl FnOnce(&mut Writer)) {
        self.attr(BEGIN_COLLECTION, name, &[]);
        members(self);
        self.attr(END_COLLECTION, "", &[]);
    }

    /// One member of a collection: its name, then its value.
    pub fn member(&mut self, tag: u8, name: &str, value: &[u8]) {
        self.attr(MEMBER_NAME, "", name.as_bytes());
        self.attr(tag, "", value);
    }

    pub fn member_int(&mut self, name: &str, v: i32) {
        self.member(INTEGER, name, &v.to_be_bytes());
    }

    /// A collection member whose value is a collection.
    pub fn member_collection(&mut self, name: &str, members: impl FnOnce(&mut Writer)) {
        self.attr(MEMBER_NAME, "", name.as_bytes());
        self.collection("", members);
    }

    pub fn finish(mut self) -> Vec<u8> {
        self.buf.push(END_OF_ATTRIBUTES);
        self.buf
    }
}

/// An HTTP request a connection finished reading.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpRequest {
    pub method: String,
    pub path: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    /// The body was longer than the connection keeps; `body` holds its start only.
    pub truncated: bool,
}

impl HttpRequest {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }
}

/// What a connection has to say after taking bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HttpEvent {
    /// The client asked to be told to go on (`Expect: 100-continue`, RFC 9110 §10.1.1).
    Continue,
    Request(HttpRequest),
    /// The bytes are not HTTP; the connection starts over with the next ones.
    Malformed,
}

enum Body {
    /// Reading the request line and headers.
    Head,
    /// `remaining` bytes of a body with a Content-Length.
    Fixed { remaining: usize },
    /// A chunked body (RFC 9112 §7.1): the next chunk's size line, its data, the CRLF after
    /// it, or the trailer section after the last chunk.
    ChunkSize,
    ChunkData { remaining: usize },
    ChunkEnd,
    Trailer,
}

/// The server's end of one HTTP/1.1 connection, read incrementally: bytes go in as they
/// arrive, finished requests come out.
pub struct HttpConnection {
    buf: VecDeque<u8>,
    body: Body,
    request: Option<HttpRequest>,
    /// Bytes of body kept for one request; the rest are read and dropped.
    max_body: usize,
}

/// Longest request line and headers taken.
const MAX_HEAD: usize = 64 * 1024;

impl HttpConnection {
    pub fn new(max_body: usize) -> Self {
        HttpConnection { buf: VecDeque::new(), body: Body::Head, request: None, max_body }
    }

    /// Start over, dropping anything half read (the host reset the interface).
    pub fn reset(&mut self) {
        *self = HttpConnection::new(self.max_body);
    }

    /// Whether a request is partly read.
    pub fn busy(&self) -> bool {
        !self.buf.is_empty() || self.request.is_some()
    }

    pub fn push(&mut self, data: &[u8]) -> Vec<HttpEvent> {
        self.buf.extend(data);
        let mut events = Vec::new();
        loop {
            match self.step() {
                Step::More => return events,
                Step::Again => {}
                Step::Event(e) => events.push(e),
            }
        }
    }

    fn line(&mut self) -> Option<Vec<u8>> {
        let end = self.buf.iter().position(|&b| b == b'\n')?;
        let mut line: Vec<u8> = self.buf.drain(..=end).collect();
        line.pop();
        if line.last() == Some(&b'\r') {
            line.pop();
        }
        Some(line)
    }

    fn take_body(&mut self, n: usize) {
        let req = self.request.as_mut().expect("a request is being read");
        let keep = n.min(self.max_body.saturating_sub(req.body.len()));
        req.body.extend(self.buf.drain(..keep));
        if keep < n {
            req.truncated = true;
            self.buf.drain(..n - keep);
        }
    }

    fn done(&mut self) -> Step {
        self.body = Body::Head;
        Step::Event(HttpEvent::Request(self.request.take().expect("a request is being read")))
    }

    fn malformed(&mut self) -> Step {
        self.buf.clear();
        self.request = None;
        self.body = Body::Head;
        Step::Event(HttpEvent::Malformed)
    }

    fn step(&mut self) -> Step {
        match self.body {
            Body::Head => {
                let Some(end) = find(self.buf.make_contiguous(), b"\r\n\r\n") else {
                    return if self.buf.len() > MAX_HEAD { self.malformed() } else { Step::More };
                };
                let head: Vec<u8> = self.buf.drain(..end + 4).collect();
                let text = String::from_utf8_lossy(&head[..end]).into_owned();
                let mut lines = text.split("\r\n");
                let mut first = lines.next().unwrap_or("").split(' ');
                let (Some(method), Some(path), Some(version)) = (first.next(), first.next(), first.next()) else {
                    return self.malformed();
                };
                if !version.starts_with("HTTP/1.") {
                    return self.malformed();
                }
                let headers: Vec<(String, String)> = lines
                    .filter_map(|l| l.split_once(':'))
                    .map(|(n, v)| (n.trim().to_string(), v.trim().to_string()))
                    .collect();
                let req = HttpRequest { method: method.into(), path: path.into(), headers, body: Vec::new(), truncated: false };
                let chunked = req.header("transfer-encoding").is_some_and(|t| t.to_ascii_lowercase().contains("chunked"));
                let length = req.header("content-length").and_then(|l| l.parse::<usize>().ok()).unwrap_or(0);
                let expect = req.header("expect").is_some_and(|e| e.eq_ignore_ascii_case("100-continue"));
                self.request = Some(req);
                self.body = if chunked { Body::ChunkSize } else { Body::Fixed { remaining: length } };
                if expect {
                    Step::Event(HttpEvent::Continue)
                } else {
                    Step::Again
                }
            }
            Body::Fixed { remaining } => {
                let n = remaining.min(self.buf.len());
                self.take_body(n);
                if n == remaining {
                    return self.done();
                }
                self.body = Body::Fixed { remaining: remaining - n };
                Step::More
            }
            Body::ChunkSize => {
                let Some(line) = self.line() else { return Step::More };
                let text = String::from_utf8_lossy(&line);
                let size = text.split(';').next().unwrap_or("").trim();
                let Ok(size) = usize::from_str_radix(size, 16) else { return self.malformed() };
                self.body = if size == 0 { Body::Trailer } else { Body::ChunkData { remaining: size } };
                Step::Again
            }
            Body::ChunkData { remaining } => {
                let n = remaining.min(self.buf.len());
                if n == 0 {
                    return Step::More;
                }
                self.take_body(n);
                self.body = if n == remaining { Body::ChunkEnd } else { Body::ChunkData { remaining: remaining - n } };
                Step::Again
            }
            Body::ChunkEnd => {
                let Some(line) = self.line() else { return Step::More };
                if !line.is_empty() {
                    return self.malformed();
                }
                self.body = Body::ChunkSize;
                Step::Again
            }
            Body::Trailer => {
                let Some(line) = self.line() else { return Step::More };
                if line.is_empty() {
                    return self.done();
                }
                Step::Again
            }
        }
    }
}

enum Step {
    More,
    Again,
    Event(HttpEvent),
}

/// An HTTP/1.1 response with a Content-Length.
pub fn http_response(status: u16, reason: &str, content_type: &str, body: &[u8]) -> Vec<u8> {
    http_response_with(status, reason, &[], Some((content_type, body)))
}

/// An HTTP/1.1 response with further headers (a `Location`), and a body of a type or none.
pub fn http_response_with(status: u16, reason: &str, headers: &[(&str, &str)], body: Option<(&str, &[u8])>) -> Vec<u8> {
    let mut r = format!("HTTP/1.1 {status} {reason}\r\n");
    for (name, value) in headers {
        r.push_str(&format!("{name}: {value}\r\n"));
    }
    if let Some((content_type, _)) = body {
        r.push_str(&format!("Content-Type: {content_type}\r\n"));
    }
    let data = body.map_or(&[][..], |(_, b)| b);
    r.push_str(&format!("Content-Length: {}\r\n\r\n", data.len()));
    let mut r = r.into_bytes();
    r.extend_from_slice(data);
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(op: u16, attrs: &[(u8, &str, &[u8])], data: &[u8]) -> Vec<u8> {
        let mut b = vec![2, 0];
        b.extend_from_slice(&op.to_be_bytes());
        b.extend_from_slice(&7u32.to_be_bytes());
        b.push(OPERATION_GROUP);
        for (tag, name, value) in attrs {
            b.push(*tag);
            b.extend_from_slice(&(name.len() as u16).to_be_bytes());
            b.extend_from_slice(name.as_bytes());
            b.extend_from_slice(&(value.len() as u16).to_be_bytes());
            b.extend_from_slice(value);
        }
        b.push(END_OF_ATTRIBUTES);
        b.extend_from_slice(data);
        b
    }

    #[test]
    fn parses_requests() {
        let b = request(
            0x000B,
            &[(CHARSET, "attributes-charset", b"utf-8"), (KEYWORD, "requested-attributes", b"printer-state"), (KEYWORD, "", b"printer-name")],
            b"DOC",
        );
        let (r, data) = Request::parse(&b).unwrap();
        assert_eq!((r.operation, r.request_id), (0x000B, 7));
        assert_eq!(r.op("requested-attributes").unwrap().texts(), ["printer-state", "printer-name"]);
        assert_eq!(data, b"DOC");
        assert!(Request::parse(&b[..12]).is_none());
    }

    #[test]
    fn writes_responses() {
        let (r, _) = Request::parse(&request(0x000B, &[], b"")).unwrap();
        let mut w = Writer::new(&r, status::OK);
        w.group(PRINTER_GROUP);
        w.strs(KEYWORD, "sides-supported", &["one-sided", "two-sided-long-edge"]);
        w.collection("media-col-default", |w| w.member_int("media-top-margin", 423));
        let out = w.finish();
        // Read back as a request, which has the same layout.
        let (back, rest) = Request::parse(&out).unwrap();
        assert!(rest.is_empty());
        assert_eq!(back.attr(PRINTER_GROUP, "sides-supported").unwrap().values.len(), 2);
        assert_eq!(back.op("attributes-charset").unwrap().text().as_deref(), Some("utf-8"));
        assert!(back.attr(PRINTER_GROUP, "media-col-default").is_some());
    }

    #[test]
    fn http_fixed_and_chunked() {
        let mut c = HttpConnection::new(1024);
        let ev = c.push(b"POST /ipp/print HTTP/1.1\r\nContent-Length: 5\r\nContent-Type: application/ipp\r\n\r\nhel");
        assert!(ev.is_empty());
        let ev = c.push(b"loGET / HTTP/1.1\r\n\r\n");
        assert_eq!(ev.len(), 2);
        let HttpEvent::Request(r) = &ev[0] else { panic!() };
        assert_eq!((r.method.as_str(), r.path.as_str(), r.body.as_slice()), ("POST", "/ipp/print", &b"hello"[..]));
        let HttpEvent::Request(r) = &ev[1] else { panic!() };
        assert_eq!(r.method, "GET");

        let ev = c.push(b"POST /ipp/print HTTP/1.1\r\nTransfer-Encoding: chunked\r\nExpect: 100-continue\r\n\r\n3\r\nabc\r\n2;x=y\r\nde");
        assert_eq!(ev, [HttpEvent::Continue]);
        let ev = c.push(b"\r\n0\r\n\r\n");
        let HttpEvent::Request(r) = &ev[0] else { panic!() };
        assert_eq!(r.body, b"abcde");
        assert!(!c.busy());
    }

    #[test]
    fn http_keeps_bodies_bounded() {
        let mut c = HttpConnection::new(4);
        let ev = c.push(b"POST / HTTP/1.1\r\nContent-Length: 10\r\n\r\n0123456789");
        let HttpEvent::Request(r) = &ev[0] else { panic!() };
        assert_eq!((r.body.as_slice(), r.truncated), (&b"0123"[..], true));
        assert_eq!(c.push(b"nonsense\r\n\r\n"), [HttpEvent::Malformed]);
    }
}
