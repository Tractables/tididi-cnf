# Tasks

A run answers one of five tasks, its *mode*. This page says what each one
computes, how a run picks one, and which flags each accepts. `tididi` in the
commands is the built binary, `target/release/tididi`.

## The five modes

A formula `p cnf n m` has *n* variables, numbered 1 to *n*. An assignment
gives each of them a value, and a model is an assignment that satisfies every
clause.

| mode | computes | arithmetic | answer line |
|---|---|---|---|
| `mc` | the number of models | exact integer | `model count: 22` |
| `wmc` | the sum over models of the product of their literals' weights | double precision | `weighted count: 3.2999999999999985e0` |
| `pmc` | the number of assignments to the show variables that some model extends | exact integer | `projected model count: 3` |
| `pwmc` | the sum, over those assignments to the show variables, of the product of their literals' weights | exact rational | `projected weighted count: 22/25` |
| `compile` | a Tree Decision Diagram of the formula over all *n* variables, and its model count | exact integer | `model count: 22` |

Some details of what each count ranges over are easy to miss:

- **Every declared variable counts.** A variable that `p cnf` declares but no
  clause mentions doubles the model count: `p cnf 4 2` over the clauses
  `1 2 0` and `-1 -2 0` has 8 models, not 2.
- **A literal without a weight line weighs `1 - w`** when the other literal
  of its variable has the weight `w`, strictly between 0 and 1, as the
  competition's format defines. Any other weight on one literal alone is
  refused, and a variable with no weight line weighs 1 either way.
  [`input.md`](input.md#weights) has an example of each.
- **The projected weighted count reads only the show variables' weights.**
  A weight on any other variable is ignored.
- **The show set can be empty.** `c p show 0` projects onto no variables, so
  the projected count is 1 for a satisfiable formula and 0 otherwise.
- **A projected mode without a show line** counts over every variable:
  `--mode pmc` on a formula with no `c p show` line answers its model count.
- **The weighted model count is not exact.** It is computed with logarithms
  in double precision, so a count far beyond the range of a floating-point
  number still prints, and its last digits carry rounding error. The
  projected weighted count, and every unweighted count, is exact.
- **Weights can be negative**, so a weighted count can be negative or zero on
  a satisfiable formula. [`output.md`](output.md#the-competitions-output-format)
  shows how the competition's format spells both.

## How a run picks its mode

The instance's header lines declare a mode, as in the model counting
competition's format ([`input.md`](input.md#header-lines)):

- a `c t mc`, `c t wmc`, `c t pmc` or `c t pwmc` line names it;
- a `c p show` line makes the count projected: `c t mc` with a show line is
  `pmc`, and `c t wmc` with one is `pwmc`. A show line with no `c t` line is
  `pmc`;
- an instance with neither is compiled: mode `compile`.

`c p weight` lines declare nothing on their own. A formula with weights and
no `c t` line is compiled, and its weights do not count.

`--mode <compile|mc|wmc|pmc|pwmc>` names the mode on the command line. With no
header, it decides. With a header, it must agree: a mode the header
contradicts is refused rather than answered, and a lone `c p show` line agrees
with `pmc` and `pwmc` only. `--mode mc` and `--mode pmc` also refuse an
instance with `c p weight` lines, which they would ignore, and name the
weighted modes `wmc` and `pwmc` instead; a run that the header alone makes
`mc` or `pmc` reads past the weights. `--mode compile` ignores `c p weight`
lines, since a circuit has no use for them. A vitri bundle
([`input.md`](input.md#a-vitri-bundle)) decides its own mode, the one vitri
preprocessed it for, and `--mode` must agree with it.
`tests/data/mcc_mc_sat.cnf` declares `c t mc`:

```sh
tididi --mode compile tests/data/mcc_mc_sat.cnf
```

Stderr:

```text
[input] reading tests/data/mcc_mc_sat.cnf
error: mode compile contradicts the instance's `c t mc` line, which declares mode mc. Leave the mode unset to answer what the header declares.
```

The run exits with status 2 and prints nothing on stdout.

## Flags each mode accepts

A flag the mode would ignore is refused, with status 2 and a message that
names the flag and what made the run that mode. So is a flag given twice,
whose second value would otherwise replace the first.

| flag | `compile` | `mc` | `wmc` | `pmc` | `pwmc` |
|---|---|---|---|---|---|
| `--vtree <spec>` | yes | yes | refused | yes | yes |
| `--preprocess <none\|full>` | yes | yes | yes | refused | refused |
| `--save-tdd <file>` | yes | refused | refused | refused | refused |

`--output-format`, `--stats`, `--time-limit-ms` and `--mem-limit-mb` apply in
every mode.

- **`--save-tdd`** only makes sense for a compile: a counting run compiles a
  preprocessed formula whose diagram does not carry the reported count. A
  formula over no variables (`p cnf 0 0`) is counted in every mode but has
  no diagram, so `--save-tdd` on it fails after the count.
- **`--preprocess none`** turns off vitri's simplification of the formula
  before the compile; `full`, the default, runs it. The counting cascade of
  `mc` and `wmc` runs Arjun's reduction either way. The projected counts
  always simplify, so they refuse the flag.
- **`--vtree`** names the vtree to compile on.
- **A vitri bundle** refuses `--vtree` and `--preprocess`: it brings the
  formula vitri preprocessed and the vtree vitri built for it.

## Vtrees

A vtree is a binary tree whose leaves are the formula's variables, and the
diagram's shape follows it: on the same formula, one vtree can compile in a
second and another not finish. Without `--vtree`, the run chooses:

- `compile`, `pmc` and `pwmc` build vitri's `portfolio`, which constructs
  several vtrees for the formula and keeps the one that scores best. The
  portfolio scores trees without compiling on them, so a `compile` that runs
  out of memory with time left, builds a conjunction too large for the memory
  limit to be worth finishing, or nears the memory limit with a quarter of
  its time left and has not finished, compiles once more on a second tree; the record's
  `answered_by` is then `bisect-retry`.
- `mc` and `wmc` run the counting cascade: vitri's Arjun preprocessing reduces
  the formula, the portfolio picks a vtree for what is left, and if that
  compile gives up, further stages follow; under `mc` the first, when the
  compile ran out of memory, is the same second tree. Under `mc`, a monotone
  formula, in which every variable occurs in one polarity only, is first
  compiled without Arjun's reduction (`monotone-reduction` when the reduction
  answers after all).

The record's `answered_by` ([`stats.md`](stats.md)) says which stage produced
the count, and [`algorithms.md`](algorithms.md#fallback-stages) gives each
stage's rule and budget.

With `--vtree <spec>`, the run compiles on that construction instead, and a
`compile` that gives up on it has no retry. Under `mc` the formula is
preprocessed and reduced by Arjun as without the flag, the vtree for what is
left is built on `<spec>`, and no stage builds or picks another tree: when
the compile on it gives up, the run has no answer. `wmc` has the
cascade only and refuses the flag. A run on a vitri bundle compiles on the
bundle's vtree the same way, with no retry and no cascade.
`tididi --help` lists every spec and its parameters, and
[vitri's vtree guide](https://github.com/Tractables/vitri/blob/main/docs/vtrees.md)
explains the constructions. `balanced`, `linear`, `reverse-linear` and
`random` ignore the formula's structure; they are there for comparison and
compile far slower than `portfolio` on most formulas.
