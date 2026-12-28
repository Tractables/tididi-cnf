//! The plain compile, mode `compile`: the formula's function as a diagram
//! over its original variables.
//!
//! vitri's compile preprocessing reduces the formula and builds the vtree
//! paired with the reduction; the reduction compiles on that tree, and when
//! that compile stops with time left, once more on vitri's hypergraph
//! bisection ([`retry_on_bisection`]); the diagram is then expanded back to
//! the original variables. A vitri bundle enters after the preprocessing,
//! with its reduced formula and its vtree.

use std::time::Instant;

use tididi::Tdd;
use tididi::vtree::{Home, Vtree};
use vitri::cnf::CnfFormula;

use crate::Error;
use crate::compile::{CompileOptions, CompileRun, Compiled, ComponentPlan, GiveUp, compile_with, reported};
use crate::frontend::CompileFrontendAttempt;
use crate::output::{AnsweredBy, CompileAnswer, PreprocessReport};
use crate::vtree::VtreeBuild;

use super::attempt::{Stopped, compiled, retry_on_bisection};
use super::{RETRY_VTREE_SPEC, Run, bisect_retry_applies};

/// The plain compile of `formula`: vitri's `compile` preprocessing, the
/// paired vtree construction, then the compile of what it returned
/// ([`compile_attempt`]). Preprocessing, vtree and compile all stop at the
/// run's wall.
pub(crate) fn run_function_compile(run: &Run<'_>, formula: &CnfFormula) -> Result<CompileAnswer, Error> {
    // A formula over no variables has no diagram, which needs a vtree with a
    // leaf, and vitri refuses it; its count is one model, none with an empty
    // clause.
    if formula.num_vars() == 0 {
        eprintln!("[compile] the formula declares no variables: no diagram");
        return Ok(CompileAnswer {
            tdd: None,
            count: num_bigint::BigUint::from(u8::from(!crate::formula::has_empty_clause(formula))),
            peak_pairs: 0,
            preprocessing: PreprocessReport::default(),
            compile_ms: 0,
            answered_by: AnsweredBy::Preprocessing,
        });
    }
    let attempt = crate::frontend::compile_frontend(formula, run.config, run.deadline)
        .map_err(Error::stage_failed("compile preprocessing"))?;
    compile_attempt(run, attempt)
}

/// The plain compile of a vitri bundle: its `reduced` formula on the
/// bundle's vtree, which the run's config carries, expanded through the
/// bundle's `record`.
pub(crate) fn run_function_bundle(
    run: &Run<'_>,
    reduced: CnfFormula,
    record: &vitri::bundle::PreprocessRecord,
) -> Result<CompileAnswer, Error> {
    let expansion = crate::frontend::record::original_expansion(record, reduced.num_vars());
    let vtree = run.config.input_vtree.clone().expect("a bundle's run carries the bundle's vtree");
    compile_attempt(run, CompileFrontendAttempt { reduced, expansion, telemetry: Default::default(), vtree })
}

/// Reduced compilation of a compile frontend's result, or of a bundle's
/// ([`compile_with_retry`]), then exact function expansion through its total
/// original-variable map.
fn compile_attempt(run: &Run<'_>, attempt: CompileFrontendAttempt) -> Result<CompileAnswer, Error> {
    let Run { eng, config, .. } = *run;
    let CompileFrontendAttempt { reduced, expansion, telemetry, vtree } = attempt;
    let preprocessing = PreprocessReport::of(&telemetry);

    let (tdd, peak, compile_ms, answered_by) = match vtree {
        crate::frontend::FrontendVtree::Built(built) => {
            let built = built.bind(run);
            // The portfolio's winner, `None` when no portfolio ran.
            let pick = run.announce_tree(&format!("[vtree] {}", config.vtree_name()), ": ");
            eprintln!("[compile] start");
            let clock = crate::work::CompileClock::start(&config.work);
            let (compiled, answered_by) = compile_with_retry(run, &reduced, built, pick.as_deref())?;
            let tdd = compiled.diagram;
            let compile_ms = clock.compile_ms(0);
            let tdd = crate::frontend::expand::expand_to_originals(eng, &tdd, &expansion)
                .map_err(Error::stage_failed("diagram expansion"))?;
            // The expanded diagram is the run's last and can be its largest.
            let peak = compiled.peak_pairs.max(tdd.pair_count());
            (tdd, peak, compile_ms, answered_by)
        }
        crate::frontend::FrontendVtree::Refuted => {
            // The function is constant false over the originals, of which
            // there is at least one: vitri refuses a formula with none before
            // it preprocesses. Nothing is selected and nothing is compiled:
            // the refutation is the answer, and the zero output is the same
            // shape compiling a contradiction reaches by short-circuit.
            let zero = Tdd::zero(&Home::new(Vtree::balanced(expansion.num_vars)));
            (zero, 0, 0, AnsweredBy::Preprocessing)
        }
        crate::frontend::FrontendVtree::FullyResolved => {
            if crate::frontend::record::is_all_constants(&expansion) {
                eprintln!("[compile] preprocessing: every variable is a backbone");
            }
            let tdd = crate::frontend::expand::fully_resolved_tdd(eng, &expansion)
                .map_err(Error::stage_failed("diagram expansion of the resolved formula"))?;
            (tdd, 0, 0, AnsweredBy::Preprocessing)
        }
    };
    // Function compilation expands every original variable back into the TDD,
    // so its intrinsic model count is already in the input formula's space.
    // The readout runs under the same limits as the compile, and a refusal
    // ends the run as the compile's would.
    let count = eng.model_count(&tdd).map_err(|error| {
        let give_up = GiveUp::from_operation(eng, error);
        give_up.report();
        Error::from(give_up)
    })?;
    Ok(CompileAnswer { tdd: Some(tdd), count, peak_pairs: peak, preprocessing, compile_ms, answered_by })
}

/// Compile `reduced` on the frontend's vtree, `built`, and when that compile
/// stops with time left, once more on vitri's hypergraph bisection,
/// [`RETRY_VTREE_SPEC`] ([`retry_on_bisection`] says when). `pick` is the
/// portfolio's winner, `None` when no portfolio ran. Each compile runs under
/// panic isolation ([`compiled`]): a panic, a refused allocation among them,
/// is a stop like any other, so it gets the retry, and a panic with nothing
/// behind it ends the run as a compile that gave up.
///
/// The portfolio picks its vtree by scoring candidates, not by compiling on
/// them, and on some formulas the diagram outgrows memory on the pick while
/// the bisection, which keeps each clause's variables together, compiles in a
/// small fraction of it. The retry runs only after the pick gave up, so a
/// formula the pick compiles is never touched. A diagram can also outgrow
/// the pick without an apply being refused (the implied clauses vitri adds
/// change which are), running the compile to the wall and leaving the retry
/// no time. So where the retry applies, a first compile whose footprint nears
/// the address-space limit ([`crate::mem::footprint_near_limit`]) stops once
/// [`RETRY_RESERVE`] of the time left at its start remains, and that stop
/// gets the retry. A diagram the library stores in few bytes a pair can also
/// grow long past what the bisection needs before memory runs out, so a
/// conjunction of the first compile stops at a number of output pairs
/// ([`pair_mark`]), which no layout moves. The retry has no such mark and runs
/// to the run's wall, and a retry that gives up is the run's
/// give-up: the circuit is the answer, so there is no cheaper stage to fall
/// back to.
///
/// Returns the compile that answered, over `reduced`'s variables, and which
/// one it was. The caller has named the first compile's tree in the run's
/// `started_on`; the retry names its own as it starts.
fn compile_with_retry(
    run: &Run<'_>,
    reduced: &CnfFormula,
    built: VtreeBuild,
    pick: Option<&str>,
) -> Result<(Compiled, AnsweredBy), Error> {
    let now = Instant::now();
    let retry = bisect_retry_applies(run.config.explicit_vtree(), pick, run.deadline, now);
    let until_retry = CompileRun {
        retry_cut: retry_cut(retry, run.deadline, now),
        pair_mark: pair_mark(retry, crate::mem::rlimit_as_bytes()),
        ..run.compile
    };
    let first = match compile_on(run, reduced, built, until_retry) {
        Ok(compiled) => return Ok((compiled, AnsweredBy::Compile)),
        Err(first) => first,
    };
    let built = retry_on_bisection(run, reduced, pick, &first, run.deadline, run.deadline, "[compile]")?;
    run.started_on.replace(Some(crate::output::ChosenTree::of_spec(RETRY_VTREE_SPEC)));
    let retried = compile_on(run, reduced, built, run.compile)?;
    Ok((retried, AnsweredBy::BisectRetry))
}

/// The share of the time left when the plain compile starts on the
/// portfolio's pick that the pick leaves for the bisection retry once its
/// footprint nears the address-space limit.
const RETRY_RESERVE: f64 = 0.25;

/// The retry cut ([`CompileRun::retry_cut`]) of the plain compile on its
/// first tree, which starts at `now`: [`RETRY_RESERVE`] of the time left
/// before the run's `deadline`, when a `retry` follows a give-up and there
/// is a deadline. Past the cut the compile stops once its footprint nears the
/// address-space limit; until then it runs to the deadline.
fn retry_cut(retry: bool, deadline: Option<Instant>, now: Instant) -> Option<Instant> {
    let deadline = deadline.filter(|_| retry)?;
    Some(deadline - deadline.saturating_duration_since(now).mul_f64(RETRY_RESERVE))
}

/// The address space behind each output pair of the plain compile's pair mark
/// ([`pair_mark`]): a list of 8-byte pairs takes this much while it doubles,
/// the old copy beside the new.
const RETRY_MARK_BYTES: u64 = 24;

/// The pair mark ([`CompileRun::pair_mark`]) of the plain compile on its first
/// tree under an address-space limit of `limit` bytes: one pair for each
/// [`RETRY_MARK_BYTES`], when a `retry` follows a give-up and there is a
/// limit.
fn pair_mark(retry: bool, limit: Option<u64>) -> Option<u64> {
    limit.filter(|_| retry).map(|bytes| bytes / RETRY_MARK_BYTES)
}

/// One compile of `reduced` on `built`, its component vtrees as the plan and
/// its implied clauses conjoined, to the run's wall or an earlier stop
/// `settings` name, under panic isolation. The vtrees are dropped when it
/// returns.
fn compile_on(
    run: &Run<'_>,
    reduced: &CnfFormula,
    built: VtreeBuild,
    settings: CompileRun<'_>,
) -> Result<Compiled, Stopped> {
    let plan = ComponentPlan::from_components(built.components.as_deref());
    let options = CompileOptions { plan, deadline: run.deadline, ..CompileOptions::default() };
    compiled(run, "[compile] compile", || {
        reported(compile_with(run.eng, &built.conjoined(reduced), &built.root, options, settings))
    })
}

#[cfg(test)]
#[path = "tests/function.rs"]
mod tests;
