use tididi::Engine;
use super::compile_weighted;
use crate::test_support as fixtures;
use tididi::test_helpers::rat;

/// A weighted compile with no vtree builds its own and counts exactly.
#[test]
fn a_compile_without_a_vtree_builds_its_own() {
    let eng = &Engine::new();
    let w = vec![
        (rat(1, 2), rat(1, 3)),
        (rat(2, 5), rat(3, 7)),
        (rat(5, 11), rat(2, 9)),
        (rat(7, 4), rat(1, 6)),
        (rat(3, 8), rat(5, 2)),
    ];
    let sub = fixtures::dimacs(5, &[&[-3, -5][..], &[-4, 5], &[3, 4], &[1], &[-2]]);
    let expected = fixtures::brute_projected_weighted_count(&sub, 0..sub.num_vars() as usize, &w);

    let config = fixtures::minimal_config();
    let problem = crate::problem::Problem {
        formula: sub,
        show: None,
        weights: w,
        lift: rat(1, 1),
    };
    let got = compile_weighted(&fixtures::run(eng, &config), &problem, None, None)
        .expect("the compile must answer");
    let crate::problem::WeightedCount::Satisfiable(got) = got else {
        panic!("the fixture is satisfiable");
    };
    // With no negative weight the stage counts in the log domain, so the
    // comparison is to a tolerance.
    let got = *got.as_log().expect("the weighted count runs in the log domain");
    let expected = tididi::diagram::SignedLog::from_rational(&expected);
    assert_eq!(got.sign, expected.sign);
    assert!(
        (got.log10_abs() - expected.log10_abs()).abs() < 1e-9,
        "the weighted count must equal brute force: {got:?} vs {expected:?}",
    );
}

/// A count whose terms cancel to far below their size is exact when a weight
/// is negative. Here `x1 ∨ x2` with `x2` weighing `-1/2` and `1 + 10⁻²⁰` counts
/// `-1/2 + (1 + 10⁻²⁰) - 1/2 = 10⁻²⁰`, which `f64` logarithms round to zero.
#[test]
fn a_negative_weight_counts_exactly_through_cancellation() {
    let eng = &Engine::new();
    let tiny = num_rational::BigRational::new(1.into(), num_bigint::BigInt::from(10).pow(20));
    let w = vec![(rat(1, 1), rat(1, 1)), (rat(1, 1) + &tiny, rat(-1, 2))];
    let formula = fixtures::dimacs(2, &[&[1, 2][..]]);
    let expected = fixtures::brute_projected_weighted_count(&formula, 0..2, &w);
    assert_eq!(expected, tiny);

    let config = fixtures::minimal_config();
    let problem = crate::problem::Problem { formula, show: None, weights: w, lift: rat(1, 1) };
    let got = compile_weighted(&fixtures::run(eng, &config), &problem, None, None)
        .expect("the compile must answer");
    let crate::problem::WeightedCount::Satisfiable(got) = got else {
        panic!("the fixture is satisfiable");
    };
    assert_eq!(got.into_rational_opt(), Some(expected), "a negative weight's count must be exact");
}
