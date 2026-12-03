//! The projected weighted model count.
//!
//! The stages of [`run_pwmc_count`], the independent-component decomposition
//! two of them share (`pwmc_decompose`), and the weighted compile-evaluate
//! they end in. The integer sibling is `pmc.rs`.

use num_rational::BigRational;
use num_traits::One;
use std::time::Instant;

use vitri::cnf::CnfFormula;

use super::{Run, run_isolated};
use super::projected::{
    CountVtree, Stage, Step, Trace, counting_vtree, enumerate_show, projected_arjun_budget_ms, projection_step,
    run_projected_bundle, run_stages, trivial_residual,
};
use crate::frontend::record::Outcome;
use crate::problem::WeightedCount;
use crate::enumeration::{EnumLimits, WeightedModels, allsat_share_ms};
use crate::output::Projected;
use crate::problem::{Domain, Problem, ShowSet, Weighted, problem_show};

/// The one vitri configuration for top-level PWMC preprocessing.
///
/// The Arjun budget is the projected one, [`projected_arjun_budget_ms`] for a
/// formula of `num_vars` variables, never past what the program deadline
/// still has at `now` ([`crate::budget::clamped_to_deadline_ms`]).
///
/// The caller already owns the whole-program deadline and the Arjun policy,
/// so an available Arjun window is passed as `Exact` with no
/// `budget_ms` scale to derive it a second time. Once the deadline is spent,
/// Arjun is switched off and its budget returns to `Derived`; vitri's projected
/// strengthening and BVE still run.
fn pwmc_preprocess_config(
    parent: &crate::config::Config,
    num_vars: u64,
    program_deadline: Option<Instant>,
    now: Instant,
) -> vitri::RunConfig {
    let exact_ms = crate::budget::clamped_to_deadline_ms(
        projected_arjun_budget_ms(parent.time_limit_ms, num_vars),
        program_deadline,
        now,
    );
    crate::frontend::request::projection_stage(
        parent,
        vitri::cnf::Mode::Pwmc,
        program_deadline,
        exact_ms.map(std::time::Duration::from_millis),
        vitri::config::ProjectionPolicy::Full,
    )
}

/// The `(negative, positive)` literal weights per variable.
type LiteralWeights = [(BigRational, BigRational)];

/// The weighted projected instance a stage is asked about: the show set and the
/// per-literal weights.
#[derive(Clone, Copy)]
struct PwmcCase<'a> {
    /// Show (Y) variables; `None` when every variable is shown. An empty set
    /// is a pure feasibility factor.
    show: Option<&'a ShowSet>,
    /// The `(negative, positive)` literal weights per variable.
    weights: &'a LiteralWeights,
}

/// Who asks [`pwmc_show_enum_fastpath`] for an enumeration, which sets its
/// AllSAT wall, its model cap and whether it forecasts its count.
#[derive(Clone, Copy)]
enum PwmcEnumeration {
    /// The enumerate-show stage: AllSAT under half the run's time limit and
    /// the default model cap, with the count forecast ([`enumerate_show`]), so
    /// an enumeration heading past its wall returns the rest of it to the
    /// compile.
    Stage,
    /// A component of the decomposition before vitri: the stage's wall and
    /// cap, with no forecast.
    InputComponent,
    /// A component of the decomposition after preprocessing
    /// (`pwmc_solve_component`): AllSAT under `allsat_wall_ms`, a tight wall,
    /// so a component with many feasible projections does not spend its share
    /// of the run enumerating before it compiles, and under
    /// `model_budget_override` in place of the default cap when set, which
    /// lets AllSAT exhaust a small-show component's projections. No forecast.
    ReducedComponent { allsat_wall_ms: u64, model_budget_override: Option<u64> },
}

/// The weighted show-set enumeration: the sweep and AllSAT add up the rational
/// weight of each feasible projection, with the wall, cap and forecast
/// `asker` sets. Declines on symmetric weights and when there is no show set.
/// Neither enumeration runs past `run`'s wall.
fn pwmc_show_enum_fastpath(
    run: &Run<'_>,
    formula: &CnfFormula,
    case: PwmcCase<'_>,
    asker: PwmcEnumeration,
) -> Option<WeightedCount<BigRational>> {
    let PwmcCase { show, weights } = case;
    // Symmetric weights make PWMC a scaled projected count, which
    // `symmetric_subsumption` streams.
    if weights.iter().all(|(negative, positive)| negative == positive) {
        return None;
    }
    let half_the_limit = || allsat_share_ms(run.config.time_limit_ms, 0.5);
    let (allsat_wall_ms, model_budget_override, forecast) = match asker {
        PwmcEnumeration::Stage => (half_the_limit(), None, true),
        PwmcEnumeration::InputComponent => (half_the_limit(), None, false),
        PwmcEnumeration::ReducedComponent { allsat_wall_ms, model_budget_override } => {
            (allsat_wall_ms, model_budget_override, false)
        }
    };
    if crate::enumeration::no_enum() {
        // to16: `TIDIDI_NO_ENUM=showfirst` puts the show-first diagram in the
        // enumeration's place, on its wall.
        let show_first = std::env::var("TIDIDI_NO_ENUM").is_ok_and(|v| v == "showfirst");
        return if show_first { pwmc_show_first(run, formula, case, allsat_wall_ms) } else { None };
    }
    let limits = EnumLimits { allsat_wall_ms, model_budget_override, skip_near_full: false, deadline: run.deadline };
    let work = &run.config.work;
    enumerate_show("[pwmc]", formula, show?, WeightedModels::new(weights), limits, forecast, work)
}

/// Weighted compile + evaluate — the terminal PWMC phase. Builds the
/// (projection-aware) vtree, compiles the whole formula once on the full
/// budget, folds the diagram under the rational weights, and returns the PWMC
/// value in `work`'s own space, or `None` if the compile gave up
/// (deadline/OOM). The value is returned, so the independent-component
/// decomposition can multiply per-component results, and the lift is left to
/// the one seam. The verdict is the diagram's: the fold cannot tell a
/// satisfiable formula that weighs zero from an unsatisfiable one.
fn pwmc_compile_evaluate(
    run: &Run<'_>,
    work: &CnfFormula,
    trace: &Trace,
    case: PwmcCase<'_>,
) -> Option<WeightedCount<BigRational>> {
    let eng = run.eng;
    let PwmcCase { show, weights } = case;

    // The projection-aware vtree places the projected-out (weight-1) vars deep,
    // so the compile forgets them before the show-cone combine at the top of
    // the vtree. A projected instance is mostly projected-out vars, and
    // projecting after the compile would materialize a diagram far wider than
    // the show-projected result needs.
    let vtree_started = Instant::now();
    let CountVtree { built, projected: projected_in_vtree } = counting_vtree(run, work, show)?;
    let vtree_ms = vtree_started.elapsed().as_millis();

    // Panic-isolated: a compile OOM becomes `None`, scored unsolved, instead of
    // aborting the process. This compile sets no `CompileOptions::deadline`:
    // the run's own apply-level deadline, which the driver installs around
    // the whole run, is its wall bound.
    run_isolated("[pwmc] compile", || {
        // With a show set, forget the projected-out vars during the compile,
        // so the diagram is already projected.
        let output = if show.is_some() {
            crate::compile::Output::ProjectedFunction(&projected_in_vtree)
        } else {
            crate::compile::Output::Function
        };
        let plan = crate::compile::ComponentPlan::from_components(built.components.as_deref());
        let compile = crate::compile::CompileOptions { plan, output, ..crate::compile::CompileOptions::default() };
        let clock = crate::work::CompileClock::start(&run.config.work);
        // An apply-deadline cut returns `None` here: scored unsolved.
        let compiled = crate::compile::settle(crate::compile::compile_with(
            eng,
            &built.conjoined(work),
            &built.root,
            compile,
            run.compile,
        ))?;
        let compile_ms = clock.compile_ms(0);
        let value = evaluate_weighted_diagram(eng, &compiled, weights)?;
        trace.print_compile("[pwmc]", work, vtree_ms, compile_ms, projected_in_vtree.len(), show.map_or(0, ShowSet::len));
        Some(value)
    })
}

/// Fold `compiled` under `weights`: the diagram says whether `work` has a model
/// (since a zero or cancelling weight makes a satisfiable formula weigh zero),
/// and each forgotten variable divides the fold by 2.
/// The projected function ∃hidden. F as a diagram over the show set, built by
/// deciding the show variables in the counting vtree's leaf order with an
/// incremental SAT call where no known model covers the decision: a node the
/// solver refutes is ⊥, a full show assignment it extends is ⊤, and two nodes
/// whose restricted formulas agree (the same depth and the same clauses over
/// show variables satisfied) share one diagram. The count is the diagram's
/// weighted fold, the hidden variables free (weight 1 each, ×2 divided out).
/// `None` when the wall passes or the solver stops.
fn pwmc_show_first(
    run: &Run<'_>,
    work: &CnfFormula,
    case: PwmcCase<'_>,
    wall_ms: u64,
) -> Option<WeightedCount<BigRational>> {
    use std::collections::HashMap;
    use tididi::diagram::Tdd;
    use vitri::sat::{CaDiCal, Status};

    let PwmcCase { show, weights } = case;
    let show = show?;
    let started = Instant::now();
    let wall = started + std::time::Duration::from_millis(wall_ms);
    let wall = run.deadline.map_or(wall, |deadline| deadline.min(wall));
    let CountVtree { built, .. } = counting_vtree(run, work, Some(show))?;
    let vtree_ms = started.elapsed().as_millis();
    let eng = run.eng;
    let home = tididi::vtree::Home::new(std::sync::Arc::clone(&built.root));
    // The show variables in vtree leaf order, as DIMACS numbers.
    let order: Vec<i32> = built
        .root
        .leaf_bottomup()
        .map(|(_, v)| v)
        .filter(|&v| show.contains(crate::convert::formula_var(v)))
        .map(|v| v.0 as i32)
        .collect();
    let n_show = order.len();
    let position: HashMap<i32, usize> = order.iter().enumerate().map(|(i, &v)| (v, i)).collect();
    // The clauses over a show variable, indexed; per show position and
    // polarity, the indices of those its literal satisfies.
    let mut sat_by: Vec<[Vec<usize>; 2]> = vec![[Vec::new(), Vec::new()]; n_show];
    let mut mixed = 0usize;
    for clause in work.clauses() {
        let mut touched = false;
        for lit in &clause.literals {
            if let Some(&p) = position.get(&(lit.var.get() as i32)) {
                sat_by[p][usize::from(lit.positive)].push(mixed);
                touched = true;
            }
        }
        mixed += usize::from(touched);
    }
    let mut solver = CaDiCal::new()?;
    crate::formula::add_clauses_to_solver(&mut solver, work);
    for &v in &order {
        solver.freeze(v);
    }

    struct Walk<'a> {
        eng: &'a tididi::Engine,
        home: &'a tididi::vtree::Home,
        order: &'a [i32],
        sat_by: &'a [[Vec<usize>; 2]],
        solver: CaDiCal,
        memo: HashMap<(usize, Vec<u64>), Tdd>,
        wall: Instant,
        calls: u64,
        nodes: u64,
        hits: u64,
    }
    impl Walk<'_> {
        /// The diagram of the projected function under the decisions
        /// `alpha` (the first `alpha.len()` show variables); `model` holds
        /// the solver's values for every show position when a model of the
        /// formula under `alpha` is known.
        fn go(&mut self, alpha: &mut Vec<i32>, satisfied: &mut Vec<u64>, model: Option<Vec<bool>>) -> Option<Tdd> {
            let d = alpha.len();
            let key = (d, satisfied.clone());
            if let Some(g) = self.memo.get(&key) {
                self.hits += 1;
                return Some(g.clone());
            }
            self.nodes += 1;
            if Instant::now() > self.wall {
                return None;
            }
            let model = match model {
                Some(model) => model,
                None => {
                    for &lit in alpha.iter() {
                        self.solver.assume(lit);
                    }
                    self.calls += 1;
                    match self.solver.solve() {
                        Status::Unsatisfiable => {
                            let g = self.eng.zero(self.home);
                            self.memo.insert(key, g.clone());
                            return Some(g);
                        }
                        Status::Unknown => return None,
                        Status::Satisfiable => {}
                    }
                    let order = self.order;
                    order.iter().map(|&v| self.solver.val(v) > 0).collect()
                }
            };
            if d == self.order.len() {
                let g = self.eng.one(self.home);
                self.memo.insert(key, g.clone());
                return Some(g);
            }
            let x = self.order[d];
            let mut branches: [Option<Tdd>; 2] = [None, None];
            for value in [model[d], !model[d]] {
                let child_model = (value == model[d]).then(|| model.clone());
                let newly: Vec<usize> = self.sat_by[d][usize::from(value)]
                    .iter()
                    .copied()
                    .filter(|&c| satisfied[c / 64] & (1 << (c % 64)) == 0)
                    .collect();
                for &c in &newly {
                    satisfied[c / 64] |= 1 << (c % 64);
                }
                alpha.push(if value { x } else { -x });
                let g = self.go(alpha, satisfied, child_model);
                alpha.pop();
                for &c in &newly {
                    satisfied[c / 64] &= !(1 << (c % 64));
                }
                branches[usize::from(value)] = Some(g?);
            }
            let [g0, g1] = branches;
            let (g0, g1) = (g0?, g1?);
            let pos = self.eng.literal(self.home, x).ok()?;
            let neg = self.eng.literal(self.home, -x).ok()?;
            let g = self.eng.or(self.eng.and(pos, g1).ok()?, self.eng.and(neg, g0).ok()?).ok()?;
            self.memo.insert(key, g.clone());
            Some(g)
        }
    }

    let mut walk = Walk { eng, home: &home, order: &order, sat_by: &sat_by, solver, memo: HashMap::new(), wall, calls: 0, nodes: 0, hits: 0 };
    let diagram = run_isolated("[pwmc] show-first", || walk.go(&mut Vec::new(), &mut vec![0; mixed.div_ceil(64)], None));
    eprintln!(
        "[pwmc] show-first: show {n_show}, mixed clauses {mixed}, nodes {}, SAT calls {}, shared {}, vtree {vtree_ms} ms, total {} ms, {}",
        walk.nodes, walk.calls, walk.hits, started.elapsed().as_millis(),
        if diagram.is_some() { "answered" } else { "stopped" },
    );
    let diagram = diagram?;
    let forgotten = (work.num_vars() as usize).saturating_sub(n_show);
    let compiled = crate::compile::Compiled { diagram, forgotten, peak_pairs: 0 };
    evaluate_weighted_diagram(eng, &compiled, weights)
}

fn evaluate_weighted_diagram(
    eng: &tididi::Engine,
    compiled: &crate::compile::Compiled,
    weights: &LiteralWeights,
) -> Option<WeightedCount<BigRational>> {
    use num_bigint::BigInt;

    let g = &compiled.diagram;
    if !eng.is_sat(g).ok()? {
        return Some(WeightedCount::Unsatisfiable);
    }
    let sr = crate::convert::rational_weight_algebra(weights);
    let value = eng.evaluate(g, &sr).ok()?;
    Some(WeightedCount::Satisfiable(
        value / BigRational::from_integer(BigInt::from(1) << compiled.forgotten),
    ))
}

/// Solve a single independent component's PWMC standalone: bounded show-enumeration
/// first (cheap when the component's show is small), else the full
/// compile-evaluate on the component alone, in the component's own space —
/// the seam folds the global preprocessing lift once. Returns `None` if neither
/// path solves the component (the caller then aborts decomposition and keeps
/// the monolith path).
fn pwmc_solve_component(
    run: &Run<'_>,
    sub: &CnfFormula,
    local_show: &ShowSet,
    weights: &LiteralWeights,
) -> Option<WeightedCount<BigRational>> {
    // Component AllSAT budget: two regimes by show count.
    //  - 1..=21 show vars: at most 2^show ≤ 2M feasible projections, so
    //    AllSAT can exhaust the component when given the models and wall.
    //    Components are sorted ascending by size in `pwmc_decompose`, so the
    //    cheap ones already completed before any 19..21-show component runs;
    //    give it the remaining wall (preserving 15s for the compile fallback)
    //    and override the model cap to 2^show.
    //  - > 21 show vars: 2^show is too large to exhaust by blocking clauses;
    //    keep the tight 4s probe for nearly-UNSAT components.
    const EXHAUSTIBLE_SHOW_MAX: u32 = 21;
    const COMPILE_RESERVE_MS: u64 = 15_000;
    const NO_WALL_MS: u64 = 120_000;
    const TIGHT_ALLSAT_MS: u64 = 4000;

    let show_ct = local_show.len() as u32;
    let (allsat_ms, model_override) = if (1..=EXHAUSTIBLE_SHOW_MAX).contains(&show_ct) {
        let remaining_ms = crate::budget::left_ms(run.deadline).unwrap_or(NO_WALL_MS);
        (remaining_ms.saturating_sub(COMPILE_RESERVE_MS).max(TIGHT_ALLSAT_MS), Some(1u64 << show_ct))
    } else {
        (TIGHT_ALLSAT_MS, None)
    };
    let case = PwmcCase { show: Some(local_show), weights };
    let asker = PwmcEnumeration::ReducedComponent { allsat_wall_ms: allsat_ms, model_budget_override: model_override };
    if let Some(v) = pwmc_show_enum_fastpath(run, sub, case, asker) {
        return Some(v);
    }
    // Compile-evaluate the component alone (`build_vtree` sees one connected
    // component, so no grafting / product blow-up). Projecting the weight-1
    // (non-show) vars at the CNF level via BVE first can explode the clause set
    // (resolution blowup) and turn an easy component into a compile that never
    // finishes, where the unprojected component compiles cheaply by forgetting
    // in the diagram. So only adopt the BVE residual when it has no more
    // clauses; otherwise pass the unprojected component and let
    // `pwmc_compile_evaluate` ∃-forget the non-show vars in the diagram. An
    // empty residual clause ⇒ UNSAT ⇒ 0.
    let t_bve = Instant::now();
    let reduced = vitri::projection::eliminate_hidden(sub, local_show)
        .expect("the show set names variables of the component it came from");
    let bve_ms = t_bve.elapsed().as_millis();
    if crate::formula::has_empty_clause(&reduced) {
        return Some(WeightedCount::Unsatisfiable);
    }
    let (formula, preprocess_ms) = if reduced.clauses().len() <= sub.clauses().len() {
        (&reduced, bve_ms)
    } else {
        (sub, 0)
    };
    let trace = Trace { input_vars: sub.num_vars(), input_clauses: sub.clauses().len(), preprocess_ms };
    pwmc_compile_evaluate(run, formula, &trace, case)
}

/// Evaluate a one-variable component `group` over `var`: each clause is a unit
/// forcing `var`. Returns `None` when both polarities are forced, or the forced
/// literal's weight in `weights` (1 for a projected variable, which
/// [`problem_weight_tables`] pins to 1).
fn eval_singleton(
    formula: &CnfFormula,
    group: &[usize],
    var: vitri::cnf::VarId,
    weights: &LiteralWeights,
) -> Option<BigRational> {
    let (mut pos, mut neg) = (false, false);
    for &ci in group {
        for lit in &formula.clauses()[ci].literals {
            if lit.positive {
                pos = true;
            } else {
                neg = true;
            }
        }
    }
    if pos && neg {
        return None;
    }
    let (w_neg, w_pos) = &weights[var.idx()];
    Some(if pos { w_pos.clone() } else { w_neg.clone() })
}

struct PartitionedComponents<'a> {
    substantial: Vec<(usize, &'a Vec<usize>)>,
    singletons: Vec<(vitri::cnf::VarId, &'a Vec<usize>)>,
}

/// Partition component clause-groups into substantial (>= 2 variables) and
/// singleton (1 variable) components, enforcing `policy`'s minimum component
/// count, show cap, and sort order.
fn partition_components<'a>(
    formula: &CnfFormula,
    groups: &'a [Vec<usize>],
    mask: &vitri::cnf::ShowMask,
    policy: DecomposePolicy,
) -> Option<PartitionedComponents<'a>> {
    let mut substantial: Vec<(usize, &'a Vec<usize>)> = Vec::new();
    let mut singletons: Vec<(vitri::cnf::VarId, &'a Vec<usize>)> = Vec::new();
    for g in groups {
        let vars = formula.component_vars(g);
        if vars.len() >= 2 {
            if policy.show_cap.is_some_and(|cap| vars.iter().filter(|&&v| mask.is_show(v)).count() > cap) {
                return None;
            }
            substantial.push((vars.len(), g));
        } else if let &[var] = vars.as_slice() {
            singletons.push((var, g));
        }
    }
    if substantial.len() < 2 {
        return None;
    }
    if policy.sort_cheap_first {
        substantial.sort_by_key(|&(nvars, _)| nvars);
    }
    Some(PartitionedComponents { substantial, singletons })
}

/// Independent-component decomposition for PWMC, behind [`decompose_input`] and
/// [`decompose_reduced`]. PWMC is multiplicative over variable-disjoint
/// components: PWMC(F₁∧F₂) = PWMC(F₁)·PWMC(F₂) when var(F₁)∩var(F₂)=∅. The
/// monolithic compile grafts the component vtrees into one diagram whose size
/// is the product of the component diagram sizes; solving each component alone
/// and multiplying pays their sum instead.
///
/// Runs only on two or more components of at least two variables each; a
/// one-variable component is read off its unit clauses ([`eval_singleton`]).
/// `policy` says which components decline it and in which order they are
/// solved. `solve` answers one component in its own variable space; a `None`
/// from it declines the whole decomposition, and the caller falls through with
/// its budget intact.
fn pwmc_decompose<F>(
    problem: &Problem<Weighted>,
    policy: DecomposePolicy,
    label: &str,
    mut solve: F,
) -> Option<WeightedCount<BigRational>>
where
    F: FnMut(&CnfFormula, &ShowSet, &LiteralWeights) -> Option<WeightedCount<BigRational>>,
{
    use std::collections::HashSet;
    let show = problem.show.as_ref()?;
    let formula = &problem.formula;
    let mask = show.mask(formula.num_vars());
    let weights = problem_weight_tables(problem);
    let groups = formula.detect_components()?;
    let PartitionedComponents { substantial, singletons } =
        partition_components(formula, &groups, &mask, policy)?;
    // An empty clause anywhere ⇒ UNSAT ⇒ PWMC 0. `detect_components` puts the
    // empty clauses in a group of their own, which names no variable and which
    // the singleton loop below cannot read, so answer here.
    if crate::formula::has_empty_clause(formula) {
        return Some(WeightedCount::Unsatisfiable);
    }
    let mut product = <Weighted as Domain>::one();
    let mut covered: HashSet<vitri::cnf::VarId> = HashSet::new();
    for &(_, group) in &substantial {
        let (sub, local_to_global) = formula.extract_component(group);
        let local_show = problem_show(&mask.restrict(&local_to_global));
        let local_weights: Vec<_> = local_to_global
            .iter()
            .map(|&global| {
                if mask.is_show(global) {
                    covered.insert(global);
                }
                weights[global.idx()].clone()
            })
            .collect();
        product = product * solve(&sub, &local_show, &local_weights)?;
    }
    // Singleton (1-var) components: each clause is a unit forcing that var. Both
    // polarities forced ⇒ UNSAT ⇒ 0. A forced show var contributes its forced
    // weight; a forced projected var contributes only feasibility (×1). No compile.
    for &(v, group) in &singletons {
        let Some(w) = eval_singleton(formula, group, v, &weights) else {
            return Some(WeightedCount::Unsatisfiable);
        };
        if mask.is_show(v) {
            covered.insert(v);
            product = product.map(|product| product * w);
        }
    }
    // Show vars present in no component at all are genuinely free → (w_pos + w_neg).
    for var in show.iter_vars() {
        if !covered.contains(&var) {
            let (w_neg, w_pos) = &weights[var.idx()];
            product = product.map(|product| product * (w_pos + w_neg));
        }
    }
    eprintln!(
        "{}: {} substantial components, show {}, vars {}",
        label,
        substantial.len(),
        show.len(),
        formula.num_vars(),
    );
    Some(product)
}

/// Which components [`pwmc_decompose`] takes on, and in which order.
#[derive(Clone, Copy)]
struct DecomposePolicy {
    /// Decline as soon as a component has more show vars than this.
    show_cap: Option<usize>,
    /// Solve the components by ascending variable count.
    sort_cheap_first: bool,
}

/// Before vitri, where components are only enumerated: at most 80 show vars
/// each, in discovery order.
const INPUT_DECOMPOSE: DecomposePolicy = DecomposePolicy { show_cap: Some(80), sort_cheap_first: false };

/// After preprocessing: no show cap, cheapest first, which
/// `pwmc_solve_component`'s budget relies on.
const REDUCED_DECOMPOSE: DecomposePolicy = DecomposePolicy { show_cap: None, sort_cheap_first: true };

/// The `(negative, positive)` literal weights per variable of a weighted
/// projected problem, in the problem's own order: a show var takes its declared
/// weights (default 1 each polarity), a projected var is pinned to 1. With no
/// show set every var is a show var.
fn problem_weight_tables(
    problem: &Problem<Weighted>,
) -> Vec<(BigRational, BigRational)> {
    let n = problem.formula.num_vars() as usize;
    let one = BigRational::one();
    let mut weights = vec![(one.clone(), one); n];
    for (idx, pair) in problem.weights.iter().enumerate().take(n) {
        if problem.show.as_ref().is_none_or(|show| show.contains(vitri::cnf::VarId::from_idx(idx))) {
            weights[idx] = pair.clone();
        }
    }
    weights
}

/// Stage: independent-component decomposition on the raw formula, before vitri.
///
/// For a formula whose monolithic compile runs out of time or memory while
/// every component is small enough to enumerate. Each component is only
/// enumerated, never compiled, and a component with more than 80 show vars
/// declines the stage: that one is left to preprocessing and the compile,
/// with the whole budget. Any miss falls through to vitri preprocessing with
/// the budget intact.
fn decompose_input(run: &Run<'_>, problem: &Problem<Weighted>) -> Step<Weighted> {
    let decomposed = pwmc_decompose(
        problem,
        INPUT_DECOMPOSE,
        "[pwmc] decompose",
        |sub, local_show, weights| {
            let case = PwmcCase { show: Some(local_show), weights };
            pwmc_show_enum_fastpath(run, sub, case, PwmcEnumeration::InputComponent)
        },
    );
    decomposed.map_or(Step::Decline, Step::Answer)
}

/// Stage: the one projection-preserving vitri call ([`vitri::bundle::preprocess`]).
///
/// It owns Arjun minimization, projected strengthening, BVE, show renumbering,
/// equivalence weight folds and the exact rational lift, and vitri's
/// projection keep gate decides whether its Arjun result is kept. There is
/// intentionally no second caller-side gate here, and an error keeps the raw
/// problem.
///
/// `declared_weights` are the instance's own `c p weight` lines, as parsed.
/// [`vitri::bundle::preprocess`] is told which variables the file weighs, not the
/// resolved table, so the declaration itself has to reach this call.
fn preprocess(
    run: &Run<'_>,
    problem: &Problem<Weighted>,
    declared_weights: Option<&vitri::cnf::WeightTable>,
) -> Step<Weighted> {
    let config =
        pwmc_preprocess_config(run.config, problem.formula.num_vars() as u64, run.deadline, Instant::now());
    let work = &run.config.work;
    projection_step(problem, declared_weights, &config, work, "[pwmc] preprocessing", "the raw formula")
}

/// Stage: small-show weighted enumeration, then weighted projected AllSAT.
///
/// For a formula with few show variables among many, whose compile grows
/// past what the run can hold. Unlike PMC's, its AllSAT has no near-full
/// feasibility skip and never takes the widened wall.
fn enumerate(run: &Run<'_>, problem: &Problem<Weighted>) -> Step<Weighted> {
    let weights = problem_weight_tables(problem);
    let case = PwmcCase { show: problem.show.as_ref(), weights: &weights };
    pwmc_show_enum_fastpath(run, &problem.formula, case, PwmcEnumeration::Stage).map_or(Step::Decline, Step::Answer)
}

/// Stage: independent-component decomposition on the reduced residual.
///
/// Projection-set minimization and the CNF-level ∃ on projected vars can split
/// a formula that was connected before preprocessing (for example into two
/// low-width components whose joint diagram is their product). Each component
/// gets a budgeted enumeration and then its own compile
/// ([`pwmc_solve_component`]), cheapest first. Any miss falls through to the
/// monolith.
fn decompose_reduced(run: &Run<'_>, problem: &Problem<Weighted>) -> Step<Weighted> {
    let decomposed = pwmc_decompose(
        problem,
        REDUCED_DECOMPOSE,
        "[pwmc] decompose-reduced",
        |sub, local_show, weights| pwmc_solve_component(run, sub, local_show, weights),
    );
    decomposed.map_or(Step::Decline, Step::Answer)
}

/// Stage: symmetric-weight subsumption by the streaming count.
///
/// When every variable's two literal weights are equal — the all-1 case where
/// PWMC degenerates to projected model counting, or any uniform "5 5"-style
/// weighting — each model contributes the same constant ∏_{show} w_pos
/// regardless of assignment, so PWMC = (∏_{show} w_pos) × PMC. Stream the
/// integer projected count by the streaming count ([`super::count_streaming`])
/// with the hidden variables forgotten, and scale,
/// instead of the monolithic Boolean compile + rational fold, which must
/// materialize the whole diagram that streaming never builds. On a decline
/// (deadline/OOM) the monolithic stage follows. Projected vars are weight-1
/// (symmetric by default), so the test reduces to "all show weights symmetric".
fn symmetric_subsumption(run: &Run<'_>, problem: &Problem<Weighted>, trace: &Trace) -> Step<Weighted> {
    use num_bigint::BigInt;
    let weights = problem_weight_tables(problem);
    if weights.iter().any(|(negative, positive)| negative != positive) {
        return Step::Decline;
    }
    let work = &problem.formula;
    // ∏ over show vars of the (symmetric) literal weight; the tables pin every
    // projected var to 1. A free show var (in no clause of `work`) carries its
    // w_pos here; the streaming count counts it ×2, which makes it
    // w_pos + w_neg = 2·w_pos.
    let weight_product: BigRational = weights.iter().map(|(_, positive)| positive).product();
    let forget = problem.forgotten_vars();
    // Streaming and the monolithic compile each answer formulas the other
    // does not. Streaming runs first, on the run's whole wall, and a `None`
    // falls through to the monolithic compile.
    let t_stream = Instant::now();
    let streamed = super::count_streaming(run, work, Some(&forget)).ok();
    if let Some((pmc_present, _peak)) = streamed {
        // `pmc_present` is the projected count over `work`'s full var space:
        // The forget set ∃-forgets the projected vars (free projected vars
        // → ×1) and the streaming engine already counts free show vars at ×2, so
        // it needs no free-var correction. The projected count is zero exactly
        // when `work` has no model; the weight product cannot say that.
        let value = if pmc_present == num_bigint::BigUint::ZERO {
            WeightedCount::Unsatisfiable
        } else {
            WeightedCount::Satisfiable(BigRational::from_integer(BigInt::from(pmc_present)) * &weight_product)
        };
        eprintln!(
            "[pwmc] symmetric-subsumption: counted by streaming in {}ms (∏show w={}, preprocessing {}ms, {}c→{}c)",
            t_stream.elapsed().as_millis(),
            weight_product,
            trace.preprocess_ms,
            trace.input_clauses,
            work.clauses().len(),
        );
        return Step::Answer(value);
    }
    eprintln!(
        "[pwmc] symmetric-subsumption: streaming gave up (memory or deadline) — compile next"
    );
    Step::Decline
}

/// Stage: the weighted compile and rational fold — the terminal PWMC phase.
fn compile_evaluate(run: &Run<'_>, problem: &Problem<Weighted>, trace: &Trace) -> Step<Weighted> {
    let weights = problem_weight_tables(problem);
    let case = PwmcCase { show: problem.show.as_ref(), weights: &weights };
    match pwmc_compile_evaluate(run, &problem.formula, trace, case) {
        Some(value) => Step::Answer(value),
        // Say that the compile gave up: "declined" would conflate a stage
        // that did not apply with a compile that ran and did not finish.
        None => {
            eprintln!("[pwmc] no answer: the compile gave up");
            Step::Decline
        }
    }
}

/// The projected weighted count of a vitri bundle, `outcome` as its record
/// describes it: refuted, or the trivial residual and the weighted compile,
/// which runs on the bundle's vtree with nothing preprocessed. The record's
/// exact lift is applied once, to the answer.
pub(crate) fn run_pwmc_bundle(
    run: &Run<'_>,
    outcome: Outcome<Weighted>,
) -> Result<Projected<WeightedCount<BigRational>>, crate::Error> {
    eprintln!("[pwmc] arithmetic: exact rational");
    let compile = |problem: &Problem<Weighted>, trace: &Trace| compile_evaluate(run, problem, trace);
    run_projected_bundle(run, "pwmc", outcome, &compile)
}

/// Projected weighted model counting (PWMC). Combines the projected count's
/// ∃-projection with a fold of the rational weights (`Engine::evaluate`):
/// count the weighted assignments to the show set that extend to a model,
/// weighting only show-var literals.
///
///   `PWMC = evaluate(∃forgotten. f, w) / 2^forgotten`
///
/// Semantics: weights live on show vars only. Per the MC 2026 format, weights on
/// projected (Y) vars are semantically ill-defined for PWMC, so they are pinned
/// to 1 here (regardless of any stray `c p weight` line). With projected vars at
/// weight 1, every step is the rational analogue of the PMC path: each forgotten
/// var, made free by the real OR-projection, contributes a clean factor 2 in the
/// rational fold — hence the exact `/2^forgotten`.
///
/// Soundness: identical to the PMC path. BVE of a projected var is clause-level
/// ∃; since projected vars are weight-1, eliminating them at the CNF level loses
/// no weight bookkeeping (the factor we would have divided out simply never
/// appears). The component-local BVE preserves ids, so the show set and the
/// weight tables stay keyed to the component formula; the top-level vitri bridge
/// separately returns both keyed to its final reduced formula.
///
/// Without a show set every variable is shown, and the count is a plain
/// weighted one: the decompositions and the enumeration, which work on the
/// show set, do not run.
pub(crate) fn run_pwmc_count(
    run: &Run<'_>,
    problem: Problem<Weighted>,
    meta: &vitri::cnf::CnfMeta,
) -> Result<Projected<WeightedCount<BigRational>>, crate::Error> {
    // Every stage answers in exact rationals, which no rewrite approximates.
    eprintln!("[pwmc] arithmetic: exact rational");
    let preprocess = |problem: &Problem<Weighted>, _: &Trace| preprocess(run, problem, meta.declared_weights());
    let trivial = |problem: &Problem<Weighted>, trace: &Trace| trivial_residual("[pwmc] trivial", problem, trace);
    let symmetric = |problem: &Problem<Weighted>, trace: &Trace| symmetric_subsumption(run, problem, trace);
    let compile = |problem: &Problem<Weighted>, trace: &Trace| compile_evaluate(run, problem, trace);
    if problem.show.is_none() {
        return run_stages(problem, &[&preprocess, &trivial, &symmetric, &compile], run.deadline, &run.config.work);
    }
    let decompose_input = |problem: &Problem<Weighted>, _: &Trace| decompose_input(run, problem);
    let enumerate = |problem: &Problem<Weighted>, _: &Trace| enumerate(run, problem);
    let decompose_reduced = |problem: &Problem<Weighted>, _: &Trace| decompose_reduced(run, problem);
    let stages: [Stage<'_, Weighted>; 7] =
        [&decompose_input, &preprocess, &enumerate, &trivial, &decompose_reduced, &symmetric, &compile];
    run_stages(problem, &stages, run.deadline, &run.config.work)
}

#[cfg(test)]
#[path = "tests/pwmc.rs"]
mod tests;
