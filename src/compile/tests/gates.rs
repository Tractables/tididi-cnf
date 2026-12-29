use std::sync::Arc;

use num_bigint::BigUint;
use tididi::Engine;
use tididi::vtree::Vtree;
use vitri::cnf::CnfFormula;
use vitri::preprocess::{GateDefinition, GateMarks};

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

fn count(f: &CnfFormula, marks: Option<&Arc<GateMarks>>) -> BigUint {
    let components = vec![whole_formula_component(f)];
    let build = |_: usize, sub: &CnfFormula| Some(Arc::new(Vtree::balanced(sub.num_vars())));
    let run = CompileRun { marks, ..CompileRun::default() };
    model_count_streaming(&Engine::new(), f, &components, build, None, None, run).unwrap().0
}

fn def(out: i32, ins: &[i32]) -> GateDefinition {
    GateDefinition { out, ins: ins.to_vec() }
}

/// Inputs 1 to 4; marked gates `5 = 1 & 2`, `-6 = -3 & -4` (so `6 = 3 | 4`)
/// and `7 = 5 & -6`, which reads two gates. The readers name the gates in both
/// signs, one names two of them.
fn circuit() -> (CnfFormula, Arc<GateMarks>) {
    let f = formula(
        7,
        &[
            &[5, -1, -2],
            &[-5, 1],
            &[-5, 2],
            &[-6, 3, 4],
            &[6, -3],
            &[6, -4],
            &[7, -5, 6],
            &[-7, 5],
            &[-7, -6],
            // the readers
            &[1, 2, 3],
            &[-1, 4],
            &[-7, -4],
            &[5, 6, -1],
            &[-5, 7, 4],
        ],
    );
    let marks = GateMarks { unmarked: 4, definitions: vec![def(5, &[1, 2]), def(-6, &[-3, -4]), def(7, &[5, -6])] };
    (f, Arc::new(marks))
}

#[test]
fn evaluating_marked_gates_keeps_the_count() {
    let (f, marks) = circuit();
    let expected = brute(&f);
    assert_eq!(count(&f, None), expected);
    assert_eq!(count(&f, Some(&marks)), expected);
}

#[test]
fn marked_gates_leave_the_formula_and_the_tree() {
    let (f, marks) = circuit();
    let components = whole_formula_component(&f);
    let s = substitute(&f, &Vtree::balanced(f.num_vars()), &marks, &components.local_to_global)
        .expect("the circuit has marked gates");
    assert_eq!(s.gates, 3);
    assert_eq!(s.formula.num_vars(), 4);
    assert_eq!(s.vtree.num_vars(), 4);
    assert_eq!(s.formula.clauses().len(), 5);
    assert_eq!(s.constraints.len(), 3);
    assert!(!s.refuted);
}

#[test]
fn a_constant_gate_decides_its_clauses() {
    // 3 is marked with no input: it is true, so (-3) has no model and (3 1)
    // holds.
    let f = formula(3, &[&[1, 2], &[3, -1]]);
    let marks = Arc::new(GateMarks { unmarked: 2, definitions: vec![def(3, &[])] });
    assert_eq!(count(&f, Some(&marks)), brute(&formula(3, &[&[1, 2], &[3, -1], &[3]])));
    let refuting = formula(3, &[&[1, 2], &[-3]]);
    assert_eq!(count(&refuting, Some(&marks)), BigUint::ZERO);
}

#[test]
fn a_formula_without_marked_gates_is_left_alone() {
    let f = formula(3, &[&[1, 2, 3], &[-1, -2], &[2, -3]]);
    let marks = Arc::new(GateMarks { unmarked: 3, definitions: Vec::new() });
    let components = whole_formula_component(&f);
    assert!(substitute(&f, &Vtree::balanced(3), &marks, &components.local_to_global).is_none());
    assert_eq!(count(&f, Some(&marks)), brute(&f));
}
