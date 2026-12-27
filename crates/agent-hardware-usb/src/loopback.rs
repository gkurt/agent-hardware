//! An HTTP server on a localhost port, for the devices that are network ones: a printer's IPP,
//! a scanner's eSCL, a 3D printer's print server. It listens on 127.0.0.1 only, on a port the
//! OS picks, so nothing off this computer reaches it. A thread accepts, and each connection has
//! one of its own.

use agent_hardware_core::http::{self, HttpConnection, HttpEvent, HttpRequest};
use agent_hardware_core::{Error, Result};
use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// What answers a request, with a whole HTTP response.
pub type Answer = dyn Fn(HttpRequest) -> Vec<u8> + Send + Sync;

/// The server, from [`LoopbackServer::start`] until it is stopped or dropped.
pub struct LoopbackServer {
    port: u16,
    stop: Arc<AtomicBool>,
    /// Every open connection, so stopping can close them.
    open: Arc<Mutex<Vec<TcpStream>>>,
    connections: Arc<AtomicU64>,
}

impl LoopbackServer {
    /// Serve `answer` on threads named after `name`. Of each request's body `max_body` bytes
    /// are kept; a longer one is answered as truncated.
    pub fn start(name: &str, max_body: usize, answer: Arc<Answer>) -> Result<LoopbackServer> {
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .map_err(|e| Error::from_io("listening on a localhost port", &e))?;
        let port = listener
            .local_addr()
            .map_err(|e| Error::from_io("reading the port", &e))?
            .port();
        let server = LoopbackServer {
            port,
            stop: Arc::new(AtomicBool::new(false)),
            open: Arc::default(),
            connections: Arc::default(),
        };
        let (stop, open, connections) = (
            server.stop.clone(),
            server.open.clone(),
            server.connections.clone(),
        );
        let client = format!("{name} client");
        std::thread::Builder::new()
            .name(name.to_string())
            .spawn(move || {
                for stream in listener.incoming() {
                    if stop.load(Ordering::Acquire) {
                        return;
                    }
                    let Ok(stream) = stream else { continue };
                    connections.fetch_add(1, Ordering::Relaxed);
                    if let Ok(clone) = stream.try_clone() {
                        let mut open = open.lock().unwrap_or_else(|e| e.into_inner());
                        open.retain(|s| s.peer_addr().is_ok());
                        open.push(clone);
                    }
                    let answer = answer.clone();
                    let _ = std::thread::Builder::new()
                        .name(client.clone())
                        .spawn(move || serve(stream, max_body, answer.as_ref()));
                }
            })
            .map_err(|e| Error::from_io("starting the server thread", &e))?;
        Ok(server)
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// Connections made since it started.
    pub fn connections(&self) -> u64 {
        self.connections.load(Ordering::Relaxed)
    }

    /// Close the port and every connection.
    pub fn stop(&self) {
        if self.stop.swap(true, Ordering::AcqRel) {
            return;
        }
        // Wake the accept loop to see `stop`.
        let _ = TcpStream::connect(("127.0.0.1", self.port));
        for stream in self
            .open
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain(..)
        {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }
}

impl Drop for LoopbackServer {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Answer one client's requests until it closes, asks to close, or sends what is not HTTP.
fn serve(mut stream: TcpStream, max_body: usize, answer: &Answer) {
    let mut connection = HttpConnection::new(max_body);
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = match stream.read(&mut buf) {
            Ok(0) | Err(_) => return,
            Ok(n) => n,
        };
        for event in connection.push(&buf[..n]) {
            let (reply, close) = match event {
                HttpEvent::Continue => (b"HTTP/1.1 100 Continue\r\n\r\n".to_vec(), false),
                HttpEvent::Request(req) => {
                    let close = req
                        .header("connection")
                        .is_some_and(|c| c.eq_ignore_ascii_case("close"));
                    (answer(req), close)
                }
                HttpEvent::Malformed => (
                    http::response(400, "Bad Request", "text/plain", b"malformed request\n"),
                    true,
                ),
            };
            if stream.write_all(&reply).is_err() || close {
                let _ = stream.shutdown(Shutdown::Both);
                return;
            }
        }
    }
}
