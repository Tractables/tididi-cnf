use super::pwmc_preprocess_config;
use std::time::{Duration, Instant};

/// The Arjun window is the projected budget when the deadline has room,
/// 300 s with no declared wall and 38% of a two-minute one, what is left when
/// it has less, and off once it is spent.
#[test]
fn pwmc_preprocess_uses_the_callers_exact_arjun_window_once() {
    let parent = crate::test_support::minimal_config();
    let now = Instant::now();
    let roomy = pwmc_preprocess_config(&parent, 1_000, Some(now + Duration::from_secs(900)), now);
    assert_eq!(roomy.arjun_budget, vitri::config::ArjunBudget::Exact(Duration::from_millis(300_000)));

    let two_minutes = crate::config::Config { time_limit_ms: Some(120_000), ..crate::test_support::minimal_config() };
    let short = pwmc_preprocess_config(&two_minutes, 1_000, Some(now + Duration::from_secs(120)), now);
    assert_eq!(short.arjun_budget, vitri::config::ArjunBudget::Exact(Duration::from_millis(45_600)));

    let deadline = now + Duration::from_millis(45_000);
    let config = pwmc_preprocess_config(&parent, 1_000, Some(deadline), now);

    assert_eq!(config.budget_ms, None, "do not derive a second stage share");
    assert_eq!(config.deadline, Some(deadline));
    assert_eq!(
        config.arjun_budget,
        vitri::config::ArjunBudget::Exact(Duration::from_millis(45_000)),
    );
    assert!(config.stages.arjun);

    let spent = now - Duration::from_millis(1);
    let config = pwmc_preprocess_config(&parent, 1_000, Some(spent), now);
    assert_eq!(config.budget_ms, None);
    assert_eq!(config.deadline, Some(spent));
    assert_eq!(config.arjun_budget, vitri::config::ArjunBudget::Derived);
    assert!(!config.stages.arjun);
    assert!(config.stages.simplify, "the rest of preprocessing stays on");
}

/// The fold of `x1 ∨ ¬x2` weighs 7/9 when each positive literal weighs 2/3,
/// and gives no value once the deadline has passed.
#[test]
fn weighted_fold_stops_at_the_deadline() {
    use num_rational::BigRational;
    use tididi::Literal;
    use tididi::vtree::{Home, VarId};

    let eng = &tididi::Engine::new();
    let vtree = Home::new(tididi::vtree::Vtree::balanced(2));
    let diagram = eng.clause(&vtree, [Literal::pos(VarId(1)), Literal::neg(VarId(2))]).unwrap();
    let compiled = crate::compile::Compiled { diagram, forgotten: 0, peak_pairs: 0 };
    let third = BigRational::new(1.into(), 3.into());
    let weights = vec![(third.clone(), &third + &third); 3];

    match super::evaluate_weighted_diagram(eng, &compiled, &weights, None) {
        Some(crate::problem::WeightedCount::Satisfiable(value)) => {
            assert_eq!(value, BigRational::new(7.into(), 9.into()));
        }
        _ => panic!("a satisfiable clause has a weighted count"),
    }
    let spent = Some(Instant::now() - Duration::from_millis(1));
    assert!(super::evaluate_weighted_diagram(eng, &compiled, &weights, spent).is_none());
}
