use super::*;
use std::sync::Arc;

/// The retry's construction is one vitri accepts, of the family the retry
/// checks the portfolio's pick against.
#[test]
fn the_retry_vtree_is_a_vitri_spec_of_its_family() {
    vitri::spec::validate_vtree_spec(RETRY_VTREE_SPEC)
        .expect("the retry construction must stay inside vitri's spec grammar");
    assert_eq!(crate::vtree::spec_family(RETRY_VTREE_SPEC), "hypergraph-bisect");
}

/// The retry needs a vtree the default portfolio picked, of another family
/// than the retry's, and time left.
#[test]
fn the_retry_needs_the_default_portfolio_another_family_and_time_left() {
    let now = Instant::now();
    let later = Some(now + std::time::Duration::from_secs(60));
    let pick = Some("goatd-incidence:candidate=1");
    assert!(bisect_retry_applies(false, pick, later, now));
    assert!(bisect_retry_applies(false, pick, None, now), "a run with no time limit has time left");
    assert!(bisect_retry_applies(false, None, later, now), "no portfolio ran");
    assert!(
        bisect_retry_applies(false, Some("flowcutter-primal:binarize=hypergraph-bisect"), later, now),
        "a parameter naming the family does not make the vtree a bisection",
    );
    assert!(!bisect_retry_applies(true, pick, later, now), "an explicit --vtree is the vtree asked for");
    assert!(!bisect_retry_applies(false, Some(RETRY_VTREE_SPEC), later, now));
    assert!(
        !bisect_retry_applies(false, Some("hypergraph-bisect:imbalance=0.25"), later, now),
        "the portfolio already picked a bisection",
    );
    assert!(!bisect_retry_applies(false, pick, Some(now), now), "a compile stopped at the deadline");
}

/// A retry that starts too late to build its vtree gives up as a compile
/// that never started does; the construction's failure is not a crash.
#[test]
fn a_retry_out_of_time_for_its_vtree_gives_up() {
    let formula = crate::test_support::dimacs(4, &[&[1, 2], &[-1, 3], &[3, 4]]);
    let context = Arc::new(tididi::Context::new());
    context.run(|eng| {
        let config = crate::test_support::minimal_config();
        let run = Run { deadline: Some(Instant::now()), ..crate::test_support::run(eng, &config) };
        let first = Stopped::Memory { refused_bytes: None, level: None };
        let result = retry_on_bisection(&run, &formula, None, &first, None, run.deadline, "[test]");
        assert_eq!(result.err(), Some(Stopped::Limit));
    });
}

/// A retry that does not apply leaves the first compile's stop standing,
/// and a stop reducing the diagram ends the run as out of memory.
#[test]
fn a_retry_that_does_not_apply_keeps_the_first_stop() {
    let formula = crate::test_support::dimacs(2, &[&[1, 2]]);
    let eng = tididi::Engine::new();
    let config = crate::test_support::minimal_config();
    let run = crate::test_support::run(&eng, &config);
    let result = retry_on_bisection(&run, &formula, Some(RETRY_VTREE_SPEC), &Stopped::Reducing, None, None, "[test]");
    assert_eq!(result.err(), Some(Stopped::Reducing));
    assert!(matches!(Error::from(Stopped::Reducing), Error::Incomplete(why) if why.contains("memory allocation of")));
}

/// A compile that panics is a stop with the panic's message, not the end of
/// the process; one that gives up is read as [`Stopped::of`] reads it.
#[test]
fn a_panicking_compile_is_a_stop() {
    let eng = tididi::Engine::new();
    let config = crate::test_support::minimal_config();
    let run = crate::test_support::run(&eng, &config);
    let panicked = compiled(&run, "[test] compile", || -> Result<(), GiveUp> { panic!("refused") });
    assert_eq!(panicked, Err(Stopped::Panicked("refused".to_owned())));
    assert_eq!(compiled(&run, "[test] compile", || Err::<(), _>(GiveUp::Stopped)), Err(Stopped::OwnDeadline));
    assert_eq!(compiled(&run, "[test] compile", || Ok::<_, GiveUp>(7)), Ok(7));
}

/// The pair mark is a share of the address-space limit; a run with no retry
/// to follow, or no limit, has none.
#[test]
fn the_pair_mark_follows_the_memory_limit() {
    assert_eq!(pair_mark(true, Some(RETRY_MARK_BYTES * 1000)), Some(1000));
    assert_eq!(pair_mark(false, Some(RETRY_MARK_BYTES * 1000)), None);
    assert_eq!(pair_mark(true, None), None);
}
