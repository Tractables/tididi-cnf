//! The run's time rules: how the driver carves its time limit into the
//! sub-budgets and deadlines it hands down. What the budgeted stages did with
//! them is recorded in [`crate::work`].
//!
//! The budgets are the compiler's policies, since it knows the run's time
//! limit and the stages that need a share of it; vitri receives the resulting
//! deadline and divides it inside a construction itself.

use std::time::{Duration, Instant};

/// `ratio` of the run's time limit clamped to `[min, max]`, or `abs_default`
/// when the run has none.
pub(crate) fn resolve_scaled(
    time_limit_ms: Option<u64>,
    ratio: f64,
    abs_default: u64,
    min: u64,
    max: u64,
) -> u64 {
    time_limit_ms.map_or(abs_default, |wall| ((wall as f64 * ratio) as u64).clamp(min, max))
}

/// Milliseconds left before `deadline`, zero once it has passed; `None` when
/// there is no deadline.
pub(crate) fn left_ms(deadline: Option<Instant>) -> Option<u64> {
    deadline.map(|d| d.saturating_duration_since(Instant::now()).as_millis() as u64)
}

/// `at`, or `deadline` when that comes first: a window's own end, never past
/// the wall of the work it runs inside.
pub(crate) fn not_past(at: Instant, deadline: Option<Instant>) -> Instant {
    deadline.map_or(at, |deadline| at.min(deadline))
}

/// Whether `deadline` has passed: reached at its instant, never in rounded
/// milliseconds, so a remaining fraction still counts. The one test every
/// deadline check makes.
pub(crate) fn deadline_passed(deadline: Option<Instant>) -> bool {
    deadline.is_some_and(|at| Instant::now() >= at)
}

/// A stage boundary or final answer may not cross the whole-run deadline.
pub(crate) fn check_deadline(deadline: Option<Instant>) -> Result<(), crate::Error> {
    if deadline_passed(deadline) {
        Err(crate::Error::Incomplete("no answer: the time limit was reached".to_owned()))
    } else {
        Ok(())
    }
}

/// Temporarily tighten an engine's deadline, retaining an enclosing deadline
/// when this attempt has none or asks for more time. Other limits survive,
/// including a work-clock bound a standalone compiler caller armed.
pub(crate) fn deadline_scope(
    eng: &tididi::Engine,
    deadline: Option<Instant>,
) -> Option<tididi::limits::LimitScope<'_>> {
    let deadline = deadline?;
    Some(eng.limits().edit(|config| config.with_deadline_at_most(deadline)))
}

/// A sub-step's policy budget cut to what is left of `deadline` at `now`;
/// `None` once nothing is left.
///
/// The budgets cut this way are Arjun reductions'. A policy reads the run's
/// declared time limit and cannot see how much of it is left when the stage
/// is reached, and the reducer polls no deadline: it stops at its own budget
/// and nothing else can cut it. So every caller sizing a reduction cuts the
/// policy here, and declines the reduction on `None`.
pub(crate) fn clamped_to_deadline_ms(
    policy_ms: u64,
    deadline: Option<Instant>,
    now: Instant,
) -> Option<u64> {
    let left_ms = deadline.map(|d| d.saturating_duration_since(now).as_millis() as u64);
    let allowed = left_ms.map_or(policy_ms, |left| policy_ms.min(left));
    (allowed > 0).then_some(allowed)
}

/// The only place a program deadline is turned into a vtree-construction
/// deadline, starting now. Every call site that knows the wall calls this
/// rather than deriving a construction deadline of its own. The share is a
/// third of the remaining wall clamped to `[90 s, 900 s]`: the compiler's
/// safety net over the complete vitri construction call.
///
/// `None` in ⇒ `None` out: a run with no wall limit gets no construction
/// deadline. The result is additionally clamped to `program_deadline` — the
/// 90 s floor can exceed a short remaining wall, and a construction deadline
/// past the wall would be meaningless.
pub(crate) fn vtree_deadline(program_deadline: Option<Instant>) -> Option<Instant> {
    let pd = program_deadline?;
    let now = Instant::now();
    let remaining_ms = pd.saturating_duration_since(now).as_millis() as u64;
    let budget = Duration::from_millis(vtree_share_ms(remaining_ms));
    Some(not_past(now + budget, program_deadline))
}

/// The construction share of `wall_ms`: a third, clamped to `[90 s, 900 s]`.
fn vtree_share_ms(wall_ms: u64) -> u64 {
    (wall_ms / 3).clamp(90_000, 900_000)
}

/// How much work a vtree construction may do in a run limited to
/// `time_limit_ms`: the work vitri calibrates to the construction share of the
/// whole limit, never more than the limit. The amount is read off the limit
/// rather than the time left, so a construction stops at the same point on
/// every run of the same input, whatever the machine's load. A run with no
/// limit builds without a bound, as before.
pub(crate) fn construction_budget(time_limit_ms: Option<u64>) -> vitri::config::ConstructionBudget {
    match time_limit_ms {
        Some(limit) => vitri::config::ConstructionBudget::for_wall_ms(vtree_share_ms(limit).min(limit).max(1)),
        None => vitri::config::ConstructionBudget::WholeRemaining,
    }
}

/// The clock vitri's frontend preprocessing measures its phase allowances on
/// in a run limited to `time_limit_ms`: work charges, each allowance clamped
/// to the limit, so preprocessing reduces a formula to the same result on
/// every run, whatever the machine's load. A run with no limit keeps the wall
/// clock, as before.
pub(crate) fn preprocess_clock(time_limit_ms: Option<u64>) -> vitri::config::PreprocessClock {
    match time_limit_ms {
        Some(limit) => vitri::config::PreprocessClock::Deterministic { configured_wall_ms: Some(limit) },
        None => vitri::config::PreprocessClock::WallClock,
    }
}

/// `base` with the time fields of a vitri request in a run limited to
/// `time_limit_ms`: the limit as the declared budget, which sizes vitri's
/// Arjun share and its learned tree; the construction's work budget
/// ([`construction_budget`]); the work clock ([`preprocess_clock`]); and
/// `deadline`, which only stops the request when it passes. Every request
/// that preprocesses or builds a tree is made here, so a tree built after the
/// frontend's is sized by the limit, as the frontend's is, and not by the wall
/// left. A run with no limit keeps the declared budget and the clock `base`
/// has.
pub(crate) fn timed(base: &vitri::RunConfig, time_limit_ms: Option<u64>, deadline: Option<Instant>) -> vitri::RunConfig {
    let mut config = vitri::RunConfig {
        deadline,
        construction_budget: construction_budget(time_limit_ms),
        ..base.clone()
    };
    if time_limit_ms.is_some() {
        config.budget_ms = time_limit_ms;
        config.preprocess_clock = preprocess_clock(time_limit_ms);
    }
    config
}

/// The time limit at which vitri's implied-clause pass gets the allowance
/// asked for.
const IMPLICATES_AT_MS: u64 = 120_000;

/// The implied-clause pass's allowance in a run limited to `time_limit_ms`:
/// `ms`, the allowance asked for at a 120 s limit, grown by the square root
/// of how much longer the limit is, so a one-hour run gets about 5.5 times as
/// much. A shorter limit, or none, keeps `ms`.
pub(crate) fn implicates_ms(ms: u64, time_limit_ms: Option<u64>) -> u64 {
    match time_limit_ms {
        // The float-to-int cast saturates.
        Some(limit) if limit > IMPLICATES_AT_MS => (ms as f64 * (limit as f64 / IMPLICATES_AT_MS as f64).sqrt()) as u64,
        _ => ms,
    }
}

#[cfg(test)]
#[path = "tests/budget.rs"]
mod tests;
