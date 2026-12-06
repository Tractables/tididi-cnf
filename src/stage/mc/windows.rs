//! What each fallback behind the primary compile is allowed to spend.
//!
//! Every stage runs to the run's own deadline, unbounded when the run has
//! none, and the next one starts only when a stage fails before it (memory, a
//! refusal, a blow-up), never because a reserve for a later stage came due.
//! The one exception is the bisection retry when the unreduced retry follows
//! it: a retry that does not run out of memory would otherwise take the time
//! the unreduced retry needs.

use std::time::{Duration, Instant};

/// The bisection retry's share of the declared limit when the unreduced retry
/// runs after it.
const BISECT_RETRY_SHARE: f64 = 0.25;

/// Where the bisection retry entered at `now` stops. When the unreduced retry
/// follows it (`unreduced_follows`), [`BISECT_RETRY_SHARE`] of the declared
/// limit `time_limit_ms` from now, never past the run's deadline; otherwise,
/// as every other stage, the run's deadline.
pub(super) fn bisect_retry_deadline(
    time_limit_ms: Option<u64>,
    program_deadline: Option<Instant>,
    unreduced_follows: bool,
    now: Instant,
) -> Option<Instant> {
    match time_limit_ms {
        Some(total_ms) if unreduced_follows => {
            let share = now + Duration::from_millis((total_ms as f64 * BISECT_RETRY_SHARE) as u64);
            Some(program_deadline.map_or(share, |until| until.min(share)))
        }
        _ => program_deadline,
    }
}

#[cfg(test)]
#[path = "tests/windows.rs"]
mod tests;
