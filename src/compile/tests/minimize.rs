use super::*;

#[test]
fn recovery_skips_content_twins_even_with_an_adaptive_probe() {
    let mut probe = ContentTwinSchedule::default();
    assert!(matches!(full_reduction(false, None), ReductionPlan::Full(ContentTwinPolicy::Fresh)));
    assert!(matches!(full_reduction(false, Some(&mut probe)), ReductionPlan::Full(ContentTwinPolicy::Adaptive(_))));
    assert!(matches!(full_reduction(true, None), ReductionPlan::Full(ContentTwinPolicy::Skip)));
    assert!(matches!(full_reduction(true, Some(&mut probe)), ReductionPlan::Full(ContentTwinPolicy::Skip)));
}

/// Gate state anchored at a post-minimize size of 1000 pairs, already pruned
/// there.
fn anchored() -> MinimizeGate {
    MinimizeGate {
        size_threshold: (1000.0 * MIN_SIZE_MULT) as usize,
        throttle: ContractThrottle { pairs_floor: Some(1000), ..ContractThrottle::default() },
        ..MinimizeGate::default()
    }
}

/// The fewest pairs that count as grown since [`anchored`]'s prune.
fn grown() -> usize {
    (1000.0 * PRUNE_GROWTH_TRIGGER) as usize + 1
}

/// The expensive tier is due exactly when the diagram's pairs are over the
/// threshold; nodes do not count.
#[test]
fn expensive_tier_is_due_over_the_threshold() {
    let g = anchored();
    let threshold = g.size_threshold;
    assert_eq!(g.decide(10, threshold + 1, None), MinimizeAction::Full);
    assert_eq!(g.decide(10 * threshold, threshold, None), MinimizeAction::PruneOnly);
    // Over a lower threshold without growth since the last prune.
    assert_eq!(MinimizeGate { size_threshold: 900, ..anchored() }.decide(10, 1000, None), MinimizeAction::ContractOnly);
}

/// Prune re-fires on growth of the pairs past the floor, at any threshold;
/// a diagram before its first merge has no floor.
#[test]
fn prune_fires_on_growth_of_pairs() {
    let g = anchored();
    assert!(grown() < g.size_threshold);
    assert_eq!(g.decide(1000, grown(), None), MinimizeAction::PruneOnly);
    assert_eq!(g.decide(1000, grown() - 1, None), MinimizeAction::ContractUnlessThrottled);
    assert_eq!(g.decide(10 * grown(), 1000, None), MinimizeAction::ContractUnlessThrottled);
    assert_eq!(MinimizeGate::default().decide(10, 10, None), MinimizeAction::ContractOnly);
}

/// Where the unnamed nodes are read, a prune is due at their share of the
/// nodes, growth or not, and below it only with some and growth; with none,
/// never.
#[test]
fn unnamed_nodes_decide_the_prune_where_read() {
    let g = anchored();
    let share = (1000.0 * UNNAMED_PRUNE_FRACTION) as usize;
    assert_eq!(g.decide(1000, 1000, Some(share)), MinimizeAction::PruneOnly);
    assert_eq!(g.decide(1000, 1000, Some(share - 1)), MinimizeAction::ContractUnlessThrottled);
    assert_eq!(g.decide(1000, grown(), Some(1)), MinimizeAction::PruneOnly);
    assert_eq!(g.decide(1000, grown(), Some(0)), MinimizeAction::ContractUnlessThrottled);
    assert_eq!(MinimizeGate::default().decide(10, 10, Some(0)), MinimizeAction::ContractOnly);
    assert_eq!(MinimizeGate { size_threshold: 900, ..anchored() }.decide(1000, 1000, Some(share - 1)), MinimizeAction::ContractOnly);
    assert_eq!(g.decide(1000, g.size_threshold + 1, Some(share - 1)), MinimizeAction::Full);
}

/// A diagram's first merge sets its floor, a smaller result lowers it, and
/// growth is judged from there; another diagram's floor is its own.
#[test]
fn the_pairs_floor_is_the_fewest_a_diagram_held() {
    let eng = Engine::new();
    let vtree = tididi::vtree::Home::new(tididi::vtree::Vtree::balanced(6));
    let mut f = eng.clause(&vtree, [1, -4]).unwrap();
    let pairs = f.pair_count();
    let mut g = anchored();
    assert!(pairs < 1000);
    g.adaptive_minimize(&eng, &mut f, false, false).unwrap();
    assert_eq!(g.throttle.pairs_floor, Some(pairs));
    let grown = (pairs as f64 * PRUNE_GROWTH_TRIGGER) as usize + 1;
    assert_eq!(g.decide(10, grown, None), MinimizeAction::PruneOnly);
    let first = g.swap_throttle(ContractThrottle::default());
    assert_eq!(first.pairs_floor, Some(pairs));
    assert_eq!(g.decide(10, grown, None), MinimizeAction::ContractUnlessThrottled);
    let now = f.pair_count();
    g.adaptive_minimize(&eng, &mut f, false, false).unwrap();
    assert_eq!(g.throttle.pairs_floor, Some(now));
}

/// 2022_070's root fold: a scan left a merge so cheap that its own work
/// (2,075,290 units) refused the next scan, of 1,087,383 pairs reduced to
/// 139,258, and the fold's following merge grew to 20.8 million pairs. The
/// work since the scan before (4,855,822) pays for it.
#[test]
fn the_root_fold_weighs_the_work_since_the_scan_before_the_last() {
    let (before, after) = (1_087_383, 139_258);
    let mut g = MinimizeGate { fold_start_work: 1_000, scan_before_work: 1_000, ..MinimizeGate::default() };
    assert_eq!(g.root_scan_work(5_000), 4_000);
    g.note_scan(1_000 + 4_855_822 - 2_075_290);
    assert_eq!((g.scan_before_work, g.fold_start_work), (1_000, 2_781_532));
    let now = 1_000 + 4_855_822;
    assert_eq!(g.root_scan_work(now), 4_855_822);
    assert!(!g.root_scan_pays(now - g.fold_start_work, before, after));
    assert!(g.root_scan_pays(g.root_scan_work(now), before, after));
    g.note_scan(now);
    assert_eq!(g.root_scan_work(now + 10), 2_075_300);
}
