use std::sync::Arc;

use num_bigint::BigUint;
use num_rational::BigRational;
use tididi::Engine;
use tididi::diagram::Arithmetic;
use tididi::vtree::Vtree;

use super::*;
use crate::compile::{CompileOptions, CompileRun, Compiled, ComponentPlan, Output, compile_cnf, model_count_streaming};
use crate::problem::WeightedCount;
use crate::test_support::{brute_projected_count, brute_projected_weighted_count, dimacs};
use crate::vtree::{ComponentVtree, split_components};

/// Three components over four variables each, every third variable from 1, 2
/// and 3 on, the same clauses in each, in another order in the last; one more over 13 and 14; and 15 free.
fn three_equal() -> CnfFormula {
    let mut clauses = Vec::new();
    for first in 1..=3 {
        let [a, b, c, d] = [0, 3, 6, 9].map(|step| first + step);
        let mut part = vec![vec![a, b, -c], vec![-a, d], vec![-b, -d], vec![c, d]];
        part.rotate_left(first as usize / 3);
        clauses.extend(part);
    }
    clauses.push(vec![13, -14]);
    dimacs(15, &clauses)
}

fn weight(numerator: i64, denominator: i64) -> BigRational {
    BigRational::new(numerator.into(), denominator.into())
}

/// Weights equal in the first two components of [`three_equal`] and
/// different, in one literal, in the third.
fn weights_of_two() -> Vec<(BigRational, BigRational)> {
    (0..15)
        .map(|v| match v {
            11 => (weight(1, 2), weight(7, 3)),
            0..12 => (weight(1, 2 + v / 3), weight(v / 3 - 1, 3)),
            _ => (weight(v, 5), weight(1, 3)),
        })
        .collect()
}

fn firsts(formula: &CnfFormula, forget: &[u32], weights: Option<&RationalWeights>) -> Vec<usize> {
    let components = split_components(formula, "minfill-primal");
    let forget = forget.iter().map(|&v| VarId(v)).collect();
    let twins = Twins::find(formula, components.iter(), Some(&forget), weights, |_, _| true);
    let of = |var: u32| components.iter().position(|c| c.local_to_global.contains(&VarId(var))).unwrap();
    // In the order of the components' first variables, 1, 2 and 3.
    let order = [of(1), of(2), of(3)];
    order.iter().map(|&k| order.iter().position(|&first| first == twins.first(k)).unwrap()).collect()
}

/// Components are equal when their clauses, forgotten variables and weights
/// are: one other literal, one variable forgotten in one of them or one other
/// weight sets a component apart.
#[test]
fn a_twin_shares_clauses_forgotten_variables_and_weights() {
    let formula = three_equal();
    assert_eq!(firsts(&formula, &[], None), [0, 0, 0]);
    assert_eq!(firsts(&formula, &[4, 5, 6], None), [0, 0, 0]);
    assert_eq!(firsts(&formula, &[4, 6], None), [0, 1, 0]);
    let weights = crate::convert::rational_weight_algebra(&weights_of_two());
    assert_eq!(firsts(&formula, &[], Some(&weights)), [0, 0, 2]);
    let mut clauses = formula.into_clauses();
    clauses[5].literals[0].positive ^= true;
    assert_eq!(firsts(&CnfFormula::new(15, clauses).unwrap(), &[], None), [0, 1, 0]);
}

/// Every output of a split compile with equal components is what the formula
/// gives by enumeration: the function itself, read under weights that give
/// each assignment a bit of its own, and the plain, projected and weighted
/// counts, on equal vtrees and with one component on a vtree of its own.
#[test]
fn a_split_with_equal_components_compiles_the_formula() {
    let eng = &Engine::new();
    let formula = three_equal();
    let root = Arc::new(Vtree::balanced(15));
    let split = |own_tree: bool| -> Vec<ComponentVtree> {
        split_components(&formula, "minfill-primal").into_iter().map(|component| {
            let vars: Vec<VarId> = (1..=component.local_to_global.len() as u32).map(VarId).collect();
            let vtree = match own_tree && component.local_to_global[0] == VarId(2) {
                true => Vtree::linear_from_order(&vars).unwrap(),
                false => Vtree::balanced_over(&vars).unwrap(),
            };
            ComponentVtree { vtree: Arc::new(vtree), component }
        }).collect()
    };
    let bits: Vec<_> = (0..15).map(|v| (weight(1, 1), BigRational::from_integer((BigUint::from(1u32) << (1usize << v)).into()))).collect();
    let weights = weights_of_two();
    let forget = [VarId(4), VarId(6), VarId(15)];
    let show = || (0..15).filter(|&v| !forget.contains(&VarId(v as u32 + 1)));
    for own_tree in [false, true] {
        let split = split(own_tree);
        let compile = |output| -> Compiled {
            compile_cnf(eng, &formula, &root, CompileOptions { plan: ComponentPlan::Split(&split), output, deadline: None }).unwrap()
        };
        let function = compile(Output::Function).diagram;
        assert_eq!(
            function.evaluate(&crate::convert::rational_weight_algebra(&bits)).unwrap(),
            brute_projected_weighted_count(&formula, 0..15, &bits),
        );
        assert_eq!(compile(Output::Count).diagram.model_count().unwrap(), brute_projected_count(&formula, 0..15));
        assert_eq!(compile(Output::ProjectedCount(&forget)).projected_count(eng).unwrap(), brute_projected_count(&formula, show()));
        let projected = compile(Output::ProjectedFunction(&forget));
        assert_eq!(projected.projected_count(eng).unwrap(), brute_projected_count(&formula, show()));
        let weighted = compile(Output::WeightedCount {
            weights: crate::convert::rational_weight_algebra(&weights),
            arithmetic: Arithmetic::ExactRational,
        });
        let Some(WeightedCount::Satisfiable(value)) = weighted.weighted_count(eng) else { panic!("the formula has a model") };
        assert_eq!(value.into_rational(), brute_projected_weighted_count(&formula, 0..15, &weights));
    }
}

/// The streaming count asks for one vtree for the equal components, by the
/// first one's index, and raises their count to their number.
#[test]
fn the_streaming_count_counts_equal_components_once() {
    let eng = &Engine::new();
    let formula = three_equal();
    let components = split_components(&formula, "minfill-primal");
    for (forget, built) in [(None, 2), (Some(&[VarId(4), VarId(5), VarId(6)][..]), 2), (Some(&[VarId(4)][..]), 3)] {
        let mut asked = Vec::new();
        let build = |k: usize, sub: &CnfFormula| {
            assert_eq!(sub.num_vars() as usize, components[k].local_to_global.len());
            asked.push(k);
            Some(Arc::new(Vtree::balanced(sub.num_vars())))
        };
        let (count, _) = model_count_streaming(eng, &formula, &components, build, forget, None, CompileRun::default()).unwrap();
        let show = (0..15).filter(|&v| !forget.is_some_and(|f| f.contains(&VarId(v as u32 + 1))));
        assert_eq!(count, brute_projected_count(&formula, show), "{forget:?}");
        assert_eq!(asked.len(), built, "{forget:?}: vtrees for components {asked:?}");
    }
}
