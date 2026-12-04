//! Gates that read only inputs, substituted into the clauses that mention
//! them before a component's compile.
//!
//! A gate definition is a variable `g` with the clauses `(g | -x_1 | ... | -x_m)`
//! and `(-g | x_i)` for each `i`, which say `g <-> AND(x_1, ..., x_m)`. Either
//! literal of `g` may be the defined one, so a disjunction gate is the
//! conjunction of the negations. A gate reads only inputs when no variable of
//! its fan-in has a definition of its own. Each such gate leaves the formula:
//! its defining clauses are dropped and every other clause that mentions it
//! takes the gate's function in its place. A literal that is true when the
//! conjunction is false adds the negated fan-in to its clause, which stays a
//! clause. A literal that is true when the conjunction is true makes the
//! clause a constraint: the disjunction
//! of its other literals and of the fan-in's cube, one cube per such literal,
//! which the fold builds as one diagram ([`constraint_diagram`]). Each gate is
//! fixed by its fan-in, so the count over the variables left is the formula's.
//!
//! Gates with a gate in their fan-in stay variables, with their clauses. The
//! vtree is the component's own with the substituted gates' leaves removed,
//! each parent left with one child replaced by that child.

use std::collections::HashMap;

use tididi::diagram::Tdd;
use tididi::vtree::{Home, VarId, Vtree, VtreeIdx, VtreeNode};
use tididi::{Engine, Literal, OperationError};
use vitri::cnf::{Clause, CnfFormula};

/// A clause that names a substituted gate positively: the disjunction of its
/// other literals and of one cube over each such gate's fan-in.
pub(crate) struct Constraint {
    plain: Vec<Literal>,
    cubes: Vec<Vec<Literal>>,
}

/// The constraints of a substituted formula, by clause index. The formula
/// holds each as a clause over the constraint's variables, so the compile
/// places and schedules it as it does any clause; the fold builds it from here.
pub(crate) type Constraints = HashMap<usize, Constraint>;

/// A component's formula and vtree with its gates that read only inputs
/// substituted, in a numbering of the variables left.
pub(crate) struct Substituted {
    pub(crate) formula: CnfFormula,
    pub(crate) vtree: Vtree,
    pub(crate) constraints: Constraints,
    /// The gates substituted.
    pub(crate) gates: usize,
}

/// The diagram of `c` on `vtree`: its literals' clause ORed with each cube,
/// minimized after each disjunction.
pub(crate) fn constraint_diagram(eng: &Engine, vtree: &Home, c: &Constraint) -> Result<Tdd, OperationError> {
    let mut f = if c.plain.is_empty() { None } else { Some(eng.clause(vtree, c.plain.iter().copied())?) };
    for cube in &c.cubes {
        let g = eng.cube(vtree, cube.iter().copied())?;
        f = Some(match f {
            None => g,
            Some(f) => {
                let mut h = eng.or(f, g)?;
                eng.minimize(&mut h)?;
                h
            }
        });
    }
    Ok(f.expect("a constraint holds a cube"))
}

/// A definition: the literal `out` is the conjunction of `ins`, by the clauses `by`.
struct Definition {
    out: i32,
    ins: Vec<i32>,
    by: Vec<usize>,
}

fn var(l: i32) -> usize {
    l.unsigned_abs() as usize
}

/// The first definition found for each variable, by variable (index 0 unused).
fn definitions(formula: &CnfFormula) -> Vec<Option<Definition>> {
    let n = formula.num_vars() as usize;
    let clauses = formula.clauses();
    let lits = |i: usize| clauses[i].literals.iter().map(|l| l.to_dimacs());
    let slot = |l: i32| 2 * var(l) + usize::from(l < 0);
    let mut binary: HashMap<(i32, i32), usize> = HashMap::new();
    let mut in_binary = vec![0u32; 2 * n + 2];
    for (i, c) in clauses.iter().enumerate() {
        if let [a, b] = c.literals[..] {
            let (a, b) = (a.to_dimacs(), b.to_dimacs());
            binary.insert((a.min(b), a.max(b)), i);
            in_binary[slot(a)] += 1;
            in_binary[slot(b)] += 1;
        }
    }
    let bin = |a: i32, b: i32| binary.get(&(a.min(b), a.max(b))).copied();
    let mut def: Vec<Option<Definition>> = (0..=n).map(|_| None).collect();
    for (i, c) in clauses.iter().enumerate() {
        let m = c.literals.len();
        if m < 3 {
            continue;
        }
        for g in lits(i) {
            if def[var(g)].is_some() || (in_binary[slot(-g)] as usize) < m - 1 {
                continue;
            }
            let by: Option<Vec<usize>> = lits(i).filter(|&l| l != g).map(|l| bin(-g, -l)).collect();
            if let Some(mut by) = by {
                by.push(i);
                def[var(g)] = Some(Definition { out: g, ins: lits(i).filter(|&l| l != g).map(|l| -l).collect(), by });
            }
        }
    }
    def
}

/// `formula` and `vtree`, a component's, with every gate that reads only
/// inputs substituted; `None` when there is none.
pub(crate) fn substitute(formula: &CnfFormula, vtree: &Vtree) -> Option<Substituted> {
    let n = formula.num_vars() as usize;
    let def = definitions(formula);
    let gate: Vec<bool> = def
        .iter()
        .map(|d| d.as_ref().is_some_and(|d| d.ins.iter().all(|&l| def[var(l)].is_none())))
        .collect();
    let gates = gate.iter().filter(|&&g| g).count();
    if gates == 0 {
        return None;
    }
    let clauses = formula.clauses();
    let mut dropped = vec![false; clauses.len()];
    for d in def.iter().zip(&gate).filter(|(_, g)| **g).filter_map(|(d, _)| d.as_ref()) {
        for &i in &d.by {
            dropped[i] = true;
        }
    }
    let mut new_id = vec![0u32; n + 1];
    let mut m = 0u32;
    for x in 1..=n {
        if !gate[x] {
            m += 1;
            new_id[x] = m;
        }
    }
    let renamed = |l: i32| if l > 0 { new_id[var(l)] as i32 } else { -(new_id[var(l)] as i32) };
    let diagram = |l: i32| Literal { var: VarId(l.unsigned_abs()), sign: l > 0 };
    let mut kept: Vec<Clause> = Vec::new();
    let mut constraints = Constraints::new();
    for (i, c) in clauses.iter().enumerate() {
        if dropped[i] {
            continue;
        }
        let mut plain: Vec<i32> = Vec::new();
        let mut cubes: Vec<Vec<i32>> = Vec::new();
        for l in c.literals.iter().map(|l| l.to_dimacs()) {
            match def[var(l)].as_ref().filter(|_| gate[var(l)]) {
                Some(d) if d.out == l => cubes.push(d.ins.iter().map(|&x| renamed(x)).collect()),
                Some(d) => plain.extend(d.ins.iter().map(|&x| -renamed(x))),
                None => plain.push(renamed(l)),
            }
        }
        plain.sort_unstable_by_key(|&l| (l.unsigned_abs(), l));
        plain.dedup();
        if plain.windows(2).any(|w| w[0] == -w[1]) {
            continue;
        }
        // The clause the formula holds: the constraint's variables, each with
        // its plain literal's sign when it has one.
        let mut scope: Vec<i32> = plain.clone();
        scope.extend(cubes.iter().flatten().map(|&l| l.abs()));
        scope.sort_by_key(|&l| l.unsigned_abs());
        scope.dedup_by_key(|l| l.unsigned_abs());
        if !cubes.is_empty() {
            let plain = plain.iter().map(|&l| diagram(l)).collect();
            let cubes = cubes.iter().map(|cube| cube.iter().map(|&l| diagram(l)).collect()).collect();
            constraints.insert(kept.len(), Constraint { plain, cubes });
        }
        kept.push(Clause::new(
            scope
                .iter()
                .map(|&l| {
                    let v = vitri::cnf::VarId::try_from_dimacs(l).expect("a variable left is numbered from 1");
                    vitri::cnf::Literal::new(v, l > 0)
                })
                .collect(),
        ));
    }
    let formula = CnfFormula::new(m, kept).expect("a substituted clause names only variables left");
    Some(Substituted { formula, vtree: restrict(vtree, &new_id, m), constraints, gates })
}

/// `t` over the variables `new_id` keeps (a nonzero id), renumbered: each
/// removed leaf's parent is replaced by its other child.
fn restrict(t: &Vtree, new_id: &[u32], m: u32) -> Vtree {
    let mut nodes: Vec<VtreeNode> = Vec::new();
    let mut out: Vec<Option<u32>> = vec![None; t.num_nodes()];
    let mut stack = vec![(t.root(), false)];
    while let Some((i, expanded)) = stack.pop() {
        match *t.node(i) {
            VtreeNode::Leaf { var, .. } => {
                let v = new_id[var.0 as usize];
                if v > 0 {
                    nodes.push(VtreeNode::Leaf { var: VarId(v), parent: None });
                    out[i.idx()] = Some(nodes.len() as u32 - 1);
                }
            }
            VtreeNode::Internal { left, right, .. } if !expanded => {
                stack.push((i, true));
                stack.push((right, false));
                stack.push((left, false));
            }
            VtreeNode::Internal { left, right, .. } => {
                out[i.idx()] = match (out[left.idx()], out[right.idx()]) {
                    (Some(a), Some(b)) => {
                        let p = nodes.len() as u32;
                        nodes.push(VtreeNode::Internal { left: VtreeIdx(a), right: VtreeIdx(b), parent: None });
                        for c in [a, b] {
                            match &mut nodes[c as usize] {
                                VtreeNode::Leaf { parent, .. } | VtreeNode::Internal { parent, .. } => {
                                    *parent = Some(VtreeIdx(p));
                                }
                            }
                        }
                        Some(p)
                    }
                    (a, None) => a,
                    (None, b) => b,
                };
            }
        }
    }
    let root = out[t.root().idx()].expect("a gate's fan-in keeps a leaf");
    Vtree::from_nodes(nodes, VtreeIdx(root), m).expect("the vtree over the variables left")
}

#[cfg(test)]
#[path = "tests/gates.rs"]
mod tests;
