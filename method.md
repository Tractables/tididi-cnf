# Measurement details

All four comparisons measure tididi-cnf 0.2.0: three with two minutes per
instance on every MCC 2020–2026 track-1 entry, and one with an hour per
instance on the 100 private instances of 2026, described in its own section
below.

## Inputs and compiler

The primary comparisons contain all 1,400 MCC 2020–2026 track-1 entries,
representing 1,153 formulas. Formula identity uses the signed clause multiset,
declared variable count and task directives. Comments and clause/literal order
do not affect identity. Representative selection prefers an available measured
input, then the first competition key, independently of solve outcomes.
Repeated entries take their representative's status and time.

The compiler is built from commit
[`1f85afd`](https://github.com/Tractables/tididi-cnf/tree/1f85afd) and its
locked dependencies; the
[`v0.2.0`](https://github.com/Tractables/tididi-cnf/tree/v0.2.0) tag differs
from it only in version numbers, dependency lockfiles and the publish
workflow. It is built on each machine from source. Compiling:
`tididi --mode compile --save-tdd <file> --time-limit-ms <remaining-ms>
--mem-limit-mb 30720 <instance>`; counting uses `--mode mc` with
`--time-limit-ms 120000 --mem-limit-mb 30720`. Default simplification and
portfolio vtree selection remain enabled.

In the logic-circuit and counting comparisons, tididi-cnf reads the
competition file; decompression and normalization are inside its 120 s
budget. Normalization removes task directives and comments, preserving
variables, literals and clause order. In the decision-diagram comparison it
reads the same prepared input as the packages, prepared outside its timer, with
`--time-limit-ms 120000`.

## Decision-diagram packages

[bdd-benchmark](https://github.com/SSoelvsten/bdd-benchmark/tree/3c521e16ada406d37ae5f960096a567a41df33b9)
conjoins clauses in a balanced tree. OxiDD 0.11.2 (`9158645e`), CUDD 3.0.0 +
20 commits (`538810a`) and Sylvan 1.9.0 (`8ddb68e3`) use complement edges;
BuDDy (`5aca063a`) and lib-bdd-ffi (`0c9481b4`) use plain BDDs. All use static
orders; CUDD is also measured with dynamic variable-order sifting enabled
after clause construction. Both CUDD configurations use the same prepared
inputs, source revision, machine and resource limits. Sifting time is
included in compilation. The harness activates `CUDD_REORDER_SIFT` for `-R`;
activation is checked on a small input before the suite. The full suite
measures compilation without an additional model-count query.

PySDD 1.0.6 supplies the official SDD CLI: `-r 0` disables vtree
search; the dynamic variant uses its default search settings.

vitri, as vendored in tididi-cnf 0.1.0 (`a0af265`), prepares FORCE
variable/clause orders and initial SDD vtrees outside timing, without
preprocessing the packages' clauses. Failed preparation uses original BDD
variable numbering or the official default SDD initial tree.

## Resources and timing

Every invocation uses one CPU, a 120 s limit and a 30 GiB address-space cap.

- **Decision-diagram comparison:** a 20-core Xeon E5-2640 v4 server with
  503 GiB of memory, eight instances at a time, all tools in one run with
  their instances interleaved. BDD packages and tididi-cnf also receive a
  30 GiB internal budget; SDD has no separate internal setting.
- **Logic-circuit compilers and counters:** a 36-core Xeon Gold 5220 server
  with 503 GiB, twelve instances at a time.

Some tools ran first under another cap: the decision-diagram packages under
60 GiB, the logic-circuit compilers under 16 GiB, Ganak and GPMC under 24 GiB
(Ganak's submitted script fixes its cache at 19,000 MB), d4 and Cara under
8 GiB. Such a run stands for the 30 GiB run only where the cap cannot have
changed it, judged from what the tool reads of its limit:

- Panini, D4, GPMC, c2d, Ganak, d4, Cara and SDD never read the cap; it only
  stops them. A run under a smaller cap that completed or ran out of time is
  the same run at 30 GiB. A 60 GiB run is the same run when its peak
  resident memory stayed within 22.5 GiB, and a 60 GiB run that did not
  complete counts as unsolved.
- CUDD and Sylvan size their tables from the cap. A 60 GiB run is the same
  run when its peak stayed within what both caps leave unchanged: 640 MiB for
  CUDD, 15 GiB for Sylvan.
- tididi-cnf, BuDDy, OxiDD and lib-bdd size their tables or stop from the cap,
  so every one of their runs is at 30 GiB, as is every other tool's run that
  the rules above do not settle, such as one that stopped for memory or with
  an error under a smaller cap.

Time covers process launch through exit: startup, parsing, compilation and
required output writing. The other compilers' input preparation is outside
timing. BDD/SDD diagrams need only materialize in memory. Circuit checking is
outside every compiler's clock.

## Logic compilers and counters

[Panini](https://github.com/meelgroup/KCBox) (KCBox `016924f`),
[D4](https://github.com/crillab/d4v2) (`15eff31`),
[GPMC](https://github.com/System-Verification-Lab/GPMC) (`df1aea7`) and
[c2d](http://reasoning.cs.ucla.edu/c2d/) 2.20 write circuits. Panini, D4 and
GPMC are built from those source commits. GPMC uses d-DNNF mode with
variable elimination disabled to preserve all variables.

Counting uses the exact Ganak and GPMC submissions to the 2026 competition
and their track-1 scripts (Ganak with its `fast-128` script), and d4 and Cara
built from their authors' public sources:

- **d4:** [d4](https://github.com/jm62300/d4) v1.0.1 (`be15f91`), its
  counter built with its pinned [BiPe](https://github.com/jm62300/bipe)
  v1.0.0 (`219cc2a`) and optree v1.0.0 (`051f0fd`), run as `counter -i
  <instance>`.
- **Cara:** [Hydra](https://github.com/Illner/Hydra) v2.0.1 (`da16e7d`),
  the source of Cara, run as `Cara -cs -nsm 3` on the formula simplified by
  [Arjun](https://github.com/meelgroup/arjun) 2.7.3 (`11e203e`), with Arjun's
  multiplier passed through `-mmbf`. Arjun's time counts.

| Tool | SHA-256 |
| --- | --- |
| tididi-cnf, decision-diagram machine | `75fca206c4f52bef1fe88a7c5d107d07f103f7dcc2d33f85f3f1dacad12cd690` |
| tididi-cnf, compiler and counter machine | `a56d351372da56a049300a2e3f95a633d571ef6e041d2c2ac86e1bc5bdf046d4` |
| Panini | `9d12be8d00cf8d215e309ce81c109093850ddc4daf02c30fa72168a5a05509be` |
| D4 | `d17536349948e1d82f78d9caf210cd87b758561e3c514fb7187157f018727cdc` |
| GPMC (compiler) | `dd6f98e2ad94311f38dfe9045c707973808e490c9c1e7a5091353ac697e433c4` |
| c2d | `ba2e7589f508847f1ce21d7310b39d011d6f4ed6b5cd8eff9cf015ba788f71b0` |
| Ganak submission archive | `593eaf97921070040be2a9105b981e98307981ef35e372dd2c32dfd97c9d9ca1` |
| GPMC submission archive | `7b3ee22fcc31bec2ab7d97866fdb6322807384a78d83082507ac49e8c07a2b46` |
| d4 counter | `24f11395b6aa94dab7c86ca6ab4cdda7369dea58b6e6026a269e9bb694c1fb24` |
| Cara | `f1e2f7e30a3d095b9596d67ccd0e9169f18d3111f9c7d1726fb46b717e86d790` |
| Arjun | `8f41a9d0518b82691c24ca82bb242b19199aff088c14d57e434cef0837915157` |

## Validation

Saved circuits must read back with complete variable coverage and agree with
available exact counts, including the compiler's reported count. D4 compilation
reports no count; the checker supplies it, and D4's time excludes the check.
An UNSAT answer is accepted as a constant-false circuit. Disagreement with
independent counts is a failure, even if the circuit agrees with its
compiler: Panini on one instance and c2d on three give counts that tididi-cnf
(compiling and counting) and Ganak refute, and those runs count as unsolved.
Crashes and wrapper failures remain unsolved. BDD/SDD packages must exit
successfully with a nonnegative final size; SDD must also report its node
count and compilation footer. Native fixed-width counts are not treated as
exact evidence. These checks do not establish full Boolean equivalence.

## One hour

The one-hour comparison runs the same tididi-cnf 0.2.0 build as the counting
comparison (`--mode mc`, an hour, `--mem-limit-mb 30720`), the
Ganak and GPMC submissions (Ganak with its exact track-1 script) and the d4
and Cara builds above, on the 100 private MCC 2026 instances, on the 36-core
Xeon Gold 5220 server, ten instances at a time, with one CPU and an hour
each. tididi-cnf and Ganak run under a 30 GiB address-space cap. GPMC, d4 and
Cara first run under 8 GiB; a run that completed or ran out of time there
stands for the 30 GiB run, and every other run is repeated at 30 GiB.
