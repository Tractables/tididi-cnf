//! The record of the run's time-budgeted work: the clocks behind the record's
//! `vtree_ms` and `compile_ms`, the instruction counts of the budgeted stages
//! and the hashes of what they handed the compiles.

use std::time::{Duration, Instant};

/// The run's time-budgeted work: the time it spends building vtrees, the
/// record's `vtree_ms`; the instructions of the vitri calls that build them,
/// `vtree_instructions`; the instructions of every stage that stops on time or
/// on a time-derived cap, `budgeted_instructions`; and what those stages
/// handed the compiles, `compiled_formulas_hash` and `compiled_vtrees_hash`.
///
/// The run's `Config` holds one, so every stage reaches it. A stage that
/// builds a vtree times the build with [`BudgetedWork::time_vtree`]. A frontend, which
/// interleaves preprocessing and construction in one vitri call, counts the
/// call with [`BudgetedWork::count_vtree`] and adds the construction time vitri
/// reports with [`BudgetedWork::add_vtree`]; its preprocessing is in the count. Any
/// other budgeted stage runs under [`BudgetedWork::budgeted`], and a compile
/// that may stop at a deadline under [`BudgetedWork::budgeted_if`].
#[derive(Debug, Default)]
pub(crate) struct BudgetedWork {
    spent: std::cell::Cell<Option<Duration>>,
    counter: std::cell::OnceCell<Option<counter::Counter>>,
    vtree: InstructionTally,
    budgeted: InstructionTally,
    formulas: std::cell::Cell<Option<u64>>,
    vtrees: std::cell::Cell<Option<u64>>,
}

impl BudgetedWork {
    /// Run the construction `build`, adding its wall-clock time and counting
    /// its instructions.
    pub(crate) fn time_vtree<T>(&self, build: impl FnOnce() -> T) -> T {
        let started = Instant::now();
        let built = self.count_vtree(build);
        self.add_vtree(started.elapsed());
        built
    }

    /// Run a vitri call that builds a vtree and reports its construction time
    /// itself, counting its instructions as vtree and as budgeted work.
    pub(crate) fn count_vtree<T>(&self, call: impl FnOnce() -> T) -> T {
        self.budgeted(|| self.vtree.count(self.counter(), call, |_| true))
    }

    /// Run a stage that stops on time or on a time-derived cap, counting its
    /// instructions as budgeted work.
    pub(crate) fn budgeted<T>(&self, call: impl FnOnce() -> T) -> T {
        self.budgeted_if(call, |_| true)
    }

    /// Run `call` and count its instructions as budgeted work when `stopped`
    /// holds of its result: a compile that stopped at a deadline did an
    /// amount of work the time it got decides, one that finished did not.
    pub(crate) fn budgeted_if<T>(&self, call: impl FnOnce() -> T, stopped: impl FnOnce(&T) -> bool) -> T {
        self.budgeted.count(self.counter(), call, stopped)
    }

    /// Add one construction that took `spent`.
    pub(crate) fn add_vtree(&self, spent: Duration) {
        self.spent.set(Some(self.spent.get().unwrap_or_default() + spent));
    }

    /// Fold one compile's input, the formula and the vtree the budgeted
    /// stages left it, into the run's two hashes.
    pub(crate) fn note_compile(&self, formula: &vitri::cnf::CnfFormula, vtree: &tididi::vtree::Vtree) {
        fold_hash(&self.formulas, formula_hash(formula));
        fold_hash(&self.vtrees, text_hash(&vtree.to_text()));
    }

    /// The user-mode instructions of the vtree constructions; `None` when
    /// nothing was counted, or when the counter could not be opened or read
    /// for some call (`Some` is never a partial sum).
    pub(crate) fn vtree_instructions(&self) -> Option<u64> {
        self.vtree.total()
    }

    /// The user-mode instructions of every budgeted stage, vtree construction
    /// included, as [`BudgetedWork::vtree_instructions`] reads its own.
    pub(crate) fn budgeted_instructions(&self) -> Option<u64> {
        self.budgeted.total()
    }

    /// The hashes of the formulas and of the vtrees the run's compiles
    /// started on, in the order they started; `None` when nothing compiled.
    /// Equal components compile once, so they are in the hashes once.
    pub(crate) fn compiled_hashes(&self) -> (Option<u64>, Option<u64>) {
        (self.formulas.get(), self.vtrees.get())
    }

    /// The time spent building vtrees so far, or `None` when nothing built one.
    ///
    /// `None` is not zero: the record leaves `vtree_ms` out rather than print
    /// a 0 that would read like a timer that missed the work, so `Some(0)`
    /// carries "built, in under a millisecond".
    pub(crate) fn vtree_time(&self) -> Option<Duration> {
        self.spent.get()
    }

    fn counter(&self) -> Option<&counter::Counter> {
        self.counter.get_or_init(counter::Counter::open).as_ref()
    }
}

fn fold_hash(run: &std::cell::Cell<Option<u64>>, one: u64) {
    use std::hash::Hasher;
    let mut hasher = rustc_hash::FxHasher::default();
    hasher.write_u64(run.get().unwrap_or(0));
    hasher.write_u64(one);
    run.set(Some(hasher.finish()));
}

fn formula_hash(formula: &vitri::cnf::CnfFormula) -> u64 {
    use std::hash::Hasher;
    let mut hasher = rustc_hash::FxHasher::default();
    hasher.write_u32(formula.num_vars());
    for clause in formula.clauses() {
        hasher.write_usize(clause.literals.len());
        for literal in &clause.literals {
            hasher.write_i32(literal.to_dimacs());
        }
    }
    hasher.finish()
}

fn text_hash(text: &str) -> u64 {
    use std::hash::Hasher;
    let mut hasher = rustc_hash::FxHasher::default();
    hasher.write(text.as_bytes());
    hasher.finish()
}

/// A sum of user-mode instructions over calls, read from the run's perf
/// counter. Unlike the run's time, the count of a call does not depend on the
/// machine's load, so a benchmark can take a time-budgeted phase out of a
/// whole-process count.
#[derive(Debug, Default)]
struct InstructionTally {
    sum: std::cell::Cell<Option<u64>>,
    lost: std::cell::Cell<bool>,
}

impl InstructionTally {
    /// A charged call's count replaces what calls nested in it added, which
    /// it contains; an uncharged one keeps theirs.
    fn count<T>(
        &self,
        counter: Option<&counter::Counter>,
        call: impl FnOnce() -> T,
        charge: impl FnOnce(&T) -> bool,
    ) -> T {
        let sum_before = self.sum.get();
        let before = counter.and_then(counter::Counter::read);
        let result = call();
        let after = counter.and_then(counter::Counter::read);
        if charge(&result) {
            match (before, after) {
                (Some(before), Some(after)) => {
                    self.sum.set(Some(sum_before.unwrap_or(0) + after.saturating_sub(before)));
                }
                _ => self.lost.set(true),
            }
        }
        result
    }

    fn total(&self) -> Option<u64> {
        if self.lost.get() { None } else { self.sum.get() }
    }
}

#[cfg(all(target_os = "linux", target_endian = "little"))]
mod counter {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

    /// `struct perf_event_attr` up to `config2` (`PERF_ATTR_SIZE_VER1`); the
    /// kernel takes the fields after it as zero. The bit-field word `flags`
    /// is laid out low bit first, which holds on little-endian targets only.
    #[repr(C)]
    struct Attr {
        kind: u32,
        size: u32,
        config: u64,
        sample_period: u64,
        sample_type: u64,
        read_format: u64,
        flags: u64,
        wakeup_events: u32,
        bp_type: u32,
        config1: u64,
        config2: u64,
    }

    const PERF_TYPE_HARDWARE: u32 = 0;
    const PERF_COUNT_HW_INSTRUCTIONS: u64 = 1;
    const READ_TIME_ENABLED_AND_RUNNING: u64 = 0b11;
    /// `inherit`: a child the thread forks counts into this counter once it
    /// exits. vitri runs Arjun in a child it kills at Arjun's deadline and
    /// reaps before the call returns, so that work is in the call's count.
    const INHERIT: u64 = 1 << 1;
    const EXCLUDE_KERNEL_AND_HV: u64 = (1 << 5) | (1 << 6);

    #[derive(Debug)]
    pub(super) struct Counter(OwnedFd);

    impl Counter {
        /// `None` where the kernel refuses the counter (no PMU, a sandbox,
        /// `perf_event_paranoid` above 2).
        pub(super) fn open() -> Option<Counter> {
            let attr = Attr {
                kind: PERF_TYPE_HARDWARE,
                size: std::mem::size_of::<Attr>() as u32,
                config: PERF_COUNT_HW_INSTRUCTIONS,
                sample_period: 0,
                sample_type: 0,
                read_format: READ_TIME_ENABLED_AND_RUNNING,
                flags: INHERIT | EXCLUDE_KERNEL_AND_HV,
                wakeup_events: 0,
                bp_type: 0,
                config1: 0,
                config2: 0,
            };
            // SAFETY: `attr` is a valid `perf_event_attr` of the size it
            // declares; pid 0 and cpu -1 count this thread on any CPU.
            let fd = unsafe { libc::syscall(libc::SYS_perf_event_open, &attr as *const Attr, 0, -1, -1, 0) };
            // SAFETY: a non-negative return is a new descriptor this owns.
            (fd >= 0).then(|| Counter(unsafe { OwnedFd::from_raw_fd(fd as i32) }))
        }

        /// The count so far; `None` when the read fails or the counter was
        /// off the PMU for part of its enabled time (multiplexed), since the
        /// count is then an estimate.
        pub(super) fn read(&self) -> Option<u64> {
            let mut value = [0u64; 3];
            // SAFETY: reads at most the 24 bytes `value` holds.
            let n = unsafe { libc::read(self.0.as_raw_fd(), value.as_mut_ptr().cast(), 24) };
            let [count, enabled, running] = value;
            (n == 24 && enabled == running).then_some(count)
        }

        /// The count so far, scaled by enabled over running time when the
        /// counter was multiplexed; `None` when the read fails.
        pub(super) fn read_scaled(&self) -> Option<u64> {
            let mut value = [0u64; 3];
            // SAFETY: reads at most the 24 bytes `value` holds.
            let n = unsafe { libc::read(self.0.as_raw_fd(), value.as_mut_ptr().cast(), 24) };
            let [count, enabled, running] = value;
            (n == 24 && running > 0).then(|| (u128::from(count) * u128::from(enabled) / u128::from(running)) as u64)
        }
    }
}

#[cfg(not(all(target_os = "linux", target_endian = "little")))]
mod counter {
    #[derive(Debug)]
    pub(super) struct Counter;

    impl Counter {
        pub(super) fn open() -> Option<Counter> {
            None
        }

        pub(super) fn read(&self) -> Option<u64> {
            None
        }

        pub(super) fn read_scaled(&self) -> Option<u64> {
            None
        }
    }
}

/// Reads of [`instructions_now`] that failed.
pub(crate) static CLOCK_FAILS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The thread's user-mode instructions so far, 0 where no counter opens:
/// the library's table clock and merge clock.
pub(crate) fn instructions_now() -> u64 {
    thread_local! { static COUNTER: Option<counter::Counter> = counter::Counter::open(); }
    COUNTER.with(|c| c.as_ref().and_then(counter::Counter::read_scaled)).unwrap_or_else(|| {
        CLOCK_FAILS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        0
    })
}

/// The clock behind the record's `compile_ms`, on every route.
///
/// The record gives each phase its own key — `preprocess_ms`, `arjun_ms`,
/// `vtree_ms`, `compile_ms` — and each key excludes the others. A compile
/// stage can build vtrees inside it (a component's, a cofactor's), and on the
/// model count's cascade it also runs the preprocessing and Arjun it reports
/// separately, so the clock takes both out: the run's vtree time since it
/// started, and the phase time its caller names.
pub(crate) struct CompileClock<'a> {
    started: Instant,
    work: &'a BudgetedWork,
    vtree_at_start: Duration,
}

impl<'a> CompileClock<'a> {
    /// Start timing a compile stage now, against the vtree time in the run's
    /// `work`.
    pub(crate) fn start(work: &'a BudgetedWork) -> Self {
        CompileClock {
            started: Instant::now(),
            work,
            vtree_at_start: work.vtree_time().unwrap_or_default(),
        }
    }

    /// Milliseconds since [`CompileClock::start`], less the vtree construction
    /// since then and less `other_phases_ms`, the time the caller reports under
    /// another key.
    pub(crate) fn compile_ms(&self, other_phases_ms: u64) -> u128 {
        let vtree = self.work.vtree_time().unwrap_or_default().saturating_sub(self.vtree_at_start);
        self.started
            .elapsed()
            .as_millis()
            .saturating_sub(vtree.as_millis())
            .saturating_sub(other_phases_ms as u128)
    }
}

#[cfg(test)]
#[path = "tests/work.rs"]
mod tests;
