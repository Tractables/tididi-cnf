use super::*;
use std::time::{Duration, Instant};

/// A sub-step's policy budget is cut to what is left of the deadline its
/// caller carved out; nothing left is no budget, and no deadline leaves the
/// policy standing.
#[test]
fn a_policy_budget_is_cut_to_the_deadline() {
    let now = Instant::now();
    let in_ms = |ms| Some(now + Duration::from_millis(ms));
    assert_eq!(clamped_to_deadline_ms(300_000, in_ms(176_000), now), Some(176_000));
    assert_eq!(clamped_to_deadline_ms(300_000, in_ms(400_000), now), Some(300_000));
    assert_eq!(clamped_to_deadline_ms(300_000, in_ms(0), now), None);
    assert_eq!(clamped_to_deadline_ms(300_000, Some(now - Duration::from_millis(1)), now), None);
    assert_eq!(clamped_to_deadline_ms(300_000, None, now), Some(300_000));
}

/// A window ends at its own end or at the enclosing deadline, whichever comes
/// first; without a deadline, at its own.
#[test]
fn a_window_never_ends_past_its_deadline() {
    let now = Instant::now();
    let soon = now + Duration::from_secs(20);
    let later = now + Duration::from_secs(30);
    assert_eq!(not_past(later, Some(soon)), soon);
    assert_eq!(not_past(soon, Some(later)), soon);
    assert_eq!(not_past(later, None), later);
}

/// A run without a time limit gives the vtree construction no deadline.
#[test]
fn deadline_none_without_a_wall() {
    assert!(vtree_deadline(None).is_none());
}

/// On a long time limit the construction deadline is its capped share, from
/// now.
#[test]
fn deadline_is_now_plus_budget_when_the_wall_is_long() {
    let before = Instant::now();
    let pd = before + Duration::from_secs(3600);
    let d = vtree_deadline(Some(pd)).expect("wall present");
    let after = Instant::now();
    // A third of the remaining wall, capped at 900 s, from the clock reading
    // taken inside the call.
    assert!(before + Duration::from_secs(900) <= d && d <= after + Duration::from_secs(900));
}

/// The construction deadline never falls past the run's own.
#[test]
fn deadline_never_exceeds_the_program_deadline() {
    // 60 s left: the floor (90 s) would overshoot the wall, so we clamp.
    let pd = Instant::now() + Duration::from_secs(60);
    assert_eq!(vtree_deadline(Some(pd)), Some(pd));
}

/// A run with a time limit preprocesses on vitri's work clock, each phase
/// allowance clamped to the limit; a run with none keeps the wall clock.
#[test]
fn preprocessing_runs_on_the_work_clock_under_a_time_limit() {
    use vitri::config::PreprocessClock;
    assert_eq!(preprocess_clock(Some(120_000)), PreprocessClock::Deterministic { configured_wall_ms: Some(120_000) });
    assert_eq!(preprocess_clock(None), PreprocessClock::WallClock);
}

/// The implied-clause pass keeps the allowance asked for up to a 120 s limit
/// and grows it by the square root of a longer one.
#[test]
fn the_implied_clause_allowance_grows_with_the_root_of_a_limit_past_120_s() {
    assert_eq!(implicates_ms(2_000, None), 2_000);
    assert_eq!(implicates_ms(2_000, Some(30_000)), 2_000);
    assert_eq!(implicates_ms(2_000, Some(120_000)), 2_000);
    assert_eq!(implicates_ms(2_000, Some(480_000)), 4_000);
    assert_eq!(implicates_ms(2_000, Some(3_600_000)), 10_954);
    assert_eq!(implicates_ms(u64::MAX, Some(u64::MAX)), u64::MAX);
}
