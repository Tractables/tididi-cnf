//! The plain compile, mode `compile`: the formula's function as a diagram
//! over its original variables.
//!
//! vitri's compile preprocessing reduces the formula and builds the vtree
//! paired with the reduction; the reduction compiles on that tree, and when
//! that compile runs out of memory with time left, once more on vitri's
//! hypergraph bisection ([`compile_with_retry`]); the diagram is then
//! expanded back to the original variables. A vitri bundle enters after the
//! preprocessing, with its reduced formula and its vtree.

use std::time::Instant;

use tididi::Tdd;
use tididi::vtree::{Home, Vtree};
use vitri::cnf::CnfFormula;

use crate::Error;
use crate::compile::{CompileOptions, CompileRun, Compiled, ComponentPlan, GiveUp, compile_with};
use crate::frontend::CompileFrontendAttempt;
use crate::output::{AnsweredBy, CompileAnswer, PreprocessReport};
use crate::vtree::{VtreeBuild, VtreeOptions, build_vtree_with_components};

use super::{RETRY_VTREE_SPEC, Run, bisect_retry_applies};

/// The plain compile of `formula`: vitri's `compile` preprocessing, the
/// paired vtree construction, then the compile of what it returned
/// ([`compile_attempt`]). Preprocessing, vtree and compile all stop at the
/// run's wall.
pub(crate) fn run_function_compile(run: &Run<'_>, formula: &CnfFormula) -> Result<CompileAnswer, Error> {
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
            let clock = crate::budget::CompileClock::start(&config.vtree_time);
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
    let count = eng.model_count(&tdd).map_err(|error| gave_up(GiveUp::from_operation(eng, error)))?;
    Ok(CompileAnswer { tdd, count, peak_pairs: peak, preprocessing, compile_ms, answered_by })
}

/// Compile `reduced` on the frontend's vtree, `built`, and when that compile
/// runs out of memory, once more on vitri's hypergraph bisection,
/// [`RETRY_VTREE_SPEC`] ([`bisect_retry_applies`] says when). `pick` is the
/// portfolio's winner, `None` when no portfolio ran.
///
/// The portfolio picks its vtree by scoring candidates, not by compiling on
/// them, and on some formulas the diagram outgrows memory on the pick while
/// the bisection, which keeps each clause's variables together, compiles in a
/// small fraction of it. The retry runs only after the pick gave up, so a
/// formula the pick compiles is never touched. A diagram can also outgrow
/// the pick without an apply being refused (the implied clauses vitri adds
/// change which are), running the compile to the wall and leaving the retry
/// no time. So where the retry applies, a first compile whose footprint has
/// sent the allocator eager stops once [`RETRY_RESERVE`] of the time left at
/// its start remains, and that stop gets the retry. The retry runs to the
/// run's wall, and a retry that gives up is the run's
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
    let give_up = match compile_on(run, reduced, built, retry_cut(retry, run.deadline, now)) {
        Ok(compiled) => return Ok((compiled, AnsweredBy::Compile)),
        Err(give_up) => give_up,
    };
    // Inputs that do not fit are a fault of the route, which a second vtree
    // would only hide.
    if matches!(give_up, GiveUp::Invalid(_))
        || !bisect_retry_applies(run.config.explicit_vtree(), pick, run.deadline, Instant::now())
    {
        return Err(gave_up(give_up));
    }
    give_up.report();
    // The failed compile's diagrams and vtrees are dropped; what it leaves on
    // the engine and in the allocator is given back the way the model count's
    // fallbacks do before they compile on the same engine.
    let (held_before, held_after) = crate::compile::release_failed_compile(run.eng).held_mib();
    eprintln!(
        "[compile] bisect-retry: the compile on {} {} with {}; \
         compiling once more on {RETRY_VTREE_SPEC} (mapped+retained {} → {} MiB after the purge)",
        pick.unwrap_or(run.config.vtree_spec()),
        if give_up == GiveUp::Stopped { "outgrew the allocator's lazy range by its retry cut" } else { "ran out of memory" },
        run.deadline.map_or_else(
            || "no time limit".to_owned(),
            |deadline| format!("{}s left", deadline.saturating_duration_since(Instant::now()).as_secs()),
        ),
        held_before,
        held_after,
    );
    run.started_on.replace(Some(crate::output::ChosenTree::of_spec(RETRY_VTREE_SPEC)));
    compile_on_bisection(run, reduced).map(|compiled| (compiled, AnsweredBy::BisectRetry)).map_err(gave_up)
}

/// One compile of `reduced` to the run's wall on a [`RETRY_VTREE_SPEC`] vtree
/// built for it now.
///
/// The construction gets the share of the time left that every standalone
/// construction gets ([`crate::budget::vtree_deadline`]), which near the wall
/// is all of it. A bisection still unfinished when it passes is no vtree, and
/// the retry gives up as a compile stopped at its deadline does, with the
/// construction's reason on stderr.
fn compile_on_bisection(run: &Run<'_>, reduced: &CnfFormula) -> Result<Compiled, GiveUp> {
    let options = VtreeOptions::default()
        .with_deadline(crate::budget::vtree_deadline(run.deadline))
        .with_run_policy(run.config);
    let built = run.config.vtree_time.time(|| build_vtree_with_components(reduced, RETRY_VTREE_SPEC, &options));
    match built {
        Ok(built) => compile_on(run, reduced, built.bind(run), None),
        Err(error) => {
            eprintln!("[compile] bisect-retry: no tree: {error}");
            Err(GiveUp::Stopped)
        }
    }
}

/// The share of the time left when the plain compile starts on the
/// portfolio's pick that the pick leaves for the bisection retry once the
/// allocator has gone eager.
const RETRY_RESERVE: f64 = 0.25;

/// The retry cut ([`CompileRun::retry_cut`]) of the plain compile on its
/// first tree, which starts at `now`: [`RETRY_RESERVE`] of the time left
/// before the run's `deadline`, when a `retry` follows a give-up and there
/// is a deadline. The compile stops at the cut only once the allocator has
/// gone eager; before that it runs to the deadline.
fn retry_cut(retry: bool, deadline: Option<Instant>, now: Instant) -> Option<Instant> {
    let deadline = deadline.filter(|_| retry)?;
    Some(deadline - deadline.saturating_duration_since(now).mul_f64(RETRY_RESERVE))
}

/// One compile of `reduced` on `built`, its component vtrees as the plan and
/// its implied clauses conjoined, to the run's wall or the `retry_cut`
/// ([`CompileRun::retry_cut`]). The vtrees are dropped when it returns.
fn compile_on(
    run: &Run<'_>,
    reduced: &CnfFormula,
    built: VtreeBuild,
    retry_cut: Option<Instant>,
) -> Result<Compiled, GiveUp> {
    let plan = ComponentPlan::from_components(built.components.as_deref());
    let options = CompileOptions { plan, deadline: run.deadline, ..CompileOptions::default() };
    compile_with(run.eng, &built.conjoined(reduced), &built.root, options, CompileRun { retry_cut, ..run.compile })
}

/// A give-up of the plain compile route, which has nothing to fall back to:
/// reported, and the end of the run.
fn gave_up(give_up: GiveUp) -> Error {
    give_up.report();
    Error::from(give_up)
}

#[cfg(test)]
#[path = "tests/function.rs"]
mod tests;
