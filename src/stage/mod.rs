//! The pipelines the driver dispatches to, one module per mode, and what
//! they share.
//!
//! `function.rs` is the plain compile: vitri's compile preprocessing, the
//! compile on the vtree paired with it, and the bisection retry behind it.
//! `mc/` is the model count: Arjun reduces the formula, the primary compile
//! runs on the reduction, and the fallbacks and Shannon split follow it; under
//! an explicit `--vtree` that tree is the only one and no stage builds
//! another. Each mode also
//! answers a vitri bundle, compiling its reduced formula on its vtree.
//! `wmc.rs` is the weighted count, `pmc.rs` the projected count and `pwmc.rs`
//! the weighted projected count. `projected.rs` is what the two projected
//! counts share: the stage seam they are written on, their common stages and
//! their counting vtree. `conditioning.rs` is the projected count's
//! show-variable conditioning and `structured_count.rs` its count over a
//! separator. Every stage reads the run through [`Run`], a leaf compile that
//! may panic runs under [`run_isolated`] or, in the plain compile and the
//! model count, [`attempt::compiled`], those two share the bisection retry
//! (`attempt.rs`), and the model count's Shannon split on a bundle and the
//! weighted projected count share [`count_streaming`]. All of them call
//! `compile` and `vtree`; nothing below them calls back up
//! here.

use std::cell::RefCell;
use std::time::Instant;

use num_bigint::BigUint;
use tididi::Engine;
use tididi::vtree::VarId;
use vitri::cnf::CnfFormula;

use crate::budget::vtree_deadline;
use crate::compile::{CompileRun, GiveUp, model_count_streaming};
use crate::config::Config;
use crate::vtree::{
    VtreeBuild, VtreeOptions, build_vtree, build_vtree_with_components, built_or_give_up, spec_family, split_components,
};

mod attempt;
mod conditioning;
mod function;
mod mc;
mod pmc;
mod projected;
mod pwmc;
mod show_walk;
mod structured_count;
mod wmc;

pub(crate) use function::{run_function_bundle, run_function_compile};
pub(crate) use mc::{run_mc_bundle, run_mc_count};
pub(crate) use pmc::{run_pmc_bundle, run_pmc_count};
pub(crate) use pwmc::{run_pwmc_bundle, run_pwmc_count};
pub(crate) use wmc::{run_wmc_bundle, run_wmc_count};

/// The vtree spec a stage builds its own trees on, wherever it does not take
/// the run's: vitri's portfolio. The model count's unreduced retry and Shannon
/// cofactors, PMC's shatter components and conditioning branches, and the
/// weighted count's reduced attempt build on it.
const PORTFOLIO_VTREE_SPEC: &str = "portfolio";

/// The construction a retry rebuilds on after the first compile failed:
/// vitri's hypergraph bisection, which keeps each clause's variables
/// together.
///
/// Three retries use it: the model count's no-SBVA retry, which asks vitri
/// for it beside the re-reduction on coloring-like inputs, where it keeps the
/// clause structure that motivated removing SBVA; and the bisection retry of
/// the plain compile and of the model count, when the compile on the
/// portfolio's vtree runs out of memory ([`attempt::retry_on_bisection`]). It is
/// caller policy, not a vtree path of this crate's: vitri parses the spec and
/// owns the construction.
pub(crate) const RETRY_VTREE_SPEC: &str = "hypergraph-bisect:imbalance=0.40";

/// Whether a compile that gave up gets the retry on [`RETRY_VTREE_SPEC`]: its
/// vtree came from the default portfolio, not an explicit `--vtree` or a
/// bundle; the portfolio's winner, `pick`, is not already of the retry's
/// family; and the compile's `deadline` had not passed at `now`.
///
/// A compile stops at its deadline or for memory: an apply refused under the
/// batch limits ([`crate::compile::GiveUp::Refused`]), or an allocation
/// refused in the final reduction ([`crate::compile::GiveUp::OutOfMemory`]).
/// Where the compile ran to `deadline`, time left means it ran out of memory,
/// whichever it reports; the plain compile also stops its first tree short of
/// `deadline` once its footprint nears the address-space limit, to leave the
/// retry time, and a first compile stops at a number of output pairs
/// ([`crate::compile::CompileRun::pair_mark`]).
fn bisect_retry_applies(
    explicit_vtree: bool,
    pick: Option<&str>,
    deadline: Option<Instant>,
    now: Instant,
) -> bool {
    !explicit_vtree
        && pick.is_none_or(|pick| spec_family(pick) != spec_family(RETRY_VTREE_SPEC))
        && deadline.is_none_or(|deadline| now < deadline)
}

/// What every stage of one run reads: the engine it compiles on, the resolved
/// configuration, the run's wall, and what the run sets for each compile, and
/// where it names the tree its main compile starts on. The driver builds it
/// once; a stage that needs more is handed it beside the run.
#[derive(Clone, Copy)]
pub(crate) struct Run<'a> {
    pub(crate) eng: &'a Engine,
    pub(crate) config: &'a Config,
    /// The run's wall, `None` when it has none.
    pub(crate) deadline: Option<Instant>,
    pub(crate) compile: CompileRun<'a>,
    /// The vtree construction the run's main compile last started on, by its
    /// spec: the plain compile's portfolio winner, or its retry's
    /// construction once the retry starts, and the model count's winner as
    /// its primary compile starts. The driver owns it and records it as `vtree_candidate` when no
    /// answer named one, so a run that gives up still says which tree it was
    /// on.
    pub(crate) started_on: &'a RefCell<Option<crate::output::ChosenTree>>,
}

impl Run<'_> {
    /// The options of a tree the run builds after its frontend's: the run's
    /// policy ([`VtreeOptions::with_run_policy`]) and the construction
    /// deadline [`vtree_deadline`] derives from `deadline`, the wall of the
    /// compile the tree is for, so that building the tree does not spend the
    /// compile's window.
    pub(crate) fn tree_options(&self, deadline: Option<Instant>) -> VtreeOptions {
        VtreeOptions::default().with_deadline(vtree_deadline(deadline)).with_run_policy(self.config)
    }

    /// The trees for `formula` on the construction `spec` under `options`,
    /// timed in the run's construction time and bound to its engine; `None`
    /// when the construction fails, as [`built_or_give_up`] reads it.
    pub(crate) fn tree(&self, formula: &CnfFormula, spec: &str, options: &VtreeOptions) -> Option<VtreeBuild> {
        let built = self.config.work.time_vtree(|| build_vtree_with_components(formula, spec, options));
        Some(built_or_give_up(built)?.bind(self))
    }

    /// Name the portfolio's last winner as the tree the run's main compile
    /// starts on: on stderr, `line` followed by `joiner` and the winner's
    /// spec, or `line` alone when no portfolio ran, and in
    /// [`Run::started_on`] with the learned tree's time in that build.
    /// Returns the winner's spec.
    pub(crate) fn announce_tree(&self, line: &str, joiner: &str) -> Option<String> {
        let tree = self.config.portfolio_history.last_winner();
        match &tree {
            Some(tree) => eprintln!("{line}{joiner}{}", tree.spec),
            None => eprintln!("{line}"),
        }
        let spec = tree.as_ref().map(|tree| tree.spec.clone());
        self.started_on.replace(tree);
        spec
    }
}

/// Count `formula` by the streaming compile over its components, as
/// `vtree::split_components` gives them for the run's spec, one component at
/// a time, forgetting `forget` as [`model_count_streaming`] does, under what
/// the run sets for each compile. Returns the count and the compile's peak
/// size, or why the compile gave up; a component whose vtree could not be
/// built gives up as a compile stopped at its deadline does.
///
/// Each component's vtree is built as the compile reaches it:
/// `minfill-primal` for a component of at most 30 variables, the run's spec
/// otherwise. Every component shares one construction deadline, derived from
/// the run's wall now; deriving it per component would leave the total
/// unbounded. Components build one at a time, so an early one may spend it
/// all and later ones fall back to vitri's last-resort build.
fn count_streaming(run: &Run<'_>, formula: &CnfFormula, forget: Option<&[VarId]>) -> Result<(BigUint, usize), GiveUp> {
    let components = split_components(formula, run.config.vtree_spec());
    let options = run.tree_options(run.deadline);
    let build = |_: usize, component: &CnfFormula| {
        let spec = if component.num_vars() <= 30 { "minfill-primal" } else { run.config.vtree_spec() };
        built_or_give_up(run.config.work.time_vtree(|| build_vtree(component, spec, &options)))
    };
    model_count_streaming(run.eng, formula, &components, build, forget, run.deadline, run.compile)
}

/// Best-effort extraction of a human-readable message from a panic
/// payload. Rust panics carry the message as either `&'static str`
/// (panic with a string literal) or `String` (panic with a formatted
/// message). For other payload types we fall back to a placeholder.
fn panic_payload_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&'static str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "<non-string panic payload>".to_string()
    }
}

/// Run a leaf compile under `catch_unwind` panic isolation: on a panic (a
/// refused allocation among them, which unwinds as `crate::mem` says), log the
/// payload after `label`, the `[<mode>] <stage>` it ran as, and return `None`,
/// so the panic becomes an ordinary give-up — the next cascade stage runs, or
/// the caller scores the instance unsolved — instead of aborting the process.
///
/// The shared panic-isolation seam for leaf compiles: the WMC compiles, PMC's
/// first compile and the PWMC compile route through it. The plain compile and
/// the model count catch their panics through [`attempt::compiled`], because
/// they keep a panic as the reason their retries read.
fn run_isolated<T>(label: impl std::fmt::Display, f: impl FnOnce() -> Option<T>) -> Option<T> {
    isolated(label, f).ok().flatten()
}

/// `f` under `catch_unwind`: its value, or the panic's message, logged after
/// `label`.
fn isolated<T>(label: impl std::fmt::Display, f: impl FnOnce() -> T) -> Result<T, String> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).map_err(|payload| {
        let msg = panic_payload_message(payload.as_ref());
        eprintln!("{label}: panicked: {msg}");
        msg
    })
}
