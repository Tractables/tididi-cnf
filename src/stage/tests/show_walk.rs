//! The walk's projected count against brute force on random formulas.

use std::time::{Duration, Instant};

use tididi::Engine;

use super::*;
use crate::test_support::{brute_projected_count, dimacs};

/// A random 3-CNF over `n` variables with `m` clauses, from `seed`.
fn random_formula(n: u32, m: usize, seed: &mut u64) -> CnfFormula {
    let mut next = |bound: u32| {
        *seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        ((*seed >> 33) % u64::from(bound)) as u32
    };
    let clauses: Vec<Vec<i32>> = (0..m)
        .map(|_| {
            let mut vars: Vec<i32> = Vec::new();
            while vars.len() < 3 {
                let v = next(n) as i32 + 1;
                if !vars.contains(&v) {
                    vars.push(v);
                }
            }
            vars.into_iter().map(|v| if next(2) == 0 { v } else { -v }).collect()
        })
        .collect();
    dimacs(n, &clauses)
}

/// The projected count of what a turn found.
fn count(eng: &Engine, found: ShowFunction) -> num_bigint::BigUint {
    match found {
        ShowFunction::Diagram(compiled) => compiled.projected_count(eng).unwrap(),
        ShowFunction::NoShow { satisfiable } => num_bigint::BigUint::from(u8::from(satisfiable)),
    }
}

#[test]
fn the_walk_counts_the_show_projection() {
    let eng = &Engine::new();
    let config = crate::test_support::minimal_config();
    let run = &crate::test_support::run(eng, &config);
    let mut seed = 7;
    for round in 0..60 {
        let n = 6 + round % 7;
        let f = random_formula(n, 2 * n as usize + round as usize % 9, &mut seed);
        let show_ids: Vec<u32> = (1..=n).filter(|v| (v + round) % 3 != 0).collect();
        let show = ShowSet::from_dimacs_ids(&show_ids).unwrap();
        let expected = brute_projected_count(&f, show_ids.iter().map(|&v| (v - 1) as usize));

        let wall = Instant::now() + Duration::from_secs(60);
        let found = show_walk(run, "[test]", &f, &show, wall).unwrap_or_else(|| panic!("round {round}: no answer"));
        assert_eq!(count(eng, found), expected, "round {round}");
    }
}
