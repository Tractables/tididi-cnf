//! The compile attempts the model count runs, and how each is built.
//!
//! One attempt is one formula plus the per-component vtrees it will be compiled
//! on. The primary compile, the no-SBVA retry and a Shannon cofactor's compile
//! take the tree vitri built beside the reduction each is made of; the
//! bisection retry, the unreduced retry and a cofactor compiled as it stands
//! have no such pairing and build their own trees through [`attempt_on`],
//! bounded by the time limit the attempt will be
//! compiled against, then hand them to the same constructor. All end at the
//! same `CompileAttempt`, so an attempt cannot arrive at the compile
//! half-built. [`count_attempt`] compiles one under panic isolation and says
//! why it gave no count, as a [`Stopped`].

use std::time::Instant;

use num_bigint::BigUint;
use vitri::cnf::CnfFormula;

use super::recovery::Counted;
use crate::compile::model_count_streaming;
use crate::frontend::FrontendVtree;
use crate::stage::Run;
use crate::stage::attempt::{Stopped, compiled};
use crate::vtree::{Component, ComponentVtree, VtreeBuild, whole_formula_component};

/// One attempt of a streaming model-count compile: a formula, and its
/// components with their vtrees, pre-built by the caller.
pub(super) struct CompileAttempt {
    /// The formula this attempt compiles.
    pub(super) formula: CnfFormula,
    /// The formula's components and their vtrees, in the order the compile
    /// drains them.
    pub(super) components: Vec<ComponentVtree>,
    /// `2^k` lift from this attempt's formula back to the base formula's
    /// space, which [`count_attempt`] folds into the count it returns (the
    /// correction invariant, in the `mc` module doc). The unreduced retry and
    /// a cofactor compiled as it stands carry 0: each compiles its formula
    /// directly.
    pub(super) lift_pow2: u32,
    /// The formula's marked gates, which the compile evaluates.
    pub(super) marks: Option<std::sync::Arc<vitri::preprocess::GateMarks>>,
}

/// Compile `attempt`: `model_count_streaming` over its pre-built vtrees,
/// under panic isolation ([`compiled`]), with what the run sets for it,
/// against `deadline`. Returns `(count, peak_size)`, the count lifted by the
/// attempt's `lift_pow2`, or why the compile gave no count; a panic is
/// logged as `[mc] compile: panicked: ...`.
pub(super) fn count_attempt(run: &Run<'_>, attempt: CompileAttempt, deadline: Option<Instant>) -> Result<Counted, Stopped> {
    let CompileAttempt { formula, components, lift_pow2, marks } = attempt;
    let (components, vtrees): (Vec<_>, Vec<_>) = components.into_iter().map(|cv| (cv.component, cv.vtree)).unzip();
    // The compile asks for one vtree per component, in order.
    let mut vtrees = vtrees.into_iter();
    let compile = crate::compile::CompileRun { marks: marks.as_ref(), ..run.compile };
    let (count, peak) = compiled(run, "[mc] compile", || {
        model_count_streaming(run.eng, &formula, &components, |_sub| vtrees.next(), None, deadline, compile)
    })?;
    Ok((count << lift_pow2, peak))
}

/// The count of `reduced`, what a frontend left of a formula, times
/// `2^lift_pow2`: settled by the preprocessing when `vtree` says it resolved
/// every variable (the lift alone) or refuted the formula (0), and otherwise
/// compiled on the tree vitri built for it against `deadline`. The one
/// reading of a frontend's outcome for every count that runs a frontend: the
/// root's, a retry's and a cofactor's.
pub(super) fn count_reduced(
    run: &Run<'_>,
    reduced: CnfFormula,
    vtree: FrontendVtree,
    lift_pow2: u32,
    deadline: Option<Instant>,
) -> Result<Counted, Stopped> {
    match vtree {
        FrontendVtree::Built(built) => {
            count_attempt(run, attempt_from_vitri_build(reduced, built.bind(run), lift_pow2), deadline)
        }
        FrontendVtree::FullyResolved => Ok((BigUint::from(1u32) << lift_pow2, 0)),
        FrontendVtree::Refuted => Ok((BigUint::ZERO, 0)),
    }
}

/// Consume a vitri frontend attempt's already-built vtree into one compile
/// attempt.
///
/// This is the only unpacking path for paired whole-run frontend results. The
/// primary and checkpointed retry attempts must use the tree vitri built over
/// their own reduced formula; rebuilding here would separate the two halves of
/// vitri's result and repeat construction work.
pub(super) fn attempt_from_vitri_build(
    formula: CnfFormula,
    built: VtreeBuild,
    lift_pow2: u32,
) -> CompileAttempt {
    let marks = built.marks;
    let components = built.components.unwrap_or_else(|| {
        let component = Component { implied: built.implied, ..whole_formula_component(&formula) };
        vec![ComponentVtree { vtree: built.root, component }]
    });
    CompileAttempt { formula, components, lift_pow2, marks }
}

/// An attempt for `formula` on the construction `spec`, every component's
/// vtree built up front by vitri, its count lifted by `lift_pow2`: the
/// unreduced retry's and a cofactor's compiled as it stands, both on vitri's
/// portfolio with no lift, and the bisection retry's on the kept reduction.
/// `None` when the construction fails. The tree is built under
/// [`Run::tree_options`] for `deadline`, the wall the attempt will be compiled
/// against.
pub(super) fn attempt_on(
    run: &Run<'_>,
    formula: &CnfFormula,
    spec: &str,
    lift_pow2: u32,
    deadline: Option<Instant>,
) -> Option<CompileAttempt> {
    let built = run.tree(formula, spec, &run.tree_options(deadline))?;
    Some(attempt_from_vitri_build(formula.clone(), built, lift_pow2))
}

#[cfg(test)]
#[path = "tests/attempt.rs"]
mod tests;
