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
use tididi::OperationError;
use vitri::cnf::CnfFormula;

use super::recovery::Counted;
use crate::budget::{deadline_passed, vtree_deadline};
use crate::compile::{GiveUp, model_count_streaming};
use crate::frontend::FrontendVtree;
use crate::stage::{Run, panic_payload_message};
use crate::vtree::{
    Component, ComponentVtree, VtreeBuild, VtreeOptions, build_vtree_with_components, built_or_give_up, whole_formula_component,
};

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
}

/// Why a count of the model count gave no answer: the run's limit passed,
/// which ends the count; or, with time left, the compile stopped at a
/// deadline of its own, ran out of memory, reached the size cap or panicked,
/// or no compile started.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Stopped {
    /// The run's limit passed.
    Limit,
    /// The compile stopped at a deadline its caller gave it, short of the
    /// run's limit.
    OwnDeadline,
    /// An apply or an allocation was refused under the memory budget;
    /// `refused_bytes` is the request the allocator refused, when it was one.
    Memory { refused_bytes: Option<u64> },
    /// An apply reached the output cap.
    Size,
    /// The compile panicked, with this message; a refused allocation unwinds
    /// as one.
    Panicked(String),
    /// No compile ran: the frontend or the tree construction failed.
    NotStarted,
}

impl Stopped {
    /// What a compile's `give_up` means to the model count: the run's limit
    /// when it has passed, whatever the compile reports, else the give-up's
    /// own cause.
    pub(super) fn of(run: &Run<'_>, give_up: GiveUp) -> Self {
        if deadline_passed(run.deadline) {
            return Stopped::Limit;
        }
        match give_up {
            GiveUp::Stopped => Stopped::OwnDeadline,
            GiveUp::Refused { limit: OperationError::OutputCap, .. } => Stopped::Size,
            GiveUp::Refused { refused_bytes, .. } => Stopped::Memory { refused_bytes },
            GiveUp::OutOfMemory => Stopped::Memory { refused_bytes: None },
            GiveUp::Invalid(why) => unreachable!("an invalid compile input panics before it is returned: {why}"),
        }
    }

    /// A count that started no compile: the run's limit when it has passed,
    /// else [`Stopped::NotStarted`].
    pub(super) fn not_started(run: &Run<'_>) -> Self {
        if deadline_passed(run.deadline) { Stopped::Limit } else { Stopped::NotStarted }
    }
}

impl std::fmt::Display for Stopped {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Stopped::Limit => f.write_str("the time limit passed"),
            Stopped::OwnDeadline => f.write_str("the compile stopped at its own deadline"),
            Stopped::Memory { refused_bytes: Some(b) } => write!(f, "the compile ran out of memory ({b} bytes refused)"),
            Stopped::Memory { refused_bytes: None } => f.write_str("the compile ran out of memory"),
            Stopped::Size => f.write_str("the compile reached the size cap"),
            Stopped::Panicked(msg) => write!(f, "the compile panicked: {msg}"),
            Stopped::NotStarted => f.write_str("no compile started: the frontend or the tree failed"),
        }
    }
}

/// Compile `attempt`: `model_count_streaming` over its pre-built vtrees,
/// under panic isolation, with what the run sets for it, against `deadline`.
/// Returns `(count, peak_size)`, the count lifted by the attempt's
/// `lift_pow2`, or why the compile gave no count; a panic is logged as
/// `[mc] compile: panicked: ...`.
pub(super) fn count_attempt(run: &Run<'_>, attempt: CompileAttempt, deadline: Option<Instant>) -> Result<Counted, Stopped> {
    let CompileAttempt { formula, components, lift_pow2 } = attempt;
    let (components, vtrees): (Vec<_>, Vec<_>) = components.into_iter().map(|cv| (cv.component, cv.vtree)).unzip();
    // The compile asks for one vtree per component, in order.
    let mut vtrees = vtrees.into_iter();
    let compiled = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        model_count_streaming(run.eng, &formula, &components, |_sub| vtrees.next(), None, deadline, run.compile)
    }));
    match compiled {
        Ok(Ok((count, peak))) => Ok((count << lift_pow2, peak)),
        Ok(Err(give_up)) => Err(Stopped::of(run, give_up)),
        Err(payload) => {
            let msg = panic_payload_message(payload.as_ref());
            eprintln!("[mc] compile: panicked: {msg}");
            Err(Stopped::Panicked(msg))
        }
    }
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
    let components = built.components.unwrap_or_else(|| {
        let component = Component { implied: built.implied, ..whole_formula_component(&formula) };
        vec![ComponentVtree { vtree: built.root, component }]
    });
    CompileAttempt { formula, components, lift_pow2 }
}

/// An attempt for `formula` on the construction `spec`, every component's
/// vtree built up front by vitri, its count lifted by `lift_pow2`: the
/// unreduced retry's and a cofactor's compiled as it stands, both on vitri's
/// portfolio with no lift, and the bisection retry's on the kept reduction.
/// `None` when the construction fails, as [`built_or_give_up`] reads it.
///
/// `deadline` is the wall the attempt will be compiled against, and its vtree
/// construction respects it too: an attempt that spends its window building a
/// tree defeats the window it was given.
pub(super) fn attempt_on(
    run: &Run<'_>,
    formula: &CnfFormula,
    spec: &str,
    lift_pow2: u32,
    deadline: Option<Instant>,
) -> Option<CompileAttempt> {
    let ctx = VtreeOptions::default()
        .with_deadline(vtree_deadline(deadline))
        .with_run_policy(run.config);
    let built = run.config.vtree_time.time(|| build_vtree_with_components(formula, spec, &ctx));
    let built = built_or_give_up(built)?.bind(run);
    Some(attempt_from_vitri_build(formula.clone(), built, lift_pow2))
}

#[cfg(test)]
#[path = "tests/attempt.rs"]
mod tests;
