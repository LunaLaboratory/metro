#![forbid(unsafe_code)]

//! Crash/failure test support.
//!
//! This crate is a dev-dependency only. The fault hooks live behind the
//! `metro-storage/fault` feature and are never enabled for a release build of
//! `metro-cli`.

use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};

use metro_storage::fault::{self, FaultInjector};
use metro_storage::StorageError;

pub use metro_storage::fault::FaultPoint;

/// Object writes for tests.
///
/// `metro-storage` is read-only (V5): its `ObjectStore::write*` methods were
/// removed. Tests that need seeded objects call the same code production does
/// (`metro-vrw::object`), so they exercise the real write path.
pub trait StoreWriteExt {
    fn write(&self, object: &metro_domain::Object) -> Result<metro_domain::ObjectId, StorageError>;
    fn write_deferred(
        &self,
        object: &metro_domain::Object,
    ) -> Result<metro_domain::ObjectId, StorageError>;
    fn flush_pending_dirs(&self) -> Result<(), StorageError>;
}

impl StoreWriteExt for metro_storage::ObjectStore {
    fn write(&self, object: &metro_domain::Object) -> Result<metro_domain::ObjectId, StorageError> {
        metro_vrw::object::write_object(self, object)
    }

    /// Tests never depend on batched directory fsync, so this writes eagerly.
    fn write_deferred(
        &self,
        object: &metro_domain::Object,
    ) -> Result<metro_domain::ObjectId, StorageError> {
        metro_vrw::object::write_object(self, object)
    }

    fn flush_pending_dirs(&self) -> Result<(), StorageError> {
        Ok(())
    }
}

pub struct FaultPlan {
    point: FaultPoint,
    fired: AtomicBool,
}

impl FaultPlan {
    pub fn new(point: FaultPoint) -> Self {
        Self {
            point,
            fired: AtomicBool::new(false),
        }
    }

    pub fn fired(&self) -> bool {
        self.fired.load(Ordering::SeqCst)
    }
}

impl FaultInjector for FaultPlan {
    fn hit(&self, point: FaultPoint) -> Result<(), StorageError> {
        if point == self.point && !self.fired.swap(true, Ordering::SeqCst) {
            Err(StorageError::Injected(point.as_str()))
        } else {
            Ok(())
        }
    }
}

/// Install a one-shot fault on the current thread and return the plan.
pub fn install(point: FaultPoint) -> Rc<FaultPlan> {
    let plan = Rc::new(FaultPlan::new(point));
    fault::set_injector(Some(plan.clone()));
    plan
}

pub fn clear() {
    fault::clear();
}

/// Abruptly terminate the process at `point`.
///
/// This is the process-level crash hook: no destructors run, no buffered
/// writes are flushed, and the OS closes the file handles. Used by the
/// `process_crash` integration test in a child process.
pub fn install_abort(point: FaultPoint) {
    struct AbortInjector(FaultPoint);

    impl FaultInjector for AbortInjector {
        fn hit(&self, point: FaultPoint) -> Result<(), StorageError> {
            if point == self.0 {
                std::process::exit(134);
            }
            Ok(())
        }
    }

    fault::set_injector(Some(Rc::new(AbortInjector(point))));
}
