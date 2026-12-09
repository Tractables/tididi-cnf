# Evaluation

The comparisons measure **tididi-cnf 0.2.0**: three on **all 1,400 MCC
2020–2026 track-1 entries**, with **120 s, one CPU and 30 GiB per instance**,
and one on the 100 private MCC 2026 instances with an hour each. Each
comparison runs every tool on one machine. Repeated formulas share one
measurement: every tool uses the same 1,153 representative inputs, without a
solvability filter. Failed runs remain in each competition set's denominator.

[Interactive plots](https://tractables.github.io/tididi-cnf/evaluation/) ·
[Per-instance data](https://github.com/Tractables/tididi-cnf/tree/evaluation/results) ·
[Measurement details](https://github.com/Tractables/tididi-cnf/blob/evaluation/method.md) ·
[Supplementary data](https://github.com/Tractables/tididi-cnf/tree/evaluation/archive)

Plots show elapsed time horizontally, starting at 200 ms, and completed
instances vertically. Higher is better. The interactive page also offers a
logarithmic time scale.

## Bottom-up decision-diagram compilation

- **BDDs:** FORCE variable and clause orders, then balanced conjunction with
  a static variable order, with an additional CUDD sifting configuration.
- **SDDs:** a FORCE initial vtree, with search disabled (fixed) or enabled
  (dynamic).
- **tididi-cnf:** default preprocessing and portfolio vtree selection and
  original clause order, reading the packages' prepared input; it writes its
  circuit.

Input preparation (decompression, removing comments and task directives) and
BDD/SDD ordering are outside the timer. If FORCE preparation fails, BDDs
retain the original variable numbering and SDD uses its default initial tree. Their diagrams must materialize in memory; tididi-cnf also writes its
circuit. Constant true and false diagrams count as completed.

<!-- evaluation table: generated from results/mcc-track1-2020-2026-dd-compile-120s.csv -->

| Solver | MCC 2020 (200) | MCC 2021 (200) | MCC 2022 (200) | MCC 2023 (200) | MCC 2024 (200) | MCC 2025 (200) | MCC 2026 public (100) | MCC 2026 private (100) | All (1400) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| tididi-cnf | **125** | **84** | **116** | **119** | **78** | **81** | **60** | **50** | **713** |
| BuDDy | 21 | 8 | 27 | 3 | 25 | 20 | 25 | 21 | 150 |
| OxiDD | 20 | 7 | 27 | 3 | 25 | 20 | 25 | 21 | 148 |
| lib-bdd | 18 | 7 | 26 | 3 | 25 | 20 | 25 | 21 | 145 |
| CUDD (static) | 19 | 8 | 26 | 3 | 24 | 19 | 24 | 21 | 144 |
| CUDD (sifting) | 7 | 6 | 25 | 8 | 13 | 10 | 27 | 18 | 114 |
| Sylvan | 17 | 7 | 25 | 3 | 24 | 19 | 24 | 21 | 140 |
| SDD (dynamic) | 9 | 6 | 29 | 11 | 14 | 10 | 22 | 17 | 118 |
| SDD (fixed) | 7 | 3 | 19 | 4 | 12 | 9 | 19 | 19 | 92 |

<!-- end of evaluation table -->

## Logic-circuit compilation

All compilers must write their circuits within the time limit. A separate,
untimed checker reads the circuit, checks variable coverage and compares
available exact model counts. Failed checks count as unsolved; count agreement
alone does not prove Boolean equivalence. An UNSAT answer represents the
constant-false circuit.

D4 and GPMC are labelled by task: **compiler** here, **counter** below.

<!-- evaluation table: generated from results/mcc-track1-2020-2026-logic-compile-120s.csv -->

| Solver | MCC 2020 (200) | MCC 2021 (200) | MCC 2022 (200) | MCC 2023 (200) | MCC 2024 (200) | MCC 2025 (200) | MCC 2026 public (100) | MCC 2026 private (100) | All (1400) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| tididi-cnf | **132** | **85** | **119** | **119** | **78** | **80** | **60** | **50** | **723** |
| Panini | 109 | 60 | 97 | 102 | 57 | 55 | 53 | 41 | 574 |
| D4 (compiler) | 58 | 55 | 98 | 80 | 53 | 49 | 55 | 40 | 488 |
| GPMC (compiler) | 80 | 46 | 92 | 75 | 48 | 47 | 49 | 33 | 470 |
| c2d | 78 | 43 | 67 | 58 | 36 | 31 | 44 | 31 | 388 |

<!-- end of evaluation table -->

## Model counting, two minutes

The baselines are the Ganak and GPMC exact counters submitted to the 2026
competition, running their submitted scripts, and the competition's other two
exact counters built from their public releases: D4 is d4 v1.0.1, and Cara is
Hydra v2.0.1 counting after Arjun 2.7.3's simplification. A solver must
return an exact count within the limit. Completed counts agree with each
other and with tididi-cnf's compiled circuits.

<!-- evaluation table: generated from results/mcc-track1-2020-2026-120s.csv -->

| Solver | MCC 2020 (200) | MCC 2021 (200) | MCC 2022 (200) | MCC 2023 (200) | MCC 2024 (200) | MCC 2025 (200) | MCC 2026 public (100) | MCC 2026 private (100) | All (1400) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| tididi-cnf | **147** | **95** | **145** | **130** | **89** | **96** | **63** | **55** | **820** |
| Ganak | 135 | 89 | 135 | 121 | 77 | 82 | 59 | 49 | 747 |
| D4 (counter) | 108 | 60 | 121 | 86 | 57 | 59 | 53 | 43 | 587 |
| GPMC (counter) | 87 | 50 | 120 | 89 | 55 | 52 | 51 | 38 | 542 |
| Cara | 89 | 36 | 108 | 81 | 50 | 48 | 50 | 38 | 500 |

<!-- end of evaluation table -->

## One hour

This comparison runs the counters of the two-minute comparison on the same
machine, with one hour per instance on the 100 private MCC 2026 instances.
Ganak runs its exact track-1 script here.

<!-- evaluation table: generated from results/mcc-track1-3600s.csv -->

| Solver | MCC 2026 private (100) |
| --- | ---: |
| tididi-cnf | **63** |
| Ganak | 62 |
| D4 (counter) | **63** |
| GPMC (counter) | 55 |
| Cara | 56 |

<!-- end of evaluation table -->

## Measurement setup

The compiler is the
[0.2.0 release](https://github.com/Tractables/tididi-cnf/tree/v0.2.0), built
on each machine from source with its locked dependencies.

The decision-diagram comparison runs on a 20-core Xeon E5-2640 v4 server with
503 GiB of memory, eight instances at a time. The logic-circuit compilers and
the counters run on a 36-core Xeon Gold 5220 server with 503 GiB, twelve
instances at a time, and ten at a time in the one-hour comparison. Each
comparison's tididi-cnf results come from its own machine, so its compile
counts differ between the two compiler comparisons.

In the logic-circuit and counting comparisons, tididi-cnf's time includes
input normalization, preprocessing, vtree selection, compilation and circuit
writing; validation follows timing. Other compilers exclude input
preparation and include process startup, parsing and compilation. Native
BDD/SDD completion and size checks are required; fixed-width counts are not
exact validation.

The 30 GiB limit is an address-space cap. tididi-cnf, BuDDy, OxiDD, lib-bdd
and, in the one-hour comparison, Ganak run under it. The other tools first
ran under another cap (60 GiB for the decision-diagram packages, 16 GiB for
the logic-circuit compilers, 24 GiB for Ganak and GPMC in two minutes, 8 GiB
for GPMC in the hour and for D4 and Cara); such a run counts where the cap
cannot have changed its outcome, and every other run was repeated at 30 GiB.
Versions, commands, the rule for each tool and resource details are in the
linked measurement details.
