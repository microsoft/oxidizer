// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::num::NonZeroU32;

// A VecDeque cannot remove a known waiter without scanning and shifting.
// Stable indices give O(1) unlinking in safe Rust; generations distinguish
// registrations whose slots have been reused after notification.
//
// Links are u32 indices with a sentinel so a list header stays at 40 bytes;
// queue channels embed two lists in their shared state. Generations are 32-bit
// so a key fits in eight bytes, which keeps the endpoints and futures that store
// one small. A slot whose generation reaches u32::MAX retires instead of
// returning to the free list, so a stale key never matches a later registration.
#[derive(Debug)]
pub(super) struct SlotList<T> {
    slots: Vec<Slot<T>>,
    first: u32,
    last: u32,
    free: u32,
    len: u32,
}

const NONE: u32 = u32::MAX;

impl<T> SlotList<T> {
    pub(super) const fn new() -> Self {
        Self {
            slots: Vec::new(),
            first: NONE,
            last: NONE,
            free: NONE,
            len: 0,
        }
    }

    pub(super) fn len(&self) -> usize {
        self.len as usize
    }

    pub(super) fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub(super) fn push_back(&mut self, value: T) -> Key {
        let index = if self.free == NONE {
            let index = u32::try_from(self.slots.len())
                .ok()
                .filter(|index| *index != NONE)
                .expect("a waiter list holds fewer than u32::MAX registrations; each needs its own live future");
            // Most primitives have one waiter at a time; start without spare capacity.
            // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "Reserving exactly one more slot only changes how often a long waiter list reallocates, not its slots or their order.")]
            if self.slots.capacity() == 0 {
                self.slots.reserve_exact(1);
            }
            self.slots.push(Slot {
                value: None,
                previous: NONE,
                next: NONE,
                generation: 0,
            });
            index
        } else {
            let index = self.free;
            self.free = self.slots[index as usize].next;
            index
        };
        let last = self.last;
        let slot = &mut self.slots[index as usize];
        // Generations start at one and only grow, so a key never sees zero.
        // A slot at u32::MAX retires on removal, so this never overflows.
        slot.generation += 1;
        slot.value = Some(value);
        slot.previous = last;
        slot.next = NONE;
        let key = Key {
            index,
            generation: NonZeroU32::new(slot.generation).expect("generations start at one and only increase"),
        };
        if last == NONE {
            self.first = index;
        } else {
            self.slots[last as usize].next = index;
        }
        self.last = index;
        self.len += 1;
        key
    }

    pub(super) fn get_mut(&mut self, key: Key) -> Option<&mut T> {
        let slot = self.slots.get_mut(key.index as usize)?;
        (slot.generation == key.generation.get()).then_some(slot.value.as_mut()).flatten()
    }

    pub(super) fn remove(&mut self, key: Key) -> Option<T> {
        let slot = self.slots.get(key.index as usize)?;
        if slot.generation != key.generation.get() || slot.value.is_none() {
            return None;
        }
        let previous = slot.previous;
        let next = slot.next;
        if previous == NONE {
            self.first = next;
        } else {
            self.slots[previous as usize].next = next;
        }
        if next == NONE {
            self.last = previous;
        } else {
            self.slots[next as usize].previous = previous;
        }
        let slot = &mut self.slots[key.index as usize];
        slot.previous = NONE;
        // A slot with an exhausted generation retires, so no later key can repeat one of its keys.
        if slot.generation != u32::MAX {
            slot.next = self.free;
            self.free = key.index;
        }
        self.len -= 1;
        slot.value.take()
    }

    pub(super) fn remove_index_if(&mut self, index: usize, matches: impl FnOnce(&T) -> bool) -> Option<T> {
        let slot = self.slots.get(index)?;
        if !matches(slot.value.as_ref()?) {
            return None;
        }
        let key = Key {
            index: u32::try_from(index).expect("an occupied slot index was created from a u32"),
            generation: NonZeroU32::new(slot.generation).expect("an occupied slot has a generation of at least one"),
        };
        self.remove(key)
    }

    pub(super) fn pop_front(&mut self) -> Option<T> {
        if self.first == NONE {
            return None;
        }
        self.pop_first()
    }

    // Out of line, so the empty check stays small in the ready paths that inline it.
    #[inline(never)]
    fn pop_first(&mut self) -> Option<T> {
        let index = self.first;
        self.remove(Key {
            index,
            generation: NonZeroU32::new(self.slots[index as usize].generation).expect("a linked slot has a generation of at least one"),
        })
    }
}

/// A generation-checked registration handle.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Key {
    index: u32,
    generation: NonZeroU32,
}

impl Key {
    pub(super) const fn index(self) -> usize {
        self.index as usize
    }
}

#[derive(Debug)]
struct Slot<T> {
    value: Option<T>,
    previous: u32,
    next: u32,
    generation: u32,
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn removed_slot_clears_its_previous_link_before_reuse() {
        let mut list = SlotList::new();
        let first = list.push_back(13);
        let second = list.push_back(17);
        assert_eq!(list.slots[second.index()].previous, first.index);
        assert_eq!(list.remove(second), Some(17));
        assert_eq!(list.slots[second.index()].previous, NONE);
        assert_eq!(list.slots[second.index()].value, None);
        assert_eq!(list.pop_front(), Some(13));
    }

    #[test]
    fn consecutive_removals_keep_both_slots_available_for_reuse() {
        let mut list = SlotList::new();
        let first = list.push_back(13);
        let second = list.push_back(17);
        assert_eq!(list.remove(second), Some(17));
        assert_eq!(list.remove(first), Some(13));

        list.push_back(19);
        list.push_back(23);
        assert_eq!(list.slots.len(), 2);
        assert_eq!(list.pop_front(), Some(19));
        assert_eq!(list.pop_front(), Some(23));
        assert!(list.is_empty());
    }

    #[test]
    fn slot_generation_advances_on_every_reuse_and_rejects_all_stale_keys() {
        let mut list = SlotList::new();
        let mut stale = Vec::new();
        for value in 0..5 {
            let key = list.push_back(value);
            assert_eq!(key.generation.get(), value + 1);
            for old in &stale {
                assert_eq!(list.get_mut(*old), None);
                assert_eq!(list.remove(*old), None);
            }
            assert_eq!(list.remove(key), Some(value));
            stale.push(key);
        }
        let first = list.push_back(7);
        let middle = list.push_back(11);
        let tail = list.push_back(13);
        assert_eq!(list.remove_index_if(middle.index(), |value| *value == 11), Some(11));
        assert_eq!(list.pop_front(), Some(7));
        assert_eq!(list.pop_front(), Some(13));
        assert_eq!(list.pop_front(), None);
        assert_eq!(list.remove(first), None);
        assert_eq!(list.remove(tail), None);
        assert!(list.is_empty());
    }

    #[test]
    fn unlinking_preserves_order_and_reused_slots_reject_old_keys() {
        let mut list = SlotList::new();
        assert!(list.is_empty());
        assert_eq!(list.pop_front(), None);
        let first = list.push_back(1);
        assert_eq!(list.slots.capacity(), 1);
        let middle = list.push_back(2);
        let tail = list.push_back(3);
        assert_eq!(list.len(), 3);
        assert_eq!(list.remove(middle), Some(2));
        let reused = list.push_back(4);
        assert_eq!(reused.index(), middle.index());
        assert_ne!(reused, middle);
        assert_eq!(list.remove(middle), None);
        assert_eq!(list.get_mut(middle), None);
        *list.get_mut(reused).unwrap() = 5;
        assert_eq!(list.remove_index_if(first.index(), |value| *value == 2), None);
        assert_eq!(list.pop_front(), Some(1));
        assert_eq!(list.remove(tail), Some(3));
        assert_eq!(list.pop_front(), Some(5));
        assert_eq!(list.remove(reused), None);
        assert!(list.is_empty());
        let out_of_range = Key {
            index: NONE - 1,
            generation: NonZeroU32::MIN,
        };
        assert_eq!(list.get_mut(out_of_range), None);
        assert_eq!(list.remove(out_of_range), None);
        assert_eq!(list.remove_index_if(usize::MAX, |_| true), None);
        assert_eq!(list.remove_index_if(reused.index(), |_| true), None);
    }

    #[test]
    fn a_slot_with_an_exhausted_generation_retires_instead_of_being_reused() {
        let mut list = SlotList::new();
        let initial = list.push_back(1);
        assert_eq!(list.remove(initial), Some(1));
        list.slots[initial.index()].generation = u32::MAX - 1;
        let exhausted = list.push_back(2);
        assert_eq!((exhausted.index(), exhausted.generation.get()), (initial.index(), u32::MAX));
        assert_eq!(list.remove(exhausted), Some(2));
        let replacement = list.push_back(3);
        assert_ne!(replacement.index(), exhausted.index());
        assert_eq!(list.slots.len(), 2);
        assert_eq!(list.get_mut(exhausted), None);
        assert_eq!(list.remove(exhausted), None);
        assert_eq!(list.remove_index_if(exhausted.index(), |_| true), None);
        assert_eq!(list.pop_front(), Some(3));
        assert!(list.is_empty());
    }

    #[test]
    fn keys_and_list_headers_stay_compact() {
        assert_eq!(size_of::<Option<Key>>(), 8);
        assert_eq!(size_of::<SlotList<std::task::Waker>>(), 40);
        assert_eq!(size_of::<Slot<std::task::Waker>>(), 32);
    }
}
