use super::*;
use std::sync::Arc;
use tididi::Engine;
use crate::config::Config;
use crate::vtree::VtreeOptions;

/// A count readout the batch limits refuse ends the run as a refused compile
/// does: an incomplete run, not a failed artifact.
#[test]
fn a_refused_count_readout_is_an_incomplete_run() {
    let eng = Engine::new();
    let config = Config {
        preprocess_level: crate::config::PreprocessLevel::Full,
        ..crate::test_support::minimal_config()
    };
    // Preprocessing refutes the formula, so the readout is the first library
    // call the route makes, and the stop already passed refuses it.
    let formula = crate::parse_dimacs("p cnf 1 2\n1 0\n-1 0\n".as_bytes()).unwrap().0;
    let _stopped = crate::budget::deadline_scope(&eng, Some(Instant::now() - std::time::Duration::from_secs(1)));
    let error = run_function_compile(&crate::test_support::run(&eng, &config), &formula)
        .err()
        .expect("the readout was refused");
    assert!(matches!(error, Error::Incomplete(_)), "{error:?}");
}

/// The first tree's retry cut leaves the retry its share of the time left;
/// a run with no retry to follow, or no wall, has none.
#[test]
fn the_retry_cut_leaves_the_retry_a_share_of_the_time() {
    let now = Instant::now();
    let wall = now + std::time::Duration::from_secs(100);
    assert_eq!(retry_cut(true, Some(wall), now), Some(now + std::time::Duration::from_secs(75)));
    assert_eq!(retry_cut(false, Some(wall), now), None);
    assert_eq!(retry_cut(true, None, now), None);
    assert_eq!(retry_cut(true, Some(now), now), Some(now));
}

/// `(x_1 ∨ … ∨ x_n) ∧ ⋀_i (x_i ↔ y_i)` over `x_i = i`, `y_i = n + i`: one
/// connected formula, joined by its long clause, with `2^n − 1` models.
fn paired(n: i32) -> CnfFormula {
    let mut clauses = vec![(1..=n).collect::<Vec<_>>()];
    for i in 1..=n {
        clauses.push(vec![-i, n + i]);
        clauses.push(vec![i, -(n + i)]);
    }
    crate::test_support::dimacs(2 * n as u32, &clauses)
}

/// The linear vtree reads every `x` before any `y`, so the diagram keeps each
/// `x` until it meets its `y` and doubles at every level: under a byte budget
/// its compile runs out of memory. The bisection keeps each pair together and
/// compiles under the same budget. With an explicit vtree the run gives up;
/// from the default portfolio the retry answers, exactly.
#[test]
fn a_compile_out_of_memory_on_its_vtree_answers_on_the_bisection() {
    const N: i32 = 24;
    const BUDGET_BYTES: u64 = 4 << 20;
    let formula = paired(N);
    let context = Arc::new(tididi::Context::new());
    context.run(|eng| {
        let _budget = eng.limits().edit(|limits| limits.with_memory_budget_bytes(Some(BUDGET_BYTES)));
        let linear = |run: &Run<'_>| {
            let root = crate::vtree::build_vtree(&formula, "linear", &VtreeOptions::default()).unwrap();
            VtreeBuild { root, components: None, implied: Vec::new(), marks: None }.bind(run)
        };
        let explicit = Config { vtree: Some("linear".to_owned()), ..crate::test_support::minimal_config() };
        let explicit = crate::test_support::run(eng, &explicit);
        let refused = compile_with_retry(&explicit, &formula, linear(&explicit), None);
        assert!(
            matches!(refused, Err(Error::Incomplete(_))),
            "the budget must stop the compile on the linear vtree: {:?}",
            refused.map(|(compiled, by)| (compiled.diagram.pair_count(), by)),
        );
        let config = crate::test_support::minimal_config();
        let run = crate::test_support::run(eng, &config);
        let (compiled, answered_by) = compile_with_retry(&run, &formula, linear(&run), Some("linear"))
            .expect("the bisection compiles under the same budget");
        assert_eq!(answered_by, AnsweredBy::BisectRetry);
        assert_eq!(
            eng.model_count(&compiled.diagram).unwrap(),
            (num_bigint::BigUint::from(1u32) << N as usize) - 1u32,
        );
    });
}

/// The pair mark is a share of the address-space limit; a run with no retry
/// to follow, or no limit, has none.
#[test]
fn the_pair_mark_follows_the_memory_limit() {
    assert_eq!(pair_mark(true, Some(RETRY_MARK_BYTES * 1000)), Some(1000));
    assert_eq!(pair_mark(false, Some(RETRY_MARK_BYTES * 1000)), None);
    assert_eq!(pair_mark(true, None), None);
}

/// A compile whose conjunction reaches its pair mark stops there as one that
/// reached a size cap, with no memory limit and no deadline of its own, and
/// one that stays under the mark is not touched. The mark ends with the
/// compile.
#[test]
fn a_compile_stops_at_its_pair_mark() {
    let formula = paired(16);
    let context = Arc::new(tididi::Context::new());
    context.run(|eng| {
        let config = crate::test_support::minimal_config();
        let run = crate::test_support::run(eng, &config);
        let on_linear = |pair_mark| {
            let root = crate::vtree::build_vtree(&formula, "linear", &VtreeOptions::default()).unwrap();
            let built = VtreeBuild { root, components: None, implied: Vec::new(), marks: None }.bind(&run);
            compile_on(&run, &formula, built, CompileRun { pair_mark, ..run.compile })
        };
        let stopped = on_linear(Some(1 << 12)).err();
        assert_eq!(stopped, Some(Stopped::Size));
        assert!(on_linear(Some(1 << 40)).is_ok());
        assert!(on_linear(None).is_ok());
    });
}
