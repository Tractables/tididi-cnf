use super::*;
use crate::compile::PairMark;
use crate::test_support::dimacs;
use tididi::Engine;
use num_bigint::BigUint;

/// The attempt over `formula`: its components, one minfill vtree per
/// component, and no `2^k` lift.
fn attempt(formula: &CnfFormula) -> CompileAttempt {
    let components = crate::vtree::split_components(formula, "minfill-primal")
        .into_iter()
        .map(|component| {
            let (sub, _) = formula.extract_component(&component.clause_indices);
            let vtree = crate::vtree::build_vtree(&sub, "minfill-primal", &crate::vtree::VtreeOptions::default())
                .unwrap();
            crate::vtree::ComponentVtree { vtree, component }
        })
        .collect();
    CompileAttempt { formula: formula.clone(), components, lift_pow2: 0, marks: None }
}

/// Two identical components compile to the product of their counts, and
/// the attempt's `2^k` lift is folded into the count the compile returns.
#[test]
fn identical_components_correct_count() {
    let eng = &Engine::new();
    let config = crate::test_support::minimal_config();
    let run = crate::test_support::run(eng, &config);
    let formula = dimacs(4, &[&[1, 2], &[3, 4]]);
    let (count, _) = count_attempt(&run, attempt(&formula), None).expect("compile failed");
    assert_eq!(count, BigUint::from(9u32));
    let lifted = CompileAttempt { lift_pow2: 3, ..attempt(&formula) };
    let (count, _) = count_attempt(&run, lifted, None).expect("compile failed");
    assert_eq!(count, BigUint::from(72u32));
}

/// A count's conjunction that reaches the pair mark set for its compile stops
/// it as one that reached a size cap, one under the mark counts, and the mark
/// ends with the compile.
#[test]
fn a_count_stops_at_its_pair_mark() {
    // `x_i ∨ y_i` and `x_i ∨ y_5i`: the linear vtree reads every `x` before
    // any `y`, so the diagram doubles at every `x`.
    const N: i32 = 16;
    let clauses = (0..N).flat_map(|i| [vec![i + 1, N + i + 1], vec![i + 1, N + i * 5 % N + 1]]).collect::<Vec<_>>();
    let formula = dimacs(2 * N as u32, &clauses);
    let eng = &Engine::new();
    let config = crate::test_support::minimal_config();
    let run = crate::test_support::run(eng, &config);
    let count = |pair_mark| {
        let run = Run { compile: crate::compile::CompileRun { pair_mark, ..run.compile }, ..run };
        count_attempt(&run, attempt_on(&run, &formula, "linear", 0, None).unwrap(), None)
    };
    assert_eq!(count(Some(PairMark::Fixed(1 << 8))).unwrap_err(), Stopped::Size);
    let models = count(None).unwrap();
    assert_eq!(count(Some(PairMark::Fixed(1 << 40))).unwrap(), models);
    assert_eq!(count(Some(PairMark::ByProgress(1 << 40))).unwrap(), models);
    assert_eq!(count(Some(PairMark::ByProgress(1 << 8))).unwrap_err(), Stopped::Size);
}
