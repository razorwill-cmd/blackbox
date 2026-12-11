//! One byte budget shared by everything the recorder holds in memory: buffered
//! inference uploads, inspection copies, queued capture chunks, and bodies
//! being decoded and parsed for storage.
//!
//! Reservations are RAII permits held until the memory they stand for is
//! freed. No wait on the budget is unbounded: stream chunks never wait (the
//! copy is dropped and marked omitted), uploads wait a bounded time and then
//! get 503, and finalizers wait a bounded time and then store a placeholder.
//! Because every wait ends, no cycle of tasks waiting on each other can hang.
//!
//! The figures are accounting, not a process RSS limit: allocator overhead,
//! HTTP library buffers and parse expansion beyond the estimates add to it.
use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use serde::Serialize;
use tokio::{
    sync::{OwnedSemaphorePermit, Semaphore},
    time::Instant,
};

/// Default budget, and the smallest accepted: two maximum-size inference
/// requests (64 MiB each) must be able to coexist.
pub const DEFAULT_MEMORY_BUDGET: u64 = 512 * 1024 * 1024;
pub const MIN_MEMORY_BUDGET: u64 = 128 * 1024 * 1024;

/// How long an inference upload may wait for budget before 503.
pub(crate) const ADMISSION_WAIT: Duration = Duration::from_secs(10);
/// How long a finished capture may wait for budget before a placeholder is stored.
pub(crate) const FINALIZE_WAIT: Duration = Duration::from_secs(30);

/// Parsed JSON and its re-serialization are reserved at this multiple of the
/// decoded size. Typical request and response bodies are mostly strings.
const PARSE_FACTOR: u64 = 3;
/// Compressed bodies first reserve for this expansion ratio, and grow up to the
/// decoded-size limit only if they actually need it.
const EXPANSION_GUESS: u64 = 10;

#[derive(Clone)]
pub(crate) struct Budget(Arc<Inner>);

struct Inner {
    semaphore: Arc<Semaphore>,
    total: u64,
    high_water: AtomicU64,
    omitted_budget: AtomicU64,
    omitted_queue: AtomicU64,
    rejected_uploads: AtomicU64,
}

/// What `/api/recorder` reports.
#[derive(Debug, Serialize)]
pub struct BudgetStats {
    pub budget_bytes: u64,
    pub reserved_bytes: u64,
    pub high_water_bytes: u64,
    /// Captures recorded as a placeholder because the budget was exhausted.
    pub omitted_for_budget: u64,
    /// Captures recorded as a placeholder because one stream's queue overflowed.
    pub omitted_for_queue: u64,
    /// Inference uploads refused with 503 while waiting for budget.
    pub rejected_uploads: u64,
}

/// A reservation of `bytes()` budget, released when dropped.
#[derive(Default)]
pub(crate) struct Reservation {
    permit: Option<OwnedSemaphorePermit>,
}

impl Reservation {
    pub fn bytes(&self) -> u64 {
        self.permit.as_ref().map_or(0, |p| p.num_permits() as u64)
    }

    pub fn merge(&mut self, other: Reservation) {
        match (&mut self.permit, other.permit) {
            (Some(mine), Some(theirs)) => mine.merge(theirs),
            (mine @ None, theirs) => *mine = theirs,
            (_, None) => {}
        }
    }

    pub fn release(&mut self) {
        self.permit = None;
    }
}

impl std::fmt::Debug for Reservation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Reservation({} bytes)", self.bytes())
    }
}

impl Budget {
    pub fn new(total: u64) -> Self {
        let permits = usize::try_from(total)
            .unwrap_or(usize::MAX)
            .min(Semaphore::MAX_PERMITS);
        Self(Arc::new(Inner {
            semaphore: Arc::new(Semaphore::new(permits)),
            total: permits as u64,
            high_water: AtomicU64::new(0),
            omitted_budget: AtomicU64::new(0),
            omitted_queue: AtomicU64::new(0),
            rejected_uploads: AtomicU64::new(0),
        }))
    }

    fn reserved(&self) -> u64 {
        self.0.total - self.0.semaphore.available_permits() as u64
    }

    fn wrap(&self, permit: OwnedSemaphorePermit) -> Reservation {
        self.0
            .high_water
            .fetch_max(self.reserved(), Ordering::Relaxed);
        Reservation {
            permit: Some(permit),
        }
    }

    /// A request for more than the whole budget can never be met; callers
    /// that already hold `held` bytes can get at most the rest.
    fn clamp(&self, bytes: u64, held: u64) -> u32 {
        bytes
            .min(self.0.total.saturating_sub(held))
            .min(u32::MAX as u64) as u32
    }

    /// Reserve now or not at all.
    pub fn try_reserve(&self, bytes: u64) -> Option<Reservation> {
        if bytes == 0 {
            return Some(Reservation::default());
        }
        let permit = self
            .0
            .semaphore
            .clone()
            .try_acquire_many_owned(self.clamp(bytes, 0))
            .ok()?;
        Some(self.wrap(permit))
    }

    /// Reserve up to `bytes` (less if `held` plus `bytes` exceeds the
    /// budget), waiting until `deadline`.
    pub async fn reserve_until(
        &self,
        bytes: u64,
        held: u64,
        deadline: Instant,
    ) -> Option<Reservation> {
        let wanted = self.clamp(bytes, held);
        if wanted == 0 {
            return Some(Reservation::default());
        }
        let acquire = self.0.semaphore.clone().acquire_many_owned(wanted);
        match tokio::time::timeout_at(deadline, acquire).await {
            Ok(Ok(permit)) => Some(self.wrap(permit)),
            _ => None,
        }
    }

    pub fn note_omitted_budget(&self) {
        self.0.omitted_budget.fetch_add(1, Ordering::Relaxed);
    }

    pub fn note_omitted_queue(&self) {
        self.0.omitted_queue.fetch_add(1, Ordering::Relaxed);
    }

    pub fn note_rejected_upload(&self) {
        self.0.rejected_uploads.fetch_add(1, Ordering::Relaxed);
    }

    pub fn stats(&self) -> BudgetStats {
        BudgetStats {
            budget_bytes: self.0.total,
            reserved_bytes: self.reserved(),
            high_water_bytes: self.0.high_water.load(Ordering::Relaxed),
            omitted_for_budget: self.0.omitted_budget.load(Ordering::Relaxed),
            omitted_for_queue: self.0.omitted_queue.load(Ordering::Relaxed),
            rejected_uploads: self.0.rejected_uploads.load(Ordering::Relaxed),
        }
    }
}

/// Bytes to reserve for decoding and parsing a body of `wire` bytes, given a
/// decoded-size allowance (0 when the body is not encoded). The wire bytes
/// themselves are counted by the caller.
pub(crate) fn inspection_estimate(wire: u64, decoded_allowance: u64, encoded: bool) -> u64 {
    let decoded = if encoded { decoded_allowance } else { wire };
    decoded_allowance.saturating_add(decoded.saturating_mul(PARSE_FACTOR))
}

/// First decoded-size allowance for an encoded body of `wire` bytes.
pub(crate) fn first_allowance(wire: u64, limit: u64) -> u64 {
    wire.saturating_mul(EXPANSION_GUESS)
        .saturating_add(64 * 1024)
        .min(limit)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn reservations_are_released_on_drop_and_bounded_waits_end() {
        let budget = Budget::new(1000);
        let mut held = budget.try_reserve(600).unwrap();
        assert!(budget.try_reserve(500).is_none());
        let soon = Instant::now() + Duration::from_millis(50);
        assert!(budget.reserve_until(500, 0, soon).await.is_none());
        // Asking for more than exists is clamped to what can ever be free.
        held.merge(budget.try_reserve(400).unwrap());
        assert_eq!(budget.stats().reserved_bytes, 1000);
        assert_eq!(held.bytes(), 1000);
        drop(held);
        assert_eq!(budget.stats().reserved_bytes, 0);
        assert_eq!(budget.stats().high_water_bytes, 1000);
        let whole = budget.try_reserve(5000).unwrap();
        assert_eq!(whole.bytes(), 1000);
        // A holder can always obtain the remainder, never more.
        let rest = Instant::now() + Duration::from_millis(50);
        drop(whole);
        let first = budget.try_reserve(700).unwrap();
        let second = budget.reserve_until(900, 700, rest).await.unwrap();
        assert_eq!(second.bytes(), 300);
        drop((first, second));
        assert_eq!(budget.stats().reserved_bytes, 0);
    }

    #[test]
    fn estimates_grow_with_encoding() {
        assert_eq!(inspection_estimate(100, 0, false), 300);
        assert_eq!(inspection_estimate(100, 1000, true), 4000);
        assert_eq!(first_allowance(10, 1 << 26), 100 + 64 * 1024);
        assert_eq!(first_allowance(1 << 30, 1 << 26), 1 << 26);
    }
}
