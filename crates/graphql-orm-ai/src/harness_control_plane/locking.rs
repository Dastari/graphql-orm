use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};

use crate::AiError;

use super::identity::AiHarnessInstanceId;

/// Per-instance single-flight lock registry for harness updates and
/// credential-mutating operations.
///
/// Serializes mutating operations on a given [`AiHarnessInstanceId`] without
/// blocking unrelated instances. Dropping the returned
/// [`AiHarnessInstanceLockGuard`] releases the slot immediately.
#[derive(Debug, Default)]
pub struct AiHarnessInstanceLockRegistry {
    locks: Mutex<BTreeMap<AiHarnessInstanceId, Arc<AsyncMutex<()>>>>,
}

/// Active single-flight lease for one [`AiHarnessInstanceId`].
#[derive(Debug)]
pub struct AiHarnessInstanceLockGuard {
    _guard: OwnedMutexGuard<()>,
}

impl AiHarnessInstanceLockRegistry {
    /// Creates an empty single-flight lock registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Attempts to acquire the exclusive single-flight lock for `instance_id`
    /// without waiting.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::Conflict`] if another update or credential-mutating
    /// operation is already in flight for `instance_id`, or
    /// [`AiError::InvalidConfiguration`] if the internal lock table is poisoned.
    pub fn try_acquire(
        &self,
        instance_id: &AiHarnessInstanceId,
    ) -> Result<AiHarnessInstanceLockGuard, AiError> {
        let slot = {
            let mut locks = self.locks.lock().map_err(|_| {
                AiError::InvalidConfiguration("harness lock registry poisoned".to_owned())
            })?;
            // Opportunistically prune idle locks so unbounded churn cannot accumulate.
            locks.retain(|existing, mutex| existing == instance_id || Arc::strong_count(mutex) > 1);
            Arc::clone(
                locks
                    .entry(instance_id.clone())
                    .or_insert_with(|| Arc::new(AsyncMutex::new(()))),
            )
        };
        let guard = slot.try_lock_owned().map_err(|_| AiError::Conflict)?;
        Ok(AiHarnessInstanceLockGuard { _guard: guard })
    }
}
