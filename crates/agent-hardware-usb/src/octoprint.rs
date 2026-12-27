//! A 3D printer on the network: core's printer behind a print server on a localhost port that
//! speaks OctoPrint's REST API (docs.octoprint.org/en/main/api), the one slicers offer as a
//! "physical printer" or "print host" and send their G-code to.
//!
//! It has the parts slicers and scripts use: the version, files, the job, the printer's
//! temperatures and commands, the connection and the printer profile. There is no web
//! interface and no push updates (`/sockjs`).
//!
//! As OctoPrint does, it wants an API key with every request. That is also what keeps a web
//! page open in this computer's browser from printing: it can reach a localhost port, but does
//! not know the key.

use crate::loopback::LoopbackServer;
use crate::printer3d::SharedMachine;
use agent_hardware_core::http::{reason, response, response_with, HttpRequest};
use agent_hardware_core::{
    find, Backend, BackendStatus, Device, DeviceKind, Error, ErrorCode, InputEvent, Machine,
    PlugSpec, Print3d, PrintSource, Printer3d, Result, State, Via, MAX_GCODE,
};
use serde_json::{json, Value};
use std::sync::Arc;

/// The OctoPrint release whose API this follows, which clients compare.
const COMPATIBLE: &str = "1.10.0";
/// The file types it takes, as OctoPrint does without plugins.
const EXTENSIONS: &[&str] = &["gcode", "gco", "g"];

/// The 3D printer as a print server, on every OS.
pub struct PrintServerBackend;

impl Backend for PrintServerBackend {
    fn via(&self) -> Via {
        Via::Network
    }

    fn kinds(&self) -> &'static [DeviceKind] {
        &[DeviceKind::Printer3d]
    }

    fn status(&self) -> BackendStatus {
        BackendStatus {
            via: Via::Network,
            available: true,
            kinds: self.kinds().to_vec(),
            reason: None,
            fix: None,
        }
    }

    fn plug(&self, spec: &PlugSpec) -> Result<Box<dyn Device>> {
        if spec.kind != DeviceKind::Printer3d {
            return Err(Error::new(
                ErrorCode::Unsupported,
                format!("a print server cannot be a {}", spec.kind.name()),
            ));
        }
        let printer = SharedMachine::new(&spec.name, &spec.serial);
        printer.run(|step| {
            step(None);
            true
        })?;
        let api = Api {
            printer: printer.clone(),
            key: printer.lock().uuid().replace('-', "").to_uppercase(),
        };
        let key = api.key.clone();
        // The body is the file and a few short form fields.
        let server = LoopbackServer::start(
            &format!("printer3d {}", spec.id),
            MAX_GCODE + 64 * 1024,
            Arc::new(move |req| api.answer(&req)),
        )?;
        Ok(Box::new(PrintServer {
            name: spec.name.clone(),
            printer,
            key,
            server,
        }))
    }
}

struct PrintServer {
    name: String,
    printer: Arc<SharedMachine>,
    key: String,
    server: LoopbackServer,
}

impl Device for PrintServer {
    fn send(&self, _event: &InputEvent, _state: &State) -> Result<()> {
        Err(Error::new(
            ErrorCode::WrongKind,
            "a 3D printer takes no input events",
        ))
    }

    fn details(&self) -> Value {
        let port = self.server.port();
        json!({
            "name": self.name,
            "port": port,
            "url": format!("http://127.0.0.1:{port}"),
            "host_type": "OctoPrint",
            "api_key": self.key,
        })
    }

    fn observed(&self) -> Value {
        let mut v = self.printer.lock().view();
        v["connections"] = json!(self.server.connections());
        v
    }

    fn printer3d(&self) -> Option<&dyn Printer3d> {
        Some(self.printer.as_ref())
    }

    fn report(&self, state: &State) -> Result<()> {
        self.printer.report(state)
    }

    fn unplug(&self) -> Result<()> {
        self.server.stop();
        self.printer.stop();
        Ok(())
    }
}

/// The API, over the printer.
struct Api {
    printer: Arc<SharedMachine>,
    key: String,
}

/// A response's status, and its JSON body unless it has none.
type Reply = (u16, Option<Value>);

fn ok(body: Value) -> Reply {
    (200, Some(body))
}

fn error(status: u16, why: impl Into<String>) -> Reply {
    (status, Some(json!({ "error": why.into() })))
}

const DONE: Reply = (204, None);

impl Api {
    fn answer(&self, req: &HttpRequest) -> Vec<u8> {
        let (path, query) = req.path.split_once('?').unwrap_or((&req.path, ""));
        let parts: Vec<String> = path
            .split('/')
            .filter(|p| !p.is_empty())
            .map(percent_decoded)
            .collect();
        let parts: Vec<&str> = parts.iter().map(String::as_str).collect();
        if parts.is_empty() {
            let about = format!(
                "{}: a virtual 3D printer. It speaks OctoPrint's REST API and has no web interface.\n",
                self.printer.lock().name()
            );
            return response(200, "OK", "text/plain; charset=utf-8", about.as_bytes());
        }
        if !self.allowed(req, query) {
            return reply(error(
                403,
                "You don't have the permission to access the requested resource: give the API key, in X-Api-Key",
            ));
        }
        if let ("GET", ["downloads", "files", _, name @ ..]) = (req.method.as_str(), &parts[..]) {
            return match self.printer.lock().files().get(&name.join("/")) {
                Some(data) => response(200, "OK", "text/x-gcode", data),
                None => reply(error(404, "no such file")),
            };
        }
        reply(self.route(req, &parts))
    }

    /// The key in `X-Api-Key`, as a bearer token, or as `apikey` in the query, as OctoPrint
    /// takes it.
    fn allowed(&self, req: &HttpRequest, query: &str) -> bool {
        let bearer = req
            .header("authorization")
            .and_then(|a| a.strip_prefix("Bearer "));
        let asked = query
            .split('&')
            .find_map(|q| q.strip_prefix("apikey="))
            .map(percent_decoded);
        let given = [req.header("x-api-key"), bearer, asked.as_deref()];
        given
            .iter()
            .flatten()
            .any(|k| k.trim().eq_ignore_ascii_case(&self.key))
    }

    fn route(&self, req: &HttpRequest, parts: &[&str]) -> Reply {
        let mut m = self.printer.lock();
        match (req.method.as_str(), parts) {
            ("GET", ["api", "version"]) => ok(json!({
                "api": "0.1",
                "server": COMPATIBLE,
                // Slicers take a host whose text starts with OctoPrint.
                "text": format!("OctoPrint-compatible (agent-hardware {})", env!("CARGO_PKG_VERSION")),
            })),
            ("GET", ["api", "server"]) => ok(json!({ "version": COMPATIBLE, "safemode": null })),
            ("GET", ["api", "currentuser"]) | ("POST", ["api", "login"]) => ok(json!({
                "name": "agent-hardware", "active": true, "admin": true, "user": true,
                "groups": ["admins"], "permissions": [],
            })),
            ("GET", ["api", "settings"]) => ok(json!({
                "feature": { "sdSupport": false, "temperatureGraph": true },
                "webcam": { "webcamEnabled": false },
            })),
            ("GET", ["api", "connection"]) => ok(json!({
                "current": { "state": status(&m).0, "port": "VIRTUAL", "baudrate": 115_200, "printerProfile": "_default" },
                "options": {
                    "ports": ["VIRTUAL"], "baudrates": [115_200],
                    "printerProfiles": [{ "id": "_default", "name": m.name() }],
                    "portPreference": "VIRTUAL", "baudratePreference": 115_200,
                    "printerProfilePreference": "_default", "autoconnect": true,
                },
            })),
            // The printer is always connected; `printer3d offline` is what takes it away.
            ("POST", ["api", "connection"]) => DONE,
            ("GET", ["api", "printerprofiles"]) => {
                ok(json!({ "profiles": { "_default": profile(&m) } }))
            }
            ("GET", ["api", "printerprofiles", "_default"]) => ok(profile(&m)),
            ("GET", ["api", "files"] | ["api", "files", "local"]) => ok(json!({
                "files": m.files().iter().map(|(n, d)| file(req, n, d.len())).collect::<Vec<_>>(),
                "free": MAX_GCODE,
            })),
            ("GET", ["api", "files", "local", name @ ..]) => {
                let name = name.join("/");
                match m.files().get(&name) {
                    Some(d) => ok(file(req, &name, d.len())),
                    None => error(404, "no such file"),
                }
            }
            ("POST", ["api", "files", "local"]) => upload(&mut m, req),
            ("POST", ["api", "files", "sdcard"]) => {
                error(409, "the printer keeps its files in local")
            }
            ("POST", ["api", "files", "local", name @ ..]) => command(req, |c, body| match c {
                "select" => {
                    if let Err(e) = m.select(&name.join("/")) {
                        return error(409, e.message);
                    }
                    if body["print"] == true {
                        return started(m.start());
                    }
                    DONE
                }
                _ => error(400, format!("unknown command {c}")),
            }),
            ("DELETE", ["api", "files", "local", name @ ..]) => match m.remove(&name.join("/")) {
                Ok(true) => DONE,
                Ok(false) => error(404, "no such file"),
                Err(e) => error(409, e.message),
            },
            ("GET", ["api", "job"]) => ok(job(req, &m)),
            ("POST", ["api", "job"]) => command(req, |c, body| control(&mut m, c, body)),
            ("GET" | "POST", ["api", "printer", ..]) if !m.operational() => {
                error(409, "Printer is not operational")
            }
            ("GET", ["api", "printer"]) => {
                let (text, flags) = status(&m);
                ok(json!({
                    "temperature": temperatures(&m),
                    "sd": { "ready": false },
                    "state": { "text": text, "error": "", "flags": flags },
                }))
            }
            ("GET", ["api", "printer", "tool"]) => {
                ok(json!({ "tool0": temperatures(&m)["tool0"] }))
            }
            ("GET", ["api", "printer", "bed"]) => ok(json!({ "bed": temperatures(&m)["bed"] })),
            ("POST", ["api", "printer", "tool"]) => command(req, |c, body| match c {
                "target" => match body["targets"]["tool0"].as_f64() {
                    Some(t) => {
                        m.heat(Some(t), None);
                        DONE
                    }
                    None => error(400, "targets needs a tool0, in degrees Celsius"),
                },
                "select" => DONE,
                "extrude" => match body["amount"].as_f64() {
                    Some(mm) if m.status() != "printing" => {
                        for line in ["M83", &format!("G1 E{mm} F300"), "M82"] {
                            m.command(line);
                        }
                        DONE
                    }
                    Some(_) => error(409, "Printer is printing"),
                    None => error(400, "extrude needs an amount, in mm"),
                },
                _ => error(400, format!("unknown command {c}")),
            }),
            ("POST", ["api", "printer", "bed"]) => {
                command(req, |c, body| match (c, body["target"].as_f64()) {
                    ("target", Some(t)) => {
                        m.heat(None, Some(t));
                        DONE
                    }
                    ("target", None) => error(400, "target needs a target, in degrees Celsius"),
                    _ => error(400, format!("unknown command {c}")),
                })
            }
            ("POST", ["api", "printer", "printhead"]) => command(req, |c, body| {
                if m.status() == "printing" {
                    return error(409, "Printer is printing");
                }
                let axes = ["x", "y", "z"];
                match c {
                    "home" => {
                        let named: String = body["axes"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(Value::as_str)
                            .filter(|a| axes.contains(a))
                            .map(|a| format!(" {}", a.to_uppercase()))
                            .collect();
                        m.command(&format!("G28{named}"));
                    }
                    "jog" => {
                        let to: String = axes
                            .iter()
                            .filter_map(|a| {
                                Some(format!(" {}{}", a.to_uppercase(), body[*a].as_f64()?))
                            })
                            .collect();
                        let absolute = body["absolute"] == true;
                        m.command(if absolute { "G90" } else { "G91" });
                        m.command(&format!(
                            "G1{to} F{}",
                            body["speed"].as_f64().unwrap_or(6000.0)
                        ));
                        m.command("G90");
                    }
                    "feedrate" => {
                        let factor = body["factor"].as_f64().unwrap_or(100.0);
                        // OctoPrint takes 100 or 1.0 for the same.
                        let percent = if body["factor"].is_i64() {
                            factor
                        } else {
                            factor * 100.0
                        };
                        m.command(&format!("M220 S{percent}"));
                    }
                    _ => return error(400, format!("unknown command {c}")),
                }
                DONE
            }),
            ("POST", ["api", "printer", "command"]) => {
                let Ok(body) = serde_json::from_slice::<Value>(&req.body) else {
                    return error(400, "Malformed JSON body in request");
                };
                let one = body["command"].as_str().into_iter();
                let many = body["commands"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str);
                let lines: Vec<&str> = one.chain(many).collect();
                if lines.is_empty() {
                    return error(400, "command or commands is missing");
                }
                for line in lines.iter().flat_map(|l| l.lines()) {
                    m.command(line);
                }
                DONE
            }
            (_, ["api", ..]) => error(404, "agent-hardware's print server has no such endpoint"),
            _ => error(404, "not found"),
        }
    }
}

fn reply((status, body): Reply) -> Vec<u8> {
    match body {
        Some(b) => response(
            status,
            reason(status),
            "application/json",
            b.to_string().as_bytes(),
        ),
        None => response_with(status, reason(status), &[], None),
    }
}

/// Run the JSON body's `command`.
fn command(req: &HttpRequest, run: impl FnOnce(&str, &Value) -> Reply) -> Reply {
    let Ok(body) = serde_json::from_slice::<Value>(&req.body) else {
        return error(400, "Malformed JSON body in request");
    };
    match body["command"].as_str() {
        Some(c) => run(c, &body),
        None => error(400, "command is missing"),
    }
}

fn started(result: Result<()>) -> Reply {
    match result {
        Ok(()) => DONE,
        Err(e) => error(409, e.message),
    }
}

/// `POST /api/job`.
fn control(m: &mut Machine, command: &str, body: &Value) -> Reply {
    let printing = m.file_position().is_some();
    let paused = m.status() == "paused";
    match command {
        "start" if printing => error(409, "a print is in progress"),
        "start" => started(m.start()),
        "restart" if printing && paused => {
            m.cancel();
            started(m.start())
        }
        "restart" => error(409, "Print job is not paused"),
        "pause" | "cancel" if !printing => error(409, "Print job is not active"),
        "pause" => {
            let pause = match body["action"].as_str() {
                Some("pause") => true,
                Some("resume") => false,
                None | Some("toggle") => !paused,
                Some(a) => return error(400, format!("unknown action {a}")),
            };
            m.pause(pause);
            DONE
        }
        "cancel" => {
            m.cancel();
            DONE
        }
        _ => error(400, format!("unknown command {command}")),
    }
}

/// `POST /api/files/local`: a multipart form with the file, and whether to select or print it.
fn upload(m: &mut Machine, req: &HttpRequest) -> Reply {
    if req.truncated {
        return error(413, format!("a file is at most {} MiB", MAX_GCODE >> 20));
    }
    let Some(form) = req.header("content-type").and_then(|t| form(t, &req.body)) else {
        return error(400, "the body is not a multipart/form-data form");
    };
    let field = |name: &str| {
        form.iter()
            .find(|p| p.name == name && p.file.is_none())
            .map(|p| String::from_utf8_lossy(p.data).trim().to_string())
    };
    let Some((part, given)) = form
        .iter()
        .find(|p| p.name == "file")
        .and_then(|p| Some((p, p.file.as_deref()?)))
    else {
        return error(400, "No file to upload and no folder to create");
    };
    let folder = field("path").unwrap_or_default();
    let Some(name) = file_name(&folder, given) else {
        return error(400, format!("{given:?} is not a file name"));
    };
    // Prusa's binary G-code, by its magic number (libbgcode's file header): a printer that reads
    // text would find no command in it and be done at once. Slicers may name it .gcode too.
    if part.data.starts_with(b"GCDE") {
        return error(
            415,
            format!("Could not upload {name}, invalid type: it is binary G-code, and this printer takes text. Turn off \"Supports binary G-code\" in the slicer's printer settings"),
        );
    }
    let kind = name.rsplit_once('.').map_or("", |(_, e)| e);
    if !EXTENSIONS.iter().any(|e| e.eq_ignore_ascii_case(kind)) {
        return error(
            415,
            format!(
                "Could not upload {name}, invalid type: a printer takes sliced G-code (.{})",
                EXTENSIONS.join(", .")
            ),
        );
    }
    let yes = |name: &str| field(name).is_some_and(|v| v.eq_ignore_ascii_case("true"));
    let print = yes("print");
    let size = part.data.len();
    if let Err(e) = m.store(&name, part.data.to_vec()) {
        return error(409, e.message);
    }
    let mut selected = false;
    let mut printing = false;
    if print || yes("select") {
        selected = m.select(&name).is_ok();
        printing = print && selected && m.start().is_ok();
    }
    (
        201,
        Some(json!({
            "files": { "local": file(req, &name, size) },
            "done": true,
            "effectiveSelect": selected,
            "effectivePrint": printing,
        })),
    )
}

/// A file's name in the printer's storage: its folder and its name, each part a plain one.
fn file_name(folder: &str, name: &str) -> Option<String> {
    // Browsers and slicers may send the path it had on their computer.
    let name = name.rsplit(['/', '\\']).next()?;
    let parts: Vec<&str> = folder
        .split('/')
        .filter(|p| !p.is_empty())
        .chain([name])
        .collect();
    let plain = parts.iter().all(|p| {
        !p.trim().is_empty() && !matches!(*p, "." | "..") && !p.chars().any(char::is_control)
    });
    let whole = parts.join("/");
    (plain && whole.len() <= 255).then_some(whole)
}

/// A part of a multipart form.
struct Part<'a> {
    name: String,
    file: Option<String>,
    data: &'a [u8],
}

/// The parts of a `multipart/form-data` body (RFC 7578, RFC 2046 §5.1).
fn form<'a>(content_type: &str, body: &'a [u8]) -> Option<Vec<Part<'a>>> {
    if !content_type
        .to_ascii_lowercase()
        .starts_with("multipart/form-data")
    {
        return None;
    }
    let boundary = parameter(content_type, "boundary")?;
    let delimiter = format!("--{boundary}");
    let next = format!("\r\n{delimiter}");
    let mut rest = &body[find(body, delimiter.as_bytes())? + delimiter.len()..];
    let mut parts = Vec::new();
    while !rest.starts_with(b"--") {
        rest = &rest[find(rest, b"\r\n")? + 2..];
        // Headers end at an empty line, which is at once for a part with none.
        let (head, data) = if let Some(data) = rest.strip_prefix(b"\r\n") {
            (&rest[..0], data)
        } else {
            let end = find(rest, b"\r\n\r\n")?;
            (&rest[..end], &rest[end + 4..])
        };
        let end = find(data, next.as_bytes())?;
        let head = String::from_utf8_lossy(head);
        let disposition = head.lines().find_map(|l| {
            let (name, value) = l.split_once(':')?;
            name.eq_ignore_ascii_case("content-disposition")
                .then(|| value.to_string())
        })?;
        parts.push(Part {
            name: parameter(&disposition, "name")?,
            file: parameter(&disposition, "filename"),
            data: &data[..end],
        });
        rest = &data[end + next.len()..];
    }
    Some(parts)
}

/// A header's `; name=value` or `; name="value"`, with a quoted value's escapes undone.
fn parameter(header: &str, name: &str) -> Option<String> {
    let mut rest = header;
    while let Some(at) = rest.find(';') {
        rest = rest[at + 1..].trim_start();
        let (key, value) = rest.split_once('=')?;
        let (value, after) = match value.strip_prefix('"') {
            Some(quoted) => {
                let mut text = String::new();
                let mut chars = quoted.char_indices();
                let mut end = quoted.len();
                while let Some((i, c)) = chars.next() {
                    match c {
                        '"' => {
                            end = i + 1;
                            break;
                        }
                        // Only a quote is escaped: an old Windows client sends a bare path.
                        '\\' if quoted[i + 1..].starts_with('"') => {
                            chars.next();
                            text.push('"');
                        }
                        c => text.push(c),
                    }
                }
                (text, &quoted[end..])
            }
            None => {
                let end = value.find(';').unwrap_or(value.len());
                (value[..end].trim().to_string(), &value[end..])
            }
        };
        if key.trim().eq_ignore_ascii_case(name) {
            return Some(value);
        }
        rest = after;
    }
    None
}

fn percent_decoded(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = (bytes[i] == b'%')
            .then(|| bytes.get(i + 1..i + 3))
            .flatten()
            .and_then(|h| std::str::from_utf8(h).ok())
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        out.push(hex.unwrap_or(bytes[i]));
        i += if hex.is_some() { 3 } else { 1 };
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn file(req: &HttpRequest, name: &str, size: usize) -> Value {
    let host = req.header("host").unwrap_or("127.0.0.1");
    json!({
        "name": name.rsplit('/').next(),
        "display": name.rsplit('/').next(),
        "path": name,
        "type": "machinecode",
        "typePath": ["machinecode", "gcode"],
        "origin": "local",
        "size": size,
        "refs": {
            "resource": format!("http://{host}/api/files/local/{name}"),
            "download": format!("http://{host}/downloads/files/local/{name}"),
        },
    })
}

/// The state as OctoPrint words it, and as flags.
fn status(m: &Machine) -> (String, Value) {
    let status = m.status();
    let text = match status {
        "printing" => "Printing".to_string(),
        "paused" => "Paused".to_string(),
        "idle" => "Operational".to_string(),
        "halted" => format!("Offline after error: {}", m.halted().unwrap_or_default()),
        _ => "Offline".to_string(),
    };
    let up = m.operational();
    let flags = json!({
        "operational": up,
        "printing": status == "printing",
        "paused": status == "paused",
        "pausing": false, "resuming": false, "cancelling": false, "finishing": false,
        "ready": status == "idle",
        "error": status == "halted",
        "closedOrError": !up,
        "sdReady": false,
    });
    (text, flags)
}

fn temperatures(m: &Machine) -> Value {
    let [tool, bed] = m
        .temperatures()
        .map(|[actual, target]| json!({ "actual": actual, "target": target, "offset": 0 }));
    json!({ "tool0": tool, "bed": bed })
}

fn job(req: &HttpRequest, m: &Machine) -> Value {
    let name = m.selected();
    let size = name.and_then(|n| m.files().get(n)).map(|d| d.len());
    let file = match (name, size) {
        (Some(n), Some(size)) => file(req, n, size),
        _ => json!({ "name": null, "path": null, "display": null, "origin": null, "size": null }),
    };
    let print = m
        .print()
        .filter(|p: &Print3d| p.source == PrintSource::File && Some(p.name.as_str()) == name);
    json!({
        "job": {
            "file": file, "estimatedPrintTime": null, "averagePrintTime": null,
            "lastPrintTime": null, "filament": null, "user": "agent-hardware",
        },
        "progress": {
            "completion": print.as_ref().and_then(|p| p.progress).map(|p| p * 100.0),
            "filepos": print.as_ref().map(|p| p.bytes),
            "printTime": print.as_ref().map(|p| p.seconds as u64),
            "printTimeLeft": null, "printTimeLeftOrigin": null,
        },
        "state": status(m).0,
    })
}

fn profile(m: &Machine) -> Value {
    let [width, depth, height] = m.state().volume;
    json!({
        "id": "_default", "name": m.name(), "model": m.name(), "color": "default",
        "default": true, "current": true,
        "volume": { "formFactor": "rectangular", "origin": "lowerleft", "width": width, "depth": depth, "height": height, "custom_box": false },
        "heatedBed": true, "heatedChamber": false,
        "extruder": { "count": 1, "nozzleDiameter": 0.4, "offsets": [[0, 0]], "sharedNozzle": false },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn api() -> Api {
        Api {
            printer: SharedMachine::new("agent-hardware 3D Printer", "AH1"),
            key: "KEY".into(),
        }
    }

    fn request(method: &str, path: &str, content_type: &str, body: &[u8]) -> HttpRequest {
        HttpRequest {
            method: method.into(),
            path: path.into(),
            headers: vec![
                ("X-Api-Key".into(), "KEY".into()),
                ("Content-Type".into(), content_type.into()),
                ("Host".into(), "localhost:1".into()),
            ],
            body: body.to_vec(),
            truncated: false,
        }
    }

    fn read(raw: &[u8]) -> (u16, Value) {
        let text = String::from_utf8_lossy(raw);
        let status = text[9..12].parse().unwrap();
        let body = text.split_once("\r\n\r\n").unwrap().1;
        (status, serde_json::from_str(body).unwrap_or(Value::Null))
    }

    fn send(api: &Api, method: &str, path: &str, body: Value) -> (u16, Value) {
        let body = if body.is_null() {
            String::new()
        } else {
            body.to_string()
        };
        read(&api.answer(&request(method, path, "application/json", body.as_bytes())))
    }

    /// As libcurl, which slicers use, builds a form.
    fn put(api: &Api, name: &str, data: &str, print: bool) -> (u16, Value) {
        let body = format!(
            "--XyZ\r\nContent-Disposition: form-data; name=\"print\"\r\n\r\n{print}\r\n--XyZ\r\nContent-Disposition: form-data; name=\"path\"\r\n\r\n\r\n--XyZ\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{name}\"\r\nContent-Type: application/octet-stream\r\n\r\n{data}\r\n--XyZ--\r\n"
        );
        read(&api.answer(&request(
            "POST",
            "/api/files/local",
            "multipart/form-data; boundary=XyZ",
            body.as_bytes(),
        )))
    }

    #[test]
    fn it_wants_its_key() {
        let api = api();
        let mut req = request("GET", "/api/version", "", b"");
        assert_eq!(read(&api.answer(&req)).0, 200);
        req.headers[0].1 = "wrong".into();
        assert_eq!(read(&api.answer(&req)).0, 403);
        req.headers.remove(0);
        assert_eq!(read(&api.answer(&req)).0, 403);
        req.headers
            .push(("Authorization".into(), "Bearer KEY".into()));
        assert_eq!(read(&api.answer(&req)).0, 200);
        req.headers.pop();
        req.path = "/api/version?apikey=KEY".into();
        assert_eq!(read(&api.answer(&req)).0, 200);
    }

    #[test]
    fn a_slicer_tests_uploads_and_prints() {
        let api = api();
        let (status, version) = send(&api, "GET", "/api/version", Value::Null);
        assert_eq!(status, 200);
        assert!(version["text"].as_str().unwrap().starts_with("OctoPrint"));
        let gcode = "G28\r\nM109 S200\nG1 X10 E1\n";
        let (status, made) = put(&api, "my cube.gcode", gcode, true);
        assert_eq!((status, &made["effectivePrint"]), (201, &json!(true)));
        assert_eq!(made["files"]["local"]["path"], "my cube.gcode");
        assert_eq!(
            api.printer.lock().files()["my cube.gcode"].as_slice(),
            gcode.as_bytes()
        );
        let raw = api.answer(&request(
            "GET",
            "/downloads/files/local/my%20cube.gcode",
            "",
            b"",
        ));
        assert!(raw.ends_with(gcode.as_bytes()));
        api.printer.step(None, 1.0);
        let (_, job) = send(&api, "GET", "/api/job", Value::Null);
        assert_eq!(job["state"], "Printing");
        assert_eq!(job["job"]["file"]["name"], "my cube.gcode");
        let pause = json!({ "command": "pause", "action": "pause" });
        assert_eq!(send(&api, "POST", "/api/job", pause).0, 204);
        assert_eq!(
            send(&api, "GET", "/api/printer", Value::Null).1["state"]["flags"]["paused"],
            true
        );
        assert_eq!(
            send(
                &api,
                "DELETE",
                "/api/files/local/my%20cube.gcode",
                Value::Null
            )
            .0,
            409
        );
        assert_eq!(
            send(&api, "POST", "/api/job", json!({ "command": "cancel" })).0,
            204
        );
        assert_eq!(
            send(&api, "POST", "/api/job", json!({ "command": "cancel" })).0,
            409
        );
        assert_eq!(
            send(
                &api,
                "DELETE",
                "/api/files/local/my%20cube.gcode",
                Value::Null
            )
            .0,
            204
        );
    }

    #[test]
    fn a_model_that_is_not_sliced_is_refused() {
        let (status, why) = put(&api(), "cube.3mf", "PK", true);
        assert_eq!(status, 415);
        assert!(why["error"].as_str().unwrap().contains("sliced G-code"));
        for name in ["cube.bgcode", "cube.gcode"] {
            let (status, why) = put(&api(), name, "GCDE\u{1}", true);
            assert_eq!(status, 415);
            assert!(why["error"].as_str().unwrap().contains("binary G-code"));
        }
    }

    #[test]
    fn heaters_and_commands() {
        let api = api();
        let heat = json!({ "command": "target", "targets": { "tool0": 210 } });
        assert_eq!(send(&api, "POST", "/api/printer/tool", heat).0, 204);
        let bed = json!({ "command": "target", "target": 60 });
        assert_eq!(send(&api, "POST", "/api/printer/bed", bed).0, 204);
        let (_, p) = send(&api, "GET", "/api/printer", Value::Null);
        assert_eq!(p["temperature"]["tool0"]["target"], 210.0);
        assert_eq!(p["temperature"]["bed"]["target"], 60.0);
        let lines = json!({ "commands": ["M117 hello", "M106 S255"] });
        assert_eq!(send(&api, "POST", "/api/printer/command", lines).0, 204);
        api.printer.step(None, 0.1);
        let v = api.printer.lock().view();
        assert_eq!((&v["display"], &v["fan"]), (&json!("hello"), &json!(100.0)));
        assert_eq!(
            read(&api.answer(&request("POST", "/api/job", "", b"{"))).0,
            400
        );
        assert_eq!(send(&api, "GET", "/api/nothing", Value::Null).0, 404);
    }

    #[test]
    fn a_printer_without_power_is_not_operational() {
        let api = api();
        let off = agent_hardware_core::Printer3dState {
            offline: true,
            ..Default::default()
        };
        api.printer.report(&State::Printer3d(off)).unwrap();
        assert_eq!(send(&api, "GET", "/api/printer", Value::Null).0, 409);
        let (status, made) = put(&api, "a.gcode", "G28\n", true);
        assert_eq!((status, &made["effectivePrint"]), (201, &json!(false)));
        assert_eq!(
            send(&api, "GET", "/api/job", Value::Null).1["state"],
            "Offline"
        );
    }

    #[test]
    fn names_and_forms() {
        assert_eq!(file_name("", "C:\\x\\a.gcode").as_deref(), Some("a.gcode"));
        assert_eq!(
            file_name("/parts/", "a.gcode").as_deref(),
            Some("parts/a.gcode")
        );
        for (folder, name) in [("..", "a.gcode"), ("", ".."), ("", ""), ("", "a\n.gcode")] {
            assert_eq!(file_name(folder, name), None);
        }
        let d = "form-data; name=\"file\"; filename=\"a;b=\\\"c\\\".gcode\"";
        assert_eq!(parameter(d, "filename").as_deref(), Some("a;b=\"c\".gcode"));
        assert_eq!(parameter(d, "name").as_deref(), Some("file"));
        assert!(form("multipart/form-data; boundary=b", b"--b\r\nno end").is_none());
        assert!(form("text/plain; boundary=b", b"--b--").is_none());
        assert_eq!(percent_decoded("a%20b%zz%"), "a b%zz%");
    }
}
