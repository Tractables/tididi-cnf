use super::*;
use tididi::Engine;
use crate::test_support::{brute_projected_count, dimacs, with_clause};

/// Brute-force w(a): the number of own-show assignments of `formula`
/// feasible under each boundary assignment `a`, every other variable
/// existentially forgotten.
fn brute_boundary(formula: &CnfFormula, own: &[VarId], boundary: &[VarId]) -> Vec<BigUint> {
    (0..1usize << boundary.len())
        .map(|a| {
            let fixed = boundary.iter().enumerate().fold(formula.clone(), |f, (k, v)| {
                let d = v.0 as i32;
                with_clause(f, &[if (a >> k) & 1 == 1 { d } else { -d }])
            });
            brute_projected_count(&fixed, own.iter().map(|v| v.idx()))
        })
        .collect()
}

fn component(
    formula: CnfFormula,
    hidden_local: Vec<VarId>,
    own_local: Vec<VarId>,
    boundary_local: Vec<VarId>,
) -> ShatterComponent {
    let boundary_bit = (0..boundary_local.len()).collect();
    ShatterComponent { formula, hidden_local, own_local, boundary_local, boundary_bit }
}

#[test]
fn boundary_count_refuses_expired_batch_and_recovers() {
    let eng = &Engine::new();
    let formula = dimacs(2, &[&[1, 2]]);
    let comp = component(formula, vec![], vec![VarId(2)], vec![VarId(1)]);
    let vtree = Arc::new(Vtree::balanced(2));
    {
        let _deadline = eng.limits().edit(|limits| {
            limits.with_deadline(Some(std::time::Instant::now()))
        });
        assert!(comp.boundary_function(eng, Default::default(), &vtree).is_none());
    }
    let counts = comp.boundary_function(eng, Default::default(), &vtree).unwrap();
    assert_eq!(counts, vec![BigUint::from(1u32), BigUint::from(2u32)]);
}

#[test]
fn component_without_boundary_counts_once() {
    let eng = &Engine::new();
    let formula = dimacs(2, &[&[1, 2]]);
    let comp = component(formula, vec![VarId(2)], vec![VarId(1)], vec![]);
    let tree = eng.bind_vtree(Vtree::balanced(2));
    let counts = comp.boundary_function(eng, Default::default(), &tree).unwrap();
    assert_eq!(counts, vec![BigUint::from(2u32)]);
}

#[test]
fn boundary_function_matches_bruteforce() {
    let eng = &Engine::new();
    // vars: boundary {0,1}, own-show {2,3}, hidden {4}.
    let boundary = vec![VarId(1), VarId(2)];
    let own = vec![VarId(3), VarId(4)];
    let hidden = vec![VarId(5)];
    let formula = dimacs(5, &[&[3, 1][..], &[-3, 5], &[4, -2, 5], &[1, 2]]);
    let vtree = Arc::new(Vtree::balanced(5));
    let want = brute_boundary(&formula, &own, &boundary);
    let comp = component(formula, hidden, own, boundary);

    let got = comp.boundary_function(eng, Default::default(), &vtree).unwrap();
    assert_eq!(got, want, "boundary function w(a) disagrees with brute force");
}

#[test]
fn decomposable_boundary_function_reads_the_supplied_whole_vtree() {
    let eng = &Engine::new();
    // Two independent clause components. Detect would compile them on local
    // trees and return a grafted root, while the dense boundary readout below
    // deliberately indexes and marginalizes against this supplied Whole root.
    // b0=false forces own s1; b0=true leaves it free. The second component
    // admits both values of own s2 after existentially forgetting h3.
    let formula = dimacs(4, &[&[1, 2], &[3, 4], &[-3, -4]]);
    assert!(
        formula.detect_components().is_some(),
        "fixture must exercise the decomposable Whole-vs-Detect boundary",
    );
    let vtree = Arc::new(Vtree::linear_from_order(&[
        VarId(4),
        VarId(2),
        VarId(3),
        VarId(1),
    ]).unwrap());
    let comp = component(formula, vec![VarId(4)], vec![VarId(2), VarId(3)], vec![VarId(1)]);

    let got = comp.boundary_function(eng, Default::default(), &vtree).unwrap();

    assert_eq!(got, vec![BigUint::from(2u32), BigUint::from(4u32)]);
}

#[test]
fn detect_and_count_matches_bruteforce() {
    let eng = &Engine::new();
    // Separator var 0 (show, high occ). Component A over {1 own, 2 hidden},
    // component B over {3 own, 4 hidden}, both sharing only var 0. Plus an
    // S-only clause (0) to exercise the indicator-component path.
    let formula = dimacs(
        5,
        &[
            // component A
            &[2, 1][..],
            &[-2, 3],
            &[1, 3],
            // component B
            &[4, 1],
            &[-4, 5],
            &[1, 5],
            // S-only unit clause over the separator (forces var 0 = true)
            &[1],
        ],
    );
    let show = ShowSet::from_dimacs_ids(&[1, 2, 4]).unwrap();

    let cfg = ShatterCfg {
        max_k: 4,
        min_components: 2,
        max_comp_frac: 0.8,
        max_comp_vars: 64,
    };
    let plan = detect_shatter(&formula, &show, &cfg)
        .expect("formula should shatter on separator {0}");
    assert_eq!(plan.separator, vec![VarId(1)], "separator should be the high-occ var");
    assert!(plan.components.len() >= 2, "expected >= 2 components");

    let total =
        structured_count_with(eng, Default::default(), &plan, |f| Some(Arc::new(Vtree::balanced(f.num_vars().max(1)))))
            .unwrap();
    let want = brute_projected_count(&formula, show.iter_vars().map(|v| v.idx()));
    assert_eq!(total, want, "structured count != brute projected count");
}

/// A show variable that occurs in no clause is in no component of the shatter
/// plan, and still doubles the count. Separator {1} splits
/// `(1∨2)(1∨3)(1∨4)` into three one-variable components; show variable 5
/// occurs nowhere. The projected count onto {1..5} is 9 · 2 = 18.
#[test]
fn shatter_counts_a_show_variable_in_no_clause() {
    let eng = &Engine::new();
    let formula = dimacs(5, &[&[1, 2][..], &[1, 3], &[1, 4]]);
    let show = ShowSet::from_dimacs_ids(&[1, 2, 3, 4, 5]).unwrap();
    let cfg = ShatterCfg { max_k: 24, min_components: 3, max_comp_frac: 0.5, max_comp_vars: 256 };
    let plan = detect_shatter(&formula, &show, &cfg).expect("separator {1} leaves three components");
    let total =
        structured_count_with(eng, Default::default(), &plan, |f| Some(Arc::new(Vtree::balanced(f.num_vars().max(1)))))
            .unwrap();
    let want = brute_projected_count(&formula, show.iter_vars().map(|v| v.idx()));
    assert_eq!(want, BigUint::from(18u32));
    assert_eq!(total, want, "structured count != brute projected count");
}
