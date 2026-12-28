//! Version 1 desktop JSON Lines routing and process transport.
use std::io::{self, Write};

use lc_pycompat::{JsonOptions, json_dumps};
use lc_service::{ServiceError, ServiceEvent};
use serde::ser::SerializeMap;
use serde::{Deserialize, Serialize, Serializer};
use serde_json::{Map, Value};

mod diagnostics;
pub mod params;
mod request_json;
mod router;
mod transport;
pub mod verification;

pub use router::Router;
pub use transport::{serve, serve_with_meeting_repeats};

#[derive(Clone, PartialEq, Serialize)]
pub struct Request {
    pub id: Value,
    pub method: String,
    pub params: Map<String, Value>,
}

impl Request {
    /// Validate the envelope and keep the request ID as an opaque JSON value.
    pub fn parse(line: &[u8]) -> Result<Self, WireError> {
        let Value::Object(mut fields) =
            request_json::parse(line).map_err(|_| WireError::invalid_request())?
        else {
            return Err(WireError::invalid_request());
        };
        let Some(Value::String(method)) = fields.remove("method") else {
            return Err(WireError::invalid_request());
        };
        let id = fields.remove("id").ok_or_else(WireError::invalid_request)?;
        let params = match fields.remove("params") {
            Some(Value::Object(params)) => params,
            None => Map::new(),
            _ => return Err(WireError::invalid_request()),
        };
        Ok(Self { id, method, params })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireError {
    pub code: String,
    pub message: String,
}

impl WireError {
    pub fn invalid_request() -> Self {
        Self {
            code: "invalid_request".into(),
            message: "无效请求".into(),
        }
    }

    pub fn from_service(error: ServiceError, redact: impl FnOnce(&str) -> String) -> Self {
        Self {
            code: error.code,
            message: redact(&error.message),
        }
    }
}

#[derive(Clone, PartialEq)]
pub struct Response {
    pub id: Value,
    pub outcome: Result<Value, WireError>,
}

impl Response {
    pub fn invalid_request() -> Self {
        Self {
            id: Value::Null,
            outcome: Err(WireError::invalid_request()),
        }
    }

    pub fn encode_line(&self) -> io::Result<String> {
        let mut id = Vec::new();
        self.id
            .serialize(&mut serde_json::Serializer::with_formatter(
                &mut id,
                IdFormatter,
            ))?;
        let id = String::from_utf8(id).map_err(io::Error::other)?;
        let (key, value) = match &self.outcome {
            Ok(value) => ("result", json_dumps(value, wire_options())),
            Err(error) => (
                "error",
                json_dumps(&serde_json::to_value(error)?, wire_options()),
            ),
        };
        let value = value.map_err(io::Error::other)?;
        Ok(format!(
            "{{\"type\": \"response\", \"id\": {id}, \"{key}\": {value}}}\n"
        ))
    }
}

impl Serialize for Response {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut output = serializer.serialize_map(Some(3))?;
        output.serialize_entry("type", "response")?;
        output.serialize_entry("id", &self.id)?;
        match &self.outcome {
            Ok(value) => output.serialize_entry("result", value)?,
            Err(error) => output.serialize_entry("error", error)?,
        }
        output.end()
    }
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename = "event")]
pub struct Event {
    pub seq: i64,
    pub session_id: Option<String>,
    pub name: String,
    pub payload: Value,
}

impl Event {
    pub fn encode_line(&self) -> io::Result<String> {
        let value = serde_json::to_value(self)?;
        let mut line = json_dumps(&value, wire_options()).map_err(io::Error::other)?;
        line.push('\n');
        Ok(line)
    }
}

impl From<ServiceEvent> for Event {
    fn from(event: ServiceEvent) -> Self {
        Self {
            seq: event.sequence,
            session_id: event.session_id,
            name: event.name,
            payload: event.payload,
        }
    }
}

fn wire_options() -> JsonOptions<'static> {
    JsonOptions {
        ensure_ascii: false,
        allow_nan: false,
        ..JsonOptions::default()
    }
}

// Match the wire separators while retaining an ID's arbitrary-precision numbers.
struct IdFormatter;

impl serde_json::ser::Formatter for IdFormatter {
    fn begin_array_value<W: ?Sized + Write>(
        &mut self,
        writer: &mut W,
        first: bool,
    ) -> io::Result<()> {
        if first {
            Ok(())
        } else {
            writer.write_all(b", ")
        }
    }

    fn begin_object_key<W: ?Sized + Write>(
        &mut self,
        writer: &mut W,
        first: bool,
    ) -> io::Result<()> {
        self.begin_array_value(writer, first)
    }

    fn begin_object_value<W: ?Sized + Write>(&mut self, writer: &mut W) -> io::Result<()> {
        writer.write_all(b": ")
    }
}
