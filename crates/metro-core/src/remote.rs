//! Remote protocol v1 (v0.3, D12).
//!
//! Transport is SSH (public-key auth) or a local child process for tests. This
//! module only speaks the framed protocol over an arbitrary `Read`/`Write`, so
//! the CLI owns process spawning and `metro serve` owns the server loop.
//!
//! Frames: `u32 length` (little endian) followed by `u8 kind` + payload.
//! A fetch is: Hello → Advertise → Fetch(line) → Object* → Done. Objects are
//! transferred as their canonical stored encoding and verified by object id on
//! ingest. The receiver never updates a line ref during `fetch`; it writes a
//! remote-tracking ref only.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use metro_domain::{LineId, Object, ObjectId};
use serde::{Deserialize, Serialize};

use crate::error::CoreError;
use crate::index::Index;
use crate::line::LineMeta;
use crate::reachability::{self, Root, RootKind, Roots};
use crate::refs::{Ref, RefStore};
use crate::repository::Repository;

pub const PROTO_VERSION: u16 = 1;
pub const MAX_FRAME_BYTES: u32 = 256 * 1024 * 1024;
pub const REMOTES_FILE: &str = "remotes.toml";

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Remotes {
    #[serde(default)]
    pub remotes: BTreeMap<String, RemoteEntry>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RemoteEntry {
    pub url: String,
}

impl Remotes {
    pub fn read(metro_dir: &Path) -> Result<Self, CoreError> {
        match std::fs::read_to_string(metro_dir.join(REMOTES_FILE)) {
            Ok(text) => toml::from_str(&text)
                .map_err(|error| CoreError::Config(format!("{REMOTES_FILE}: {error}"))),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error.into()),
        }
    }

    pub fn write(&self, metro_dir: &Path) -> Result<(), CoreError> {
        let text =
            toml::to_string_pretty(self).map_err(|error| CoreError::Config(error.to_string()))?;
        metro_vrw::atomic_write(&metro_dir.join(REMOTES_FILE), text.as_bytes())?;
        Ok(())
    }

    pub fn add(&mut self, name: &str, url: &str) -> Result<(), CoreError> {
        if name.is_empty() || name.contains(['/', '\\', '\0']) {
            return Err(CoreError::Config(format!("invalid remote name: {name}")));
        }
        if url.trim().is_empty() {
            return Err(CoreError::Config("remote url is empty".to_owned()));
        }
        self.remotes.insert(
            name.to_owned(),
            RemoteEntry {
                url: url.to_owned(),
            },
        );
        Ok(())
    }

    pub fn get(&self, name: &str) -> Result<&RemoteEntry, CoreError> {
        self.remotes
            .get(name)
            .ok_or_else(|| CoreError::Config(format!("unknown remote: {name}")))
    }
}

/// Where a remote URL points.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemoteTarget {
    /// A repository on this machine (tests / local clones).
    Local { path: PathBuf },
    /// `ssh://[user@]host[:port]/path`.
    Ssh {
        host: String,
        port: Option<u16>,
        path: String,
    },
}

fn parse_ssh_port(value: &str) -> Result<u16, CoreError> {
    let invalid = || CoreError::Config(format!("invalid port in ssh url: {value}"));
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(invalid());
    }
    let port: u16 = value.parse().map_err(|_| invalid())?;
    if port == 0 {
        return Err(invalid());
    }
    Ok(port)
}

pub fn parse_url(url: &str) -> Result<RemoteTarget, CoreError> {
    if let Some(rest) = url.strip_prefix("file://") {
        // `file://localhost/path` denotes a local path: drop the authority
        // and keep the leading '/' of the path that follows it.
        let localhost_owned;
        let mut path_str = rest;
        if rest == "localhost" {
            path_str = "";
        } else if let Some(stripped) = rest.strip_prefix("localhost/") {
            localhost_owned = format!("/{stripped}");
            path_str = &localhost_owned;
        }
        // `file:///E:/path`: a leading '/' before a `<drive>:` prefix is URL
        // syntax, not part of the Windows path.
        let bytes = path_str.as_bytes();
        if bytes.len() >= 3
            && bytes[0] == b'/'
            && bytes[1].is_ascii_alphabetic()
            && bytes[2] == b':'
        {
            path_str = &path_str[1..];
        }
        let path = PathBuf::from(path_str);
        if path.as_os_str().is_empty() {
            return Err(CoreError::Config("file:// url has no path".to_owned()));
        }
        return Ok(RemoteTarget::Local { path });
    }
    if let Some(rest) = url.strip_prefix("ssh://") {
        let (authority, path) = rest
            .split_once('/')
            .ok_or_else(|| CoreError::Config("ssh url must be ssh://host/path".to_owned()))?;
        if authority.is_empty() || path.is_empty() {
            return Err(CoreError::Config(
                "ssh url must be ssh://host/path".to_owned(),
            ));
        }
        // The authority is `[user@]host[:port]`; a bracketed IPv6 literal
        // keeps any port after the closing ']'.
        let (user_prefix, hostport) = match authority.rsplit_once('@') {
            Some((user, hostport)) => (format!("{user}@"), hostport),
            None => (String::new(), authority),
        };
        let (host, port) = if let Some(bracketed) = hostport.strip_prefix('[') {
            let Some(close) = bracketed.find(']') else {
                return Err(CoreError::Config(
                    "ssh url must be ssh://host/path".to_owned(),
                ));
            };
            let host = &bracketed[..close];
            let after = &bracketed[close + 1..];
            let port = if after.is_empty() {
                None
            } else if let Some(port_str) = after.strip_prefix(':') {
                Some(parse_ssh_port(port_str)?)
            } else {
                return Err(CoreError::Config(format!(
                    "invalid port in ssh url: {after}"
                )));
            };
            (host, port)
        } else if let Some((host, port_str)) = hostport.split_once(':') {
            (host, Some(parse_ssh_port(port_str)?))
        } else {
            (hostport, None)
        };
        if host.is_empty() {
            return Err(CoreError::Config(
                "ssh url must be ssh://host/path".to_owned(),
            ));
        }
        return Ok(RemoteTarget::Ssh {
            host: format!("{user_prefix}{host}"),
            port,
            path: format!("/{path}"),
        });
    }
    // Plain local paths: anything with a path separator, a leading '.', or
    // a Windows drive prefix (`D:\repo`, `E:repo`, `C:/repo`).
    let bytes = url.as_bytes();
    let has_drive_prefix = bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';
    if url.contains('/') || url.contains('\\') || url.starts_with('.') || has_drive_prefix {
        return Ok(RemoteTarget::Local {
            path: PathBuf::from(url),
        });
    }
    Err(CoreError::Config(format!(
        "unsupported remote url (use ssh://host/path or file:///path): {url}"
    )))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteLine {
    pub name: String,
    pub id: ObjectId,
    pub generation: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    Hello { version: u16 },
    Advertise,
    Fetch { line: String },
    Push { line: String, new: ObjectId },
    PushObject { id: ObjectId, bytes: Vec<u8> },
    PushDone,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Response {
    Hello {
        version: u16,
    },
    Refs {
        lines: Vec<RemoteLine>,
        tags: Vec<(String, ObjectId)>,
    },
    Object {
        id: ObjectId,
        bytes: Vec<u8>,
    },
    Done {
        line: String,
        head: ObjectId,
        generation: u64,
        objects: u32,
    },
    Ok {
        message: String,
    },
    Error {
        code: String,
        message: String,
    },
}

const KIND_HELLO: u8 = 1;
const KIND_ADVERTISE: u8 = 2;
const KIND_FETCH: u8 = 3;
const KIND_REFS: u8 = 4;
const KIND_OBJECT: u8 = 5;
const KIND_DONE: u8 = 6;
const KIND_ERROR: u8 = 7;
const KIND_PUSH: u8 = 8;
const KIND_PUSH_OBJECT: u8 = 9;
const KIND_PUSH_DONE: u8 = 10;
const KIND_OK: u8 = 11;

pub fn write_request(writer: &mut impl Write, request: &Request) -> std::io::Result<()> {
    let mut payload = Vec::new();
    match request {
        Request::Hello { version } => {
            put_u8(&mut payload, KIND_HELLO);
            put_u16(&mut payload, *version);
        }
        Request::Advertise => put_u8(&mut payload, KIND_ADVERTISE),
        Request::Fetch { line } => {
            put_u8(&mut payload, KIND_FETCH);
            put_str(&mut payload, line);
        }
        Request::Push { line, new } => {
            put_u8(&mut payload, KIND_PUSH);
            put_str(&mut payload, line);
            put_id(&mut payload, *new);
        }
        Request::PushObject { id, bytes } => {
            put_u8(&mut payload, KIND_PUSH_OBJECT);
            put_id(&mut payload, *id);
            put_bytes(&mut payload, bytes);
        }
        Request::PushDone => put_u8(&mut payload, KIND_PUSH_DONE),
    }
    write_frame(writer, &payload)
}

pub fn read_request(reader: &mut impl Read) -> Result<Option<Request>, CoreError> {
    let Some(payload) = read_frame(reader)? else {
        return Ok(None);
    };
    let mut cursor = Cursor::new(&payload);
    let kind = cursor.u8()?;
    let request = match kind {
        KIND_HELLO => Request::Hello {
            version: cursor.u16()?,
        },
        KIND_ADVERTISE => Request::Advertise,
        KIND_FETCH => Request::Fetch {
            line: cursor.string()?,
        },
        KIND_PUSH => Request::Push {
            line: cursor.string()?,
            new: cursor.id()?,
        },
        KIND_PUSH_OBJECT => Request::PushObject {
            id: cursor.id()?,
            bytes: cursor.bytes()?,
        },
        KIND_PUSH_DONE => Request::PushDone,
        other => {
            return Err(CoreError::Config(format!(
                "unknown remote request kind: {other}"
            )))
        }
    };
    Ok(Some(request))
}

pub fn write_response(writer: &mut impl Write, response: &Response) -> std::io::Result<()> {
    let mut payload = Vec::new();
    match response {
        Response::Hello { version } => {
            put_u8(&mut payload, KIND_HELLO);
            put_u16(&mut payload, *version);
        }
        Response::Refs { lines, tags } => {
            put_u8(&mut payload, KIND_REFS);
            put_u32(&mut payload, lines.len() as u32);
            for line in lines {
                put_str(&mut payload, &line.name);
                put_id(&mut payload, line.id);
                put_u64(&mut payload, line.generation);
            }
            put_u32(&mut payload, tags.len() as u32);
            for (name, id) in tags {
                put_str(&mut payload, name);
                put_id(&mut payload, *id);
            }
        }
        Response::Object { id, bytes } => {
            put_u8(&mut payload, KIND_OBJECT);
            put_id(&mut payload, *id);
            put_bytes(&mut payload, bytes);
        }
        Response::Done {
            line,
            head,
            generation,
            objects,
        } => {
            put_u8(&mut payload, KIND_DONE);
            put_str(&mut payload, line);
            put_id(&mut payload, *head);
            put_u64(&mut payload, *generation);
            put_u32(&mut payload, *objects);
        }
        Response::Error { code, message } => {
            put_u8(&mut payload, KIND_ERROR);
            put_str(&mut payload, code);
            put_str(&mut payload, message);
        }
        Response::Ok { message } => {
            put_u8(&mut payload, KIND_OK);
            put_str(&mut payload, message);
        }
    }
    write_frame(writer, &payload)
}

pub fn read_response(reader: &mut impl Read) -> Result<Option<Response>, CoreError> {
    let Some(payload) = read_frame(reader)? else {
        return Ok(None);
    };
    let mut cursor = Cursor::new(&payload);
    let kind = cursor.u8()?;
    let response = match kind {
        KIND_HELLO => Response::Hello {
            version: cursor.u16()?,
        },
        KIND_REFS => {
            let count = cursor.u32()? as usize;
            let mut lines = Vec::with_capacity(count.min(1024));
            for _ in 0..count {
                lines.push(RemoteLine {
                    name: cursor.string()?,
                    id: cursor.id()?,
                    generation: cursor.u64()?,
                });
            }
            let tag_count = cursor.u32()? as usize;
            let mut tags = Vec::with_capacity(tag_count.min(1024));
            for _ in 0..tag_count {
                tags.push((cursor.string()?, cursor.id()?));
            }
            Response::Refs { lines, tags }
        }
        KIND_OBJECT => Response::Object {
            id: cursor.id()?,
            bytes: cursor.bytes()?,
        },
        KIND_DONE => Response::Done {
            line: cursor.string()?,
            head: cursor.id()?,
            generation: cursor.u64()?,
            objects: cursor.u32()?,
        },
        KIND_ERROR => Response::Error {
            code: cursor.string()?,
            message: cursor.string()?,
        },
        KIND_OK => Response::Ok {
            message: cursor.string()?,
        },
        other => {
            return Err(CoreError::Config(format!(
                "unknown remote response kind: {other}"
            )))
        }
    };
    Ok(Some(response))
}

fn write_frame(writer: &mut impl Write, payload: &[u8]) -> std::io::Result<()> {
    let len = u32::try_from(payload.len())
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "frame too large"))?;
    writer.write_all(&len.to_le_bytes())?;
    writer.write_all(payload)?;
    writer.flush()
}

fn read_frame(reader: &mut impl Read) -> Result<Option<Vec<u8>>, CoreError> {
    let mut header = [0u8; 4];
    match reader.read_exact(&mut header) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(error) => return Err(error.into()),
    }
    let len = u32::from_le_bytes(header);
    if len == 0 || len > MAX_FRAME_BYTES {
        return Err(CoreError::Config(format!(
            "invalid remote frame length: {len}"
        )));
    }
    let mut payload = vec![0u8; len as usize];
    reader.read_exact(&mut payload)?;
    Ok(Some(payload))
}

fn put_u8(out: &mut Vec<u8>, value: u8) {
    out.push(value);
}
fn put_u16(out: &mut Vec<u8>, value: u16) {
    out.extend_from_slice(&value.to_le_bytes());
}
fn put_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}
fn put_u64(out: &mut Vec<u8>, value: u64) {
    out.extend_from_slice(&value.to_le_bytes());
}
fn put_id(out: &mut Vec<u8>, id: ObjectId) {
    out.extend_from_slice(id.as_bytes());
}
fn put_str(out: &mut Vec<u8>, value: &str) {
    put_bytes(out, value.as_bytes());
}
fn put_bytes(out: &mut Vec<u8>, value: &[u8]) {
    put_u32(out, value.len() as u32);
    out.extend_from_slice(value);
}

struct Cursor<'a> {
    bytes: &'a [u8],
    position: usize,
}

impl<'a> Cursor<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, position: 0 }
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8], CoreError> {
        let end = self
            .position
            .checked_add(len)
            .ok_or_else(|| CoreError::Config("remote frame overflow".to_owned()))?;
        if end > self.bytes.len() {
            return Err(CoreError::Config("remote frame is truncated".to_owned()));
        }
        let slice = &self.bytes[self.position..end];
        self.position = end;
        Ok(slice)
    }

    fn u8(&mut self) -> Result<u8, CoreError> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> Result<u16, CoreError> {
        let bytes = self.take(2)?;
        Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
    }

    fn u32(&mut self) -> Result<u32, CoreError> {
        let bytes = self.take(4)?;
        Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    fn u64(&mut self) -> Result<u64, CoreError> {
        let bytes = self.take(8)?;
        Ok(u64::from_le_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]))
    }

    fn id(&mut self) -> Result<ObjectId, CoreError> {
        let bytes = self.take(32)?;
        let mut raw = [0u8; 32];
        raw.copy_from_slice(bytes);
        Ok(ObjectId::from_bytes(raw))
    }

    fn bytes(&mut self) -> Result<Vec<u8>, CoreError> {
        let len = self.u32()? as usize;
        Ok(self.take(len)?.to_vec())
    }

    fn string(&mut self) -> Result<String, CoreError> {
        let bytes = self.bytes()?;
        String::from_utf8(bytes)
            .map_err(|_| CoreError::Config("remote string is not UTF-8".to_owned()))
    }
}

/// Client side of `fetch`: read a remote line into this repository.
pub fn fetch_into(
    repo: &Repository,
    remote: &str,
    line: &str,
    reader: &mut impl Read,
    writer: &mut impl Write,
) -> Result<FetchReport, CoreError> {
    write_request(
        writer,
        &Request::Hello {
            version: PROTO_VERSION,
        },
    )?;
    match read_response(reader)? {
        Some(Response::Hello { version }) if version == PROTO_VERSION => {}
        Some(Response::Hello { version }) => {
            return Err(CoreError::Config(format!(
                "remote protocol version {version} is not supported"
            )))
        }
        Some(Response::Error { message, .. }) => {
            return Err(CoreError::Config(format!("remote error: {message}")))
        }
        other => {
            return Err(CoreError::Config(format!(
                "unexpected remote handshake: {other:?}"
            )))
        }
    }
    write_request(writer, &Request::Advertise)?;
    let refs = match read_response(reader)? {
        Some(Response::Refs { lines, tags }) => (lines, tags),
        Some(Response::Error { message, .. }) => {
            return Err(CoreError::Config(format!("remote error: {message}")))
        }
        other => {
            return Err(CoreError::Config(format!(
                "unexpected advertise response: {other:?}"
            )))
        }
    };
    if !refs.0.iter().any(|entry| entry.name == line) {
        return Err(CoreError::Config(format!("remote has no line {line}")));
    }
    write_request(
        writer,
        &Request::Fetch {
            line: line.to_owned(),
        },
    )?;
    let mut written = 0usize;
    let mut seen = 0usize;
    loop {
        match read_response(reader)? {
            Some(Response::Object { id, bytes }) => {
                seen += 1;
                if repo.ingest_object(id, &bytes)? {
                    written += 1;
                }
            }
            Some(Response::Done {
                line: done_line,
                head,
                generation,
                objects,
            }) => {
                if done_line != line {
                    return Err(CoreError::Config("remote sent the wrong line".to_owned()));
                }
                if seen != objects as usize {
                    return Err(CoreError::Config(format!(
                        "remote sent {seen} objects but announced {objects}"
                    )));
                }
                repo.write_tracking_ref(remote, line, head)?;
                return Ok(FetchReport {
                    remote: remote.to_owned(),
                    line: line.to_owned(),
                    head,
                    generation,
                    objects: objects as usize,
                    written,
                });
            }
            Some(Response::Error { code, message }) => {
                return Err(CoreError::Config(format!("remote {code}: {message}")))
            }
            Some(other) => {
                return Err(CoreError::Config(format!(
                    "unexpected fetch response: {other:?}"
                )))
            }
            None => {
                return Err(CoreError::Config(
                    "remote closed the connection during fetch".to_owned(),
                ))
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FetchReport {
    pub remote: String,
    pub line: String,
    pub head: ObjectId,
    pub generation: u64,
    pub objects: usize,
    pub written: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PushReport {
    pub remote: String,
    pub line: String,
    pub head: ObjectId,
    pub objects: usize,
}

/// Client side of `push`: send the closure of the local head and ask the
/// remote to fast-forward its line ref. The remote independently verifies every
/// new commit's signature before updating the ref.
pub fn push_to(
    repo: &Repository,
    remote: &str,
    line: &str,
    reader: &mut impl Read,
    writer: &mut impl Write,
) -> Result<PushReport, CoreError> {
    write_request(
        writer,
        &Request::Hello {
            version: PROTO_VERSION,
        },
    )?;
    match read_response(reader)? {
        Some(Response::Hello { version }) if version == PROTO_VERSION => {}
        Some(Response::Hello { version }) => {
            return Err(CoreError::Config(format!(
                "remote protocol version {version} is not supported"
            )))
        }
        Some(Response::Error { message, .. }) => {
            return Err(CoreError::Config(format!("remote error: {message}")))
        }
        other => {
            return Err(CoreError::Config(format!(
                "unexpected remote handshake: {other:?}"
            )))
        }
    }
    write_request(writer, &Request::Advertise)?;
    match read_response(reader)? {
        Some(Response::Refs { lines, .. }) => {
            if !lines.iter().any(|entry| entry.name == line) {
                return Err(CoreError::Config(format!("remote has no line {line}")));
            }
        }
        Some(Response::Error { message, .. }) => {
            return Err(CoreError::Config(format!("remote error: {message}")))
        }
        other => {
            return Err(CoreError::Config(format!(
                "unexpected advertise response: {other:?}"
            )))
        }
    }
    let head = repo.head()?;
    if head.is_zero() {
        return Err(CoreError::Config(
            "nothing to push (unborn head)".to_owned(),
        ));
    }
    let mut roots = Roots::default();
    roots.entries.push(Root {
        id: head,
        kind: RootKind::LineRef,
        source: "push".to_owned(),
    });
    let analysis = reachability::walk(repo.store(), &roots, repo.config().max_path_bytes);
    if !analysis.ok() {
        let first = analysis
            .errors
            .first()
            .map(|issue| issue.message.clone())
            .unwrap_or_default();
        return Err(CoreError::Config(format!(
            "local reachability is incomplete: {first}"
        )));
    }
    let objects = analysis.reachable;
    let count = objects.len();
    write_request(
        writer,
        &Request::Push {
            line: line.to_owned(),
            new: head,
        },
    )?;
    for id in objects {
        let object = repo.read_object(id)?;
        let bytes = metro_format::encode_object(&object)
            .map_err(|error| CoreError::Config(error.to_string()))?;
        write_request(writer, &Request::PushObject { id, bytes })?;
    }
    write_request(writer, &Request::PushDone)?;
    match read_response(reader)? {
        Some(Response::Ok { .. }) => Ok(PushReport {
            remote: remote.to_owned(),
            line: line.to_owned(),
            head,
            objects: count,
        }),
        Some(Response::Error { code, message }) => {
            Err(CoreError::Config(format!("remote {code}: {message}")))
        }
        other => Err(CoreError::Config(format!(
            "unexpected push response: {other:?}"
        ))),
    }
}

/// Server side of `push`: receive objects, verify signatures and fast-forward,
/// then update the ref atomically.
fn serve_push(
    repo: &Repository,
    line: &str,
    new: ObjectId,
    reader: &mut impl Read,
    writer: &mut impl Write,
) -> Result<(), CoreError> {
    loop {
        match read_request(reader)? {
            Some(Request::PushObject { id, bytes }) => {
                repo.ingest_object(id, &bytes)?;
            }
            Some(Request::PushDone) => break,
            Some(_) => return Err(CoreError::Config("unexpected frame during push".to_owned())),
            None => {
                return Err(CoreError::Config(
                    "connection closed during push".to_owned(),
                ))
            }
        }
    }
    let line_id = repo.resolve_line(line)?;
    let store = RefStore::new(repo.metro_dir(), line_id);
    // O-1: take the repo lock and the line lock for the read -> verify -> ref
    // update sequence. Local commits hold the same line lock, so the CAS can no
    // longer be raced by a concurrent commit between our ref read and write.
    // The repo lock keeps `gc` from pruning the freshly received, not yet
    // referenced objects before the ref update lands.
    repo.with_repo_line_tx_for(line_id, |_tx| {
        let old = store.read()?;
        let old_head = old
            .as_ref()
            .map(|reference| reference.head)
            .unwrap_or(ObjectId::ZERO);
        if !old_head.is_zero() && !repo.is_ancestor(old_head, new)? {
            return Err(CoreError::Config(
                "non-fast-forward push rejected".to_owned(),
            ));
        }
        match repo.read_object(new)? {
            Object::Commit(_) => {}
            other => {
                return Err(CoreError::Config(format!(
                    "push target {new} is {:?}, expected a commit",
                    other.object_type()
                )))
            }
        }
        let mut roots = Roots::default();
        roots.entries.push(Root {
            id: new,
            kind: RootKind::LineRef,
            source: "push".to_owned(),
        });
        let analysis = reachability::walk(repo.store(), &roots, repo.config().max_path_bytes);
        if !analysis.ok() {
            let first = analysis
                .errors
                .first()
                .map(|issue| issue.message.clone())
                .unwrap_or_default();
            return Err(CoreError::Config(format!(
                "pushed objects are incomplete: {first}"
            )));
        }
        let policy = repo.policy()?;
        let mut pending = vec![new];
        let mut visited = BTreeSet::new();
        while let Some(id) = pending.pop() {
            if id.is_zero() || id == old_head || !visited.insert(id) {
                continue;
            }
            let verdict = repo.verify_commit(&id.to_string())?;
            if !verdict.signed {
                return Err(CoreError::Config(format!(
                    "push rejected: {id} is unsigned"
                )));
            }
            if let Some(error) = &verdict.error {
                return Err(CoreError::Config(format!("push rejected: {id}: {error}")));
            }
            if verdict.unknown_key {
                return Err(CoreError::Config(format!(
                    "push rejected: {id}: signature key is not known to the remote; \
                     import it in the remote repository with `metro key import <file>` \
                     or `metro key trust <id> --pub <file>`"
                )));
            }
            if policy.is_strict() && !verdict.violations.is_empty() {
                return Err(CoreError::Config(format!(
                    "push rejected: {id}: {}",
                    verdict.violations.join("; ")
                )));
            }
            if let Object::Commit(commit) = repo.read_object(id)? {
                for parent in commit.parents() {
                    pending.push(*parent);
                }
            }
        }
        let generation = old
            .as_ref()
            .map(|reference| reference.generation)
            .unwrap_or(0)
            .checked_add(1)
            .ok_or_else(|| CoreError::CorruptRef("generation overflow".to_owned()))?;
        store.write(
            old,
            Ref {
                head: new,
                generation,
            },
        )?;
        Ok(())
    })?;
    let _ = crate::audit::record(repo.metro_dir(), "push", new);
    write_response(
        writer,
        &Response::Ok {
            message: format!("fast-forwarded {line} to {new}"),
        },
    )?;
    Ok(())
}

/// Server side: answer one connection.
pub fn serve(
    repo: &Repository,
    reader: &mut impl Read,
    writer: &mut impl Write,
) -> Result<(), CoreError> {
    loop {
        let Some(request) = read_request(reader)? else {
            return Ok(());
        };
        match request {
            Request::Hello { version } => {
                if version != PROTO_VERSION {
                    write_response(
                        writer,
                        &Response::Error {
                            code: "protocol".to_owned(),
                            message: format!("unsupported protocol version {version}"),
                        },
                    )?;
                    continue;
                }
                write_response(
                    writer,
                    &Response::Hello {
                        version: PROTO_VERSION,
                    },
                )?;
            }
            Request::Advertise => {
                let mut lines = Vec::new();
                for meta in repo.list_lines()? {
                    let id = LineId::from_hex(&meta.id).map_err(|_| CoreError::InvalidLineId)?;
                    let reference = RefStore::new(repo.metro_dir(), id).read()?;
                    lines.push(RemoteLine {
                        name: meta.name,
                        id: reference.as_ref().map(|r| r.head).unwrap_or(ObjectId::ZERO),
                        generation: reference.map(|r| r.generation).unwrap_or(0),
                    });
                }
                let tags = repo.list_tags()?;
                write_response(writer, &Response::Refs { lines, tags })?;
            }
            Request::Fetch { line } => {
                if let Err(error) = serve_fetch(repo, &line, writer) {
                    write_response(
                        writer,
                        &Response::Error {
                            code: "fetch".to_owned(),
                            message: error.to_string(),
                        },
                    )?;
                }
            }
            Request::Push { line, new } => {
                if let Err(error) = serve_push(repo, &line, new, reader, writer) {
                    write_response(
                        writer,
                        &Response::Error {
                            code: "push".to_owned(),
                            message: error.to_string(),
                        },
                    )?;
                }
            }
            Request::PushObject { .. } | Request::PushDone => {
                write_response(
                    writer,
                    &Response::Error {
                        code: "protocol".to_owned(),
                        message: "unexpected object frame outside a push".to_owned(),
                    },
                )?;
            }
        }
    }
}

fn serve_fetch(repo: &Repository, line: &str, writer: &mut impl Write) -> Result<(), CoreError> {
    let line_id = repo.resolve_line(line)?;
    let meta = line_meta(repo, line_id)?;
    let reference = RefStore::new(repo.metro_dir(), line_id).read()?;
    let (head, generation) = match reference {
        Some(reference) if !reference.head.is_zero() => (reference.head, reference.generation),
        _ => {
            return Err(CoreError::Config(format!(
                "remote line {} has no commits",
                meta.name
            )))
        }
    };
    let mut roots = Roots::default();
    roots.entries.push(Root {
        id: head,
        kind: RootKind::LineRef,
        source: format!("line {}", meta.name),
    });
    let analysis = reachability::walk(repo.store(), &roots, repo.config().max_path_bytes);
    if !analysis.ok() {
        let first = analysis
            .errors
            .first()
            .map(|issue| issue.message.clone())
            .unwrap_or_default();
        return Err(CoreError::Config(format!(
            "remote reachability is incomplete: {first}"
        )));
    }
    let ids = analysis.reachable;
    let count = ids.len();
    for id in ids {
        let object = repo.read_object(id)?;
        let bytes = metro_format::encode_object(&object)
            .map_err(|error| CoreError::Config(error.to_string()))?;
        write_response(writer, &Response::Object { id, bytes })?;
    }
    write_response(
        writer,
        &Response::Done {
            line: meta.name,
            head,
            generation,
            objects: count as u32,
        },
    )?;
    Ok(())
}

fn line_meta(repo: &Repository, id: LineId) -> Result<LineMeta, CoreError> {
    for meta in repo.list_lines()? {
        if meta.id == id.to_hex() {
            return Ok(meta);
        }
    }
    Ok(LineMeta::new(id, "central", "", "", 0))
}

/// Fetch into a newly created repository and check out the line (clone).
pub fn clone_into(
    target: &Path,
    remote: &str,
    line: &str,
    reader: &mut impl Read,
    writer: &mut impl Write,
) -> Result<(Repository, FetchReport), CoreError> {
    clone_into_as(
        target,
        remote,
        line,
        reader,
        writer,
        "metro",
        "metro@localhost",
    )
}

/// [`clone_into`] with an explicit commit identity for the new repository.
pub fn clone_into_as(
    target: &Path,
    remote: &str,
    line: &str,
    reader: &mut impl Read,
    writer: &mut impl Write,
    name: &str,
    email: &str,
) -> Result<(Repository, FetchReport), CoreError> {
    let repo = Repository::init(target, name, email)?;
    let report = fetch_into(&repo, remote, line, reader, writer)?;
    repo.write_current_head(report.head, report.generation.max(1))?;
    // The fresh repository's index is still based on the unborn head. Point it
    // at the fetched commit before checking out, otherwise checkout refuses an
    // index that predates the ref.
    repo.rebuild_index_from_head()?;
    repo.checkout_force("HEAD")?;
    Ok((repo, report))
}

/// Read the remote-tracking ref for `remote` / `line`, if any.
pub fn tracking_ref(repo: &Repository, remote: &str, line: &str) -> Result<Option<Ref>, CoreError> {
    let path = tracking_ref_path(repo.metro_dir(), remote, line);
    RefStore::at(path).read()
}

pub fn tracking_ref_path(metro_dir: &Path, remote: &str, line: &str) -> PathBuf {
    metro_dir
        .join("refs")
        .join("remotes")
        .join(remote)
        .join(line)
}

/// Write the remote-tracking ref (fetch does this; line refs stay untouched).
pub fn write_tracking_ref(
    repo: &Repository,
    remote: &str,
    line: &str,
    head: ObjectId,
) -> Result<(), CoreError> {
    let path = tracking_ref_path(repo.metro_dir(), remote, line);
    let store = RefStore::at(path);
    let expected = store.read()?;
    let generation = expected.as_ref().map(|r| r.generation).unwrap_or(0) + 1;
    store.write(expected, Ref { head, generation })?;
    Ok(())
}

/// Index helper for callers that need the tracked file list.
pub fn index_entries(repo: &Repository) -> Result<Vec<crate::index::IndexEntry>, CoreError> {
    Ok(Index::read(&repo.index_path(), repo.line_id())?
        .entries()
        .to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_file_url_with_windows_drive() {
        assert_eq!(
            parse_url("file:///E:/path").unwrap(),
            RemoteTarget::Local {
                path: PathBuf::from("E:/path")
            }
        );
        assert_eq!(
            parse_url("file:///E:\\path").unwrap(),
            RemoteTarget::Local {
                path: PathBuf::from("E:\\path")
            }
        );
        assert_eq!(
            parse_url("file://E:/path").unwrap(),
            RemoteTarget::Local {
                path: PathBuf::from("E:/path")
            }
        );
    }

    #[test]
    fn parse_file_url_with_localhost() {
        assert_eq!(
            parse_url("file://localhost/path").unwrap(),
            RemoteTarget::Local {
                path: PathBuf::from("/path")
            }
        );
        assert_eq!(
            parse_url("file://localhost/E:/path").unwrap(),
            RemoteTarget::Local {
                path: PathBuf::from("E:/path")
            }
        );
    }

    #[test]
    fn parse_file_url_plain_absolute() {
        assert_eq!(
            parse_url("file:///path/to/repo").unwrap(),
            RemoteTarget::Local {
                path: PathBuf::from("/path/to/repo")
            }
        );
        assert!(parse_url("file://").is_err());
    }

    #[test]
    fn parse_plain_local_paths() {
        for url in [
            "/some/path",
            "./repo",
            "../repo",
            "repo/sub",
            r"repo\sub",
            "C:/repo",
            r"D:\repo",
            "E:repo",
        ] {
            assert_eq!(
                parse_url(url).unwrap(),
                RemoteTarget::Local {
                    path: PathBuf::from(url)
                },
                "{url}"
            );
        }
        assert!(parse_url("origin").is_err());
        assert!(parse_url("").is_err());
    }

    #[test]
    fn parse_ssh_url_with_port() {
        assert_eq!(
            parse_url("ssh://example.com:2222/repo").unwrap(),
            RemoteTarget::Ssh {
                host: "example.com".to_owned(),
                port: Some(2222),
                path: "/repo".to_owned(),
            }
        );
        assert_eq!(
            parse_url("ssh://git@example.com:22/repo.git").unwrap(),
            RemoteTarget::Ssh {
                host: "git@example.com".to_owned(),
                port: Some(22),
                path: "/repo.git".to_owned(),
            }
        );
        assert_eq!(
            parse_url("ssh://example.com/repo").unwrap(),
            RemoteTarget::Ssh {
                host: "example.com".to_owned(),
                port: None,
                path: "/repo".to_owned(),
            }
        );
    }

    #[test]
    fn parse_ssh_url_with_invalid_port() {
        for url in [
            "ssh://example.com:abc/repo",
            "ssh://example.com:99999/repo",
            "ssh://example.com:/repo",
            "ssh://example.com:22x/repo",
            "ssh://example.com:0/repo",
        ] {
            let error = parse_url(url).unwrap_err();
            assert!(error.to_string().contains("port"), "{url}: {error}");
        }
    }
}
