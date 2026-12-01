//! The first compile of the model count and the fallbacks behind it, as one
//! table per cascade read by one loop.
//!
//! The first compile runs on Arjun's kept reduction ([`count_primary`]) or,
//! when vitri kept none, on the simplified formula
//! ([`count_without_reduction`]). When it fails, [`count_with_recovery`] runs
//! the rows of [`KEPT`] or [`NOT_KEPT`] in order, the first that answers ends
//! the count, and Shannon split follows when none does. A row is a
//! [`Fallback`]: [`Fallback::runs`] says when it is skipped,
//! [`Fallback::window`] what it may spend (the arithmetic is in `windows`),
//! and [`Fallback::count`] what it does. Every row that answers folds its own
//! `2^k` multiplier before returning, so the count leaving this module is
//! always in the space of the formula it was handed.

use std::time::{Duration, Instant};

use vitri::bundle::{FrontendRetryConfig, FrontendSession};
use vitri::cnf::CnfFormula;
use crate::budget::not_past;
use crate::compile::release_failed_compile;
use crate::config::Config;
use crate::frontend::record::ArjunReduction;
use crate::frontend::{FrontendVtree, McFrontendAttempt, mc_frontend_attempt};
use crate::output::AnsweredBy;
use crate::stage::{PORTFOLIO_VTREE_SPEC, RETRY_VTREE_SPEC, Run, bisect_retry_applies};
use crate::vtree::VtreeBuild;

use super::windows::{
    bisect_retry_deadline, monotone_reduction_window, no_sbva_retry_window, primary_compile_deadline,
    unreduced_retry_window,
};
use super::attempt::{Stopped, attempt_from_vitri_build, attempt_on, count_attempt, count_reduced};
use super::recovery::{Counted, Recovered, Route, count_with_recovery};
use super::support_enum::{EnumOutcome, ProbeMode, support_enum_stage};

/// A fallback behind the first compile: one row of [`KEPT`] or [`NOT_KEPT`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fallback {
    /// The kept reduction once more, on vitri's hypergraph bisection,
    /// [`RETRY_VTREE_SPEC`], when [`bisect_retry_applies`], as the plain
    /// compile retries a compile that ran out of memory. The portfolio scores
    /// its candidates without compiling on them, and the candidates it ranks
    /// close tend to run out of memory together, while the bisection, which
    /// keeps each clause's variables together, compiles some of those
    /// formulas in a fraction of the memory.
    BisectRetry,
    /// The run's input reduced again through a fresh frontend with vitri's
    /// DVE, gate detection and SBVA off, compiled on the bisection tree, when
    /// [`arm_no_sbva_retry`] armed it and SBVA ran. SBVA can rewrite the
    /// input into a shape whose diagram grows until recovery, and on a
    /// formula at the edge of the memory cap the variables DVE takes out
    /// change Arjun's output and the tree enough to decide whether the
    /// compile fits; the route without both is the other draw.
    NoSbvaRetry,
    /// Support enumeration over the independent support of the kept
    /// reduction. Under [`ProbeMode::Resume`], only behind an enumeration
    /// that deferred.
    SupportEnum(ProbeMode),
    /// The formula the kept reduction came from, compiled as it is on the
    /// portfolio's tree. Arjun's reduction can make the diagram grow until it
    /// runs out of memory while the unreduced formula compiles cheaply, and
    /// Shannon split does not help that class (each cofactor is reduced again
    /// and grows the same way), so this runs before it. Skipped when the
    /// reduction is [`the_same_formula`]: the retry would compile again what
    /// just failed, on the tree the portfolio picks again.
    UnreducedRetry,
    /// On a formula Arjun skipped as monotone, the reduction it skipped,
    /// asked of the frontend session, compiled on the tree vitri built for it
    /// unless it is no smaller than the formula. The skip is the better start
    /// on most monotone formulas, whose unreduced compile answers sooner than
    /// Arjun would finish; on some, only the reduction's compile finishes.
    MonotoneReduction,
}

/// The fallbacks behind the first compile of Arjun's kept reduction. The
/// enumeration is listed twice: a probe that has disproved its estimate
/// defers it behind the unreduced retry, and it resumes on what that leaves.
const KEPT: [Fallback; 5] = [
    Fallback::BisectRetry,
    Fallback::NoSbvaRetry,
    Fallback::SupportEnum(ProbeMode::DeferWhenDisproved),
    Fallback::UnreducedRetry,
    Fallback::SupportEnum(ProbeMode::Resume),
];

/// The fallback behind the first compile when vitri kept no reduction: the
/// monotone reduction.
const NOT_KEPT: [Fallback; 1] = [Fallback::MonotoneReduction];

/// What a row may spend: it stops at `until`, `None` when the run has no
/// wall, and announces `reserve`.
#[derive(Clone, Copy)]
struct Window {
    until: Option<Instant>,
    reserve: Duration,
}

/// What the rows of one cascade read, and what a row leaves the rows after
/// it.
struct Cascade<'a, 's> {
    run: Run<'a>,
    /// The formula the count is for.
    formula: &'a CnfFormula,
    /// Arjun's kept reduction of `formula`, which the first compile ran on.
    kept: Option<&'a ArjunReduction>,
    /// The portfolio's winner the first compile ran on, by its spec.
    pick: Option<&'a str>,
    /// The first compile's own deadline, when it was armed.
    primary_deadline: Option<Instant>,
    /// Why the first compile gave no count.
    stopped: Option<&'a Stopped>,
    /// The run's input for [`Fallback::NoSbvaRetry`], when it is armed.
    no_sbva: Option<&'a NoSbvaRoute<'a>>,
    /// The frontend session that produced `formula`.
    session: Option<&'a FrontendSession<'s>>,
    /// Whether Arjun skipped `formula` as monotone.
    monotone: bool,
    /// How an enumeration that did not count ended.
    enumerated: Option<EnumOutcome>,
}

impl<'a, 's> Cascade<'a, 's> {
    /// A cascade on `formula` with nothing held, armed or seen.
    fn new(run: &Run<'a>, formula: &'a CnfFormula) -> Self {
        Cascade {
            run: *run,
            formula,
            kept: None,
            pick: None,
            primary_deadline: None,
            stopped: None,
            no_sbva: None,
            session: None,
            monotone: false,
            enumerated: None,
        }
    }

    /// The rows of `table` in order, each that runs inside its window; the
    /// first that answers ends the cascade.
    fn run(mut self, table: &[Fallback]) -> Option<(Counted, AnsweredBy)> {
        for &row in table {
            if !row.runs(&self) {
                continue;
            }
            let now = Instant::now();
            let Some(window) = row.window(&self, now) else { continue };
            if let Some(counted) = row.count(&mut self, window, now) {
                return Some((counted, row.answered_by()));
            }
        }
        None
    }
}

impl Fallback {
    /// Whether the row runs, by what the cascade holds and has seen. A skip
    /// a reader chasing a lost instance needs says so on stderr.
    fn runs(self, cx: &Cascade<'_, '_>) -> bool {
        match self {
            Fallback::BisectRetry => {
                cx.kept.is_some()
                    && bisect_retry_applies(cx.run.config.explicit_vtree(), cx.pick, cx.primary_deadline, Instant::now())
            }
            Fallback::NoSbvaRetry => cx.no_sbva.is_some(),
            Fallback::SupportEnum(ProbeMode::Resume) => cx.enumerated == Some(EnumOutcome::Deferred),
            Fallback::SupportEnum(_) => cx.kept.is_some(),
            Fallback::UnreducedRetry => cx.kept.is_some_and(|ar| {
                let same = the_same_formula(&ar.formula, cx.formula);
                if same {
                    eprintln!(
                        "[mc] unreduced-retry: skipped — the reduction ({}v/{}c) removed no variable from the formula ({}v/{}c)",
                        ar.formula.num_vars(),
                        ar.formula.clauses().len(),
                        cx.formula.num_vars(),
                        cx.formula.clauses().len(),
                    );
                }
                !same
            }),
            Fallback::MonotoneReduction => cx.monotone,
        }
    }

    /// The row's window, opened at `now`; `None` when too little time is left
    /// for it.
    fn window(self, cx: &Cascade<'_, '_>, now: Instant) -> Option<Window> {
        let (program, time_limit_ms) = (cx.run.deadline, cx.run.config.time_limit_ms);
        let reserved = |reserve| Window { until: Some(not_past(now + reserve, program)), reserve };
        match self {
            Fallback::BisectRetry => {
                let until = bisect_retry_deadline(cx.primary_deadline, program, time_limit_ms, now);
                let reserve = until.map_or(Duration::ZERO, |until| until.saturating_duration_since(now));
                until.is_none_or(|until| now < until).then_some(Window { until, reserve })
            }
            Fallback::NoSbvaRetry => no_sbva_retry_window(time_limit_ms, program, now).map(reserved),
            Fallback::UnreducedRetry => unreduced_retry_window(cx.primary_deadline, program, now).map(reserved),
            Fallback::MonotoneReduction => {
                let window = monotone_reduction_window(program, now).map(reserved);
                if window.is_none() {
                    eprintln!("[mc] monotone-reduction: skipped — too little time is left to reduce and compile");
                }
                window
            }
            // The enumeration plans its own share of the run's wall.
            Fallback::SupportEnum(_) => Some(Window { until: program, reserve: Duration::ZERO }),
        }
    }

    /// Run the row inside `window`, opened at `now`: the count, in the space
    /// of the cascade's formula, or `None` when it did not answer.
    fn count(self, cx: &mut Cascade<'_, '_>, window: Window, now: Instant) -> Option<Counted> {
        let run = cx.run;
        match self {
            Fallback::BisectRetry => {
                let ar = cx.kept?;
                eprintln!(
                    "[mc] bisect-retry: the compile on {} failed ({}); compiling the reduction once more on \
                     {RETRY_VTREE_SPEC} ({})",
                    cx.pick.unwrap_or(run.config.vtree_spec()),
                    cx.stopped.map_or_else(|| "no reason given".to_owned(), Stopped::to_string),
                    window.until.map_or_else(|| "no time limit".to_owned(), |_| format!("{}s left", window.reserve.as_secs())),
                );
                let attempt = attempt_on(&run, &ar.formula, RETRY_VTREE_SPEC, ar.lift_pow2, window.until)?;
                let counted = count_attempt(&run, attempt, window.until).ok()?;
                eprintln!("[mc] bisect-retry: counted in {}ms", now.elapsed().as_millis());
                Some(counted)
            }
            Fallback::NoSbvaRetry => no_sbva_retry_without_dve(&run, cx.no_sbva?, window, now),
            Fallback::SupportEnum(mode) => {
                let ar = cx.kept?;
                let work = &run.config.vtree_time;
                match support_enum_stage(&ar.formula, &ar.support, ar.lift_pow2, run.deadline, work, mode) {
                    EnumOutcome::Counted(count) => Some((count, 0)),
                    ended => {
                        cx.enumerated = Some(ended);
                        None
                    }
                }
            }
            Fallback::UnreducedRetry => unreduced_retry(cx, window, now),
            Fallback::MonotoneReduction => monotone_reduction(cx, window),
        }
    }

    fn answered_by(self) -> AnsweredBy {
        match self {
            Fallback::BisectRetry => AnsweredBy::BisectRetry,
            Fallback::NoSbvaRetry => AnsweredBy::NoSbvaRetry,
            Fallback::SupportEnum(_) => AnsweredBy::SupportEnumeration,
            Fallback::UnreducedRetry => AnsweredBy::UnreducedRetry,
            Fallback::MonotoneReduction => AnsweredBy::MonotoneReduction,
        }
    }
}

/// A Shannon cofactor's count, in both cascades, on `route`. As it stands:
/// one compile on the portfolio's tree for it, as the unreduced retry
/// compiles the input. Reduced: taken the way the input's is, through the
/// run's frontend, vitri's preprocessing, then the compile on the vtree vitri
/// pairs with its reduction, with no implied clauses, the reduction's lift
/// folded, so the count is in the cofactor's space. A cofactor the
/// preprocessing settles needs no compile; a frontend or a tree construction
/// that fails starts none ([`Stopped::NotStarted`]). The run's wall bounds
/// both.
pub(super) fn count_cofactor(run: &Run<'_>, form: &CnfFormula, route: Route) -> Result<Counted, Stopped> {
    if route == Route::AsItStands {
        // A failed compile's scratch and dirty pages go back first, as before
        // any compile that follows a failed one.
        release_failed_compile(run.eng);
        eprintln!(
            "[mc] shannon-split: compiling the cofactor as it stands: {}v/{}c",
            form.num_vars(),
            form.clauses().len(),
        );
        let Some(attempt) = attempt_on(run, form, PORTFOLIO_VTREE_SPEC, 0, run.deadline) else {
            return Err(Stopped::not_started(run));
        };
        return count_attempt(run, attempt, run.deadline);
    }
    let counted = crate::frontend::with_mc_frontend(
        form,
        run.config,
        run.deadline,
        crate::frontend::TreeFor::Recovery,
        |attempt, _| {
            let prepared = attempt.preprocessed;
            let lift_pow2 = prepared.count_lift.total_pow2();
            eprintln!(
                "[mc] shannon-split: compiling a cofactor: {}v/{}c reduced to {}v/{}c, lift=2^{lift_pow2}",
                form.num_vars(),
                form.clauses().len(),
                prepared.reduced.num_vars(),
                prepared.reduced.clauses().len(),
            );
            count_reduced(run, prepared.reduced, attempt.vtree, lift_pow2, run.deadline)
        },
    );
    counted.unwrap_or_else(|error| {
        eprintln!("[mc] shannon-split: vitri's frontend failed on a cofactor: {error}");
        Err(Stopped::not_started(run))
    })
}

/// Whether the no-SBVA retry may run behind the primary compile: the input is
/// coloring-like, as vitri's structure profile reads it, and vitri's SBVA
/// policy is on. Says so on stderr when it is.
pub(super) fn arm_no_sbva_retry(config: &Config) -> bool {
    let Some(profile) = config.source_structure_profile.filter(|profile| profile.coloring_like) else {
        return false;
    };
    if config.vitri.arjun.sbva != vitri::preprocess::ArjunSbva::On {
        return false;
    }
    eprintln!(
        "[mc] no-sbva-retry: armed (coloring-like input: occ_cv={:.4} width_cv={:.4})",
        profile.var_occurrence_cv, profile.clause_width_cv,
    );
    true
}

/// The run's input and the simplify chain's lift, for
/// [`Fallback::NoSbvaRetry`], which re-reduces the input with vitri's DVE
/// off.
pub(super) struct NoSbvaRoute<'a> {
    pub(super) input: &'a CnfFormula,
    pub(super) simplify_pow2: u32,
}

/// [`Fallback::NoSbvaRetry`], opened at `now`. The count comes back in the
/// input's space and is returned in the simplified formula's, as every row
/// of [`KEPT`] returns it.
fn no_sbva_retry_without_dve(run: &Run<'_>, route: &NoSbvaRoute<'_>, window: Window, now: Instant) -> Option<Counted> {
    eprintln!(
        "[mc] no-sbva-retry: re-reducing the input without DVE or SBVA and recompiling on {} \
         for up to {}s before the fallbacks after it and Shannon split",
        RETRY_VTREE_SPEC,
        window.reserve.as_secs(),
    );
    let arjun_budget = vitri::config::ArjunBudget::derived_duration(run.config.time_limit_ms).min(window.reserve / 2);
    let input = route.input;
    let counted = crate::frontend::with_mc_frontend_adjusted(
        input,
        run.config,
        window.until,
        crate::frontend::TreeFor::Recovery,
        |config| {
            // vitri refuses a simplify policy under a disabled simplify stage.
            if config.stages.simplify {
                config.simplify.dve = None;
                config.simplify.detect_gates = false;
            }
            config.arjun.sbva = vitri::preprocess::ArjunSbva::Off;
            config.arjun_budget = vitri::config::ArjunBudget::Exact(arjun_budget);
            config.vtree_spec = RETRY_VTREE_SPEC.to_owned();
        },
        |attempt, _| {
            let prepared = attempt.preprocessed;
            let lift_pow2 = prepared.count_lift.total_pow2();
            eprintln!(
                "[mc] no-sbva-retry: arjun reduced in {}ms — {}v/{}c → {}v/{}c, lift=2^{lift_pow2}",
                prepared.telemetry.arjun_ms.unwrap_or(prepared.telemetry.total_ms),
                input.num_vars(),
                input.clauses().len(),
                prepared.reduced.num_vars(),
                prepared.reduced.clauses().len(),
            );
            count_reduced(run, prepared.reduced, attempt.vtree, lift_pow2, window.until).ok()
        },
    );
    let (count, peak_pairs) = counted.unwrap_or_else(|error| {
        eprintln!("[mc] no-sbva-retry: vitri's frontend failed ({error}) — leaving the formula to the next fallback");
        None
    })?;
    // The input's count is the simplified formula's times 2^simplify_pow2, so
    // a count with fewer trailing zeros is a wrong count, never returned.
    if count.trailing_zeros().is_some_and(|zeros| zeros < u64::from(route.simplify_pow2)) {
        eprintln!("[mc] no-sbva-retry: the count is not a multiple of the simplify lift — discarded");
        return None;
    }
    eprintln!("[mc] no-sbva-retry: counted in {}ms", now.elapsed().as_millis());
    Some((count >> route.simplify_pow2, peak_pairs))
}

/// [`Fallback::UnreducedRetry`], opened at `now`. Fires whether or not the
/// primary deadline armed: at short limits there is no reserved tail, and the
/// retry still has to run ahead of Shannon split rather than after it.
fn unreduced_retry(cx: &Cascade<'_, '_>, window: Window, now: Instant) -> Option<Counted> {
    let (run, program) = (&cx.run, cx.run.deadline);
    if let Some(primary) = cx.primary_deadline {
        // The window, and the two numbers it is drawn from: the tail the
        // primary deadline reserved at the top of the run, and the wall the
        // run actually has left here. They differ by however early the
        // primary compile quit, which is the whole reason this stage stopped
        // getting the wall it needs, so a reader chasing a lost instance can
        // see the split without reconstructing it from timestamps.
        eprintln!(
            "[mc] unreduced-retry: compiling the unreduced formula on {} for up \
             to {}s before Shannon split (reserved {}s, {}s left)",
            PORTFOLIO_VTREE_SPEC,
            window.reserve.as_secs(),
            program.map_or(0, |program| program.saturating_duration_since(primary).as_secs()),
            program.map_or(0, |program| program.saturating_duration_since(now).as_secs()),
        );
    } else {
        eprintln!(
            "[mc] unreduced-retry: compiling the unreduced formula on {} for up \
             to {}s before Shannon split",
            PORTFOLIO_VTREE_SPEC,
            window.reserve.as_secs()
        );
    }
    // The window bounds the retry's vtree construction too, not the looser
    // program deadline. The formula is compiled as it is: no lift to fold.
    let attempt = attempt_on(run, cx.formula, PORTFOLIO_VTREE_SPEC, 0, window.until)?;
    let counted = count_attempt(run, attempt, window.until).ok()?;
    eprintln!("[mc] unreduced-retry: counted");
    Some(counted)
}

/// [`Fallback::MonotoneReduction`]: ask the session for the reduction Arjun
/// skipped, and compile it inside `window` unless it is no smaller than the
/// formula. The retry starts from the session's simplify checkpoint, so only
/// its Arjun lift is folded.
fn monotone_reduction(cx: &Cascade<'_, '_>, window: Window) -> Option<Counted> {
    let stage_deadline = window.until?;
    let (run, formula) = (cx.run, cx.formula);
    eprintln!(
        "[mc] monotone-reduction: Arjun skipped the monotone formula — reducing it and compiling \
         the reduction for up to {}s before Shannon split",
        window.reserve.as_secs(),
    );
    // Arjun gets at most half the window, so the reduction cannot take the
    // compile's share.
    let arjun_budget = vitri::config::ArjunBudget::derived_duration(run.config.time_limit_ms).min(window.reserve / 2);
    let budget = vitri::bundle::RetryBudget::new(stage_deadline, arjun_budget).ok()?;
    let retry = FrontendRetryConfig { arjun_skip_monotone: Some(false), ..FrontendRetryConfig::default() };
    let session = cx.session?;
    let retried = match run.config.vtree_time.count(|| session.retry(budget, &retry)) {
        Ok(Some(retried)) => retried,
        Ok(None) => {
            eprintln!("[mc] monotone-reduction: Arjun kept no reduction — Shannon split next");
            return None;
        }
        Err(error) => {
            eprintln!("[mc] monotone-reduction: vitri's frontend failed ({error}) — Shannon split next");
            return None;
        }
    };
    let McFrontendAttempt { preprocessed, vtree } = mc_frontend_attempt(retried, &run.config.vtree_time);
    let reduced = preprocessed.reduced;
    let arjun_pow2 = preprocessed.count_lift.arjun_pow2;
    eprintln!(
        "[mc] monotone-reduction: arjun reduced in {}ms — {}v/{}c → {}v/{}c, lift=2^{arjun_pow2}",
        preprocessed.telemetry.arjun_ms.unwrap_or(preprocessed.telemetry.total_ms),
        formula.num_vars(),
        formula.clauses().len(),
        reduced.num_vars(),
        reduced.clauses().len(),
    );
    // A reduction no smaller than the formula is the formula whose compile
    // just failed, and the portfolio picks its tree again; compiling it would
    // repeat that compile.
    if matches!(vtree, FrontendVtree::Built(_))
        && reduced.num_vars() >= formula.num_vars()
        && reduced.clauses().len() >= formula.clauses().len()
    {
        eprintln!("[mc] monotone-reduction: the reduction is no smaller — not compiling it again");
        return None;
    }
    let counted = count_reduced(&run, reduced, vtree, arjun_pow2, Some(stage_deadline));
    if let Err(stopped) = &counted {
        eprintln!("[mc] monotone-reduction: the compile of the reduction gave up: {stopped}");
        release_failed_compile(run.eng);
    }
    counted.ok()
}

/// Whether `reduction` leaves the compile `form` itself: as many variables
/// occur in it as in `form`, and as many clauses, as when Arjun finds
/// nothing to eliminate.
fn the_same_formula(reduction: &CnfFormula, form: &CnfFormula) -> bool {
    let occurring = |f: &CnfFormula| crate::formula::occurrence_counts(f, 0).iter().filter(|&&n| n > 0).count();
    reduction.clauses().len() == form.clauses().len() && occurring(reduction) == occurring(form)
}

/// The kept reduction: compile it on the vtree vitri built for it, under
/// [`count_with_recovery`], with [`KEPT`] behind it and Shannon split behind
/// them. `None` when nothing answered; the stage that gave up has said so.
///
/// vitri's own clause-growth policy already discarded the reductions it did not
/// want (they arrive at [`count_without_reduction`]), so this crate runs no
/// second gate. The count returned is in `compile_formula`'s space.
pub(super) fn count_primary(
    run: &Run<'_>,
    compile_formula: &CnfFormula,
    ar: ArjunReduction,
    vtree: VtreeBuild,
    no_sbva: Option<NoSbvaRoute<'_>>,
) -> Option<Recovered> {
    let primary_deadline =
        primary_compile_deadline(run.deadline, run.config.time_limit_ms, no_sbva.is_some(), Instant::now());
    let first = || {
        let primary = attempt_from_vitri_build(ar.formula.clone(), vtree, ar.lift_pow2);
        let counted = count_attempt(run, primary, primary_deadline.or(run.deadline));
        if counted == Err(Stopped::OwnDeadline) {
            eprintln!("[mc] compile: reached its deadline — the fallbacks run on the reserved time");
        }
        counted
    };
    // The tree is named before the compile starts, as the plain compile does,
    // so a run that gives up still says which tree it was on.
    let pick = run.announce_tree("[mc] compile: start", " on ");
    let fallbacks = |stopped: &Stopped| {
        Cascade {
            kept: Some(&ar),
            pick: pick.as_deref(),
            primary_deadline,
            stopped: Some(stopped),
            no_sbva: no_sbva.as_ref(),
            ..Cascade::new(run, compile_formula)
        }
        .run(&KEPT)
    };
    count_with_recovery(run, compile_formula, first, Some(&fallbacks), &Route::ALL, count_cofactor)
}

/// No kept reduction: name the tree, then compile the simplified formula,
/// `formula`, on the vtree vitri built for it, with [`NOT_KEPT`] and Shannon
/// split behind it. `monotone` says Arjun skipped it as monotone; `session`
/// is the frontend session that produced it. `None` when nothing answered.
pub(super) fn count_without_reduction(
    run: &Run<'_>,
    formula: CnfFormula,
    monotone: bool,
    vtree: VtreeBuild,
    session: &FrontendSession<'_>,
) -> Option<Recovered> {
    // Named before the compile starts, as on the primary compile, so a run
    // that gives up still says which tree it was on.
    run.announce_tree("[mc] compile: no kept reduction — compiling the simplified formula", " on ");
    let first = || count_attempt(run, attempt_from_vitri_build(formula.clone(), vtree, 0), run.deadline);
    let fallbacks = |_: &Stopped| {
        Cascade { session: Some(session), monotone, ..Cascade::new(run, &formula) }.run(&NOT_KEPT)
    };
    count_with_recovery(run, &formula, first, Some(&fallbacks), &Route::ALL, count_cofactor)
}

#[cfg(test)]
#[path = "tests/cascade.rs"]
mod tests;
