//! What the plain compile and the model count share around one compile: why
//! it stopped ([`Stopped`]), the compile under panic isolation
//! ([`compiled`]), and the bisection retry after a first compile that stopped
//! ([`retry_on_bisection`]).

use std::time::Instant;

use tididi::OperationError;
use tididi::limits::LevelRefusal;
use vitri::cnf::CnfFormula;

use crate::Error;
use crate::budget::deadline_passed;
use crate::compile::{CompileRun, GiveUp, PairMark, release_failed_compile};
use crate::vtree::VtreeBuild;

use super::{RETRY_VTREE_SPEC, Run, bisect_retry_applies, isolated};

/// Why a compile gave no answer: the run's limit passed, which ends the run;
/// or, with time left, the compile stopped at a deadline of its own, ran out
/// of memory, reached the size cap or panicked, or no compile started.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Stopped {
    /// The run's limit passed.
    Limit,
    /// The compile stopped at a deadline its caller gave it, short of the
    /// run's limit.
    OwnDeadline,
    /// An apply or an allocation was refused under the memory budget;
    /// `refused_bytes` is the request the allocator refused, when it was one,
    /// and `level` the conjunction level the library priced out of its room,
    /// when it refused one.
    Memory { refused_bytes: Option<u64>, level: Option<LevelRefusal> },
    /// An allocation was refused while reducing the finished diagram.
    Reducing,
    /// An apply reached the output cap.
    Size,
    /// The compile panicked, with this message; a refused allocation unwinds
    /// as one.
    Panicked(String),
    /// No compile ran: the frontend or the tree construction failed.
    NotStarted,
}

impl Stopped {
    /// What a compile's `give_up` means to the run: the run's limit when it
    /// has passed, whatever the compile reports, else the give-up's own
    /// cause.
    pub(super) fn of(run: &Run<'_>, give_up: GiveUp) -> Self {
        if deadline_passed(run.deadline) {
            return Stopped::Limit;
        }
        match give_up {
            GiveUp::Stopped => Stopped::OwnDeadline,
            GiveUp::Refused { limit: OperationError::OutputCap, .. } => Stopped::Size,
            GiveUp::Refused { refused_bytes, level, .. } => Stopped::Memory { refused_bytes, level },
            GiveUp::OutOfMemory => Stopped::Reducing,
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
            Stopped::Memory { refused_bytes: Some(b), .. } => write!(f, "the compile ran out of memory ({b} bytes refused)"),
            Stopped::Memory { refused_bytes: None, level: Some(level) } => write!(
                f,
                "the compile ran out of memory (a level needed {} MiB, room {} MiB)",
                level.needed_bytes / crate::MIB,
                level.headroom_bytes / crate::MIB,
            ),
            Stopped::Memory { refused_bytes: None, level: None } => f.write_str("the compile ran out of memory"),
            Stopped::Reducing => f.write_str("the compile ran out of memory reducing its diagram"),
            Stopped::Size => f.write_str("the compile reached the size cap"),
            Stopped::Panicked(msg) => write!(f, "the compile panicked: {msg}"),
            Stopped::NotStarted => f.write_str("no compile started: the frontend or the tree failed"),
        }
    }
}

/// A stop with nothing behind it, as the run reports it: out of memory when
/// reducing the diagram was refused an allocation, else a compile that gave
/// up.
impl From<Stopped> for Error {
    fn from(stopped: Stopped) -> Self {
        match stopped {
            Stopped::Reducing => Error::out_of_memory(),
            _ => Error::compile_gave_up(),
        }
    }
}

/// Run `compile`, one compile on the run's engine, under panic isolation:
/// its value, or why it gave none. A panic is logged after `label` and is
/// [`Stopped::Panicked`].
pub(super) fn compiled<T>(
    run: &Run<'_>,
    label: &str,
    compile: impl FnOnce() -> Result<T, GiveUp>,
) -> Result<T, Stopped> {
    match isolated(label, compile) {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(give_up)) => Err(Stopped::of(run, give_up)),
        Err(msg) => Err(Stopped::Panicked(msg)),
    }
}

/// The address space behind each output pair of a first compile's pair mark
/// ([`first_compile`]): a list of 8-byte pairs takes this much while it
/// doubles, the old copy beside the new.
const RETRY_MARK_BYTES: u64 = 24;

/// The pair mark ([`CompileRun::pair_mark`]) of a first compile under an
/// address-space limit of `limit` bytes: one pair for each
/// [`RETRY_MARK_BYTES`], when a `retry` follows a give-up and there is a
/// limit.
fn pair_mark(retry: bool, limit: Option<u64>) -> Option<u64> {
    limit.filter(|_| retry).map(|bytes| bytes / RETRY_MARK_BYTES)
}

/// What the run sets for its first compile, on the portfolio's `pick`: a pair
/// mark where the bisection retry would follow a give-up now
/// ([`bisect_retry_applies`]), so that the retry starts there and not when
/// memory runs out. `mark` says how the mark follows the compile
/// ([`PairMark::Fixed`] or [`PairMark::ByProgress`]). The plain compile and the
/// model count both start here.
pub(super) fn first_compile<'a>(run: &Run<'a>, pick: Option<&str>, mark: fn(u64) -> PairMark) -> CompileRun<'a> {
    let retry = bisect_retry_applies(run.config.explicit_vtree(), pick, run.deadline, Instant::now());
    CompileRun { pair_mark: pair_mark(retry, crate::mem::rlimit_as_bytes()).map(mark), ..run.compile }
}

/// The bisection retry's tree for `formula`, after its first compile on the
/// portfolio's `pick` stopped (`first`), built within `until`, the wall the
/// retry will compile against. The plain compile and the model count both
/// retry here.
///
/// The retry applies as [`bisect_retry_applies`] says, with the first
/// compile's own deadline, `first_deadline`. Where it applies, the failed
/// compile is released first, and the line that says so, under `tag`, names
/// the first tree, why it stopped and the time left.
///
/// # Errors
///
/// Why the run has no retry: `first` when the retry does not apply, else
/// [`Stopped::not_started`] when the tree was not built.
pub(super) fn retry_on_bisection(
    run: &Run<'_>,
    formula: &CnfFormula,
    pick: Option<&str>,
    first: &Stopped,
    first_deadline: Option<Instant>,
    until: Option<Instant>,
    tag: &str,
) -> Result<VtreeBuild, Stopped> {
    if !bisect_retry_applies(run.config.explicit_vtree(), pick, first_deadline, Instant::now()) {
        return Err(first.clone());
    }
    let (held_before, held_after) = release_failed_compile(run.eng).held_mib();
    eprintln!(
        "{tag} bisect-retry: the compile on {} failed ({first}); compiling once more on {RETRY_VTREE_SPEC} \
         ({}; mapped+retained {held_before} → {held_after} MiB after the purge)",
        pick.unwrap_or(run.config.vtree_spec()),
        until.map_or_else(
            || "no time limit".to_owned(),
            |until| format!("{}s left", until.saturating_duration_since(Instant::now()).as_secs()),
        ),
    );
    run.tree(formula, RETRY_VTREE_SPEC, &run.tree_options(until)).ok_or_else(|| Stopped::not_started(run))
}

#[cfg(test)]
#[path = "tests/attempt.rs"]
mod tests;
