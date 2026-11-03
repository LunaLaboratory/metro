use std::io;

use metro_domain::DomainError;
use metro_format::FormatError;
use metro_storage::StorageError;

#[derive(Debug)]
pub enum CoreError {
    Io(io::Error),
    Storage(StorageError),
    Format(FormatError),
    Domain(DomainError),
    Config(String),
    UnsupportedFormat(u32),
    InvalidLineId,
    RefConflict {
        expected_generation: u64,
        actual_generation: u64,
    },
    RefExists,
    CorruptRef(String),
    CorruptIndex(String),
    AlreadyInitialized,
    NotInitialized,
    NoChanges,
    UnbornHead,
    InvalidPath(String),
    NotImplemented(&'static str),
}

impl From<io::Error> for CoreError {
    fn from(value: io::Error) -> Self {
        Self::Io(value)
    }
}

impl From<StorageError> for CoreError {
    fn from(value: StorageError) -> Self {
        Self::Storage(value)
    }
}

impl From<FormatError> for CoreError {
    fn from(value: FormatError) -> Self {
        Self::Format(value)
    }
}

impl From<DomainError> for CoreError {
    fn from(value: DomainError) -> Self {
        Self::Domain(value)
    }
}

impl std::fmt::Display for CoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(error) => write!(f, "i/o error: {error}"),
            Self::Storage(error) => write!(f, "storage error: {error}"),
            Self::Format(error) => write!(f, "format error: {error}"),
            Self::Domain(error) => write!(f, "domain error: {error}"),
            Self::Config(message) => write!(f, "config error: {message}"),
            Self::UnsupportedFormat(version) => {
                write!(f, "unsupported repository format: {version}")
            }
            Self::InvalidLineId => f.write_str("invalid line id"),
            Self::RefConflict {
                expected_generation,
                actual_generation,
            } => write!(
                f,
                "ref conflict: expected generation {expected_generation}, got {actual_generation}"
            ),
            Self::RefExists => f.write_str("ref already exists"),
            Self::CorruptRef(message) => write!(f, "corrupt ref: {message}"),
            Self::CorruptIndex(message) => write!(f, "corrupt index: {message}"),
            Self::AlreadyInitialized => f.write_str("repository already initialized"),
            Self::NotInitialized => f.write_str("repository not initialized"),
            Self::NoChanges => f.write_str("nothing to commit"),
            Self::UnbornHead => f.write_str("head is unborn"),
            Self::InvalidPath(path) => write!(f, "invalid path: {path}"),
            Self::NotImplemented(what) => write!(f, "not implemented: {what}"),
        }
    }
}

impl std::error::Error for CoreError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Storage(error) => Some(error),
            Self::Format(error) => Some(error),
            Self::Domain(error) => Some(error),
            _ => None,
        }
    }
}

pub(crate) fn ref_conflict(expected_generation: u64, actual_generation: u64) -> CoreError {
    CoreError::RefConflict {
        expected_generation,
        actual_generation,
    }
}
