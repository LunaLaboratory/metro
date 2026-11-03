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
