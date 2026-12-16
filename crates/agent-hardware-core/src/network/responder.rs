//! The far side's plain-HTTP responder: one per TCP connection it took. It reads requests as
//! they arrive, answers each from the captive portal ([`super::portal`]) or the agent's routes
//! ([`super::HttpRoute`]), and holds an answer back for its route's delay. Answers go out in
//! the order the requests came, as HTTP/1.1 requires of a connection (RFC 9112 §9.3.2).

use super::{portal, HttpRoute, NetworkState};
use crate::http::{self, HttpConnection, HttpEvent, HttpRequest};
use std::collections::VecDeque;
use std::net::IpAddr;

/// The longest request body kept; the rest is read and dropped. Nothing here looks at bodies.
const MAX_REQUEST_BODY: usize = 64 * 1024;

/// What one request got, for `observed`.
pub struct Served {
    pub method: String,
    pub url: String,
    pub status: u16,
    /// The route that answered, `portal` for the captive portal, or none for a 404 or a
    /// malformed request.
    pub route: Option<String>,
    /// The host pressed the portal page's Accept.
    pub accepted: bool,
}

/// What an answer depends on besides the request.
pub struct Context<'a> {
    pub state: &'a NetworkState,
    /// The captive portal: whether it is open, by the agent or the host, and its URL.
    pub portal: Option<(bool, String)>,
    /// Whether the connection is to one of the far side's own addresses, where the portal is.
    pub to_gateway: bool,
}

/// One connection's responder.
pub struct Responder {
    reader: HttpConnection,
    /// Answers not yet due, in order: when each may go, and its bytes.
    waiting: VecDeque<(u64, Vec<u8>)>,
    /// Bytes due and not yet taken by the connection.
    out: VecDeque<u8>,
    /// Close once everything has gone: the request asked to, or was not HTTP.
    closing: bool,
}

impl Responder {
    pub fn new() -> Responder {
        Responder {
            reader: HttpConnection::new(MAX_REQUEST_BODY),
            waiting: VecDeque::new(),
            out: VecDeque::new(),
            closing: false,
        }
    }

    /// Bytes from the host, at `now` microseconds, to a connection to `dst`:`port`. Returns
    /// what each finished request got.
    pub fn take(
        &mut self,
        ctx: &Context<'_>,
        dst: IpAddr,
        port: u16,
        data: &[u8],
        now: u64,
    ) -> Vec<Served> {
        let mut served = Vec::new();
        for event in self.reader.push(data) {
            // Nothing after a close is answered.
            if self.closing {
                break;
            }
            match event {
                HttpEvent::Continue => self.queue(now, b"HTTP/1.1 100 Continue\r\n\r\n".to_vec()),
                HttpEvent::Request(req) => {
                    let (answer, delay_ms, s) = answer(ctx, dst, port, &req);
                    let close = wants_close(&req);
                    self.queue(now + delay_ms as u64 * 1000, answer);
                    self.closing |= close;
                    served.push(s);
                }
                HttpEvent::Malformed => {
                    let body = b"not an HTTP/1.1 request\n";
                    self.queue(
                        now,
                        response(400, &[], "text/plain; charset=utf-8", body, false, true),
                    );
                    self.closing = true;
                    served.push(Served {
                        method: "?".into(),
                        url: format!("http://{}", host_port(dst, port)),
                        status: 400,
                        route: None,
                        accepted: false,
                    });
                }
            }
        }
        served
    }

    /// An answer goes after those before it, so a later one with no delay waits for an earlier
    /// delayed one.
    fn queue(&mut self, due: u64, bytes: Vec<u8>) {
        let due = self.waiting.back().map_or(due, |(last, _)| due.max(*last));
        self.waiting.push_back((due, bytes));
    }

    /// The bytes due by `now`, at most `max`.
    pub fn due(&mut self, now: u64, max: usize) -> Vec<u8> {
        while self.waiting.front().is_some_and(|(at, _)| *at <= now) {
            let (_, bytes) = self.waiting.pop_front().expect("a front just seen");
            self.out.extend(bytes);
        }
        let n = max.min(self.out.len());
        self.out.drain(..n).collect()
    }

    /// Give back bytes the connection could not take.
    pub fn unsend(&mut self, bytes: &[u8]) {
        for b in bytes.iter().rev() {
            self.out.push_front(*b);
        }
    }

    /// Whether it has said everything and should close the connection.
    pub fn finished(&self) -> bool {
        self.closing && self.waiting.is_empty() && self.out.is_empty()
    }

    /// Whether an answer is still to come.
    pub fn pending(&self) -> bool {
        !self.waiting.is_empty() || !self.out.is_empty()
    }
}

/// HTTP/1.0 closes after each answer unless asked not to; HTTP/1.1 only when asked.
fn wants_close(req: &HttpRequest) -> bool {
    let connection = req
        .header("connection")
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    connection.split(',').any(|t| t.trim() == "close")
}

fn host_port(ip: IpAddr, port: u16) -> String {
    let host = match ip {
        IpAddr::V4(a) => a.to_string(),
        IpAddr::V6(a) => format!("[{a}]"),
    };
    if port == 80 {
        host
    } else {
        format!("{host}:{port}")
    }
}

/// Which routes listen on `dst`:`port`: those whose host is that address, or a fake host that
/// has it.
pub fn routes_at(state: &NetworkState, dst: IpAddr, port: u16) -> impl Iterator<Item = &HttpRoute> {
    state.http.iter().filter(move |r| {
        r.port == port
            && match r.host.parse::<IpAddr>() {
                Ok(ip) => ip == dst,
                Err(_) => state.hosts.get(&r.host).is_some_and(|a| a.contains(&dst)),
            }
    })
}

/// The answer to one request, its delay, and what to log. A network with a captive portal
/// answers a connectivity check itself, and its own address serves the portal; while closed,
/// it redirects everything else to the portal. Otherwise a route answers: one whose host is
/// the name the request asked for (its Host header, with or without the network's domain)
/// wins over one that only shares the address; then an exact path over a prefix, and a longer
/// prefix over a shorter one. With none, 404.
fn answer(ctx: &Context<'_>, dst: IpAddr, port: u16, req: &HttpRequest) -> (Vec<u8>, u32, Served) {
    let state = ctx.state;
    // The request target is a path, or an absolute URL when sent to a proxy (RFC 9112 §3.2.2).
    let target = req
        .path
        .strip_prefix("http://")
        .map_or(req.path.as_str(), |rest| {
            rest.find('/').map_or("/", |i| &rest[i..])
        });
    let path = target.split(['?', '#']).next().unwrap_or("/");
    let full = req.header("host").map(|h| {
        let h = h.trim().trim_end_matches('.').to_ascii_lowercase();
        match h.strip_prefix('[') {
            Some(v6) => v6.split(']').next().unwrap_or("").to_string(),
            None => h
                .rsplit_once(':')
                .filter(|(_, p)| p.bytes().all(|b| b.is_ascii_digit()))
                .map_or(h.clone(), |(n, _)| n.to_string()),
        }
    });
    let asked = full.as_ref().map(|h| {
        h.strip_suffix(&format!(".{}", state.domain))
            .map(String::from)
            .unwrap_or(h.clone())
    });
    let url = format!(
        "http://{}{target}",
        asked.as_deref().map_or_else(
            || host_port(dst, port),
            |h| if port == 80 {
                h.to_string()
            } else {
                format!("{h}:{port}")
            }
        )
    );
    let head = req.method.eq_ignore_ascii_case("HEAD");
    let served = |status: u16, route: Option<&str>, accepted: bool| Served {
        method: req.method.clone(),
        url: url.clone(),
        status,
        route: route.map(String::from),
        accepted,
    };
    if let Some((open, portal_url)) = &ctx.portal {
        let check = full.as_deref().filter(|h| portal::is_check(h));
        if let Some(host) = check {
            if *open {
                let (status, bytes) = portal::check(host, path, head).expect("a check's host");
                return (bytes, 0, served(status, Some("portal"), false));
            }
            return (
                portal::redirect(portal_url, head),
                0,
                served(302, Some("portal"), false),
            );
        }
        if ctx.to_gateway && port == 80 {
            let (status, bytes, accepted) =
                portal::serve(*open, &req.method, path, portal_url, head);
            return (bytes, 0, served(status, Some("portal"), accepted));
        }
        if !open {
            return (
                portal::redirect(portal_url, head),
                0,
                served(302, Some("portal"), false),
            );
        }
    }
    let best = routes_at(state, dst, port)
        .filter(|r| r.matches(path))
        .max_by_key(|r| {
            (
                asked.as_deref() == Some(r.host.as_str()),
                !r.path.ends_with('*'),
                r.path.len(),
            )
        });
    let Some(route) = best else {
        let body = format!("no route for {path} on this host\n");
        let s = served(404, None, false);
        return (
            response(
                404,
                &[],
                "text/plain; charset=utf-8",
                body.as_bytes(),
                head,
                false,
            ),
            0,
            s,
        );
    };
    let headers: Vec<(&str, &str)> = route
        .headers
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let bytes = response(
        route.status,
        &headers,
        &route.content_type,
        &route.body,
        head,
        wants_close(req),
    );
    let s = served(route.status, Some(&route.url()), false);
    (bytes, route.delay_ms, s)
}

/// An HTTP/1.1 response. 1xx, 204 and 304 carry no body and no Content-Length (RFC 9110
/// §8.6, §15.3.5, §15.4.5); a HEAD request gets the headers a GET would, without the body.
pub fn response(
    status: u16,
    headers: &[(&str, &str)],
    content_type: &str,
    body: &[u8],
    head: bool,
    close: bool,
) -> Vec<u8> {
    let mut r = format!(
        "HTTP/1.1 {status} {}\r\nServer: agent-hardware\r\n",
        http::reason(status)
    );
    for (name, value) in headers {
        r.push_str(&format!("{name}: {value}\r\n"));
    }
    let bodiless = status < 200 || status == 204 || status == 304;
    if !bodiless {
        r.push_str(&format!(
            "Content-Type: {content_type}\r\nContent-Length: {}\r\n",
            body.len()
        ));
    }
    if close {
        r.push_str("Connection: close\r\n");
    }
    r.push_str("\r\n");
    let mut r = r.into_bytes();
    if !bodiless && !head {
        r.extend_from_slice(body);
    }
    r
}
