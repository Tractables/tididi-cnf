//! The model count's first stage: count the input's models by enumerating
//! them in one solve (`vitri::sat::count_models`), before any preprocessing.
//! It runs only on inputs of at least [`LARGE_CLAUSES`] clauses, where the
//! cascade would spend much of the limit preprocessing a formula that may
//! have few models; smaller inputs go straight to the cascade, which counts
//! them faster than the stage's probe would decide. On a stop the solver is
//! dropped and the cascade runs on the time left.
//!
//! The enumeration commits to its wall only after a short probe. A formula it
//! has not counted by then goes on when the path estimate of its count
//! ([`crate::enumeration::estimate_by_paths`]) fits the model and literal
//! caps and, at the rate the probe ran, the wall left; it then runs for twice
//! the time the estimate needs and up to twice the estimate, and stops once
//! the models the estimate leaves no longer fit that time at the rate it has
//! run. With no estimate it goes on for the whole wall.

use std::time::{Duration, Instant};

use num_bigint::BigUint;
use vitri::cnf::CnfFormula;
use vitri::sat::{Enumeration, EnumerationLimits, EnumerationProgress, count_models};

use crate::stage::Run;

/// The share of the run's time limit the enumeration may spend; 60 s when the
/// run has none.
const WALL_SHARE: f64 = 0.25;

/// The model cap: the support stage's, past which a count is the compile's.
const MAX_MODELS: u64 = super::support_enum::MODEL_CAP;

/// The cap on the blocking clauses' literals, 256 MB of them: a formula whose
/// models need longer clauses than this holds is the compile's.
const MAX_BLOCKING_LITERALS: u64 = 1 << 26;

/// Inputs with fewer clauses than this skip the stage.
const LARGE_CLAUSES: usize = 1 << 21;

/// Inputs with more variables than this are not enumerated: the largest ones
/// tried ran out of memory before they had a count.
const MAX_VARS: u32 = 1 << 21;

/// The share of the run's time limit the probe runs before the stage decides
/// whether to go on, and the share the count's path estimate may spend, each
/// at most a second: every formula the stage does not count pays both.
const PROBE_SHARE: f64 = 0.001;
const ESTIMATE_SHARE: f64 = 0.002;
const PROBE_MAX: Duration = Duration::from_secs(1);
const ESTIMATE_MAX: Duration = Duration::from_secs(1);

/// Most paths the estimate draws, and the cut paths after which it gives up.
const ESTIMATE_PATHS: u32 = 16;
const ESTIMATE_MAX_CUT: u32 = 2;

/// How many times the time the estimate needs at the probe's rate the
/// enumeration may run past the probe, and how many times the estimate it may
/// count before the estimate is taken as disproved.
const GRANT_MARGIN: f64 = 2.0;

/// `share` of the run's time limit, as a duration; `default_ms` when the run
/// has none.
fn share(time_limit_ms: Option<u64>, share: f64, default_ms: u64) -> Duration {
    Duration::from_millis(crate::budget::resolve_scaled(time_limit_ms, share, default_ms, 0, u64::MAX))
}

/// What the probe grants an enumeration that goes on: more wall from now, the
/// tally past which the estimate it was granted on no longer holds, and the
/// estimate itself, for [`Grant::still_fits`].
#[derive(Debug)]
struct Grant {
    extra: Duration,
    ceiling: u64,
    estimate: Option<f64>,
}

impl Grant {
    /// Whether the models the estimate still leaves, at the rate of `models`
    /// in `solving`, fit in `left`. A tally past the estimate leaves the
    /// ceiling to decide.
    fn still_fits(&self, models: u64, solving: Duration, left: Duration) -> bool {
        let Some(estimate) = self.estimate else { return true };
        let rest = estimate - models as f64;
        rest <= 0.0 || models == 0 || rest * solving.as_secs_f64() / models as f64 <= left.as_secs_f64()
    }
}

/// On what terms an enumeration that found `progress` in `enumerated` and has
/// `left` of its wall goes on, given `estimate`, the path estimate of the
/// count when there is one above the tally; `None` stops it. It goes on only
/// when the estimate fits both caps, at the blocking literals a model has
/// taken so far, and the time it needs at the probe's rate fits `left`.
fn grant(progress: EnumerationProgress, enumerated: Duration, left: Duration, estimate: Option<f64>) -> Option<Grant> {
    let models = progress.models;
    let Some(estimate) = estimate else {
        return Some(Grant { extra: left, ceiling: u64::MAX, estimate: None });
    };
    if models == 0 || estimate > MAX_MODELS as f64 {
        return None;
    }
    let literals_per_model = progress.blocking_literals as f64 / models as f64;
    let need = (estimate - models as f64) / (models as f64 / enumerated.as_secs_f64());
    if estimate * literals_per_model > MAX_BLOCKING_LITERALS as f64 || need > left.as_secs_f64() {
        return None;
    }
    Some(Grant {
        extra: left.min(Duration::from_secs_f64(GRANT_MARGIN * need)),
        ceiling: (GRANT_MARGIN * estimate) as u64,
        estimate: Some(estimate),
    })
}

/// The path estimate of the model count of `formula` within `wall`, when it
/// has one above `models`.
fn estimate(formula: &CnfFormula, models: u64, wall: Duration) -> Option<f64> {
    let vars: Vec<tididi::vtree::VarId> = (1..=formula.num_vars()).map(tididi::vtree::VarId).collect();
    crate::enumeration::estimate_by_paths(formula, &vars, ESTIMATE_PATHS, ESTIMATE_MAX_CUT, wall, Some(wall))
        .mean()
        .filter(|&e| e > models as f64)
}

/// The model count of `formula` by enumeration, or `None` when the stage
/// skipped it or stopped first; a large input's stage says which on stderr.
pub(super) fn enumerate_first(run: &Run<'_>, formula: &CnfFormula) -> Option<BigUint> {
    if formula.clauses().len() < LARGE_CLAUSES {
        return None;
    }
    if formula.num_vars() > MAX_VARS {
        eprintln!("[mc] enumeration: skipped ({} variables, more than {MAX_VARS})", formula.num_vars());
        return None;
    }
    let limit = run.config.time_limit_ms;
    let start = Instant::now();
    let probe = share(limit, PROBE_SHARE, 1_000).min(PROBE_MAX);
    let estimate_wall = share(limit, ESTIMATE_SHARE, 2_000).min(ESTIMATE_MAX);
    let limits = EnumerationLimits { max_models: MAX_MODELS, max_blocking_literals: MAX_BLOCKING_LITERALS };
    // The probe runs from the first poll, once the solver holds the formula;
    // the enumeration's own time leaves out the estimate's.
    let mut solving: Option<Instant> = None;
    let mut estimating = Duration::ZERO;
    let mut granted: Option<Grant> = None;
    let mut until = crate::budget::not_past(start + share(limit, WALL_SHARE, 60_000), run.deadline);
    let mut ceiling = u64::MAX;
    let result = count_models(formula, limits, |progress| {
        let now = Instant::now();
        let since = *solving.get_or_insert(now);
        match &granted {
            None if now >= since + probe => {
                let estimate = estimate(formula, progress.models, estimate_wall);
                eprintln!(
                    "[mc] enumeration: probe {} models in {}ms, estimate {}",
                    progress.models,
                    (now - since).as_millis(),
                    estimate.map_or("none".to_owned(), |e| format!("{e:.3e}"))
                );
                let after = Instant::now();
                let Some(given) = grant(progress, now - since, until.saturating_duration_since(after), estimate)
                else {
                    return true;
                };
                estimating = after - now;
                until = after + given.extra;
                ceiling = given.ceiling;
                granted = Some(given);
            }
            Some(given) if !given.still_fits(progress.models, now - since - estimating, until.saturating_duration_since(now)) => {
                eprintln!("[mc] enumeration: the estimate no longer fits at {} models", progress.models);
                return true;
            }
            _ => {}
        }
        progress.models > ceiling || Instant::now() >= until
    });
    let ms = start.elapsed().as_millis();
    match result {
        Enumeration::Exact(count) => {
            eprintln!("[mc] enumeration: exact ({ms}ms)");
            Some(count)
        }
        Enumeration::Stopped { why, progress } => {
            eprintln!(
                "[mc] enumeration: no count: {why:?} ({} models, {} blocking literals, {ms}ms)",
                progress.models, progress.blocking_literals
            );
            None
        }
    }
}

#[cfg(test)]
#[path = "tests/enumerate_first.rs"]
mod tests;
