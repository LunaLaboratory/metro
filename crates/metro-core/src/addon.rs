//! Addon runtime: child process lifecycle and the Timetable session.
//!
//! The wire format lives in [`crate::timetable`]; the method schemas live in
//! `docs/METRO-API.md` and are dispatched by [`crate::addon_api::AddonApi`].
//! This module owns only process handling, framing, pending requests,
//! timeouts and shutdown. Permission checks belong to the caller that builds
//! the handler.
//!
//! The session is transport-agnostic so it can be tested without spawning a
//! process: [`session_loop`] consumes decoded frames from a channel and writes
//! encoded frames to another channel. [`run_child`] wires those channels to a
//! real child process.

use std::collections::BTreeSet;
use std::fmt;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::timetable::{
    decode_line, encode_line, ErrorObject, Message, Sender as Peer, MAX_MESSAGE_BYTES,
};

/// Maximum outstanding requests in one direction (Timetable v0.1 §2.8).
pub const MAX_OUTSTANDING: usize = 64;
/// Maximum queued outbound frames.
pub const MAX_QUEUE: usize = 256;
/// Startup timeout: process spawn until `addon.progress phase:"started"`.
pub const DEFAULT_STARTUP_TIMEOUT: Duration = Duration::from_secs(5);
/// Request timeout: `addon.run` handler completion and normal requests.
pub const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// Shutdown grace period before Metro kills the process.
pub const DEFAULT_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);
/// Bytes of addon stderr retained for diagnostics.
pub const DEFAULT_STDERR_LIMIT: usize = 64 * 1024;

pub const RUN_METHOD: &str = "addon.run";
pub const RUN_ID: &str = "m-1";
pub const PROGRESS_METHOD: &str = "addon.progress";
pub const SHUTDOWN_METHOD: &str = "addon.shutdown";
pub const API_VERSION: u32 = 1;
pub const API_VERSION_V2: u32 = 2;
pub const PROTOCOL_VERSION: &str = "timetable/0.1";

/// A method error returned to the addon. Codes come from MetroAPI v1 §5.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MethodError {
    pub code: &'static str,
    pub message: String,
    pub data: Option<Value>,
}

impl MethodError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }

    pub fn with_data(code: &'static str, message: impl Into<String>, data: Value) -> Self {
        Self {
            code,
            message: message.into(),
            data: Some(data),
        }
    }

    fn into_object(self) -> ErrorObject {
        ErrorObject {
            code: self.code.to_owned(),
            message: self.message,
            data: self.data,
        }
    }
}

impl fmt::Display for MethodError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

/// The read-only method dispatcher used by the session.
///
/// Implemented by [`crate::addon_api::AddonApi`] in production and by test
/// doubles here.
pub trait MethodHandler {
    fn call(&mut self, method: &str, params: &Value) -> Result<Value, MethodError>;
}

#[derive(Clone, Debug)]
pub struct SessionOptions {
    pub args: Vec<String>,
    pub api: u32,
    pub protocol: String,
    pub startup_timeout: Duration,
    pub request_timeout: Duration,
    pub shutdown_timeout: Duration,
}

impl Default for SessionOptions {
    fn default() -> Self {
        Self {
            args: Vec::new(),
            api: API_VERSION,
            protocol: PROTOCOL_VERSION.to_owned(),
            startup_timeout: DEFAULT_STARTUP_TIMEOUT,
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
            shutdown_timeout: DEFAULT_SHUTDOWN_TIMEOUT,
        }
    }
}

#[derive(Debug)]
pub enum AddonError {
    Spawn(io::Error),
    Io(io::Error),
    Protocol(String),
    StartupTimeout,
    RequestTimeout(String),
    Exited(String),
    RunFailed(ErrorObject),
}

impl fmt::Display for AddonError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Spawn(error) => write!(f, "failed to spawn addon: {error}"),
            Self::Io(error) => write!(f, "addon I/O error: {error}"),
            Self::Protocol(message) => write!(f, "addon protocol error: {message}"),
            Self::StartupTimeout => f.write_str(
                "addon did not send addon.progress phase:\"started\" before the startup timeout",
            ),
            Self::RequestTimeout(method) => write!(f, "addon request timed out: {method}"),
            Self::Exited(message) => write!(f, "addon exited before completing: {message}"),
            Self::RunFailed(error) => {
                write!(f, "addon run failed: {}: {}", error.code, error.message)
            }
        }
    }
}

impl std::error::Error for AddonError {}

impl From<io::Error> for AddonError {
    fn from(value: io::Error) -> Self {
        Self::Io(value)
    }
}

/// Result of a successful `addon.run`.
#[derive(Clone, Debug)]
pub struct SessionOutcome {
    pub result: Value,
    pub killed: bool,
}

/// Description of the child process to start.
#[derive(Clone, Debug)]
pub struct AddonCommand {
    program: PathBuf,
    args: Vec<String>,
    cwd: Option<PathBuf>,
    env: Vec<(String, String)>,
}

impl AddonCommand {
    pub fn new(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
            cwd: None,
            env: Vec::new(),
        }
    }

    pub fn arg(mut self, arg: impl Into<String>) -> Self {
        self.args.push(arg.into());
        self
    }

    pub fn args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.args.extend(args.into_iter().map(Into::into));
        self
    }

    pub fn cwd(mut self, cwd: impl Into<PathBuf>) -> Self {
        self.cwd = Some(cwd.into());
        self
    }

    pub fn env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.push((key.into(), value.into()));
        self
    }

    pub fn program(&self) -> &PathBuf {
        &self.program
    }
}

/// A fully finished `metro addon run` invocation.
#[derive(Clone, Debug)]
pub struct AddonOutcome {
    pub result: Value,
    pub killed: bool,
    pub exit_code: Option<i32>,
    pub stderr: String,
}

enum Event {
    Line(Vec<u8>),
    Eof,
    ReadError(io::Error),
    WriteError(io::Error),
}

enum WriteFrame {
    Frame(Vec<u8>),
}

/// Run a child process as an addon and return the `addon.run` result.
pub fn run_child<H: MethodHandler>(
    command: &AddonCommand,
    options: &SessionOptions,
    handler: &mut H,
) -> Result<AddonOutcome, AddonError> {
    let mut builder = Command::new(&command.program);
    builder
        .args(&command.args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env_clear();
    // Windows processes (including Node) need the system root to initialize
    // their RNG; these are OS facts, not the caller's environment.
    for key in ["SystemRoot", "SYSTEMROOT", "WINDIR", "TEMP", "TMP"] {
        if let Some(value) = std::env::var_os(key) {
            builder.env(key, value);
        }
    }
    if let Some(cwd) = &command.cwd {
        builder.current_dir(cwd);
    }
    for (key, value) in &command.env {
        builder.env(key, value);
    }
    let mut child = builder.spawn().map_err(AddonError::Spawn)?;

    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| AddonError::Io(io::Error::other("addon stdin was not piped")))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| AddonError::Io(io::Error::other("addon stdout was not piped")))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| AddonError::Io(io::Error::other("addon stderr was not piped")))?;

    let (event_tx, event_rx) = mpsc::channel();
    let (write_tx, write_rx) = mpsc::sync_channel(MAX_QUEUE);
    let reader_tx = event_tx.clone();
    let reader = thread::spawn(move || read_loop(stdout, reader_tx));
    let writer = thread::spawn(move || write_loop(stdin, write_rx, event_tx));

    let stderr_text = spawn_stderr_reader(stderr, DEFAULT_STDERR_LIMIT);

    let result = session_loop(event_rx, write_tx, handler, options, Some(&mut child));
    let _ = reader.join();
    let _ = writer.join();

    let mut exit_code = match child.try_wait() {
        Ok(Some(status)) => status.code(),
        _ => None,
    };
    if exit_code.is_none() && matches!(&result, Ok(outcome) if !outcome.killed) {
        // The peer may close stdout just before the process is reapable.
        let deadline = Instant::now() + Duration::from_millis(200);
        while exit_code.is_none() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
            if let Ok(Some(status)) = child.try_wait() {
                exit_code = status.code();
            }
        }
    }
    if exit_code.is_none() {
        let _ = child.kill();
        let _ = child.wait();
    }
    let stderr = stderr_text.join().unwrap_or_default();

    match result {
        Ok(outcome) => Ok(AddonOutcome {
            result: outcome.result,
            killed: outcome.killed,
            exit_code,
            stderr,
        }),
        Err(error) => {
            let stderr = stderr.trim();
            if stderr.is_empty() {
                Err(error)
            } else {
                Err(AddonError::Exited(format!("{error}; stderr: {stderr}")))
            }
        }
    }
}

/// Run the Timetable session over channels. `child` is supplied only for the
/// real process path; without it the session exits when the peer closes.
fn session_loop<H: MethodHandler>(
    events: Receiver<Event>,
    writer: SyncSender<WriteFrame>,
    handler: &mut H,
    options: &SessionOptions,
    mut child: Option<&mut Child>,
) -> Result<SessionOutcome, AddonError> {
    send_message(
        &writer,
        &Message::request(
            RUN_ID,
            RUN_METHOD,
            json!({
                "api": options.api,
                "protocol": options.protocol,
                "args": options.args,
            }),
        ),
    )?;

    let mut started = false;
    let mut addon_ids: BTreeSet<String> = BTreeSet::new();
    let mut deadline = Instant::now() + options.startup_timeout;
    let mut run_result: Option<Result<Value, ErrorObject>> = None;

    while run_result.is_none() {
        let now = Instant::now();
        if now >= deadline {
            kill_child(&mut child);
            return Err(if started {
                AddonError::RequestTimeout(RUN_METHOD.to_owned())
            } else {
                AddonError::StartupTimeout
            });
        }
        match events.recv_timeout(deadline.saturating_duration_since(now)) {
            Ok(Event::Line(bytes)) => {
                let message = decode(&bytes)?;
                match message {
                    Message::Notification { method, params } if method == PROGRESS_METHOD => {
                        let phase =
                            params.get("phase").and_then(Value::as_str).ok_or_else(|| {
                                AddonError::Protocol("addon.progress is missing phase".to_owned())
                            })?;
                        match phase {
                            "started" => {
                                if started {
                                    return Err(AddonError::Protocol(
                                        "addon.progress phase:\"started\" was sent twice"
                                            .to_owned(),
                                    ));
                                }
                                started = true;
                                deadline = Instant::now() + options.request_timeout;
                            }
                            "running" => {
                                if !started {
                                    return Err(AddonError::Protocol(
                                        "addon.progress phase:\"running\" before phase:\"started\""
                                            .to_owned(),
                                    ));
                                }
                                // METRO-API v2 §5: heartbeat activity extends the
                                // handler deadline (host apply is capped separately).
                                deadline = Instant::now() + options.request_timeout;
                            }
                            other => {
                                return Err(AddonError::Protocol(format!(
                                    "unsupported addon.progress phase: {other}"
                                )))
                            }
                        }
                    }
                    Message::Notification { method, .. } if method == SHUTDOWN_METHOD => {
                        return Err(AddonError::Protocol(
                            "addon.shutdown is a Metro-to-addon notification".to_owned(),
                        ));
                    }
                    Message::Response { id, result } => {
                        if id != RUN_ID {
                            return Err(AddonError::Protocol(format!(
                                "response for unknown request id {id:?}"
                            )));
                        }
                        if !started {
                            return Err(AddonError::Protocol(
                                "addon.run response arrived before addon.progress phase:\"started\""
                                    .to_owned(),
                            ));
                        }
                        run_result = Some(Ok(result));
                    }
                    Message::Error { id, error } => {
                        if id != RUN_ID {
                            return Err(AddonError::Protocol(format!(
                                "error response for unknown request id {id:?}"
                            )));
                        }
                        if !started {
                            return Err(AddonError::Protocol(
                                "addon.run error arrived before addon.progress phase:\"started\""
                                    .to_owned(),
                            ));
                        }
                        run_result = Some(Err(error));
                    }
                    Message::Request { id, method, params } => {
                        handle_addon_request(
                            &writer,
                            &mut addon_ids,
                            handler,
                            &id,
                            &method,
                            &params,
                            started,
                        )?;
                    }
                    Message::Notification { method, .. } => {
                        return Err(AddonError::Protocol(format!(
                            "unsupported notification: {method}"
                        )))
                    }
                }
            }
            Ok(Event::Eof) => {
                return Err(AddonError::Exited(
                    "stdout closed before addon.run completed".to_owned(),
                ))
            }
            Ok(Event::ReadError(error)) => return Err(AddonError::Io(error)),
            Ok(Event::WriteError(error)) => return Err(AddonError::Io(error)),
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => {
                return Err(AddonError::Exited(
                    "addon session ended before addon.run completed".to_owned(),
                ))
            }
        }
    }

    let result = match run_result.expect("loop exits only after a run result") {
        Ok(result) => result,
        Err(error) => {
            send_shutdown(&writer).ok();
            request_shutdown(&events, &writer, options, &mut child);
            return Err(AddonError::RunFailed(error));
        }
    };

    send_shutdown(&writer)?;
    let killed = request_shutdown(&events, &writer, options, &mut child);
    Ok(SessionOutcome { result, killed })
}

fn send_shutdown(writer: &SyncSender<WriteFrame>) -> Result<(), AddonError> {
    send_message(writer, &Message::notification(SHUTDOWN_METHOD, json!({})))
}

/// Stop accepting new work, answer addon requests with `SHUTTING_DOWN`, and
/// wait for the process (or peer) to exit. Returns true when Metro killed it.
fn request_shutdown(
    events: &Receiver<Event>,
    writer: &SyncSender<WriteFrame>,
    options: &SessionOptions,
    child: &mut Option<&mut Child>,
) -> bool {
    let deadline = Instant::now() + options.shutdown_timeout;
    loop {
        if let Some(child) = child.as_mut() {
            if matches!(child.try_wait(), Ok(Some(_))) {
                return false;
            }
        }
        let now = Instant::now();
        if now >= deadline {
            kill_child(child);
            return true;
        }
        let wait = (deadline - now).min(Duration::from_millis(20));
        match events.recv_timeout(wait) {
            Ok(Event::Line(bytes)) => {
                let Ok(message) = decode(&bytes) else {
                    continue;
                };
                if let Message::Request { id, .. } = message {
                    let _ = send_message(
                        writer,
                        &Message::error(
                            id,
                            MethodError::new("SHUTTING_DOWN", "The addon is shutting down.")
                                .into_object(),
                        ),
                    );
                }
            }
            Ok(Event::Eof) | Err(RecvTimeoutError::Disconnected) => return false,
            Ok(Event::ReadError(_)) | Ok(Event::WriteError(_)) => {
                if child.is_some() {
                    kill_child(child);
                    return true;
                }
                return false;
            }
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
}

fn handle_addon_request<H: MethodHandler>(
    writer: &SyncSender<WriteFrame>,
    addon_ids: &mut BTreeSet<String>,
    handler: &mut H,
    id: &str,
    method: &str,
    params: &Value,
    started: bool,
) -> Result<(), AddonError> {
    Peer::Addon
        .validate_id(id)
        .map_err(|error| AddonError::Protocol(error.to_string()))?;
    if method == RUN_METHOD || method == SHUTDOWN_METHOD {
        return Err(AddonError::Protocol(format!(
            "addon may not send {method} requests"
        )));
    }
    if !addon_ids.insert(id.to_owned()) {
        return Err(AddonError::Protocol(format!(
            "duplicate in-flight addon request id {id:?}"
        )));
    }
    if addon_ids.len() > MAX_OUTSTANDING {
        addon_ids.remove(id);
        send_message(
            writer,
            &Message::error(
                id,
                MethodError::new("RESOURCE_EXHAUSTED", "Too many outstanding requests.")
                    .into_object(),
            ),
        )?;
        return Ok(());
    }
    if !started {
        addon_ids.remove(id);
        send_message(
            writer,
            &Message::error(
                id,
                MethodError::new(
                    "METHOD_NOT_ALLOWED",
                    "addon.run has not started the handler yet.",
                )
                .into_object(),
            ),
        )?;
        return Ok(());
    }

    let response = match handler.call(method, params) {
        Ok(result) => Message::response(id, result),
        Err(error) => Message::error(id, error.into_object()),
    };
    addon_ids.remove(id);
    send_message(writer, &response)
}

fn decode(bytes: &[u8]) -> Result<Message, AddonError> {
    decode_line(bytes).map_err(|error| AddonError::Protocol(error.to_string()))
}

fn send_message(writer: &SyncSender<WriteFrame>, message: &Message) -> Result<(), AddonError> {
    let frame = encode_line(message).map_err(|error| AddonError::Protocol(error.to_string()))?;
    writer
        .try_send(WriteFrame::Frame(frame))
        .map_err(|error| match error {
            mpsc::TrySendError::Full(_) => {
                AddonError::Protocol("addon write queue is full".to_owned())
            }
            mpsc::TrySendError::Disconnected(_) => {
                AddonError::Exited("addon stdin is closed".to_owned())
            }
        })
}

fn kill_child(child: &mut Option<&mut Child>) {
    if let Some(child) = child.as_mut() {
        let _ = child.kill();
        let _ = child.wait();
    }
}

fn read_loop(mut reader: impl Read, events: mpsc::Sender<Event>) {
    let mut buffered = BufReader::new(&mut reader);
    let mut line = Vec::new();
    loop {
        line.clear();
        match buffered.read_until(b'\n', &mut line) {
            Ok(0) => {
                if line.is_empty() {
                    let _ = events.send(Event::Eof);
                } else {
                    let _ = events.send(Event::ReadError(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "unterminated Timetable frame",
                    )));
                }
                return;
            }
            Ok(_) => {
                if line.last() == Some(&b'\n') {
                    line.pop();
                }
                if line.is_empty() {
                    continue;
                }
                if line.len() > MAX_MESSAGE_BYTES {
                    let _ = events.send(Event::ReadError(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "Timetable frame exceeds 1 MiB",
                    )));
                    return;
                }
                if events.send(Event::Line(line.clone())).is_err() {
                    return;
                }
            }
            Err(error) => {
                let _ = events.send(Event::ReadError(error));
                return;
            }
        }
    }
}

fn write_loop(mut writer: impl Write, frames: Receiver<WriteFrame>, events: mpsc::Sender<Event>) {
    while let Ok(WriteFrame::Frame(bytes)) = frames.recv() {
        if let Err(error) = writer.write_all(&bytes).and_then(|()| writer.flush()) {
            let _ = events.send(Event::WriteError(error));
            return;
        }
    }
}

fn spawn_stderr_reader(
    mut reader: impl Read + Send + 'static,
    limit: usize,
) -> thread::JoinHandle<String> {
    thread::spawn(move || {
        let mut out = Vec::new();
        let mut chunk = [0_u8; 4096];
        loop {
            match reader.read(&mut chunk) {
                Ok(0) => break,
                Ok(read) => {
                    if out.len() < limit {
                        let room = limit - out.len();
                        out.extend_from_slice(&chunk[..read.min(room)]);
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        String::from_utf8_lossy(&out).into_owned()
    })
}

impl MethodHandler for crate::addon_api::AddonApi<'_> {
    fn call(&mut self, method: &str, params: &Value) -> Result<Value, MethodError> {
        self.dispatch(method, params).map_err(|error| MethodError {
            code: error.code,
            message: error.message,
            data: error.data,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Harness {
        frames: Receiver<WriteFrame>,
        events: mpsc::Sender<Event>,
    }

    impl Harness {
        fn recv(&self) -> Message {
            let frame = self.frames.recv_timeout(Duration::from_secs(2)).unwrap();
            match frame {
                WriteFrame::Frame(bytes) => {
                    assert_eq!(bytes.last(), Some(&b'\n'));
                    decode_line(&bytes[..bytes.len() - 1]).unwrap()
                }
            }
        }

        fn send(&self, message: Message) {
            let frame = encode_line(&message).unwrap();
            self.events
                .send(Event::Line(frame[..frame.len() - 1].to_vec()))
                .unwrap();
        }

        fn raw(&self, bytes: &[u8]) {
            self.events.send(Event::Line(bytes.to_vec())).unwrap();
        }

        fn eof(&self) {
            let _ = self.events.send(Event::Eof);
        }
    }

    fn harness() -> (Harness, SyncSender<WriteFrame>, Receiver<Event>) {
        let (write_tx, write_rx) = mpsc::sync_channel(MAX_QUEUE);
        let (event_tx, event_rx) = mpsc::channel();
        (
            Harness {
                frames: write_rx,
                events: event_tx,
            },
            write_tx,
            event_rx,
        )
    }

    struct EchoHandler;

    impl MethodHandler for EchoHandler {
        fn call(&mut self, method: &str, params: &Value) -> Result<Value, MethodError> {
            match method {
                "repo.head" => Ok(json!({"head": "b3:x", "line": "central"})),
                "fail" => Err(MethodError::new("NOT_FOUND", "missing")),
                other => Ok(json!({"echo": other, "params": params})),
            }
        }
    }

    fn options() -> SessionOptions {
        SessionOptions {
            startup_timeout: Duration::from_millis(500),
            request_timeout: Duration::from_millis(500),
            shutdown_timeout: Duration::from_millis(200),
            ..SessionOptions::default()
        }
    }

    fn assert_run_request(message: Message) {
        match message {
            Message::Request { id, method, params } => {
                assert_eq!(id, RUN_ID);
                assert_eq!(method, RUN_METHOD);
                assert_eq!(params["api"], json!(1));
                assert_eq!(params["protocol"], json!(PROTOCOL_VERSION));
                assert_eq!(params["args"], json!([]));
            }
            other => panic!("expected addon.run request, got {other:?}"),
        }
    }

    fn assert_shutdown(message: Message) {
        assert!(matches!(
            message,
            Message::Notification { ref method, .. } if method == SHUTDOWN_METHOD
        ));
    }

    #[test]
    fn runs_handler_and_accepts_requests_while_run_is_pending() {
        let (harness, writer, events) = harness();
        let session = thread::spawn(move || {
            let mut handler = EchoHandler;
            session_loop(events, writer, &mut handler, &options(), None)
        });

        assert_run_request(harness.recv());
        harness.send(Message::notification(
            PROGRESS_METHOD,
            json!({"phase": "started"}),
        ));
        harness.send(Message::request("a-1", "repo.head", json!({})));
        match harness.recv() {
            Message::Response { id, result } => {
                assert_eq!(id, "a-1");
                assert_eq!(result, json!({"head": "b3:x", "line": "central"}));
            }
            other => panic!("expected response, got {other:?}"),
        }
        harness.send(Message::notification(
            PROGRESS_METHOD,
            json!({"phase": "running", "progress": 25}),
        ));
        harness.send(Message::response(RUN_ID, json!({"ok": true})));
        assert_shutdown(harness.recv());
        harness.eof();

        let outcome = session.join().unwrap().unwrap();
        assert_eq!(outcome.result, json!({"ok": true}));
        assert!(!outcome.killed);
    }

    #[test]
    fn reports_method_errors_and_keeps_running() {
        let (harness, writer, events) = harness();
        let session = thread::spawn(move || {
            let mut handler = EchoHandler;
            session_loop(events, writer, &mut handler, &options(), None)
        });

        assert_run_request(harness.recv());
        harness.send(Message::notification(
            PROGRESS_METHOD,
            json!({"phase": "started"}),
        ));
        harness.send(Message::request("a-1", "fail", json!({})));
        match harness.recv() {
            Message::Error { id, error } => {
                assert_eq!(id, "a-1");
                assert_eq!(error.code, "NOT_FOUND");
            }
            other => panic!("expected error, got {other:?}"),
        }
        harness.send(Message::response(RUN_ID, json!({"ok": true})));
        assert_shutdown(harness.recv());
        harness.eof();
        session.join().unwrap().unwrap();
    }

    #[test]
    fn rejects_requests_before_started() {
        let (harness, writer, events) = harness();
        let session = thread::spawn(move || {
            let mut handler = EchoHandler;
            session_loop(events, writer, &mut handler, &options(), None)
        });

        assert_run_request(harness.recv());
        harness.send(Message::request("a-1", "repo.head", json!({})));
        match harness.recv() {
            Message::Error { id, error } => {
                assert_eq!(id, "a-1");
                assert_eq!(error.code, "METHOD_NOT_ALLOWED");
            }
            other => panic!("expected METHOD_NOT_ALLOWED, got {other:?}"),
        }
        harness.send(Message::notification(
            PROGRESS_METHOD,
            json!({"phase": "started"}),
        ));
        harness.send(Message::response(RUN_ID, json!({"ok": true})));
        assert_shutdown(harness.recv());
        harness.eof();
        session.join().unwrap().unwrap();
    }

    #[test]
    fn rejects_protocol_violations() {
        let cases: Vec<(&str, Vec<u8>)> = vec![
            ("invalid json", b"not json".to_vec()),
            ("crlf", b"{\"type\":\"notification\",\"method\":\"addon.progress\",\"params\":{\"phase\":\"started\"}}\r".to_vec()),
            (
                "duplicate started",
                b"{\"type\":\"notification\",\"method\":\"addon.progress\",\"params\":{\"phase\":\"started\"}}".to_vec(),
            ),
            (
                "response before started",
                b"{\"type\":\"response\",\"id\":\"m-1\",\"result\":{}}".to_vec(),
            ),
            (
                "unknown response id",
                b"{\"type\":\"response\",\"id\":\"m-9\",\"result\":{}}".to_vec(),
            ),
            (
                "addon.run from addon",
                b"{\"type\":\"request\",\"id\":\"a-1\",\"method\":\"addon.run\",\"params\":{}}".to_vec(),
            ),
            (
                "bad addon id prefix",
                b"{\"type\":\"request\",\"id\":\"m-2\",\"method\":\"repo.head\",\"params\":{}}".to_vec(),
            ),
        ];

        for (name, frame) in cases {
            let (harness, writer, events) = harness();
            let session = thread::spawn(move || {
                let mut handler = EchoHandler;
                session_loop(events, writer, &mut handler, &options(), None)
            });
            assert_run_request(harness.recv());
            if name == "duplicate started" {
                harness.send(Message::notification(
                    PROGRESS_METHOD,
                    json!({"phase": "started"}),
                ));
            }
            harness.raw(&frame);
            let result = session.join().unwrap();
            assert!(
                matches!(result, Err(AddonError::Protocol(_))),
                "case {name} should be a protocol error, got {result:?}"
            );
        }
    }

    #[test]
    fn times_out_when_started_is_missing() {
        let (harness, writer, events) = harness();
        let mut options = options();
        options.startup_timeout = Duration::from_millis(50);
        let session = thread::spawn(move || {
            let mut handler = EchoHandler;
            session_loop(events, writer, &mut handler, &options, None)
        });
        assert_run_request(harness.recv());
        let result = session.join().unwrap();
        assert!(matches!(result, Err(AddonError::StartupTimeout)));
    }

    #[test]
    fn kills_when_shutdown_does_not_finish() {
        let (harness, writer, events) = harness();
        let mut options = options();
        options.shutdown_timeout = Duration::from_millis(50);
        let session = thread::spawn(move || {
            let mut handler = EchoHandler;
            session_loop(events, writer, &mut handler, &options, None)
        });
        assert_run_request(harness.recv());
        harness.send(Message::notification(
            PROGRESS_METHOD,
            json!({"phase": "started"}),
        ));
        harness.send(Message::response(RUN_ID, json!({"ok": true})));
        assert_shutdown(harness.recv());
        let outcome = session.join().unwrap().unwrap();
        assert!(outcome.killed);
    }

    #[test]
    fn returns_run_failure_to_the_caller() {
        let (harness, writer, events) = harness();
        let session = thread::spawn(move || {
            let mut handler = EchoHandler;
            session_loop(events, writer, &mut handler, &options(), None)
        });
        assert_run_request(harness.recv());
        harness.send(Message::notification(
            PROGRESS_METHOD,
            json!({"phase": "started"}),
        ));
        harness.send(Message::error(
            RUN_ID,
            ErrorObject::new("INTERNAL_ERROR", "boom"),
        ));
        harness.eof();
        let result = session.join().unwrap();
        assert!(matches!(result, Err(AddonError::RunFailed(_))));
    }
}
