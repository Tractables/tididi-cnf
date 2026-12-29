//! Component compilation: the per-component compile-and-conjoin path driven
//! by `compile/mod.rs`. The descriptors it works from are
//! [`crate::vtree::ComponentVtree`] and [`crate::vtree::Component`].
//! Variable-disjoint components are compiled separately, each by the
//! bottom-up pass in `step.rs`, and conjoined on one home here; [`CompileJob`]
//! carries the caller's work order into that pass.

use std::borrow::Cow;
use std::collections::HashSet;

use tididi::Engine;
use tididi::diagram::{Tdd, Weights};
use tididi::restructure::TransportError;
use tididi::vtree::{Home, VarId, Vtree};
use vitri::cnf::CnfFormula;

use crate::vtree::{Component, ComponentVtree};
use super::{Compiled, GiveUp};
use super::minimize::minimize_full;
use super::step::compile_component;
use super::twins::Twins;

// ── Per-call compile inputs ──────────────────────────────────────────────────

/// The work order one compile is started with, handed down unchanged from
/// [`crate::compile::compile_cnf`] through the component split to each
/// component's own compile: when the attempt must stop and what it produces.
/// A per-component compile gets a copy whose output is restated in that
/// component's local variable numbering.
#[derive(Clone, Copy)]
pub(crate) struct CompileJob<'a> {
    /// Wall the whole attempt stops at, `None` for unbounded.
    pub(crate) deadline: Option<std::time::Instant>,
    /// What the pass produces.
    pub(crate) output: PassOutput<'a>,
    /// What the run sets for the compile.
    pub(crate) run: super::CompileRun<'a>,
    /// The formula's constraints ([`super::gates`]), by clause index, when its
    /// gates were substituted.
    pub(crate) constraints: Option<&'a super::gates::Constraints>,
}

/// [`super::Output`] as one pass reads it: the forgotten variables as a set
/// in the pass's own variable numbering. The weights are the home's.
#[derive(Clone, Copy)]
pub(crate) enum PassOutput<'a> {
    /// [`super::Output::Function`].
    Function,
    /// [`super::Output::Count`] and [`super::Output::WeightedCount`], which
    /// differ in their home's weights.
    Count,
    /// [`super::Output::ProjectedCount`].
    ProjectedCount(&'a HashSet<VarId>),
    /// [`super::Output::ProjectedFunction`].
    ProjectedFunction(&'a HashSet<VarId>),
}

impl<'a> PassOutput<'a> {
    /// Whether the pass follows a marginalize schedule: it does for every
    /// output but the Boolean function, the projected function only to time
    /// its forgets.
    pub(crate) fn scheduled(self) -> bool {
        !matches!(self, PassOutput::Function)
    }

    /// Whether the pass sums levels out.
    pub(crate) fn marginalizes(self) -> bool {
        matches!(self, PassOutput::Count | PassOutput::ProjectedCount(_))
    }

    /// The variables the pass ∃-forgets, `None` when it projects nothing.
    /// `Some` of an empty set is still a projecting pass: its leaf levels stay
    /// Boolean.
    pub(crate) fn forget(self) -> Option<&'a HashSet<VarId>> {
        match self {
            PassOutput::ProjectedCount(forget) | PassOutput::ProjectedFunction(forget) => Some(forget),
            _ => None,
        }
    }
}

// ── Helpers ───────────────────────────────────────────────────────────────────

/// The variables of a component, in its local numbering, whose global names
/// are in `global`.
pub(crate) fn local_vars_in(local_to_global: &[VarId], global: &HashSet<VarId>) -> HashSet<VarId> {
    local_to_global
        .iter()
        .enumerate()
        .filter(|(_, g)| global.contains(*g))
        .map(|(local, _)| VarId(local as u32 + 1))
        .collect()
}

/// Free-variable list for a split: the variables in `1..=total_vars` not
/// covered by any component's `local_to_global`.
fn collect_free_vars(components: &[ComponentVtree], total_vars: u32) -> Vec<VarId> {
    let in_component = covered_vars(total_vars, components.iter().map(|c| &c.component.local_to_global));
    (1..=total_vars)
        .map(VarId)
        .filter(|v| !in_component[v.idx()])
        .collect()
}

/// The number of variables in `formula.num_vars` covered by no component's
/// `local_to_global` and not in `forget`. These are *free* variables —
/// declared in `num_vars` but absent from every clause of every component —
/// and each contributes a factor of 2 to the model count; a projected one is
/// ∃-forgotten to a factor of 1. With no components, as for a formula with no
/// clauses, every variable is covered by none.
///
/// The streaming count builds each `sub_formula` with
/// `num_vars == component.local_to_global.len()` (see
/// [`remap_component_clauses_into`]), so its product runs only over
/// clause-appearing vars and drops free vars; the caller folds `2^free` on top.
/// The TDD-returning split handles this separately: the free vars are leaves
/// of its home (`collect_free_vars`), and a projected one is counted into
/// [`Compiled::forgotten`] instead of leaving it out.
pub(crate) fn streaming_free_var_count(
    formula: &CnfFormula,
    components: &[Component],
    forget: Option<&HashSet<VarId>>,
) -> usize {
    let covered = covered_vars(formula.num_vars(), components.iter().map(|component| &component.local_to_global));
    (1..=formula.num_vars())
        .map(VarId)
        .filter(|v| !covered[v.idx()] && !forget.is_some_and(|forget| forget.contains(v)))
        .count()
}

/// Which of the variables `1..=num_vars` some component's local-to-global map
/// names, indexed by variable.
fn covered_vars<'a>(num_vars: u32, maps: impl Iterator<Item = &'a Vec<VarId>>) -> Vec<bool> {
    let mut covered = vec![false; num_vars as usize];
    for &v in maps.flatten() {
        covered[v.idx()] = true;
    }
    covered
}

/// Reusable buffers for a loop that compiles one component at a time.
///
/// The loop remaps one component's clauses into a self-contained sub-formula
/// before every compile; the buffers here keep that remap from allocating a
/// fresh `Vec` per clause per component, which on a run of many small
/// components is the whole cost.
///
/// Nothing here is state: every field is fully overwritten by the next
/// [`remap_component_clauses_into`], so a `RemapScratch` carries no meaning
/// between calls and a caller may reuse or discard one freely.
pub(crate) struct RemapScratch {
    /// The remapped sub-formula. Clause `Vec`s keep their capacity across calls.
    sub: CnfFormula,
    /// `global_to_local` inverse of the component's `local_to_global`.
    global_to_local: Vec<Option<u32>>,
}

impl Default for RemapScratch {
    fn default() -> Self {
        RemapScratch {
            sub: empty_formula(),
            global_to_local: Vec::new(),
        }
    }
}

impl RemapScratch {
    /// The sub-formula the last [`remap_component_clauses_into`] built.
    pub(crate) fn sub(&self) -> &CnfFormula {
        &self.sub
    }
}

/// Remap a component's clauses from global `VarId`s to local `VarId`s (`1..=K`)
/// into `scratch`, producing a self-contained sub-formula, [`RemapScratch::sub`],
/// that can be compiled against the component's own vtree. The component's
/// implied clauses, already local, follow its own.
pub(crate) fn remap_component_clauses_into(scratch: &mut RemapScratch, formula: &CnfFormula, component: &Component) {
    let Component { clause_indices, local_to_global, implied } = component;
    use vitri::cnf::{Clause, Literal};
    // Invert local_to_global so we can map each global var back to its local index.
    invert_local_to_global_into(&mut scratch.global_to_local, local_to_global);
    let global_to_local = &scratch.global_to_local;

    // The formula owns its clauses behind `CnfFormula::new`, so the buffer
    // leaves the previous sub-formula (a move, no allocation), is rewritten in
    // place, and goes back through the constructor at the end. Grow-or-truncate
    // rather than reallocate: the surviving clauses keep their literal
    // capacity, which is the whole point of the scratch.
    let num_vars = local_to_global.len() as u32;
    let mut clauses = std::mem::replace(&mut scratch.sub, empty_formula()).into_clauses();
    clauses.resize_with(clause_indices.len() + implied.len(), || Clause { literals: Vec::new() });
    // Literals are pushed into the retained `Vec` rather than handed to
    // `Clause::new`, whose `debug_assert!` re-checks "each variable at most
    // once". `local_to_global` is injective, so the remap is a bijection on the
    // component's variables: it can neither merge two distinct variables nor
    // split one, and the source clause already passed that check when it was
    // built. Nothing is unchecked here that was ever checked.
    for (slot, &ci) in clause_indices.iter().enumerate() {
        let lits = &mut clauses[slot].literals;
        lits.clear();
        for lit in formula.clauses()[ci].literals.iter() {
            let local = global_to_local[lit.var.idx()]
                .expect("component clause references variable not in component");
            lits.push(Literal::new(vitri::cnf::VarId::from_idx(local as usize), lit.positive));
        }
    }
    for (slot, clause) in clauses[clause_indices.len()..].iter_mut().zip(implied) {
        slot.literals.clone_from(&clause.literals);
    }
    // Every local index is below `local_to_global.len()`, so the constructor's
    // range check cannot fail; it costs one more pass over the literals.
    scratch.sub = CnfFormula::new(num_vars, clauses).expect("a remapped component names only local variables");
}

/// The formula with no variables and no clauses: the scratch's resting state.
fn empty_formula() -> CnfFormula {
    CnfFormula::new(0, Vec::new()).expect("an empty formula is valid")
}

/// Invert a component's `local_to_global` map (local index → global `VarId`)
/// into `out`, a `global_var_idx → Some(local_idx)` lookup (`None` for globals
/// not in this component).
fn invert_local_to_global_into(out: &mut Vec<Option<u32>>, local_to_global: &[VarId]) {
    let max_global = local_to_global.iter().map(|v| v.0).max().unwrap_or(0) as usize;
    out.clear();
    out.resize(max_global + 1, None);
    for (local, &global) in local_to_global.iter().enumerate() {
        out[global.idx()] = Some(local as u32);
    }
}

// ── Checks ───────────────────────────────────────────────────────────────────

/// Whether `vtree` places exactly `n` variables, one leaf each: a
/// variable with no leaf has nowhere to put its clauses, and a leaf with no
/// variable of the formula would be counted free.
pub(crate) fn check_vtree(n: u32, vtree: &Vtree) -> Result<(), GiveUp> {
    if vtree.num_leaves() == n && (1..=n).all(|v| vtree.leaf_of(VarId(v)).is_some()) {
        return Ok(());
    }
    Err(GiveUp::Invalid(format!(
        "the vtree's {} leaves are not the formula's {n} variables",
        vtree.num_leaves(),
    )))
}

/// Whether `components` partition `formula`: every clause in exactly one
/// component, every variable in at most one, and each component's clauses
/// naming only its own variables, with a vtree over their local numbering.
pub(crate) fn check_partition(formula: &CnfFormula, components: &[ComponentVtree]) -> Result<(), GiveUp> {
    let invalid = |why: String| Err(GiveUp::Invalid(format!("the split does not partition the formula: {why}")));
    // Which component each variable is in, by variable index.
    let mut owner: Vec<Option<usize>> = vec![None; formula.num_vars() as usize];
    for (k, ComponentVtree { component, vtree }) in components.iter().enumerate() {
        check_vtree(component.local_to_global.len() as u32, vtree)?;
        for v in &component.local_to_global {
            match (v.0 as usize).checked_sub(1).and_then(|i| owner.get_mut(i)) {
                Some(slot @ None) => *slot = Some(k),
                Some(Some(_)) => return invalid(format!("variable {} is in two components", v.0)),
                None => return invalid(format!("variable {} is not the formula's", v.0)),
            }
        }
    }
    let mut placed = vec![false; formula.clauses().len()];
    for (k, ComponentVtree { component, .. }) in components.iter().enumerate() {
        for &ci in &component.clause_indices {
            let Some(clause) = formula.clauses().get(ci) else {
                return invalid(format!("clause {ci} is not the formula's"));
            };
            if std::mem::replace(&mut placed[ci], true) {
                return invalid(format!("clause {ci} is in two components"));
            }
            if let Some(lit) = clause.literals.iter().find(|lit| owner[lit.var.idx()] != Some(k)) {
                return invalid(format!("clause {ci} names variable {}, which its component does not", lit.var.idx() + 1));
            }
        }
    }
    match placed.iter().position(|&p| !p) {
        Some(ci) => invalid(format!("clause {ci} is in no component")),
        None => Ok(()),
    }
}

// ── The split ────────────────────────────────────────────────────────────────

/// The split [`super::ComponentPlan::Detect`] compiles: each of the
/// `detected` clause groups with its variables in ascending order and a
/// balanced vtree over them, the default for a caller that passes one vtree
/// for the whole formula. Each vtree is a home, counted when `sums`
/// ([`home_for`]).
pub(crate) fn detected_split(eng: &Engine, formula: &CnfFormula, detected: Vec<Vec<usize>>, sums: bool) -> Vec<ComponentVtree> {
    detected
        .into_iter()
        .map(|clause_indices| {
            let component = Component::from_clauses(formula, clause_indices);
            let vtree = crate::vtree::bound(eng, Vtree::balanced(component.local_to_global.len() as u32), sums);
            ComponentVtree { vtree, component }
        })
        .collect()
}

/// Compile each component on a home of its own, in its local numbering, move
/// it onto one home over all of the formula's variables, conjoin the parts
/// there and minimize the result. That home is the components' vtrees
/// chained with the free variables, weighted by `weights` when the job counts
/// weights; a component sits on its vtree weighted by the table restated in
/// its numbering, so its summed regions move onto the whole home under equal
/// weights. Each
/// component's sub-formula is remapped when its turn comes, so only one is
/// alive at a time. A component equal to an earlier one ([`Twins`]) on an
/// equal vtree is not compiled: it takes a copy of that one's diagram, moved
/// onto its own variables.
///
/// A component that gives up ends the compile with its give-up; an UNSAT
/// component makes the result `Tdd::zero` on the whole home, and the rest
/// are not compiled.
pub(crate) fn compile_split(
    eng: &Engine,
    formula: &CnfFormula,
    components: &[ComponentVtree],
    weights: Option<&Weights>,
    job: CompileJob<'_>,
) -> Result<Compiled, GiveUp> {
    let forget = job.output.forget();
    let free_vars = collect_free_vars(components, formula.num_vars());
    let whole = components
        .iter()
        .map(|c| c.vtree.renamed(|local| c.component.local_to_global[local.idx()], formula.num_vars()))
        .collect::<Result<Vec<_>, _>>()
        .and_then(|renamed| Vtree::graft(&renamed, &free_vars))
        .map_err(|error| GiveUp::Invalid(format!("the components do not graft: {error}")))?;
    let home = home_for(eng, whole, weights.cloned(), job.output.marginalizes())?;
    let twins = Twins::find(
        formula,
        components.iter().map(|c| &c.component),
        forget,
        weights.map(Weights::algebra),
        |a, b| components[a].vtree.same_tree(&components[b].vtree),
    );
    let moved = |diagram: Cow<'_, Tdd>, map: &dyn Fn(VarId) -> VarId| match eng.transport(diagram, &home, map, 0) {
        Ok((moved, _)) => Ok(moved),
        Err(refused) => Err(match refused.error {
            TransportError::Operation(e) => GiveUp::from_operation(eng, e),
            structural => GiveUp::Invalid(format!("a component does not move onto the whole home: {structural}")),
        }),
    };
    let mut parts: Vec<Tdd> = Vec::with_capacity(components.len());
    // The variables each component forgot, by component.
    let mut forgot: Vec<usize> = Vec::with_capacity(components.len());
    let mut peak_pairs = 0;
    let mut scratch = RemapScratch::default();
    for (k, ComponentVtree { vtree: sub_vtree, component }) in components.iter().enumerate() {
        let l2g = &component.local_to_global;
        let first = twins.first(k);
        if first < k {
            parts.push(moved(Cow::Borrowed(&parts[first]), &|v| l2g[twins.local(v)])?);
            forgot.push(forgot[first]);
            continue;
        }
        remap_component_clauses_into(&mut scratch, formula, component);
        let comp_forget;
        let output = match job.output {
            PassOutput::ProjectedCount(forget) => {
                comp_forget = local_vars_in(l2g, forget);
                PassOutput::ProjectedCount(&comp_forget)
            }
            PassOutput::ProjectedFunction(forget) => {
                comp_forget = local_vars_in(l2g, forget);
                PassOutput::ProjectedFunction(&comp_forget)
            }
            output => output,
        };
        let own = match weights {
            Some(weights) => {
                let local = weights.algebra().restated(l2g).expect("a component's variables are the formula's, all weighted");
                home_for(eng, Vtree::clone(sub_vtree), Some(Weights::new(local, weights.arithmetic())), output.marginalizes())?
            }
            None => match sub_vtree.home() {
                Some(own) => own,
                None => home_for(eng, Vtree::clone(sub_vtree), None, output.marginalizes())?,
            },
        };
        let comp = compile_component(eng, scratch.sub(), &own, CompileJob { output, ..job })?;
        forgot.push(comp.forgotten);
        peak_pairs = peak_pairs.max(comp.peak_pairs);
        if comp.diagram.is_zero() {
            return Ok(Compiled { diagram: eng.zero(&home), forgotten: 0, peak_pairs });
        }
        parts.push(moved(Cow::Owned(comp.diagram), &|v| l2g[v.idx()])?);
    }
    // No compile sees a free variable, so a projected one is counted as
    // forgotten here: the count then covers every projected ×2 on every plan.
    let forgotten = forgot.iter().sum::<usize>()
        + forget.map_or(0, |forget| free_vars.iter().filter(|v| forget.contains(v)).count());
    while parts.len() > 1 {
        let mut pairs = parts.into_iter();
        let mut folded = Vec::with_capacity(pairs.len().div_ceil(2));
        while let Some(a) = pairs.next() {
            folded.push(match pairs.next() {
                Some(b) => eng.and(a, b).map_err(|e| GiveUp::from_operation(eng, e))?,
                None => a,
            });
        }
        parts = folded;
    }
    let mut diagram = parts.pop().unwrap_or_else(|| eng.one(&home));
    minimize_full(eng, &mut diagram, job.run.cofactor).map_err(|_| GiveUp::OutOfMemory)?;
    Ok(Compiled { diagram, forgotten, peak_pairs })
}

/// `vtree` bound to `eng` as a home: weighted by `weights` when given,
/// counted when its diagrams are summed out (`sums`) without weights, plain
/// otherwise. A counted home stores a pair a node repeats above a summed-out
/// level once, with its number of copies; the library keeps that form for
/// unweighted sums only. An unweighted `vtree` that is already a home stays
/// the home it is.
pub(crate) fn home_for(eng: &Engine, vtree: Vtree, weights: Option<Weights>, sums: bool) -> Result<Home, GiveUp> {
    let vtree = eng.bind_vtree(vtree);
    match (weights, vtree.home()) {
        (Some(weights), _) => Home::weighted(vtree, weights),
        (None, Some(home)) => Ok(home),
        (None, None) if sums => Home::counted(vtree),
        (None, None) => Ok(Home::new(vtree)),
    }
    .map_err(|error| GiveUp::Invalid(error.to_string()))
}

#[cfg(test)]
#[path = "tests/component.rs"]
mod tests;
