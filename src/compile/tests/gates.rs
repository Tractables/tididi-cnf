use std::sync::Arc;

use num_bigint::BigUint;
use tididi::Engine;
use tididi::vtree::Vtree;
use vitri::cnf::CnfFormula;

use super::substitute;
use crate::compile::{CompileRun, model_count_streaming};
use crate::formula::formula_from_clauses;
use crate::vtree::whole_formula_component;

fn formula(n: u32, clauses: &[&[i32]]) -> CnfFormula {
    formula_from_clauses(n, clauses.iter().copied(), None, &[]).unwrap().0
}

fn brute(f: &CnfFormula) -> BigUint {
    let n = f.num_vars();
    let sat = |a: u32| {
        f.clauses().iter().all(|c| c.literals.iter().any(|l| ((a >> (l.var.get() - 1)) & 1 == 1) == l.positive))
    };
    BigUint::from((0..1u32 << n).filter(|&a| sat(a)).count())
}

fn count(f: &CnfFormula, gates: bool) -> BigUint {
    let components = vec![whole_formula_component(f)];
    let build = |sub: &CnfFormula| Some(Arc::new(Vtree::balanced(sub.num_vars())));
    let run = CompileRun { gates, ..CompileRun::default() };
    model_count_streaming(&Engine::new(), f, &components, build, None, None, run).unwrap().0
}

/// `g4 = AND(1, 2, -3)` and `g5 = OR(2, 3)` read inputs; `g6 = AND(g4, 3)` reads a
/// gate and stays. Clauses name the gates in both signs, one names two
/// positively (a constraint of two cubes), one turns into a tautology.
fn circuit() -> CnfFormula {
    formula(
        7,
        &[
            // 4 <-> 1 & 2 & -3
            &[4, -1, -2, 3],
            &[-4, 1],
            &[-4, 2],
            &[-4, -3],
            // -5 <-> -2 & -3, so 5 = 2 | 3
            &[-5, 2, 3],
            &[5, -2],
            &[5, -3],
            // 6 <-> 4 & 3
            &[6, -4, -3],
            &[-6, 4],
            &[-6, 3],
            // the rest
            &[4, -5, 7],
            &[-4, 7, 1],
            &[5, 4, -7],
            &[-5, -6, 7],
            &[4, -1, 3, 7],
        ],
    )
}

#[test]
fn substitution_keeps_the_count() {
    let f = circuit();
    let expected = brute(&f);
    assert_eq!(count(&f, false), expected);
    assert_eq!(count(&f, true), expected);
}

#[test]
fn only_gates_that_read_inputs_leave() {
    let f = circuit();
    let s = substitute(&f, &Vtree::balanced(f.num_vars())).expect("the circuit has gates");
    assert_eq!(s.gates, 2);
    assert_eq!(s.formula.num_vars(), 5);
    assert_eq!(s.vtree.num_vars(), 5);
    assert!(!s.constraints.is_empty());
}

#[test]
fn a_formula_without_gates_is_left_alone() {
    let f = formula(3, &[&[1, 2, 3], &[-1, -2], &[2, -3]]);
    assert!(substitute(&f, &Vtree::balanced(3)).is_none());
    assert_eq!(count(&f, true), brute(&f));
}
