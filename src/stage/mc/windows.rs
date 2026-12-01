//! What each fallback behind the primary compile is allowed to spend.
//!
//! Every stage runs to the run's own deadline, and the next one starts only
//! when a stage fails before it (memory, a refusal, a blow-up), never because
//! a reserve for a later stage came due. The one exception is the bisection
//! retry when the unreduced retry follows it: a retry that does not run out
//! of memory would otherwise take the time the unreduced retry needs.

use std::time::{Duration, Instant};

/// A stage's window when the run has no wall at all, so that an unbounded run
/// still does not let one fallback eat the whole cascade.
const NO_LIMIT_STAGE_WINDOW: Duration = Duration::from_millis(250_000);

/// The bisection retry's share of the declared limit when the unreduced retry
/// runs after it.
const BISECT_RETRY_SHARE: f64 = 0.25;

/// Where a fallback entered at `now` stops: the run's deadline, or
/// [`NO_LIMIT_STAGE_WINDOW`] from now when the run has none.
pub(super) fn stage_deadline(program_deadline: Option<Instant>, now: Instant) -> Instant {
    program_deadline.unwrap_or(now + NO_LIMIT_STAGE_WINDOW)
}

/// Where the bisection retry entered at `now` stops. When the unreduced retry
/// follows it (`unreduced_follows`), [`BISECT_RETRY_SHARE`] of the declared
/// limit `time_limit_ms` from now, never past the run's deadline; otherwise,
/// as every other stage, [`stage_deadline`].
pub(super) fn bisect_retry_deadline(
    time_limit_ms: Option<u64>,
    program_deadline: Option<Instant>,
    unreduced_follows: bool,
    now: Instant,
) -> Instant {
    let until = stage_deadline(program_deadline, now);
    match time_limit_ms {
        Some(total_ms) if unreduced_follows => {
            until.min(now + Duration::from_millis((total_ms as f64 * BISECT_RETRY_SHARE) as u64))
        }
        _ => until,
    }
}

#[cfg(test)]
#[path = "tests/windows.rs"]
mod tests;
