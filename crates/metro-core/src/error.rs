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
    /// The index was staged against a different head than the ref.
    ///
    /// Committing would silently revert the commits that moved the ref, so the
    /// operation stops until the user rebases or rebuilds the index explicitly.
    RebaseRequired(String),
    /// `metro index rebase` found paths changed on both sides.
    ///
    /// Nothing was written; the paths must be resolved with `--ours` /
    /// `--theirs` or by choosing another base.
    IndexRebaseConflict(Vec<String>),
    /// An addon apply left an `applying` marker (crash or kill).
    ///
    /// Mutating operations on the same line are refused until the user rolls
    /// it back explicitly.
    ApplyIncomplete(String),
    /// The on-disk state needs an explicit recovery step before it can be used.
    RecoveryRequired(String),
    AlreadyInitialized,
    NotInitialized,
    NoChanges,
    UnbornHead,
    InvalidPath(String),
    /// An ignore file could not be read or contains an invalid pattern.
    Ignore(String),
    /// An explicitly named path is excluded by `.gitignore` / `.metroignore`.
    IgnoredPath(String),
    PathNotFound(String),
    NotImplemented(&'static str),
    InvalidRevision(String),
    RevisionNotFound(String),
    AmbiguousRevision(String),
    UnsupportedPathEncoding(String),
    DiffTooLarge(String),
    DirtyWorktree(String),
    StagedChanges,
    UntrackedConflict(String),
    SymlinkUnsupported(String),
    EmptyCommitMessage,
    LineNotFound(String),
    LineExists(String),
    InvalidLineName(String),
    LineClosed(String),
    CurrentLine,
    CentralLine,
    TagExists(String),
    TagNotFound(String),
    InvalidTagName(String),
    SidelineExists(String),
    SidelineNotFound(String),
    Package(String),
    Vrw(metro_vrw::VrwError),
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

impl From<metro_vrw::VrwError> for CoreError {
    fn from(value: metro_vrw::VrwError) -> Self {
        Self::Vrw(value)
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
            Self::RebaseRequired(message) => write!(
                f,
                "index is out of date ({message}); run `metro index rebase` to carry staged changes forward, or `metro fsck --rebuild-index` to discard them"
            ),
            Self::IndexRebaseConflict(paths) => write!(
                f,
                "index rebase conflicts ({}); choose `--ours` or `--theirs`, or pass `--from <commit>`",
                paths.join(", ")
            ),
            Self::ApplyIncomplete(txid) => write!(
                f,
                "an addon apply is incomplete (txid {txid}); run `metro addon apply --list`, then `metro addon apply --rollback {txid}`"
            ),
            Self::RecoveryRequired(message) => write!(f, "recovery required: {message}"),
            Self::AlreadyInitialized => f.write_str("repository already initialized"),
            Self::NotInitialized => f.write_str("repository not initialized"),
            Self::NoChanges => f.write_str("nothing to commit"),
            Self::UnbornHead => f.write_str("head is unborn"),
            Self::InvalidPath(path) => write!(f, "invalid path: {path}"),
            Self::Ignore(message) => write!(f, "ignore rule error: {message}"),
            Self::IgnoredPath(path) => write!(
                f,
                "path is ignored by .gitignore or .metroignore: {path} (use add --force to include it)"
            ),
            Self::PathNotFound(path) => write!(f, "path not found: {path}"),
            Self::NotImplemented(what) => write!(f, "not implemented: {what}"),
            Self::InvalidRevision(value) => write!(f, "invalid revision: {value}"),
            Self::RevisionNotFound(value) => write!(f, "revision not found: {value}"),
            Self::AmbiguousRevision(value) => write!(f, "ambiguous revision: {value}"),
            Self::UnsupportedPathEncoding(value) => {
                write!(f, "path is not valid UTF-8: {value}")
            }
            Self::DiffTooLarge(value) => write!(f, "diff is too large: {value}"),
            Self::DirtyWorktree(path) => {
                write!(f, "local changes would be overwritten: {path}")
            }
            Self::StagedChanges => {
                f.write_str("staged changes exist; commit or reset before checkout")
            }
            Self::UntrackedConflict(path) => {
                write!(f, "untracked file is in the way: {path}")
            }
            Self::SymlinkUnsupported(path) => {
                write!(f, "symlinks are not supported in v0.1: {path}")
            }
            Self::EmptyCommitMessage => f.write_str("commit message is empty"),
            Self::LineNotFound(value) => write!(f, "line not found: {value}"),
            Self::LineExists(value) => write!(f, "line already exists: {value}"),
            Self::InvalidLineName(value) => write!(f, "invalid line name: {value}"),
            Self::LineClosed(value) => write!(f, "line is closed: {value}"),
            Self::CurrentLine => f.write_str("cannot end the current line"),
            Self::CentralLine => f.write_str("the central line cannot be closed or ended"),
            Self::TagExists(value) => write!(f, "tag already exists: {value}"),
            Self::TagNotFound(value) => write!(f, "tag not found: {value}"),
            Self::InvalidTagName(value) => write!(f, "invalid tag name: {value}"),
            Self::SidelineExists(value) => write!(f, "sideline already exists: {value}"),
            Self::SidelineNotFound(value) => write!(f, "sideline not found: {value}"),
            Self::Package(message) => write!(f, "package error: {message}"),
            Self::Vrw(error) => write!(f, "vrw error: {error}"),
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

impl CoreError {
    /// Errors the caller can retry (lock contention, ref CAS conflict).
    pub fn is_retryable(&self) -> bool {
        match self {
            Self::Storage(metro_storage::StorageError::LockBusy) | Self::RefConflict { .. } => true,
            Self::Vrw(error) => error.is_retryable(),
            _ => false,
        }
    }

    /// Unsupported or unreadable formats use exit code 4.
    pub fn is_unsupported(&self) -> bool {
        matches!(self, Self::UnsupportedFormat(_))
    }

    /// Errors that mean the repository is corrupt or unsupported.
    pub fn is_integrity(&self) -> bool {
        matches!(
            self,
            Self::CorruptRef(_)
                | Self::CorruptIndex(_)
                | Self::UnsupportedFormat(_)
                | Self::Format(_)
                | Self::Storage(metro_storage::StorageError::CorruptObject(_))
                | Self::Storage(metro_storage::StorageError::ObjectNotFound(_))
                | Self::Storage(metro_storage::StorageError::Format(_))
        )
    }
}

pub(crate) fn ref_conflict(expected_generation: u64, actual_generation: u64) -> CoreError {
    CoreError::RefConflict {
        expected_generation,
        actual_generation,
    }
}
