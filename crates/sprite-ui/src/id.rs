//! 64-bit generational opaque handles and ABA-resistant slot tables.
//!
//! Each handle packs a 32-bit slot index in the low 32 bits and a non-zero
//! 32-bit generation in the high 32 bits. A raw value with generation `0`
//! (including `0u64`) is invalid (`INVALID`).

use std::fmt;
use std::num::{NonZeroU32, NonZeroU64};

/// Error returned when a generational handle table cannot allocate a slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HandleAllocError {
    /// All `u32::MAX` slots are exhausted.
    TableFull,
}

impl fmt::Display for HandleAllocError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TableFull => f.write_str("handle table capacity exceeded u32::MAX"),
        }
    }
}

impl std::error::Error for HandleAllocError {}

/// Trait implemented by all 64-bit generational handle types.
pub trait HandleId: Copy + Eq + Ord + std::hash::Hash + fmt::Debug + 'static {
    /// The invalid sentinel handle (`raw == 0`).
    const INVALID: Self;

    /// Constructs a valid handle from a slot index and a non-zero generation.
    fn from_parts(slot: u32, generation: NonZeroU32) -> Self;

    /// Decodes a raw `u64`, returning `None` if the generation bits are zero.
    fn try_from_raw(raw: u64) -> Option<Self>;

    /// Returns the raw packed 64-bit representation.
    fn to_raw(self) -> u64;

    /// Returns the 32-bit slot index.
    fn slot(self) -> u32;

    /// Returns the non-zero 32-bit generation, or `None` if invalid.
    fn generation(self) -> Option<NonZeroU32>;

    /// Returns `true` if this handle carries a non-zero generation.
    fn is_valid(self) -> bool {
        self.generation().is_some()
    }
}

macro_rules! define_handle {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[repr(C)]
        #[derive(
            Clone,
            Copy,
            PartialEq,
            Eq,
            PartialOrd,
            Ord,
            Hash,
            Debug,
            Default,
            bytemuck::Pod,
            bytemuck::Zeroable,
        )]
        pub struct $name {
            raw: u64,
        }

        impl $name {
            /// The invalid handle sentinel (`0`).
            pub const INVALID: Self = Self { raw: 0 };

            /// Packs a 32-bit `slot` and a non-zero 32-bit `generation` into a handle.
            #[inline]
            pub const fn from_parts(slot: u32, generation: NonZeroU32) -> Self {
                Self {
                    raw: ((generation.get() as u64) << 32) | (slot as u64),
                }
            }

            /// Decodes a raw 64-bit value, rejecting zero-generation bit patterns.
            #[inline]
            pub const fn try_from_raw(raw: u64) -> Option<Self> {
                if (raw >> 32) == 0 {
                    None
                } else {
                    Some(Self { raw })
                }
            }

            /// Decodes a raw 64-bit value, mapping zero-generation values to [`Self::INVALID`].
            #[inline]
            pub const fn from_raw(raw: u64) -> Self {
                match Self::try_from_raw(raw) {
                    Some(id) => id,
                    None => Self::INVALID,
                }
            }

            /// Returns the packed 64-bit representation.
            #[inline]
            pub const fn as_u64(self) -> u64 {
                self.raw
            }

            /// Alias for [`Self::as_u64`].
            #[inline]
            pub const fn to_raw(self) -> u64 {
                self.raw
            }

            /// Returns the raw value as a [`NonZeroU64`] when valid.
            #[inline]
            pub const fn as_non_zero_u64(self) -> Option<NonZeroU64> {
                if self.is_valid() {
                    NonZeroU64::new(self.raw)
                } else {
                    None
                }
            }

            /// Returns the 32-bit slot index.
            #[inline]
            pub const fn slot(self) -> u32 {
                self.raw as u32
            }

            /// Returns the non-zero 32-bit generation, or `None` if invalid.
            #[inline]
            pub const fn generation(self) -> Option<NonZeroU32> {
                NonZeroU32::new((self.raw >> 32) as u32)
            }

            /// Returns `true` when the handle has a non-zero generation.
            #[inline]
            pub const fn is_valid(self) -> bool {
                (self.raw >> 32) != 0
            }
        }

        impl HandleId for $name {
            const INVALID: Self = Self::INVALID;

            #[inline]
            fn from_parts(slot: u32, generation: NonZeroU32) -> Self {
                Self::from_parts(slot, generation)
            }

            #[inline]
            fn try_from_raw(raw: u64) -> Option<Self> {
                Self::try_from_raw(raw)
            }

            #[inline]
            fn to_raw(self) -> u64 {
                self.as_u64()
            }

            #[inline]
            fn slot(self) -> u32 {
                self.slot()
            }

            #[inline]
            fn generation(self) -> Option<NonZeroU32> {
                self.generation()
            }
        }

        impl From<u64> for $name {
            #[inline]
            fn from(raw: u64) -> Self {
                Self::from_raw(raw)
            }
        }

        impl From<$name> for u64 {
            #[inline]
            fn from(id: $name) -> Self {
                id.as_u64()
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                match self.generation() {
                    Some(generation) => {
                        write!(f, "{}({}#{})", stringify!($name), self.slot(), generation.get())
                    }
                    None => write!(f, "{}(invalid)", stringify!($name)),
                }
            }
        }
    };
}

define_handle!(
    /// 64-bit generational identifier for a platform or UI window.
    WindowId
);
define_handle!(
    /// 64-bit generational identifier for a reactive entity in [`crate::App`].
    EntityId
);
define_handle!(
    /// 64-bit generational identifier for a retained terminal grid.
    GridId
);
define_handle!(
    /// 64-bit generational identifier for a mutable GPU texture.
    TextureId
);
define_handle!(
    /// 64-bit generational identifier for a resolved font face.
    FontId
);
define_handle!(
    /// 64-bit generational identifier for a focusable node.
    FocusId
);

/// Advances a non-zero generation counter, wrapping `u32::MAX` directly to `1`.
#[inline]
pub(crate) const fn next_generation(current: NonZeroU32) -> NonZeroU32 {
    match NonZeroU32::new(current.get().wrapping_add(1)) {
        Some(next) => next,
        None => NonZeroU32::MIN,
    }
}

#[derive(Debug, Clone)]
struct SlotEntry<V> {
    generation: NonZeroU32,
    value: Option<V>,
}

/// An ABA-resistant generational arena indexed by a 64-bit [`HandleId`].
#[derive(Debug, Clone)]
pub struct HandleTable<K: HandleId, V> {
    entries: Vec<SlotEntry<V>>,
    free_slots: Vec<u32>,
    len: usize,
    _marker: std::marker::PhantomData<fn() -> K>,
}

impl<K: HandleId, V> Default for HandleTable<K, V> {
    fn default() -> Self {
        Self::new()
    }
}

impl<K: HandleId, V> HandleTable<K, V> {
    /// Creates an empty handle table.
    pub const fn new() -> Self {
        Self {
            entries: Vec::new(),
            free_slots: Vec::new(),
            len: 0,
            _marker: std::marker::PhantomData,
        }
    }

    /// Returns the number of live entries in the table.
    pub const fn len(&self) -> usize {
        self.len
    }

    /// Returns `true` if no live entries remain.
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Inserts `value` and returns its generational handle.
    pub fn try_insert(&mut self, value: V) -> Result<K, HandleAllocError> {
        if let Some(slot) = self.free_slots.pop() {
            let Some(entry) = self.entries.get_mut(slot as usize) else {
                return Err(HandleAllocError::TableFull);
            };
            entry.value = Some(value);
            self.len += 1;
            return Ok(K::from_parts(slot, entry.generation));
        }

        let Ok(slot) = u32::try_from(self.entries.len()) else {
            return Err(HandleAllocError::TableFull);
        };
        let generation = NonZeroU32::MIN;
        self.entries.push(SlotEntry {
            generation,
            value: Some(value),
        });
        self.len += 1;
        Ok(K::from_parts(slot, generation))
    }

    /// Inserts `value` and returns its generational handle.
    ///
    /// # Panics
    ///
    /// Panics if more than `u32::MAX` slots are simultaneously allocated.
    pub fn insert(&mut self, value: V) -> K {
        match self.try_insert(value) {
            Ok(id) => id,
            Err(err) => panic!("{err}"),
        }
    }

    /// Returns `true` if `id` refers to a currently live entry.
    pub fn contains(&self, id: K) -> bool {
        self.get(id).is_some()
    }

    /// Looks up an immutable reference by generational handle.
    pub fn get(&self, id: K) -> Option<&V> {
        let generation = id.generation()?;
        let entry = self.entries.get(id.slot() as usize)?;
        if entry.generation == generation {
            entry.value.as_ref()
        } else {
            None
        }
    }

    /// Looks up a mutable reference by generational handle.
    pub fn get_mut(&mut self, id: K) -> Option<&mut V> {
        let generation = id.generation()?;
        let entry = self.entries.get_mut(id.slot() as usize)?;
        if entry.generation == generation {
            entry.value.as_mut()
        } else {
            None
        }
    }

    /// Removes the entry for `id`, bumping its slot generation to prevent ABA reuse.
    pub fn remove(&mut self, id: K) -> Option<V> {
        let generation = id.generation()?;
        let slot = id.slot();
        let entry = self.entries.get_mut(slot as usize)?;
        if entry.generation != generation {
            return None;
        }
        let value = entry.value.take()?;
        entry.generation = next_generation(entry.generation);
        self.free_slots.push(slot);
        self.len -= 1;
        Some(value)
    }

    /// Iterates over all live `(handle, &value)` pairs.
    pub fn iter(&self) -> impl Iterator<Item = (K, &V)> {
        self.entries.iter().enumerate().filter_map(|(idx, entry)| {
            let value = entry.value.as_ref()?;
            let slot = u32::try_from(idx).ok()?;
            Some((K::from_parts(slot, entry.generation), value))
        })
    }

    /// Iterates over all live `(handle, &mut value)` pairs.
    pub fn iter_mut(&mut self) -> impl Iterator<Item = (K, &mut V)> {
        self.entries
            .iter_mut()
            .enumerate()
            .filter_map(|(idx, entry)| {
                let value = entry.value.as_mut()?;
                let slot = u32::try_from(idx).ok()?;
                Some((K::from_parts(slot, entry.generation), value))
            })
    }

    /// Clears all live entries and bumps their generations.
    pub fn clear(&mut self) {
        self.free_slots.clear();
        for (idx, entry) in self.entries.iter_mut().enumerate() {
            if entry.value.take().is_some() {
                entry.generation = next_generation(entry.generation);
            }
            if let Ok(slot) = u32::try_from(idx) {
                self.free_slots.push(slot);
            }
        }
        self.len = 0;
    }
}

/// An ABA-resistant generational allocator without associated payload storage.
#[derive(Debug, Clone)]
pub struct SlotAllocator<K: HandleId> {
    table: HandleTable<K, ()>,
}

impl<K: HandleId> Default for SlotAllocator<K> {
    fn default() -> Self {
        Self::new()
    }
}

impl<K: HandleId> SlotAllocator<K> {
    /// Creates an empty slot allocator.
    pub const fn new() -> Self {
        Self {
            table: HandleTable::new(),
        }
    }

    /// Allocates a new generational handle.
    pub fn try_alloc(&mut self) -> Result<K, HandleAllocError> {
        self.table.try_insert(())
    }

    /// Allocates a new generational handle.
    pub fn alloc(&mut self) -> K {
        self.table.insert(())
    }

    /// Returns `true` if `id` is currently allocated.
    pub fn is_live(&self, id: K) -> bool {
        self.table.contains(id)
    }

    /// Releases `id` and bumps its slot generation. Returns `true` if it was live.
    pub fn free(&mut self, id: K) -> bool {
        self.table.remove(id).is_some()
    }

    /// Returns the number of currently allocated slots.
    pub const fn len(&self) -> usize {
        self.table.len()
    }

    /// Returns `true` if zero slots are currently allocated.
    pub const fn is_empty(&self) -> bool {
        self.table.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handle_layout_and_invalid_sentinels() {
        macro_rules! check_handle {
            ($ty:ty) => {
                assert_eq!(std::mem::size_of::<$ty>(), 8);
                assert_eq!(std::mem::align_of::<$ty>(), 8);
                assert!(!<$ty>::INVALID.is_valid());
                assert_eq!(<$ty>::INVALID.as_u64(), 0);
                assert_eq!(<$ty>::INVALID.as_non_zero_u64(), None);
                assert_eq!(<$ty>::INVALID.generation(), None);
                assert_eq!(<$ty>::default(), <$ty>::INVALID);
                assert_eq!(<$ty>::try_from_raw(0), None);
                // Zero-generation with non-zero slot must also be rejected!
                assert_eq!(<$ty>::try_from_raw(42), None);
                assert_eq!(<$ty>::from(42), <$ty>::INVALID);

                let generation = NonZeroU32::new(7).unwrap();
                let id = <$ty>::from_parts(99, generation);
                assert!(id.is_valid());
                assert_eq!(id.slot(), 99);
                assert_eq!(id.generation(), Some(generation));
                assert_eq!(<$ty>::try_from_raw(id.as_u64()), Some(id));
                assert_eq!(<$ty>::from(id.to_raw()), id);
                assert!(id.as_non_zero_u64().is_some());

                let bytes = bytemuck::bytes_of(&id);
                let round_trip: $ty = *bytemuck::from_bytes(bytes);
                assert_eq!(round_trip, id);
            };
        }

        check_handle!(WindowId);
        check_handle!(EntityId);
        check_handle!(GridId);
        check_handle!(TextureId);
        check_handle!(FontId);
        check_handle!(FocusId);
    }

    #[test]
    fn handle_table_prevents_aba_reuse() {
        let mut table = HandleTable::<EntityId, &str>::new();
        let first = table.insert("alpha");
        assert_eq!(table.get(first), Some(&"alpha"));
        assert_eq!(table.len(), 1);

        assert_eq!(table.remove(first), Some("alpha"));
        assert_eq!(table.get(first), None);
        assert_eq!(table.remove(first), None);
        assert!(table.is_empty());

        let second = table.insert("beta");
        assert_eq!(second.slot(), first.slot());
        assert_ne!(second.generation(), first.generation());
        assert_ne!(second, first);
        assert_eq!(table.get(first), None);
        assert_eq!(table.get(second), Some(&"beta"));

        // Mutating through stale handle fails, live handle succeeds.
        assert_eq!(table.get_mut(first), None);
        if let Some(slot) = table.get_mut(second) {
            *slot = "gamma";
        }
        assert_eq!(table.get(second), Some(&"gamma"));
    }

    #[test]
    fn generation_wraparound_skips_zero() {
        let max_gen = NonZeroU32::new(u32::MAX).unwrap();
        let wrapped = next_generation(max_gen);
        assert_eq!(wrapped, NonZeroU32::MIN);
        assert_eq!(wrapped.get(), 1);

        let mut table = HandleTable::<TextureId, u32>::new();
        let id = table.insert(10);
        table.entries[0].generation = max_gen;
        let max_id = TextureId::from_parts(id.slot(), max_gen);
        assert_eq!(table.remove(max_id), Some(10));
        let next_id = table.insert(20);
        assert_eq!(next_id.slot(), 0);
        assert_eq!(next_id.generation(), Some(NonZeroU32::MIN));
        assert!(next_id.is_valid());
    }

    #[test]
    fn slot_allocator_lifecycle() {
        let mut alloc = SlotAllocator::<FocusId>::new();
        let a = alloc.alloc();
        let b = alloc.alloc();
        assert!(alloc.is_live(a));
        assert!(alloc.is_live(b));
        assert_eq!(alloc.len(), 2);

        assert!(alloc.free(a));
        assert!(!alloc.free(a));
        assert!(!alloc.is_live(a));

        let c = alloc.alloc();
        assert_eq!(c.slot(), a.slot());
        assert_ne!(c, a);
        assert!(alloc.is_live(c));
    }

    #[test]
    fn handle_table_clear_invalidates_existing_handles() {
        let mut table = HandleTable::<GridId, usize>::new();
        let h1 = table.insert(1);
        let h2 = table.insert(2);
        table.clear();
        assert!(table.is_empty());
        assert_eq!(table.get(h1), None);
        assert_eq!(table.get(h2), None);

        let h3 = table.insert(3);
        assert!(h3 != h1 && h3 != h2);
        assert_eq!(table.get(h3), Some(&3));
    }
}
