use super::*;
use std::time::{Duration, Instant};

#[test]
fn a_stage_runs_to_the_run_deadline() {
    let now = Instant::now();
    let program = now + Duration::from_secs(100);
    assert_eq!(stage_deadline(Some(program), now), program);
    assert_eq!(stage_deadline(None, now), now + NO_LIMIT_STAGE_WINDOW);
}

#[test]
fn the_bisect_retry_stops_at_a_quarter_of_the_limit_only_ahead_of_the_unreduced_retry() {
    let now = Instant::now();
    let program = now + Duration::from_secs(100);
    let quarter = now + Duration::from_secs(30);
    assert_eq!(bisect_retry_deadline(Some(120_000), Some(program), true, now), quarter);
    assert_eq!(bisect_retry_deadline(Some(120_000), Some(program), false, now), program);
    assert_eq!(bisect_retry_deadline(Some(3_600_000), Some(program), true, now), program);
    assert_eq!(bisect_retry_deadline(None, None, true, now), now + NO_LIMIT_STAGE_WINDOW);
}
