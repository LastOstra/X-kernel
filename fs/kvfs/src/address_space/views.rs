// SPDX-License-Identifier: Apache-2.0
// Copyright 2025 KylinSoft Co., Ltd. <https://www.kylinos.cn/>
// See LICENSES for license details.

//! Mapped-view registration and invalidation notifications.

use alloc::{
    sync::{Arc, Weak},
    vec::Vec,
};

use vmobj::{
    MappingView, MappingViewId, MappingViewNotifier, MappingViewRange, MappingViewSpec,
    ObjectInvalidateWork, ObjectViewHit, next_mapping_view_id,
};

use super::AddressSpace;

struct AddressSpaceViewRegistration {
    address_space: Weak<AddressSpace>,
    id: MappingViewId,
}

/// Lifetime guard for a VMA registered in an inode address space.
#[derive(Clone)]
pub struct AddressSpaceViewGuard {
    inner: Arc<AddressSpaceViewRegistration>,
}

impl AddressSpaceViewGuard {
    /// Returns the stable registration id kept alive by this guard.
    pub fn id(&self) -> MappingViewId {
        self.inner.id
    }
}

impl Drop for AddressSpaceViewRegistration {
    fn drop(&mut self) {
        if let Some(address_space) = self.address_space.upgrade() {
            address_space.unregister_view(self.id);
        }
    }
}

pub(super) struct RegisteredView {
    view: MappingView,
    notifier: Option<Arc<dyn MappingViewNotifier>>,
}

/// View hits plus the notifier pairs that must observe them for one
/// object-side invalidation event.
type ViewInvalidationTargets = (
    Vec<ObjectViewHit>,
    Vec<(ObjectViewHit, Arc<dyn MappingViewNotifier>)>,
);

impl AddressSpace {
    /// Registers a VMA view of this inode address space.
    pub fn register_view(self: &Arc<Self>, spec: MappingViewSpec) -> AddressSpaceViewGuard {
        let id = next_mapping_view_id();
        self.views.lock().insert(
            id,
            RegisteredView {
                view: MappingView::new(
                    id,
                    spec.mm_id,
                    MappingViewRange {
                        vma_start: spec.vma_start,
                        vma_len: spec.vma_len,
                        object_start: spec.object_start,
                        object_len: spec.object_len,
                    },
                    spec.kind,
                ),
                notifier: spec.notifier,
            },
        );
        AddressSpaceViewGuard {
            inner: Arc::new(AddressSpaceViewRegistration {
                address_space: Arc::downgrade(self),
                id,
            }),
        }
    }

    fn unregister_view(&self, id: MappingViewId) {
        self.views.lock().remove(&id);
    }

    pub(super) fn invalidate_mappings_from(&self, object_start: u64) {
        let targets = self.collect_view_hits(object_start, u64::MAX);
        let (hits, _) = &targets;
        // The work range must stay a `usize` length, so bound it by the
        // farthest registered view end instead of the sentinel event end.
        let object_end = hits
            .iter()
            .map(|hit| hit.object_end())
            .max()
            .unwrap_or(object_start);
        self.emit_view_invalidation(object_start, object_end, targets);
    }

    /// Invalidates registered views overlapping `[start, end)`.
    ///
    /// Unlike [`Self::invalidate_mappings_from`], the emitted work range is
    /// exactly `[start, end)`, mirroring Linux `unmap_mapping_range()` with
    /// a bounded hole length. An empty or reversed range collects no hits
    /// and emits nothing.
    pub(super) fn invalidate_mappings_range(&self, start: u64, end: u64) {
        self.emit_view_invalidation(start, end, self.collect_view_hits(start, end));
    }

    /// Emits one object-side invalidation event to the collected targets.
    ///
    /// The work range is `[start, end)`. When that span cannot be expressed
    /// as a `usize` length, it is clipped to the farthest hit:
    /// `collect_view_hits` keeps every hit within a `usize` span of
    /// `start`, so the clipped range still covers all hits without
    /// tripping `ObjectInvalidateWork`'s range validation.
    fn emit_view_invalidation(&self, start: u64, end: u64, targets: ViewInvalidationTargets) {
        let (hits, notifiers) = targets;
        if hits.is_empty() {
            return;
        }
        let len = match usize::try_from(end - start) {
            Ok(len) => len,
            Err(_) => usize::try_from(
                hits.iter()
                    .map(|hit| hit.object_end())
                    .max()
                    .unwrap_or(start)
                    - start,
            )
            .unwrap_or(usize::MAX),
        };
        let work = ObjectInvalidateWork::new(self.object_id, start, len, hits);
        for (hit, notifier) in notifiers {
            notifier.invalidate(&work, &hit);
        }
    }

    /// Collects view hits and notifiers for an object-side invalidation event
    /// `[start, end)`. Each hit is clipped by `page_hit` to the overlap of
    /// the event range with the registered view, so every hit stays within
    /// `[start, end)` and satisfies `ObjectInvalidateWork`'s coverage check.
    fn collect_view_hits(&self, start: u64, end: u64) -> ViewInvalidationTargets {
        let mut hits = Vec::new();
        let mut notifiers = Vec::new();
        for registered in self.views.lock().values() {
            // Clip the event end to the registered view before converting to
            // the `usize` length `page_hit` expects; a zero-length event —
            // an empty range or a view ending at or before `start` — never
            // yields a hit.
            let event_end = end.min(registered.view.object_end());
            let Some(event_len) = event_end
                .checked_sub(start)
                .filter(|len| *len > 0)
                .and_then(|len| usize::try_from(len).ok())
            else {
                continue;
            };
            let Some(hit) = registered.view.page_hit(start, event_len) else {
                continue;
            };
            hits.push(hit.clone());
            if let Some(notifier) = &registered.notifier {
                notifiers.push((hit, notifier.clone()));
            }
        }
        (hits, notifiers)
    }
}
