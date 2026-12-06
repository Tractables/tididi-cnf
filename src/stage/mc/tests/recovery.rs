use super::*;
use tididi::Engine;
use crate::test_support::{self as fixtures, dimacs};

/// Conditioning drops the clauses the unit satisfies, shortens the ones it
/// falsifies a literal of, and takes the forced variables out, renumbering
/// the rest in order.
#[test]
fn condition_takes_the_forced_variables_out() {
    // F = (x1 ∨ x2) ∧ (¬x1 ∨ x3) ∧ (¬x3 ∨ x4 ∨ x5) ∧ (¬x2 ∨ x5): x1 forces x3.
    let f = dimacs(5, &[&[1, 2][..], &[-1, 3], &[-3, 4, 5], &[-2, 5]]);
    let (g, forced) = condition(&f, Literal::pos(VarId::from_dimacs(1))).expect("not UNSAT");
    assert_eq!(forced, 2);
    // x2, x4, x5 are left, as x1, x2, x3: (x2 ∨ x3) ∧ (¬x1 ∨ x3).
    assert_eq!(g, dimacs(3, &[&[2, 3], &[-1, 3]]));
}

#[test]
fn condition_reports_unsat() {
    // F = (x0) ∧ (¬x0)
    let f = dimacs(1, &[&[1], &[-1]]);
    // Force x0 = true → ¬x0 clause becomes empty → UNSAT.
    assert!(condition(&f, Literal::pos(VarId::from_dimacs(1))).is_none());
}

/// A cofactor compile that must not be reached.
fn no_cofactor(_: &Run<'_>, _: &CnfFormula, _: Route) -> Result<Counted, Stopped> {
    unreachable!("no cofactor is compiled here")
}

/// The first compile's count and peak pass through, and the compile answered
/// it.
#[test]
fn recovery_names_the_first_compile() {
    let eng = &Engine::new();
    let config = fixtures::minimal_config();
    let f = dimacs(2, &[&[1]]);
    let first = || Ok((BigUint::from(2u32), 1024usize));
    let got = count_with_recovery(&fixtures::run(eng, &config), &f, first, None, &Route::ALL, no_cofactor).unwrap();
    assert_eq!((got.count, got.peak_pairs, got.answered_by), (BigUint::from(2u32), 1024, AnsweredBy::Compile));
}

/// A count a fallback produced is the fallback's.
#[test]
fn recovery_names_the_fallback_that_answers() {
    let eng = &Engine::new();
    let config = fixtures::minimal_config();
    let f = dimacs(2, &[&[1, 2]]);
    let first = || -> Result<Counted, Stopped> { panic!("the first compile fails") };
    let fallbacks = |_: &Stopped| Some(((BigUint::from(3u32), 0usize), AnsweredBy::SupportEnumeration));
    let got = count_with_recovery(&fixtures::run(eng, &config), &f, first, Some(&fallbacks), &Route::ALL, no_cofactor).unwrap();
    assert_eq!((got.count, got.answered_by), (BigUint::from(3u32), AnsweredBy::SupportEnumeration));
}

/// The fallbacks are told why the first compile failed, and a first compile
/// that stopped at the run's limit ends the count with no fallback.
#[test]
fn the_fallbacks_read_why_the_first_compile_failed() {
    let eng = &Engine::new();
    let config = fixtures::minimal_config();
    let f = dimacs(2, &[&[1, 2]]);
    let seen = std::cell::RefCell::new(Vec::new());
    let fallbacks = |stopped: &Stopped| {
        seen.borrow_mut().push(stopped.clone());
        Some(((BigUint::from(3u32), 0usize), AnsweredBy::UnreducedRetry))
    };
    let run = fixtures::run(eng, &config);
    let memory = Stopped::Memory { refused_bytes: Some(1 << 30), level: None };
    assert!(count_with_recovery(&run, &f, || Err(memory.clone()), Some(&fallbacks), &Route::ALL, no_cofactor).is_some());
    assert!(count_with_recovery(&run, &f, || Err(Stopped::Limit), Some(&fallbacks), &Route::ALL, no_cofactor).is_none());
    assert_eq!(seen.into_inner(), [memory]);
}

/// A count the split assembled is the split's, also when no cofactor
/// reached a compile: here both are refuted by BCP, so the count is 0 and
/// only the first compile ran.
#[test]
fn recovery_names_the_split_when_no_cofactor_compiles() {
    let eng = &Engine::new();
    let config = fixtures::minimal_config();
    let f = dimacs(1, &[&[1], &[-1]]);
    let calls = std::cell::Cell::new(0u32);
    let first = || -> Result<Counted, Stopped> {
        calls.set(calls.get() + 1);
        panic!("the first compile fails")
    };
    let got = count_with_recovery(&fixtures::run(eng, &config), &f, first, None, &Route::ALL, no_cofactor).unwrap();
    assert_eq!((got.count, got.answered_by), (BigUint::ZERO, AnsweredBy::ShannonSplit));
    assert_eq!(calls.get(), 1);
}

/// A compile that gives up without panicking while the run's wall is left
/// fails as a panicking one does: the formula is split, each cofactor is
/// counted as a cofactor's compile, and the sum is the formula's count.
#[test]
fn a_compile_that_gives_up_with_time_left_is_split() {
    let eng = &Engine::new();
    let config = fixtures::minimal_config();
    let f = dimacs(3, &[&[1, 2], &[-1, 3]]);
    let cofactor = |run: &Run<'_>, form: &CnfFormula, _: Route| {
        assert!(run.compile.cofactor, "a cofactor compiles as a cofactor's compile");
        Ok((fixtures::brute_projected_count(form, 0..form.num_vars() as usize), 0))
    };
    let got = count_with_recovery(&fixtures::run(eng, &config), &f, || Err(Stopped::Memory { refused_bytes: None, level: None }), None, &Route::ALL, cofactor).unwrap();
    assert_eq!(got.answered_by, AnsweredBy::ShannonSplit);
    assert_eq!(got.count, fixtures::brute_projected_count(&f, 0..3));
}

/// The split hands each cofactor over without the variables its branch
/// forced, and the counts in the cofactors' smaller spaces sum to the
/// formula's.
#[test]
fn a_cofactor_holds_no_forced_variable() {
    let eng = &Engine::new();
    let config = fixtures::minimal_config();
    // x1 true forces x3 and x4 and leaves x2 free; x1 false forces x2.
    let f = dimacs(4, &[&[1, 2], &[-1, 3], &[-3, 4]]);
    let seen = std::cell::RefCell::new(Vec::new());
    let cofactor = |_: &Run<'_>, form: &CnfFormula, _: Route| {
        seen.borrow_mut().push((form.num_vars(), form.clauses().len()));
        Ok((fixtures::brute_projected_count(form, 0..form.num_vars() as usize), 0))
    };
    let got = count_with_recovery(&fixtures::run(eng, &config), &f, || Err(Stopped::Memory { refused_bytes: None, level: None }), None, &Route::ALL, cofactor).unwrap();
    assert_eq!(seen.into_inner(), [(1, 0), (2, 1)]);
    assert_eq!(got.count, fixtures::brute_projected_count(&f, 0..4));
}

/// The cascade honors the run's wall. With it already past, the count
/// gives up (None) without ever invoking a compile or a Shannon split.
#[test]
fn mc_recovery_honors_past_deadline_without_compiling() {
    let eng = &Engine::new();
    let config = fixtures::minimal_config();
    let f = dimacs(3, &[&[1, 2]]);
    let past = std::time::Instant::now() - std::time::Duration::from_secs(1);
    let run = Run { deadline: Some(past), ..fixtures::run(eng, &config) };
    let calls = std::cell::Cell::new(0u32);
    let first = || -> Result<Counted, Stopped> {
        calls.set(calls.get() + 1);
        panic!("compile forced to fail — must not be reached past the deadline");
    };
    assert!(count_with_recovery(&run, &f, first, None, &Route::ALL, no_cofactor).is_none(), "past-deadline recovery must give up");
    assert_eq!(calls.get(), 0, "past-deadline recovery must not invoke the compile at all");
}

/// The fallbacks re-check the wall immediately before they start, rather
/// than relying on the check made before the first compile: a panicking
/// compile that burned the remaining budget (the OOM case this exists for)
/// must not admit a second full compile. The wall is a second ahead, so the
/// entry check passes and the first compile runs; it waits for the wall to
/// pass before panicking.
#[test]
fn mc_recovery_skips_the_fallbacks_once_the_wall_passes_mid_attempt() {
    let eng = &Engine::new();
    let config = fixtures::minimal_config();
    let f = dimacs(3, &[&[1, 2]]);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
    let run = Run { deadline: Some(deadline), ..fixtures::run(eng, &config) };
    let compile_calls = std::cell::Cell::new(0u32);
    let first = || -> Result<Counted, Stopped> {
        compile_calls.set(compile_calls.get() + 1);
        // An attempt (an OOM, say) that eats the rest of the wall before
        // dying.
        while !deadline_passed(Some(deadline)) {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("compile forced to fail after the wall passed");
    };
    let fallbacks_called = std::cell::Cell::new(false);
    let fallbacks = |_: &Stopped| {
        fallbacks_called.set(true);
        Some(((BigUint::from(1u32), 0), AnsweredBy::UnreducedRetry))
    };
    let _ = count_with_recovery(&run, &f, first, Some(&fallbacks), &Route::ALL, no_cofactor);
    assert_eq!(compile_calls.get(), 1, "the first compile must run exactly once");
    assert!(
        !fallbacks_called.get(),
        "the fallbacks must not start once the wall has passed, \
         even though it was still in the future when the panicking attempt started"
    );
}

/// Once two cofactors at a depth were compiled and more failed than
/// answered, the others at that depth are split without a compile, and the
/// count stays exact. Here a compile of a cofactor with `x1`, `x2` or `x3`
/// still free fails on both routes: both cofactors at depth 1 are compiled,
/// two of the four at depth 2, and the other two are split straight away.
#[test]
fn a_depth_where_compiles_fail_is_split_through() {
    let eng = &Engine::new();
    let config = fixtures::minimal_config();
    // Every clause has x1, x2 and x3 and two of x4..x6, so the split branches
    // on x1, x2, x3 in turn and no cofactor down to depth 3 runs out of clauses.
    let f = dimacs(
        6,
        &[
            &[1, 2, 3, 4, 5],
            &[1, 2, -3, -4, 6],
            &[1, -2, 3, 5, -6],
            &[1, -2, -3, -4, -5],
            &[-1, 2, 3, 4, -6],
            &[-1, 2, -3, -5, 6],
            &[-1, -2, 3, -4, 5],
            &[-1, -2, -3, 4, 6],
        ],
    );
    let compiles = std::cell::RefCell::new(Vec::new());
    let cofactor = |_: &Run<'_>, form: &CnfFormula, _: Route| {
        // A cofactor holds x4..x6 and those of x1..x3 no split fixed.
        let free = form.num_vars() as usize - 3;
        compiles.borrow_mut().push(free);
        (free == 0).then(|| (fixtures::brute_projected_count(form, 0..form.num_vars() as usize), 0)).ok_or(Stopped::Size)
    };
    let got = count_with_recovery(&fixtures::run(eng, &config), &f, || Err(Stopped::Memory { refused_bytes: None, level: None }), None, &Route::ALL, cofactor).unwrap();
    assert_eq!(got.count, fixtures::brute_projected_count(&f, 0..6));
    let compiles = compiles.into_inner();
    let failed = compiles.iter().filter(|&&free| free > 0).count();
    assert_eq!(failed, 2 * (2 + 2), "four cofactors failed on both routes: {compiles:?}");
}

/// The route that answers goes first: here the reduced compile never
/// answers and the compile as it stands always does, so after the first
/// cofactor only the compile as it stands runs.
#[test]
fn the_route_that_answers_goes_first() {
    let eng = &Engine::new();
    let config = fixtures::minimal_config();
    let f = dimacs(3, &[&[1, 2], &[-1, 3], &[2, 3]]);
    let routes = std::cell::RefCell::new(Vec::new());
    let cofactor = |_: &Run<'_>, form: &CnfFormula, route: Route| {
        routes.borrow_mut().push(route);
        (route == Route::AsItStands).then(|| (fixtures::brute_projected_count(form, 0..form.num_vars() as usize), 0)).ok_or(Stopped::Size)
    };
    let got = count_with_recovery(&fixtures::run(eng, &config), &f, || Err(Stopped::Memory { refused_bytes: None, level: None }), None, &Route::ALL, cofactor).unwrap();
    assert_eq!(got.count, fixtures::brute_projected_count(&f, 0..3));
    assert_eq!(routes.into_inner(), [Route::Reduced, Route::AsItStands, Route::AsItStands]);
}

/// The route order by record: the better answers + 1 over compiles + 2
/// first, ties to the order offered. No route is ever dropped: cofactors
/// where both routes fail move the order, and two routes that answer
/// different cofactors both keep running.
#[test]
fn the_route_order_follows_the_record() {
    let (r, a) = (Route::Reduced, Route::AsItStands);
    let tally = Tally { offered: &Route::ALL, ..Tally::default() };
    assert_eq!(tally.route_order(), [r, a], "ties go to the order offered");
    for _ in 0..5 {
        tally.record_routes(&[r, a], None);
    }
    assert_eq!(tally.route_order(), [r, a], "failing together drops neither");
    tally.record_routes(&[r], Some(a));
    assert_eq!(tally.route_order(), [a, r]);
    tally.record_routes(&[a], Some(r));
    assert_eq!(tally.route_order(), [r, a], "both answered once, ties to reduced");
    tally.record_routes(&[r], Some(a));
    tally.record_routes(&[r], Some(a));
    tally.record_routes(&[r], Some(a));
    assert_eq!(tally.route_order(), [a, r], "a fallback that answered stays");

    let single = Tally { offered: &[Route::Reduced], ..Tally::default() };
    for _ in 0..9 {
        single.record_routes(&[r], None);
    }
    assert_eq!(single.route_order(), [r], "the first is always tried");
}
