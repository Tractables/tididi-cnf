use super::*;
use std::time::{Duration, Instant};

#[test]
fn the_bisect_retry_stops_at_a_quarter_of_the_limit_only_ahead_of_the_unreduced_retry() {
    let now = Instant::now();
    let program = now + Duration::from_secs(100);
    let quarter = now + Duration::from_secs(30);
    assert_eq!(bisect_retry_deadline(Some(120_000), Some(program), true, now), Some(quarter));
    assert_eq!(bisect_retry_deadline(Some(120_000), Some(program), false, now), Some(program));
    assert_eq!(bisect_retry_deadline(Some(3_600_000), Some(program), true, now), Some(program));
    assert_eq!(bisect_retry_deadline(None, None, true, now), None);
}
