//! HTTP/1.1 as a server reads requests and writes responses (RFC 9112): a printer's IPP, a
//! scanner's eSCL, and a network adapter's fake hosts all travel in it.

use crate::find;
use std::collections::VecDeque;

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
        self.headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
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
    Fixed {
        remaining: usize,
    },
    /// A chunked body (RFC 9112 §7.1): the next chunk's size line, its data, the CRLF after
    /// it, or the trailer section after the last chunk.
    ChunkSize,
    ChunkData {
        remaining: usize,
    },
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
/// Longest chunk-size or trailer line taken: a size is a few hex digits, and a line that never
/// ends must not grow the buffer, nor be rescanned on every push.
const MAX_LINE: usize = 8 * 1024;

impl HttpConnection {
    pub fn new(max_body: usize) -> Self {
        HttpConnection {
            buf: VecDeque::new(),
            body: Body::Head,
            request: None,
            max_body,
        }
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

    /// The next line, or none while it is still coming. A line past `MAX_LINE` is an error.
    fn line(&mut self) -> Option<Vec<u8>> {
        let end = self.buf.iter().take(MAX_LINE).position(|&b| b == b'\n')?;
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
        Step::Event(HttpEvent::Request(
            self.request.take().expect("a request is being read"),
        ))
    }

    /// Waiting for the rest of a line, unless it is already longer than any line may be.
    fn more(&mut self) -> Step {
        if self.buf.len() >= MAX_LINE {
            self.malformed()
        } else {
            Step::More
        }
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
                    return if self.buf.len() > MAX_HEAD {
                        self.malformed()
                    } else {
                        Step::More
                    };
                };
                let head: Vec<u8> = self.buf.drain(..end + 4).collect();
                let text = String::from_utf8_lossy(&head[..end]).into_owned();
                let mut lines = text.split("\r\n");
                let mut first = lines.next().unwrap_or("").split(' ');
                let (Some(method), Some(path), Some(version)) =
                    (first.next(), first.next(), first.next())
                else {
                    return self.malformed();
                };
                if !version.starts_with("HTTP/1.") {
                    return self.malformed();
                }
                let headers: Vec<(String, String)> = lines
                    .filter_map(|l| l.split_once(':'))
                    .map(|(n, v)| (n.trim().to_string(), v.trim().to_string()))
                    .collect();
                let req = HttpRequest {
                    method: method.into(),
                    path: path.into(),
                    headers,
                    body: Vec::new(),
                    truncated: false,
                };
                let chunked = req
                    .header("transfer-encoding")
                    .is_some_and(|t| t.to_ascii_lowercase().contains("chunked"));
                // A Content-Length that is not a number, or two that differ, leave the body's end
                // unknown: an error, not an empty body (RFC 9112 §6.3).
                let mut lengths = req
                    .headers
                    .iter()
                    .filter(|(n, _)| n.eq_ignore_ascii_case("content-length"))
                    .map(|(_, v)| v.parse::<usize>().ok());
                let length = match lengths.next() {
                    None => 0,
                    Some(None) => return self.malformed(),
                    Some(Some(first)) => {
                        if !lengths.all(|l| l == Some(first)) {
                            return self.malformed();
                        }
                        first
                    }
                };
                let expect = req
                    .header("expect")
                    .is_some_and(|e| e.eq_ignore_ascii_case("100-continue"));
                self.request = Some(req);
                self.body = if chunked {
                    Body::ChunkSize
                } else {
                    Body::Fixed { remaining: length }
                };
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
                self.body = Body::Fixed {
                    remaining: remaining - n,
                };
                Step::More
            }
            Body::ChunkSize => {
                let Some(line) = self.line() else {
                    return self.more();
                };
                let text = String::from_utf8_lossy(&line);
                let size = text.split(';').next().unwrap_or("").trim();
                let Ok(size) = usize::from_str_radix(size, 16) else {
                    return self.malformed();
                };
                self.body = if size == 0 {
                    Body::Trailer
                } else {
                    Body::ChunkData { remaining: size }
                };
                Step::Again
            }
            Body::ChunkData { remaining } => {
                let n = remaining.min(self.buf.len());
                if n == 0 {
                    return Step::More;
                }
                self.take_body(n);
                self.body = if n == remaining {
                    Body::ChunkEnd
                } else {
                    Body::ChunkData {
                        remaining: remaining - n,
                    }
                };
                Step::Again
            }
            Body::ChunkEnd => {
                let Some(line) = self.line() else {
                    return self.more();
                };
                if !line.is_empty() {
                    return self.malformed();
                }
                self.body = Body::ChunkSize;
                Step::Again
            }
            Body::Trailer => {
                let Some(line) = self.line() else {
                    return self.more();
                };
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

/// A status code's reason phrase (RFC 9110 §15), or "" for one it does not name: the phrase
/// is optional (RFC 9112 §4).
pub fn reason(status: u16) -> &'static str {
    match status {
        100 => "Continue",
        101 => "Switching Protocols",
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        204 => "No Content",
        206 => "Partial Content",
        301 => "Moved Permanently",
        302 => "Found",
        303 => "See Other",
        304 => "Not Modified",
        307 => "Temporary Redirect",
        308 => "Permanent Redirect",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        409 => "Conflict",
        410 => "Gone",
        413 => "Content Too Large",
        415 => "Unsupported Media Type",
        418 => "I'm a teapot",
        422 => "Unprocessable Content",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        511 => "Network Authentication Required",
        _ => "",
    }
}

/// An HTTP/1.1 response with a Content-Length.
pub fn response(status: u16, reason: &str, content_type: &str, body: &[u8]) -> Vec<u8> {
    response_with(status, reason, &[], Some((content_type, body)))
}

/// An HTTP/1.1 response with further headers (a `Location`), and a body of a type or none.
pub fn response_with(
    status: u16,
    reason: &str,
    headers: &[(&str, &str)],
    body: Option<(&str, &[u8])>,
) -> Vec<u8> {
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

    #[test]
    fn http_limits_lines_and_lengths() {
        let mut c = HttpConnection::new(1024);
        c.push(b"POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n");
        let ev = c.push(&vec![b'1'; MAX_LINE]);
        assert!(
            matches!(ev[..], [HttpEvent::Malformed]),
            "a size line that never ends"
        );
        assert!(!c.busy());
        let ev = c.push(b"POST / HTTP/1.1\r\nContent-Length: 3\r\nContent-Length: 4\r\n\r\nabcd");
        assert!(
            matches!(ev[..], [HttpEvent::Malformed]),
            "two lengths that differ"
        );
        let ev = c.push(b"POST / HTTP/1.1\r\nContent-Length: x\r\n\r\n");
        assert!(
            matches!(ev[..], [HttpEvent::Malformed]),
            "a length that is not a number"
        );
    }

    #[test]
    fn http_fixed_and_chunked() {
        let mut c = HttpConnection::new(1024);
        let ev = c.push(b"POST /ipp/print HTTP/1.1\r\nContent-Length: 5\r\nContent-Type: application/ipp\r\n\r\nhel");
        assert!(ev.is_empty());
        let ev = c.push(b"loGET / HTTP/1.1\r\n\r\n");
        assert_eq!(ev.len(), 2);
        let HttpEvent::Request(r) = &ev[0] else {
            panic!()
        };
        assert_eq!(
            (r.method.as_str(), r.path.as_str(), r.body.as_slice()),
            ("POST", "/ipp/print", &b"hello"[..])
        );
        let HttpEvent::Request(r) = &ev[1] else {
            panic!()
        };
        assert_eq!(r.method, "GET");

        let ev = c.push(b"POST /ipp/print HTTP/1.1\r\nTransfer-Encoding: chunked\r\nExpect: 100-continue\r\n\r\n3\r\nabc\r\n2;x=y\r\nde");
        assert_eq!(ev, [HttpEvent::Continue]);
        let ev = c.push(b"\r\n0\r\n\r\n");
        let HttpEvent::Request(r) = &ev[0] else {
            panic!()
        };
        assert_eq!(r.body, b"abcde");
        assert!(!c.busy());
    }

    #[test]
    fn http_keeps_bodies_bounded() {
        let mut c = HttpConnection::new(4);
        let ev = c.push(b"POST / HTTP/1.1\r\nContent-Length: 10\r\n\r\n0123456789");
        let HttpEvent::Request(r) = &ev[0] else {
            panic!()
        };
        assert_eq!((r.body.as_slice(), r.truncated), (&b"0123"[..], true));
        assert_eq!(c.push(b"nonsense\r\n\r\n"), [HttpEvent::Malformed]);
    }
}
