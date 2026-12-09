use super::*;
use std::time::Duration;

/// A counted call adds no time, and where the kernel grants the perf counter
/// its instructions are in the count; where it does not, the count is absent
/// rather than zero.
#[test]
fn a_counted_call_adds_its_instructions_and_no_time() {
    let work = BudgetedWork::default();
    assert_eq!(work.vtree_instructions(), None);
    work.count_vtree(|| (0..1_000_000u64).fold(0, |acc, x| std::hint::black_box(acc ^ x)));
    assert_eq!(work.vtree_time(), None);
    if let Some(counted) = work.vtree_instructions() {
        assert!(counted >= 1_000_000, "a million iterations counted as {counted} instructions");
    }
}

/// A run's vtree time is absent until something is built, and then counts
/// even a build too quick to reach a millisecond.
#[test]
fn vtree_time_is_absent_until_a_build() {
    let work = BudgetedWork::default();
    assert_eq!(work.vtree_time(), None);
    work.time_vtree(|| ());
    assert!(work.vtree_time().is_some());
    work.add_vtree(Duration::from_millis(5));
    assert!(work.vtree_time() >= Some(Duration::from_millis(5)));
}

/// The compile clock leaves out the vtree construction added since it
/// started, and only that.
#[test]
fn the_compile_clock_leaves_out_vtree_time() {
    let work = BudgetedWork::default();
    work.add_vtree(Duration::from_secs(3600));
    let clock = CompileClock::start(&work);
    std::thread::sleep(Duration::from_millis(20));
    assert!(clock.compile_ms(0) >= 20, "construction before the clock started is not taken out");
    work.add_vtree(Duration::from_secs(3600));
    assert_eq!(clock.compile_ms(0), 0, "construction since the clock started is taken out");
}

/// A budgeted call that contains a counted one is counted once, and a call
/// counted only when it stops keeps what the calls nested in it counted.
#[test]
fn nested_budgeted_calls_are_counted_once() {
    let spin = || (0..1_000_000u64).fold(0, |acc, x| std::hint::black_box(acc ^ x));
    let nested = BudgetedWork::default();
    nested.budgeted(|| nested.count_vtree(spin));
    let alone = BudgetedWork::default();
    alone.count_vtree(spin);
    if let (Some(nested), Some(alone)) = (nested.budgeted_instructions(), alone.budgeted_instructions()) {
        assert!(nested < alone * 2, "the inner count was added to the outer one: {nested} against {alone}");
    }

    let finished = BudgetedWork::default();
    finished.budgeted_if(|| finished.budgeted(spin), |_| false);
    assert_eq!(finished.budgeted_instructions().is_some(), alone.budgeted_instructions().is_some());
    let skipped = BudgetedWork::default();
    skipped.budgeted_if(spin, |_| false);
    assert_eq!(skipped.budgeted_instructions(), None);
}

/// The run's hashes name its compile inputs: absent before a compile, equal
/// for equal inputs and different when the vtree differs.
#[test]
fn compile_hashes_follow_the_inputs() {
    use crate::test_support::{formula, lit};
    let formula = formula(4, vec![vitri::cnf::Clause::new(vec![lit(0, true), lit(3, false)])]);
    let balanced = tididi::vtree::Vtree::balanced(4);
    let order: Vec<_> = (1..=4).map(tididi::vtree::VarId).collect();
    let linear = tididi::vtree::Vtree::linear_from_order(&order).unwrap();
    let [a, b, c] = [&balanced, &balanced, &linear].map(|vtree| {
        let work = BudgetedWork::default();
        assert_eq!(work.compiled_hashes(), (None, None));
        work.note_compile(&formula, vtree);
        work.compiled_hashes()
    });
    assert_eq!(a, b);
    assert_eq!(a.0, c.0);
    assert_ne!(a.1, c.1);
}
