// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Gap-augmented ordered map used as the VMA container.
//!
//! An address space needs two lookups that a plain ordered map cannot serve in
//! logarithmic time: the VMA adjacent to an address, and the leftmost free gap
//! wide enough for a new mapping. This module answers the second one by
//! caching, in every node, the widest gap between two adjacent intervals of
//! its subtree: a search for `size` bytes prunes every subtree whose cached
//! gap is smaller and descends straight to a gap that fits, instead of walking
//! the intervals in front of it. A subtree whose intervals all end at or below
//! the search cursor is stepped over the same way.
//!
//! The tree is height-balanced, which is what makes both the pruning bound and
//! the iterator's stack depth usable: the height of a tree with `n` nodes stays
//! below `1.44 * log2(n)`. Rebalancing only rewires existing nodes. Each stored
//! VMA owns one heap node holding its two links and the cached subtree bounds —
//! more storage per VMA than the packed nodes of a B-tree, in exchange for the
//! per-subtree gap bound — while a lookup, an iteration or a gap search never
//! allocates at all.

use alloc::boxed::Box;
use core::cmp::Ordering;

use memaddr::{AddrOps, MemoryAddr, VirtAddr};

/// The interval a [`GapTree`] value occupies: `[key, gap_end())`.
pub(crate) trait GapValue {
    /// Exclusive end of the value's interval.
    fn gap_end(&self) -> VirtAddr;
}

/// Descent stack of an [`Iter`].
///
/// A balanced tree stores more VMAs than an address space can hold in that
/// many levels: 64 levels already cover `F(67) - 1 > 2e13` nodes, so an
/// iterator can keep its path inline instead of allocating one.
const STACK_DEPTH: usize = 64;

/// Bytes in `[from, to)`, or zero when the two ends are inverted.
///
/// Values are mutated in place through [`GapTree::update`], so an interval can
/// transiently cross its neighbour; a crossed pair simply holds no gap.
fn width(from: VirtAddr, to: VirtAddr) -> usize {
    to.diff_checked(from).unwrap_or(0)
}

/// Whether `size` bytes starting at `from` end at or before `bound`.
fn fits(from: VirtAddr, bound: VirtAddr, size: usize) -> bool {
    from.checked_add(size).is_some_and(|end| end <= bound)
}

type Link<V> = Option<Box<Node<V>>>;

/// One VMA of the tree, with the fields that make its subtree searchable.
struct Node<V> {
    /// VMA start address; the tree's ordering key.
    key: VirtAddr,
    value: V,
    left: Link<V>,
    right: Link<V>,
    /// Longest downward path in nodes; an empty link has height 0.
    height: u32,
    /// Smallest key in the subtree.
    lo: VirtAddr,
    /// Largest interval end in the subtree.
    hi: VirtAddr,
    /// Widest free gap between two adjacent intervals of the subtree.
    max_gap: usize,
}

impl<V: GapValue> Node<V> {
    fn new(key: VirtAddr, value: V) -> Self {
        let hi = value.gap_end();
        Self {
            key,
            value,
            left: None,
            right: None,
            height: 1,
            lo: key,
            hi,
            max_gap: 0,
        }
    }

    fn height_of(node: Option<&Node<V>>) -> u32 {
        node.map_or(0, |node| node.height)
    }

    fn gap_of(node: Option<&Node<V>>) -> usize {
        node.map_or(0, |node| node.max_gap)
    }

    /// Refreshes the cached fields from this interval and its children.
    ///
    /// Every operation calls it on the nodes of the path it changed, which is
    /// what keeps [`Node::max_gap`] usable as a pruning bound.
    fn pull(&mut self) {
        let left = self.left.as_deref();
        let right = self.right.as_deref();
        let end = self.value.gap_end();
        self.height = 1 + Node::height_of(left).max(Node::height_of(right));
        // Keys follow the search order, so the lowest start is the leftmost
        // key. The highest end takes the children's maximum rather than the
        // rightmost interval's end, so that a value whose end grew past its
        // neighbours cannot hide an occupied region from a gap search.
        self.lo = left.map_or(self.key, |left| left.lo);
        self.hi = end
            .max(left.map_or(end, |left| left.hi))
            .max(right.map_or(end, |right| right.hi));
        self.max_gap = Node::gap_of(left)
            .max(Node::gap_of(right))
            .max(left.map_or(0, |left| width(left.hi, self.key)))
            .max(right.map_or(0, |right| width(end, right.lo)));
    }

    /// Rotates so that the right child takes this position.
    fn rotate_left(mut top: Box<Self>) -> Box<Self> {
        let Some(mut new_top) = top.right.take() else {
            return top;
        };
        top.right = new_top.left.take();
        top.pull();
        new_top.left = Some(top);
        new_top.pull();
        new_top
    }

    /// Rotates so that the left child takes this position.
    fn rotate_right(mut top: Box<Self>) -> Box<Self> {
        let Some(mut new_top) = top.left.take() else {
            return top;
        };
        top.left = new_top.right.take();
        top.pull();
        new_top.right = Some(top);
        new_top.pull();
        new_top
    }

    /// Restores the height balance of a node whose children changed.
    fn balance(mut node: Box<Self>) -> Box<Self> {
        node.pull();
        let left_height = Node::height_of(node.left.as_deref());
        let right_height = Node::height_of(node.right.as_deref());
        if left_height > right_height + 1 {
            let left = node.left.as_deref();
            let outer = Node::height_of(left.and_then(|left| left.left.as_deref()));
            let inner = Node::height_of(left.and_then(|left| left.right.as_deref()));
            // The height test above proves the heavy child exists.
            let Some(mut left) = node.left.take() else {
                return node;
            };
            if inner > outer {
                left = Self::rotate_left(left);
            }
            node.left = Some(left);
            Self::rotate_right(node)
        } else if right_height > left_height + 1 {
            let right = node.right.as_deref();
            let inner = Node::height_of(right.and_then(|right| right.left.as_deref()));
            let outer = Node::height_of(right.and_then(|right| right.right.as_deref()));
            let Some(mut right) = node.right.take() else {
                return node;
            };
            if inner > outer {
                right = Self::rotate_right(right);
            }
            node.right = Some(right);
            Self::rotate_left(node)
        } else {
            node
        }
    }

    fn insert(link: &mut Link<V>, key: VirtAddr, value: V) -> Option<V> {
        let Some(mut node) = link.take() else {
            *link = Some(Box::new(Node::new(key, value)));
            return None;
        };
        let previous = match key.cmp(&node.key) {
            Ordering::Less => Self::insert(&mut node.left, key, value),
            Ordering::Greater => Self::insert(&mut node.right, key, value),
            Ordering::Equal => Some(core::mem::replace(&mut node.value, value)),
        };
        *link = Some(Self::balance(node));
        previous
    }

    fn remove(link: &mut Link<V>, key: VirtAddr) -> Option<V> {
        let mut node = link.take()?;
        match key.cmp(&node.key) {
            Ordering::Less => {
                let removed = Self::remove(&mut node.left, key);
                *link = Some(Self::balance(node));
                removed
            }
            Ordering::Greater => {
                let removed = Self::remove(&mut node.right, key);
                *link = Some(Self::balance(node));
                removed
            }
            // A node with one child steps out of the tree in its child's
            // place, which keeps the search order the child already satisfies.
            Ordering::Equal if node.left.is_none() => {
                let Node { value, right, .. } = *node;
                *link = right.map(Self::balance);
                Some(value)
            }
            Ordering::Equal if node.right.is_none() => {
                let Node { value, left, .. } = *node;
                *link = left.map(Self::balance);
                Some(value)
            }
            // A node with two children stays where it is and takes over the
            // entry that follows it, which is the lowest key of the right
            // subtree and has no left child of its own. Its left subtree is
            // not touched, and popping the successor leaves the right subtree
            // balanced, so only this node needs the rebalance below.
            Ordering::Equal => {
                let mut right = node.right.take();
                if let Some((lowest_key, lowest_value)) = Self::pop_lowest(&mut right) {
                    let removed = core::mem::replace(&mut node.value, lowest_value);
                    node.key = lowest_key;
                    node.right = right;
                    *link = Some(Self::balance(node));
                    return Some(removed);
                }
                // Reaching this needs an empty right subtree, which the arm
                // above already returned for; the left one takes the position.
                let Node { value, left, .. } = *node;
                *link = left.map(Self::balance);
                Some(value)
            }
        }
    }

    /// Removes and returns the lowest entry of a subtree.
    fn pop_lowest(link: &mut Link<V>) -> Option<(VirtAddr, V)> {
        let mut node = link.take()?;
        if node.left.is_some() {
            let lowest = Self::pop_lowest(&mut node.left);
            *link = Some(Self::balance(node));
            lowest
        } else {
            let Node {
                key, value, right, ..
            } = *node;
            *link = right;
            Some((key, value))
        }
    }

    fn update<F, R>(link: &mut Link<V>, key: VirtAddr, f: &mut F) -> Option<R>
    where
        F: FnMut(&mut V) -> R,
    {
        let mut node = link.take()?;
        let result = match key.cmp(&node.key) {
            Ordering::Less => Self::update(&mut node.left, key, f),
            Ordering::Greater => Self::update(&mut node.right, key, f),
            Ordering::Equal => Some(f(&mut node.value)),
        };
        // The callback may have moved the interval's end, so the cached bounds
        // of this node and of every ancestor have to be recomputed; a node on
        // an unsuccessful lookup is simply put back.
        *link = Some(Self::balance(node));
        result
    }

    /// Visits the entries whose key lies in `[from, until)` in ascending order.
    ///
    /// The walk follows the search order and prunes a subtree whose keys all
    /// fall outside the window, so it reaches the window in one descent and
    /// then steps through its entries without looking any of them up again.
    /// Keys are not changed, so no rebalancing is needed; only the cached
    /// bounds are refreshed on the way back up.
    fn update_range<F>(link: &mut Link<V>, from: VirtAddr, until: VirtAddr, f: &mut F)
    where
        F: FnMut(VirtAddr, &mut V),
    {
        let Some(node) = link.as_deref_mut() else {
            return;
        };
        if node.key >= from {
            Self::update_range(&mut node.left, from, until, f);
        }
        if node.key >= from && node.key < until {
            f(node.key, &mut node.value);
        }
        if node.key < until {
            Self::update_range(&mut node.right, from, until, f);
        }
        node.pull();
    }

    /// Descends toward the leftmost free gap of at least `size` bytes.
    ///
    /// `cursor` is the lowest address not yet known to be occupied: it enters
    /// the search at the query's lower bound and leaves it at the highest end
    /// the walk covered. Returns the gap's bounds, or `None` after having
    /// advanced the cursor past this subtree.
    ///
    /// Every candidate check is clamped to `max`, and a frame whose cursor no
    /// longer leaves room below `max` gives up at once: later gaps start even
    /// higher, so nothing is missed and the abandoned descent costs one unwind.
    fn search_gap(
        node: Option<&Node<V>>,
        cursor: &mut VirtAddr,
        max: VirtAddr,
        size: usize,
    ) -> Option<(VirtAddr, VirtAddr)> {
        let node = node?;
        if !fits(*cursor, max, size) {
            return None;
        }
        if node.hi <= *cursor {
            // Every interval of this subtree ends at or below the cursor, so
            // the window opens above the whole subtree: none of its internal
            // gaps can qualify, and the cursor already stands past them.
            return None;
        }
        if node.lo > *cursor {
            // The window opens inside the gap in front of this subtree.
            if fits(*cursor, node.lo.min(max), size) {
                return Some((*cursor, node.lo.min(max)));
            }
            *cursor = node.lo;
        }
        if node.max_gap < size {
            // No gap between this subtree's intervals is wide enough, so the
            // whole subtree is stepped over instead of descended into.
            *cursor = node.hi.max(*cursor);
            return None;
        }
        if let Some(gap) = Self::search_gap(node.left.as_deref(), cursor, max, size) {
            return Some(gap);
        }
        if node.key > *cursor && fits(*cursor, node.key.min(max), size) {
            return Some((*cursor, node.key.min(max)));
        }
        *cursor = node.value.gap_end().max(*cursor);
        Self::search_gap(node.right.as_deref(), cursor, max, size)
    }
}

/// An ordered map from VMA start addresses to VMAs, augmented with the widest
/// free gap of every subtree.
///
/// Entries are found by key and by neighbour ([`Self::floor`], [`Self::below`],
/// [`Self::ceil`]), iterated in address order, and searched for empty space
/// ([`Self::lowest_gap`]) in time proportional to the height of the tree.
pub(crate) struct GapTree<V> {
    root: Link<V>,
}

impl<V: GapValue> GapTree<V> {
    /// Creates an empty tree.
    pub(crate) const fn new() -> Self {
        Self { root: None }
    }

    /// Drops every entry.
    pub(crate) fn clear(&mut self) {
        self.root = None;
    }

    /// Returns the value stored at `key`.
    pub(crate) fn get(&self, key: VirtAddr) -> Option<&V> {
        let mut node = self.root.as_deref();
        while let Some(current) = node {
            match key.cmp(&current.key) {
                Ordering::Less => node = current.left.as_deref(),
                Ordering::Greater => node = current.right.as_deref(),
                Ordering::Equal => return Some(&current.value),
            }
        }
        None
    }

    /// Returns the entry with the greatest key at or below `key`.
    pub(crate) fn floor(&self, key: VirtAddr) -> Option<(VirtAddr, &V)> {
        self.greatest(key, true)
    }

    /// Returns the entry with the greatest key strictly below `key`.
    pub(crate) fn below(&self, key: VirtAddr) -> Option<(VirtAddr, &V)> {
        self.greatest(key, false)
    }

    /// Returns the entry with the smallest key at or above `key`.
    pub(crate) fn ceil(&self, key: VirtAddr) -> Option<(VirtAddr, &V)> {
        let mut found = None;
        let mut node = self.root.as_deref();
        while let Some(current) = node {
            if current.key >= key {
                found = Some((current.key, &current.value));
                node = current.left.as_deref();
            } else {
                node = current.right.as_deref();
            }
        }
        found
    }

    /// Walks down from the root keeping the last key that passes the bound, so
    /// the search for the greatest one ends at the deepest entry that fits.
    fn greatest(&self, key: VirtAddr, inclusive: bool) -> Option<(VirtAddr, &V)> {
        let mut found = None;
        let mut node = self.root.as_deref();
        while let Some(current) = node {
            if current.key < key || (inclusive && current.key == key) {
                found = Some((current.key, &current.value));
                node = current.right.as_deref();
            } else {
                node = current.left.as_deref();
            }
        }
        found
    }

    /// Iterates the entries in ascending key order.
    pub(crate) fn iter(&self) -> Iter<'_, V> {
        self.window(VirtAddr::from_usize(0), None)
    }

    /// Iterates the entries with a key in `[from, until)`.
    pub(crate) fn iter_range(&self, from: VirtAddr, until: VirtAddr) -> Iter<'_, V> {
        self.window(from, Some(until))
    }

    fn window(&self, from: VirtAddr, until: Option<VirtAddr>) -> Iter<'_, V> {
        let mut iter = Iter {
            stack: [None; STACK_DEPTH],
            depth: 0,
            until,
        };
        let mut node = self.root.as_deref();
        while let Some(current) = node {
            if current.key >= from {
                // Everything from this node up is still to come, so keep it as
                // the path's next step and look lower.
                iter.push(current);
                node = current.left.as_deref();
            } else {
                node = current.right.as_deref();
            }
        }
        iter
    }

    /// Inserts `value` at `key`, returning the value previously stored there.
    pub(crate) fn insert(&mut self, key: VirtAddr, value: V) -> Option<V> {
        Node::insert(&mut self.root, key, value)
    }

    /// Removes the entry stored at `key`.
    pub(crate) fn remove(&mut self, key: VirtAddr) -> Option<V> {
        Node::remove(&mut self.root, key)
    }

    /// Applies `f` to the value stored at `key` and refreshes the search
    /// bounds along the path, so `f` may move the interval the value occupies.
    ///
    /// `f` runs at most once, and the tree is untouched when `key` is absent.
    pub(crate) fn update<F, R>(&mut self, key: VirtAddr, mut f: F) -> Option<R>
    where
        F: FnMut(&mut V) -> R,
    {
        Node::update(&mut self.root, key, &mut f)
    }

    /// Applies `f` to every value whose key lies in `[from, until)`, in
    /// ascending key order, refreshing the search bounds the walk passes.
    ///
    /// `f` may move the interval a value occupies but not its key. The window
    /// is reached in one descent and each of its entries is visited once, so a
    /// run of adjacent entries costs the descent plus the run itself instead
    /// of a fresh lookup per entry.
    pub(crate) fn update_range<F>(&mut self, from: VirtAddr, until: VirtAddr, mut f: F)
    where
        F: FnMut(VirtAddr, &mut V),
    {
        Node::update_range(&mut self.root, from, until, &mut f);
    }

    /// Returns the bounds of the leftmost free gap of at least `size` bytes in
    /// `[min, max)`.
    ///
    /// The gap ends at the next interval, or at `max` when everything above it
    /// is free; `None` means the window holds no gap that wide.
    pub(crate) fn lowest_gap(
        &self,
        min: VirtAddr,
        max: VirtAddr,
        size: usize,
    ) -> Option<(VirtAddr, VirtAddr)> {
        let mut cursor = min;
        if let Some(gap) = Node::search_gap(self.root.as_deref(), &mut cursor, max, size) {
            return Some(gap);
        }
        // The tail gap from the tree's highest end to `max` belongs to no
        // subtree, so it is checked here; an empty tree leaves the cursor at
        // `min` and answers the whole window.
        fits(cursor, max, size).then_some((cursor, max))
    }
}

/// Forward iterator over a window of a [`GapTree`].
///
/// Keeps the descent path to the next entry inline instead of allocating, so
/// iteration over the address space works on paths that must not allocate.
pub(crate) struct Iter<'a, V> {
    stack: [Option<&'a Node<V>>; STACK_DEPTH],
    depth: usize,
    until: Option<VirtAddr>,
}

impl<'a, V: GapValue> Iter<'a, V> {
    fn push(&mut self, node: &'a Node<V>) {
        debug_assert!(self.depth < STACK_DEPTH);
        self.stack[self.depth] = Some(node);
        self.depth += 1;
    }

    fn push_lowest_spine(&mut self, mut node: Option<&'a Node<V>>) {
        while let Some(current) = node {
            self.push(current);
            node = current.left.as_deref();
        }
    }

    fn pop(&mut self) -> Option<&'a Node<V>> {
        if self.depth == 0 {
            return None;
        }
        self.depth -= 1;
        self.stack[self.depth].take()
    }
}

impl<'a, V: GapValue> Iterator for Iter<'a, V> {
    type Item = (VirtAddr, &'a V);

    fn next(&mut self) -> Option<Self::Item> {
        let node = self.pop()?;
        if self.until.is_some_and(|until| node.key >= until) {
            // Keys arrive in ascending order, so the window is exhausted.
            self.depth = 0;
            return None;
        }
        self.push_lowest_spine(node.right.as_deref());
        Some((node.key, &node.value))
    }
}

unittest::path_mod_test!(tests, "../ut-tests/gap_tree.rs");
