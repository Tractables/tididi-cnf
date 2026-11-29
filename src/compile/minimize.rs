//! The compiler's minimize: every reduction it asks `Engine::reduce` for, and
//! the gate ([`MinimizeGate`]) that picks among them after each merge from the
//! result's pairs and their growth since the diagram's last prune, with the
//! contract-effectiveness throttle.
//!
//! Every reduction the compiler runs is built here, so a cofactor's compile
//! skips the content-twin scan in each of them.

use tididi::{Engine, OperationError};
use tididi::diagram::Tdd;
use tididi::limits::LimitConfig;
use tididi::reduce::{ContentTwinPolicy, ContentTwinSchedule, ReductionPlan};

use super::gate_size;

/// The full reduction, scanning content twins on `probe`'s schedule, or on
/// every call without one; a cofactor's compile skips the scan
/// (`skip_content_twins`, see [`CompileRun::cofactor`](super::CompileRun::cofactor)).
pub(crate) fn full_reduction(skip_content_twins: bool, probe: Option<&mut ContentTwinSchedule>) -> ReductionPlan<'_> {
    let twins = if skip_content_twins {
        ContentTwinPolicy::Skip
    } else {
        probe.map_or(ContentTwinPolicy::Fresh, ContentTwinPolicy::Adaptive)
    };
    ReductionPlan::Full(twins)
}

/// The full reduction, with the stop rules off; `skip_content_twins` as
/// [`full_reduction`] takes it. Canonical only without a marginal level: with
/// one, the content-twin scan makes the result depend on where scans fell
/// between the conjunctions that built the diagram.
///
/// An allocation refused here is the end of this compile: the diagram is whole
/// but cannot be reduced, so the caller gives up and the binary reports it as
/// an out-of-memory run.
pub(crate) fn minimize_full(eng: &Engine, tdd: &mut Tdd, skip_content_twins: bool) -> Result<(), OperationError> {
    // This entry has nowhere to report a cut, so a reduce-walk poll firing
    // inside it would turn a budget expiry into a give-up the caller cannot
    // tell from a real allocation refusal. The whole axis goes, conditional
    // bound and schedule included — clearing the wall alone leaves a rope armed
    // by an enclosing step in force here.
    let _shield = eng.limits().edit(LimitConfig::without_stop_rules);
    eng.reduce(tdd, full_reduction(skip_content_twins, None))
}

/// Fallible prune (+ marginal-slot compaction) without contraction.
fn minimize_prune_only(eng: &Engine, tdd: &mut Tdd) -> Result<(), OperationError> {
    eng.reduce(tdd, ReductionPlan::Prune)
}

/// Fallible inner-node twin contraction only.
pub(crate) fn minimize_contract_only(eng: &Engine, tdd: &mut Tdd) -> Result<(), OperationError> {
    eng.reduce(tdd, ReductionPlan::Contract)
}

/// After a full minimize, the size threshold is this multiple of the
/// diagram's pairs. Pairs, as for [`PRUNE_GROWTH_TRIGGER`]: on mc 2023_089 a
/// node threshold missed by 2% the contraction that keeps the next merge
/// within memory on a diagram that stores no pass-through nodes.
const MIN_SIZE_MULT: f64 = 1.1;

/// A prune is due once a diagram's pairs have grown past this multiple of the
/// fewest it held since its last prune (its throttle's `pairs_floor`), unless
/// its unnamed nodes are read. Pairs, not nodes: a diagram that stores no
/// pass-through nodes holds fewer nodes for nearly the same pairs, and on mc
/// 2023_089 a node rule missed by 3% the prune that keeps the next merge
/// within memory. The fewest, not those the prune left: a sum-out removes
/// the pairs of the levels it makes marginal. The diagram's own, not the
/// last pruned one's: the folds of other nodes interleave diagrams of a few
/// pairs with an accumulator of millions.
const PRUNE_GROWTH_TRIGGER: f64 = 1.05;

/// On a diagram of at least [`UNNAMED_PRUNE_MIN_NODES`] nodes whose unnamed
/// nodes the library counts ([`Engine::unnamed_nodes`]), a prune is due when
/// they are at least this share of its nodes, or when there are some and the
/// diagram grew as the growth rule asks: a few unnamed nodes can hold a
/// large subtree only they reach. With none, no prune is due. Below that
/// size the growth rule decides: there a prune costs about its per-level
/// walk whatever it removes, and the share fired on diagrams the growth
/// rule left alone.
const UNNAMED_PRUNE_FRACTION: f64 = 0.02;
const UNNAMED_PRUNE_MIN_NODES: usize = 4096;

// The contract throttle: when the median fraction of nodes the last few
// contractions removed is below a floor, the next few contractions the gate
// would run below the size threshold are skipped.

/// How many recent contractions the throttle's median is taken over; even,
/// so the median is the mean of the middle two.
const CONTRACT_HISTORY_SIZE: usize = 4;
const _: () = assert!(CONTRACT_HISTORY_SIZE.is_multiple_of(2));
/// The median fraction of nodes removed below which contraction is
/// throttled.
const CONTRACT_MIN_REMOVAL_FRACTION: f64 = 0.005;
/// How many contractions a throttle skips.
const CONTRACT_SKIP_COUNT: usize = 4;
/// How much a diagram may grow past the size its last contraction ran on
/// before its own throttle runs a contraction whatever its ring says. A
/// diagram's ring refills only from its own contractions, so without this a
/// ring of empty removals skipped every later contraction while a diagram
/// grew from 2,000 to 196,000 nodes. The wrong skips measured came at 1.8
/// times the measured size and above, where contractions removed 4 to 60%;
/// at 1.17 and 1.22 times, contractions removed 0.03% and 4.7% of diagrams
/// of 1.35M and 0.6M nodes for about 0.1 G each.
const OWN_SKIP_MAX_GROWTH: f64 = 1.5;
/// The work units per node of a contraction that walked its whole diagram
/// rather than the levels a merge touched. Such walks measured 1.9 to 2.0
/// units per node; incremental contractions stayed under 1.0, and ones that
/// removed a third or more of a diagram reached 1.64.
const CONTRACT_WALK_WORK_PER_NODE: f64 = 1.5;
/// The smallest diagram whose walk arms the gate's walk skip. A walk of an
/// 8,000-node diagram cost 2 M instructions, and the contractions its skip
/// then dropped would have removed 5 to 29% of their diagrams.
const WALK_SKIP_MIN_NODES: usize = 1 << 16;
/// The largest diagram, in pairs, on which the shared throttle skips no
/// contraction once the diagram has grown past [`OWN_SKIP_MAX_GROWTH`] times
/// the size its own last contraction ran on, or, before it had one, the
/// diagram the shared ring last measured. Its skips without that bound left a
/// fold's result of 1.68 M nodes that a contraction takes to 75,000; on
/// diagrams of over 20 M pairs the bound's contractions cost 1.4 G
/// instructions each and removed 1%. Measured against the shared ring alone,
/// whose last sample is often a diagram of a few hundred nodes folded between
/// a large one's merges, it contracted diagrams of 330,000 to 400,000 nodes
/// that had grown under 1.2 times since their own last contraction, for 0.005
/// to 0.6% of their nodes.
const SHARED_GROWTH_MAX_PAIRS: usize = 1 << 22;

/// The work units per pair of its result from which a fold's last merge scans
/// content twins whatever the gate and the schedule say. On model counting
/// instances, the folds a scan paid off on had spent 10 to 570 units per pair
/// and those it did not at most 9.3; 16 keeps a margin above the latter.
const SCAN_FOLD_WORK_PER_PAIR: u64 = 16;

/// The pairs [`MinimizeGate::fold_paid_for_scan`] adds to a result's own for
/// what a full reduction costs whatever the diagram's size. The reduction
/// walks every level: on model counting instances one of a diagram of 1 to 3
/// nodes cost 240 to 300 instructions per level, and a fit of the reductions'
/// instructions to their pairs gave about 330,000 plus 370 per pair, about
/// what 900 pairs cost.
const SCAN_FIXED_COST_PAIRS: u64 = 900;

/// The fraction of nodes below which a scan [`SCAN_FOLD_WORK_PER_PAIR`] forced
/// counts as wasted and doubles the work per pair the next one needs. On small
/// count diagrams the test holds at nearly every fold end while the scans
/// remove under 0.1% of the nodes.
const SCAN_MIN_REMOVAL_FRACTION: f64 = 0.01;

/// The fraction of nodes under which a scan [`SCAN_FOLD_WORK_PER_PAIR`] forced
/// where the gate decided on less than a full reduction leaves the gate's
/// anchors as that decision would have. Re-anchoring on such scans moved the
/// gate's later reductions: 12% to 45% removed on model counting instances
/// cost 0.4% to 2.4% of their instructions, while a scan that removed two
/// thirds of a 250,000-node diagram had to re-anchor.
const SCAN_KEEP_ANCHORS_FRACTION: f64 = 0.5;

/// The most pairs a merge inside a fold may hold and still scan content twins
/// when the gate decides on a full reduction. On a model counting instance
/// such scans, mostly on 5,000 to 50,000 pairs, removed most of the nodes
/// and kept the fold's next conjunctions small: skipping them cost 31%. On
/// others, scans of 450,000 to 1.4 million pairs left the fold's end with
/// more pairs than the fold-end scan alone and cost 1.4% and 4.4%.
const MID_FOLD_SCAN_MAX_PAIRS: usize = 1 << 17;

/// The most nodes the reduced result of a summed-out merge inside a fold may
/// hold for the merge to scan a copy of it, when the merge held more than
/// [`MID_FOLD_SCAN_MAX_PAIRS`] and the fold's work pays for a scan
/// ([`MinimizeGate::fold_paid_for_scan`]). The copy is kept only when the
/// scan left at most a quarter of the nodes. Kept scans on model counting
/// instances had removed 80 to 98% of the nodes; scans that removed 8 to 63%
/// left the fold's end larger, and so did the merges of a sample kept in
/// place (one instance 1.1%). The bound caps what a discarded copy costs.
const MID_FOLD_SAMPLE_MAX_NODES: usize = 65_536;

/// The share of its sampled pairs twins must hold for the scan of a
/// [`MID_FOLD_SAMPLE_MAX_NODES`] copy to go on past the sample
/// ([`ContentTwinPolicy::Sampled`]); a copy whose scan stopped there is
/// discarded. The samples of kept copies found 55 to 95%, of discarded ones
/// none to 56%.
const MID_FOLD_SAMPLE_MIN_YIELD: f64 = 0.3;

/// The most doublings [`SCAN_MIN_REMOVAL_FRACTION`] and
/// [`SCAN_GROWTH_MIN_REMOVAL_FRACTION`] apply.
const SCAN_MAX_BACKOFF: u32 = 16;

/// The pairs from which a content-twin scan the library's schedule calls for
/// (one the gate did not force) is weighed by the pairs it will remove: the
/// scan costs 150 to 450 instructions per pair. Below it the node schedule
/// alone decides.
const COSTLY_SCAN_MIN_PAIRS: usize = 1 << 23;

/// The pairs per node from which such a scan is skipped, which predicts its
/// yield before one has run. A content twin has the same pairs as its twin,
/// so where nodes average hundreds of pairs the twins found are mostly small
/// nodes: on a model counting instance, scans on 387 to 1,231 pairs per node
/// removed 0 to 1.7% of the pairs (the first, 79% of the nodes, cost 29 G
/// instructions), while scans that removed 15 to 90% of the pairs ran on at
/// most 230. After such a scan that removed [`SCAN_MIN_PAIR_YIELD`] of its
/// pairs the yield of the last one decides instead: on another instance, the
/// skipped scans of 82 and 272 million pairs at 330 to 350 pairs per node,
/// after one that removed half of its pairs, would have removed 87 and 95%.
const SCAN_MAX_PAIRS_PER_NODE: usize = 256;

/// The share of its pairs the last such scan's full reduction must remove for
/// the next one at [`SCAN_MAX_PAIRS_PER_NODE`] or more to run.
const SCAN_MIN_PAIR_YIELD: f64 = 0.1;

/// The growth in nodes, over the diagram the last such scan ran on, under
/// which such a scan under [`SCAN_MAX_PAIRS_PER_NODE`] is skipped, whatever
/// the library's schedule says. On a
/// model counting instance a scan of 306 million pairs, 1.3 times the nodes
/// of the scan before it, removed a third of the pairs for 196 million work
/// units more than the reduction without it and saved nothing later.
const COSTLY_SCAN_MIN_GROWTH: usize = 3;

/// The pairs, counted at the scan after the reduction before it, from which
/// a scan the gate forces at a fold's end first merges the bottom levels
/// holding a thirty-second of the pairs and stops there unless the twins it
/// found held [`SCAN_SAMPLE_MIN_YIELD`] of their pairs
/// ([`ContentTwinPolicy::Sampled`]). Under it the sample is a poor guide: on
/// model counting instances, scans of 60,000 to 90,000 pairs whose samples
/// held no twins removed 23 to 71% of their pairs, and one of 410,000 pairs
/// (4.1 million before the reduction) whose sample found 1.2% removed 26%.
const SCAN_SAMPLE_MIN_PAIRS: usize = 1 << 19;

/// The share of a forced scan's sampled pairs its twins must hold for the
/// scan to go on. On model counting instances, forced scans of 0.6 to 10
/// million pairs whose samples found 15 to 76% removed 5 to 47% of their
/// pairs; one whose sample found 2.8% removed 6% of 6.9 million pairs for
/// 1.6 G instructions, and three whose samples found none removed nothing.
const SCAN_SAMPLE_MIN_YIELD: f64 = 0.05;

/// The growth in pairs, over what the last scan on a diagram's lineage left,
/// from which a fold's end outside the root's fold where no scan ran scans
/// anyway. Only pairs added since that scan can be removed, and the gate's
/// other bars read nodes, which a diagram can keep while its pairs grow: on
/// a model counting instance the nodes stayed near 0.8 million while the
/// pairs per node went from 22 to 90, and the declined scan at 8.1 times
/// removed 54% of 13.4 million pairs for 40% of the run's instructions.
/// Measured on model counting instances, scans at 2.70 and 3.06 times paid,
/// at 2.36, 2.09 and 2.06 times they did not.
const SCAN_GROWTH_MIN_RATIO: f64 = 2.5;

/// The pairs under which [`SCAN_GROWTH_MIN_RATIO`] does not apply.
const SCAN_GROWTH_MIN_PAIRS: usize = 1 << 17;

/// The fraction of pairs below which a scan [`SCAN_GROWTH_MIN_RATIO`] admitted
/// doubles the ratio the next one needs; one that removes more restores it.
/// The ratio bounds what a scan can remove only from above: on a model
/// counting instance two such scans at 3.1 and 2.6 times removed under 1%
/// each, for 5% of the run's instructions, while the ones that paid removed
/// 8 to 91%.
const SCAN_GROWTH_MIN_REMOVAL_FRACTION: f64 = 0.05;

/// The work units per pair of the diagram from which the work estimated to be
/// left after a scan the gate did not force, of at least
/// [`COSTLY_SCAN_MIN_PAIRS`] pairs, lets it run: the fold's work so far per
/// clause it folded, times the clauses scoped to the node's ancestors. A
/// diagram's scan saves only on the conjunctions still to come on its path to
/// the root. On model counting instances, scans of 44 and 238 million pairs
/// at 2.3 and 3.8, with under a fifth of their own cost left in the run after
/// them, lost 29% and 63%, while scans of 10 to 122 million pairs at 7.3 to
/// 25 paid or moved their run under 2%. From [`LATE_SCAN_MIN_PAIRS`] the bar
/// is [`LATE_SCAN_WORK_PER_PAIR_LARGE`].
const LATE_SCAN_WORK_PER_PAIR: u128 = 5;

/// The pairs from which [`LATE_SCAN_WORK_PER_PAIR_LARGE`] applies.
const LATE_SCAN_MIN_PAIRS: usize = 1 << 27;

/// [`LATE_SCAN_WORK_PER_PAIR`] for a diagram of at least
/// [`LATE_SCAN_MIN_PAIRS`] pairs, where a scan that does not pay costs tens of
/// G instructions. Scans of 160, 238 and 306 million pairs at 6.4, 3.8 and 8.6
/// lost (the run with the first two scanned took 1.9 times the one with
/// neither); scans of 258 and 287 million pairs at 17.5 and 28 paid
/// (skipping the first cost its run 21%).
const LATE_SCAN_WORK_PER_PAIR_LARGE: u128 = 12;

/// The clause counts a fold's step gives the gate for [`LATE_SCAN_WORK_PER_PAIR`].
#[derive(Clone, Copy, Debug)]
pub(crate) struct FoldClauses {
    /// The clauses scoped to the folding node.
    pub(crate) own: usize,
    /// The clauses scoped to its strict ancestors, which later folds conjoin.
    pub(crate) ahead: usize,
}

/// What the gate decided this call. Each variant maps onto a minimize variant.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum MinimizeAction {
    /// Over the size threshold and grown since the last prune: the full
    /// reduction (prune, inner and leaf twin contraction, content twins).
    Full,
    /// Under the threshold, grown since the last prune: prune only.
    PruneOnly,
    /// Over the threshold, not grown since the last prune: inner-node twin
    /// contraction only.
    ContractOnly,
    /// Under the threshold and not grown: inner-node twin contraction, unless
    /// the throttle finds recent contractions removed too little.
    ContractUnlessThrottled,
}

/// Skips contractions while the recent ones on a diagram removed too little,
/// and holds the diagram's floor for the prune's growth rule.
#[derive(Clone, Default)]
pub(crate) struct ContractThrottle {
    /// The fractions of nodes the last `CONTRACT_HISTORY_SIZE` contractions
    /// removed, a ring written at `cursor`.
    history: [f64; CONTRACT_HISTORY_SIZE],
    /// Whether every slot of `history` holds a sample taken since the
    /// throttle was last rearmed.
    full: bool,
    cursor: usize,
    /// How many more contractions the throttle skips.
    skip_remaining: usize,
    /// Whether `history` has been full once on this diagram. Until then the
    /// gate's shared throttle decides its contractions.
    warm: bool,
    /// The pair count of the diagram when the step that made it ended.
    pub(crate) pairs: usize,
    /// The node count of the diagram the last recorded contraction ran on.
    recorded_nodes: usize,
    /// Whether the next contraction runs whatever `history` says
    /// ([`Self::reopen`]).
    trial: bool,
    /// The fewest pairs the diagram held at a merge since its last prune,
    /// the prune's result included; `None` before its first merge
    /// ([`PRUNE_GROWTH_TRIGGER`]).
    pairs_floor: Option<usize>,
    /// The pairs the diagram held after the last reduction on its lineage in
    /// which a content-twin scan ran, also when the scanned copy was
    /// discarded; 0 before any ([`SCAN_GROWTH_MIN_RATIO`]).
    scan_left: usize,
}

impl ContractThrottle {
    /// Append the removal fraction of a contraction of a diagram of `nodes`
    /// nodes to the ring buffer.
    fn record(&mut self, fraction: f64, nodes: usize) {
        self.recorded_nodes = nodes;
        if self.trial {
            self.trial = false;
            if fraction >= CONTRACT_MIN_REMOVAL_FRACTION {
                self.full = false;
                self.cursor = 0;
            }
        }
        self.history[self.cursor] = fraction;
        self.cursor = (self.cursor + 1) % CONTRACT_HISTORY_SIZE;
        if self.cursor == 0 {
            self.full = true;
            self.warm = true;
        }
    }

    /// Forget the recent removal fractions and let the next merges contract
    /// until the ring refills. Called after a full reduction, whose prune may
    /// have uncovered twins.
    fn rearm(&mut self) {
        self.skip_remaining = 0;
        self.full = false;
        self.cursor = 0;
    }

    /// Let the next contraction run after a full reduction, whose prune may
    /// have uncovered twins. A full ring keeps its fractions unless that
    /// contraction removes at least [`CONTRACT_MIN_REMOVAL_FRACTION`]: a
    /// diagram's ring refills only from its own contractions, and on a large
    /// diagram each of those can cost as much as the full reduction while
    /// removing nothing.
    fn reopen(&mut self) {
        if self.full {
            self.skip_remaining = 0;
            self.trial = true;
        } else {
            self.rearm();
        }
    }

    /// The median of the recent removal fractions, or `None` until the ring
    /// is full: the throttle stays off until then.
    fn median(&self) -> Option<f64> {
        if !self.full {
            return None;
        }
        let mut xs = self.history;
        xs.sort_by(f64::total_cmp);
        let mid = CONTRACT_HISTORY_SIZE / 2;
        Some(0.5 * (xs[mid - 1] + xs[mid]))
    }

    /// Whether the last two contractions recorded both removed under
    /// [`CONTRACT_MIN_REMOVAL_FRACTION`].
    fn last_two_empty(&self) -> bool {
        let n = CONTRACT_HISTORY_SIZE;
        self.full && (1..=2).all(|k| self.history[(self.cursor + n - k) % n] < CONTRACT_MIN_REMOVAL_FRACTION)
    }

    /// Whether to skip this contraction, consuming one slot of the skip
    /// budget if so. Called only for
    /// [`MinimizeAction::ContractUnlessThrottled`]. A diagram's own throttle
    /// (`own_nodes`, the diagram's node count) also skips once its last two
    /// contractions removed too little: its ring mixes fold-end contractions
    /// that remove 7 to 11% with empty ones between them, the median of the
    /// mix stays over the floor, and on a diagram of a million nodes each
    /// empty contraction costs 0.1 G. It skips nothing on a diagram grown
    /// past [`OWN_SKIP_MAX_GROWTH`] times the one its ring last measured.
    fn try_skip(&mut self, own_nodes: Option<usize>) -> bool {
        if self.trial {
            return false;
        }
        if own_nodes.is_some_and(|nodes| self.outgrown(nodes)) {
            self.skip_remaining = 0;
            return false;
        }
        if self.skip_remaining > 0 {
            self.skip_remaining -= 1;
            return true;
        }
        if (own_nodes.is_some() && self.last_two_empty())
            || self.median().is_some_and(|median| median < CONTRACT_MIN_REMOVAL_FRACTION)
        {
            // Consume one slot immediately; the rest applies to future merges.
            self.skip_remaining = CONTRACT_SKIP_COUNT - 1;
            return true;
        }
        false
    }

    fn outgrown(&self, nodes: usize) -> bool {
        nodes as f64 > self.recorded_nodes as f64 * OWN_SKIP_MAX_GROWTH
    }
}

/// The adaptive-minimize gate a bottom-up pass carries from merge to merge.
#[derive(Default)]
pub(crate) struct MinimizeGate {
    /// When `pair_count` exceeds this, the expensive tier is eligible. Reset
    /// after each full minimize to `post_pairs * MIN_SIZE_MULT`.
    size_threshold: usize,

    /// The contraction throttle of the diagram being reduced. A pass keeps
    /// one per vtree node's diagram and hands it on with the diagram
    /// ([`Self::swap_throttle`]), so removals measured on one diagram do not
    /// throttle or rearm another's contractions.
    throttle: ContractThrottle,
    /// The throttle over every diagram's contractions, which decides for a
    /// diagram whose own throttle is not yet warm: a new diagram is small,
    /// and on small diagrams a contraction's cost is the per-level walk,
    /// which the removals on other small diagrams predict.
    shared: ContractThrottle,
    /// How many more contractions on diagrams of `walk_skip_min_nodes` to
    /// `walk_skip_max_nodes` nodes the gate skips, on any diagram, after a
    /// contraction walked a diagram of at least [`WALK_SKIP_MIN_NODES`] and
    /// removed under [`CONTRACT_MIN_REMOVAL_FRACTION`]. A full reduction does
    /// not clear it: the walks that remove nothing come on fresh diagrams,
    /// between full reductions of other ones. The bounds are a quarter of the
    /// walked diagram's size and a tenth more than it. A larger diagram grew
    /// through merges the walk never saw: such contractions removed 11 to
    /// 45%, while those within the tenth removed under the floor.
    walk_skip_remaining: usize,
    walk_skip_min_nodes: usize,
    walk_skip_max_nodes: usize,

    /// The content-twin scan schedule of the full reduction. It lives on the
    /// gate because each merge's result is a fresh diagram.
    content_twin_schedule: ContentTwinSchedule,
    /// Whether the full minimize skips the content-twin scan, as a recovery
    /// cofactor's compile and a pass that sums nothing out do.
    pub(crate) skip_content_twins: bool,
    /// The engine's work clock when the current fold started
    /// ([`Self::start_fold`]), or when its last forced scan ended.
    fold_start_work: u64,
    /// What `fold_start_work` held before the last forced scan reset it.
    /// [`Self::root_scan_pays`] reads the work since then: a scan makes the
    /// fold's next merge cheap, so the work since that scan alone would
    /// refuse the next one however much the fold's later merges cost.
    scan_before_work: u64,
    /// How many times [`SCAN_FOLD_WORK_PER_PAIR`] is doubled: once for each
    /// forced scan in a row that removed too little.
    scan_backoff: u32,
    /// How many times [`SCAN_GROWTH_MIN_RATIO`] is doubled: once for each
    /// scan it admitted in a row that removed too little
    /// ([`SCAN_GROWTH_MIN_REMOVAL_FRACTION`]).
    growth_backoff: u32,
    /// The nodes of the last diagram of at least [`COSTLY_SCAN_MIN_PAIRS`]
    /// pairs whose unforced scan ran, times [`COSTLY_SCAN_MIN_GROWTH`] halves.
    costly_scan_floor: usize,
    /// Whether that diagram's full reduction removed [`SCAN_MIN_PAIR_YIELD`]
    /// of its pairs.
    costly_scan_paid: bool,
    /// Whether the current fold is the root's, set by the step that runs it.
    /// Nothing folds the root's diagram again, so where its scans fall moves
    /// only its own work and size: any of its merges may scan when the work
    /// since the fold's start or its last scan pays for it.
    pub(crate) fold_at_root: bool,
    /// The clause counts of the current fold, set by the step that runs it;
    /// `None` outside one, where [`LATE_SCAN_WORK_PER_PAIR`] does not apply.
    pub(crate) fold_clauses: Option<FoldClauses>,
}

impl MinimizeGate {
    /// The gate's decision; [`MinimizeAction`] says when each is taken.
    ///
    /// `pre_nodes` and `pre_pairs` are `node_count()` and [`gate_size`]
    /// before this minimize; `unnamed` the diagram's unnamed nodes where read
    /// ([`UNNAMED_PRUNE_FRACTION`]).
    fn decide(&self, pre_nodes: usize, pre_pairs: usize, unnamed: Option<usize>) -> MinimizeAction {
        let grown = self.throttle.pairs_floor.is_some_and(|floor| pre_pairs as f64 > floor as f64 * PRUNE_GROWTH_TRIGGER);
        let do_prune = match unnamed {
            Some(unnamed) => unnamed > 0 && (grown || unnamed as f64 >= pre_nodes as f64 * UNNAMED_PRUNE_FRACTION),
            None => grown,
        };

        let threshold_exceeded = pre_pairs > self.size_threshold;

        match (threshold_exceeded, do_prune) {
            (true, true) => MinimizeAction::Full,
            (true, false) => MinimizeAction::ContractOnly,
            (false, true) => MinimizeAction::PruneOnly,
            (false, false) => MinimizeAction::ContractUnlessThrottled,
        }
    }

    /// Re-anchor both baselines after a full minimize (prune ran and the
    /// threshold is reset to `post_pairs * MIN_SIZE_MULT`).
    fn record_full(&mut self, post_pairs: usize) {
        self.record_prune(post_pairs);
        self.record_threshold(post_pairs);
    }

    /// Re-anchor only the size threshold (used on the above-threshold
    /// contract-only branch, where prune did not run so its baseline is intact).
    fn record_threshold(&mut self, post_pairs: usize) {
        self.size_threshold = (post_pairs as f64 * MIN_SIZE_MULT) as usize;
    }

    /// Re-anchor only the prune baseline after a prune-only pass.
    fn record_prune(&mut self, post_pairs: usize) {
        self.throttle.pairs_floor = Some(post_pairs);
    }

    /// Make `throttle` the one the gate's contractions read and record, and
    /// return the one it held.
    pub(crate) fn swap_throttle(&mut self, throttle: ContractThrottle) -> ContractThrottle {
        std::mem::replace(&mut self.throttle, throttle)
    }

    /// Run the reduction the gate decides on for `result`, and re-anchor the
    /// gate on what it leaves.
    ///
    /// Only the last merge of a fold (`fold_end`) may scan content twins,
    /// except in the root's fold ([`Self::fold_at_root`]), where any merge may
    /// when [`Self::root_scan_pays`] holds on its reduced result: one the
    /// gate's own decision reduces in full is judged by that test alone,
    /// another only when [`Self::fold_paid_for_scan`] holds first, at a full
    /// reduction of at most [`MID_FOLD_SCAN_MAX_PAIRS`] pairs,
    /// and, outside the root's fold, at a merge that summed levels out
    /// (`summed_out`) into a reduced result of at most
    /// [`MID_FOLD_SAMPLE_MAX_NODES`] when a scan of a copy, stopped after its
    /// sample under [`MID_FOLD_SAMPLE_MIN_YIELD`], leaves at most a quarter of
    /// the nodes. A scan the gate forces runs on a reset schedule, which it leaves
    /// as a scan the schedule called for would, and at a fold's end on at
    /// least [`SCAN_SAMPLE_MIN_PAIRS`] samples its yield first. A scan the gate did not force on at least
    /// [`COSTLY_SCAN_MIN_PAIRS`] pairs is skipped at [`SCAN_MAX_PAIRS_PER_NODE`]
    /// unless the last one removed [`SCAN_MIN_PAIR_YIELD`] of its pairs, and
    /// under it below [`COSTLY_SCAN_MIN_GROWTH`]. A fold's end outside the
    /// root's fold where no scan ran scans anyway at [`SCAN_GROWTH_MIN_RATIO`],
    /// on its own schedule and without moving the floor, and doubles that ratio
    /// after a scan that removed under [`SCAN_GROWTH_MIN_REMOVAL_FRACTION`]. At
    /// a fold's end neither runs on [`COSTLY_SCAN_MIN_PAIRS`] or more unless
    /// the work left after it pays ([`LATE_SCAN_WORK_PER_PAIR`]). Contraction commutes with
    /// conjunction and summing out, a content-twin merge does not, so a scan
    /// inside a fold makes the fold's result depend on its batch boundaries.
    pub(crate) fn adaptive_minimize(
        &mut self, eng: &Engine, result: &mut Tdd, fold_end: bool, summed_out: bool,
    ) -> Result<(), OperationError> {
        let cur_nodes = result.node_count();
        let cur_pairs = gate_size(result);

        let rescan = (fold_end || self.fold_at_root) && !self.skip_content_twins && self.fold_paid_for_scan(eng, result);
        // A rescan reads no unnamed count: its own decision only says whether
        // the scan keeps the anchors, under the growth rule.
        let own = match rescan {
            true => self.decide(cur_nodes, cur_pairs, None),
            false => {
                let unnamed = match cur_nodes >= UNNAMED_PRUNE_MIN_NODES {
                    true => eng.unnamed_nodes(result)?.map(|u| u.nodes),
                    false => None,
                };
                self.decide(cur_nodes, cur_pairs, unnamed)
            }
        };
        let action = if rescan { MinimizeAction::Full } else { own };
        self.throttle.pairs_floor = Some(self.throttle.pairs_floor.map_or(cur_pairs, |floor| floor.min(cur_pairs)));
        match action {
            MinimizeAction::Full => {
                // Without the rescan this arm is the gate's own full
                // reduction; its unreduced pair count fails the work test on
                // a merge the fold made cheap.
                let probed = self.fold_at_root
                    && !fold_end
                    && (rescan || (!self.skip_content_twins && result.has_marginal_level()));
                let mut rescan = rescan;
                if probed {
                    let work = self.root_scan_work(eng.limits().work_units());
                    eng.reduce(result, full_reduction(true, None))?;
                    rescan = self.root_scan_pays(work, cur_pairs, gate_size(result));
                }
                let small = cur_pairs <= MID_FOLD_SCAN_MAX_PAIRS;
                let weighed = !rescan && cur_pairs >= COSTLY_SCAN_MIN_PAIRS;
                let low_yield = weighed
                    && match cur_pairs >= cur_nodes.saturating_mul(SCAN_MAX_PAIRS_PER_NODE) {
                        true => !self.costly_scan_paid,
                        false => cur_nodes < self.costly_scan_floor,
                    };
                let late = fold_end && !rescan && !self.work_left_pays(eng, cur_pairs);
                let skip = self.skip_content_twins || low_yield || late || !(fold_end || rescan || small);
                if rescan {
                    self.content_twin_schedule = ContentTwinSchedule::default();
                }
                if !(probed && skip) {
                    let schedule = &mut self.content_twin_schedule;
                    let plan = if rescan && fold_end && !skip {
                        ReductionPlan::Full(ContentTwinPolicy::Sampled {
                            schedule,
                            min_yield: SCAN_SAMPLE_MIN_YIELD,
                            min_pairs: SCAN_SAMPLE_MIN_PAIRS,
                        })
                    } else {
                        full_reduction(skip, Some(schedule))
                    };
                    eng.reduce(result, plan)?;
                }
                let mut scanned = !skip && self.content_twin_schedule.last_scanned();
                if skip && summed_out && !self.skip_content_twins && !self.fold_at_root
                    && result.node_count() <= MID_FOLD_SAMPLE_MAX_NODES
                    && self.fold_paid_for_scan(eng, result)
                {
                    let mut trial = eng.try_clone(result)?;
                    let schedule = &mut ContentTwinSchedule::default();
                    let plan = ContentTwinPolicy::Sampled { schedule, min_yield: MID_FOLD_SAMPLE_MIN_YIELD, min_pairs: 0 };
                    eng.reduce(&mut trial, ReductionPlan::Full(plan))?;
                    scanned |= schedule.last_scanned();
                    if trial.node_count().saturating_mul(4) <= result.node_count() {
                        *result = trial;
                    }
                }
                if fold_end && !scanned && !late && !self.skip_content_twins && !self.fold_at_root && result.has_marginal_level() {
                    let pairs = gate_size(result);
                    let left = self.throttle.scan_left.min(pairs);
                    self.throttle.scan_left = left;
                    let ratio = SCAN_GROWTH_MIN_RATIO * f64::from(1u32 << self.growth_backoff);
                    if left > 0 && pairs >= SCAN_GROWTH_MIN_PAIRS && pairs as f64 >= ratio * left as f64
                        && self.work_left_pays(eng, pairs)
                    {
                        // A schedule of its own, as the fresh policy's, so the
                        // gate's schedule is not moved and the scan is seen.
                        let schedule = &mut ContentTwinSchedule::default();
                        eng.reduce(result, ReductionPlan::Full(ContentTwinPolicy::Adaptive(schedule)))?;
                        scanned = schedule.last_scanned();
                        self.growth_backoff = match (gate_size(result) as f64) > (1.0 - SCAN_GROWTH_MIN_REMOVAL_FRACTION) * pairs as f64 {
                            true => (self.growth_backoff + 1).min(SCAN_MAX_BACKOFF),
                            false => 0,
                        };
                    }
                }
                let (post_nodes, post_pairs) = (result.node_count(), gate_size(result));
                if scanned {
                    self.throttle.scan_left = post_pairs;
                }
                let removed = cur_nodes.saturating_sub(post_nodes) as f64;
                if weighed && !skip && self.content_twin_schedule.last_scanned() {
                    self.costly_scan_floor = cur_nodes.saturating_mul(COSTLY_SCAN_MIN_GROWTH) / 2;
                    self.costly_scan_paid = cur_pairs.saturating_sub(post_pairs) as f64 >= cur_pairs as f64 * SCAN_MIN_PAIR_YIELD;
                }
                if rescan {
                    self.note_scan(eng.limits().work_units());
                    self.scan_backoff = if removed < cur_nodes as f64 * SCAN_MIN_REMOVAL_FRACTION {
                        (self.scan_backoff + 1).min(SCAN_MAX_BACKOFF)
                    } else {
                        0
                    };
                }
                let keep = rescan && removed < cur_nodes as f64 * SCAN_KEEP_ANCHORS_FRACTION;
                match own {
                    MinimizeAction::ContractOnly if keep => self.record_threshold(post_pairs),
                    MinimizeAction::PruneOnly if keep => self.record_prune(post_pairs),
                    MinimizeAction::ContractUnlessThrottled if keep => {}
                    _ => {
                        self.record_full(post_pairs);
                        self.throttle.reopen();
                        self.shared.rearm();
                    }
                }
            }
            MinimizeAction::ContractOnly => {
                self.run_contract_and_record(eng, result, cur_nodes)?;
                self.record_threshold(gate_size(result));
            }
            MinimizeAction::PruneOnly => {
                minimize_prune_only(eng, result)?;
                self.record_prune(gate_size(result));
                // The throttle is not rearmed: a prune alone removes dead
                // nodes, not twins, so the removal fractions still hold.
            }
            MinimizeAction::ContractUnlessThrottled => {
                if self.walk_skip_remaining > 0
                    && (self.walk_skip_min_nodes..=self.walk_skip_max_nodes).contains(&cur_nodes)
                {
                    self.walk_skip_remaining -= 1;
                    return Ok(());
                }
                let skip = if self.throttle.warm { self.throttle.try_skip(Some(cur_nodes)) } else { self.shared.try_skip(None) };
                if !skip {
                    self.run_contract_and_record(eng, result, cur_nodes)?;
                } else if !self.throttle.warm
                    && (if self.throttle.recorded_nodes > 0 { &self.throttle } else { &self.shared }).outgrown(cur_nodes)
                    && gate_size(result) <= SHARED_GROWTH_MAX_PAIRS
                {
                    // Recorded in the shared ring only: samples in the
                    // diagram's own ring warm it, and its own growth bound
                    // then contracts diagrams of tens of millions of pairs
                    // at 2.5 G instructions for 2% of their nodes. Its size
                    // still becomes the diagram's reference, or each later
                    // merge would contract it again.
                    self.shared.skip_remaining = 0;
                    let (fraction, _) = contract(eng, result, cur_nodes)?;
                    self.shared.record(fraction, cur_nodes);
                    self.throttle.recorded_nodes = cur_nodes;
                }
            }
        }
        Ok(())
    }

    /// Mark the start of a fold for [`Self::fold_paid_for_scan`].
    pub(crate) fn start_fold(&mut self, eng: &Engine) {
        self.fold_start_work = eng.limits().work_units();
        self.scan_before_work = self.fold_start_work;
    }

    /// Move the fold's work anchors to `now`, the work clock after a forced
    /// scan.
    fn note_scan(&mut self, now: u64) {
        self.scan_before_work = self.fold_start_work;
        self.fold_start_work = now;
    }

    /// The work [`Self::root_scan_pays`] weighs at work clock `now`: the
    /// fold's since its scan before the last.
    fn root_scan_work(&self, now: u64) -> u64 {
        now.saturating_sub(self.scan_before_work)
    }

    /// Whether the fold ending in `result` spent enough work per pair of it,
    /// counting [`SCAN_FIXED_COST_PAIRS`] more, that a content-twin scan is
    /// cheap beside it. Summing out inside a fold is what leaves count nodes
    /// with equal contents, and such a fold does much work per pair it leaves;
    /// a fold of one merge that only grows the diagram does little and leaves
    /// few twins a later scan would not find anyway. The bar doubles after
    /// each forced scan in a row that removed too little
    /// ([`SCAN_MIN_REMOVAL_FRACTION`]).
    fn fold_paid_for_scan(&self, eng: &Engine, result: &Tdd) -> bool {
        // On a merge's fresh result both reads sweep the levels, the marginal
        // one all of them when there is none; the work test fails on most folds.
        eng.limits().work_units().saturating_sub(self.fold_start_work)
            >= (SCAN_FOLD_WORK_PER_PAIR << self.scan_backoff)
                .saturating_mul(gate_size(result) as u64 + SCAN_FIXED_COST_PAIRS)
            && result.has_marginal_level()
    }

    /// Whether the work estimated to be left after a scan the gate did not
    /// force, of a diagram of `pairs` pairs, lets it run
    /// ([`LATE_SCAN_WORK_PER_PAIR`]).
    fn work_left_pays(&self, eng: &Engine, pairs: usize) -> bool {
        let Some(clauses) = self.fold_clauses else { return true };
        let work = eng.limits().work_units().saturating_sub(self.fold_start_work);
        let bar = if pairs >= LATE_SCAN_MIN_PAIRS { LATE_SCAN_WORK_PER_PAIR_LARGE } else { LATE_SCAN_WORK_PER_PAIR };
        pairs < COSTLY_SCAN_MIN_PAIRS
            || u128::from(work) * clauses.ahead as u128 >= bar * pairs as u128 * clauses.own.max(1) as u128
    }

    /// Whether a scan inside the root's fold pays, after a prune and
    /// contraction took a merge's result from `before` pairs to `after`. No
    /// later fold reads the root's diagram, so the scan saves only on the
    /// fold's later conjunctions. Taking the share of pairs the contraction
    /// removed as the share the scan would remove, and the fold's work since
    /// its scan before the last (`work`) as what its later conjunctions do,
    /// the saving must cover what
    /// [`Self::fold_paid_for_scan`] charges for a scan of `after` pairs.
    fn root_scan_pays(&self, work: u64, before: usize, after: usize) -> bool {
        let removed = before.saturating_sub(after) as u128;
        let bar = u128::from(SCAN_FOLD_WORK_PER_PAIR << self.scan_backoff);
        removed * u128::from(work) >= bar * (after as u128 + u128::from(SCAN_FIXED_COST_PAIRS)) * before as u128
    }

    /// Run twin contraction alone and record the fraction of nodes it
    /// removed.
    fn run_contract_and_record(
        &mut self, eng: &Engine, result: &mut Tdd,
        pre_nodes: usize,
    ) -> Result<(), OperationError> {
        let (fraction, work) = contract(eng, result, pre_nodes)?;
        if pre_nodes >= WALK_SKIP_MIN_NODES
            && fraction < CONTRACT_MIN_REMOVAL_FRACTION
            && work as f64 > CONTRACT_WALK_WORK_PER_NODE * pre_nodes as f64
        {
            self.walk_skip_remaining = CONTRACT_SKIP_COUNT;
            self.walk_skip_min_nodes = pre_nodes / 4;
            self.walk_skip_max_nodes = pre_nodes + pre_nodes / 10;
        }
        self.throttle.record(fraction, pre_nodes);
        self.shared.record(fraction, pre_nodes);
        Ok(())
    }
}

/// Run twin contraction alone on `result` of `pre_nodes` nodes and return the
/// fraction of nodes it removed and its work.
fn contract(eng: &Engine, result: &mut Tdd, pre_nodes: usize) -> Result<(f64, u64), OperationError> {
    let work_before = eng.limits().work_units();
    minimize_contract_only(eng, result)?;
    let work = eng.limits().work_units().saturating_sub(work_before);
    let removed = pre_nodes.saturating_sub(result.node_count());
    Ok((if pre_nodes == 0 { 0.0 } else { removed as f64 / pre_nodes as f64 }, work))
}

#[cfg(test)]
#[path = "tests/minimize.rs"]
mod tests;
