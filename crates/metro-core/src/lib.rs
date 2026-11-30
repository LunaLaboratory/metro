#![forbid(unsafe_code)]

//! Core repository logic for metro.

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

pub mod addon;
pub mod addon_api;
pub mod addon_apply;
pub mod addon_cache;
pub mod addon_grant;
pub mod addon_index;
pub mod addon_session;
pub mod audit;
pub mod branchline;
pub mod chunk;
pub mod config;
pub mod device_config;
pub mod diff;
pub mod error;
pub mod fsck;
pub mod ignore;
pub mod index;
pub mod line;
pub mod merge;
pub mod official;
pub mod package;
pub mod package_index;
pub mod pin;
pub mod reachability;
pub mod recovery;
pub mod refs;
pub mod remote;
pub mod repository;
pub mod sideline;
pub mod signing;
pub mod timetable;
pub mod tree;
pub mod view;
pub mod worktree;

pub use addon::{
    AddonCommand, AddonError, AddonOutcome, MethodError, MethodHandler, SessionOptions,
};
pub use addon_api::{AddonApi, ApiError};
pub use addon_apply::{
    apply, list as list_applies, prune as prune_applies, rollback, ApplyContext, ApplyEntry,
    PruneReport, APPLY_TIMEOUT_SECS,
};
pub use addon_cache::{AddonCache, CacheMetadata, CachedAddon, CachedAddonView};
pub use addon_grant::{Capability, GrantEntry, GrantIdentity, GrantState, GrantStore, Grants};
pub use addon_index::{AddonIndex, GlobalIndex, HostTrust, IndexError};
pub use branchline::{
    BranchlineConfig, BranchlineEntry, BranchlineSidelineEntry, BranchlineSidelines, Branchlines,
};
pub use device_config::{device_config_path, DeviceConfig};
pub use diff::{unified_diff, DiffOutput};
pub use error::CoreError;
pub use fsck::{FsckIssue, FsckReport, FsckStats};
pub use index::{Index, IndexEntry};
pub use line::{LineMeta, LineStore};
pub use metro_storage::profile;
pub use metro_storage::Durability;
pub use official::{
    official_allowlist, official_key_map, official_keys, verify_official, OfficialAllowlist,
    OfficialKey, OfficialKeyStatus, OfficialStatus,
};
pub use package::{
    BuiltPackage, ExtractedPackage, InstallOptions, InstallOutcome, InstalledPackage,
    InstalledPackageRecord, InstalledPackageView, PackageManager, PackageRegistry,
    PackageVerification,
};
pub use pin::{PinEntry, PinStore};
pub use reachability::{Reachability, ReachabilityError, Root, RootKind, Roots};
pub use refs::Ref;
pub use repository::{
    AddReport, ChangeKind, CommitSummary, CorruptPruneReport, DeltaMode, GcReport,
    IndexRebaseOptions, IndexRebaseReport, IndexRebaseStrategy, LogEntry, MergeOutcome,
    MergeReport, MergeState, Repository, SidelineGcEntry, SidelineGcReport, Status, StatusEntry,
};
pub use sideline::{PackMeta, SidelineEntry, Sidelines};
pub use signing::{CommitVerification, GeneratedKey, KeyRecord, KeyStore};
pub use timetable::{ErrorObject, Message as TimetableMessage, Sender, TimetableError};
pub use view::View;
