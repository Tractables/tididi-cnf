//! One run, start to finish: read the instance, resolve the mode, and run it.
//!
//! `solve` is the run. The library's [`crate::count`] calls it with the
//! caller's mode and limits, and the command line, `cli::run_cli`, with what
//! argv set. The phases here are the run's spine — its per-run state and
//! reading the CNF or a vitri bundle (`bundle.rs`) — and the mode dispatch
//! that hands the run to its stage in `crate::stage`. The stage bodies are
//! not here.

mod bundle;

use std::io::BufReader;
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use tididi::Engine;
use vitri::cnf::CnfFormula;

use crate::compile::CompileRun;
use crate::config::{Config, Limits, Mode, Settings};
use crate::frontend::record::Outcome;
use crate::problem::Domain;
use crate::run::{Answer, Failure, Input};
use crate::Error;
use crate::output::{Stats, Verdict, record_compile, record_mc, record_pmc, record_pwmc, record_wmc};
use crate::stage::{
    Run, run_function_bundle, run_function_compile, run_mc_bundle, run_mc_count, run_mc_streaming, run_pmc_bundle,
    run_pmc_count, run_pwmc_bundle, run_pwmc_count, run_wmc_bundle, run_wmc_count,
};

/// Read the DIMACS file at `path` through the one reader
/// ([`crate::parse_dimacs`] → vitri), so a run accepts and refuses exactly
/// what vitri does. Its error already names the offending line and what is
/// wrong with it; the path is prefixed here.
fn read_dimacs(path: &Path) -> Result<(CnfFormula, vitri::cnf::CnfMeta), Error> {
    let shown = path.display();
    let file = std::fs::File::open(path)
        .map_err(|error| Error::Input(format!("could not open {shown}: {error}")))?;
    eprintln!("[input] reading {shown}");
    crate::parse_dimacs(BufReader::new(file))
        .map_err(|error| Error::Input(format!("could not parse {shown}: {error}")))
}

/// The instance as [`parse_input`] read it, and the run's settings for it.
struct Parsed {
    formula: CnfFormula,
    /// The header (`c t` / `c p show` / `c p weight`); `CnfMeta::default()`
    /// for a CNF without one.
    meta: vitri::cnf::CnfMeta,
    /// A bundle's `preprocess.json`, `None` for any other input.
    record: Option<vitri::bundle::PreprocessRecord>,
    config: Config,
    program_deadline: Option<Instant>,
}

/// Start the run's clock, read the instance, resolve the mode, and refuse a
/// setting that mode, or a bundle, makes inert. A directory is read as a
/// vitri bundle: the formula is its `reduced.cnf`, the record its
/// `preprocess.json`, and the config carries its vtree
/// (`Config::input_vtree`).
fn parse_input(
    input: Input,
    mode_flag: Option<Mode>,
    limits: &Limits,
    settings: &Settings,
    mut vitri: vitri::RunConfig,
) -> Result<Parsed, Error> {
    // Validate an explicit spec here, the one point every compile path passes
    // through: some paths never construct a vtree from it and would otherwise
    // ignore a bad one.
    if let Some(spec) = &settings.vtree {
        crate::vtree::validate_vtree_spec(spec)?;
    }

    // The time limit is the total wall from this point.
    let program_start = Instant::now();
    let program_deadline: Option<Instant> = limits
        .time_limit_ms
        .map(|ms| program_start + std::time::Duration::from_millis(ms));

    let (formula, meta, bundle) = match input {
        Input::File(path) if path.is_dir() => {
            let bundle::Bundle { reduced, meta, record, vtree } = bundle::read_bundle(&path)?;
            (reduced, meta, Some((record, vtree)))
        }
        Input::File(path) => {
            let (formula, meta) = read_dimacs(&path)?;
            (formula, meta, None)
        }
        Input::Formula(formula, meta) => {
            // A caller can pair a formula with metadata built for another
            // variable space. Rebuild through vitri's range gate before any
            // stage reads the show set or resolves the weights.
            let meta = vitri::cnf::CnfMeta::from_parts(
                formula.num_vars(),
                meta.declared_track(),
                meta.declared_show_vars().cloned(),
                meta.declared_weights().cloned(),
            )
            .map_err(|error| Error::Input(error.to_string()))?;
            (formula, meta, None)
        }
    };

    // `--mode` and the instance header (`c t`, `c p show`), or a bundle's
    // record, decide the mode; this is the one place it is decided.
    let mode = match &bundle {
        Some((record, _)) => {
            let mode = bundle::bundle_mode(mode_flag, record)?;
            eprintln!("[input] a vitri bundle, preprocessed for mode {mode}");
            mode
        }
        None => Mode::resolve(mode_flag, &meta)?,
    };
    settings.refuse_inert(mode_flag, &meta, mode, bundle.is_some())?;
    vitri.implicates_ms = crate::frontend::request::implicates_ms(
        &vitri,
        std::env::var_os("VITRI_IMPLICATES_MS").is_some(),
        mode,
        settings.vtree.is_some(),
        bundle.is_some(),
    )?
    .map(|ms| crate::budget::implicates_ms(ms, limits.time_limit_ms));

    eprintln!(
        "[input] {} variables, {} clauses",
        formula.num_vars(),
        formula.clauses().len()
    );

    let (record, input_vtree) = bundle.unzip();
    let config = Config::new(limits, settings, vitri, mode, input_vtree);
    Ok(Parsed { formula, meta, record, config, program_deadline })
}

/// A failure before the run's stats record is opened.
fn unrecorded(error: Error) -> Failure {
    Failure { error, stats: None }
}

/// The run: read `input`, resolve its mode from `mode_flag` and the header,
/// and answer that mode under `limits` and `settings`. [`crate::count`] and
/// the binary both come through here.
///
/// The run is one shared execution context: nested limit guards and all
/// component compiles use the same meters and recycled buffers. The
/// allocator's reclamation mode (`crate::mem`) is process-wide and stays eager
/// once a run switches it. The run's memory limit lowers the process's
/// address-space limit before the instance is read, so every route runs under
/// it, and puts the limit back when the run returns.
pub(crate) fn solve(
    input: Input,
    mode_flag: Option<Mode>,
    limits: &Limits,
    settings: &Settings,
) -> Result<Answer, Failure> {
    let vitri = crate::frontend::request::resolve_env_config().map_err(unrecorded)?;
    let _address_space = crate::mem::limit_address_space(limits.mem_limit_mb).map_err(unrecorded)?;
    let context = Arc::new(tididi::Context::new());
    context.run(|eng| solve_on(eng, input, mode_flag, limits, settings, vitri))
}

fn solve_on(
    eng: &Engine,
    input: Input,
    mode_flag: Option<Mode>,
    limits: &Limits,
    settings: &Settings,
    vitri: vitri::RunConfig,
) -> Result<Answer, Failure> {
    // Install the jemalloc-backed memory probes for the duration of the run so
    // every compile sees real address-space pressure.
    let _mem_pressure = eng.limits().edit(|s| {
        s.with_memory_hooks(tididi::limits::MemoryHooks::new(
            crate::mem::preflight_alloc_decay_check,
            crate::mem::mapped_bytes,
            crate::mem::rlimit_as_bytes,
            || crate::mem::preflight_alloc_decay_check(0),
        ))
    });

    // Start the clock, read the instance, resolve the mode.
    let Parsed { formula, meta, record, mut config, program_deadline } =
        parse_input(input, mode_flag, limits, settings, vitri).map_err(unrecorded)?;
    // The library leaves both off by default; on model counting they measured
    // faster together.
    let _counting = eng.limits().edit(|s| {
        let s = s.with_table_clock(Some(crate::budget::instructions_now)).with_merge_clock(Some(crate::budget::instructions_now));
        match config.mode {
            Mode::Mc => s.with_table_regions(Some(tididi::limits::TableRegions::DEFAULT)).with_function_merge(true),
            _ => s,
        }
    });

    // The last point before the mode dispatch, so the record opens knowing the
    // mode and the resolved vtree construction and every mode fills the same
    // one.
    let mut stats = crate::output::open_record(&config, &formula);
    let started_on = std::cell::RefCell::new(None);

    // One engine scope covers the whole mode, including expansion and final
    // count readout. Child attempts may tighten it but cannot extend it. Each
    // mode hands back what it answered, and it is recorded here, once.
    let verdict = with_run_deadline(eng, program_deadline, || {
        config.source_structure_profile = Some(vitri::score::StructureProfile::measure(&formula));
        crate::budget::check_deadline(program_deadline)?;
        let run = Run {
            eng,
            config: &config,
            deadline: program_deadline,
            compile: CompileRun {
                work: Some(&config.vtree_time),
                ..CompileRun::default()
            },
            started_on: &started_on,
        };
        dispatch_mode(&run, &mut stats, formula, &meta, record.as_ref())
    });
    crate::output::close_record(&mut stats, &verdict, &config.vtree_time, started_on.into_inner());
    let t = eng.limits().table_stats();
    if t.roots > 0 {
        eprintln!(
            "c tables roots {} tabulated_pairs {} tabulated_words {} expansions {} expanded_words {} \
             for_operand {} for_sum {} carried {} routed {} folded {} folded_inside {} \
             root_nodes {} root_slots {} reexpanded_pairs {} \
             route_held {} route_held_words {} route_region_words {} route_wide_words {} route_out_words {} \
             table_conjunctions {} tabulation_ins {} expansion_ins {} conjunction_ins {} clock_fails {}",
            t.roots, t.tabulated_pairs, t.tabulated_words, t.expansions, t.expanded_words,
            t.expanded_for_operand, t.expanded_for_sum, t.carried, t.routed, t.folded, t.folded_inside,
            t.root_nodes, t.root_slots, t.reexpanded_pairs,
            t.route_held, t.route_held_words, t.route_region_words, t.route_wide_words, t.route_out_words,
            t.table_conjunctions, t.tabulation_ticks, t.expansion_ticks, t.conjunction_ticks,
            crate::budget::CLOCK_FAILS.load(std::sync::atomic::Ordering::Relaxed)
        );
    }
    let m = eng.limits().function_merge_stats();
    if m.passes > 0 {
        eprintln!(
            "c fmerge passes {} roots {} keyed_pairs {} nodes {} classes {} overflow_roots {} overflow_pairs {} \
             zero_roots {} zero_pairs {} instructions {} clock_fails {}",
            m.passes, m.roots, m.keyed_pairs, m.nodes, m.classes, m.overflow_roots, m.overflow_pairs,
            m.zero_roots, m.zero_pairs, m.ticks, crate::budget::CLOCK_FAILS.load(std::sync::atomic::Ordering::Relaxed)
        );
    }
    match verdict {
        Ok(Verdict { satisfiable, count, diagram }) => {
            Ok(Answer { mode: config.mode, satisfiable, count, diagram, stats })
        }
        Err(error) => Err(Failure { error, stats: Some(Box::new(stats)) }),
    }
}

fn dispatch_mode(
    run: &Run<'_>,
    stats: &mut Stats,
    formula: CnfFormula,
    meta: &vitri::cnf::CnfMeta,
    record: Option<&vitri::bundle::PreprocessRecord>,
) -> Result<Verdict, Error> {
    if let Some(record) = record {
        return answer_bundle(run, stats, formula, record);
    }
    let config = run.config;
    Ok(match config.mode {
        Mode::Pwmc => {
            let problem = crate::problem::Problem::declared(formula, meta);
            record_pwmc(stats, run_pwmc_count(run, problem, meta)?)
        }
        Mode::Pmc => {
            let problem = crate::problem::Problem::declared(formula, meta);
            record_pmc(stats, run_pmc_count(run, problem)?)
        }
        Mode::Wmc => record_wmc(stats, config, run_wmc_count(run, &formula, meta.declared_weights())?),
        // An explicit `--vtree` compiles on that vtree, without the cascade.
        Mode::Mc if config.vtree.is_some() => record_mc(stats, config, run_mc_streaming(run, &formula)?),
        Mode::Mc => record_mc(stats, config, run_mc_count(run, &formula)?),
        Mode::Compile => record_compile(stats, run_function_compile(run, &formula)?),
    })
}

/// The run on a vitri bundle: the mode's compile of the bundle's reduced
/// formula on the bundle's vtree, which nothing preprocesses again, with the
/// record's lift carrying the answer back to the original formula. A compile
/// that gives up is followed by what follows one on an explicit `--vtree`.
fn answer_bundle(
    run: &Run<'_>,
    stats: &mut Stats,
    reduced: CnfFormula,
    record: &vitri::bundle::PreprocessRecord,
) -> Result<Verdict, Error> {
    let config = run.config;
    Ok(match config.mode {
        Mode::Compile => record_compile(stats, run_function_bundle(run, reduced, record)?),
        Mode::Mc => record_mc(stats, config, run_mc_bundle(run, &reduced, record)?),
        Mode::Wmc => record_wmc(stats, config, run_wmc_bundle(run, bundle_outcome(reduced, record)?)?),
        Mode::Pmc => record_pmc(stats, run_pmc_bundle(run, bundle_outcome(reduced, record)?)?),
        Mode::Pwmc => record_pwmc(stats, run_pwmc_bundle(run, bundle_outcome(reduced, record)?)?),
    })
}

/// The problem a bundle's record describes over its reduced formula.
fn bundle_outcome<D: Domain>(reduced: CnfFormula, record: &vitri::bundle::PreprocessRecord) -> Result<Outcome<D>, Error> {
    crate::frontend::record::outcome(reduced, record)
        .map_err(|error| Error::Input(format!("the bundle's preprocess.json does not fit reduced.cnf: {error}")))
}

/// The common dispatch and answer boundary: native stages may finish a step
/// after the deadline, but neither their answer nor their stage-error wrapper
/// may turn whole-run expiry into anything other than an incomplete run.
fn with_run_deadline<T>(
    eng: &Engine,
    deadline: Option<Instant>,
    run: impl FnOnce() -> Result<T, Error>,
) -> Result<T, Error> {
    let _deadline = crate::budget::deadline_scope(eng, deadline);
    crate::budget::check_deadline(deadline)?;
    let outcome = run();
    crate::budget::check_deadline(deadline)?;
    outcome
}

#[cfg(test)]
mod tests;
