//! Widths counted over the nodes a diagram's output reaches.
//!
//! An operation may leave nodes behind that nothing names until a prune drops
//! them, and how many depends on the library version. The batch stop's width
//! cap reads its width here, so that number moves no width stop.

use tididi::diagram::{ChildDecoder, ChildRef, EncodedChildRef, NodeIdx, Tdd, TddLevel, ValueRef, ZERO};
use tididi::vtree::VtreeIdx;

/// Mark rows reused across calls of [`ReachScratch::reached_width`]: one flat
/// row of slots, and each internal level's offset into it.
#[derive(Default)]
pub(super) struct ReachScratch {
    marks: Vec<bool>,
    offset: Vec<usize>,
    order: Vec<VtreeIdx>,
}

impl ReachScratch {
    /// The largest count of reached nodes on one internal level, at a cost in
    /// proportion to their slots.
    pub(super) fn reached_width(&mut self, tdd: &Tdd) -> usize {
        if tdd.is_zero() {
            return 0;
        }
        let vtree = tdd.vtree();
        self.order.clear();
        self.order.extend(vtree.internal_bottomup_slice().iter().rev().copied());
        if self.offset.len() < vtree.num_nodes() {
            self.offset.resize(vtree.num_nodes(), usize::MAX);
        }
        let mut total = 0;
        for &t in &self.order {
            self.offset[t.idx()] = total;
            total += tdd.reference_slot_count(t);
        }
        self.marks.clear();
        self.marks.resize(total, false);
        let out = tdd.output();
        if let Some(&base) = self.offset.get(out.vtree.idx())
            && base != usize::MAX
        {
            self.marks[base + out.local.idx()] = true;
        }
        let mut width = 0;
        for &t in &self.order {
            let base = self.offset[t.idx()];
            // A table level holds no nodes to walk.
            let Ok(level) = tdd.level(t) else {
                continue;
            };
            if level.is_marginal() {
                width = width.max(self.marks[base..base + level.slot_count()].iter().filter(|&&r| r).count());
                continue;
            }
            let (left, right) = vtree.children(t);
            let decoder = |c| tdd.level(c).map_or(ChildDecoder::structural(), TddLevel::child_decoder);
            let sides = [(left, decoder(left)), (right, decoder(right))];
            let mut here = 0;
            for i in 0..level.nodes().len() {
                if !self.marks[base + i] {
                    continue;
                }
                here += 1;
                for (pair, _) in level.node_pairs(i) {
                    for (&(child, decoder), side) in sides.iter().zip([pair.left, pair.right]) {
                        let child_base = self.offset[child.idx()];
                        if child_base != usize::MAX
                            && let Some(s) = child_slot(decoder, side)
                        {
                            self.marks[child_base + s] = true;
                        }
                    }
                }
            }
            width = width.max(here);
        }
        for &t in &self.order {
            self.offset[t.idx()] = usize::MAX;
        }
        width
    }
}

/// The slot of the child level that `side` names; `None` for `ZERO` and for
/// an inline count.
fn child_slot(decoder: ChildDecoder, side: EncodedChildRef) -> Option<usize> {
    if side == ZERO.into() {
        return None;
    }
    match decoder.child(side) {
        ChildRef::Node(NodeIdx(i)) | ChildRef::Value(ValueRef::Slot(i)) => Some(i as usize),
        ChildRef::Value(ValueRef::Inline(_)) => None,
    }
}
