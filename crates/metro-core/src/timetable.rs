//! Timetable v0.1: the stdio JSONL protocol between Metro and Addons.
//!
//! This module owns the wire format only: framing, message types, IDs,
//! validation and the 1 MiB limit. The method schemas live in
//! `docs/METRO-API.md`; lifecycle/session code will be added in P3.

use std::collections::BTreeSet;
use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// One message body (without the trailing LF).
pub const MAX_MESSAGE_BYTES: usize = 1024 * 1024;
pub const MAX_ID_BYTES: usize = 64;
pub const MAX_METHOD_BYTES: usize = 128;
pub const PROTOCOL_VERSION: &str = "timetable/0.1";
pub const NOTIFICATION_PROGRESS: &str = "addon.progress";
pub const NOTIFICATION_SHUTDOWN: &str = "addon.shutdown";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sender {
    Metro,
    Addon,
}

impl Sender {
    pub const fn prefix(self) -> &'static str {
        match self {
            Self::Metro => "m-",
            Self::Addon => "a-",
        }
    }

    pub const fn other(self) -> Self {
        match self {
            Self::Metro => Self::Addon,
            Self::Addon => Self::Metro,
        }
    }

    pub fn validate_id(self, id: &str) -> Result<(), TimetableError> {
        validate_id(id)?;
        if !id.starts_with(self.prefix()) {
            return Err(TimetableError::InvalidMessage(format!(
                "request id {id:?} does not use the {} prefix",
                self.prefix()
            )));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorObject {
    pub code: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl ErrorObject {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            data: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Message {
    Request {
        id: String,
        method: String,
        params: Value,
    },
    Response {
        id: String,
        result: Value,
    },
    Error {
        id: String,
        error: ErrorObject,
    },
    Notification {
        method: String,
        params: Value,
    },
}

impl Message {
    pub fn request(id: impl Into<String>, method: impl Into<String>, params: Value) -> Self {
        Self::Request {
            id: id.into(),
            method: method.into(),
            params,
        }
    }

    pub fn response(id: impl Into<String>, result: Value) -> Self {
        Self::Response {
            id: id.into(),
            result,
        }
    }

    pub fn error(id: impl Into<String>, error: ErrorObject) -> Self {
        Self::Error {
            id: id.into(),
            error,
        }
    }

    pub fn notification(method: impl Into<String>, params: Value) -> Self {
        Self::Notification {
            method: method.into(),
            params,
        }
    }

    pub fn id(&self) -> Option<&str> {
        match self {
            Self::Request { id, .. } | Self::Response { id, .. } | Self::Error { id, .. } => {
                Some(id)
            }
            Self::Notification { .. } => None,
        }
    }

    pub fn method(&self) -> Option<&str> {
        match self {
            Self::Request { method, .. } | Self::Notification { method, .. } => Some(method),
            Self::Response { .. } | Self::Error { .. } => None,
        }
    }

    pub fn is_request(&self) -> bool {
        matches!(self, Self::Request { .. })
    }

    pub fn is_response(&self) -> bool {
        matches!(self, Self::Response { .. } | Self::Error { .. })
    }

    pub fn validate(&self) -> Result<(), TimetableError> {
        match self {
            Self::Request { id, method, params } => {
                validate_id(id)?;
                validate_method(method)?;
                ensure_object(params, "params")?;
            }
            Self::Response { id, result } => {
                validate_id(id)?;
                ensure_object(result, "result")?;
            }
            Self::Error { id, error } => {
                validate_id(id)?;
                validate_error(error)?;
            }
            Self::Notification { method, params } => {
                validate_method(method)?;
                ensure_object(params, "params")?;
                validate_notification(method, params)?;
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TimetableError {
    EmptyLine,
    TooLarge,
    Crlf,
    Bom,
    InvalidUtf8,
    InvalidJson(String),
    InvalidMessage(String),
    DuplicateKey(String),
}

impl fmt::Display for TimetableError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyLine => f.write_str("empty Timetable line"),
            Self::TooLarge => write!(
                f,
                "Timetable message is larger than {MAX_MESSAGE_BYTES} bytes"
            ),
            Self::Crlf => f.write_str("Timetable uses LF, not CRLF"),
            Self::Bom => f.write_str("Timetable does not allow a UTF-8 BOM"),
            Self::InvalidUtf8 => f.write_str("Timetable message is not UTF-8"),
            Self::InvalidJson(message) => write!(f, "invalid Timetable JSON: {message}"),
            Self::InvalidMessage(message) => write!(f, "invalid Timetable message: {message}"),
            Self::DuplicateKey(key) => write!(f, "duplicate JSON key: {key}"),
        }
    }
}

impl std::error::Error for TimetableError {}

/// Encode one message as a JSONL frame (including the trailing LF).
pub fn encode_line(message: &Message) -> Result<Vec<u8>, TimetableError> {
    message.validate()?;
    let body = serde_json::to_vec(message)
        .map_err(|error| TimetableError::InvalidJson(error.to_string()))?;
    if body.len() > MAX_MESSAGE_BYTES {
        return Err(TimetableError::TooLarge);
    }
    let mut out = body;
    out.push(b'\n');
    Ok(out)
}

/// Decode one line without its trailing LF. Empty lines are rejected here;
/// the session loop should ignore them before calling this function.
pub fn decode_line(line: &[u8]) -> Result<Message, TimetableError> {
    if line.is_empty() {
        return Err(TimetableError::EmptyLine);
    }
    if line.len() > MAX_MESSAGE_BYTES {
        return Err(TimetableError::TooLarge);
    }
    if line.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return Err(TimetableError::Bom);
    }
    if line.contains(&b'\r') {
        return Err(TimetableError::Crlf);
    }
    if line.contains(&b'\n') {
        return Err(TimetableError::InvalidJson(
            "a Timetable message must be one line".to_owned(),
        ));
    }
    let text = std::str::from_utf8(line).map_err(|_| TimetableError::InvalidUtf8)?;
    reject_duplicate_keys(text)?;
    let message: Message = serde_json::from_str(text)
        .map_err(|error| TimetableError::InvalidJson(error.to_string()))?;
    message.validate()?;
    Ok(message)
}

fn validate_id(id: &str) -> Result<(), TimetableError> {
    if id.len() > MAX_ID_BYTES {
        return Err(TimetableError::InvalidMessage(format!(
            "request id is longer than {MAX_ID_BYTES} bytes"
        )));
    }
    if !id.starts_with("m-") && !id.starts_with("a-") {
        return Err(TimetableError::InvalidMessage(format!(
            "request id {id:?} must use m- or a- prefix"
        )));
    }
    if id.len() == 2 {
        return Err(TimetableError::InvalidMessage(
            "request id has no suffix".to_owned(),
        ));
    }
    if !id
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    {
        return Err(TimetableError::InvalidMessage(format!(
            "request id {id:?} contains invalid characters"
        )));
    }
    Ok(())
}

fn validate_method(method: &str) -> Result<(), TimetableError> {
    if method.is_empty() || method.len() > MAX_METHOD_BYTES {
        return Err(TimetableError::InvalidMessage(format!(
            "invalid method length: {method:?}"
        )));
    }
    if method
        .bytes()
        .any(|byte| byte.is_ascii_control() || byte == b' ')
    {
        return Err(TimetableError::InvalidMessage(format!(
            "invalid method: {method:?}"
        )));
    }
    Ok(())
}

fn ensure_object(value: &Value, field: &str) -> Result<(), TimetableError> {
    if value.is_object() {
        Ok(())
    } else {
        Err(TimetableError::InvalidMessage(format!(
            "{field} must be a JSON object"
        )))
    }
}

fn validate_notification(method: &str, params: &Value) -> Result<(), TimetableError> {
    match method {
        NOTIFICATION_PROGRESS => {
            let object = params.as_object().ok_or_else(|| {
                TimetableError::InvalidMessage("addon.progress params must be an object".to_owned())
            })?;
            let phase = object.get("phase").and_then(Value::as_str).ok_or_else(|| {
                TimetableError::InvalidMessage("addon.progress requires phase".to_owned())
            })?;
            match phase {
                "started" => {
                    if object.len() != 1 {
                        return Err(TimetableError::InvalidMessage(
                            "addon.progress phase started takes only phase".to_owned(),
                        ));
                    }
                }
                "running" => {
                    if let Some(progress) = object.get("progress") {
                        let Some(progress) = progress.as_u64() else {
                            return Err(TimetableError::InvalidMessage(
                                "addon.progress.progress must be an integer".to_owned(),
                            ));
                        };
                        if progress > 100 {
                            return Err(TimetableError::InvalidMessage(
                                "addon.progress.progress must be 0..=100".to_owned(),
                            ));
                        }
                    }
                }
                other => {
                    return Err(TimetableError::InvalidMessage(format!(
                        "unknown addon.progress phase: {other}"
                    )))
                }
            }
            Ok(())
        }
        NOTIFICATION_SHUTDOWN => {
            let object = params.as_object().ok_or_else(|| {
                TimetableError::InvalidMessage("addon.shutdown params must be an object".to_owned())
            })?;
            if !object.is_empty() {
                return Err(TimetableError::InvalidMessage(
                    "addon.shutdown params must be empty".to_owned(),
                ));
            }
            Ok(())
        }
        other => Err(TimetableError::InvalidMessage(format!(
            "unsupported notification: {other}"
        ))),
    }
}

fn validate_error(error: &ErrorObject) -> Result<(), TimetableError> {
    if error.code.is_empty() || error.code.len() > 64 {
        return Err(TimetableError::InvalidMessage(
            "error.code must be 1..64 bytes".to_owned(),
        ));
    }
    if !error
        .code
        .bytes()
        .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_')
    {
        return Err(TimetableError::InvalidMessage(format!(
            "error.code must be UPPER_SNAKE_CASE: {}",
            error.code
        )));
    }
    if error.message.is_empty() {
        return Err(TimetableError::InvalidMessage(
            "error.message must not be empty".to_owned(),
        ));
    }
    if let Some(data) = &error.data {
        ensure_object(data, "error.data")?;
    }
    Ok(())
}

/// Reject duplicate keys at any object depth. `serde_json` keeps the last
/// value for duplicated keys, so a separate structural scan is required.
fn reject_duplicate_keys(text: &str) -> Result<(), TimetableError> {
    let mut scanner = JsonScanner {
        bytes: text.as_bytes(),
        position: 0,
    };
    scanner.skip_whitespace();
    scanner.value()?;
    scanner.skip_whitespace();
    if scanner.position != scanner.bytes.len() {
        return Err(TimetableError::InvalidJson(
            "trailing data after JSON value".to_owned(),
        ));
    }
    Ok(())
}

struct JsonScanner<'a> {
    bytes: &'a [u8],
    position: usize,
}

impl JsonScanner<'_> {
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.position).copied()
    }

    fn bump(&mut self) -> Option<u8> {
        let byte = self.peek()?;
        self.position += 1;
        Some(byte)
    }

    fn skip_whitespace(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n')) {
            self.position += 1;
        }
    }

    fn value(&mut self) -> Result<(), TimetableError> {
        match self.peek() {
            Some(b'{') => self.object(),
            Some(b'[') => self.array(),
            Some(b'"') => {
                self.string()?;
                Ok(())
            }
            Some(b't') => self.literal(b"true"),
            Some(b'f') => self.literal(b"false"),
            Some(b'n') => self.literal(b"null"),
            Some(b'-' | b'0'..=b'9') => self.number(),
            _ => Err(TimetableError::InvalidJson(
                "expected a JSON value".to_owned(),
            )),
        }
    }

    fn object(&mut self) -> Result<(), TimetableError> {
        self.expect(b'{')?;
        self.skip_whitespace();
        if self.peek() == Some(b'}') {
            self.position += 1;
            return Ok(());
        }
        let mut keys = BTreeSet::new();
        loop {
            self.skip_whitespace();
            let start = self.position;
            self.string()?;
            let raw = std::str::from_utf8(&self.bytes[start..self.position])
                .map_err(|_| TimetableError::InvalidJson("object key is not UTF-8".to_owned()))?;
            let key: String = serde_json::from_str(raw)
                .map_err(|error| TimetableError::InvalidJson(error.to_string()))?;
            if !keys.insert(key.clone()) {
                return Err(TimetableError::DuplicateKey(key));
            }
            self.skip_whitespace();
            self.expect(b':')?;
            self.skip_whitespace();
            self.value()?;
            self.skip_whitespace();
            match self.bump() {
                Some(b',') => continue,
                Some(b'}') => break,
                _ => {
                    return Err(TimetableError::InvalidJson(
                        "expected , or } in object".to_owned(),
                    ))
                }
            }
        }
        Ok(())
    }

    fn array(&mut self) -> Result<(), TimetableError> {
        self.expect(b'[')?;
        self.skip_whitespace();
        if self.peek() == Some(b']') {
            self.position += 1;
            return Ok(());
        }
        loop {
            self.skip_whitespace();
            self.value()?;
            self.skip_whitespace();
            match self.bump() {
                Some(b',') => continue,
                Some(b']') => break,
                _ => {
                    return Err(TimetableError::InvalidJson(
                        "expected , or ] in array".to_owned(),
                    ))
                }
            }
        }
        Ok(())
    }

    fn string(&mut self) -> Result<(), TimetableError> {
        self.expect(b'"')?;
        loop {
            match self.bump() {
                Some(b'"') => return Ok(()),
                Some(b'\\') => match self.bump() {
                    Some(b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't') => {}
                    Some(b'u') => {
                        for _ in 0..4 {
                            match self.bump() {
                                Some(byte) if byte.is_ascii_hexdigit() => {}
                                _ => {
                                    return Err(TimetableError::InvalidJson(
                                        "invalid \\u escape".to_owned(),
                                    ))
                                }
                            }
                        }
                    }
                    _ => {
                        return Err(TimetableError::InvalidJson(
                            "invalid string escape".to_owned(),
                        ))
                    }
                },
                Some(byte) if byte < 0x20 => {
                    return Err(TimetableError::InvalidJson(
                        "control character in string".to_owned(),
                    ))
                }
                Some(_) => {}
                None => {
                    return Err(TimetableError::InvalidJson(
                        "unterminated string".to_owned(),
                    ))
                }
            }
        }
    }

    fn number(&mut self) -> Result<(), TimetableError> {
        let start = self.position;
        while matches!(
            self.peek(),
            Some(b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9')
        ) {
            self.position += 1;
        }
        if self.position == start {
            return Err(TimetableError::InvalidJson(
                "invalid JSON number".to_owned(),
            ));
        }
        Ok(())
    }

    fn literal(&mut self, literal: &[u8]) -> Result<(), TimetableError> {
        if self.bytes.get(self.position..self.position + literal.len()) == Some(literal) {
            self.position += literal.len();
            Ok(())
        } else {
            Err(TimetableError::InvalidJson(
                "invalid JSON literal".to_owned(),
            ))
        }
    }

    fn expect(&mut self, expected: u8) -> Result<(), TimetableError> {
        match self.bump() {
            Some(byte) if byte == expected => Ok(()),
            _ => Err(TimetableError::InvalidJson(format!(
                "expected {}",
                expected as char
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn round_trip(message: Message) {
        let line = encode_line(&message).unwrap();
        assert!(line.ends_with(b"\n"));
        let decoded = decode_line(&line[..line.len() - 1]).unwrap();
        assert_eq!(decoded, message);
    }

    #[test]
    fn round_trips_all_message_types() {
        round_trip(Message::request("a-1", "repo.head", json!({})));
        round_trip(Message::response(
            "a-1",
            json!({"head": "b3:x", "line": "central"}),
        ));
        round_trip(Message::error(
            "a-1",
            ErrorObject::new("METHOD_NOT_FOUND", "Unknown method"),
        ));
        round_trip(Message::notification(
            NOTIFICATION_PROGRESS,
            json!({"phase": "started"}),
        ));
    }

    #[test]
    fn rejects_bad_framing() {
        assert!(matches!(decode_line(b""), Err(TimetableError::EmptyLine)));
        assert!(matches!(
            decode_line(b"{\"type\":\"request\"}\r"),
            Err(TimetableError::Crlf)
        ));
        assert!(matches!(
            decode_line(&[0xEF, 0xBB, 0xBF, b'{', b'}']),
            Err(TimetableError::Bom)
        ));
        assert!(matches!(
            decode_line(&[0xff]),
            Err(TimetableError::InvalidUtf8)
        ));
        assert!(matches!(
            decode_line(b"not json"),
            Err(TimetableError::InvalidJson(_))
        ));
        assert!(matches!(
            decode_line(&vec![b' '; MAX_MESSAGE_BYTES + 1]),
            Err(TimetableError::TooLarge)
        ));
    }

    #[test]
    fn rejects_duplicate_keys_at_any_depth() {
        assert!(matches!(
            decode_line(b"{\"type\":\"request\",\"type\":\"request\"}"),
            Err(TimetableError::DuplicateKey(_))
        ));
        assert!(matches!(
            decode_line(
                b"{\"type\":\"request\",\"id\":\"a-1\",\"method\":\"repo.head\",\"params\":{\"x\":1,\"x\":2}}"
            ),
            Err(TimetableError::DuplicateKey(_))
        ));
        // Escaped keys are canonicalised by the JSON parser.
        assert!(matches!(
            decode_line(
                b"{\"type\":\"request\",\"id\":\"a-1\",\"method\":\"repo.head\",\"params\":{\"a\":1,\"\\u0061\":2}}"
            ),
            Err(TimetableError::DuplicateKey(_))
        ));
    }

    #[test]
    fn validates_ids_methods_and_objects() {
        assert!(Sender::Metro.validate_id("m-1").is_ok());
        assert!(Sender::Addon.validate_id("a-1").is_ok());
        assert!(Sender::Metro.validate_id("a-1").is_err());
        assert!(validate_id("x-1").is_err());
        assert!(validate_id("m-").is_err());
        assert!(validate_id(&format!("m-{}", "x".repeat(63))).is_err());

        let bad_params = Message::request("a-1", "repo.head", json!([]));
        assert!(bad_params.validate().is_err());
        let bad_result = Message::response("a-1", json!(1));
        assert!(bad_result.validate().is_err());
        let bad_method = Message::request("a-1", "repo head", json!({}));
        assert!(bad_method.validate().is_err());
        let bad_error = Message::error("a-1", ErrorObject::new("method_not_found", "lowercase"));
        assert!(bad_error.validate().is_err());
        let bad_notification = Message::notification("addon.unknown", json!({}));
        assert!(bad_notification.validate().is_err());
        let bad_data = Message::error(
            "a-1",
            ErrorObject {
                code: "NOT_FOUND".to_owned(),
                message: "missing".to_owned(),
                data: Some(json!([1])),
            },
        );
        assert!(bad_data.validate().is_err());
    }

    #[test]
    fn accepts_known_notifications_only() {
        assert!(
            Message::notification(NOTIFICATION_PROGRESS, json!({"phase": "started"}))
                .validate()
                .is_ok()
        );
        assert!(Message::notification(
            NOTIFICATION_PROGRESS,
            json!({"phase": "running", "progress": 50})
        )
        .validate()
        .is_ok());
        assert!(Message::notification(NOTIFICATION_SHUTDOWN, json!({}))
            .validate()
            .is_ok());

        assert!(
            Message::notification(NOTIFICATION_PROGRESS, json!({"phase": "other"}))
                .validate()
                .is_err()
        );
        assert!(Message::notification(
            NOTIFICATION_PROGRESS,
            json!({"phase": "started", "progress": 50})
        )
        .validate()
        .is_err());
        assert!(Message::notification(
            NOTIFICATION_PROGRESS,
            json!({"phase": "running", "progress": 101})
        )
        .validate()
        .is_err());
        assert!(
            Message::notification(NOTIFICATION_SHUTDOWN, json!({"x": 1}))
                .validate()
                .is_err()
        );
    }
}
