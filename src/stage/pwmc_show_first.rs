//! The projected function ∃hidden. F as a TDD over the show variables only,
//! built top-down: a decision on a show variable, unit propagation, a split of
//! what is left into components, each component's diagram built once per
//! residual formula and conjoined.
//!
//! One incremental SAT solver serves the walk. In it each show literal is a
//! variable of its own (its "rail"), at most one rail of a variable true, and
//! the rails prefer false. A model is then a cube over the show variables (the
//! true rails) with an assignment of the hidden variables that satisfies the
//! formula for every completion of the cube: every show assignment that
//! extends the cube is in the projected function. The rails the model does not
//! need are dropped. The walk decides the cube's literals first; a component
//! with no unassigned variable in the cube is ⊤, and a SAT call is made only
//! where the decisions contradict the cube at hand. A refuted node is ⊥.

use std::collections::HashMap;
use std::time::Instant;

use num_rational::BigRational;
use tididi::diagram::Tdd;
use tididi::vtree::{Home, VarId, Vtree};
use vitri::cnf::CnfFormula;
use vitri::sat::{CaDiCal, Status};

use super::super::run_isolated;
use super::{LiteralWeights, evaluate_weighted_diagram};
use crate::problem::{ShowSet, WeightedCount};
use crate::stage::Run;

/// Literal `l` (DIMACS) as an index into per-literal arrays.
fn lit_index(l: i32) -> usize {
    2 * l.unsigned_abs() as usize + usize::from(l < 0)
}

/// One component of the residual formula: its clauses (indices, ascending),
/// its unassigned variables (ascending), and whether it has a show variable.
struct Comp {
    clauses: Vec<u32>,
    vars: Vec<u32>,
    has_show: bool,
}

#[derive(Default)]
struct Stats {
    nodes: u64,
    hits: u64,
    calls: u64,
    refuted: u64,
    tops: u64,
    hidden_decisions: u64,
    cube_sum: u64,
    max_components: usize,
}

struct Walk<'a> {
    eng: &'a tididi::Engine,
    home: &'a Home,
    wall: Instant,
    /// Diagnostic (`TIDIDI_SF_MODE=mixed`): decide hidden variables too, the
    /// two branches disjoined.
    mixed: bool,
    is_show: Vec<bool>,
    clauses: Vec<Vec<i32>>,
    occ: Vec<Vec<u32>>,
    val: Vec<i8>,
    trail: Vec<i32>,
    decisions: Vec<i32>,
    /// The rail solver: a show variable's positive literal keeps its number,
    /// its negative literal is `neg[v]`.
    solver: CaDiCal,
    neg: Vec<i32>,
    /// The last model: hidden values, and per show variable its cube literal
    /// (1, -1, or 0 when the cube leaves it free).
    hidden: Vec<bool>,
    cube: Vec<i8>,
    has_cube: bool,
    memo: HashMap<Vec<u32>, Tdd>,
    /// Union-find scratch with an epoch stamp per variable.
    parent: Vec<u32>,
    stamp: Vec<u32>,
    epoch: u32,
    stats: Stats,
}

impl Walk<'_> {
    fn value(&self, l: i32) -> i8 {
        let v = self.val[l.unsigned_abs() as usize];
        if l > 0 { v } else { -v }
    }

    fn assign(&mut self, l: i32) {
        self.val[l.unsigned_abs() as usize] = if l > 0 { 1 } else { -1 };
        self.trail.push(l);
    }

    /// Unit propagation of the trail from `head`; `false` on a conflict.
    fn propagate(&mut self, mut head: usize) -> bool {
        while head < self.trail.len() {
            let falsified = lit_index(-self.trail[head]);
            head += 1;
            for k in 0..self.occ[falsified].len() {
                let c = self.occ[falsified][k] as usize;
                let (mut free, mut unit, mut sat) = (0, 0, false);
                for &x in &self.clauses[c] {
                    match self.value(x) {
                        1 => {
                            sat = true;
                            break;
                        }
                        0 => {
                            free += 1;
                            unit = x;
                        }
                        _ => {}
                    }
                }
                if sat {
                    continue;
                }
                match free {
                    0 => return false,
                    1 => self.assign(unit),
                    _ => {}
                }
            }
        }
        true
    }

    fn undo(&mut self, to: usize) {
        while self.trail.len() > to {
            let l = self.trail.pop().expect("trail longer than its mark");
            self.val[l.unsigned_abs() as usize] = 0;
        }
    }

    /// Whether `l` holds in the last model, a show literal by its rail.
    fn model_true(&self, l: i32) -> bool {
        let v = l.unsigned_abs() as usize;
        if self.is_show[v] { self.cube[v] == if l > 0 { 1 } else { -1 } } else { self.hidden[v] == (l > 0) }
    }

    /// Whether the formula has a model under the decisions: the cube at hand
    /// when no decision contradicts it, else one SAT call, whose model becomes
    /// the cube. `None` when the solver stops.
    fn node_sat(&mut self) -> Option<bool> {
        if self.has_cube
            && self.decisions.iter().all(|&l| {
                let v = l.unsigned_abs() as usize;
                if self.is_show[v] { self.cube[v] != if l > 0 { -1 } else { 1 } } else { self.hidden[v] == (l > 0) }
            })
        {
            return Some(true);
        }
        for &l in &self.decisions {
            let v = l.unsigned_abs() as usize;
            if !self.is_show[v] {
                self.solver.assume(l);
                continue;
            }
            let n = self.neg[v];
            self.solver.assume(if l > 0 { v as i32 } else { -(v as i32) });
            self.solver.assume(if l > 0 { -n } else { n });
        }
        self.stats.calls += 1;
        match self.solver.solve() {
            Status::Unsatisfiable => {
                self.stats.refuted += 1;
                return Some(false);
            }
            Status::Unknown => return None,
            Status::Satisfiable => {}
        }
        for v in 1..self.hidden.len() {
            if self.is_show[v] {
                let (p, n) = (self.solver.val(v as i32) > 0, self.solver.val(self.neg[v]) > 0);
                self.cube[v] = if p { 1 } else if n { -1 } else { 0 };
            } else {
                self.hidden[v] = self.solver.val(v as i32) > 0;
            }
        }
        // Drop the rails no clause needs: a clause with the rail's literal
        // has another literal true in the model.
        for v in 1..self.cube.len() {
            if self.cube[v] == 0 {
                continue;
            }
            let l = if self.cube[v] > 0 { v as i32 } else { -(v as i32) };
            let needed = self.occ[lit_index(l)].iter().any(|&c| {
                !self.clauses[c as usize].iter().any(|&x| x != l && self.model_true(x))
            });
            if !needed {
                self.cube[v] = 0;
            }
        }
        self.stats.cube_sum += self.cube.iter().filter(|&&c| c != 0).count() as u64;
        self.has_cube = true;
        Some(true)
    }

    fn find(&mut self, v: u32) -> u32 {
        let mut r = v;
        while self.parent[r as usize] != r {
            r = self.parent[r as usize];
        }
        let mut x = v;
        while self.parent[x as usize] != r {
            let next = self.parent[x as usize];
            self.parent[x as usize] = r;
            x = next;
        }
        r
    }

    /// The components of the clauses `cls` that the trail leaves unsatisfied.
    fn components(&mut self, cls: &[u32]) -> Vec<Comp> {
        self.epoch += 1;
        let epoch = self.epoch;
        let mut active = Vec::new();
        for &c in cls {
            if self.clauses[c as usize].iter().any(|&l| self.value(l) == 1) {
                continue;
            }
            active.push(c);
            let mut first = 0u32;
            for k in 0..self.clauses[c as usize].len() {
                let l = self.clauses[c as usize][k];
                if self.value(l) != 0 {
                    continue;
                }
                let v = l.unsigned_abs();
                if self.stamp[v as usize] != epoch {
                    self.stamp[v as usize] = epoch;
                    self.parent[v as usize] = v;
                }
                if first == 0 {
                    first = v;
                } else {
                    let (a, b) = (self.find(first), self.find(v));
                    if a != b {
                        self.parent[a as usize] = b;
                    }
                }
            }
        }
        let mut by_root: HashMap<u32, usize> = HashMap::new();
        let mut comps: Vec<Comp> = Vec::new();
        for c in active {
            let first = *self.clauses[c as usize]
                .iter()
                .find(|&&l| self.value(l) == 0)
                .expect("an unsatisfied clause after propagation has a free literal");
            let root = self.find(first.unsigned_abs());
            let i = *by_root.entry(root).or_insert_with(|| {
                comps.push(Comp { clauses: Vec::new(), vars: Vec::new(), has_show: false });
                comps.len() - 1
            });
            for &l in &self.clauses[c as usize] {
                if self.value(l) == 0 {
                    let v = l.unsigned_abs();
                    comps[i].has_show |= self.is_show[v as usize];
                    comps[i].vars.push(v);
                }
            }
            comps[i].clauses.push(c);
        }
        for comp in &mut comps {
            comp.vars.sort_unstable();
            comp.vars.dedup();
        }
        self.stats.max_components = self.stats.max_components.max(comps.len());
        comps
    }

    /// The cube's show variable in `comp` to decide next, the one in the most
    /// of its clauses; `None` when the cube leaves all of `comp` free.
    fn pick(&self, comp: &Comp) -> Option<i32> {
        let mut score: HashMap<u32, u64> = HashMap::new();
        for &c in &comp.clauses {
            for &l in &self.clauses[c as usize] {
                let v = l.unsigned_abs();
                if self.value(l) == 0 && self.is_show[v as usize] && self.cube[v as usize] != 0 {
                    *score.entry(v).or_default() += 1;
                }
            }
        }
        score.into_iter().max_by_key(|&(v, s)| (s, std::cmp::Reverse(v))).map(|(v, _)| v as i32)
    }

    /// The variable of `comp` in the most of its clauses, when it is hidden.
    fn busiest_hidden(&self, comp: &Comp) -> Option<i32> {
        let mut score: HashMap<u32, u64> = HashMap::new();
        for &c in &comp.clauses {
            for &l in &self.clauses[c as usize] {
                if self.value(l) == 0 {
                    *score.entry(l.unsigned_abs()).or_default() += 1;
                }
            }
        }
        let (v, _) = score.into_iter().max_by_key(|&(v, s)| (s, self.is_show[v as usize], std::cmp::Reverse(v)))?;
        (!self.is_show[v as usize]).then_some(v as i32)
    }

    /// The diagram of the projected function of `comp` under the trail. On
    /// entry the trail has a model and the cube at hand agrees with it.
    fn comp(&mut self, comp: &Comp) -> Option<Tdd> {
        let mut key = comp.clauses.clone();
        key.push(u32::MAX);
        key.extend_from_slice(&comp.vars);
        if let Some(g) = self.memo.get(&key) {
            self.stats.hits += 1;
            return Some(g.clone());
        }
        if Instant::now() > self.wall {
            return None;
        }
        self.stats.nodes += 1;
        let picked = self.pick(comp);
        let hidden_pick = if self.mixed && picked.is_some() { self.busiest_hidden(comp) } else { None };
        let g = match picked {
            None => {
                self.stats.tops += 1;
                self.eng.one(self.home)
            }
            Some(_) if hidden_pick.is_some() => {
                let y = hidden_pick.expect("checked");
                // ∃y: the two branches' projected functions, disjoined; the
                // witness's value first, and a ⊤ branch ends it.
                self.stats.hidden_decisions += 1;
                let first = self.hidden[y as usize];
                let mut g = self.eng.zero(self.home);
                for value in [first, !first] {
                    let lit = if value { y } else { -y };
                    let mark = self.trail.len();
                    self.decisions.push(lit);
                    self.assign(lit);
                    let b = self.branch(comp, mark);
                    self.undo(mark);
                    self.decisions.pop();
                    g = self.eng.or(g, b?).ok()?;
                    if g.is_one() {
                        break;
                    }
                }
                g
            }
            Some(x) => {
                let first = self.cube[x as usize] > 0;
                let mut branches: [Option<Tdd>; 2] = [None, None];
                for value in [first, !first] {
                    let lit = if value { x } else { -x };
                    let mark = self.trail.len();
                    self.decisions.push(lit);
                    self.assign(lit);
                    let g = self.branch(comp, mark);
                    self.undo(mark);
                    self.decisions.pop();
                    branches[usize::from(value)] = Some(g?);
                }
                let [g0, g1] = branches;
                let pos = self.eng.literal(self.home, x).ok()?;
                let neg = self.eng.literal(self.home, -x).ok()?;
                self.eng.or(self.eng.and(pos, g1?).ok()?, self.eng.and(neg, g0?).ok()?).ok()?
            }
        };
        self.memo.insert(key, g.clone());
        Some(g)
    }

    /// The diagram below a decision made at trail position `mark` inside
    /// `comp`, excluding the decided literal itself.
    fn branch(&mut self, comp: &Comp, mark: usize) -> Option<Tdd> {
        if !self.propagate(mark) || !self.node_sat()? {
            return Some(self.eng.zero(self.home));
        }
        self.conjoin(&comp.clauses, mark + 1)
    }

    /// The show literals the trail implied from `from` on, conjoined with the
    /// diagrams of the components of `cls` that have a show variable.
    fn conjoin(&mut self, cls: &[u32], from: usize) -> Option<Tdd> {
        let mut g = self.eng.one(self.home);
        for k in from..self.trail.len() {
            let l = self.trail[k];
            if self.is_show[l.unsigned_abs() as usize] {
                g = self.eng.and(g, self.eng.literal(self.home, l).ok()?).ok()?;
            }
        }
        for sub in self.components(cls) {
            if sub.has_show {
                let d = self.comp(&sub)?;
                g = self.eng.and(g, d).ok()?;
            }
        }
        Some(g)
    }
}

/// The weighted projected count of `work` onto `show`, read from the diagram
/// of its projected function. `None` when `wall` passes or the solver stops.
pub(super) fn pwmc_show_first(
    run: &Run<'_>,
    work: &CnfFormula,
    show: &ShowSet,
    weights: &LiteralWeights,
    wall: Instant,
) -> Option<WeightedCount<BigRational>> {
    let started = Instant::now();
    let eng = run.eng;
    let n = work.num_vars() as usize;
    let mut is_show = vec![false; n + 1];
    // The vtree's leaf order: show variables by first occurrence.
    let mut order: Vec<u32> = Vec::new();
    for clause in work.clauses() {
        for lit in &clause.literals {
            let v = lit.var.get();
            if show.contains(lit.var) && !is_show[v as usize] {
                is_show[v as usize] = true;
                order.push(v);
            }
        }
    }
    for v in show.iter_vars() {
        let v = v.get();
        if (v as usize) <= n && !is_show[v as usize] {
            is_show[v as usize] = true;
            order.push(v);
        }
    }
    let mut solver = CaDiCal::new()?;
    if order.is_empty() {
        crate::formula::add_clauses_to_solver(&mut solver, work);
        return match solver.solve() {
            Status::Satisfiable => Some(WeightedCount::Satisfiable(num_traits::One::one())),
            Status::Unsatisfiable => Some(WeightedCount::Unsatisfiable),
            Status::Unknown => None,
        };
    }
    let vtree = Vtree::balanced_over(&order.iter().map(|&v| VarId(v)).collect::<Vec<_>>()).ok()?;
    let home = Home::new(eng.bind_vtree(vtree));
    let mut neg = vec![0i32; n + 1];
    let mut next = n as i32;
    for (v, &s) in is_show.iter().enumerate() {
        if s {
            next += 1;
            neg[v] = next;
            // At most one rail; both prefer false.
            solver.add(-(v as i32));
            solver.add(-next);
            solver.add(0);
            solver.phase(-(v as i32));
            solver.phase(-next);
        }
    }
    let mut clauses: Vec<Vec<i32>> = Vec::with_capacity(work.clauses().len());
    let mut occ: Vec<Vec<u32>> = vec![Vec::new(); 2 * n + 2];
    for clause in work.clauses() {
        let c = clauses.len() as u32;
        let lits: Vec<i32> = clause.literals.iter().map(|l| l.to_dimacs()).collect();
        for &l in &lits {
            occ[lit_index(l)].push(c);
            let v = l.unsigned_abs() as usize;
            solver.add(if is_show[v] && l < 0 { neg[v] } else { l });
        }
        solver.add(0);
        clauses.push(lits);
    }
    let mut walk = Walk {
        eng,
        home: &home,
        wall,
        mixed: std::env::var("TIDIDI_SF_MODE").is_ok_and(|v| v == "mixed"),
        is_show,
        clauses,
        occ,
        val: vec![0; n + 1],
        trail: Vec::new(),
        decisions: Vec::new(),
        solver,
        neg,
        hidden: vec![false; n + 1],
        cube: vec![0; n + 1],
        has_cube: false,
        memo: HashMap::new(),
        parent: vec![0; n + 1],
        stamp: vec![0; n + 1],
        epoch: 0,
        stats: Stats::default(),
    };
    let diagram = run_isolated("[pwmc] show-first", || {
        let units: Vec<i32> = walk.clauses.iter().filter(|c| c.len() == 1).map(|c| c[0]).collect();
        for l in units {
            match walk.value(l) {
                1 => {}
                -1 => return Some(walk.eng.zero(walk.home)),
                _ => walk.assign(l),
            }
        }
        if !walk.propagate(0) || !walk.node_sat()? {
            return Some(walk.eng.zero(walk.home));
        }
        let all: Vec<u32> = (0..walk.clauses.len() as u32).collect();
        walk.conjoin(&all, 0)
    });
    let s = &walk.stats;
    let (nodes, feasible) = match &diagram {
        Some(g) => (g.node_count().to_string(), eng.model_count(g).map_or_else(|_| "?".into(), |c| c.to_string())),
        None => ("-".into(), "-".into()),
    };
    eprintln!(
        "[pwmc] show-first: show {}, vars {n}, clauses {}, feasible {feasible}, SAT calls {}, refuted {}, \
         mean cube {:.1}, walk nodes {}, hidden decisions {}, shared {}, tops {}, max components {}, \
         diagram nodes {nodes}, total {} ms, {}",
        order.len(), walk.clauses.len(), s.calls, s.refuted,
        s.cube_sum as f64 / (s.calls - s.refuted).max(1) as f64,
        s.nodes, s.hidden_decisions, s.hits, s.tops, s.max_components, started.elapsed().as_millis(),
        if diagram.is_some() { "answered" } else { "stopped" },
    );
    let compiled = crate::compile::Compiled { diagram: diagram?, forgotten: 0, peak_pairs: 0 };
    evaluate_weighted_diagram(eng, &compiled, weights)
}
