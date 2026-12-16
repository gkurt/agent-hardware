use crate::Error;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The one JSON object every command prints, success or failure.
///
/// ```json
/// { "version": "0.1.0", "ok": true, "command": "plug", "data": { ... } }
/// { "version": "0.1.0", "ok": false, "command": "plug",
///   "error": { "code": "BACKEND_UNAVAILABLE", "message": "...", "disposition": { "retry": "safe" }, "fix": "..." } }
/// ```
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Envelope {
    /// The agent-hardware version that produced this envelope.
    pub version: String,
    pub ok: bool,
    pub command: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<Error>,
}

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

impl Envelope {
    pub fn ok(command: &str, data: Value) -> Self {
        Self {
            version: VERSION.into(),
            ok: true,
            command: command.into(),
            data: Some(data),
            error: None,
        }
    }

    pub fn err(command: &str, error: Error) -> Self {
        Self {
            version: VERSION.into(),
            ok: false,
            command: command.into(),
            data: None,
            error: Some(error),
        }
    }

    pub fn from_result(command: &str, result: crate::Result<Value>) -> Self {
        match result {
            Ok(data) => Self::ok(command, data),
            Err(error) => Self::err(command, error),
        }
    }
}
