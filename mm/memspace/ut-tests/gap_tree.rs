// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Tests for the gap-augmented tree.
//!
//! The tree replaces an ordered map, so each operation is compared against the
//! map it stands in for, and the gap search against a linear walk over the
//! intervals. Besides those models, the cached subtree fields are recomputed
//! from the tree's shape after every mutation: an augmentation that went stale
//! during a rotation would otherwise only show up as a wrong answer far away
//! from the bug.

use alloc::{collections::BTreeMap, rc::Rc, vec, vec::Vec};
use core::cell::Cell;

use memaddr::VirtAddr;

use super::{GapTree, GapValue, Link, STACK_DEPTH, fits, width};

fn vaddr(addr: usize) -> VirtAddr {
    VirtAddr::from_usize(addr)
}

/// A tree value whose interval is `[key, end)`.
#[derive(Debug, Eq, PartialEq)]
struct Span {
    end: usize,
    token: usize,
}

impl GapValue for Span {
    fn gap_end(&self) -> VirtAddr {
        vaddr(self.end)
    }
}

fn span(end: usize, token: usize) -> Span {
    Span { end, token }
}

/// Deterministic bit generator: a fixed seed keeps a failure reproducible,
/// which matters more here than covering many seeds per run.
struct Rng(u64);

impl Rng {
    fn next_u64(&mut self) -> u64 {
        let mut state = self.0;
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        self.0 = state;
        state
    }

    fn below(&mut self, bound: usize) -> usize {
        (self.next_u64() % bound as u64) as usize
    }
}

/// Subtree fields recomputed from the tree's shape.
struct Shape {
    height: u32,
    count: usize,
    lo: Option<VirtAddr>,
    hi: Option<VirtAddr>,
    max_gap: usize,
    last: Option<VirtAddr>,
}

/// Fewest nodes an AVL subtree of `height` can hold, which is the lower bound
/// on the size of the tree the height claims.
const fn fewest_nodes(height: u32) -> usize {
    match height {
        0 => 0,
        1 => 1,
        _ => fewest_nodes(height - 1) + fewest_nodes(height - 2) + 1,
    }
}

/// Walks the tree once, comparing every cached field against a recomputation
/// and the balance and search-order invariants against their definitions.
fn check_shape<V: GapValue>(link: &Link<V>) -> Shape {
    let Some(node) = link.as_deref() else {
        return Shape {
            height: 0,
            count: 0,
            lo: None,
            hi: None,
            max_gap: 0,
            last: None,
        };
    };
    let left = check_shape(&node.left);
    let right = check_shape(&node.right);
    let end = node.value.gap_end();

    assert!(
        left.height.abs_diff(right.height) <= 1,
        "unbalanced subtree at {:x}: left {}, right {}",
        node.key,
        left.height,
        right.height
    );
    assert_eq!(
        node.height,
        1 + left.height.max(right.height),
        "stale height at {:x}",
        node.key
    );
    assert_eq!(
        node.lo,
        left.lo.unwrap_or(node.key),
        "stale lo at {:x}",
        node.key
    );
    assert_eq!(
        node.hi,
        end.max(left.hi.unwrap_or(end)).max(right.hi.unwrap_or(end)),
        "stale hi at {:x}",
        node.key
    );
    assert_eq!(
        node.max_gap,
        left.max_gap
            .max(right.max_gap)
            .max(left.hi.map_or(0, |hi| width(hi, node.key)))
            .max(right.lo.map_or(0, |lo| width(end, lo))),
        "stale max_gap at {:x}",
        node.key
    );
    // Keys stay on their side of the node, so an in-order walk is ascending.
    if let Some(largest_left) = left.last {
        assert!(largest_left < node.key, "order violated at {:x}", node.key);
    }
    if let Some(smallest_right) = right.lo {
        assert!(
            node.key < smallest_right,
            "order violated at {:x}",
            node.key
        );
    }
    let count = left.count + right.count + 1;
    assert!(
        count >= fewest_nodes(node.height),
        "{} nodes do not need {} levels",
        count,
        node.height
    );
    assert!(
        node.height <= STACK_DEPTH as u32,
        "iterator stack of {} levels is too shallow",
        STACK_DEPTH
    );
    Shape {
        height: node.height,
        count,
        lo: left.lo.or(Some(node.key)),
        hi: Some(left.hi.unwrap_or(end).max(right.hi.unwrap_or(end)).max(end)),
        max_gap: node.max_gap,
        last: right.last.or(Some(node.key)),
    }
}

/// The leftmost gap of at least `size` free bytes in `[min, max)`, found by
/// walking the intervals in address order.
fn linear_gap(
    intervals: &[(VirtAddr, usize)],
    min: VirtAddr,
    max: VirtAddr,
    size: usize,
) -> Option<(VirtAddr, VirtAddr)> {
    let mut cursor = min;
    for &(start, end) in intervals {
        let end = vaddr(end);
        if end <= cursor {
            continue;
        }
        if start > cursor && fits(cursor, start.min(max), size) {
            return Some((cursor, start.min(max)));
        }
        cursor = cursor.max(end);
        if !fits(cursor, max, size) {
            return None;
        }
    }
    fits(cursor, max, size).then_some((cursor, max))
}

/// Pair projection used by the assertions below, which cannot print `&Span`.
fn entry(found: Option<(VirtAddr, &Span)>) -> Option<(VirtAddr, usize, usize)> {
    found.map(|(key, value)| (key, value.end, value.token))
}

#[unittest::def_test]
fn empty_tree_answers_the_whole_window() {
    let tree: GapTree<Span> = GapTree::new();
    check_shape(&tree.root);
    assert_eq!(
        tree.lowest_gap(vaddr(0x1000), vaddr(0x3000), 0x1000),
        Some((vaddr(0x1000), vaddr(0x3000)))
    );
    assert_eq!(tree.lowest_gap(vaddr(0x1000), vaddr(0x3000), 0x2001), None);
    assert_eq!(tree.lowest_gap(vaddr(0x3000), vaddr(0x3000), 1), None);
    assert_eq!(tree.get(vaddr(0x1000)), None);
    assert_eq!(entry(tree.floor(vaddr(0x1000))), None);
    assert_eq!(entry(tree.ceil(vaddr(0x1000))), None);
    assert_eq!(tree.iter().count(), 0);
}

#[unittest::def_test]
fn neighbours_and_iteration_follow_key_order() {
    let mut tree = GapTree::new();
    let mut model: BTreeMap<VirtAddr, Span> = BTreeMap::new();
    for start in [0x4000, 0x1000, 0x7000, 0x2000, 0x6000] {
        assert!(
            tree.insert(vaddr(start), span(start + 0x1000, start))
                .is_none()
        );
        model.insert(vaddr(start), span(start + 0x1000, start));
    }
    check_shape(&tree.root);
    assert_eq!(
        tree.iter().map(|(key, _)| key).collect::<Vec<_>>(),
        model.keys().copied().collect::<Vec<_>>()
    );

    for probe in [
        0x0, 0x1000, 0x1800, 0x2000, 0x3500, 0x4000, 0x6FFF, 0x7000, 0x9000,
    ] {
        let probe = vaddr(probe);
        assert_eq!(
            entry(tree.floor(probe)),
            model
                .range(..=probe)
                .next_back()
                .map(|(key, value)| (*key, value.end, value.token)),
            "floor {:#x}",
            probe
        );
        assert_eq!(
            entry(tree.below(probe)),
            model
                .range(..probe)
                .next_back()
                .map(|(key, value)| (*key, value.end, value.token)),
            "below {:#x}",
            probe
        );
        assert_eq!(
            entry(tree.ceil(probe)),
            model
                .range(probe..)
                .next()
                .map(|(key, value)| (*key, value.end, value.token)),
            "ceil {:#x}",
            probe
        );
        assert_eq!(
            tree.iter_range(probe, vaddr(0x20000))
                .map(|(key, _)| key)
                .collect::<Vec<_>>(),
            model
                .range(probe..)
                .map(|(key, _)| *key)
                .collect::<Vec<_>>(),
            "iteration from {:#x}",
            probe
        );
    }
    assert_eq!(
        tree.iter_range(vaddr(0x2000), vaddr(0x6000))
            .map(|(key, _)| key)
            .collect::<Vec<_>>(),
        vec![vaddr(0x2000), vaddr(0x4000)]
    );
    // A window whose end precedes or equals its start is empty, not reversed.
    assert_eq!(tree.iter_range(vaddr(0x6000), vaddr(0x2000)).count(), 0);
    assert_eq!(tree.iter_range(vaddr(0x2000), vaddr(0x2000)).count(), 0);

    // Removal keeps the remaining order; the hole left by the root is filled
    // by the lowest entry of the right subtree.
    for remove in [0x4000, 0x1000, 0x7000, 0x2000, 0x6000] {
        let removed = tree.remove(vaddr(remove)).expect("entry must exist");
        assert_eq!(removed.token, remove);
        assert_eq!(
            model.remove(&vaddr(remove)).map(|value| value.token),
            Some(remove)
        );
        check_shape(&tree.root);
        assert_eq!(
            tree.iter()
                .map(|(key, value)| (key, value.token))
                .collect::<Vec<_>>(),
            model
                .iter()
                .map(|(key, value)| (*key, value.token))
                .collect::<Vec<_>>()
        );
        assert_eq!(tree.get(vaddr(remove)), None);
    }
    assert_eq!(tree.remove(vaddr(0x1000)), None);
    assert_eq!(tree.iter().count(), 0);
    check_shape(&tree.root);
}

#[unittest::def_test]
fn gap_search_matches_a_linear_walk() {
    let mut tree = GapTree::new();
    let mut model: BTreeMap<VirtAddr, Span> = BTreeMap::new();
    // Three intervals with a hole between them, plus headroom at both ends.
    for start in [0x2000, 0x3000, 0x9000] {
        tree.insert(vaddr(start), span(start + 0x1000, 0));
        model.insert(vaddr(start), span(start + 0x1000, 0));
    }
    check_shape(&tree.root);
    let intervals: Vec<(VirtAddr, usize)> =
        model.iter().map(|(key, value)| (*key, value.end)).collect();
    let min = vaddr(0x1000);
    let max = vaddr(0xB000);

    // A gap ends where the next interval begins, so the hole between the
    // intervals runs to 0x9000 and only the tail gap above the last interval
    // reaches `max`; a request wider than the hole has no answer at all.
    assert_eq!(
        tree.lowest_gap(min, max, 0x2000),
        Some((vaddr(0x4000), vaddr(0x9000)))
    );
    assert_eq!(
        tree.lowest_gap(min, max, 0x5000),
        Some((vaddr(0x4000), vaddr(0x9000)))
    );
    assert_eq!(tree.lowest_gap(min, max, 0x5001), None);
    assert_eq!(
        tree.lowest_gap(min, max, 0x1000),
        Some((min, vaddr(0x2000)))
    );
    // A lower bound inside an interval resumes at its end, and one inside a
    // hole is the answer itself.
    assert_eq!(
        tree.lowest_gap(vaddr(0x2800), max, 0x1000),
        Some((vaddr(0x4000), vaddr(0x9000)))
    );
    assert_eq!(
        tree.lowest_gap(vaddr(0x4800), max, 0x1000),
        Some((vaddr(0x4800), vaddr(0x9000)))
    );
    // A gap that reaches beyond the window is clipped by `max`.
    assert_eq!(
        tree.lowest_gap(vaddr(0x4800), vaddr(0x5000), 0x800),
        Some((vaddr(0x4800), vaddr(0x5000)))
    );
    assert_eq!(tree.lowest_gap(vaddr(0x4800), vaddr(0x5000), 0x801), None);
    for size in [0, 1, 0x800, 0x1000, 0x1001, 0x2000, 0x5000, 0x6000, 0x6001] {
        for probe in [0x1000, 0x2000, 0x2800, 0x3800, 0x4000, 0x8000, 0xA000] {
            assert_eq!(
                tree.lowest_gap(vaddr(probe), max, size),
                linear_gap(&intervals, vaddr(probe), max, size),
                "gap from {:#x} of {:#x}",
                vaddr(probe),
                size
            );
        }
    }
}

#[unittest::def_test]
fn packed_intervals_are_skipped_without_descending() {
    // Back-to-back intervals hold no internal gap at all, so the widest-gap
    // cache answers a search below them without a descent: this is the shape
    // that made the address lookup cost one step per VMA.
    const COUNT: usize = 4096;
    const TOP: usize = 0x1000 + COUNT * 0x1000;
    let mut tree = GapTree::new();
    for index in 0..COUNT {
        let start = 0x1000 + index * 0x1000;
        tree.insert(vaddr(start), span(start + 0x1000, index));
    }
    let shape = check_shape(&tree.root);
    assert_eq!(shape.count, COUNT);
    assert_eq!(tree.root.as_ref().expect("built").max_gap, 0);
    assert_eq!(tree.lowest_gap(vaddr(0x1000), vaddr(TOP), 0x1000), None);
    assert_eq!(tree.lowest_gap(vaddr(0x1000), vaddr(TOP + 1), 0x1001), None);
    // One byte above the run is free, and finding it costs no descent either.
    assert_eq!(
        tree.lowest_gap(vaddr(0x1000), vaddr(TOP + 1), 1),
        Some((vaddr(TOP), vaddr(TOP + 1)))
    );

    // One hole in the middle is found again, and it is the only answer.
    let hole = vaddr(0x1000 + 8 * 0x1000);
    tree.remove(hole);
    check_shape(&tree.root);
    assert_eq!(tree.root.as_ref().expect("built").max_gap, 0x1000);
    assert_eq!(
        tree.lowest_gap(vaddr(0x1000), vaddr(TOP), 0x1000),
        Some((hole, vaddr(0x1000 + 9 * 0x1000)))
    );
    assert_eq!(tree.lowest_gap(hole, vaddr(TOP), 0x1001), None);
}

#[unittest::def_test]
fn update_refreshes_the_gap_cache() {
    let mut tree = GapTree::new();
    tree.insert(vaddr(0x1000), span(0x2000, 1));
    tree.insert(vaddr(0x3000), span(0x4000, 2));
    tree.insert(vaddr(0x5000), span(0x6000, 3));
    check_shape(&tree.root);
    assert_eq!(
        tree.lowest_gap(vaddr(0), vaddr(0x10000), 0x1000),
        Some((vaddr(0), vaddr(0x1000)))
    );

    // A request from inside the first interval is answered by the hole above it.
    assert_eq!(
        tree.lowest_gap(vaddr(0x1800), vaddr(0x10000), 0x1000),
        Some((vaddr(0x2000), vaddr(0x3000)))
    );

    // Growing the first interval over that hole drops that candidate, which is
    // only visible if the widest-gap cache was refreshed along the path: the
    // same request is now answered by the gap below the third interval.
    assert_eq!(
        tree.update(vaddr(0x1000), |value| {
            value.end = 0x3000;
            value.token = 9;
        }),
        Some(())
    );
    check_shape(&tree.root);
    assert_eq!(tree.get(vaddr(0x1000)).map(|value| value.token), Some(9));
    assert_eq!(
        tree.lowest_gap(vaddr(0x1800), vaddr(0x10000), 0x1000),
        Some((vaddr(0x4000), vaddr(0x5000)))
    );

    // Shrinking one opens a gap again.
    tree.update(vaddr(0x1000), |value| value.end = 0x1800);
    check_shape(&tree.root);
    assert_eq!(
        tree.lowest_gap(vaddr(0), vaddr(0x10000), 0x1000),
        Some((vaddr(0), vaddr(0x1000)))
    );
    assert_eq!(
        tree.lowest_gap(vaddr(0x1800), vaddr(0x10000), 0x800),
        Some((vaddr(0x1800), vaddr(0x3000)))
    );

    // An absent key leaves the tree untouched and never runs the callback.
    let mut ran = false;
    assert_eq!(
        tree.update(vaddr(0x9000), |value| {
            ran = true;
            value.end = 0xF000;
        }),
        None
    );
    assert!(!ran);
    check_shape(&tree.root);
    assert_eq!(tree.iter().count(), 3);
}

#[unittest::def_test]
fn randomized_against_the_map_and_a_scan() {
    for seed in [0x2F3A_11B7_9C4D_5E61, 0x8AC9_35D2_7E1F_40B3, 0x1] {
        let mut rng = Rng(seed);
        let mut tree: GapTree<Span> = GapTree::new();
        let mut model: BTreeMap<VirtAddr, Span> = BTreeMap::new();
        // Slots of one page each, so intervals stay granular like VMAs.
        const SLOTS: usize = 96;
        const SLOT: usize = 0x1000;
        const BASE: usize = 0x1000_0000;
        const TOP: usize = BASE + SLOTS * SLOT;

        for round in 0..300 {
            match round % 7 {
                0..=2 => {
                    let start = BASE + rng.below(SLOTS) * SLOT;
                    let end = start + (1 + rng.below(4)) * SLOT;
                    if model
                        .iter()
                        .any(|(key, value)| vaddr(start) < vaddr(value.end) && vaddr(end) > *key)
                    {
                        continue;
                    }
                    let previous = tree.insert(vaddr(start), span(end, round));
                    let replaced = model.insert(vaddr(start), span(end, round));
                    assert_eq!(
                        previous.map(|value| value.end),
                        replaced.map(|value| value.end)
                    );
                }
                3 => {
                    if model.is_empty() {
                        continue;
                    }
                    let key = *model.keys().nth(rng.below(model.len())).expect("non-empty");
                    let removed = tree.remove(key).expect("key came from the model");
                    assert_eq!(Some(removed), model.remove(&key));
                }
                4 | 5 => {
                    // Move an interval's end within the room the neighbour above
                    // leaves, which is what `extend`, `unmap` and `protect` do.
                    if model.is_empty() {
                        continue;
                    }
                    let key = *model.keys().nth(rng.below(model.len())).expect("non-empty");
                    let end = model[&key].end;
                    let above = model
                        .range((core::ops::Bound::Excluded(key), core::ops::Bound::Unbounded))
                        .next()
                        .map_or(TOP, |(next, _)| next.as_usize());
                    let next_end = if above > key.as_usize() + SLOT {
                        key.as_usize() + SLOT + rng.below(above - key.as_usize()) / SLOT * SLOT
                    } else {
                        end
                    };
                    let token = model[&key].token ^ 0x5A;
                    assert_eq!(
                        tree.update(key, |value| {
                            value.end = next_end;
                            value.token = token;
                        }),
                        Some(())
                    );
                    let value = model.get_mut(&key).expect("key came from the model");
                    value.end = next_end;
                    value.token = token;
                }
                _ => {}
            }

            check_shape(&tree.root);
            let intervals: Vec<(VirtAddr, usize)> =
                model.iter().map(|(key, value)| (*key, value.end)).collect();
            assert_eq!(
                tree.iter()
                    .map(|(key, value)| (key, value.end, value.token))
                    .collect::<Vec<_>>(),
                model
                    .iter()
                    .map(|(key, value)| (*key, value.end, value.token))
                    .collect::<Vec<_>>(),
                "round {round}: iteration disagrees with the model"
            );

            for _ in 0..6 {
                // Queries reach one slot past the top of the modelled range, so
                // a window that starts above its end stays empty instead of
                // asking the map for a reversed range.
                let key = vaddr(BASE + rng.below(SLOTS + 2) * SLOT);
                let until = key.max(vaddr(TOP));
                assert_eq!(
                    entry(tree.floor(key)),
                    model.range(..=key).next_back().map(|(found, value)| (
                        *found,
                        value.end,
                        value.token
                    )),
                    "floor {:#x}",
                    key
                );
                assert_eq!(
                    entry(tree.below(key)),
                    model.range(..key).next_back().map(|(found, value)| (
                        *found,
                        value.end,
                        value.token
                    )),
                    "below {:#x}",
                    key
                );
                assert_eq!(
                    entry(tree.ceil(key)),
                    model.range(key..).next().map(|(found, value)| (
                        *found,
                        value.end,
                        value.token
                    )),
                    "ceil {:#x}",
                    key
                );
                assert_eq!(
                    tree.get(key).map(|value| (value.end, value.token)),
                    model.get(&key).map(|value| (value.end, value.token))
                );
                assert_eq!(
                    tree.iter_range(key, until)
                        .map(|(found, _)| found)
                        .collect::<Vec<_>>(),
                    model
                        .range(key..until)
                        .map(|(found, _)| *found)
                        .collect::<Vec<_>>(),
                    "iter_range from {:#x}",
                    key
                );
            }

            for _ in 0..12 {
                let low = rng.below(SLOTS + 2);
                let high = low + 1 + rng.below(SLOTS);
                let size = rng.below(SLOTS / 2 + 1) * SLOT;
                let min = vaddr(BASE - SLOT + low * SLOT);
                let max = vaddr(BASE - SLOT + high * SLOT);
                assert_eq!(
                    tree.lowest_gap(min, max, size),
                    linear_gap(&intervals, min, max, size),
                    "round {round}: gap {:#x}..{:#x} of {:#x}",
                    min,
                    max,
                    size
                );
            }
        }
    }
}

#[unittest::def_test]
fn deep_tree_keeps_the_iterator_within_its_stack() {
    // The iterator holds its descent path inline, so the tree's height is the
    // stack depth it needs; a tree taller than `STACK_DEPTH` would truncate the
    // iteration instead of failing, which the shape check rules out.
    let mut keys: Vec<usize> = (0..2048).map(|index| 0x1000 + index * 0x1000).collect();
    let mut rng = Rng(0xB6E5_2F1C_9977_A3D5);
    for index in (1..keys.len()).rev() {
        let swap = rng.below(index + 1);
        keys.swap(index, swap);
    }
    let mut tree: GapTree<Span> = GapTree::new();
    for key in &keys {
        tree.insert(vaddr(*key), span(*key + 0x1000, 0));
    }
    let shape = check_shape(&tree.root);
    assert_eq!(shape.count, keys.len());
    assert!(
        shape.height <= 20,
        "height {} for {} nodes",
        shape.height,
        keys.len()
    );
    let mut ascending = keys.clone();
    ascending.sort_unstable();
    assert_eq!(
        tree.iter()
            .map(|(key, _)| key.as_usize())
            .collect::<Vec<_>>(),
        ascending
    );
    // A window that ends above the highest key covers the whole tree.
    assert_eq!(
        tree.iter_range(vaddr(0), vaddr(0x1000_0000)).count(),
        keys.len()
    );
    // Clearing releases every entry; the tree is empty again.
    tree.clear();
    check_shape(&tree.root);
    assert_eq!(tree.iter().count(), 0);
    assert_eq!(
        tree.lowest_gap(vaddr(0), vaddr(usize::MAX), 0x1000),
        Some((vaddr(0), vaddr(usize::MAX)))
    );
}

/// A tree value that counts how often the search reads its end. The gap
/// descent reads an interval's end once per node it steps through, so the
/// count measures the work a query did, not just the answer it returned.
struct Counted {
    end: usize,
    visits: Rc<Cell<usize>>,
}

impl GapValue for Counted {
    fn gap_end(&self) -> VirtAddr {
        self.visits.set(self.visits.get() + 1);
        vaddr(self.end)
    }
}

#[unittest::def_test]
fn a_high_hint_steps_over_the_subtrees_below_it() {
    // Sparse intervals: every hole is as wide as the request, so the widest-gap
    // cache alone cannot prune anything. A hint above the whole run must still
    // cost no descent, which only the cached subtree end can prove.
    const COUNT: usize = 4096;
    const STRIDE: usize = 0x2000;
    const TOP: usize = 0x1000 + COUNT * STRIDE;
    let visits = Rc::new(Cell::new(0));
    let mut tree: GapTree<Counted> = GapTree::new();
    for index in 0..COUNT {
        let start = 0x1000 + index * STRIDE;
        tree.insert(
            vaddr(start),
            Counted {
                end: start + 0x1000,
                visits: visits.clone(),
            },
        );
    }
    let shape = check_shape(&tree.root);
    assert_eq!(shape.count, COUNT);
    assert!(tree.root.as_ref().expect("built").max_gap >= 0x1000);

    // Above the run: the root's cached end is already below the cursor, so the
    // answer is the tail gap and no node is stepped through.
    visits.set(0);
    assert_eq!(
        tree.lowest_gap(vaddr(TOP), vaddr(TOP + 0x10000), 0x1000),
        Some((vaddr(TOP), vaddr(TOP + 0x10000)))
    );
    assert_eq!(visits.get(), 0, "a hint above the run descended the tree");

    // From the middle of the run the search follows one path to the next hole
    // instead of walking the intervals below the hint.
    let middle = 0x1000 + (COUNT / 2) * STRIDE + 0x1000;
    visits.set(0);
    assert_eq!(
        tree.lowest_gap(vaddr(middle), vaddr(TOP + 0x10000), 0x1000),
        Some((vaddr(middle), vaddr(middle + 0x1000)))
    );
    assert!(
        visits.get() <= shape.height as usize,
        "a mid-run hint stepped through {} nodes of a {}-level tree",
        visits.get(),
        shape.height
    );
}

#[unittest::def_test]
fn update_range_visits_the_window_in_order() {
    let mut tree = GapTree::new();
    let mut model: BTreeMap<VirtAddr, Span> = BTreeMap::new();
    for start in [0x1000, 0x3000, 0x5000, 0x7000, 0x9000] {
        tree.insert(vaddr(start), span(start + 0x1000, start));
        model.insert(vaddr(start), span(start + 0x1000, start));
    }
    check_shape(&tree.root);

    // A window covering the middle three entries visits them in ascending key
    // order and leaves the rest alone.
    let mut visited: Vec<usize> = Vec::new();
    tree.update_range(vaddr(0x3000), vaddr(0x8000), |key, value| {
        visited.push(key.as_usize());
        value.token ^= 0x5A;
    });
    assert_eq!(visited, vec![0x3000, 0x5000, 0x7000]);
    for (_, value) in model.range_mut(vaddr(0x3000)..vaddr(0x8000)) {
        value.token ^= 0x5A;
    }
    check_shape(&tree.root);
    assert_eq!(
        tree.iter()
            .map(|(key, value)| (key, value.end, value.token))
            .collect::<Vec<_>>(),
        model
            .iter()
            .map(|(key, value)| (*key, value.end, value.token))
            .collect::<Vec<_>>()
    );

    // The window is keyed, not interval-based: a start inside an entry skips
    // it, and an end inside an entry still visits it.
    let mut visited: Vec<usize> = Vec::new();
    tree.update_range(vaddr(0x3800), vaddr(0x6800), |key, _| {
        visited.push(key.as_usize());
    });
    assert_eq!(visited, vec![0x5000]);

    // Moving an end inside the window refreshes the gap cache along the path.
    tree.update_range(vaddr(0x1000), vaddr(0x2000), |_, value| value.end = 0x1800);
    model.get_mut(&vaddr(0x1000)).expect("present").end = 0x1800;
    check_shape(&tree.root);
    assert_eq!(
        tree.lowest_gap(vaddr(0x1800), vaddr(0x10000), 0x800),
        Some((vaddr(0x1800), vaddr(0x3000)))
    );

    // An empty, reversed or absent window never runs the callback.
    let mut ran = false;
    tree.update_range(vaddr(0x5000), vaddr(0x5000), |_, _| ran = true);
    tree.update_range(vaddr(0x8000), vaddr(0x2000), |_, _| ran = true);
    tree.update_range(vaddr(0x20000), vaddr(0x30000), |_, _| ran = true);
    assert!(!ran);
    check_shape(&tree.root);
    assert_eq!(tree.iter().count(), 5);
}
