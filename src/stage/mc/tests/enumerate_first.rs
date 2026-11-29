use super::*;

fn progress(models: u64, blocking_literals: u64) -> EnumerationProgress {
    EnumerationProgress { models, blocking_literals }
}

const SECOND: Duration = Duration::from_secs(1);

#[test]
fn no_estimate_goes_on_for_the_whole_wall() {
    let given = grant(progress(10, 100), SECOND, 100 * SECOND, None).unwrap();
    assert_eq!((given.extra, given.ceiling), (100 * SECOND, u64::MAX));
    assert!(given.still_fits(10, SECOND, Duration::ZERO));
}

#[test]
fn an_estimate_that_fits_grants_twice_its_time_and_count() {
    // 1,000 models a second, 9,000 left: 9 s, granted 18 s and 20,000 models.
    let given = grant(progress(1_000, 10_000), SECOND, 100 * SECOND, Some(10_000.0)).unwrap();
    assert_eq!((given.extra, given.ceiling), (18 * SECOND, 20_000));
}

#[test]
fn an_estimate_past_a_cap_or_the_wall_stops() {
    let wall = 100 * SECOND;
    assert!(grant(progress(1_000, 10_000), SECOND, wall, Some(3.0 * MAX_MODELS as f64)).is_none());
    // Within the model cap and the wall, but its blocking clauses would pass
    // the literal cap; with short ones it goes on.
    let long = MAX_BLOCKING_LITERALS / 1_000;
    assert!(grant(progress(1_000, long * 1_000), SECOND, 10_000 * SECOND, Some(1_000_000.0)).is_none());
    assert!(grant(progress(1_000, 10_000), SECOND, 10_000 * SECOND, Some(1_000_000.0)).is_some());
    // 1,000 models a second and 199,000 left: 199 s against 100 s.
    assert!(grant(progress(1_000, 10_000), SECOND, wall, Some(200_000.0)).is_none());
    assert!(grant(progress(0, 0), SECOND, wall, Some(10.0)).is_none());
}

#[test]
fn the_second_look_stops_once_the_rate_falls() {
    let given = grant(progress(1_000, 10_000), SECOND, 100 * SECOND, Some(10_000.0)).unwrap();
    // At 1,000 a second, 5,000 left need 5 s of the 10 s left.
    assert!(given.still_fits(5_000, 5 * SECOND, 10 * SECOND));
    // At 500 a second they need 10 s; at 250 a second, 20 s.
    assert!(given.still_fits(5_000, 10 * SECOND, 10 * SECOND));
    assert!(!given.still_fits(5_000, 20 * SECOND, 10 * SECOND));
    // Past the estimate the ceiling decides.
    assert!(given.still_fits(12_000, 100 * SECOND, SECOND));
}
