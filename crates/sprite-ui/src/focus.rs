//! Focus handles, weak focus handles, focus tree containment, and tab-stop ordering.

use std::cmp::Ordering;
use std::num::NonZeroU32;
use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
use std::sync::{Arc, Weak};

use parking_lot::RwLock;
use rustc_hash::FxHashMap;

use crate::app::{App, Window};
use crate::entity::Entity;
use crate::id::FocusId;

/// Event emitted when a [`FocusHandle`] loses focus.
#[derive(Clone, Debug)]
pub struct FocusOutEvent {
    /// Weak handle to the focus node that lost focus (or `blurred == handle` checks).
    pub blurred: WeakFocusHandle,
}

/// Internal focus transition record comparing previous and current focus paths.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct WindowFocusEvent {
    pub(crate) previous_focus_path: Vec<FocusId>,
    pub(crate) current_focus_path: Vec<FocusId>,
}

impl WindowFocusEvent {
    /// Returns `true` if `id` entered the active focus path.
    pub(crate) fn is_focus_in(&self, id: FocusId) -> bool {
        !self.previous_focus_path.contains(&id) && self.current_focus_path.contains(&id)
    }

    /// Returns `true` if `id` left the active focus path.
    pub(crate) fn is_focus_out(&self, id: FocusId) -> bool {
        self.previous_focus_path.contains(&id) && !self.current_focus_path.contains(&id)
    }
}

#[derive(Debug)]
pub(crate) struct FocusSlot {
    generation: NonZeroU32,
    ref_count: AtomicUsize,
    alive: bool,
}

/// Generational table backing [`FocusHandle`] and [`WeakFocusHandle`] lifetimes.
#[derive(Debug, Default)]
pub struct FocusTable {
    slots: Vec<FocusSlot>,
    free_slots: Vec<u32>,
    dropped_ids: Vec<FocusId>,
}

/// Thread-safe shared focus handle table.
pub type FocusMap = RwLock<FocusTable>;

impl FocusTable {
    /// Creates an empty [`FocusTable`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Allocates a new live [`FocusId`] with `ref_count == 1`.
    pub fn insert(&mut self) -> FocusId {
        if let Some(slot_idx) = self.free_slots.pop()
            && let Some(slot) = self.slots.get_mut(slot_idx as usize)
        {
            slot.ref_count.store(1, AtomicOrdering::SeqCst);
            slot.alive = true;
            return FocusId::from_parts(slot_idx, slot.generation);
        }
        let Ok(slot_idx) = u32::try_from(self.slots.len()) else {
            panic!("FocusTable slot capacity exceeded u32::MAX");
        };
        let generation = NonZeroU32::MIN;
        self.slots.push(FocusSlot {
            generation,
            ref_count: AtomicUsize::new(1),
            alive: true,
        });
        FocusId::from_parts(slot_idx, generation)
    }

    fn get(&self, id: FocusId) -> Option<&FocusSlot> {
        let generation = id.generation()?;
        let slot = self.slots.get(id.slot() as usize)?;
        if slot.generation == generation && slot.alive {
            Some(slot)
        } else {
            None
        }
    }

    /// Reclaims dropped focus slots, bumping generations so stale [`WeakFocusHandle`]s stay dead.
    pub fn reclaim_dropped(&mut self) -> Vec<FocusId> {
        let mut reclaimed = Vec::new();
        let dropped = std::mem::take(&mut self.dropped_ids);
        for id in dropped {
            let Some(generation) = id.generation() else {
                continue;
            };
            let slot_idx = id.slot();
            let Some(slot) = self.slots.get_mut(slot_idx as usize) else {
                continue;
            };
            if slot.generation != generation || slot.ref_count.load(AtomicOrdering::SeqCst) != 0 {
                continue;
            }
            slot.alive = false;
            slot.generation = crate::id::next_generation(slot.generation);
            self.free_slots.push(slot_idx);
            reclaimed.push(id);
        }
        reclaimed
    }
}

#[inline]
fn atomic_incr_if_not_zero(counter: &AtomicUsize) -> bool {
    counter
        .fetch_update(AtomicOrdering::SeqCst, AtomicOrdering::SeqCst, |v| {
            (v > 0).then_some(v + 1)
        })
        .is_ok()
}

#[inline]
fn atomic_decr_if_not_zero(counter: &AtomicUsize) -> Option<usize> {
    counter
        .fetch_update(AtomicOrdering::SeqCst, AtomicOrdering::SeqCst, |v| {
            (v > 0).then_some(v - 1)
        })
        .ok()
}

/// Strong reference-counted handle to a focusable UI node.
pub struct FocusHandle {
    pub(crate) id: FocusId,
    handles: Arc<FocusMap>,
    /// Ordering index when participating in tab navigation.
    pub tab_index: isize,
    /// Whether this handle acts as a tab stop.
    pub tab_stop: bool,
}

impl FocusHandle {
    /// Allocates a new [`FocusHandle`] in `handles` (`tab_index = 0`, `tab_stop = false`).
    pub fn new(handles: &Arc<FocusMap>) -> Self {
        let id = handles.write().insert();
        Self {
            id,
            handles: Arc::clone(handles),
            tab_index: 0,
            tab_stop: false,
        }
    }

    /// Reconstructs a strong [`FocusHandle`] for `id` if it is still live in `handles`.
    pub(crate) fn for_id(id: FocusId, handles: &Arc<FocusMap>) -> Option<Self> {
        let upgraded = {
            let guard = handles.read();
            let slot = guard.get(id)?;
            let ok = atomic_incr_if_not_zero(&slot.ref_count);
            drop(guard);
            ok
        };
        upgraded.then(|| Self {
            id,
            handles: Arc::clone(handles),
            tab_index: 0,
            tab_stop: false,
        })
    }

    /// Sets the tab ordering index for this handle.
    pub fn tab_index(mut self, index: isize) -> Self {
        self.tab_index = index;
        self
    }

    /// Sets whether this handle participates as a tab stop.
    pub fn tab_stop(mut self, tab_stop: bool) -> Self {
        self.tab_stop = tab_stop;
        self
    }

    /// Downgrades to a non-retaining [`WeakFocusHandle`].
    pub fn downgrade(&self) -> WeakFocusHandle {
        WeakFocusHandle {
            id: self.id,
            handles: Arc::downgrade(&self.handles),
        }
    }

    /// Returns the underlying generational [`FocusId`].
    pub fn focus_id(&self) -> FocusId {
        self.id
    }

    /// Moves keyboard focus in `window` to this handle.
    pub fn focus(&self, window: &mut Window) {
        window.focus(self);
    }

    /// Returns `true` if this handle is currently focused in `window`.
    pub fn is_focused(&self, window: &Window) -> bool {
        self.id.is_focused(window)
    }

    /// Returns `true` if this handle or any descendant in `window` has focus.
    pub fn contains_focused(&self, window: &Window, cx: &App) -> bool {
        self.id.contains_focused(window, cx)
    }

    /// Returns `true` if this handle lies within the currently focused handle's subtree.
    pub fn within_focused(&self, window: &Window, cx: &App) -> bool {
        self.id.within_focused(window, cx)
    }

    /// Returns `true` if `other` is a descendant of (or equal to) `self` in `window`.
    pub fn contains(&self, other: &Self, window: &Window) -> bool {
        self.id.contains(other.id, window)
    }
}

impl Clone for FocusHandle {
    fn clone(&self) -> Self {
        {
            let guard = self.handles.read();
            if let Some(slot) = guard.get(self.id) {
                let _ = atomic_incr_if_not_zero(&slot.ref_count);
            }
        }
        Self {
            id: self.id,
            handles: Arc::clone(&self.handles),
            tab_index: self.tab_index,
            tab_stop: self.tab_stop,
        }
    }
}

impl Drop for FocusHandle {
    fn drop(&mut self) {
        let should_queue = {
            let guard = self.handles.read();
            if let Some(slot) = guard.get(self.id) {
                atomic_decr_if_not_zero(&slot.ref_count) == Some(1)
            } else {
                false
            }
        };
        if should_queue {
            let mut guard = self.handles.write();
            if let Some(slot) = guard.get(self.id)
                && slot.ref_count.load(AtomicOrdering::SeqCst) == 0
            {
                guard.dropped_ids.push(self.id);
            }
        }
    }
}

impl std::fmt::Debug for FocusHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FocusHandle")
            .field("id", &self.id)
            .field("tab_index", &self.tab_index)
            .field("tab_stop", &self.tab_stop)
            .finish()
    }
}

impl PartialEq for FocusHandle {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl Eq for FocusHandle {}

impl PartialEq<WeakFocusHandle> for FocusHandle {
    fn eq(&self, other: &WeakFocusHandle) -> bool {
        self.id == other.id
    }
}

impl std::hash::Hash for FocusHandle {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.id.hash(state);
    }
}

/// Non-retaining weak reference to a [`FocusHandle`].
#[derive(Clone)]
pub struct WeakFocusHandle {
    pub(crate) id: FocusId,
    handles: Weak<FocusMap>,
}

impl WeakFocusHandle {
    pub(crate) fn from_id(id: FocusId, handles: &Arc<FocusMap>) -> Self {
        Self {
            id,
            handles: Arc::downgrade(handles),
        }
    }

    /// Attempts to upgrade to a strong [`FocusHandle`] if still live.
    pub fn upgrade(&self) -> Option<FocusHandle> {
        let handles = self.handles.upgrade()?;
        let upgraded = {
            let guard = handles.read();
            let slot = guard.get(self.id)?;
            let ok = atomic_incr_if_not_zero(&slot.ref_count);
            drop(guard);
            ok
        };
        if upgraded {
            Some(FocusHandle {
                id: self.id,
                handles,
                tab_index: 0,
                tab_stop: false,
            })
        } else {
            None
        }
    }
}

impl std::fmt::Debug for WeakFocusHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WeakFocusHandle")
            .field("id", &self.id)
            .finish()
    }
}

impl PartialEq for WeakFocusHandle {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl Eq for WeakFocusHandle {}

impl PartialEq<FocusHandle> for WeakFocusHandle {
    fn eq(&self, other: &FocusHandle) -> bool {
        self.id == other.id
    }
}

impl std::hash::Hash for WeakFocusHandle {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.id.hash(state);
    }
}

impl FocusId {
    /// Returns `true` if this ID is the active focus in `window` while the window is active.
    pub fn is_focused(&self, window: &Window) -> bool {
        window.is_window_active() && window.focused_id() == Some(*self)
    }

    /// Returns `true` if `self` equals or is an ancestor of the currently focused node in
    /// `window` while the window is active.
    pub fn contains_focused(&self, window: &Window, cx: &App) -> bool {
        if !window.is_window_active() {
            return false;
        }
        let Some(focused) = window.focused(cx) else {
            return false;
        };
        self.contains(focused.focus_id(), window)
    }

    /// Returns `true` if `self` is a descendant of (or equal to) the currently focused node in
    /// `window` while the window is active.
    pub fn within_focused(&self, window: &Window, cx: &App) -> bool {
        if !window.is_window_active() {
            return false;
        }
        let Some(focused) = window.focused(cx) else {
            return false;
        };
        focused.focus_id().contains(*self, window)
    }

    /// Returns `true` if `other` is equal to or a descendant of `self` in `window`'s focus tree.
    pub fn contains(&self, other: Self, window: &Window) -> bool {
        window.focus_tree_contains(*self, other)
    }
}

/// Trait implemented by views/elements that expose a [`FocusHandle`].
pub trait Focusable: 'static {
    /// Returns the primary [`FocusHandle`] for this object.
    fn focus_handle(&self, cx: &App) -> FocusHandle;
}

impl<V: Focusable> Focusable for Entity<V> {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.read(cx).focus_handle(cx)
    }
}

#[derive(Clone, Debug, Default)]
struct FocusTreeNode {
    focus_id: Option<FocusId>,
    parent: Option<usize>,
}

/// Parent-linked hierarchy of focusable nodes within a window frame.
#[derive(Clone, Debug, Default)]
#[allow(dead_code)]
pub(crate) struct FocusTree {
    nodes: Vec<FocusTreeNode>,
    stack: Vec<usize>,
    by_focus: FxHashMap<FocusId, usize>,
}

#[allow(dead_code)]
impl FocusTree {
    pub(crate) fn clear(&mut self) {
        self.nodes.clear();
        self.stack.clear();
        self.by_focus.clear();
    }

    pub(crate) fn push_node(&mut self) -> usize {
        let parent = self.stack.last().copied();
        let idx = self.nodes.len();
        self.nodes.push(FocusTreeNode {
            focus_id: None,
            parent,
        });
        self.stack.push(idx);
        idx
    }

    pub(crate) fn pop_node(&mut self) {
        self.stack.pop();
    }

    pub(crate) fn set_focus_id(&mut self, id: FocusId) {
        if let Some(&idx) = self.stack.last()
            && let Some(node) = self.nodes.get_mut(idx)
        {
            node.focus_id = Some(id);
            self.by_focus.insert(id, idx);
        }
    }

    pub(crate) fn focus_contains(&self, parent: FocusId, child: FocusId) -> bool {
        if parent == child {
            return true;
        }
        let Some(&mut_idx) = self.by_focus.get(&child) else {
            return false;
        };
        let mut cur = Some(mut_idx);
        while let Some(idx) = cur {
            let Some(node) = self.nodes.get(idx) else {
                break;
            };
            if node.focus_id == Some(parent) {
                return true;
            }
            cur = node.parent;
        }
        false
    }

    pub(crate) fn focus_path(&self, target: FocusId) -> Vec<FocusId> {
        let Some(&idx) = self.by_focus.get(&target) else {
            return vec![target];
        };
        let mut path = Vec::new();
        let mut cur = Some(idx);
        while let Some(node_idx) = cur {
            let Some(node) = self.nodes.get(node_idx) else {
                break;
            };
            if let Some(id) = node.focus_id {
                path.push(id);
            }
            cur = node.parent;
        }
        path.reverse();
        if path.is_empty() {
            path.push(target);
        }
        path
    }
}

/// Operation recorded in [`TabStopMap`] for view-cache replay.
#[derive(Debug, Clone)]
pub enum TabStopOperation {
    /// Insert a focus handle into the current group path.
    Insert(FocusHandle),
    /// Begin a tab group with the given tab index.
    Group(isize),
    /// Close the most recent tab group.
    GroupEnd,
}

impl TabStopOperation {
    fn focus_handle(&self) -> Option<&FocusHandle> {
        match self {
            Self::Insert(handle) => Some(handle),
            Self::Group(_) | Self::GroupEnd => None,
        }
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct TabStopNode {
    path: Vec<isize>,
    node_insertion_index: usize,
    tab_stop: bool,
}

impl Ord for TabStopNode {
    fn cmp(&self, other: &Self) -> Ordering {
        self.path
            .cmp(&other.path)
            .then_with(|| self.node_insertion_index.cmp(&other.node_insertion_index))
    }
}

impl PartialOrd for TabStopNode {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Ordered collection of tab-navigable focus handles with nested tab groups.
#[derive(Debug, Default)]
pub(crate) struct TabStopMap {
    current_path: Vec<isize>,
    pub(crate) insertion_history: Vec<TabStopOperation>,
    by_id: FxHashMap<FocusId, TabStopNode>,
    order: Vec<TabStopNode>,
}

#[allow(dead_code)]
impl TabStopMap {
    pub(crate) fn insert(&mut self, focus_handle: &FocusHandle) {
        self.insertion_history
            .push(TabStopOperation::Insert(focus_handle.clone()));
        let mut path = self.current_path.clone();
        path.push(focus_handle.tab_index);
        let node = TabStopNode {
            path,
            node_insertion_index: self.insertion_history.len() - 1,
            tab_stop: focus_handle.tab_stop,
        };
        if let Some(prev) = self.by_id.insert(focus_handle.id, node.clone())
            && let Ok(pos) = self.order.binary_search(&prev)
        {
            self.order.remove(pos);
        }
        let insert_pos = match self.order.binary_search(&node) {
            Ok(pos) | Err(pos) => pos,
        };
        self.order.insert(insert_pos, node);
    }

    pub(crate) fn begin_group(&mut self, tab_index: isize) {
        self.insertion_history
            .push(TabStopOperation::Group(tab_index));
        self.current_path.push(tab_index);
    }

    pub(crate) fn end_group(&mut self) {
        self.insertion_history.push(TabStopOperation::GroupEnd);
        self.current_path.pop();
    }

    pub(crate) fn clear(&mut self) {
        self.current_path.clear();
        self.insertion_history.clear();
        self.by_id.clear();
        self.order.clear();
    }

    pub(crate) fn replay(&mut self, operations: &[TabStopOperation]) {
        for op in operations {
            match op {
                TabStopOperation::Insert(handle) => self.insert(handle),
                TabStopOperation::Group(idx) => self.begin_group(*idx),
                TabStopOperation::GroupEnd => self.end_group(),
            }
        }
    }

    pub(crate) fn paint_index(&self) -> usize {
        self.insertion_history.len()
    }

    pub(crate) fn next(&self, focused_id: Option<&FocusId>) -> Option<FocusHandle> {
        let Some(focused_id) = focused_id else {
            return self
                .order
                .iter()
                .find(|node| node.tab_stop)
                .and_then(|node| self.focus_handle_for_order(node));
        };

        let Some(node) = self.by_id.get(focused_id) else {
            return self.next(None);
        };
        let Ok(idx) = self.order.binary_search(node) else {
            return self.next(None);
        };

        if let Some(next_node) = self.order[idx + 1..].iter().find(|n| n.tab_stop) {
            self.focus_handle_for_order(next_node)
        } else {
            self.next(None)
        }
    }

    pub(crate) fn prev(&self, focused_id: Option<&FocusId>) -> Option<FocusHandle> {
        let Some(focused_id) = focused_id else {
            return self
                .order
                .iter()
                .rev()
                .find(|node| node.tab_stop)
                .and_then(|node| self.focus_handle_for_order(node));
        };

        let Some(node) = self.by_id.get(focused_id) else {
            return self.prev(None);
        };
        let Ok(idx) = self.order.binary_search(node) else {
            return self.prev(None);
        };

        if let Some(prev_node) = self.order[..idx].iter().rev().find(|n| n.tab_stop) {
            self.focus_handle_for_order(prev_node)
        } else {
            self.prev(None)
        }
    }

    fn focus_handle_for_order(&self, node: &TabStopNode) -> Option<FocusHandle> {
        self.insertion_history
            .get(node.node_insertion_index)
            .and_then(TabStopOperation::focus_handle)
            .cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn focus_handle_cross_type_eq_and_aba_reclamation() {
        let focus_map = Arc::new(FocusMap::default());
        let h1 = FocusHandle::new(&focus_map);
        let h2 = FocusHandle::new(&focus_map);
        let w1 = h1.downgrade();
        let w2 = h2.downgrade();

        assert_eq!(h1, w1);
        assert_eq!(w1, h1);
        assert_ne!(h1, w2);
        assert_ne!(w1, h2);
        assert!(w1.upgrade().is_some());

        let old_id = h1.focus_id();
        drop(h1);
        assert_eq!(w1.upgrade(), None);

        let reclaimed = focus_map.write().reclaim_dropped();
        assert_eq!(reclaimed, vec![old_id]);

        let h3 = FocusHandle::new(&focus_map);
        assert_eq!(h3.focus_id().slot(), old_id.slot());
        assert_ne!(h3.focus_id(), old_id);
        assert_eq!(w1.upgrade(), None);
        assert_ne!(h3, w1);
    }

    #[test]
    fn focus_tree_containment_and_paths() {
        let focus_map = Arc::new(FocusMap::default());
        let root = FocusHandle::new(&focus_map);
        let child = FocusHandle::new(&focus_map);
        let grandchild = FocusHandle::new(&focus_map);
        let sibling = FocusHandle::new(&focus_map);

        let mut tree = FocusTree::default();
        tree.push_node();
        tree.set_focus_id(root.focus_id());
        tree.push_node();
        tree.set_focus_id(child.focus_id());
        tree.push_node();
        tree.set_focus_id(grandchild.focus_id());
        tree.pop_node();
        tree.pop_node();
        tree.push_node();
        tree.set_focus_id(sibling.focus_id());
        tree.pop_node();
        tree.pop_node();

        assert!(tree.focus_contains(root.focus_id(), root.focus_id()));
        assert!(tree.focus_contains(root.focus_id(), grandchild.focus_id()));
        assert!(tree.focus_contains(child.focus_id(), grandchild.focus_id()));
        assert!(!tree.focus_contains(child.focus_id(), sibling.focus_id()));
        assert_eq!(
            tree.focus_path(grandchild.focus_id()),
            vec![root.focus_id(), child.focus_id(), grandchild.focus_id()]
        );

        let ev = WindowFocusEvent {
            previous_focus_path: vec![root.focus_id(), child.focus_id()],
            current_focus_path: vec![root.focus_id(), sibling.focus_id()],
        };
        assert!(!ev.is_focus_in(root.focus_id()));
        assert!(!ev.is_focus_out(root.focus_id()));
        assert!(ev.is_focus_out(child.focus_id()));
        assert!(ev.is_focus_in(sibling.focus_id()));

        tree.clear();
        assert!(!tree.focus_contains(root.focus_id(), grandchild.focus_id()));
    }

    #[test]
    fn tab_stop_map_replay_and_clear() {
        let focus_map = Arc::new(FocusMap::default());
        let a = FocusHandle::new(&focus_map).tab_stop(true).tab_index(1);
        let b = FocusHandle::new(&focus_map).tab_stop(true).tab_index(0);

        let mut map = TabStopMap::default();
        assert_eq!(map.paint_index(), 0);
        map.replay(&[
            TabStopOperation::Group(0),
            TabStopOperation::Insert(a.clone()),
            TabStopOperation::Insert(b.clone()),
            TabStopOperation::GroupEnd,
        ]);
        assert_eq!(map.paint_index(), 4);
        assert_eq!(map.next(None).map(|h| h.id), Some(b.id));
        assert_eq!(map.next(Some(&b.id)).map(|h| h.id), Some(a.id));

        map.clear();
        assert_eq!(map.paint_index(), 0);
        assert_eq!(map.next(None), None);
    }

    #[test]
    fn test_tab_handles() {
        let focus_map = Arc::new(FocusMap::default());
        let mut tab_index_map = TabStopMap::default();

        let focus_handles = vec![
            FocusHandle::new(&focus_map).tab_stop(true).tab_index(0),
            FocusHandle::new(&focus_map).tab_stop(true).tab_index(1),
            FocusHandle::new(&focus_map).tab_stop(true).tab_index(1),
            FocusHandle::new(&focus_map),
            FocusHandle::new(&focus_map).tab_index(2),
            FocusHandle::new(&focus_map).tab_stop(true).tab_index(0),
            FocusHandle::new(&focus_map).tab_stop(true).tab_index(2),
        ];

        for handle in &focus_handles {
            tab_index_map.insert(handle);
        }
        let expected = [
            focus_handles[0].clone(),
            focus_handles[5].clone(),
            focus_handles[1].clone(),
            focus_handles[2].clone(),
            focus_handles[6].clone(),
        ];

        let mut prev = None;
        let mut found = vec![];
        for _ in 0..expected.len() {
            let handle = tab_index_map.next(prev.as_ref()).unwrap();
            prev = Some(handle.id);
            found.push(handle.id);
        }
        assert_eq!(found, expected.iter().map(|h| h.id).collect::<Vec<_>>());

        assert_eq!(tab_index_map.next(None), Some(expected[0].clone()));
        assert_eq!(tab_index_map.prev(None), expected.last().cloned());

        assert_eq!(
            tab_index_map.next(Some(&expected[0].id)),
            Some(expected[1].clone())
        );
        assert_eq!(
            tab_index_map.next(Some(&expected[1].id)),
            Some(expected[2].clone())
        );
        assert_eq!(
            tab_index_map.next(Some(&expected[2].id)),
            Some(expected[3].clone())
        );
        assert_eq!(
            tab_index_map.next(Some(&expected[3].id)),
            Some(expected[4].clone())
        );
        assert_eq!(
            tab_index_map.next(Some(&expected[4].id)),
            Some(expected[0].clone())
        );

        assert_eq!(
            tab_index_map.prev(Some(&expected[0].id)),
            Some(expected[4].clone())
        );
        assert_eq!(
            tab_index_map.prev(Some(&expected[1].id)),
            Some(expected[0].clone())
        );
        assert_eq!(
            tab_index_map.prev(Some(&expected[2].id)),
            Some(expected[1].clone())
        );
        assert_eq!(
            tab_index_map.prev(Some(&expected[3].id)),
            Some(expected[2].clone())
        );
        assert_eq!(
            tab_index_map.prev(Some(&expected[4].id)),
            Some(expected[3].clone())
        );
    }

    #[test]
    fn test_tab_non_stop_filtering() {
        let focus_map = Arc::new(FocusMap::default());
        let mut tab_index_map = TabStopMap::default();

        let tab_non_stop_1 = FocusHandle::new(&focus_map).tab_stop(false).tab_index(1);
        let tab_stop_2 = FocusHandle::new(&focus_map).tab_stop(true).tab_index(2);
        tab_index_map.insert(&tab_non_stop_1);
        tab_index_map.insert(&tab_stop_2);
        let result = tab_index_map.next(Some(&tab_non_stop_1.id)).unwrap();
        assert_eq!(result.id, tab_stop_2.id);

        let tab_stop_0 = FocusHandle::new(&focus_map).tab_stop(true).tab_index(0);
        let tab_non_stop_0 = FocusHandle::new(&focus_map).tab_stop(false).tab_index(0);
        tab_index_map.insert(&tab_stop_0);
        tab_index_map.insert(&tab_non_stop_0);
        let result = tab_index_map.next(Some(&tab_stop_0.id)).unwrap();
        assert_eq!(result.id, tab_stop_2.id);
    }

    #[must_use]
    struct TabStopMapTest {
        tab_map: TabStopMap,
        focus_map: Arc<FocusMap>,
        expected: Vec<(usize, FocusId)>,
    }

    impl TabStopMapTest {
        fn new() -> Self {
            Self {
                tab_map: TabStopMap::default(),
                focus_map: Arc::new(FocusMap::default()),
                expected: Vec::default(),
            }
        }

        fn tab_non_stop(mut self, index: isize) -> Self {
            let handle = FocusHandle::new(&self.focus_map)
                .tab_stop(false)
                .tab_index(index);
            self.tab_map.insert(&handle);
            self
        }

        fn tab_stop(mut self, index: isize, expected: usize) -> Self {
            let handle = FocusHandle::new(&self.focus_map)
                .tab_stop(true)
                .tab_index(index);
            self.tab_map.insert(&handle);
            self.expected.push((expected, handle.id));
            self.expected.sort_by_key(|(expected, _)| *expected);
            self
        }

        fn tab_group(mut self, tab_index: isize, children: impl FnOnce(Self) -> Self) -> Self {
            self.tab_map.begin_group(tab_index);
            self = children(self);
            self.tab_map.end_group();
            self
        }

        fn traverse_tab_map(
            &self,
            traverse: impl Fn(&TabStopMap, Option<&FocusId>) -> Option<FocusHandle>,
        ) -> Vec<FocusId> {
            let mut last_focus_id = None;
            let mut found = vec![];
            for _ in 0..self.expected.len() {
                let handle = traverse(&self.tab_map, last_focus_id.as_ref()).unwrap();
                last_focus_id = Some(handle.id);
                found.push(handle.id);
            }
            found
        }

        fn assert(self) {
            let mut expected: Vec<FocusId> = self.expected.iter().map(|(_, id)| *id).collect();
            let forward_found = self.traverse_tab_map(|tab_map, prev| tab_map.next(prev));
            assert_eq!(forward_found, expected);
            assert_eq!(
                self.tab_map.next(forward_found.last()).map(|h| h.id),
                expected.first().copied()
            );

            let reversed_found = self.traverse_tab_map(|tab_map, prev| tab_map.prev(prev));
            expected.reverse();
            assert_eq!(reversed_found, expected);
            assert_eq!(
                self.tab_map.prev(reversed_found.last()).map(|h| h.id),
                expected.first().copied()
            );
        }
    }

    #[test]
    fn test_with_disabled_tab_stop() {
        TabStopMapTest::new()
            .tab_stop(0, 0)
            .tab_non_stop(1)
            .tab_stop(2, 1)
            .tab_stop(3, 2)
            .assert();
    }

    #[test]
    fn test_with_multiple_disabled_tab_stops() {
        TabStopMapTest::new()
            .tab_non_stop(0)
            .tab_stop(1, 0)
            .tab_non_stop(3)
            .tab_stop(3, 1)
            .tab_non_stop(4)
            .assert();
    }

    #[test]
    fn test_tab_group_functionality() {
        TabStopMapTest::new()
            .tab_stop(0, 0)
            .tab_stop(0, 1)
            .tab_group(2, |t| t.tab_stop(0, 2).tab_stop(1, 3))
            .tab_stop(3, 4)
            .tab_stop(4, 5)
            .assert();
    }

    #[test]
    fn test_sibling_groups() {
        TabStopMapTest::new()
            .tab_stop(0, 0)
            .tab_stop(1, 1)
            .tab_group(2, |test| test.tab_stop(0, 2).tab_stop(1, 3))
            .tab_stop(3, 4)
            .tab_stop(4, 5)
            .tab_group(6, |test| test.tab_stop(0, 6).tab_stop(1, 7))
            .tab_stop(7, 8)
            .tab_stop(8, 9)
            .assert();
    }

    #[test]
    fn test_nested_group() {
        TabStopMapTest::new()
            .tab_stop(0, 0)
            .tab_stop(1, 1)
            .tab_group(2, |t| {
                t.tab_group(0, |t| t.tab_stop(0, 2).tab_stop(1, 3))
                    .tab_stop(1, 4)
            })
            .tab_stop(3, 5)
            .tab_stop(4, 6)
            .assert();
    }

    #[test]
    fn test_sibling_nested_groups() {
        TabStopMapTest::new()
            .tab_stop(0, 0)
            .tab_stop(1, 1)
            .tab_group(2, |builder| {
                builder
                    .tab_stop(0, 2)
                    .tab_stop(2, 5)
                    .tab_group(1, |builder| builder.tab_stop(0, 3).tab_stop(1, 4))
                    .tab_group(3, |builder| builder.tab_stop(0, 6).tab_stop(1, 7))
            })
            .tab_stop(3, 8)
            .tab_stop(4, 9)
            .assert();
    }

    #[test]
    fn test_sibling_nested_groups_out_of_order() {
        TabStopMapTest::new()
            .tab_stop(9, 9)
            .tab_stop(8, 8)
            .tab_group(7, |builder| {
                builder
                    .tab_stop(0, 2)
                    .tab_stop(2, 5)
                    .tab_group(3, |builder| builder.tab_stop(1, 7).tab_stop(0, 6))
                    .tab_group(1, |builder| builder.tab_stop(0, 3).tab_stop(1, 4))
            })
            .tab_stop(3, 0)
            .tab_stop(4, 1)
            .assert();
    }

    #[test]
    fn focus_handle_for_id_and_entity_focusable_blanket_impl() {
        let focus_map = Arc::new(FocusMap::default());
        let handle = FocusHandle::new(&focus_map);
        let id = handle.focus_id();

        let cloned = FocusHandle::for_id(id, &focus_map).unwrap();
        assert_eq!(cloned.focus_id(), id);

        drop(handle);
        drop(cloned);
        assert!(FocusHandle::for_id(id, &focus_map).is_none());
        let reclaimed = focus_map.write().reclaim_dropped();
        assert_eq!(reclaimed, vec![id]);
        assert!(FocusHandle::for_id(id, &focus_map).is_none());

        struct FocusView {
            focus: FocusHandle,
        }
        impl Focusable for FocusView {
            fn focus_handle(&self, _cx: &App) -> FocusHandle {
                self.focus.clone()
            }
        }

        crate::app::Application::headless().run(|cx| {
            use crate::app::AppContext;
            let entity = cx.new(|cx| FocusView {
                focus: cx.focus_handle(),
            });
            let expected = entity.read(cx).focus.focus_id();
            let from_entity: FocusHandle = entity.focus_handle(cx);
            assert_eq!(from_entity.focus_id(), expected);
        });
    }
}
