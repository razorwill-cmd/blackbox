//! An optional limit on the project's stored history (`.blackbox`'s database
//! and file contents). Past it, request and response bodies are stored as a
//! size placeholder, so recording stays small; checkpoints, metadata and
//! token usage are still stored, so restore keeps working and the agent is
//! never blocked. Free space with garbage collection to record bodies again.
//!
//! The size is measured in the background every [`MEASURE_EVERY`], so a
//! burst of traffic can pass the limit by what arrives in that time.
use std::{
    sync::{
        Arc, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use blackbox_store::Store;
use serde_json::{Value, json};

/// How often the stored history is measured.
pub const MEASURE_EVERY: Duration = Duration::from_secs(10);
/// The smallest quota accepted.
pub const MIN_STORAGE_QUOTA: u64 = 64 * 1024 * 1024;

pub(crate) struct Quota {
    limit: u64,
    used: AtomicU64,
    measured: AtomicBool,
    omitted: AtomicU64,
}

/// What `/api/recorder` reports about the quota.
pub struct QuotaStats {
    pub quota_bytes: u64,
    /// `None` until the first measurement finishes.
    pub stored_bytes: Option<u64>,
    pub omitted: u64,
}

impl Quota {
    pub fn new(limit: u64) -> Arc<Self> {
        Arc::new(Self {
            limit,
            used: AtomicU64::new(0),
            measured: AtomicBool::new(false),
            omitted: AtomicU64::new(0),
        })
    }

    /// Whether new bodies should be left out.
    pub fn over(&self) -> bool {
        self.measured.load(Ordering::Acquire) && self.used.load(Ordering::Relaxed) >= self.limit
    }

    pub fn record(&self, used: u64) {
        self.used.store(used, Ordering::Relaxed);
        self.measured.store(true, Ordering::Release);
    }

    /// The placeholder stored instead of a body while over the quota.
    pub fn placeholder(&self, bytes: u64) -> Value {
        self.omitted.fetch_add(1, Ordering::Relaxed);
        json!({"omitted": "storage quota reached; body not recorded", "bytes": bytes})
    }

    pub fn stats(&self) -> QuotaStats {
        QuotaStats {
            quota_bytes: self.limit,
            stored_bytes: self
                .measured
                .load(Ordering::Acquire)
                .then(|| self.used.load(Ordering::Relaxed)),
            omitted: self.omitted.load(Ordering::Relaxed),
        }
    }

    /// Measure now and then every [`MEASURE_EVERY`] until the quota is dropped.
    pub fn watch(self: &Arc<Self>, store: Store) {
        let quota: Weak<Self> = Arc::downgrade(self);
        tokio::spawn(async move {
            loop {
                let measured = store.storage_stats().await;
                let Some(quota) = quota.upgrade() else { return };
                match measured {
                    Ok(stats) => quota.record(stats.database_bytes + stats.object_bytes),
                    Err(error) => tracing::warn!(%error, "could not measure stored history"),
                }
                drop(quota);
                tokio::time::sleep(MEASURE_EVERY).await;
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_is_left_out_until_measured_over_the_limit() {
        let quota = Quota::new(100);
        assert!(!quota.over());
        assert_eq!(quota.stats().stored_bytes, None);
        quota.record(99);
        assert!(!quota.over());
        quota.record(100);
        assert!(quota.over());
        let placeholder = quota.placeholder(5);
        assert_eq!(placeholder["bytes"], 5);
        assert_eq!(quota.stats().omitted, 1);
        quota.record(10);
        assert!(!quota.over(), "freeing space resumes recording");
    }
}
