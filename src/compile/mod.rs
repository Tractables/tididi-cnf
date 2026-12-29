//! The compiler: a CNF formula and a vtree in, a Tree Decision Diagram out.
//!
//! [`compile_cnf`] groups the clauses by their scope, the lowest vtree node
//! whose subtree covers every variable of the clause, and works bottom-up: at
//! each vtree node it conjoins the children's diagrams, then the clauses scoped
//! there, a batch at a time, minimizing as it goes. A formula whose clauses
//! fall into independent components, groups that share no variable, is
//! compiled one component at a time; [`ComponentPlan`] says whether the
//! compiler finds them, takes them from the vtree construction, or compiles
//! the formula whole. [`Output`] says what the compile produces: the Boolean
//! diagram, or a counting diagram that marginalizes each level once its last
//! clause is in, weighted or not, with variables forgotten for a projected
//! count, or the Boolean diagram of such a projection.
//!
//! A finished compile returns [`Compiled`]: the diagram, the largest size it
//! reached, and how many projected variables it left free. It never returns
//! a partial diagram: a compile that cannot finish says why with [`GiveUp`].
//!
//! The run [`count`](crate::count) counts with this same compile, one
//! component at a time where the formula splits, and retries a count that ran
//! out of memory on smaller pieces of the formula.

mod batch;
mod cofactor;
mod component;
mod gates;
mod marginalize;
mod minimize;
mod reach;
mod schedule;
mod scope;
mod step;
mod twins;

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Instant;

use num_bigint::BigUint;
use tididi::{Engine, OperationError};
use tididi::limits::{LimitConfig, StopAt};
use tididi::diagram::{Arithmetic, RationalWeights, Tdd, WeightValue, Weights};
use tididi::vtree::{VarId, Vtree};
use vitri::cnf::CnfFormula;

use crate::{Error, MIB};
use crate::budget::{deadline_passed, deadline_scope};
use crate::problem::WeightedCount;
use crate::vtree::{Component, ComponentVtree};
use component::{CompileJob, PassOutput, compile_split, detected_split};
pub(crate) use component::{check_partition, check_vtree, home_for};
use minimize::minimize_full;
use step::compile_component;

/// Which independent components a compile splits the formula into.
#[derive(Clone, Copy, Default)]
pub enum ComponentPlan<'a> {
    /// Find them; with two or more, compile each on a balanced vtree of its
    /// own and leave `vtree` unused.
    #[default]
    Detect,
    /// Compile the formula whole, against the supplied root vtree.
    Whole,
    /// Compile the components the caller already built trees for, in this order.
    Split(&'a [ComponentVtree]),
}

impl<'a> ComponentPlan<'a> {
    /// Interpret a construction's component trees: a component list is an
    /// exact split plan, and absence is an explicit whole-formula plan.
    pub fn from_components(components: Option<&'a [ComponentVtree]>) -> Self {
        match components {
            Some(components) => Self::Split(components),
            None => Self::Whole,
        }
    }
}

/// What a run sets for one compile, beyond what the compile is asked to
/// produce: whether the compile is a Shannon cofactor's, and the run's
/// budgeted work.
#[derive(Clone, Copy, Default)]
pub(crate) struct CompileRun<'a> {
    /// A recovery cofactor's compile, which skips the content-twin scan: the
    /// cascade recompiles cofactors under memory pressure, and scanning a
    /// diagram about to be split or dropped adds no useful work.
    pub(crate) cofactor: bool,
    /// The run's budgeted work, which counts a compile that stopped at a
    /// deadline and hashes each compile's input; `None`
    /// records nothing.
    pub(crate) work: Option<&'a crate::work::BudgetedWork>,
    /// The instant after which the compile stops at its next vtree node once
    /// its footprint nears the address-space limit
    /// ([`crate::mem::footprint_near_limit`]), so that a retry gets the time
    /// after it; `None` runs to the deadline.
    pub(crate) retry_cut: Option<std::time::Instant>,
    /// The output pairs at which a conjunction of the compile is stopped, as
    /// [`OperationError::OutputCap`] would stop it, so that a retry on another
    /// vtree starts there whatever the library's bytes per pair; `None` sets
    /// no such mark.
    pub(crate) pair_mark: Option<PairMark>,
    /// The marked gates of the formula, which each component's compile
    /// evaluates in place of their variables ([`gates`]); a plain model
    /// count's, when vitri marked some.
    pub(crate) marks: Option<&'a std::sync::Arc<vitri::preprocess::GateMarks>>,
}

/// Where a compile stops a conjunction for its output ([`CompileRun::pair_mark`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PairMark {
    /// At this many pairs.
    Fixed(u64),
    /// At this many pairs times the share of the component's clauses folded so
    /// far, and never below [`PairMark::LEAST_SHARE`] of them.
    ByProgress(u64),
}

impl PairMark {
    /// The least share a mark by progress takes: early in a compile the share
    /// of the clauses says little, and a small output costs little.
    const LEAST_SHARE: f64 = 0.25;

    /// The pairs of the mark once `folded` of `clauses` are in.
    fn at(self, folded: usize, clauses: usize) -> u64 {
        match self {
            PairMark::Fixed(pairs) => pairs,
            PairMark::ByProgress(pairs) => {
                let share = folded as f64 / clauses.max(1) as f64;
                (pairs as f64 * share.clamp(Self::LEAST_SHARE, 1.0)) as u64
            }
        }
    }
}

/// Why a compile has no diagram to return.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum GiveUp {
    /// The compile stopped short at its deadline. A caller with a fallback
    /// runs it; nothing partial is ever returned, so a count taken from a
    /// compile that did not give up is exact. The library's
    /// `OperationError::Stopped` is the same stop, one level down.
    Stopped,
    /// The compile stopped short because an apply was refused under the batch
    /// limits: `limit` is `OverBudget` (memory) or `OutputCap` (size). A
    /// caller treats it as [`GiveUp::Stopped`].
    Refused {
        /// The limit the apply reached.
        limit: OperationError,
        /// The size of the refused allocation, if the allocator refused one.
        refused_bytes: Option<u64>,
        /// The conjunction level the library priced out of its room before
        /// building it, if it refused one.
        level: Option<tididi::limits::LevelRefusal>,
        /// The process's memory when the compile gave up.
        memory: MemoryAtStop,
    },
    /// An allocation was refused while reducing the finished diagram. The
    /// binary reports it with the diagnostic [`crate::Error`] carries, which is
    /// what a benchmark harness reads to classify the run as out of memory.
    OutOfMemory,
    /// The caller's input does not fit together: the vtree does not place
    /// exactly the formula's variables, a [`ComponentPlan::Split`] does not
    /// partition the formula, or the output's variables or weights do not
    /// cover the requested formula. The text says which.
    Invalid(String),
}

impl GiveUp {
    /// The one reading of an `OperationError` a compile makes as it gives up:
    /// a refused apply names its limit, the request the allocator refused or
    /// the level the library priced out, the memory in use when the apply last
    /// read its room, and the memory held. `Stopped` is the
    /// compile's own wall, or an inner budget's expiry riding the same unwind.
    ///
    /// # Panics
    ///
    /// On any other error: invalid operands are a compiler bug, not a stop.
    pub(crate) fn from_operation(eng: &Engine, e: OperationError) -> Self {
        let e = if e == OperationError::Stopped && past_pair_mark(eng) { OperationError::OutputCap } else { e };
        match e {
            OperationError::OverBudget | OperationError::OutputCap | OperationError::WideCoefficient => {
                let meters = eng.limits().meters();
                GiveUp::Refused {
                    limit: e,
                    refused_bytes: meters.refused_reserve_bytes,
                    level: meters.refused_level,
                    memory: MemoryAtStop::read(),
                }
            }
            OperationError::Stopped => GiveUp::Stopped,
            OperationError::TableLevel(_)
            | OperationError::MarginalLevel(_)
            | OperationError::TablesUnsupported
            | OperationError::FunctionMergeUnsupported => GiveUp::Invalid(e.to_string()),
            other => panic!("compiler produced invalid operands: {other}"),
        }
    }

    /// Say on stderr why the compile stopped, for a refused apply: what a
    /// benchmark log is read for to tell a memory stop from a deadline. The
    /// other give-ups print nothing; their callers say what they do next.
    pub(crate) fn report(&self) {
        if let GiveUp::Refused { .. } = self {
            eprintln!("[compile] stopped: {self}");
        }
    }
}

/// Arm `mark` ([`CompileRun::pair_mark`]) on `eng` until the scope drops.
fn pair_mark_scope(eng: &Engine, mark: Option<PairMark>) -> Option<tididi::limits::LimitScope<'_>> {
    let pairs = mark?.at(0, 1);
    Some(eng.limits().edit(|config| stopping_at(config, pairs)))
}

/// Move a mark by progress, armed by [`pair_mark_scope`], to where it stands
/// with `folded` of `clauses` in.
fn move_pair_mark(eng: &Engine, mark: Option<PairMark>, folded: usize, clauses: usize) {
    if let Some(mark @ PairMark::ByProgress(_)) = mark {
        let _before = eng.limits().install(stopping_at(eng.limits().armed(), mark.at(folded, clauses)));
    }
}

/// `config` with its conjunctions stopped at `pairs` output pairs.
fn stopping_at(config: LimitConfig, pairs: u64) -> LimitConfig {
    let rules = config.stop_rules().with_after_pairs(Some((pairs, StopAt::WorkUnits(0))));
    config.with_stop_rules(rules)
}

/// Whether the operation that just stopped had reached the pair mark
/// ([`CompileRun::pair_mark`]) armed on `eng`.
fn past_pair_mark(eng: &Engine) -> bool {
    let mark = eng.limits().armed().stop_rules().after_pairs;
    mark.is_some_and(|(pairs, _)| eng.limits().meters().pairs_in_flight >= pairs)
}

/// A compile whose inputs the crate built, as its caller reads it: a give-up
/// is reported and becomes `None`, for the caller's fallback.
///
/// # Panics
///
/// On [`GiveUp::Invalid`]: the crate built inputs that do not fit together.
pub(crate) fn settle<T>(result: Result<T, GiveUp>) -> Option<T> {
    reported(result).ok()
}

/// As [`settle`], for a caller that reads why the compile gave up: the
/// give-up is reported and returned.
///
/// # Panics
///
/// On [`GiveUp::Invalid`], as [`settle`].
pub(crate) fn reported<T>(result: Result<T, GiveUp>) -> Result<T, GiveUp> {
    match &result {
        Err(GiveUp::Invalid(why)) => panic!("the crate built a compile input that does not fit: {why}"),
        Err(give_up) => give_up.report(),
        Ok(_) => {}
    }
    result
}

/// The size every compile gate reads: pairs plus table words. A table level
/// (`--table-cap`) holds no pairs at its root or under it, so pairs alone
/// would measure a smaller diagram than the same run without tables.
pub(crate) fn gate_size(tdd: &Tdd) -> usize {
    tdd.pair_count() + tdd.table_words()
}

impl std::fmt::Display for GiveUp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GiveUp::Stopped => f.write_str("the compile stopped at its deadline"),
            GiveUp::Refused { limit, refused_bytes, level, memory } => {
                match (refused_bytes, level) {
                    (Some(b), _) => write!(
                        f,
                        "the allocator refused {b} bytes ({:.1} GiB) during apply (cap={limit:?})",
                        *b as f64 / (1u64 << 30) as f64,
                    )?,
                    (None, Some(_)) => write!(f, "apply refused a level on its price (cap={limit:?})")?,
                    (None, None) => write!(f, "apply reached a limit with no recorded allocator refusal (cap={limit:?})")?,
                }
                if let Some(level) = level {
                    write!(f, "; needed {} MiB, room {} MiB", level.needed_bytes / MIB, level.headroom_bytes / MIB)?;
                }
                write!(f, "; {memory}")
            }
            GiveUp::OutOfMemory => f.write_str("an allocation was refused while reducing the compiled diagram"),
            GiveUp::Invalid(why) => f.write_str(why),
        }
    }
}

impl std::error::Error for GiveUp {}

/// The process's memory when a compile gave up on a refused apply.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct MemoryAtStop {
    /// The allocator's address space less the pages it holds for reuse, what
    /// a purge would leave, when the apply last read its room: the unwind
    /// frees the apply's buffers, so a reading after it would show little in
    /// use. Read now if the library never read it.
    pub in_use: u64,
    /// The pages the allocator holds for reuse, which a purge returns.
    pub held: u64,
    /// The address-space limit, `None` when there is none.
    pub limit: Option<u64>,
}

impl MemoryAtStop {
    fn read() -> Self {
        let heap = crate::mem::HeapStats::read();
        MemoryAtStop {
            in_use: crate::mem::last_in_use_bytes().unwrap_or_else(|| heap.in_use()),
            held: heap.held,
            limit: crate::mem::rlimit_as_bytes(),
        }
    }
}

impl std::fmt::Display for MemoryAtStop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "in use {} MiB, held {} MiB, limit ", self.in_use / MIB, self.held / MIB)?;
        match self.limit {
            Some(limit) => write!(f, "{} MiB", limit / MIB),
            None => f.write_str("none"),
        }
    }
}

/// A give-up as the run reports it: a stop or a refusal ends the run without
/// a count, and inputs that do not fit fail the compile stage.
impl From<GiveUp> for Error {
    fn from(give_up: GiveUp) -> Self {
        match give_up {
            GiveUp::Stopped | GiveUp::Refused { .. } => Error::compile_gave_up(),
            GiveUp::OutOfMemory => Error::out_of_memory(),
            GiveUp::Invalid(why) => Error::Stage(format!("compile failed: {why}")),
        }
    }
}

/// The heap around one [`release_failed_compile`], and how its purge went:
/// `Err` carries the mallctl failure.
pub(crate) struct Released {
    pub(crate) before: crate::mem::HeapStats,
    pub(crate) after: crate::mem::HeapStats,
    pub(crate) purged: Result<(), libc::c_int>,
}

impl Released {
    /// The address space the allocator held, `mapped + retained`, before and
    /// after the purge, in whole MiB: the pair every purge report prints.
    pub(crate) fn held_mib(&self) -> (u64, u64) {
        let held = |heap: &crate::mem::HeapStats| (heap.mapped + heap.retained) / crate::MIB;
        (held(&self.before), held(&self.after))
    }
}

/// Give back what a failed compile left behind, before the next compile
/// starts on the same engine.
///
/// The failed compile's diagrams are already dropped. What outlives them is
/// the engine's retained apply scratch (`Engine::clear_scratch`: the sparse
/// workspace and level pools the failure left pinned at full capacity), freed
/// first so the purge can advise its pages away, and the allocator's dirty
/// pages, which the purge ([`crate::mem::purge_all_arenas`]) returns so the
/// next compile does not meet them as a refused mapping. Every
/// compile that follows a failed one on
/// the same engine runs this first: the model count's fallbacks and Shannon
/// split, and the plain compile's retry on a second vtree. So does every
/// fallback row that follows one that did not answer, compile or not.
pub(crate) fn release_failed_compile(eng: &Engine) -> Released {
    let before = crate::mem::HeapStats::read();
    eng.clear_scratch();
    let purged = crate::mem::purge_all_arenas();
    Released { before, after: crate::mem::HeapStats::read(), purged }
}

/// What a compile produces.
#[derive(Clone, Default)]
pub enum Output<'a> {
    /// The formula's Boolean diagram.
    #[default]
    Function,
    /// A counting diagram: each level is marginalized as soon as the last
    /// clause mentioning its variables lands, so the diagram's `model_count` is
    /// the formula's and memory is freed as the compile climbs.
    Count,
    /// [`Output::Count`] with literal weights: the marginalization carries
    /// values in `arithmetic` instead of integers, and the result holds the
    /// store [`tididi::Engine::weighted_value`] reads the weighted count from.
    WeightedCount {
        /// The weight of each literal, covering every formula variable.
        weights: RationalWeights,
        /// The domain the values are computed in.
        arithmetic: Arithmetic,
    },
    /// [`Output::Count`] of the formula with these variables ∃-forgotten during
    /// the compile, each at its completion node, so the diagram never
    /// materializes the projected cone. A forgotten variable is left free and
    /// counts ×2, so a caller divides the count by `2^`[`Compiled::forgotten`].
    /// Every leaf level stays Boolean, so a later forget can read its label.
    ProjectedCount(&'a [VarId]),
    /// The Boolean diagram of the formula with these variables ∃-forgotten
    /// during the compile, as [`Output::ProjectedCount`] forgets them, each
    /// left free. No level is marginalized, so a weighted fold can read the
    /// whole result.
    ProjectedFunction(&'a [VarId]),
}

/// What a whole-formula compile is being asked for.
///
/// [`CompileOptions::default`] is the plain Boolean compile with component detection —
/// `compile_cnf(eng, &formula, &vtree, CompileOptions::default())`.
#[derive(Default)]
pub struct CompileOptions<'a> {
    /// Which components to compile separately, and against which vtrees.
    pub plan: ComponentPlan<'a>,
    /// What the compile produces. Every variable it lists must belong to the
    /// formula (`1..=formula.num_vars()`).
    pub output: Output<'a>,
    /// The wall-clock the compile gives up at. When set it is also installed
    /// as the apply-level cut for this compile, so one giant un-yielding
    /// conjoin can be stopped mid-apply rather than only at a step boundary.
    /// `None` leaves any enclosing apply deadline in force.
    pub deadline: Option<Instant>,
}

/// What a finished compile returns.
pub struct Compiled {
    /// The compiled diagram, on the vtree described at [`compile_cnf`].
    pub diagram: Tdd,
    /// How many of the variables a projected [`Output`] forgets are free in
    /// `diagram`, each doubling its count: those ∃-forgotten, and those in no
    /// clause, which a component split leaves as free leaves of its home or a
    /// clause-free formula leaves unconstrained. Zero for a compile that forgets nothing.
    pub forgotten: usize,
    /// The largest diagram, in pairs, any step of the compile reached; the
    /// largest over the components of a split compile, which run one after
    /// another.
    pub peak_pairs: usize,
}

impl Compiled {
    /// The count `diagram` holds onto the variables a projected [`Output`]
    /// keeps: its model count with the doubling of each
    /// [`forgotten`](Self::forgotten) variable divided out. The plain model
    /// count for a compile that forgets nothing.
    pub(crate) fn projected_count(&self, eng: &Engine) -> Result<BigUint, OperationError> {
        Ok(eng.model_count(&self.diagram)? >> self.forgotten)
    }

    /// The weighted count `diagram` holds at its root for an
    /// [`Output::WeightedCount`] compile.
    ///
    /// A weighted compile stores no unsatisfiable node, so the formula is
    /// unsatisfiable when `diagram` is the false constant, whatever its
    /// weights. Returns `None` when readout is refused or `diagram` carries no
    /// weighted store.
    pub(crate) fn weighted_count(&self, eng: &Engine) -> Option<WeightedCount<WeightValue>> {
        if self.diagram.is_zero() {
            return Some(WeightedCount::Unsatisfiable);
        }
        eng.weighted_value(&self.diagram).ok().flatten().map(WeightedCount::Satisfiable)
    }
}

/// Compile a CNF formula into a canonical TDD, guided by the vtree.
///
/// By default ([`ComponentPlan::Detect`]) a formula whose clauses fall into
/// independent components, groups that share no variable, is compiled one
/// component at a time, each on a balanced vtree of its own, and the
/// components' diagrams are conjoined on one home; a formula with one component
/// is compiled on `vtree`. [`CompileOptions::plan`] can instead ask for the
/// whole formula on `vtree`, or for the caller's own component vtrees.
///
/// The result's vtree, the one its diagram carries, is a projection of a home,
/// and further operands are built on that home: [`and`](tididi::and) and the
/// other operations refuse operands on different homes. The home is `vtree`'s
/// own when `vtree` is on one and the formula is compiled whole and
/// unweighted; otherwise the compile makes a home of a copy of `vtree`,
/// weighted when the compile counts weights. A split compile's result is on a
/// projection of a home grafted from the components' vtrees and the free
/// variables, and a counting compile may rotate its projection to bring
/// marginal levels together; `vtree` itself is never changed.
///
/// An [`Err`] is a give-up, never a partial diagram, so any count taken from an
/// `Ok` is exact. A caller that runs this under a deadline it set — an attempt
/// self-limiting at the wall, a reactive single shot with a fallback — treats
/// [`GiveUp::Stopped`] as its own loss.
///
/// An empty clause makes the result the false diagram, on `vtree`.
///
/// # Errors
///
/// - [`GiveUp::Stopped`]: [`CompileOptions::deadline`] passed.
/// - [`GiveUp::Refused`]: an apply was refused under the limits of the batch
///   `eng` belongs to.
/// - [`GiveUp::OutOfMemory`]: an allocation was refused while reducing the
///   finished diagram.
/// - [`GiveUp::Invalid`]: `vtree`, or a component's vtree, does not place
///   exactly its formula's variables, or a [`ComponentPlan::Split`] does not
///   partition the formula; a projected variable is outside the formula, or
///   a literal weight is missing.
pub fn compile_cnf(
    eng: &Engine,
    formula: &CnfFormula,
    vtree: &Arc<Vtree>,
    opts: CompileOptions<'_>,
) -> Result<Compiled, GiveUp> {
    compile_with(eng, formula, vtree, opts, CompileRun::default())
}

/// [`compile_cnf`] under what the run sets for it (`run`).
pub(crate) fn compile_with(
    eng: &Engine,
    formula: &CnfFormula,
    vtree: &Arc<Vtree>,
    opts: CompileOptions<'_>,
    run: CompileRun<'_>,
) -> Result<Compiled, GiveUp> {
    let CompileOptions { plan, output, deadline } = opts;
    // The apply-level deadline, whose Drop restores the previous value on every
    // return and panic path.
    let _apply_deadline = deadline_scope(eng, deadline);
    let _pair_mark = pair_mark_scope(eng, run.pair_mark);

    component::check_vtree(formula.num_vars(), vtree)?;
    if let ComponentPlan::Split(components) = plan {
        component::check_partition(formula, components)?;
    }

    let mut weights = None;
    let forget: HashSet<VarId>;
    let output = match output {
        Output::Function => PassOutput::Function,
        Output::Count => PassOutput::Count,
        Output::WeightedCount { weights: algebra, arithmetic } => {
            // Literal tables cover a contiguous range starting at one. Ask
            // the library to validate its last required entry before either
            // a constant shortcut or a component can read the table.
            if formula.num_vars() > 0 {
                algebra.restated(&[VarId(formula.num_vars())])
                    .map_err(|error| GiveUp::Invalid(error.to_string()))?;
            }
            weights = Some(Weights::new(algebra, arithmetic));
            PassOutput::Count
        }
        Output::ProjectedCount(vars) => {
            forget = formula_vars(formula, vars)?;
            PassOutput::ProjectedCount(&forget)
        }
        Output::ProjectedFunction(vars) => {
            forget = formula_vars(formula, vars)?;
            PassOutput::ProjectedFunction(&forget)
        }
    };
    let job = CompileJob { deadline, output, run, constraints: None };
    eng.limits().poll_host_work(0).map_err(|error| GiveUp::from_operation(eng, error))?;

    // The empty clause is the constant false, which the whole-formula pass
    // answers at once: there is nothing to split into components.
    let plan = if crate::formula::has_empty_clause(formula) { ComponentPlan::Whole } else { plan };
    if !formula.clauses().is_empty() {
        match plan {
            ComponentPlan::Split(component_vtrees) => {
                return compile_split(eng, formula, component_vtrees, weights.as_ref(), job);
            }
            ComponentPlan::Detect => {
                if let Some(detected) = formula.detect_components() {
                    let split = detected_split(eng, formula, detected, weights.is_none() && job.output.marginalizes());
                    return compile_split(eng, formula, &split, weights.as_ref(), job);
                }
            }
            ComponentPlan::Whole => {}
        }
    }
    // A weighted compile runs on a home that holds the weights and an
    // unweighted count on a counted one ([`component::home_for`]); a home the
    // caller made is kept.
    let home = match (weights, vtree.home()) {
        (None, Some(home)) => home,
        (weights, _) => component::home_for(eng, Vtree::clone(vtree), weights, job.output.marginalizes())?,
    };
    let vtree = &home;
    if formula.clauses().is_empty() {
        let diagram = eng.one(vtree);
        // Every variable is free, ×2 in the raw count, a projected one included.
        let forgotten = output.forget().map_or(0, |forget| {
            (1..=vtree.num_vars()).filter(|&v| forget.contains(&VarId(v))).count()
        });
        return Ok(Compiled { diagram, forgotten, peak_pairs: 0 });
    }
    let mut result = compile_component(eng, formula, vtree, job)?;
    minimize_full(eng, &mut result.diagram, job.run.cofactor).map_err(|_| GiveUp::OutOfMemory)?;
    Ok(result)
}

/// The projected variables as a set, refusing ids outside the formula.
fn formula_vars(formula: &CnfFormula, vars: &[VarId]) -> Result<HashSet<VarId>, GiveUp> {
    vars.iter().map(|&var| {
        if var.0 == 0 || var.0 > formula.num_vars() {
            Err(GiveUp::Invalid(format!(
                "projected variable {} is outside the formula's 1..={} variables", var.0, formula.num_vars(),
            )))
        } else {
            Ok(var)
        }
    }).collect()
}

/// The weighted count of `formula` under `algebra`, computed in
/// `arithmetic`: the [`Output::WeightedCount`] compile, read at its root. It
/// marginalizes as it climbs, so it frees memory as the model count does.
///
/// The verdict is the diagram's: a weighted compile stores no unsatisfiable
/// node, so the formula is unsatisfiable exactly when the result is the false
/// constant, whatever its weights.
///
/// # Returns
///
/// `None` when the compile gives up, at `deadline` or refused under the batch
/// limits (a refusal is reported on stderr), when the readout is refused, or
/// when the result has no weighted value.
pub(crate) fn weighted_count(
    eng: &Engine,
    formula: &CnfFormula,
    vtree: &Arc<Vtree>,
    components: ComponentPlan<'_>,
    algebra: RationalWeights,
    arithmetic: Arithmetic,
    deadline: Option<Instant>,
) -> Option<WeightedCount<WeightValue>> {
    settle(compile_cnf(
        eng,
        formula,
        vtree,
        CompileOptions {
            plan: components,
            output: Output::WeightedCount { weights: algebra, arithmetic },
            deadline,
        },
    ))?
    .weighted_count(eng)
}

/// The model count of `formula`, one of `components` at a time: each
/// component's clauses are renumbered, `build_sub_vtree` builds its vtree,
/// and its count multiplies into the product before its diagram is dropped,
/// so the memory the count needs is the largest component's, not the sum.
/// Each variable in no component doubles the product. Equal components
/// ([`twins::Twins`]) are counted once, and `build_sub_vtree`, handed the
/// component's index and its renumbered formula, is asked for one vtree.
///
/// `forget` makes it the count [`Output::ProjectedCount`] gives, onto the
/// other variables: each component's count is divided by its own forgotten
/// variables before it enters the product, so the result needs no correction.
///
/// `deadline` is installed as the apply-level cut, as [`compile_cnf`] does. It
/// does not bound `build_sub_vtree`, which runs no library operation. `run`
/// is what the run sets for each component's compile.
///
/// # Returns
///
/// The count and the largest diagram size any component's compile reached, in
/// pairs; or why it gave up: a component's compile stopped at `deadline` or
/// was refused under the batch limits (a refusal is reported on stderr), or
/// `build_sub_vtree` built no vtree for a component, which gives up as a
/// stop at the deadline does.
pub(crate) fn model_count_streaming<F>(
    eng: &Engine,
    formula: &CnfFormula,
    components: &[Component],
    mut build_sub_vtree: F,
    forget: Option<&[VarId]>,
    deadline: Option<Instant>,
    run: CompileRun<'_>,
) -> Result<(BigUint, usize), GiveUp>
where
    F: FnMut(usize, &CnfFormula) -> Option<Arc<Vtree>>,
{
    let forget = reported(forget.map(|vars| formula_vars(formula, vars)).transpose())?;

    if formula.clauses().is_empty() {
        return Ok((
            BigUint::from(1u32) << component::streaming_free_var_count(formula, &[], forget.as_ref()),
            0,
        ));
    }

    let scratch = &mut component::RemapScratch::default();
    // Restored when the count returns, on every path.
    let _apply_deadline_guard = deadline_scope(eng, deadline);
    let _pair_mark = pair_mark_scope(eng, run.pair_mark);

    let mut total = BigUint::from(1u32);
    let mut peak = 0usize;
    let copies = twins::Twins::find(formula, components.iter(), forget.as_ref(), None, |_, _| true).copies();
    for (k, comp) in components.iter().enumerate().filter(|&(k, _)| copies[k] > 0) {
        if deadline_passed(deadline) {
            return Err(GiveUp::Stopped);
        }
        component::remap_component_clauses_into(scratch, formula, comp);
        let sub_formula = scratch.sub();
        let sub_vtree = build_sub_vtree(k, sub_formula).ok_or(GiveUp::Stopped)?;
        reported(component::check_vtree(sub_formula.num_vars(), &sub_vtree))?;
        let substituted = match run.marks {
            Some(marks) if forget.is_none() => gates::substitute(sub_formula, &sub_vtree, marks, &comp.local_to_global),
            _ => None,
        };
        if let Some(s) = &substituted {
            if s.refuted {
                return Ok((BigUint::ZERO, peak));
            }
            eprintln!(
                "[mc] gates: {} marked gates evaluated, {} constraints; {} of {} variables, {} of {} clauses left",
                s.gates,
                s.constraints.len(),
                s.formula.num_vars(),
                sub_formula.num_vars(),
                s.formula.clauses().len(),
                sub_formula.clauses().len()
            );
        }
        let (sub_formula, sub_vtree) = match &substituted {
            Some(s) => (&s.formula, s.vtree.clone()),
            None => (sub_formula, Arc::unwrap_or_clone(sub_vtree)),
        };
        // The projected variables, in this component's local numbering.
        let comp_forget =
            forget.as_ref().map(|forget| component::local_vars_in(&comp.local_to_global, forget));
        let output = comp_forget.as_ref().map_or(PassOutput::Count, PassOutput::ProjectedCount);
        let home = reported(component::home_for(eng, sub_vtree, None, output.marginalizes()))?;
        let job = CompileJob { deadline, output, run, constraints: substituted.as_ref().map(|s| &s.constraints) };
        let compiled = reported(compile_component(eng, sub_formula, &home, job))?;
        let sub_count = compiled.projected_count(eng).map_err(|_| GiveUp::OutOfMemory)?;
        peak = peak.max(compiled.peak_pairs);
        // A zero component zeroes the product: skip the rest of the loop.
        if sub_count == BigUint::ZERO {
            return Ok((sub_count, peak));
        }
        total *= sub_count.pow(copies[k]);
    }
    total <<= component::streaming_free_var_count(formula, components, forget.as_ref());
    Ok((total, peak))
}

#[cfg(test)]
mod tests;
