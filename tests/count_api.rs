//! `tididi_cnf::count`, the one-call entry: the mode it resolves from the
//! header or takes as given, the count in each task's domain, the record it
//! returns, its refusals, and its agreement with the binary, which makes the
//! same run.

mod common;

use num_bigint::BigUint;
use tididi_cnf::{Count, Error, Limits, Mode, count, parse_dimacs};

use common::BINARY;

fn integer(n: u32) -> Count {
    Count::Integer(BigUint::from(n))
}

/// Run `count_environment_child` alone in a process of its own, with no
/// `VITRI_*` setting but `env`, on `case`: `count` for a run that counts, a
/// variable's name for one refused for it, or `later` for two runs either
/// side of a new setting. Each case starts a process, because changing the
/// test process's environment would race other tests.
fn isolated_count(env: &[(&str, &str)], case: &str) -> std::process::Output {
    let mut child = std::process::Command::new(std::env::current_exe().unwrap());
    child.args(["--exact", "count_environment_child", "--nocapture"]);
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("VITRI_") {
            child.env_remove(name);
        }
    }
    child.envs(env.iter().copied()).env("TIDIDI_TEST_COUNT_ENVIRONMENT", case);
    let output = child.output().expect("the isolated count test runs");
    assert!(output.status.success(), "{env:?}, {case}:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    output
}

/// The child half of [`isolated_count`]: the entry point of the process it
/// starts, which names its case in `TIDIDI_TEST_COUNT_ENVIRONMENT`. Run
/// directly, without that variable, it returns at once and checks nothing.
#[test]
fn count_environment_child() {
    let Ok(expected) = std::env::var("TIDIDI_TEST_COUNT_ENVIRONMENT") else { return };
    let formula = || parse_dimacs("p cnf 2 1\n1 2 0\n".as_bytes()).unwrap();
    if expected == "later" {
        assert_eq!(count(formula(), Some(Mode::Mc), &Limits::default()).unwrap().count(), &integer(3));
        // Safety: this process runs this one test, on one thread.
        unsafe { std::env::set_var("VITRI_BUDGET_MS", "1") };
        let result = count(formula(), Some(Mode::Mc), &Limits::default());
        assert!(matches!(&result, Err(Error::Environment(message)) if message.contains("VITRI_BUDGET_MS")),
            "a setting made after the first run must be checked by the second, got {result:?}");
        return;
    }
    let result = count(formula(), Some(Mode::Mc), &Limits::default());
    if expected == "count" {
        assert_eq!(result.unwrap().count(), &integer(3));
    } else {
        assert!(matches!(&result, Err(Error::Environment(message)) if message.contains(&expected)),
            "expected an environment error naming {expected}, got {result:?}");
    }
}

/// A preprocessing switch set to a value it does not read is refused by name.
#[test]
fn count_environment_rejects_invalid_preprocessing_controls() {
    isolated_count(&[("VITRI_ARJUN_SBVA", "garbage")], "VITRI_ARJUN_SBVA");
}

/// vitri's own time budget, which a run sets from its time limit, is refused
/// rather than ignored.
#[test]
fn count_environment_rejects_an_inert_vitri_budget() {
    isolated_count(&[("VITRI_BUDGET_MS", "1")], "VITRI_BUDGET_MS");
}

/// Every run reads the environment as it is when the run starts.
#[test]
fn count_environment_is_read_by_every_run() {
    isolated_count(&[], "later");
}

/// Asking vitri to export Arjun's learnt clauses, which the compiler does not
/// use, is refused.
#[test]
fn count_environment_rejects_unused_learned_clauses() {
    isolated_count(&[("VITRI_ARJUN_EXPORT_LEARNED_CLAUSES", "1")], "VITRI_ARJUN_EXPORT_LEARNED_CLAUSES");
}

/// The SBVA switch reaches the run: only with it on is the retry without
/// SBVA armed.
#[test]
fn count_environment_honors_sbva_policy() {
    // This formula is coloring-like. Only SBVA On arms the retry that can
    // turn SBVA off, so the diagnostic observes the policy actually in use.
    for (policy, armed) in [("on", true), ("off", false)] {
        let output = isolated_count(&[("VITRI_ARJUN_SBVA", policy)], "count");
        assert_eq!(String::from_utf8_lossy(&output.stderr).contains("no-sbva-retry: armed"), armed,
            "`VITRI_ARJUN_SBVA={policy}`");
    }
}

/// Without a mode, the header decides: `c t mc` is a model count, `c t pmc`
/// with its show line a projected one, `c t wmc` a weighted one in the log
/// domain and `c t pwmc` a projected weighted one, exact.
#[test]
fn the_header_names_the_task() {
    let limits = Limits::default();

    // 1 ∨ 2 ∨ 3: seven of the eight assignments.
    let answer = count("tests/data/mc_header_tiny.cnf", None, &limits).unwrap();
    assert_eq!((answer.mode(), answer.satisfiable()), (Mode::Mc, true));
    assert_eq!(answer.count(), &integer(7));
    assert!(answer.diagram().is_none(), "a model count keeps no diagram");

    // The header comment's count: ten distinct projections on the show set.
    let answer = count("tests/data/pmc_tiny_show.cnf", None, &limits).unwrap();
    assert_eq!((answer.mode(), answer.count()), (Mode::Pmc, &integer(10)));

    // 1 ∨ 2 ∨ 3 with 1 weighed 3/10 and 7/10 and the rest 1 both ways: the
    // eight assignments weigh (3/10 + 7/10)·2·2 = 4 together, and the one
    // that falsifies the clause, ¬1 ¬2 ¬3, weighs 7/10, so 3.3 to the log
    // domain's precision.
    let answer = count("tests/data/wmc_header_tiny_sat.cnf", None, &limits).unwrap();
    assert_eq!(answer.mode(), Mode::Wmc);
    let Count::Log(value) = answer.count() else { panic!("a weighted count is in the log domain: {:?}", answer.count()) };
    assert!((value.log10_abs() - 3.3f64.log10()).abs() < 1e-9 && value.sign == 1, "{value:?}");
    assert_eq!(answer.count().to_string(), "3.2999999999999985e0");

    // Example 4's projection with 1 weighed 0.4 and 0.6 and 2 weighed 0.3 and
    // 0.7: 0.6·0.7 + 0.6·0.3 + 0.4·0.7 = 22/25, exact.
    let answer = count("tests/data/mcc_pwmc_sat.cnf", None, &limits).unwrap();
    assert_eq!(answer.mode(), Mode::Pwmc);
    let Count::Rational(value) = answer.count() else { panic!("a projected weighted count is exact: {:?}", answer.count()) };
    assert_eq!(value, &num_rational::BigRational::new(22.into(), 25.into()));
    assert_eq!(answer.count().to_string(), "22/25");
}

/// A count converts to the nearest `f64` in every domain, and a magnitude
/// beyond its range is infinite, as a large integer's or a log-domain value's
/// can be.
#[test]
fn a_count_converts_to_the_nearest_f64() {
    use tididi::diagram::SignedLog;
    assert_eq!(integer(3).to_f64(), 3.0);
    assert_eq!(Count::Integer(BigUint::from(1u32) << 2000u32).to_f64(), f64::INFINITY);
    assert_eq!(Count::Rational(num_rational::BigRational::new((-1).into(), 4.into())).to_f64(), -0.25);
    assert_eq!(Count::Log(SignedLog::zero()).to_f64(), 0.0);
    let minus_two = Count::Log(SignedLog { ln_abs: 2f64.ln(), sign: -1 }).to_f64();
    assert!((minus_two + 2.0).abs() < 1e-12, "{minus_two}");
    assert_eq!(Count::Log(SignedLog { ln_abs: 1e4, sign: 1 }).to_f64(), f64::INFINITY);
}

/// A mode given explicitly counts a formula without a header, a formula with
/// no header and no mode compiles, and a mode the header contradicts is
/// refused as a usage error before anything runs.
#[test]
fn a_mode_given_overrides_the_default_and_must_agree_with_the_header() {
    let limits = Limits::default();
    // (1 ∨ 2) ∧ (¬1 ∨ 3): 1 forces 3, ¬1 forces 2, and the third is free.
    let formula = || parse_dimacs("p cnf 3 2\n1 2 0\n-1 3 0\n".as_bytes()).unwrap();

    let answer = count(formula(), Some(Mode::Mc), &limits).unwrap();
    assert_eq!((answer.mode(), answer.count()), (Mode::Mc, &integer(4)));

    let answer = count(formula(), None, &limits).unwrap();
    assert_eq!((answer.mode(), answer.count()), (Mode::Compile, &integer(4)));
    let diagram = answer.diagram().expect("a compile answers with its diagram");
    assert_eq!(diagram.model_count().unwrap(), BigUint::from(4u32));
    assert_eq!(answer.stats().tdd_nodes, Some(diagram.node_count() as u64));

    let refused = count("tests/data/mc_header_tiny.cnf", Some(Mode::Wmc), &limits);
    assert!(matches!(&refused, Err(Error::Usage(message)) if message.contains("c t mc")), "{refused:?}");
}

/// A run whose time limit has passed answers nothing, in any mode, not even
/// through a stage that answers without a compile: here a formula with no
/// clauses and one with the empty clause. Expiry is per run, so an unbounded
/// run on the same thread still answers.
#[test]
fn expired_runs_cannot_answer_through_shortcuts() {
    let expired = Limits { time_limit_ms: Some(0), ..Limits::default() };
    for mode in [Mode::Compile, Mode::Mc, Mode::Wmc, Mode::Pmc, Mode::Pwmc] {
        for body in ["p cnf 2 0\n", "p cnf 2 1\n0\n"] {
            let text = if matches!(mode, Mode::Pmc | Mode::Pwmc) {
                format!("c p show 1 0\n{body}")
            } else {
                body.to_owned()
            };
            let input = || parse_dimacs(text.as_bytes()).unwrap();
            let result = count(input(), Some(mode), &expired);
            assert!(matches!(result, Err(Error::Incomplete(_))), "{mode}, {text:?}: {result:?}");
            let answer = count(input(), Some(mode), &Limits::default()).unwrap();
            assert_eq!(answer.satisfiable(), !body.contains("\n0\n"));
        }
    }
}

/// The verdict is the run's, not the count's, and the record says how the
/// run ended.
#[test]
fn the_answer_carries_the_verdict_and_the_record() {
    let answer = count("tests/data/mcc_mc_unsat.cnf", None, &Limits::default()).unwrap();
    assert_eq!((answer.satisfiable(), answer.count()), (false, &integer(0)));
    let stats = answer.stats();
    assert_eq!(stats.mode, Some("mc"));
    assert_eq!(stats.exit_reason, Some("solved"));
    assert_eq!(stats.satisfiable, Some(false));
    assert_eq!(stats.model_count.as_deref(), Some("0"));
    assert_eq!((stats.variables, stats.clauses), (Some(2), Some(4)));
}

/// A model count's compile answers a formula preprocessing leaves whole,
/// without the fallbacks that run after a compile gave up.
#[test]
fn a_model_count_is_answered_by_its_compile() {
    let answer = count("tests/data/random3_40.cnf", Some(Mode::Mc), &Limits::default()).unwrap();
    assert_eq!(answer.count(), &integer(18256));
    assert_eq!(answer.stats().answered_by, Some("compile"));
}

/// A projected record names the show set the count was answered over and the
/// time its counting stages took, whichever stage answered: here the
/// show-set walk, and a split into two components that
/// are compiled one after the other.
#[test]
fn a_projected_record_describes_the_whole_count() {
    let walked = count("tests/data/pmc_tiny_show.cnf", None, &Limits::default()).unwrap();
    assert_eq!(walked.stats().show_vars, Some(3), "Arjun minimized the show set");
    assert!(walked.stats().compile_ms.is_some());
    let split = count("tests/data/pwmc_two_components.cnf", None, &Limits::default()).unwrap();
    assert_eq!(split.count().to_string(), "49/1");
    assert_eq!(split.stats().show_vars, Some(6), "the record kept one component's show set");
}

/// Runs on one thread share nothing: a weighted count in the log domain, then
/// a projected weighted one in exact rationals, then the first again, each
/// with its own domain and its own record.
#[test]
fn runs_on_one_thread_are_independent() {
    let limits = Limits::default();
    let first = count("tests/data/wmc_header_tiny_sat.cnf", None, &limits).unwrap();
    let exact = count("tests/data/mcc_pwmc_sat.cnf", None, &limits).unwrap();
    let again = count("tests/data/wmc_header_tiny_sat.cnf", None, &limits).unwrap();
    assert!(matches!(exact.count(), Count::Rational(_)), "{:?}", exact.count());
    assert_eq!(first.count(), again.count());
    assert_eq!(first.stats().weighted_count_sign, Some(1));
    assert_eq!(exact.stats().mode, Some("pwmc"));
    assert_eq!(exact.stats().weighted_count_sign, None, "a record carried a field from the run before");
}

/// A memory limit lasts as long as the run: when `count` returns, the
/// process's address-space limit is what it was before, so a program that
/// counts keeps its own.
#[test]
fn a_memory_limit_ends_with_the_run() {
    let address_space = || {
        let mut limit = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
        // Safety: `limit` is a valid `rlimit` for `getrlimit` to write into.
        assert_eq!(unsafe { libc::getrlimit(libc::RLIMIT_AS, &mut limit) }, 0);
        (limit.rlim_cur, limit.rlim_max)
    };
    let before = address_space();
    // Below the soft limit, so the run lowers it, and far above what the
    // tests running beside this one map.
    let mib = 1024 * 1024;
    let mem_limit_mb = if before.0 == libc::RLIM_INFINITY { 1 << 20 } else { before.0 / mib - 1 };
    let formula = parse_dimacs("p cnf 2 1\n1 2 0\n".as_bytes()).unwrap();
    let answer = count(formula, Some(Mode::Mc), &Limits { mem_limit_mb, ..Limits::default() }).unwrap();
    assert_eq!(answer.count(), &integer(3));
    assert_eq!(address_space(), before);
}

#[test]
fn a_file_that_cannot_be_read_is_an_input_error() {
    let missing = count("tests/data/no_such_instance.cnf", None, &Limits::default());
    assert!(matches!(&missing, Err(Error::Input(message)) if message.contains("no_such_instance")), "{missing:?}");
}

fn assert_metadata_rejected(meta: tididi_cnf::vitri::cnf::CnfMeta, modes: [Mode; 2], expected: &str) {
    let (formula, _) = parse_dimacs("p cnf 2 1\n1 2 0\n".as_bytes()).unwrap();
    let limits = Limits { time_limit_ms: Some(1_000), ..Limits::default() };
    for mode in modes {
        let result = count((formula.clone(), meta.clone()), Some(mode), &limits);
        assert!(
            matches!(&result, Err(Error::Input(message)) if message.contains(expected)),
            "{mode}: {result:?}",
        );
    }
}

/// Separately constructed metadata must name only the formula's variables.
#[test]
fn formula_metadata_rejects_a_shown_variable_outside_the_formula() {
    use tididi_cnf::vitri::cnf::{CnfMeta, ShowSet};

    let show = ShowSet::from_dimacs_ids(&[3]).unwrap();
    let meta = CnfMeta::from_parts(3, None, Some(show), None).unwrap();
    assert_metadata_rejected(meta, [Mode::Pmc, Mode::Pwmc], "show variable 3");
}

/// A weight valid for a different formula cannot be discarded by the count.
#[test]
fn formula_metadata_rejects_a_weighted_variable_outside_the_formula() {
    use num_rational::BigRational;
    use tididi_cnf::vitri::cnf::{CnfMeta, WeightTable};

    let weights = WeightTable::from_dimacs_pairs([(3, BigRational::new(1.into(), 2.into()))], 3).unwrap();
    let meta = CnfMeta::from_parts(3, None, None, Some(weights)).unwrap();
    assert_metadata_rejected(meta, [Mode::Wmc, Mode::Pwmc], "weight literal 3");
}

/// The binary and the library make one run: the same count on stdout, and
/// the same record field for field, clock and counter readings aside.
#[test]
fn the_binary_answers_as_the_library_does() {
    for (cnf, plain) in [
        ("tests/data/mc_header_tiny.cnf", "model count"),
        ("tests/data/pmc_tiny_show.cnf", "projected model count"),
        ("tests/data/wmc_header_tiny_sat.cnf", "weighted count"),
        ("tests/data/mcc_pwmc_sat.cnf", "projected weighted count"),
    ] {
        let answer = count(cnf, None, &Limits::default()).unwrap();

        let record_path = common::tmp_path(&format!("count_api_{}.json", cnf.replace('/', "_")));
        // `--mem-limit-mb 0` leaves the address space as the library does.
        let output = std::process::Command::new(BINARY)
            .args(["--mem-limit-mb", "0", "--stats", record_path.to_str().unwrap(), cnf])
            .output()
            .expect("the binary runs");
        assert!(output.status.success(), "{cnf}: {}", String::from_utf8_lossy(&output.stderr));
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert_eq!(stdout.trim_end(), format!("{plain}: {}", answer.count()), "{cnf}");

        let record: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&record_path).unwrap()).unwrap();
        let _ = std::fs::remove_file(&record_path);
        let library = serde_json::to_value(answer.stats()).unwrap();
        assert_eq!(without_readings(library), without_readings(record), "{cnf}");
    }
}

/// The pmc shatter stage runs first, on the raw formula, and its components
/// hold only the show variables that occur: a show variable in no clause
/// still doubles the count. Separator {1} leaves (1∨2)(1∨3)(1∨4) as three
/// components; the projection onto {1, 2, 3, 4} has 9 assignments, and the
/// free show variable 5 doubles them.
#[test]
fn a_projected_count_doubles_for_a_show_variable_in_no_clause() {
    let dimacs = "p cnf 5 3\nc t pmc\nc p show 1 2 3 4 5 0\n1 2 0\n1 3 0\n1 4 0\n";
    let formula = parse_dimacs(dimacs.as_bytes()).unwrap();
    let answer = count(formula, Some(Mode::Pmc), &Limits { time_limit_ms: Some(30_000), ..Limits::default() });
    assert_eq!(answer.unwrap().count(), &integer(18));
}

/// A formula over no variables is valid DIMACS with one model, the empty
/// assignment, and none with an empty clause. Every mode counts it; the
/// compile keeps no diagram, which would need a vtree with a leaf.
#[test]
fn a_formula_over_no_variables_is_counted_in_every_mode() {
    for (dimacs, models) in [("p cnf 0 0\n", 1u32), ("p cnf 0 1\n0\n", 0)] {
        for mode in [Mode::Mc, Mode::Compile, Mode::Wmc, Mode::Pmc, Mode::Pwmc] {
            let formula = parse_dimacs(dimacs.as_bytes()).unwrap();
            let answer = count(formula, Some(mode), &Limits { time_limit_ms: Some(30_000), ..Limits::default() })
                .unwrap_or_else(|error| panic!("{mode} on {dimacs:?}: {error}"));
            assert_eq!(answer.count().to_f64(), f64::from(models), "{mode} on {dimacs:?}");
            assert_eq!(answer.satisfiable(), models == 1, "{mode} on {dimacs:?}");
            assert!(answer.diagram().is_none(), "{mode} on {dimacs:?}");
        }
    }
}

/// Whether the run calls `dimacs`, in the mode its header names, satisfiable.
fn satisfiable(dimacs: &str) -> bool {
    let formula = parse_dimacs(dimacs.as_bytes()).unwrap();
    count(formula, None, &Limits { time_limit_ms: Some(30_000), ..Limits::default() }).unwrap().satisfiable()
}

/// A weight of 0 can make a satisfiable formula weigh 0, and the verdict is
/// still that it has a model. Here x1 is forced true and weighs 0, so the
/// projected weighted count is 0. A preprocessing that reads the zero weight
/// as a refutation calls the formula unsatisfiable.
#[test]
#[ignore = "needs the vitri fix that keeps zero weights from reading as a refutation"]
fn a_projected_weighted_count_of_zero_keeps_the_formula_satisfiable() {
    let dimacs = "p cnf 2 2\nc t pwmc\nc p show 1 0\nc p weight 1 0 0\nc p weight -1 1 0\n1 2 0\n1 -2 0\n";
    assert!(satisfiable(dimacs), "the formula has a model (x1 = true)");
}

/// The same for a weighted count, through the Arjun attempt: x8 is forced,
/// so x7 and x2 are false, and ¬x2 weighs 0.
#[test]
#[ignore = "needs the vitri fix that keeps zero weights from reading as a refutation"]
fn a_weighted_count_of_zero_keeps_the_formula_satisfiable() {
    let weights = "c p weight 1 1/2 0\nc p weight -1 1/1 0\nc p weight 2 3/10 0\nc p weight -2 0/1 0\n\
                   c p weight 3 3/10 0\nc p weight -3 2/1 0\nc p weight 4 1/2 0\nc p weight -4 -1/2 0\n\
                   c p weight 5 1/2 0\nc p weight -5 -1/2 0\nc p weight 6 7/10 0\nc p weight -6 -1/2 0\n\
                   c p weight 7 -1/2 0\nc p weight -7 -1/2 0\nc p weight 8 3/10 0\nc p weight -8 2/1 0\n\
                   c p weight 9 1/1 0\nc p weight -9 0/1 0\nc p weight 10 -1/2 0\nc p weight -10 1/1 0\n";
    let dimacs = format!("p cnf 10 3\nc t wmc\n{weights}7 -8 -2 0\n-7 -8 0\n8 0\n");
    assert!(satisfiable(&dimacs), "the formula has a model");
}

/// A record without the fields that read the clock, and without the counts
/// and hashes of the budgeted stages, which move with the time they got.
fn without_readings(record: serde_json::Value) -> serde_json::Value {
    const BUDGETED: [&str; 4] =
        ["vtree_instructions", "budgeted_instructions", "compiled_formulas_hash", "compiled_vtrees_hash"];
    let serde_json::Value::Object(fields) = record else { panic!("a record is an object: {record}") };
    fields
        .into_iter()
        .filter(|(key, _)| !key.ends_with("_ms") && !key.ends_with("_us") && !BUDGETED.contains(&key.as_str()))
        .collect()
}
