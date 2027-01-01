// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

//! The [`DependencyNode`]s of a binding, in one allocation.
//!
//! Most bindings read one property, so a single node is allocated as it is. Several nodes lie
//! behind each other in a [`Block`].
//!
//! The nodes are in the lists of the properties the binding read, so they can't just be copied.
//! While the binding is evaluated they stay where they are. An evaluation takes the places of the
//! one before in the same order, and the nodes that don't fit there lie in the [`Evaluation`] for
//! the time being. Only if the number of nodes changed they move to an allocation that fits, and
//! the lists are mended.

use super::{BindingHolder, DependencyNode};
use alloc::vec::Vec;
use core::alloc::Layout;
use core::cell::{Cell, UnsafeCell};
use core::mem::MaybeUninit;
use core::pin::Pin;
use core::ptr::{NonNull, null_mut};

/// The nodes of a binding: null, or a pointer whose two least significant bits tell to what.
///
/// Without a flag it is the only node.
#[repr(transparent)]
pub(super) struct DependencyNodes(Cell<*mut ()>);

/// The pointer is to a [`Block`].
const BLOCK: usize = 0b01;
/// The pointer is to the [`Evaluation`] that currently collects the nodes.
const EVALUATION: usize = 0b10;
const FLAGS: usize = BLOCK | EVALUATION;

const _: () = assert!(core::mem::align_of::<DependencyNode>() > FLAGS);
const _: () = assert!(core::mem::align_of::<Block>() > FLAGS);
const _: () = assert!(core::mem::align_of::<Evaluation>() > FLAGS);

/// Up to this many nodes a block has no room for more.
const EXACT: usize = 8;
/// How many new nodes an evaluation holds without allocating.
const INLINE: usize = 4;
/// How many nodes the first of [`Evaluation::chunks`] has. Each one is twice as large as the
/// one before.
const FIRST_CHUNK: usize = 8;

/// The start of an allocation with `capacity` nodes behind it, the first `len` of them in use.
#[repr(C)]
struct Block {
    len: Cell<u32>,
    capacity: u32,
    nodes: [DependencyNode; 0],
}

impl Block {
    fn layout(capacity: usize) -> Layout {
        let nodes = Layout::array::<DependencyNode>(capacity).unwrap();
        Layout::new::<Self>().extend(nodes).unwrap().0.pad_to_align()
    }
}

/// Where the nodes of an allocation are.
#[derive(Clone, Copy)]
struct Places {
    first: *mut DependencyNode,
    len: usize,
    capacity: usize,
}

impl Places {
    /// Safety: `nodes` is null or a valid allocation, not an evaluation
    unsafe fn of(nodes: *mut ()) -> Self {
        debug_assert!(nodes.addr() & EVALUATION == 0);
        if nodes.is_null() {
            Self { first: null_mut(), len: 0, capacity: 0 }
        } else if nodes.addr() & BLOCK == 0 {
            Self { first: nodes.cast(), len: 1, capacity: 1 }
        } else {
            let block = nodes.map_addr(|a| a & !FLAGS).cast::<Block>();
            unsafe {
                Self {
                    first: (&raw mut (*block).nodes).cast(),
                    len: (*block).len.get() as usize,
                    capacity: (*block).capacity as usize,
                }
            }
        }
    }
}

/// Allocates places for `len` nodes, which the caller has to write.
fn allocate(len: usize) -> *mut () {
    fn allocate(layout: Layout) -> *mut u8 {
        // Safety: the size of the layout isn't zero
        let memory = unsafe { alloc::alloc::alloc(layout) };
        if memory.is_null() {
            alloc::alloc::handle_alloc_error(layout)
        }
        memory
    }
    if len == 0 {
        return null_mut();
    }
    if len == 1 {
        return allocate(Layout::new::<DependencyNode>()).cast();
    }
    // With some room for a long list, as one that changes a little each time would otherwise
    // be copied each time.
    let capacity = if len <= EXACT { len } else { len + len / 8 };
    let block = allocate(Block::layout(capacity)).cast::<Block>();
    let head = Block {
        len: Cell::new(len.try_into().unwrap()),
        capacity: capacity.try_into().unwrap(),
        nodes: [],
    };
    // Safety: the allocation is large enough and aligned
    unsafe { block.write(head) };
    block.cast::<()>().map_addr(|a| a | BLOCK)
}

/// Frees what [`allocate`] returned.
///
/// Safety: no node in it is in a list
unsafe fn free(nodes: *mut ()) {
    let layout = match unsafe { Places::of(nodes) }.capacity {
        0 => return,
        1 => Layout::new::<DependencyNode>(),
        capacity => Block::layout(capacity),
    };
    unsafe { alloc::alloc::dealloc(nodes.map_addr(|a| a & !FLAGS).cast(), layout) };
}

/// Collects the nodes of a binding while it is evaluated.
struct Evaluation {
    /// The allocation of the previous evaluation, whose places are used first.
    previous: *mut (),
    /// The same allocation.
    places: Places,
    /// How many nodes there are so far.
    len: Cell<usize>,
    /// The first nodes that don't fit in `places`.
    inline: UnsafeCell<[MaybeUninit<DependencyNode>; INLINE]>,
    /// The nodes after these.
    chunks: UnsafeCell<Vec<NonNull<DependencyNode>>>,
}

impl Evaluation {
    /// Safety: `previous` is null or a valid allocation
    unsafe fn new(previous: *mut ()) -> Self {
        let places = unsafe { Places::of(previous) };
        // The properties the binding read before don't notify it any more.
        for i in 0..places.len {
            // Safety: the first `len` places have a node
            unsafe { (*places.first.add(i)).remove() };
        }
        Self {
            previous,
            places,
            len: Cell::new(0),
            inline: UnsafeCell::new([const { MaybeUninit::uninit() }; INLINE]),
            chunks: UnsafeCell::new(Vec::new()),
        }
    }

    /// The place of the node `index`, which must be used already or the next one.
    #[inline]
    fn place(&self, index: usize) -> *mut DependencyNode {
        if index < self.places.capacity {
            // Safety: `places` has `capacity` places
            unsafe { self.places.first.add(index) }
        } else {
            self.place_of_new(index - self.places.capacity)
        }
    }

    #[inline(never)]
    fn place_of_new(&self, index: usize) -> *mut DependencyNode {
        if index < INLINE {
            // Safety: `inline` has `INLINE` places
            return unsafe { self.inline.get().cast::<DependencyNode>().add(index) };
        }
        // The chunk `n` starts at `FIRST_CHUNK * (2^n - 1)`.
        let index = index - INLINE;
        let chunk = (index / FIRST_CHUNK + 1).ilog2() as usize;
        let start = FIRST_CHUNK * ((1 << chunk) - 1);
        // Safety: nothing else has a reference to the vector, and what it points to doesn't move
        // when it grows.
        let chunks = unsafe { &mut *self.chunks.get() };
        if chunk == chunks.len() {
            let layout = Self::chunk_layout(chunk);
            // Safety: the size of the layout isn't zero
            let memory = unsafe { alloc::alloc::alloc(layout) };
            let Some(memory) = NonNull::new(memory.cast()) else {
                alloc::alloc::handle_alloc_error(layout)
            };
            chunks.push(memory);
        }
        // Safety: the chunk has more than `index - start` places
        unsafe { chunks[chunk].as_ptr().add(index - start) }
    }

    fn chunk_layout(chunk: usize) -> Layout {
        Layout::array::<DependencyNode>(FIRST_CHUNK << chunk).unwrap()
    }

    /// Lets go of the nodes collected so far.
    fn restart(&self) {
        for i in 0..self.len.replace(0) {
            // Safety: these places have a node
            unsafe { (*self.place(i)).remove() };
        }
    }

    /// Returns the allocation with the nodes.
    ///
    /// Safety: must be called once, at the end
    unsafe fn finish(&self) -> *mut () {
        let len = self.len.get();
        let capacity = self.places.capacity;
        let fits = len == capacity || (len > EXACT && len <= capacity && capacity <= 2 * len);
        let nodes = if fits {
            if capacity > 1 {
                // Safety: an allocation for more than one node is a block
                unsafe {
                    let block = self.previous.map_addr(|a| a & !FLAGS).cast::<Block>();
                    (*block).len.set(len as u32);
                }
            }
            self.previous
        } else {
            let nodes = allocate(len);
            // Safety: there are `len` nodes and as many new places. The previous allocation has
            // no node in a list after that.
            unsafe {
                let to = Places::of(nodes).first;
                for i in 0..len {
                    DependencyNode::mem_move(self.place(i), to.add(i));
                }
                free(self.previous);
            }
            nodes
        };
        // Safety: this is the only reference to the vector, and the chunks have no node in a list
        // any more
        for (i, chunk) in core::mem::take(unsafe { &mut *self.chunks.get() }).iter().enumerate() {
            unsafe { alloc::alloc::dealloc(chunk.as_ptr().cast(), Self::chunk_layout(i)) };
        }
        nodes
    }
}

impl Default for DependencyNodes {
    fn default() -> Self {
        Self::new()
    }
}

impl DependencyNodes {
    pub const fn new() -> Self {
        Self(Cell::new(null_mut()))
    }

    fn evaluation(&self) -> Option<&Evaluation> {
        let nodes = self.0.get();
        // Safety: `evaluate` keeps the evaluation until it takes the pointer away
        (nodes.addr() & EVALUATION != 0)
            .then(|| unsafe { &*nodes.map_addr(|a| a & !FLAGS).cast::<Evaluation>() })
    }

    /// Runs `f`, which evaluates the binding, and keeps the nodes that are added meanwhile
    /// instead of the ones from before.
    ///
    /// # Safety
    /// `this` must be valid until this returns, and the nodes must not be dropped before.
    pub unsafe fn evaluate<R>(this: *const Self, f: impl FnOnce() -> R) -> R {
        // Safety: `this` is valid, and only has interior mutability
        let this = unsafe { &*this };
        if let Some(evaluation) = this.evaluation() {
            // A tracker that evaluates within its own evaluation, which goes on afterwards.
            evaluation.restart();
            return f();
        }
        // Safety: it isn't an evaluation
        let evaluation = unsafe { Evaluation::new(this.0.get()) };
        this.0.set((&raw const evaluation).cast_mut().cast::<()>().map_addr(|a| a | EVALUATION));
        // Also when `f` panics, as the properties have the nodes in their lists.
        // Safety: this runs once, and nothing uses the evaluation afterwards
        scopeguard::defer! { this.0.set(unsafe { evaluation.finish() }); }
        f()
    }

    /// Adds a node for `binding`, the binding these nodes belong to. It is in no list yet.
    ///
    /// The node may move when the current evaluation ends.
    pub fn push(&self, binding: *const BindingHolder) -> Pin<&DependencyNode> {
        let place = if let Some(evaluation) = self.evaluation() {
            let len = evaluation.len.get();
            let place = evaluation.place(len);
            evaluation.len.set(len + 1);
            place
        } else {
            debug_assert!(self.is_empty(), "nodes are only added by an evaluation");
            let nodes = allocate(1);
            self.0.set(nodes);
            nodes.cast()
        };
        // Safety: the place is valid and has no node that is in a list. The node only moves with
        // `mem_move`, which mends the lists.
        unsafe {
            place.write(DependencyNode::new(binding));
            Pin::new_unchecked(&*place)
        }
    }

    /// Returns true if there are no nodes
    pub fn is_empty(&self) -> bool {
        self.evaluation().map_or(self.0.get().is_null(), |evaluation| evaluation.len.get() == 0)
    }

    fn len(&self) -> usize {
        // Safety: it isn't an evaluation
        self.evaluation().map_or_else(
            || unsafe { Places::of(self.0.get()) }.len,
            |evaluation| evaluation.len.get(),
        )
    }

    fn get(&self, index: usize) -> Pin<&DependencyNode> {
        debug_assert!(index < self.len());
        let place = match self.evaluation() {
            Some(evaluation) => evaluation.place(index),
            // Safety: it isn't an evaluation, and has more than `index` nodes
            None => unsafe { Places::of(self.0.get()).first.add(index) },
        };
        // Safety: the place has a node, which only moves with `mem_move`
        unsafe { Pin::new_unchecked(&*place) }
    }

    /// The node that was added last
    pub fn last(&self) -> Option<Pin<&DependencyNode>> {
        self.len().checked_sub(1).map(|index| self.get(index))
    }

    #[cfg(test)]
    pub fn iter(&self) -> impl Iterator<Item = Pin<&DependencyNode>> {
        (0..self.len()).map(|index| self.get(index))
    }
}

impl Drop for DependencyNodes {
    fn drop(&mut self) {
        if let Some(evaluation) = self.evaluation() {
            debug_assert!(false, "a binding was dropped while it was evaluated");
            evaluation.restart();
            return;
        }
        for index in 0..self.len() {
            self.get(index).remove();
        }
        // Safety: the nodes are in no list any more
        unsafe { free(self.0.get()) };
    }
}

#[cfg(test)]
mod tests {
    use super::super::{ChangeTracker, Property, PropertyTracker};
    use super::*;
    use std::boxed::Box;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::rc::Rc;

    type Properties = Vec<Pin<Rc<Property<i32>>>>;

    fn properties(count: usize) -> Properties {
        (0..count).map(|_| Rc::pin(Property::new(0))).collect()
    }

    fn read(properties: &[Pin<Rc<Property<i32>>>]) -> i32 {
        properties.iter().map(|p| p.as_ref().get()).sum()
    }

    fn nodes(tracker: &PropertyTracker) -> &DependencyNodes {
        &tracker.holder.dep_nodes
    }

    fn addresses(tracker: &PropertyTracker) -> Vec<usize> {
        nodes(tracker).iter().map(|node| &raw const *node as usize).collect()
    }

    /// Whether exactly the first `count` of `properties` notify `tracker`, which reads them.
    fn assert_notified_by(
        tracker: &Pin<Box<PropertyTracker>>,
        properties: &Properties,
        count: usize,
    ) {
        for (i, property) in properties.iter().enumerate() {
            assert!(!tracker.as_ref().is_dirty());
            property.as_ref().set(property.as_ref().get() + 1);
            assert_eq!(tracker.as_ref().is_dirty(), i < count, "{i} of {count}");
            tracker.as_ref().evaluate_if_dirty(|| read(&properties[..count]));
        }
    }

    #[test]
    fn a_node_is_small() {
        #[cfg(target_pointer_width = "64")]
        assert_eq!(core::mem::size_of::<DependencyNode>(), 24);
        assert_eq!(core::mem::size_of::<DependencyNodes>(), core::mem::size_of::<usize>());
        assert_eq!(
            Block::layout(3).size(),
            3 * core::mem::size_of::<DependencyNode>() + core::mem::size_of::<Block>()
        );
    }

    #[test]
    fn every_number_of_nodes_after_every_other() {
        let sizes = [0, 1, 2, 3, 4, 5, 7, 8, 9, 12, 13, 14, 29, 40];
        let all = properties(41);
        for before in sizes {
            for after in sizes {
                let tracker = Box::pin(<PropertyTracker>::default());
                for count in [before, after] {
                    tracker.as_ref().evaluate(|| read(&all[..count]));
                    assert_eq!(nodes(&tracker).len(), count);
                    assert_notified_by(&tracker, &all, count);
                }
            }
        }
        // Nothing is left in the lists.
        for property in &all {
            property.as_ref().set(-1);
        }
    }

    #[test]
    fn the_same_number_of_nodes_stays_where_it_is() {
        let all = properties(24);
        for count in [1, 2, 8, 9, 24] {
            let tracker = Box::pin(<PropertyTracker>::default());
            tracker.as_ref().evaluate(|| read(&all[..count]));
            let before = addresses(&tracker);
            tracker.as_ref().evaluate(|| read(&all[24 - count..]));
            assert_eq!(addresses(&tracker), before);
            all[23].as_ref().set(all[23].as_ref().get() + 1);
            assert!(tracker.is_dirty());
        }
    }

    #[test]
    fn a_long_list_has_room() {
        let all = properties(160);
        let tracker = Box::pin(<PropertyTracker>::default());
        tracker.as_ref().evaluate(|| read(&all[..100]));
        let first = addresses(&tracker)[0];
        for count in [101, 112, 90, 56] {
            tracker.as_ref().evaluate(|| read(&all[..count]));
            assert_eq!(nodes(&tracker).len(), count);
            assert_eq!(addresses(&tracker)[0], first, "copied for {count}");
        }
        assert_notified_by(&tracker, &all, 56);
        // Too large by far, and too small.
        for (count, capacity) in [(20, 22), (160, 180)] {
            tracker.as_ref().evaluate(|| read(&all[..count]));
            // Safety: nothing is evaluated
            assert_eq!(unsafe { Places::of(nodes(&tracker).0.get()) }.capacity, capacity);
            assert_notified_by(&tracker, &all, count);
        }
    }

    #[test]
    fn nodes_of_one_binding_next_to_each_other_in_a_list_move() {
        // `a`, `b` and `a` again leaves two nodes of one tracker in the list of `a`, and with the
        // one of `other` gone they are neighbors.
        let (a, b) = (Rc::pin(Property::new(0)), Rc::pin(Property::new(0)));
        let tracker = Box::pin(<PropertyTracker>::default());
        let other = Box::pin(<PropertyTracker>::default());
        tracker.as_ref().evaluate_as_dependency_root(|| {
            a.as_ref().get();
            other.as_ref().evaluate_as_dependency_root(|| a.as_ref().get());
            a.as_ref().get();
            other.as_ref().evaluate_as_dependency_root(|| 0);
            b.as_ref().get();
        });
        assert_eq!(nodes(&tracker).len(), 3);
        a.as_ref().set(1);
        assert!(tracker.is_dirty());
        tracker.as_ref().evaluate(|| b.as_ref().get());
        a.as_ref().set(2);
        assert!(!tracker.is_dirty());
        b.as_ref().set(2);
        assert!(tracker.is_dirty());
    }

    #[test]
    fn a_property_dropped_while_its_reader_is_evaluated() {
        let kept = properties(3);
        let tracker = Box::pin(<PropertyTracker>::default());
        tracker.as_ref().evaluate(|| {
            let gone = properties(6);
            read(&gone);
            read(&kept);
            read(&gone);
        });
        assert_notified_by(&tracker, &kept, 3);
    }

    #[test]
    fn nested_evaluations_have_nodes_of_their_own() {
        let all = properties(30);
        let outer = Box::pin(<PropertyTracker>::default());
        let inner = Box::pin(<PropertyTracker>::default());
        for (o, i) in [(20, 2), (3, 25), (3, 25), (1, 1)] {
            outer.as_ref().evaluate_as_dependency_root(|| {
                read(&all[..o / 2]);
                inner.as_ref().evaluate_as_dependency_root(|| read(&all[..i]));
                read(&all[o / 2..o]);
            });
            assert_eq!((nodes(&outer).len(), nodes(&inner).len()), (o, i));
        }
        all[0].as_ref().set(1);
        assert!(outer.is_dirty() && inner.is_dirty());
    }

    #[test]
    fn a_tracker_evaluated_within_its_own_evaluation() {
        let all = properties(12);
        let tracker = Box::pin(<PropertyTracker>::default());
        tracker.as_ref().evaluate_as_dependency_root(|| {
            read(&all[..10]);
            tracker.as_ref().evaluate_as_dependency_root(|| read(&all[10..11]));
            read(&all[11..]);
        });
        // The reads before the inner evaluation don't count, as they were replaced.
        assert_eq!(nodes(&tracker).len(), 2);
        all[0].as_ref().set(1);
        assert!(!tracker.is_dirty());
        all[10].as_ref().set(1);
        assert!(tracker.is_dirty());
    }

    #[test]
    fn an_evaluation_that_panics_leaves_valid_lists() {
        let all = properties(20);
        let outer = Box::pin(<PropertyTracker>::default());
        let inner = Box::pin(<PropertyTracker>::default());
        inner.as_ref().evaluate(|| read(&all[..3]));
        outer.as_ref().evaluate_as_dependency_root(|| {
            read(&all[..2]);
            let result = catch_unwind(AssertUnwindSafe(|| {
                inner.as_ref().evaluate_as_dependency_root(|| {
                    read(&all[..15]);
                    std::panic::resume_unwind(Box::new(()));
                })
            }));
            assert!(result.is_err());
            // These belong to the outer one again.
            read(&all[2..6]);
        });
        assert_eq!(nodes(&inner).len(), 15);
        assert_eq!(nodes(&outer).len(), 6);
        assert!(!super::super::is_currently_tracking());
        assert_notified_by(&outer, &all, 6);
        inner.as_ref().evaluate(|| read(&all[..1]));
        assert_notified_by(&inner, &all, 1);
    }

    #[test]
    fn a_binding_that_panics_can_be_evaluated_again() {
        let source = Rc::pin(Property::new(0));
        let others = properties(4);
        let property = Rc::pin(Property::new(0));
        property.as_ref().set_binding({
            let (source, others) = (source.clone(), others.clone());
            move || {
                read(&others);
                match source.as_ref().get() {
                    0 => std::panic::resume_unwind(Box::new(())),
                    value => value,
                }
            }
        });
        assert!(catch_unwind(AssertUnwindSafe(|| property.as_ref().get())).is_err());
        assert!(!super::super::is_currently_tracking());
        source.as_ref().set(7);
        assert_eq!(property.as_ref().get(), 7);
        others[3].as_ref().set(1);
        assert!(property.is_dirty());
        assert_eq!(property.as_ref().get(), 7);
    }

    #[test]
    fn a_change_tracker_notified_while_it_is_evaluated() {
        let all = properties(12);
        let seen = Rc::new(Cell::new(0));
        let tracker = ChangeTracker::default();
        tracker.init(
            (all.clone(), seen.clone()),
            |(all, _)| {
                let sum = read(all);
                // Changes something it read already, once.
                if all[0].as_ref().get() == 1 {
                    all[1].as_ref().set(10);
                }
                sum + read(&all[..5])
            },
            |(_, seen), value| seen.set(*value),
        );
        all[0].as_ref().set(1);
        ChangeTracker::run_change_handlers();
        assert_eq!(seen.get(), 22);
        all[11].as_ref().set(5);
        ChangeTracker::run_change_handlers();
        assert_eq!(seen.get(), 27);
    }

    #[test]
    fn a_delayed_change_tracker_runs_once() {
        let all = properties(3);
        let evaluations = Rc::new(Cell::new(0));
        let tracker = ChangeTracker::default();
        tracker.init_delayed(
            (all.clone(), evaluations.clone()),
            |(all, evaluations)| {
                evaluations.set(evaluations.get() + 1);
                read(all)
            },
            |_, _| (),
        );
        assert_eq!(evaluations.get(), 0);
        ChangeTracker::run_change_handlers();
        ChangeTracker::run_change_handlers();
        assert_eq!(evaluations.get(), 1);
        all[2].as_ref().set(1);
        ChangeTracker::run_change_handlers();
        assert_eq!(evaluations.get(), 2);
    }
}
