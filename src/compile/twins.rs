//! Equal components of a split: [`Twins`] says of each component which one
//! before it is the same formula in its own numbering, so that the split
//! compiles or counts that formula once.

use std::collections::HashSet;
use std::hash::{DefaultHasher, Hash, Hasher};

use rustc_hash::FxHashMap;
use tididi::diagram::RationalWeights;
use tididi::vtree::VarId;
use vitri::cnf::CnfFormula;

use crate::vtree::Component;

/// The equal components of one split. Two are equal when they have the same
/// clauses, in any order, over their local variables, and each local variable
/// is forgotten in both or in neither and has the same weights in both. Their
/// implied clauses are not compared: they change no model.
pub(super) struct Twins {
    first: Vec<usize>,
    /// Each formula variable's index among its component's; empty with fewer
    /// than two components.
    local: Vec<u32>,
}

impl Twins {
    /// Compare `components` of `formula`; `forget` and `weights` are the
    /// compile's, over the formula's variables. `same` adds what else two of
    /// them, by index, must share.
    pub(super) fn find<'a>(
        formula: &CnfFormula,
        components: impl Iterator<Item = &'a Component>,
        forget: Option<&HashSet<VarId>>,
        weights: Option<&RationalWeights>,
        same: impl Fn(usize, usize) -> bool,
    ) -> Self {
        let components: Vec<&Component> = components.collect();
        if components.len() < 2 {
            return Twins { first: (0..components.len()).collect(), local: Vec::new() };
        }
        let mut local = vec![0; formula.num_vars() as usize];
        for component in &components {
            for (i, v) in component.local_to_global.iter().enumerate() {
                local[v.idx()] = i as u32;
            }
        }
        let sorted_clause = |ci: usize| {
            let mut clause: Vec<(u32, bool)> =
                formula.clauses()[ci].literals.iter().map(|lit| (local[lit.var.idx()], lit.positive)).collect();
            clause.sort_unstable();
            clause
        };
        let sorted_clauses = |k: usize| {
            let mut clauses: Vec<_> = components[k].clause_indices.iter().map(|&ci| sorted_clause(ci)).collect();
            clauses.sort_unstable();
            clauses
        };
        let variables = |k: usize| {
            components[k].local_to_global.iter().map(|&v| {
                (forget.is_some_and(|f| f.contains(&v)), weights.map(|w| (w.neg_weight(v), w.pos_weight(v))))
            })
        };
        let size = |k: usize| (components[k].local_to_global.len(), components[k].clause_indices.len());
        let equal = |a: usize, b: usize| {
            size(a) == size(b)
                && variables(a).eq(variables(b))
                && same(a, b)
                && sorted_clauses(a) == sorted_clauses(b)
        };
        let mut of_size: FxHashMap<(usize, usize), u32> = FxHashMap::default();
        (0..components.len()).for_each(|k| *of_size.entry(size(k)).or_default() += 1);
        let mut seen: FxHashMap<u64, Vec<usize>> = FxHashMap::default();
        let first: Vec<usize> = (0..components.len()).map(|k| {
            if of_size[&size(k)] == 1 {
                return k;
            }
            // A sum, so that the order of the clauses does not matter: they are
            // sorted only when two components' hashes agree.
            let clauses = components[k].clause_indices.iter().map(|&ci| {
                let mut hasher = DefaultHasher::new();
                sorted_clause(ci).hash(&mut hasher);
                hasher.finish()
            });
            let mut hasher = DefaultHasher::new();
            clauses.fold(0, u64::wrapping_add).hash(&mut hasher);
            variables(k).for_each(|variable| variable.hash(&mut hasher));
            let distinct = seen.entry(hasher.finish()).or_default();
            distinct.iter().copied().find(|&a| equal(a, k)).unwrap_or_else(|| {
                distinct.push(k);
                k
            })
        }).collect();
        let repeated = first.iter().enumerate().filter(|&(k, &first)| first != k).count();
        if repeated > 0 {
            eprintln!("[compile] equal components: {repeated} of {} repeat an earlier one", first.len());
        }
        Twins { first, local }
    }

    /// The first component equal to component `k`: `k` itself when none
    /// before it is.
    pub(super) fn first(&self, k: usize) -> usize {
        self.first[k]
    }

    /// Per component, how many equal it, itself included, when it is the
    /// first of them, and 0 otherwise.
    pub(super) fn copies(&self) -> Vec<u32> {
        let mut copies = vec![0; self.first.len()];
        for &first in &self.first {
            copies[first] += 1;
        }
        copies
    }

    /// The index of the formula variable `v` in its component's
    /// `local_to_global`.
    pub(super) fn local(&self, v: VarId) -> usize {
        self.local[v.idx()] as usize
    }
}

#[cfg(test)]
#[path = "tests/twins.rs"]
mod tests;
