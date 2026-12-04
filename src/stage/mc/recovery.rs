//! The model count's recovery: when a compile fails, the fallbacks, then a
//! Shannon split of the formula into cofactors that are counted the same way.
//!
//! ## Why a failed compile can be caught
//!
//! A refused allocation unwinds from its call site (`crate::mem` says why), so
//! `catch_unwind` here catches it. [`count_with_recovery`] runs every compile under
//! [`std::panic::catch_unwind`]. When it catches a panic, the state inside
//! the failed compile is by then either freed (drops ran) or unreachable.
//! The only live state is the input `CnfFormula` — which was passed by
//! reference from a caller frame that's still alive.
//!
//! ## What a failure is
//!
//! A compile fails when it panics, or when it gives up with the run's wall
//! still left (a memory refusal, or a deadline of its own). A compile that
//! gives up because the run's wall has passed ends the count: nothing after
//! it could answer in time.
//!
//! On the first compile's failure the caller's fallbacks run once, on the
//! whole formula, each under the same panic isolation. When none answers, the
//! formula is **Shannon-expanded** on a branching variable `x`:
//!
//! ```text
//!     count(F) = count(F ∧ x) + count(F ∧ ¬x)
//! ```
//!
//! and each cofactor is counted by the caller's cofactor compile on each
//! [`Route`], split again when none answers. Above the depth where cofactor
//! compiles fit, a cofactor at a depth where at least two were compiled
//! and more of them failed than answered is split without one, so the split
//! goes straight to the depth where cofactors fit instead of failing
//! compiles at every depth on the way; the route with the better record goes
//! first, the other behind it. Each sub-formula gets a fresh compile attempt
//! with a clean allocator state (jemalloc's retained extents are still
//! mapped, but the live working set has been reset to zero). Any panic splits, not only a
//! refused allocation, so a logic bug splits too; each caught panic's message
//! and a memory-state snapshot go to stderr, so it stays visible in the log.
//! Each split strictly shrinks the formula's support, so the cascade ends
//! when every sub-formula compiles or the wall passes.
//!
//! ## Branching heuristic
//!
//! We pick the variable with the highest occurrence count across clauses, a
//! static count taken once per split: the variable most likely to trigger
//! unit propagation in the sub-CNF, giving both branches the largest
//! reduction.
//!
//! ## Per-cofactor work
//!
//! - **Each cofactor is prepared afresh** by the caller's cofactor compile:
//!   its support is strictly smaller than the formula's, so the formula's
//!   reduction and vtree no longer fit it.
//! - **The two branches share nothing.** `count(F ∧ x)` and `count(F ∧ ¬x)` are
//!   separate compiles, even where they share structure.
//!
//! ## The wall
//!
//! The cascade asks whether the run's wall has passed before the first
//! compile, before the fallbacks, and before each Shannon cofactor, so the
//! split stops by it instead of grinding past into an external-timeout
//! `SIGKILL`. A post-deadline result is uncountable, so bailing only stops
//! dead-weight work.

use std::panic;
use std::time::Instant;

use num_bigint::BigUint;

use vitri::cnf::{Clause, CnfFormula, Literal, VarId};

use crate::budget::deadline_passed;
use crate::compile::CompileRun;
use crate::formula::{most_frequent_var, with_unit};
use crate::MIB;
use crate::mem::{mapped_bytes, purge_all_arenas, rlimit_as_bytes};
use crate::output::AnsweredBy;
use crate::stage::{Run, panic_payload_message};

use crate::stage::attempt::Stopped;

/// A compile's answer: the count, in the space of the formula it was handed,
/// and the largest diagram it reached, in pairs.
pub(super) type Counted = (BigUint, usize);

/// A caller's fallbacks: handed why the first compile failed, the count and
/// the stage that answered, or `None`.
pub(super) type Fallbacks<'f> = dyn Fn(&Stopped) -> Option<(Counted, AnsweredBy)> + 'f;

/// What [`count_with_recovery`] answered: the count, the largest diagram any
/// of its compiles reached, the stage that produced the count, and the wall
/// from the first compile to the answer.
pub(super) struct Recovered {
    pub(super) count: BigUint,
    pub(super) peak_pairs: usize,
    pub(super) answered_by: AnsweredBy,
    pub(super) cascade_ms: u128,
}

/// Count `formula` by `first`, the first compile, and on its failure by the
/// recovery the module doc describes: `fallbacks`, when the caller has any,
/// then a Shannon split whose cofactors `cofactor` counts on each of
/// `routes`, on the run as a cofactor's compile sees it; with no route there
/// is no split. Each fallback names the stage that answered.
/// Peak sizes combine by `max` across the split.
///
/// Prints the stage that answered and the wall it took. `None` when nothing
/// answered: the run's wall passed, the first compile failed with no
/// recovery behind it, or the split ran out of variables to branch on.
pub(super) fn count_with_recovery(
    run: &Run<'_>,
    formula: &CnfFormula,
    first: impl FnOnce() -> Result<Counted, Stopped>,
    fallbacks: Option<&Fallbacks<'_>>,
    routes: &'static [Route],
    cofactor: impl Fn(&Run<'_>, &CnfFormula, Route) -> Result<Counted, Stopped>,
) -> Option<Recovered> {
    let started = Instant::now();
    let answered = |(count, peak_pairs): Counted, answered_by: AnsweredBy| {
        let cascade_ms = started.elapsed().as_millis();
        eprintln!("[mc] answered by {} in {cascade_ms}ms", answered_by.token());
        Some(Recovered { count, peak_pairs, answered_by, cascade_ms })
    };
    if deadline_passed(run.deadline) {
        return None;
    }
    let trigger = match failure(first) {
        Ok(counted) => return answered(counted, AnsweredBy::Compile),
        Err(trigger) => trigger?,
    };
    // The failed attempt may have burned the rest of the wall before it
    // died, so the wall is asked again before the fallbacks start.
    if let Some(fallbacks) = fallbacks
        && !deadline_passed(run.deadline)
    {
        // Purge the failed compile's pages so the fallbacks start from a
        // clean allocator state.
        log_and_purge_recovery(run.eng, "[mc] recovery", formula, 0, &format!("the fallbacks first, after: {trigger}"));
        if let Ok(Some((counted, answered_by))) = panic::catch_unwind(panic::AssertUnwindSafe(|| fallbacks(&trigger))) {
            return answered(counted, answered_by);
        }
    }
    if routes.is_empty() {
        return None;
    }
    let cofactor_run = Run { compile: CompileRun { cofactor: true, ..run.compile }, ..*run };
    let tally = Tally { offered: routes, ..Tally::default() };
    let counted = split(&cofactor_run, formula, 0, &cofactor, &tally, &trigger.to_string())?;
    answered(counted, AnsweredBy::ShannonSplit)
}

/// `compile` under panic isolation: its answer, or why it failed, or
/// `Err(None)` when the run's limit passed, which ends the count.
fn failure(compile: impl FnOnce() -> Result<Counted, Stopped>) -> Result<Counted, Option<Stopped>> {
    match panic::catch_unwind(panic::AssertUnwindSafe(compile)) {
        Ok(Ok(counted)) => Ok(counted),
        Ok(Err(Stopped::Limit)) => Err(None),
        Ok(Err(stopped)) => Err(Some(stopped)),
        Err(payload) => Err(Some(Stopped::Panicked(panic_payload_message(payload.as_ref())))),
    }
}

/// The two ways the split compiles a cofactor: its reduction on the tree
/// vitri pairs with it, as the input's primary compile, or the cofactor as
/// it stands on the portfolio's tree for it, as the unreduced retry compiles
/// the input. The two trees cut the cofactor in different places, and either
/// can fit where the other runs out of memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Route {
    Reduced,
    AsItStands,
}

impl Route {
    pub(super) const ALL: [Route; 2] = [Route::Reduced, Route::AsItStands];
}

/// The split's record of its cofactor compiles: per depth, how many cofactors
/// a compile answered and how many no compile did; the shallowest depth where
/// compiles answered at least as often as they failed; and each route's
/// [`RouteRecord`], in the order of [`Route`].
#[derive(Default)]
struct Tally {
    depths: std::cell::RefCell<Vec<(u32, u32)>>,
    fit: std::cell::Cell<Option<u32>>,
    routes: std::cell::RefCell<[RouteRecord; 2]>,
    offered: &'static [Route],
}

/// One route's cofactor compiles: how many answered and how many failed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct RouteRecord {
    answered: u32,
    failed: u32,
}

impl Tally {
    fn record_depth(&self, depth: u32, answered: bool) {
        let mut depths = self.depths.borrow_mut();
        let at = depth as usize;
        if depths.len() <= at {
            depths.resize(at + 1, (0, 0));
        }
        let (ok, failed) = &mut depths[at];
        if answered {
            *ok += 1;
        } else {
            *failed += 1;
        }
        if *ok > 0 && *ok >= *failed && self.fit.get().is_none_or(|fit| depth < fit) {
            self.fit.set(Some(depth));
        }
    }

    /// Why a cofactor at `depth` is split without a compile: the depth is
    /// above any where compiles fit, at least [`DEPTH_EVIDENCE`] cofactors
    /// there were compiled, and more of them failed than answered. `None`
    /// when it is compiled.
    fn skip_depth(&self, depth: u32) -> Option<String> {
        if self.fit.get().is_some_and(|fit| depth >= fit) {
            return None;
        }
        let (ok, failed) = self.depths.borrow().get(depth as usize).copied().unwrap_or((0, 0));
        (ok + failed >= DEPTH_EVIDENCE && failed > ok).then(|| format!("{failed} of {} compiles at depth {depth} failed", ok + failed))
    }

    /// One cofactor's compiles: `failed` the routes that failed on it, in the
    /// order tried, and `answered` the route that then answered, if any.
    fn record_routes(&self, failed: &[Route], answered: Option<Route>) {
        let mut routes = self.routes.borrow_mut();
        for &route in failed {
            routes[route as usize].failed += 1;
        }
        if let Some(route) = answered {
            routes[route as usize].answered += 1;
        }
    }

    /// The routes to try on the next cofactor, in order: the one with the
    /// better record first, by answers + 1 over compiles + 2, ties in the
    /// order offered; the other behind it as its fallback.
    fn route_order(&self) -> Vec<Route> {
        let record = self.routes.borrow();
        let score = |route: Route| {
            let RouteRecord { answered, failed } = record[route as usize];
            (u64::from(answered) + 1, u64::from(answered + failed) + 2)
        };
        let mut order = self.offered.to_vec();
        // Higher score first; the sort is stable, so ties keep the offered order.
        order.sort_by(|&a, &b| {
            let ((a_num, a_den), (b_num, b_den)) = (score(a), score(b));
            (b_num * a_den).cmp(&(a_num * b_den))
        });
        order
    }
}

/// How many cofactors at a depth are compiled before the split judges the
/// depth: one failure says little, since in depth-first order the first
/// cofactors to reach a depth are the halves of ones that failed.
const DEPTH_EVIDENCE: u32 = 2;

/// One cofactor at recovery `depth` counted: by `cofactor` on each route the
/// split still tries, and when none answers, split again.
///
/// The split learns as it goes. Above the shallowest depth where cofactor
/// compiles fit, a cofactor at a depth where at least [`DEPTH_EVIDENCE`]
/// were compiled and more failed than answered is split straight away: a
/// compile that fails costs about what one that answers does, and the halves
/// of a split fit more often. The route that answered more often goes first,
/// and the other only when it fails ([`Tally::route_order`]).
fn count_or_split<F>(
    run: &Run<'_>,
    formula: &CnfFormula,
    depth: u32,
    cofactor: &F,
    tally: &Tally,
) -> Option<Counted>
where
    F: Fn(&Run<'_>, &CnfFormula, Route) -> Result<Counted, Stopped>,
{
    // Past the deadline: stop before any more vtree-build / compile work.
    if deadline_passed(run.deadline) {
        return None;
    }
    if let Some(why) = tally.skip_depth(depth) {
        return split(run, formula, depth, cofactor, tally, &format!("no compile: {why}"));
    }
    let mut trigger = None;
    let mut failed = Vec::new();
    for route in tally.route_order() {
        match failure(|| cofactor(run, formula, route)) {
            Ok(counted) => {
                tally.record_routes(&failed, Some(route));
                tally.record_depth(depth, true);
                return Some(counted);
            }
            Err(why) => {
                trigger = Some(why?);
                failed.push(route);
            }
        }
    }
    tally.record_routes(&failed, None);
    tally.record_depth(depth, false);
    let trigger = trigger.expect("the split always tries one route");
    split(run, formula, depth, cofactor, tally, &trigger.to_string())
}

/// The split itself: branch on one variable, BCP-close both cofactors, count
/// each, and sum.
fn split<F>(
    run: &Run<'_>,
    formula: &CnfFormula,
    depth: u32,
    cofactor: &F,
    tally: &Tally,
    trigger: &str,
) -> Option<Counted>
where
    F: Fn(&Run<'_>, &CnfFormula, Route) -> Result<Counted, Stopped>,
{
    // Log trigger + purge jemalloc pages from the just-failed compile.
    log_and_purge_recovery(run.eng, "[mc] shannon-split", formula, depth, &format!("split, after: {trigger}"));
    if depth == 0
        && let Some(deadline) = run.deadline
    {
        eprintln!("[mc] shannon-split: {}s left", deadline.saturating_duration_since(Instant::now()).as_secs());
    }

    // Branch on the most frequent variable, lowest index on a tie. A cofactor
    // holds no variable an enclosing split fixed ([`condition`]).
    let Some(var) = most_frequent_var(formula, 0, |_| true) else {
        eprintln!("[mc] shannon-split: no variable left to branch on; giving up");
        return None;
    };
    eprintln!("[mc] shannon-split: branching on var {} → 2 children", var.get());

    // Both cofactors UNSAT ⇒ formula UNSAT ⇒ zero models.
    let mut acc: Counted = (BigUint::ZERO, 0);
    for (child_idx, unit) in [Literal::pos(var), Literal::neg(var)].into_iter().enumerate() {
        // Past the deadline the whole split can no longer produce a countable
        // result. Give the entire split up (`None`) rather than continue —
        // returning the partial `acc` would silently undercount. Checked before
        // any per-child work. Fires only once the wall has passed, so it never
        // abandons a countable result.
        if deadline_passed(run.deadline) {
            eprintln!("[mc] shannon-split: the time limit passed mid-split; giving up");
            return None;
        }
        let Some((sub, forced)) = condition(formula, unit) else {
            // UNSAT child — contributes 0. Skip the compile.
            eprintln!("[mc] shannon-split: child {}/2: UNSAT after BCP — 0 models", child_idx + 1);
            continue;
        };
        eprintln!(
            "[mc] shannon-split: child {}/2: {forced} variables forced and taken out, {}v/{}c left",
            child_idx + 1,
            sub.num_vars(),
            sub.clauses().len(),
        );
        let (count, peak) = count_or_split(run, &sub, depth + 1, cofactor, tally)?;
        // Purge between siblings so the next cofactor doesn't inherit this
        // one's retained extents.
        let _ = purge_all_arenas();

        acc.0 += count;
        acc.1 = acc.1.max(peak);
    }
    Some(acc)
}

/// Log the recovery trigger under `tag` and purge jemalloc pages.
///
/// Logs the recovery event to stderr, then
/// [`release_failed_compile`](crate::compile::release_failed_compile) gives
/// back the panicked parent's apply scratch and dirty pages before child
/// compiles begin allocating.
///
/// It logs the [`HeapStats`](crate::mem::HeapStats) (`allocated` / `mapped` /
/// `retained`) before and after the purge, with the mallctl return code:
/// `allocated ≈ mapped` means live data the purge cannot reclaim, while
/// `allocated ≪ mapped + retained` means address space jemalloc holds, which
/// the purge gives back (under `retain:false` purged extents are unmapped).
fn log_and_purge_recovery(eng: &tididi::Engine, tag: &str, formula: &CnfFormula, depth: u32, what: &str) {
    let mapped = mapped_bytes();
    let limit = rlimit_as_bytes();
    eprintln!(
        "{tag}: {what} at depth {} ({} vars, {} clauses) \
         [mapped+retained={} MiB, rlimit_as={}]",
        depth,
        formula.num_vars(),
        formula.clauses().len(),
        mapped / MIB,
        limit.map_or_else(|| "unlimited".to_string(), |b| format!("{} MiB", b / MIB)),
    );
    // The heap counters, split, before → after the scratch
    // drop + purge, so the log keeps measuring the per-level pin (the before-
    // numbers) and shows the clean slate the children inherit (the after-
    // numbers); the `mapped + retained` sum alone is purge-invariant (see
    // `crate::mem`).
    let released = crate::compile::release_failed_compile(eng);
    let (held_before, held_after) = released.held_mib();
    let crate::compile::Released { before, after, purged } = released;
    // The mallctl return code: "Ok" or the bare errno int.
    let rc = match purged {
        Ok(()) => "Ok".to_string(),
        Err(e) => e.to_string(),
    };
    eprintln!(
        "{tag}: purge: rc={rc} allocated {}→{} MiB, mapped {}→{} MiB, \
         retained {}→{} MiB (mapped+retained {}→{})",
        before.allocated / MIB,
        after.allocated / MIB,
        before.mapped / MIB,
        after.mapped / MIB,
        before.retained / MIB,
        after.retained / MIB,
        held_before,
        held_after,
    );
}

/// The cofactor `formula ∧ unit`, closed under unit propagation, with the
/// variables the propagation forced taken out and the rest renumbered in
/// order, and how many it forced; `None` when the propagation refutes it.
///
/// A forced variable takes one value in every model, so taking it out leaves
/// the count unchanged, and the compile meets no unit clause to count as a
/// component of its own. A variable the propagation left in no clause without
/// forcing it stays, free. Propagation drops each clause it satisfies and
/// shortens each one it falsifies a literal of, so component detection and
/// the vtree see the cofactor's real occurrence graph. The branching variable
/// is forced, so the cofactor has fewer variables than `formula`.
fn condition(formula: &CnfFormula, unit: Literal) -> Option<(CnfFormula, usize)> {
    let seeded = with_unit(formula, unit);
    let vitri::cnf::UnitPropagation { residual, forced } = vitri::cnf::propagate_units(&seeded);
    if crate::formula::has_empty_clause(&residual) {
        return None;
    }
    let mut renumbered = vec![Some(VarId::from_idx(0)); formula.num_vars() as usize];
    for lit in &forced {
        renumbered[lit.var.idx()] = None;
    }
    let mut kept = 0;
    for slot in renumbered.iter_mut().filter(|slot| slot.is_some()) {
        *slot = Some(VarId::from_idx(kept));
        kept += 1;
    }
    let renumber = |lit: &Literal| {
        let var = renumbered[lit.var.idx()].expect("propagation leaves no forced variable in a clause");
        Literal::new(var, lit.positive)
    };
    let clauses = residual.into_clauses().iter().map(|clause| Clause::new(clause.literals.iter().map(renumber).collect())).collect();
    let cofactor = CnfFormula::new(kept as u32, clauses).expect("the renumbering names only kept variables");
    Some((cofactor, forced.len()))
}

#[cfg(test)]
#[path = "tests/recovery.rs"]
mod tests;
