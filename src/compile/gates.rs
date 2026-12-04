//! Marked gates, evaluated in a component's compile.
//!
//! vitri marks a gate when no clause needs it as a variable
//! ([`vitri::preprocess::GateMarks`]): its variable is numbered after the
//! problem's, it is fixed by a definition (a literal of it equals the
//! conjunction of other literals), and the vtree vitri builds keeps the marked
//! variables apart from the others. Before a component's compile the marked
//! variables leave the formula: each definition clause is dropped, and every
//! other clause that holds a marked gate becomes a constraint over the
//! unmarked variables the gate reads, directly or through other marked gates.
//! The formula holds each constraint as a clause over those variables, so the
//! compile places and schedules it as it does any clause, and the fold builds
//! its diagram from the gates' definitions ([`constraint_diagram`]). Each
//! marked gate is fixed by the variables left, so the count over them is the
//! formula's.
//!
//! The vtree is the component's own with the marked leaves removed, each
//! parent left with one child replaced by that child.

use std::collections::HashMap;
use std::sync::Arc;

use tididi::diagram::Tdd;
use tididi::vtree::{Home, VarId, Vtree, VtreeIdx, VtreeNode};
use tididi::{Engine, Literal, OperationError};
use vitri::cnf::{Clause, CnfFormula};
use vitri::preprocess::GateMarks;

/// A clause that holds a marked gate: the disjunction of its literals over
/// the variables left (`plain`) and of its gates' literals, each the function
/// its definition gives it.
pub(crate) struct Constraint {
    plain: Vec<Literal>,
    gates: Vec<i32>,
    net: Arc<Net>,
}

/// The marked gates' definitions, their unmarked inputs renumbered into the
/// substituted formula's variables.
struct Net {
    marks: Arc<GateMarks>,
    /// The new variable of each unmarked variable of the marks (index 0
    /// unused); 0 when the component does not hold it.
    new_id: Vec<u32>,
}

impl Net {
    fn input(&self, l: i32) -> Literal {
        Literal { var: VarId(self.new_id[var(l)]), sign: l > 0 }
    }

    fn marked(&self, l: i32) -> bool {
        var(l) > self.marks.unmarked as usize
    }

    /// The literals whose conjunction the gate literal `l` equals, or whose
    /// disjunction it equals (`false`): `l`'s definition, or its negation.
    fn operands(&self, l: i32) -> (bool, impl Iterator<Item = i32> + '_) {
        let d = self.marks.definition(l.unsigned_abs()).expect("a marked gate has a definition");
        let conjunction = d.out == l;
        (conjunction, d.ins.iter().map(move |&x| if conjunction { x } else { -x }))
    }
}

/// The constraints of a substituted formula, by clause index. The formula
/// holds each as a clause over the constraint's variables, so the compile
/// places and schedules it as it does any clause; the fold builds it from here.
pub(crate) type Constraints = HashMap<usize, Constraint>;

/// A component's formula and vtree with its marked gates evaluated, in a
/// numbering of the variables left.
pub(crate) struct Substituted {
    pub(crate) formula: CnfFormula,
    pub(crate) vtree: Vtree,
    pub(crate) constraints: Constraints,
    /// The marked gates the component held.
    pub(crate) gates: usize,
    /// A constraint over no variable is false: the component has no model.
    pub(crate) refuted: bool,
}

/// A diagram, or a constant without one.
enum Value {
    Const(bool),
    Diagram(Box<Tdd>),
}

/// The fold of `parts` by `op` in a balanced tree, minimized after each
/// apply; `None` when `parts` is empty.
fn fold(
    eng: &Engine,
    mut parts: Vec<Tdd>,
    op: impl Fn(Tdd, Tdd) -> Result<Tdd, OperationError>,
) -> Result<Option<Tdd>, OperationError> {
    while parts.len() > 1 {
        let mut next = Vec::with_capacity(parts.len().div_ceil(2));
        let mut it = parts.into_iter();
        while let Some(a) = it.next() {
            next.push(match it.next() {
                Some(b) => {
                    let mut h = op(a, b)?;
                    eng.minimize(&mut h)?;
                    h
                }
                None => a,
            });
        }
        parts = next;
    }
    Ok(parts.pop())
}

/// The function of the conjunction (`conjunction`) or disjunction of
/// `unmarked`'s literals and of `values`.
fn combine(
    eng: &Engine,
    vtree: &Home,
    conjunction: bool,
    unmarked: Vec<Literal>,
    values: Vec<&Value>,
) -> Result<Value, OperationError> {
    // The constant that decides the result (false for a conjunction).
    let absorbing = !conjunction;
    let mut parts = Vec::with_capacity(values.len() + 1);
    for v in values {
        match v {
            Value::Const(b) if *b == absorbing => return Ok(Value::Const(absorbing)),
            Value::Const(_) => {}
            Value::Diagram(d) => parts.push(Tdd::clone(d)),
        }
    }
    if !unmarked.is_empty() {
        parts.push(if conjunction { eng.cube(vtree, unmarked)? } else { eng.clause(vtree, unmarked)? });
    }
    let folded = if conjunction { fold(eng, parts, |a, b| eng.and(a, b))? } else { fold(eng, parts, |a, b| eng.or(a, b))? };
    Ok(folded.map_or(Value::Const(conjunction), |d| Value::Diagram(Box::new(d))))
}

/// The function of the gate literal `l` on `vtree`, memoized in `memo` by
/// literal, evaluated without recursion so a deep circuit does not overflow
/// the stack.
fn gate_value<'m>(
    eng: &Engine,
    vtree: &Home,
    net: &Net,
    l: i32,
    memo: &'m mut HashMap<i32, Value>,
) -> Result<&'m Value, OperationError> {
    let mut stack = vec![(l, false)];
    while let Some((g, expanded)) = stack.pop() {
        if memo.contains_key(&g) {
            continue;
        }
        let (conjunction, operands) = net.operands(g);
        if !expanded {
            stack.push((g, true));
            stack.extend(operands.filter(|&x| net.marked(x) && !memo.contains_key(&x)).map(|x| (x, false)));
            continue;
        }
        let (marked, unmarked): (Vec<i32>, Vec<i32>) = operands.partition(|&x| net.marked(x));
        let values = marked.iter().map(|x| &memo[x]).collect();
        let value = combine(eng, vtree, conjunction, unmarked.iter().map(|&x| net.input(x)).collect(), values)?;
        memo.insert(g, value);
    }
    Ok(&memo[&l])
}

/// The diagram of `c` on `vtree`: its plain literals' clause ORed with each
/// gate literal's function, minimized after each apply.
pub(crate) fn constraint_diagram(eng: &Engine, vtree: &Home, c: &Constraint) -> Result<Tdd, OperationError> {
    let mut memo = HashMap::new();
    for &g in &c.gates {
        gate_value(eng, vtree, &c.net, g, &mut memo)?;
    }
    let values = c.gates.iter().map(|g| &memo[g]).collect();
    Ok(match combine(eng, vtree, false, c.plain.clone(), values)? {
        Value::Diagram(d) => *d,
        Value::Const(true) => eng.one(vtree),
        Value::Const(false) => eng.zero(vtree),
    })
}

/// The truth of the gate literal `l` when the gates it reads read no
/// unmarked variable.
fn constant(marks: &GateMarks, l: i32) -> bool {
    let d = marks.definition(l.unsigned_abs()).expect("a marked gate has a definition");
    let all = d.ins.iter().all(|&x| constant(marks, x));
    if d.out == l { all } else { !all }
}

fn var(l: i32) -> usize {
    l.unsigned_abs() as usize
}

/// `formula` and `vtree`, a component's, with the marked gates of `marks`
/// evaluated; `local_to_global` names the formula's variables in the
/// numbering of `marks`. `None` when the component holds no marked gate, or
/// holds a clause on a gate whose inputs it does not hold.
pub(crate) fn substitute(
    formula: &CnfFormula,
    vtree: &Vtree,
    marks: &Arc<GateMarks>,
    local_to_global: &[VarId],
) -> Option<Substituted> {
    let unmarked = marks.unmarked as usize;
    let global = |l: i32| {
        let g = local_to_global[var(l) - 1].0 as i32;
        if l > 0 { g } else { -g }
    };
    let gates = local_to_global.iter().filter(|g| g.0 as usize > unmarked).count();
    if gates == 0 {
        return None;
    }
    // The variables left, renumbered from 1 in the component's order.
    let n = formula.num_vars() as usize;
    let mut local_new = vec![0u32; n + 1];
    let mut global_new = vec![0u32; unmarked + 1];
    let mut m = 0u32;
    for x in 1..=n {
        let g = local_to_global[x - 1].0 as usize;
        if g <= unmarked {
            m += 1;
            local_new[x] = m;
            global_new[g] = m;
        }
    }
    if m == 0 {
        return None;
    }
    let supports = marks.supports();
    let net = Arc::new(Net { marks: Arc::clone(marks), new_id: global_new });
    let mut kept: Vec<Clause> = Vec::new();
    let mut constraints = Constraints::new();
    let mut refuted = false;
    for c in formula.clauses() {
        let lits: Vec<i32> = c.literals.iter().map(|l| global(l.to_dimacs())).collect();
        if marks.is_definition_clause(&lits) {
            continue;
        }
        let (gate_lits, mut plain): (Vec<i32>, Vec<i32>) = lits.iter().partition(|&&l| var(l) > unmarked);
        plain.sort_unstable_by_key(|&l| (l.unsigned_abs(), l));
        plain.dedup();
        if plain.windows(2).any(|w| w[0] == -w[1]) {
            continue;
        }
        let mut scope: Vec<i32> = plain.iter().map(|&l| if l > 0 { net.new_id[var(l)] as i32 } else { -(net.new_id[var(l)] as i32) }).collect();
        for &g in &gate_lits {
            for &x in &supports[var(g) - unmarked - 1] {
                let id = net.new_id[x as usize];
                if id == 0 {
                    return None;
                }
                scope.push(id as i32);
            }
        }
        scope.sort_by_key(|&l| (l.unsigned_abs(), l < 0));
        scope.dedup_by_key(|l| l.unsigned_abs());
        if scope.is_empty() {
            // No variable left in it: a clause of constant gates.
            if !gate_lits.iter().any(|&g| constant(marks, g)) {
                refuted = true;
            }
            continue;
        }
        if !gate_lits.is_empty() {
            let plain = plain.iter().map(|&l| net.input(l)).collect();
            constraints.insert(kept.len(), Constraint { plain, gates: gate_lits, net: Arc::clone(&net) });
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
    Some(Substituted { formula, vtree: restrict(vtree, &local_new, m), constraints, gates, refuted })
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
    let root = out[t.root().idx()].expect("the component keeps a variable");
    Vtree::from_nodes(nodes, VtreeIdx(root), m).expect("the vtree over the variables left")
}

#[cfg(test)]
#[path = "tests/gates.rs"]
mod tests;
