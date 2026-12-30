# Algorithms

How the compiler turns a CNF into a diagram. The diagram operations it calls —
clause conjunction, `Engine::and` and reduction — belong to the library, and
[tididi's architecture reference](https://github.com/Tractables/tididi/blob/main/docs/architecture.md)
describes them.

## Vtree-guided bottom-up compilation

Instead of conjoining all clauses at the root (Algorithm 1 from the paper),
each clause is conjoined at the lowest vtree node covering all its variables.
That keeps intermediate TDDs much smaller.

```
1. For each clause, compute its scope = LCA of its variables' vtree leaves
2. Group clauses by scope, and order each group
3. Bottom-up traversal of the vtree:
   - At each internal node t, conjoin child TDDs (from left/right subtrees)
   - Then batch-accumulate clauses scoped to t (see below), or fold them
     once per assignment of a few-variable child (the cofactor step)
4. Return the TDD at the root
```

**Scope**: `clause_scope` (`src/compile/scope.rs`) folds `Vtree::lca` over the
clause's leaves.

**Clause order within a node**: the order of a node's clauses cannot change
what the node conjoins, only the intermediate diagrams of its fold.
`order_group` (`src/compile/scope.rs`) orders each group of more than two
clauses by one of two orders:

- The *proximity tour* starts at the clause with the most variables and
  repeatedly takes the unplaced clause sharing the most variables with the
  last one placed.
- The *completion order* is a greedy over *open* variables: a variable opens
  when a placed clause first mentions it and finishes when its last clause in
  the group is placed and the node is its last scope (the highest scope of a
  clause mentioning it, `last_scope_positions`); one whose last scope is
  higher stays open. The greedy places next the clause that leaves the fewest
  open, ties to the one finishing more, then to the earlier clause. *Pendant*
  clauses, none of whose variables occurs in another clause of the group and
  all of whose variables finish at the node, go last, in group order: the
  open count scores them free, but each couples the node's two sides and
  multiplies the accumulator until its variables are summed out, so placed
  early it enlarges every later step of the fold.

Each order is scored by its open profile, the largest and the summed open
count after each clause. Where some variable finishes at the node, the
completion order replaces the tour only when it is clearly smaller on both
(`COMPLETION_ORDER_MAX_RATIO`, `COMPLETION_ORDER_SUM_RATIO`). The profile is
only a proxy for the diagrams' size, and the margin keeps the tour on
near-ties, where the completion order can score a little smaller and still
build far larger diagrams: bipartite stars of two-literal clauses, where it
opens one side's hubs before it finishes any. Where no variable finishes,
both orders end with every variable open, so the maxima tie and only the
order of touching differs; a smaller sum suffices there. Groups over
`COMPLETION_ORDER_MAX_CLAUSES` keep the tour without computing the
completion order, whose greedy is quadratic in the group.

**Why this is faster**: A clause scoped to a sub-vtree only affects widths
within that subtree, leaving ancestor levels at width 1. The naive
root-scoped approach creates large intermediate TDDs where every clause
inflates every level.

### Batched clause merging

Two extremes for handling local clauses at a vtree node:
- **One-by-one into recursive**: each clause conjoined directly with the
  (large) recursive TDD. Safe, but every clause triggers an expensive
  `Engine::and`.
- **Batch-first**: build a TDD from all local clauses, then conjoin with the
  recursive TDD. Can blow up without the recursive constraints holding it
  down.

- **Batch strategy**: build a small TDD from a batch of clauses (clause ×
  clause operations are cheap), then merge the batch result into the
  accumulator with `merge_batch_into_acc`. Where a batch closes is decided in
  `BatchStop::build_one_batch`:

- **Floor.** A batch folds `BATCH_SIZE` clauses unless it becomes UNSAT, the
  node's clauses run out, or — once the accumulator is wider than
  `UNCAPPED_ACC_WIDTH` — its width passes `BATCH_WIDTH_LIMIT`
  (`batch_width_cap`). A batch the width cap stops never extends: one that
  turns wide before the floor is unlike the absorbed batches that earned the
  extension, and merging it wide into a wide accumulator multiplies the
  product.
- **Pair bound.** Below the floor a batch also closes once it holds more than
  `BATCH_FREE_PAIRS` pairs and more than `BATCH_MERGE_COST_RATIO` times the
  accumulator's: from there the next clause costs more than a merge. Clauses
  that each join a variable of the left child to one of the right triple the
  batch's pairs one by one, and an accumulator too narrow for the width cap
  may rule nearly all of them out.
- **Large floor.** A node whose fold starts from an accumulator of more than
  `BATCH_LARGE_ENTRY_PAIRS` pairs uses `BATCH_LARGE_SIZE` and
  `BATCH_LARGE_WIDTH_LIMIT` as its floor and below-floor cap instead
  (`batch_floor`, fixed for the fold). Each merge into such an accumulator
  costs in proportion to its pairs whether or not the clauses multiply it,
  and the earned extension below only lengthens batches after absorbing
  merges, so a large node whose merges expand would otherwise pay a full
  accumulator merge every `BATCH_SIZE` clauses. The decision reads the
  library's pair total, which caches the result for later batch decisions
  and counts implicit levels without scanning their nodes.
- **Extension.** A merge into a wide accumulator costs time in proportion to
  the accumulator's pairs, nearly independent of the batch, while conjoining
  one more clause costs time in proportion to the batch's pairs. Past the
  floor, a batch keeps folding while the next clause's build cost stays below
  the running per-clause average of its build so far plus its merge
  (`BATCH_MERGE_COST_RATIO` puts an accumulator pair in units of a
  batch-pair conjoin). An extended batch also closes when its width passes
  `BATCH_WIDTH_GUARD` (once the accumulator is wider than
  `UNCAPPED_ACC_WIDTH`) and after a clause that is a marginalize target's
  last mention, so extension never delays a marginalization.
- **Earned extension.** A batch may extend only after the previous merge at
  the same node was absorbing — its unreduced product held at most
  `BATCH_ABSORB_FACTOR` times the accumulator's pairs — and then to at most
  `BATCH_GROWTH` times the clauses of the batch just merged
  (`next_batch_limit`). The first merge that multiplies the accumulator
  sends the node back to floor-sized batches: a node's clauses can turn from
  absorbing to expanding, and one long batch merged across that turn
  multiplies the unreduced product far beyond what the same clauses cost in
  floor-sized merges.

All the constants are in `src/compile/batch.rs`.

**Reduce within the batch**: after each clause conjunction inside the batch,
inner-node twins are contracted (`ReductionPlan::Contract`), so each
successive conjunction works on a smaller input.

**Early exit**: if the batch conjunction becomes UNSAT, the remaining clauses
in the batch are skipped; if the accumulator conjunction becomes UNSAT, the
compile returns early.

### Cofactor step

At an internal node whose smaller child spans at most `COFACTOR_MAX_VARS`
variables `S`, and which has at least `COFACTOR_MIN_CLAUSES` clauses, the
batched fold above is replaced by a fold per assignment of `S`
(`cofactor_step`, `src/compile/cofactor.rs`). Every clause scoped at the node
has literals on both sides, so each merge of the normal fold carries the small
side's structure across the whole of the other child's diagram `R`. Instead,
for each full assignment `a` of `S` that the small child's diagram `L` allows,
the step folds the node's clauses that `a` leaves unsatisfied, with their `S`
literals removed, into a copy of `R` with the same batched fold, shortest
clause first. It drops the branches that come back ⊥ and joins the rest as the
disjunction of `cube(a) ∧ R_a`.

- **When.** Only if neither child's diagram has a marginal level
  (`Tdd::has_marginal_level`). A small child with no diagram yet is the
  constant true, and every assignment is a branch.
- **Why it is exact.** With no marginal level, both children are the exact
  Boolean functions of their variables, and `L` depends on `S` alone. A full
  assignment `a` makes `L` a constant and leaves of the node's clauses exactly
  the unsatisfied ones less their `S` literals, so the disjunction over the
  allowed `a` is `L ∧ R ∧ C_t` itself. Weighted compiles take the step too:
  weight values live only at marginal levels, so the branches carry none, and
  the weights enter when the node's scheduled levels are marginalized
  afterwards.
- **Marginalization.** The branch folds marginalize nothing. Once the
  branches are joined, the step marginalizes the levels the normal fold would
  have summed out inside its merges (`build_marginalize_targets`). Then
  `run_marginalize_at` forgets and marginalizes the node's schedule, as after
  any step.
- **Cost guard.** Each branch costs at least one merge into a copy of `R` plus
  a disjunction in the join. The normal fold merges about once per floor's
  worth of clauses (`batch_floor` at `R`). So the step is taken only when
  `ceil(clauses / floor)` exceeds the number of branches, a test made before
  any fold.

The shortest-first order matters: the shortest clauses constrain a branch
most, so folding them first keeps small the diagram the longer ones meet.

### Independent component compilation

When a CNF decomposes into clause groups sharing no variables, each component
compiles against its own small vtree and the results are joined — avoiding
one identity level per component variable across the full vtree.

`CnfFormula::detect_components` partitions the clauses. Each component
compiles via `compile_component` on a home of its *own*, in its local
variable numbering. The whole home chains the component trees together
(`Vtree::graft`), and each variable in no clause joins it as a free leaf that
doubles the model count. `Engine::transport` moves each component's diagram
onto the whole home, where it sits on the projection of its variables, and
the parts are conjoined pairwise; a conjunction of diagrams over disjoint
variables builds no product. The compiler then runs a full reduction on the
result. A weighted compile weighs the whole home with the formula's table and
each component's home with that table restated in the component's numbering,
so the summed regions of a component move under equal weights.

Components equal in their local numbering are compiled once. `Twins`
(`src/compile/twins.rs`) hashes each component's clauses, forgotten variables
and weights over its local variables and compares them in full on a match; a
component equal to an earlier one, on an equal vtree, takes a copy of that
one's diagram, transported onto its own variables. Implied clauses are left
out of the comparison, since they change no model. Two components that are
equal only after a reordering of their variables are compiled separately.

Components must use independent vtrees: if they shared the full vtree,
rotations during one component's compilation would corrupt sibling TDDs
through stale identity levels and mismatched vtree `Arc`s.

### Marginal TDD levels and peak compile size

[Marginal TDD levels](marginal-tdd-levels.md) has the design: marginal
sub-vtree levels replaced with per-node model counts in `mc` mode, and the
`peak_pairs` measurement.

## Fallback stages

A compile can give up on a vtree that another tree, or another form of the
formula, would compile. These stages take over; the record's `answered_by`
names the one that answered ([`stats.md`](stats.md)).

- **The `compile` tree.** Under `compile`, a large, clause-dense formula that
  splits into independent parts, none of which dominates the split, gets
  vitri's force-directed `force` tree on every part instead of the
  portfolio's pick
  ([vitri's vtree guide](https://github.com/Tractables/vitri/blob/main/docs/vtrees.md)
  gives the rule). On some formulas the diagram outgrows the memory limit on
  the portfolio's pick while another tree compiles in a small fraction of it.
- **Bisection retry** (`bisect-retry`). When a `compile` runs out of memory
  with time left, it compiles once more on vitri's hypergraph bisection,
  `hypergraph-bisect:imbalance=0.40`, unless the portfolio's pick already was a
  `hypergraph-bisect` tree. On some formulas the diagram keeps growing on the
  pick without an apply being refused, so a compile on the pick whose footprint
  has reached 60% of the address-space limit also stops once a quarter of the
  time left at its start remains, and that stop gets the retry too. So does a
  conjunction on the pick that reaches one output pair for every 24 bytes of
  the address-space limit, which stops the compile there however little memory
  the library stores a pair in. The retry builds its tree in the time left, and
  one that cannot finish the tree gives up. Nothing follows the retry. Under
  `mc` the same retry is the first fallback when the first compile runs out of
  memory or stops at its output pairs: it compiles the same formula on the
  bisection, and when another fallback follows it stops after a quarter of the
  time limit, leaving the rest to that fallback. A count's mark grows with the
  compile: it is one pair for every 24 bytes times the share of the clauses
  folded so far, a quarter at least, since an output that is large with most of
  the clauses still to come seldom leads to a count.
- **Monotone reduction** (`monotone-reduction`). Under `mc`, the run asks
  vitri to skip Arjun on a monotone formula, one in which every variable
  occurs in one polarity only: its compile usually answers sooner without the
  reduction. When that compile gives up and the bisection retry, if it ran,
  gave up too, Arjun reduces the formula after all, on the budget vitri
  derives from the time limit, and the reduction, when smaller, is compiled
  up to the run's deadline.
- **Later stages.** Behind a failed compile of Arjun's reduction, `mc`
  tries the bisection retry, the no-SBVA retry and the unreduced retry, in
  that order; behind a failed compile of a formula with no reduction, the
  bisection retry and the monotone reduction. Then it splits the formula on
  a variable.
- **Simplified-formula fallback in `wmc`.** `run_wmc_count` (`src/stage/wmc.rs`)
  spends up to `ARJUN_SHARE` (a quarter) of the remaining time reducing the
  original formula with Arjun and compiling that reduction (`count_reduced`),
  then falls back on a decline or give-up to compiling the BVA- and
  backbone-simplified formula from `wmc_frontend` on the reserved time.
- **Projected fallback cascade in `pmc`.** `compile_projected`
  (`src/stage/pmc.rs`) first runs `projected_compile` under a short deadline of
  a fifth of the time limit, capped at two seconds. When that compile gives up,
  `condition_on_show` (`src/stage/conditioning.rs`) recursively splits on show
  variables and compiles each conditioned branch on its own rebuilt portfolio
  vtree; if conditioning also gives up, `compile_projected` runs one final
  `projected_compile` on the remaining time.
