//! Reactive entity arena, typed handles, globals, event emitters, and RAII subscriptions.

use std::any::{Any, TypeId, type_name};
use std::cell::{Cell, RefCell};
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::fmt::{self, Debug, Display, Formatter};
use std::hash::{Hash, Hasher};
use std::marker::PhantomData;
use std::num::NonZeroU32;
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
use std::sync::{Arc, Weak};

use parking_lot::RwLock;
use rustc_hash::FxHashSet;

use crate::app::{App, AppContext, BorrowAppContext, VisualContext, Window};
use crate::id::EntityId;

/// Framework error type for entity, window, and platform operations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// Referenced entity has been dropped or released.
    EntityReleased,
    /// Entity is already mutably borrowed re-entrantly.
    EntityAlreadyBorrowed,
    /// Entity concrete type does not match the requested type.
    EntityTypeMismatch,
    /// Referenced window does not exist or has closed.
    WindowNotFound,
    /// Window is already mutably borrowed re-entrantly.
    WindowAlreadyBorrowed,
    /// Window root view type does not match the requested type.
    WindowRootTypeMismatch,
    /// URL rejected by the `open_url` scheme/syntax allowlist.
    DisallowedUrlScheme(String),
    /// Generic error message.
    Other(String),
}

impl Display for Error {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::EntityReleased => f.write_str("entity released"),
            Self::EntityAlreadyBorrowed => f.write_str("cannot re-entrantly borrow entity"),
            Self::EntityTypeMismatch => f.write_str("entity type mismatch"),
            Self::WindowNotFound => f.write_str("window not found"),
            Self::WindowAlreadyBorrowed => f.write_str("window already borrowed"),
            Self::WindowRootTypeMismatch => f.write_str("window root type mismatch"),
            Self::DisallowedUrlScheme(url) => write!(f, "disallowed URL scheme or format: {url}"),
            Self::Other(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for Error {}

/// Result type alias using [`Error`].
pub type Result<T> = std::result::Result<T, Error>;

/// Flattens nested `Result`s across [`AppContext`] implementations.
pub trait Flatten<T> {
    /// Flattens `self` into a single [`Result<T>`].
    fn flatten(self) -> Result<T>;
}

impl<T> Flatten<T> for Result<Result<T>> {
    fn flatten(self) -> Result<T> {
        match self {
            Ok(inner) => inner,
            Err(err) => Err(err),
        }
    }
}

impl<T> Flatten<T> for Result<T> {
    fn flatten(self) -> Result<T> {
        self
    }
}

/// Marker trait for singleton application-wide state stored in [`App`].
pub trait Global: 'static {}

/// Convenience trait to read a [`Global`] from [`App`].
pub trait ReadGlobal {
    /// Returns a shared reference to the global stored in `cx`.
    fn global(cx: &App) -> &Self;
}

impl<T: Global> ReadGlobal for T {
    fn global(cx: &App) -> &Self {
        cx.global::<Self>()
    }
}

/// Convenience trait to mutate or replace a [`Global`] through any [`BorrowAppContext`].
pub trait UpdateGlobal {
    /// Updates `Self` inside `cx` (re-entrancy-safe via lease).
    fn update_global<C: BorrowAppContext, F, R>(cx: &mut C, update: F) -> R
    where
        F: FnOnce(&mut Self, &mut C) -> R;

    /// Replaces `Self` inside `cx`.
    fn set_global<C: BorrowAppContext>(cx: &mut C, global: Self);
}

impl<T: Global> UpdateGlobal for T {
    fn update_global<C: BorrowAppContext, F, R>(cx: &mut C, update: F) -> R
    where
        F: FnOnce(&mut Self, &mut C) -> R,
    {
        cx.update_global(update)
    }

    fn set_global<C: BorrowAppContext>(cx: &mut C, global: Self) {
        cx.set_global(global);
    }
}

/// Marker trait declaring that an entity emits typed events `E`.
pub trait EventEmitter<E: Any>: 'static {}

/// RAII handle that unregisters a listener or observer when dropped.
#[must_use = "dropping a Subscription immediately unsubscribes it; call .detach() to persist"]
pub struct Subscription {
    unsubscribe: Option<Box<dyn FnOnce() + 'static>>,
}

impl fmt::Debug for Subscription {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("Subscription")
            .field("active", &self.unsubscribe.is_some())
            .finish()
    }
}

impl Subscription {
    /// Creates a new [`Subscription`] whose `unsubscribe` closure runs on drop.
    pub fn new(unsubscribe: impl FnOnce() + 'static) -> Self {
        Self {
            unsubscribe: Some(Box::new(unsubscribe)),
        }
    }

    /// Detaches this subscription so it remains active until the target is released.
    pub fn detach(mut self) {
        self.unsubscribe.take();
    }

    /// Combines two subscriptions into a single RAII handle.
    pub fn join(mut subscription_a: Self, mut subscription_b: Self) -> Self {
        let a = subscription_a.unsubscribe.take();
        let b = subscription_b.unsubscribe.take();
        Self::new(move || {
            if let Some(f) = a {
                f();
            }
            if let Some(f) = b {
                f();
            }
        })
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        if let Some(unsubscribe) = self.unsubscribe.take() {
            unsubscribe();
        }
    }
}

/// Re-entrancy-safe, inert-until-activated set of keyed subscriber callbacks.
pub(crate) struct SubscriberSet<EmitterKey, Callback>(
    Rc<RefCell<SubscriberSetState<EmitterKey, Callback>>>,
);

impl<EmitterKey, Callback> Clone for SubscriberSet<EmitterKey, Callback> {
    fn clone(&self) -> Self {
        Self(Rc::clone(&self.0))
    }
}

struct Subscriber<Callback> {
    active: Rc<Cell<bool>>,
    callback: Callback,
}

struct SubscriberSetState<EmitterKey, Callback> {
    subscribers: Option<BTreeMap<EmitterKey, BTreeMap<usize, Subscriber<Callback>>>>,
    pending_inserts: BTreeMap<EmitterKey, BTreeMap<usize, Subscriber<Callback>>>,
    next_subscriber_id: usize,
    dropped_subscribers: Vec<(EmitterKey, usize)>,
}

struct RetainGuard<'a, EmitterKey, Callback>
where
    EmitterKey: 'static + Ord + Clone,
    Callback: 'static,
{
    state: &'a RefCell<SubscriberSetState<EmitterKey, Callback>>,
    emitter: &'a EmitterKey,
    subscribers: Option<BTreeMap<EmitterKey, BTreeMap<usize, Subscriber<Callback>>>>,
    bucket: Option<BTreeMap<usize, Subscriber<Callback>>>,
}

impl<EmitterKey, Callback> Drop for RetainGuard<'_, EmitterKey, Callback>
where
    EmitterKey: 'static + Ord + Clone,
    Callback: 'static,
{
    fn drop(&mut self) {
        let Some(mut subscribers) = self.subscribers.take() else {
            return;
        };
        if let Some(bucket) = self.bucket.take()
            && !bucket.is_empty()
        {
            subscribers
                .entry(self.emitter.clone())
                .or_default()
                .extend(bucket);
        }
        loop {
            let (pending, dropped) = {
                let mut lock = self.state.borrow_mut();
                if lock.pending_inserts.is_empty() && lock.dropped_subscribers.is_empty() {
                    lock.subscribers = Some(subscribers);
                    break;
                }
                (
                    std::mem::take(&mut lock.pending_inserts),
                    std::mem::take(&mut lock.dropped_subscribers),
                )
            };
            for (key, new_bucket) in pending {
                subscribers.entry(key).or_default().extend(new_bucket);
            }
            for (dropped_key, dropped_id) in dropped {
                let removed = if let Some(b) = subscribers.get_mut(&dropped_key) {
                    let sub = b.remove(&dropped_id);
                    if b.is_empty() {
                        subscribers.remove(&dropped_key);
                    }
                    sub
                } else {
                    None
                };
                drop(removed);
            }
        }
    }
}

impl<EmitterKey, Callback> Default for SubscriberSet<EmitterKey, Callback>
where
    EmitterKey: 'static + Ord + Clone,
    Callback: 'static,
{
    fn default() -> Self {
        Self::new()
    }
}

impl<EmitterKey, Callback> SubscriberSet<EmitterKey, Callback>
where
    EmitterKey: 'static + Ord + Clone,
    Callback: 'static,
{
    pub(crate) fn new() -> Self {
        Self(Rc::new(RefCell::new(SubscriberSetState {
            subscribers: Some(BTreeMap::new()),
            pending_inserts: BTreeMap::new(),
            next_subscriber_id: 0,
            dropped_subscribers: Vec::new(),
        })))
    }

    /// Inserts a subscriber that remains inert until the returned closure is invoked.
    pub(crate) fn insert(
        &self,
        emitter_key: EmitterKey,
        callback: Callback,
    ) -> (Subscription, impl FnOnce() + 'static) {
        let active = Rc::new(Cell::new(false));
        let subscriber_id = {
            let mut lock = self.0.borrow_mut();
            let id = lock.next_subscriber_id;
            lock.next_subscriber_id += 1;
            let sub = Subscriber {
                active: Rc::clone(&active),
                callback,
            };
            match lock.subscribers.as_mut() {
                Some(subscribers) => {
                    subscribers
                        .entry(emitter_key.clone())
                        .or_default()
                        .insert(id, sub);
                }
                None => {
                    lock.pending_inserts
                        .entry(emitter_key.clone())
                        .or_default()
                        .insert(id, sub);
                }
            }
            id
        };

        let weak_state = Rc::downgrade(&self.0);
        let key_for_drop = emitter_key;
        let active_for_drop = Rc::clone(&active);
        let subscription = Subscription::new(move || {
            active_for_drop.set(false);
            let Some(state) = weak_state.upgrade() else {
                return;
            };
            let removed_sub = {
                let Ok(mut lock) = state.try_borrow_mut() else {
                    return;
                };
                if let Some(subscribers) = lock.subscribers.as_mut() {
                    let mut removed = None;
                    let remove_emitter = if let Some(bucket) = subscribers.get_mut(&key_for_drop) {
                        removed = bucket.remove(&subscriber_id);
                        bucket.is_empty()
                    } else {
                        false
                    };
                    if remove_emitter {
                        subscribers.remove(&key_for_drop);
                    }
                    removed
                } else {
                    let removed = if let Some(bucket) = lock.pending_inserts.get_mut(&key_for_drop)
                    {
                        let entry = bucket.remove(&subscriber_id);
                        if bucket.is_empty() {
                            lock.pending_inserts.remove(&key_for_drop);
                        }
                        entry
                    } else {
                        None
                    };
                    if removed.is_none() {
                        lock.dropped_subscribers.push((key_for_drop, subscriber_id));
                    }
                    removed
                }
            };
            drop(removed_sub);
        });

        let activate = move || {
            active.set(true);
        };
        (subscription, activate)
    }

    pub(crate) fn remove(&self, emitter: &EmitterKey) -> Option<Vec<(Rc<Cell<bool>>, Callback)>> {
        let mut lock = self.0.borrow_mut();
        let bucket = lock.subscribers.as_mut()?.remove(emitter)?;
        Some(
            bucket
                .into_values()
                .map(|sub| (sub.active, sub.callback))
                .collect(),
        )
    }

    pub(crate) fn retain<F>(&self, emitter: &EmitterKey, mut f: F)
    where
        F: FnMut(&mut Callback) -> bool,
    {
        let Some(mut subscribers) = self.0.borrow_mut().subscribers.take() else {
            return;
        };

        let bucket = subscribers.remove(emitter);
        let mut guard = RetainGuard {
            state: &self.0,
            emitter,
            subscribers: Some(subscribers),
            bucket,
        };

        if let Some(bucket) = guard.bucket.as_mut() {
            bucket.retain(|_, sub| {
                if sub.active.get() {
                    f(&mut sub.callback)
                } else {
                    true
                }
            });
        }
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

struct RefCountSlot {
    generation: NonZeroU32,
    ref_count: AtomicUsize,
    alive: bool,
}

pub(crate) struct EntityRefCounts {
    slots: Vec<RefCountSlot>,
    free_slots: Vec<u32>,
    dropped_entity_ids: Vec<EntityId>,
}

impl EntityRefCounts {
    fn new() -> Self {
        Self {
            slots: Vec::new(),
            free_slots: Vec::new(),
            dropped_entity_ids: Vec::new(),
        }
    }

    fn alloc_slot(&mut self) -> EntityId {
        if let Some(slot_idx) = self.free_slots.pop()
            && let Some(slot) = self.slots.get_mut(slot_idx as usize)
        {
            slot.ref_count.store(1, AtomicOrdering::SeqCst);
            slot.alive = false;
            return EntityId::from_parts(slot_idx, slot.generation);
        }
        let Ok(slot_idx) = u32::try_from(self.slots.len()) else {
            panic!("EntityMap slot capacity exceeded u32::MAX");
        };
        let generation = NonZeroU32::MIN;
        self.slots.push(RefCountSlot {
            generation,
            ref_count: AtomicUsize::new(1),
            alive: false,
        });
        EntityId::from_parts(slot_idx, generation)
    }

    fn mark_alive(&mut self, id: EntityId) {
        if let Some(generation) = id.generation()
            && let Some(slot) = self.slots.get_mut(id.slot() as usize)
            && slot.generation == generation
        {
            slot.alive = true;
        }
    }
}

struct EntityEntry {
    generation: NonZeroU32,
    value: Option<Box<dyn Any>>,
    leased: bool,
    state_gen: u64,
}

/// Generational slot reservation returned before constructing an entity.
pub struct Slot<T> {
    entity_id: EntityId,
    entity_ref_counts: Weak<RwLock<EntityRefCounts>>,
    _marker: PhantomData<fn(T) -> T>,
}

impl<T> Slot<T> {
    /// Returns the pre-allocated [`EntityId`] for this slot.
    pub fn entity_id(&self) -> EntityId {
        self.entity_id
    }
}

impl<T: 'static> Slot<T> {
    /// Returns a [`WeakEntity<T>`] pointing to this reserved slot.
    pub(crate) fn downgrade(&self) -> WeakEntity<T> {
        WeakEntity {
            any_entity: AnyWeakEntity {
                entity_id: self.entity_id,
                entity_type: TypeId::of::<T>(),
                entity_ref_counts: Weak::clone(&self.entity_ref_counts),
            },
            entity_type: PhantomData,
        }
    }
}

/// Public reservation handle allowing callers to observe an entity's ID prior to insertion.
pub struct Reservation<T>(pub(crate) Slot<T>);

impl<T: 'static> Reservation<T> {
    /// Returns the reserved [`EntityId`].
    pub fn entity_id(&self) -> EntityId {
        self.0.entity_id
    }
}

/// Owned temporary lease extracted from [`EntityMap`] for safe re-entrant updates.
pub struct Lease<T> {
    pub(crate) entity: Box<T>,
    pub(crate) id: EntityId,
    pub(crate) generation: NonZeroU32,
}

/// Generational arena storing all live application entities.
pub struct EntityMap {
    entities: Vec<Option<EntityEntry>>,
    pub(crate) accessed_entities: RefCell<FxHashSet<EntityId>>,
    ref_counts: Arc<RwLock<EntityRefCounts>>,
}

impl Default for EntityMap {
    fn default() -> Self {
        Self::new()
    }
}

impl EntityMap {
    /// Creates an empty [`EntityMap`].
    pub fn new() -> Self {
        Self {
            entities: Vec::new(),
            accessed_entities: RefCell::new(FxHashSet::default()),
            ref_counts: Arc::new(RwLock::new(EntityRefCounts::new())),
        }
    }

    /// Reserves a slot for a new entity of type `T`.
    pub fn reserve<T: 'static>(&self) -> Slot<T> {
        let entity_id = self.ref_counts.write().alloc_slot();
        Slot {
            entity_id,
            entity_ref_counts: Arc::downgrade(&self.ref_counts),
            _marker: PhantomData,
        }
    }

    /// Inserts `entity` into a previously reserved `slot`, returning its strong [`Entity<T>`].
    pub fn insert<T: 'static>(&mut self, slot: Slot<T>, entity: T) -> Entity<T> {
        let id = slot.entity_id;
        let Some(generation) = id.generation() else {
            panic!("invalid reserved EntityId");
        };
        let idx = id.slot() as usize;
        if idx >= self.entities.len() {
            self.entities.resize_with(idx + 1, || None);
        }
        self.entities[idx] = Some(EntityEntry {
            generation,
            value: Some(Box::new(entity)),
            leased: false,
            state_gen: 1,
        });
        self.ref_counts.write().mark_alive(id);

        Entity {
            any_entity: AnyEntity {
                entity_id: id,
                entity_type: TypeId::of::<T>(),
                entity_map: Arc::downgrade(&self.ref_counts),
            },
            entity_type: PhantomData,
        }
    }

    /// Attempts to lease `handle`'s value out of the arena for mutation.
    pub fn try_lease<T: 'static>(&mut self, handle: &Entity<T>) -> Result<Lease<T>> {
        if !Arc::ptr_eq(
            &self.ref_counts,
            &handle
                .any_entity
                .entity_map
                .upgrade()
                .ok_or(Error::EntityReleased)?,
        ) {
            return Err(Error::EntityReleased);
        }
        let id = handle.entity_id();
        let generation = id.generation().ok_or(Error::EntityReleased)?;
        let Some(Some(entry)) = self.entities.get_mut(id.slot() as usize) else {
            return Err(Error::EntityReleased);
        };
        if entry.generation != generation {
            return Err(Error::EntityReleased);
        }
        if entry.leased {
            return Err(Error::EntityAlreadyBorrowed);
        }
        let Some(boxed_any) = entry.value.take() else {
            return Err(Error::EntityReleased);
        };
        match boxed_any.downcast::<T>() {
            Ok(entity) => {
                entry.leased = true;
                self.accessed_entities.borrow_mut().insert(id);
                Ok(Lease {
                    entity,
                    id,
                    generation,
                })
            }
            Err(original) => {
                entry.value = Some(original);
                Err(Error::EntityTypeMismatch)
            }
        }
    }

    /// Leases `handle`'s value out of the arena, panicking on re-entrant or stale access.
    pub fn lease<T: 'static>(&mut self, handle: &Entity<T>) -> Lease<T> {
        match self.try_lease(handle) {
            Ok(lease) => lease,
            Err(err) => panic!("failed to lease entity {}: {err}", handle.entity_id()),
        }
    }

    /// Returns a [`Lease<T>`] back into the arena.
    pub fn end_lease<T: 'static>(&mut self, lease: Lease<T>) {
        if let Some(Some(entry)) = self.entities.get_mut(lease.id.slot() as usize)
            && entry.generation == lease.generation
        {
            entry.value = Some(lease.entity);
            entry.leased = false;
        }
    }

    /// Attempts to read an entity by handle.
    pub fn try_read<T: 'static>(&self, handle: &Entity<T>) -> Result<&T> {
        if !Arc::ptr_eq(
            &self.ref_counts,
            &handle
                .any_entity
                .entity_map
                .upgrade()
                .ok_or(Error::EntityReleased)?,
        ) {
            return Err(Error::EntityReleased);
        }
        let id = handle.entity_id();
        let generation = id.generation().ok_or(Error::EntityReleased)?;
        let Some(Some(entry)) = self.entities.get(id.slot() as usize) else {
            return Err(Error::EntityReleased);
        };
        if entry.generation != generation {
            return Err(Error::EntityReleased);
        }
        if entry.leased {
            return Err(Error::EntityAlreadyBorrowed);
        }
        let Some(boxed_any) = entry.value.as_ref() else {
            return Err(Error::EntityReleased);
        };
        let Some(value) = boxed_any.downcast_ref::<T>() else {
            return Err(Error::EntityTypeMismatch);
        };
        self.accessed_entities.borrow_mut().insert(id);
        Ok(value)
    }

    /// Reads an entity by handle, panicking if missing or currently mutably leased.
    pub fn read<T: 'static>(&self, handle: &Entity<T>) -> &T {
        match self.try_read(handle) {
            Ok(value) => value,
            Err(err) => panic!("failed to read entity {}: {err}", handle.entity_id()),
        }
    }

    /// Bumps the cached-view state generation for `id` (called on `cx.notify()`).
    pub fn bump_state_generation(&mut self, id: EntityId) {
        if let Some(generation) = id.generation()
            && let Some(Some(entry)) = self.entities.get_mut(id.slot() as usize)
            && entry.generation == generation
        {
            entry.state_gen = entry.state_gen.wrapping_add(1);
        }
    }

    /// Returns the current state generation for `id`, or `0` if invalid/released.
    pub fn state_generation(&self, id: EntityId) -> u64 {
        let Some(generation) = id.generation() else {
            return 0;
        };
        match self.entities.get(id.slot() as usize) {
            Some(Some(entry)) if entry.generation == generation => entry.state_gen,
            _ => 0,
        }
    }

    /// Drains all entities whose strong reference count has dropped to zero, reclaiming
    /// their slots with bumped generations to eliminate ABA reuse.
    pub fn take_dropped(&mut self) -> Vec<(EntityId, Box<dyn Any>)> {
        let mut dropped_values = Vec::new();
        let mut ref_counts = self.ref_counts.write();
        let dropped_ids = std::mem::take(&mut ref_counts.dropped_entity_ids);
        for id in dropped_ids {
            let slot_idx = id.slot();
            let Some(generation) = id.generation() else {
                continue;
            };
            let Some(slot) = ref_counts.slots.get_mut(slot_idx as usize) else {
                continue;
            };
            if slot.generation != generation || slot.ref_count.load(AtomicOrdering::SeqCst) != 0 {
                continue;
            }
            slot.alive = false;
            slot.generation = crate::id::next_generation(slot.generation);
            ref_counts.free_slots.push(slot_idx);

            if let Some(entry_slot) = self.entities.get_mut(slot_idx as usize)
                && let Some(mut entry) = entry_slot.take()
                && let Some(value) = entry.value.take()
            {
                dropped_values.push((id, value));
            }
        }
        drop(ref_counts);
        dropped_values
    }

    /// Records externally accessed entity IDs.
    pub fn extend_accessed(&mut self, entities: &FxHashSet<EntityId>) {
        self.accessed_entities
            .borrow_mut()
            .extend(entities.iter().copied());
    }

    /// Clears the set of accessed entity IDs.
    pub fn clear_accessed(&mut self) {
        self.accessed_entities.borrow_mut().clear();
    }
}

/// Type-erased strong reference to an entity in [`EntityMap`].
pub struct AnyEntity {
    pub(crate) entity_id: EntityId,
    pub(crate) entity_type: TypeId,
    pub(crate) entity_map: Weak<RwLock<EntityRefCounts>>,
}

impl AnyEntity {
    /// Returns the entity's 64-bit generational [`EntityId`].
    pub fn entity_id(&self) -> EntityId {
        self.entity_id
    }

    /// Returns the concrete [`TypeId`] of the stored entity.
    pub fn entity_type(&self) -> TypeId {
        self.entity_type
    }

    /// Downgrades to a non-retaining [`AnyWeakEntity`].
    pub fn downgrade(&self) -> AnyWeakEntity {
        AnyWeakEntity {
            entity_id: self.entity_id,
            entity_type: self.entity_type,
            entity_ref_counts: Weak::clone(&self.entity_map),
        }
    }

    /// Attempts to downcast this handle to a typed [`Entity<T>`].
    pub fn downcast<T: 'static>(self) -> std::result::Result<Entity<T>, Self> {
        if self.entity_type == TypeId::of::<T>() {
            Ok(Entity {
                any_entity: self,
                entity_type: PhantomData,
            })
        } else {
            Err(self)
        }
    }
}

impl Clone for AnyEntity {
    fn clone(&self) -> Self {
        if let Some(ref_counts) = self.entity_map.upgrade() {
            let guard = ref_counts.read();
            if let Some(generation) = self.entity_id.generation()
                && let Some(slot) = guard.slots.get(self.entity_id.slot() as usize)
                && slot.generation == generation
            {
                let _ = atomic_incr_if_not_zero(&slot.ref_count);
            }
        }
        Self {
            entity_id: self.entity_id,
            entity_type: self.entity_type,
            entity_map: Weak::clone(&self.entity_map),
        }
    }
}

impl Drop for AnyEntity {
    fn drop(&mut self) {
        let Some(ref_counts) = self.entity_map.upgrade() else {
            return;
        };
        let Some(generation) = self.entity_id.generation() else {
            return;
        };
        let should_queue = {
            let guard = ref_counts.read();
            if let Some(slot) = guard.slots.get(self.entity_id.slot() as usize)
                && slot.generation == generation
            {
                atomic_decr_if_not_zero(&slot.ref_count) == Some(1)
            } else {
                false
            }
        };
        if should_queue {
            let mut guard = ref_counts.write();
            if let Some(slot) = guard.slots.get(self.entity_id.slot() as usize)
                && slot.generation == generation
                && slot.ref_count.load(AtomicOrdering::SeqCst) == 0
            {
                guard.dropped_entity_ids.push(self.entity_id);
            }
        }
    }
}

impl Debug for AnyEntity {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("AnyEntity")
            .field("entity_id", &self.entity_id)
            .finish()
    }
}

impl Hash for AnyEntity {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.entity_id.hash(state);
    }
}

impl PartialEq for AnyEntity {
    fn eq(&self, other: &Self) -> bool {
        self.entity_id == other.entity_id
    }
}

impl Eq for AnyEntity {}

impl PartialOrd for AnyEntity {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for AnyEntity {
    fn cmp(&self, other: &Self) -> Ordering {
        self.entity_id.cmp(&other.entity_id)
    }
}

/// Strong reference-counted handle to an entity of type `T` stored in [`App`].
pub struct Entity<T> {
    pub(crate) any_entity: AnyEntity,
    entity_type: PhantomData<fn(T) -> T>,
}

impl<T: 'static> Entity<T> {
    /// Returns the entity's 64-bit generational [`EntityId`].
    pub fn entity_id(&self) -> EntityId {
        self.any_entity.entity_id
    }

    /// Downgrades to a non-retaining [`WeakEntity<T>`].
    pub fn downgrade(&self) -> WeakEntity<T> {
        WeakEntity {
            any_entity: self.any_entity.downgrade(),
            entity_type: PhantomData,
        }
    }

    /// Converts into a type-erased [`AnyEntity`].
    pub fn into_any(self) -> AnyEntity {
        self.any_entity
    }

    /// Reads an immutable reference to the entity from `cx`.
    pub fn read<'a>(&self, cx: &'a App) -> &'a T {
        cx.entities.read(self)
    }

    /// Fallibly reads an immutable reference to the entity from `cx`.
    pub fn try_read<'a>(&self, cx: &'a App) -> Result<&'a T> {
        cx.entities.try_read(self)
    }

    /// Reads the entity via an [`AppContext`].
    pub fn read_with<R, C: AppContext>(
        &self,
        cx: &C,
        f: impl FnOnce(&T, &App) -> R,
    ) -> C::Result<R> {
        cx.read_entity(self, f)
    }

    /// Updates the entity via an [`AppContext`].
    pub fn update<R, C: AppContext>(
        &self,
        cx: &mut C,
        update: impl FnOnce(&mut T, &mut crate::app::Context<T>) -> R,
    ) -> C::Result<R> {
        cx.update_entity(self, update)
    }

    /// Fallibly updates the entity directly on [`App`].
    pub fn try_update<R>(
        &self,
        cx: &mut App,
        update: impl FnOnce(&mut T, &mut crate::app::Context<T>) -> R,
    ) -> Result<R> {
        cx.try_update_entity(self, update)
    }

    /// Replaces the entity value and emits a change notification.
    pub fn write<C: AppContext>(&self, cx: &mut C, value: T) -> C::Result<()> {
        self.update(cx, |entity, cx| {
            *entity = value;
            cx.notify();
        })
    }

    /// Updates the entity inside a [`VisualContext`] that owns a window.
    pub fn update_in<R, C: VisualContext>(
        &self,
        cx: &mut C,
        update: impl FnOnce(&mut T, &mut Window, &mut crate::app::Context<T>) -> R,
    ) -> C::Result<R> {
        cx.update_window_entity(self, update)
    }
}

impl<T> Clone for Entity<T> {
    fn clone(&self) -> Self {
        Self {
            any_entity: self.any_entity.clone(),
            entity_type: PhantomData,
        }
    }
}

impl<T> Debug for Entity<T> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("Entity")
            .field("entity_id", &self.any_entity.entity_id)
            .field("entity_type", &type_name::<T>())
            .finish()
    }
}

impl<T> Hash for Entity<T> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.any_entity.hash(state);
    }
}

impl<T> PartialEq for Entity<T> {
    fn eq(&self, other: &Self) -> bool {
        self.any_entity == other.any_entity
    }
}

impl<T> Eq for Entity<T> {}

impl<T: 'static> PartialEq<WeakEntity<T>> for Entity<T> {
    fn eq(&self, other: &WeakEntity<T>) -> bool {
        self.entity_id() == other.entity_id()
    }
}

impl<T: 'static> Ord for Entity<T> {
    fn cmp(&self, other: &Self) -> Ordering {
        self.entity_id().cmp(&other.entity_id())
    }
}

impl<T: 'static> PartialOrd for Entity<T> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl<T> std::ops::Deref for Entity<T> {
    type Target = AnyEntity;

    fn deref(&self) -> &Self::Target {
        &self.any_entity
    }
}

impl<T> std::ops::DerefMut for Entity<T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.any_entity
    }
}

impl<T: 'static> From<Entity<T>> for AnyEntity {
    fn from(entity: Entity<T>) -> Self {
        entity.any_entity
    }
}

/// Type-erased weak reference to an entity.
#[derive(Clone)]
pub struct AnyWeakEntity {
    pub(crate) entity_id: EntityId,
    entity_type: TypeId,
    entity_ref_counts: Weak<RwLock<EntityRefCounts>>,
}

impl AnyWeakEntity {
    /// Creates an [`AnyWeakEntity`] that can never upgrade.
    pub fn new_invalid() -> Self {
        Self {
            entity_id: EntityId::INVALID,
            entity_type: TypeId::of::<()>(),
            entity_ref_counts: Weak::new(),
        }
    }

    /// Returns the entity's [`EntityId`].
    pub fn entity_id(&self) -> EntityId {
        self.entity_id
    }

    /// Returns `true` if the referenced entity is still alive and upgradable.
    pub fn is_upgradable(&self) -> bool {
        let Some(ref_counts) = self.entity_ref_counts.upgrade() else {
            return false;
        };
        let Some(generation) = self.entity_id.generation() else {
            return false;
        };
        let guard = ref_counts.read();
        matches!(
            guard.slots.get(self.entity_id.slot() as usize),
            Some(slot)
                if slot.generation == generation
                    && slot.alive
                    && slot.ref_count.load(AtomicOrdering::SeqCst) > 0
        )
    }

    /// Attempts to upgrade to a strong [`AnyEntity`].
    pub fn upgrade(&self) -> Option<AnyEntity> {
        let ref_counts = self.entity_ref_counts.upgrade()?;
        let generation = self.entity_id.generation()?;
        let upgraded = {
            let guard = ref_counts.read();
            let slot = guard.slots.get(self.entity_id.slot() as usize)?;
            let ok = slot.generation == generation
                && slot.alive
                && atomic_incr_if_not_zero(&slot.ref_count);
            drop(guard);
            ok
        };
        if upgraded {
            Some(AnyEntity {
                entity_id: self.entity_id,
                entity_type: self.entity_type,
                entity_map: Weak::clone(&self.entity_ref_counts),
            })
        } else {
            None
        }
    }
}

impl Debug for AnyWeakEntity {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("AnyWeakEntity")
            .field("entity_id", &self.entity_id)
            .finish()
    }
}

impl Hash for AnyWeakEntity {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.entity_id.hash(state);
    }
}

impl PartialEq for AnyWeakEntity {
    fn eq(&self, other: &Self) -> bool {
        self.entity_id == other.entity_id
    }
}

impl Eq for AnyWeakEntity {}

impl PartialOrd for AnyWeakEntity {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for AnyWeakEntity {
    fn cmp(&self, other: &Self) -> Ordering {
        self.entity_id.cmp(&other.entity_id)
    }
}

/// Non-retaining weak handle to an entity of type `T`.
pub struct WeakEntity<T> {
    pub(crate) any_entity: AnyWeakEntity,
    entity_type: PhantomData<fn(T) -> T>,
}

impl<T> Clone for WeakEntity<T> {
    fn clone(&self) -> Self {
        Self {
            any_entity: self.any_entity.clone(),
            entity_type: PhantomData,
        }
    }
}

impl<T> Debug for WeakEntity<T> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("WeakEntity")
            .field("entity_id", &self.any_entity.entity_id)
            .field("entity_type", &type_name::<T>())
            .finish()
    }
}

impl<T: 'static> WeakEntity<T> {
    /// Creates a [`WeakEntity<T>`] that can never upgrade.
    pub fn new_invalid() -> Self {
        Self {
            any_entity: AnyWeakEntity::new_invalid(),
            entity_type: PhantomData,
        }
    }

    /// Returns the entity's [`EntityId`].
    pub fn entity_id(&self) -> EntityId {
        self.any_entity.entity_id
    }

    /// Returns `true` if the target entity is still alive.
    pub fn is_upgradable(&self) -> bool {
        self.any_entity.is_upgradable()
    }

    /// Attempts to upgrade to a strong [`Entity<T>`].
    pub fn upgrade(&self) -> Option<Entity<T>> {
        let any_entity = self.any_entity.upgrade()?;
        if any_entity.entity_type == TypeId::of::<T>() {
            Some(Entity {
                any_entity,
                entity_type: PhantomData,
            })
        } else {
            None
        }
    }

    /// Updates the entity if it is still alive.
    pub fn update<C, R>(
        &self,
        cx: &mut C,
        update: impl FnOnce(&mut T, &mut crate::app::Context<T>) -> R,
    ) -> Result<R>
    where
        C: AppContext,
        Result<C::Result<R>>: Flatten<R>,
    {
        Flatten::flatten(
            self.upgrade()
                .ok_or(Error::EntityReleased)
                .map(|this| cx.update_entity(&this, update)),
        )
    }

    /// Updates the entity inside a [`VisualContext`] if it is still alive.
    pub fn update_in<C, R>(
        &self,
        cx: &mut C,
        update: impl FnOnce(&mut T, &mut Window, &mut crate::app::Context<T>) -> R,
    ) -> Result<R>
    where
        C: VisualContext,
        Result<C::Result<R>>: Flatten<R>,
    {
        let window = cx.window_handle();
        let this = self.upgrade().ok_or(Error::EntityReleased)?;
        Flatten::flatten(window.update(cx, |_, window, cx| {
            this.update(cx, |entity, cx| update(entity, window, cx))
        }))
    }

    /// Reads the entity if it is still alive.
    pub fn read_with<C, R>(&self, cx: &C, read: impl FnOnce(&T, &App) -> R) -> Result<R>
    where
        C: AppContext,
        Result<C::Result<R>>: Flatten<R>,
    {
        Flatten::flatten(
            self.upgrade()
                .ok_or(Error::EntityReleased)
                .map(|this| cx.read_entity(&this, read)),
        )
    }
}

impl<T> Hash for WeakEntity<T> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.any_entity.hash(state);
    }
}

impl<T> PartialEq for WeakEntity<T> {
    fn eq(&self, other: &Self) -> bool {
        self.any_entity == other.any_entity
    }
}

impl<T> Eq for WeakEntity<T> {}

impl<T: 'static> PartialEq<Entity<T>> for WeakEntity<T> {
    fn eq(&self, other: &Entity<T>) -> bool {
        self.entity_id() == other.entity_id()
    }
}

impl<T: 'static> Ord for WeakEntity<T> {
    fn cmp(&self, other: &Self) -> Ordering {
        self.entity_id().cmp(&other.entity_id())
    }
}

impl<T: 'static> PartialOrd for WeakEntity<T> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

// Re-exports of M1b style and view definitions for backwards-compatible imports.
pub use crate::style::StyleRefinement;
pub use crate::view::{AnyView, AnyWeakView, Render};

#[cfg(test)]
mod tests {
    use super::*;

    struct TestEntity {
        value: i32,
    }

    struct OtherEntity;

    impl Render for TestEntity {
        fn render(
            &mut self,
            _window: &mut Window,
            _cx: &mut crate::app::Context<Self>,
        ) -> impl crate::element::IntoElement {
            crate::element::Empty
        }
    }

    #[test]
    fn entity_map_aba_and_weak_upgrade() {
        let mut map = EntityMap::new();
        let slot1 = map.reserve::<TestEntity>();
        let weak_before_insert = WeakEntity::<TestEntity> {
            any_entity: AnyWeakEntity {
                entity_id: slot1.entity_id(),
                entity_type: TypeId::of::<TestEntity>(),
                entity_ref_counts: Arc::downgrade(&map.ref_counts),
            },
            entity_type: PhantomData,
        };
        assert!(!weak_before_insert.is_upgradable());
        assert_eq!(weak_before_insert.upgrade(), None);

        let e1 = map.insert(slot1, TestEntity { value: 10 });
        let weak1 = e1.downgrade();
        assert!(weak1.is_upgradable());
        assert_eq!(map.read(&e1).value, 10);
        drop(e1);

        assert!(!weak1.is_upgradable());
        assert_eq!(weak1.upgrade(), None);

        let dropped = map.take_dropped();
        assert_eq!(dropped.len(), 1);

        // Reuse the same slot for a new entity; old weak handle must stay dead (ABA protection).
        let slot2 = map.reserve::<TestEntity>();
        let e2 = map.insert(slot2, TestEntity { value: 20 });
        assert_eq!(e2.entity_id().slot(), weak1.entity_id().slot());
        assert_ne!(e2.entity_id(), weak1.entity_id());
        assert_eq!(weak1.upgrade(), None);
        assert_eq!(map.read(&e2).value, 20);
    }

    #[test]
    fn entity_reentrant_lease_returns_error_and_any_view_roundtrips() {
        let mut map = EntityMap::new();
        let slot = map.reserve::<TestEntity>();
        let entity = map.insert(slot, TestEntity { value: 7 });

        let lease = map.try_lease(&entity).unwrap();
        assert_eq!(
            map.try_lease(&entity).err(),
            Some(Error::EntityAlreadyBorrowed)
        );
        assert_eq!(
            map.try_read(&entity).err(),
            Some(Error::EntityAlreadyBorrowed)
        );
        map.end_lease(lease);
        assert_eq!(map.try_read(&entity).unwrap().value, 7);

        let view: AnyView = entity.clone().into();
        let cached = view.cached(StyleRefinement::default());
        assert!(cached.is_cached());
        assert_eq!(cached.entity_id(), entity.entity_id());
        assert_eq!(cached.entity_type(), TypeId::of::<TestEntity>());
        let weak_view = cached.downgrade();
        assert!(weak_view.upgrade().is_some());

        let err_view = cached.downcast::<OtherEntity>().unwrap_err();
        let downcasted = err_view.downcast::<TestEntity>().unwrap();
        assert_eq!(downcasted, entity);

        assert!(WeakEntity::<TestEntity>::new_invalid().upgrade().is_none());
    }

    #[test]
    fn subscriber_set_and_subscription_raii_and_reentrancy() {
        let set = SubscriberSet::<u32, Rc<dyn Fn()>>::new();
        let count = Rc::new(Cell::new(0_usize));

        let c1 = Rc::clone(&count);
        let (sub1, act1) = set.insert(1, Rc::new(move || c1.set(c1.get() + 1)));
        // Inert before activation:
        set.retain(&1, |cb| {
            cb();
            true
        });
        assert_eq!(count.get(), 0);
        act1();

        set.retain(&1, |cb| {
            cb();
            true
        });
        assert_eq!(count.get(), 1);

        // Dropping subscription stops delivery.
        drop(sub1);
        set.retain(&1, |cb| {
            cb();
            true
        });
        assert_eq!(count.get(), 1);

        // Detach and join:
        let c2 = Rc::clone(&count);
        let (sub2, act2) = set.insert(1, Rc::new(move || c2.set(c2.get() + 10)));
        act2();
        let c3 = Rc::clone(&count);
        let (sub3, act3) = set.insert(1, Rc::new(move || c3.set(c3.get() + 100)));
        act3();
        let joined = Subscription::join(sub2, sub3);
        set.retain(&1, |cb| {
            cb();
            true
        });
        assert_eq!(count.get(), 111);
        drop(joined);
        set.retain(&1, |cb| {
            cb();
            true
        });
        assert_eq!(count.get(), 111);

        // Self-drop inside callback:
        let holder: Rc<RefCell<Option<Subscription>>> = Rc::new(RefCell::new(None));
        let holder_cb = Rc::clone(&holder);
        let c4 = Rc::clone(&count);
        let (sub4, act4) = set.insert(
            2,
            Rc::new(move || {
                c4.set(c4.get() + 1);
                holder_cb.borrow_mut().take();
            }),
        );
        *holder.borrow_mut() = Some(sub4);
        act4();
        set.retain(&2, |cb| {
            cb();
            true
        });
        assert_eq!(count.get(), 112);
        set.retain(&2, |cb| {
            cb();
            true
        });
        assert_eq!(count.get(), 112);
    }

    #[test]
    fn subscriber_set_sibling_drop_during_emission_does_not_fire_dropped_sibling() {
        let set = SubscriberSet::<u32, Rc<dyn Fn()>>::new();
        let a_hits = Rc::new(Cell::new(0_usize));
        let b_hits = Rc::new(Cell::new(0_usize));
        let b_holder: Rc<RefCell<Option<Subscription>>> = Rc::new(RefCell::new(None));

        let b_holder_cb = Rc::clone(&b_holder);
        let a_hits_cb = Rc::clone(&a_hits);
        let (sub_a, act_a) = set.insert(
            1,
            Rc::new(move || {
                a_hits_cb.set(a_hits_cb.get() + 1);
                let _ = b_holder_cb.borrow_mut().take();
            }),
        );

        let b_hits_cb = Rc::clone(&b_hits);
        let (sub_b, act_b) = set.insert(
            1,
            Rc::new(move || {
                b_hits_cb.set(b_hits_cb.get() + 1);
            }),
        );

        *b_holder.borrow_mut() = Some(sub_b);
        act_a();
        act_b();

        set.retain(&1, |cb| {
            cb();
            true
        });
        assert_eq!(a_hits.get(), 1);
        assert_eq!(b_hits.get(), 0);

        // Subsequent emission also does not fire dropped sibling.
        set.retain(&1, |cb| {
            cb();
            true
        });
        assert_eq!(a_hits.get(), 2);
        assert_eq!(b_hits.get(), 0);

        drop(sub_a);
    }

    #[test]
    fn subscriber_set_insert_then_sibling_drop_during_retain_drops_closure() {
        let set = SubscriberSet::<u32, Rc<dyn Fn()>>::new();
        let b_sentinel = Rc::new(());
        let c_sentinel = Rc::new(());
        let d_sentinel = Rc::new(());

        let b_hits = Rc::new(Cell::new(0_usize));
        let c_hits = Rc::new(Cell::new(0_usize));
        let b_holder: Rc<RefCell<Option<Subscription>>> = Rc::new(RefCell::new(None));
        let c_holder: Rc<RefCell<Option<Subscription>>> = Rc::new(RefCell::new(None));

        let set_cb = set.clone();
        let b_holder_cb = Rc::clone(&b_holder);
        let c_holder_cb = Rc::clone(&c_holder);
        let c_sentinel_cb = Rc::clone(&c_sentinel);
        let c_hits_cb = Rc::clone(&c_hits);
        let d_sentinel_cb = Rc::clone(&d_sentinel);
        let (sub_a, act_a) = set.insert(
            1,
            Rc::new(move || {
                // Insert C on the same key while `retain` is active.
                let c_sentinel_inner = Rc::clone(&c_sentinel_cb);
                let c_hits_inner = Rc::clone(&c_hits_cb);
                let (sub_c, act_c) = set_cb.insert(
                    1,
                    Rc::new(move || {
                        let _keep = &c_sentinel_inner;
                        c_hits_inner.set(c_hits_inner.get() + 1);
                    }),
                );
                act_c();
                *c_holder_cb.borrow_mut() = Some(sub_c);

                // Also insert D and immediately drop it during the same `retain`.
                let before_d_count = Rc::strong_count(&d_sentinel_cb);
                let d_sentinel_inner = Rc::clone(&d_sentinel_cb);
                let (sub_d, act_d) = set_cb.insert(
                    2,
                    Rc::new(move || {
                        let _keep = &d_sentinel_inner;
                    }),
                );
                assert_eq!(Rc::strong_count(&d_sentinel_cb), before_d_count + 1);
                act_d();
                drop(sub_d);
                assert_eq!(Rc::strong_count(&d_sentinel_cb), before_d_count);

                // Drop pre-existing sibling B after inserting C.
                let _ = b_holder_cb.borrow_mut().take();
            }),
        );
        act_a();

        let b_sentinel_cb = Rc::clone(&b_sentinel);
        let b_hits_cb = Rc::clone(&b_hits);
        let (sub_b, act_b) = set.insert(
            1,
            Rc::new(move || {
                let _keep = &b_sentinel_cb;
                b_hits_cb.set(b_hits_cb.get() + 1);
            }),
        );
        *b_holder.borrow_mut() = Some(sub_b);
        act_b();

        assert_eq!(Rc::strong_count(&b_sentinel), 2);
        set.retain(&1, |cb| {
            cb();
            true
        });

        assert_eq!(b_hits.get(), 0);
        assert_eq!(
            Rc::strong_count(&b_sentinel),
            1,
            "dropped sibling closure must not leak when insert occurs during retain"
        );
        assert_eq!(Rc::strong_count(&d_sentinel), 2);
        assert_eq!(Rc::strong_count(&c_sentinel), 3);

        // Next retain runs newly inserted C; drop sub_a first so only test + C hold sentinels.
        drop(sub_a);
        assert_eq!(Rc::strong_count(&d_sentinel), 1);
        assert_eq!(Rc::strong_count(&c_sentinel), 2);
        set.retain(&1, |cb| {
            cb();
            true
        });
        assert_eq!(c_hits.get(), 1);

        drop(c_holder.borrow_mut().take());
        assert_eq!(Rc::strong_count(&c_sentinel), 1);
    }

    #[test]
    fn subscriber_set_retain_recovers_subscribers_after_caught_panic() {
        use std::panic::{AssertUnwindSafe, catch_unwind};

        let set = SubscriberSet::<u32, Rc<dyn Fn()>>::new();
        let should_panic = Rc::new(Cell::new(true));
        let survivor_hits = Rc::new(Cell::new(0_usize));
        let other_key_hits = Rc::new(Cell::new(0_usize));
        let pending_hits = Rc::new(Cell::new(0_usize));
        let pending_holder: Rc<RefCell<Option<Subscription>>> = Rc::new(RefCell::new(None));

        let should_panic_cb = Rc::clone(&should_panic);
        let set_cb = set.clone();
        let pending_hits_cb = Rc::clone(&pending_hits);
        let pending_holder_cb = Rc::clone(&pending_holder);
        let (sub_panicker, act_panicker) = set.insert(
            1,
            Rc::new(move || {
                let pending_hits_inner = Rc::clone(&pending_hits_cb);
                let (sub_pending, act_pending) = set_cb.insert(
                    1,
                    Rc::new(move || {
                        pending_hits_inner.set(pending_hits_inner.get() + 1);
                    }),
                );
                act_pending();
                *pending_holder_cb.borrow_mut() = Some(sub_pending);
                if should_panic_cb.get() {
                    panic!("intentional subscriber panic");
                }
            }),
        );
        act_panicker();

        let survivor_hits_cb = Rc::clone(&survivor_hits);
        let (sub_survivor, act_survivor) = set.insert(
            1,
            Rc::new(move || {
                survivor_hits_cb.set(survivor_hits_cb.get() + 1);
            }),
        );
        act_survivor();

        let other_hits_cb = Rc::clone(&other_key_hits);
        let (sub_other, act_other) = set.insert(
            2,
            Rc::new(move || {
                other_hits_cb.set(other_hits_cb.get() + 1);
            }),
        );
        act_other();

        let panicked = catch_unwind(AssertUnwindSafe(|| {
            set.retain(&1, |cb| {
                cb();
                true
            });
        }));
        assert!(panicked.is_err());

        // Clear panic flag and drop the panicking subscription; verify surviving & pending subscribers still work.
        should_panic.set(false);
        drop(sub_panicker);

        set.retain(&1, |cb| {
            cb();
            true
        });
        set.retain(&2, |cb| {
            cb();
            true
        });

        assert_eq!(survivor_hits.get(), 1);
        assert_eq!(pending_hits.get(), 1);
        assert_eq!(other_key_hits.get(), 1);

        drop(sub_survivor);
        drop(sub_other);
        drop(pending_holder.borrow_mut().take());
    }
}
