// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

//! Bindings of a component that are created when their property is first read.
//!
//! A component has a binding for every property that isn't constant, and many of them are never
//! read, for example those of what is hidden. So [`defer_bindings`] only marks the properties, and
//! the mark tells which binding of the component it is. The first read lets the component create
//! that one, through its [`BindingCreator`].
//!
//! A mark is the handle of the property without a pointer in it:
//!
//! | bits  |                                                                       |
//! |-------|-----------------------------------------------------------------------|
//! | 0..3  | the flags of the handle, [`BINDING_DEFERRED`] is set                  |
//! | 3..32 | the number of the binding, see [`CreateBindings::create_binding`]     |
//! | 32..  | the distance from the start of the component to the property in bytes |
//!
//! Where pointers have 32 bits there is no room for that, and each binding is created at once.

use super::{BINDING_DEFERRED, Property, PropertyHandle, evaluate_no_tracking};
use const_field_offset::{AllowPin, FieldOffset};
use core::cell::Cell;
use core::pin::Pin;

const NUMBER_SHIFT: u32 = 3;
const DISTANCE_SHIFT: u32 = 32;
const MAX_NUMBER: u32 = (1 << (DISTANCE_SHIFT - NUMBER_SHIFT)) - 1;

/// The first field of a component with deferred bindings, through which they are created without
/// knowing the type of the component.
#[derive(Default)]
pub struct BindingCreator(Cell<Option<CreateBinding>>);

/// Creates a binding of the component, which the first argument points to.
type CreateBinding = unsafe fn(*const (), u32);

/// A component that creates its bindings when they are needed, see [`defer_bindings`]
pub trait CreateBindings: Sized {
    /// The first field of the component
    const CREATOR: FieldOffset<Self, BindingCreator, AllowPin>;

    /// Sets the binding with this number to its property.
    ///
    /// It can be called at any time after [`defer_bindings`] got the number, also while the
    /// component is dropped.
    fn create_binding(self: Pin<&Self>, number: u32);
}

/// The position of a [`Property`] of any type within a `T`, see [`defer_bindings`]
#[repr(transparent)]
pub struct DeferredProperty<T> {
    /// In half the size of a pointer, as a program has many of them
    offset: u32,
    phantom: core::marker::PhantomData<fn(&T)>,
}

impl<T> DeferredProperty<T> {
    /// The position of the property that `offset` projects `T` to.
    pub const fn new<U>(offset: FieldOffset<T, Property<U>, AllowPin>) -> Self {
        let offset = offset.get_byte_offset();
        assert!(offset as u64 <= u32::MAX as u64);
        Self { offset: offset as u32, phantom: core::marker::PhantomData }
    }
}

/// Gives each of the `properties` of `component` a binding, as [`Property::set_binding`] does.
/// The first one gets the binding with the number `first`, and so on.
///
/// The bindings are created when they are needed. That is now if the property has a binding
/// already that has a say in it, like a two-way binding.
#[inline]
pub fn defer_bindings<T: CreateBindings>(
    component: Pin<&T>,
    first: u32,
    properties: &'static [DeferredProperty<T>],
) {
    /// Safety: `component` points to a pinned `T`
    unsafe fn create<T: CreateBindings>(component: *const (), number: u32) {
        T::create_binding(unsafe { Pin::new_unchecked(&*component.cast::<T>()) }, number)
    }
    const { assert!(T::CREATOR.get_byte_offset() == 0) };
    // Safety: the component starts with a `BindingCreator`, and is pinned.
    // `DeferredProperty` is a `repr(transparent)` `u32`, `DeferredProperty::new` only takes the
    // offset of a `Property` within `T`, and a `Property` starts with its handle since it is
    // `repr(C)`.
    unsafe {
        defer_bindings_erased(
            core::ptr::from_ref(component.get_ref()).cast(),
            create::<T>,
            first,
            core::slice::from_raw_parts(properties.as_ptr().cast(), properties.len()),
        )
    }
}

/// Safety: `component` points to a pinned object that `create` takes, that starts with a
/// `BindingCreator`, and that has a `PropertyHandle` at each of the `offsets`.
#[inline(never)]
unsafe fn defer_bindings_erased(
    component: *const (),
    create: CreateBinding,
    first: u32,
    offsets: &[u32],
) {
    unsafe { &*component.cast::<BindingCreator>() }.0.set(Some(create));
    // `create_deferred_binding` gets back to it from the address of a property.
    let _ = component.expose_provenance();
    for (number, offset) in (first..).zip(offsets) {
        let handle = unsafe { &*component.byte_add(*offset as usize).cast::<PropertyHandle>() };
        if !handle.defer_binding(number, *offset) {
            unsafe { create(component, number) }
        }
    }
}

impl PropertyHandle {
    /// Marks the property, or returns false if its binding has to be created now.
    fn defer_binding(&self, number: u32, distance: u32) -> bool {
        let handle = self.handle.get();
        // A binding that isn't created yet, of a component within this one, is replaced.
        let free = handle.is_null() || Self::is_deferred(handle);
        if BINDING_DEFERRED == 0 || !free || self.lock_flag() || number > MAX_NUMBER {
            return false;
        }
        let mark = (distance as u64) << DISTANCE_SHIFT
            | (number as u64) << NUMBER_SHIFT
            | BINDING_DEFERRED as u64;
        self.handle.set(core::ptr::without_provenance_mut(mark as usize));
        true
    }

    /// Creates the binding if that is still to be done.
    #[inline]
    pub(super) fn create_deferred_binding(&self) {
        if Self::is_deferred(self.handle.get()) {
            self.create_deferred_binding_now()
        }
    }

    #[inline(never)]
    fn create_deferred_binding_now(&self) {
        self.assert_not_locked();
        let mark = self.handle.get().addr() as u64;
        let number = mark as u32 >> NUMBER_SHIFT;
        let distance = (mark >> DISTANCE_SHIFT) as usize;
        // The new binding finds a property without one.
        self.handle.set(core::ptr::null_mut());
        let component = core::ptr::from_ref(self).addr() - distance;
        // The reference to this property may not be used for what is around it, so this takes the
        // pointer to the whole component that `defer_bindings_erased` exposed.
        let component = core::ptr::with_exposed_provenance::<()>(component);
        // Safety: the property is `distance` bytes behind the start of a component that starts
        // with a `BindingCreator`. Both are pinned and there as long as the property is.
        let create = unsafe { &*component.cast::<BindingCreator>() }.0.get();
        // What reads the property doesn't depend on what is read to create an animated binding.
        evaluate_no_tracking(|| {
            if let Some(create) = create {
                // Safety: `defer_bindings` set the function that takes this component
                unsafe { create(component, number) }
            }
        });
        debug_assert!(Self::is_pointer_to_binding(self.handle.get()), "no binding {number}");
    }
}

#[cfg(test)]
#[allow(improper_ctypes_definitions)]
mod tests {
    use super::super::{
        ChangeTracker, ErasedPropertyOffset, PropertyTracker, StateInfo,
        set_animated_property_binding_erased, set_constant_properties, set_property_binding_erased,
        set_property_state_binding_erased,
    };
    use super::*;
    use crate::animations::CURRENT_ANIMATION_DRIVER;
    use crate::items::PropertyAnimation;
    use const_field_offset::FieldOffsets;
    use core::cell::OnceCell;
    use std::boxed::Box;
    use std::rc::Rc;
    use std::vec::Vec;
    use vtable::{Layout, VRc, VRcMapped, VRef, VRefMut, VWeakMapped};

    #[vtable::vtable]
    #[repr(C)]
    struct ComponentVTable {
        name: fn(VRef<ComponentVTable>) -> u32,
        drop_in_place: fn(VRefMut<ComponentVTable>) -> Layout,
        dealloc: fn(&ComponentVTable, ptr: *mut u8, layout: Layout),
    }

    /// What the generated code makes of a component, with another one in it
    #[derive(FieldOffsets, Default)]
    #[const_field_offset(const_field_offset)]
    #[repr(C)]
    #[pin]
    struct Window {
        creator: BindingCreator,
        // Dropped before the properties
        drops: DropReader,
        created: Cell<Vec<u32>>,
        source: Property<i32>,
        double: Property<i32>,
        button: Button,
        animated: Property<i32>,
        state: Property<StateInfo>,
        self_weak: OnceCell<VWeakMapped<ComponentVTable, Window>>,
    }

    #[derive(FieldOffsets, Default)]
    #[const_field_offset(const_field_offset)]
    #[repr(C)]
    #[pin]
    struct Button {
        creator: BindingCreator,
        width: Property<i32>,
        height: Property<i32>,
        text: Property<crate::SharedString>,
        self_weak: OnceCell<VWeakMapped<ComponentVTable, Button>>,
    }

    /// Runs a function when the component is dropped
    #[derive(Default)]
    struct DropReader(OnceCell<Box<dyn Fn()>>);
    impl Drop for DropReader {
        fn drop(&mut self) {
            if let Some(f) = self.0.get() {
                f()
            }
        }
    }

    impl Component for Window {
        fn name(&self) -> u32 {
            1
        }
    }
    ComponentVTable_static!(static WINDOW_VT for Window);

    macro_rules! property {
        ($self:expr, $ty:ident . $name:ident) => {
            $ty::FIELD_OFFSETS.$name().apply_pin($self)
        };
    }

    fn window_animation(
        _: Pin<&Window>,
        _: &(),
    ) -> (PropertyAnimation, Option<crate::animations::Instant>) {
        (PropertyAnimation { duration: 1000, iteration_count: 1., ..Default::default() }, None)
    }

    impl CreateBindings for Window {
        const CREATOR: FieldOffset<Self, BindingCreator, AllowPin> = Self::FIELD_OFFSETS.creator();
        fn create_binding(self: Pin<&Self>, number: u32) {
            let weak = self.self_weak.get().unwrap();
            let mut created = self.created.take();
            created.push(number);
            self.created.set(created);
            match number {
                0 => set_property_binding_erased(property!(self, Window.double), weak, |w, _| {
                    property!(w, Window.source).get() * 2
                }),
                1 => {
                    let button = Window::FIELD_OFFSETS.button().apply_pin(self);
                    set_property_binding_erased(property!(button, Button.width), weak, |w, _| {
                        property!(w, Window.source).get() + 100
                    })
                }
                2 => set_animated_property_binding_erased(
                    property!(self, Window.animated),
                    weak,
                    |w, _| property!(w, Window.source).get(),
                    window_animation,
                ),
                3 => set_property_state_binding_erased(
                    property!(self, Window.state),
                    weak,
                    |w, _| (property!(w, Window.source).get() > 0) as i32,
                ),
                _ => unreachable!(),
            }
        }
    }

    impl CreateBindings for Button {
        const CREATOR: FieldOffset<Self, BindingCreator, AllowPin> = Self::FIELD_OFFSETS.creator();
        fn create_binding(self: Pin<&Self>, number: u32) {
            let weak = self.self_weak.get().unwrap();
            match number {
                0 => set_property_binding_erased(property!(self, Button.width), weak, |_, _| 10),
                1 => set_property_binding_erased(property!(self, Button.height), weak, |b, _| {
                    property!(b, Button.width).get() / 2
                }),
                2 => set_property_binding_erased(property!(self, Button.text), weak, |b, _| {
                    crate::format!("{} wide", property!(b, Button.width).get())
                }),
                _ => unreachable!(),
            }
        }
    }

    const BUTTON: [DeferredProperty<Button>; 3] = [
        DeferredProperty::new(Button::FIELD_OFFSETS.width()),
        DeferredProperty::new(Button::FIELD_OFFSETS.height()),
        DeferredProperty::new(Button::FIELD_OFFSETS.text()),
    ];
    const WINDOW: [DeferredProperty<Window>; 4] = [
        DeferredProperty::new(Window::FIELD_OFFSETS.double()),
        DeferredProperty::new(const_field_offset::compose_field_offsets(
            Window::FIELD_OFFSETS.button(),
            Button::FIELD_OFFSETS.width(),
        )),
        DeferredProperty::new(Window::FIELD_OFFSETS.animated()),
        DeferredProperty::new(Window::FIELD_OFFSETS.state()),
    ];

    type WindowRc = VRcMapped<ComponentVTable, Window>;

    /// The window, whose own bindings aren't set yet
    fn without_window_bindings() -> WindowRc {
        let window = VRc::map(VRc::new(Window::default()), |w| w);
        let _ = window.self_weak.set(VRcMapped::downgrade(&window));
        let button =
            VRcMapped::map(window.clone(), |w| Window::FIELD_OFFSETS.button().apply_pin(w));
        let _ = button.self_weak.set(VRcMapped::downgrade(&button));
        defer_bindings(button.as_pin_ref(), 0, &BUTTON);
        window
    }

    fn window() -> WindowRc {
        let window = without_window_bindings();
        defer_bindings(window.as_pin_ref(), 0, &WINDOW[..1]);
        defer_bindings(window.as_pin_ref(), 1, &WINDOW[1..]);
        window
    }

    fn button(window: &WindowRc) -> Pin<&Button> {
        Window::FIELD_OFFSETS.button().apply_pin(window.as_pin_ref())
    }

    fn created(window: &WindowRc) -> Vec<u32> {
        let created = window.created.take();
        window.created.set(created.clone());
        created
    }

    fn is_deferred<T>(property: &Property<T>) -> bool {
        PropertyHandle::is_deferred(property.handle.handle.get())
    }

    /// Where a pointer is too small every binding is there at once.
    const DEFERS: bool = BINDING_DEFERRED != 0;

    #[test]
    fn a_binding_is_created_by_the_first_read() {
        let window = window();
        let w = window.as_pin_ref();
        if DEFERS {
            assert_eq!(created(&window), []);
            assert!(is_deferred(&w.double));
        }
        assert!(w.double.has_binding() && w.double.is_dirty() && !w.double.is_constant());
        // Setting what it reads doesn't need it.
        w.source.set(4);
        assert_eq!(property!(w, Window.double).get(), 8);
        if DEFERS {
            assert_eq!(created(&window), [0]);
        }
        assert!(w.double.has_binding() && !w.double.is_dirty() && !is_deferred(&w.double));
        w.source.set(5);
        assert!(w.double.is_dirty());
        assert_eq!(property!(w, Window.double).get(), 10);
        assert_eq!(created(&window).iter().filter(|n| **n == 0).count(), 1);
    }

    #[test]
    fn the_binding_of_the_outer_component_wins() {
        let window = window();
        let b = button(&window);
        window.source.set(1);
        assert_eq!(property!(b, Button.text).get(), "101 wide");
        assert_eq!(property!(b, Button.height).get(), 50);
        window.source.set(3);
        assert_eq!(property!(b, Button.text).get(), "103 wide");
    }

    #[test]
    fn a_property_read_before_its_binding_is_set() {
        let window = without_window_bindings();
        let w = window.as_pin_ref();
        window.source.set(1);
        let tracker = Box::pin(<PropertyTracker>::default());
        tracker.as_ref().evaluate(|| property!(w, Window.double).get());
        assert!(!tracker.is_dirty());
        defer_bindings(w, 0, &WINDOW);
        // There is something to notify, so the binding is there at once.
        assert!(tracker.is_dirty());
        assert!(!is_deferred(&w.double));
        assert_eq!(tracker.as_ref().evaluate(|| property!(w, Window.double).get()), 2);
        window.source.set(2);
        assert!(tracker.is_dirty());
    }

    #[test]
    fn a_reader_depends_on_a_binding_created_for_it() {
        let window = window();
        let w = window.as_pin_ref();
        let tracker = Box::pin(<PropertyTracker>::default());
        let read = || property!(w, Window.double).get() + property!(w, Window.animated).get();
        window.source.set(1);
        assert_eq!(tracker.as_ref().evaluate(read), 3);
        assert!(!tracker.is_dirty());
        // The animated binding looked at the clock when it was created. That isn't what the
        // tracker reads.
        CURRENT_ANIMATION_DRIVER.with(|driver| {
            driver.update_animations(
                crate::animations::current_tick() + core::time::Duration::from_millis(16),
            )
        });
        assert!(!tracker.is_dirty());
        window.source.set(2);
        assert!(tracker.is_dirty());
    }

    #[test]
    fn registering_without_a_read() {
        let window = window();
        let w = window.as_pin_ref();
        let tracker = Box::pin(<PropertyTracker>::default());
        tracker.as_ref().evaluate(|| property!(w, Window.double).register_as_dependency());
        assert!(!is_deferred(&w.double));
        w.double.set(3);
        assert!(tracker.is_dirty());
    }

    #[test]
    fn animated_and_state_bindings() {
        let window = window();
        let w = window.as_pin_ref();
        window.source.set(100);
        // The first value is there at once, a later one is animated.
        assert_eq!(property!(w, Window.animated).get(), 100);
        let start = crate::animations::current_tick();
        window.source.set(200);
        assert_eq!(property!(w, Window.animated).get(), 100);
        let after = |ms| {
            CURRENT_ANIMATION_DRIVER.with(|driver| {
                driver.update_animations(start + core::time::Duration::from_millis(ms))
            });
            property!(w, Window.animated).get()
        };
        assert_eq!(after(500), 150);
        assert_eq!(after(1000), 200);

        let state = property!(w, Window.state).get();
        assert_eq!((state.current_state, state.previous_state), (1, 0));
        window.source.set(0);
        let state = property!(w, Window.state).get();
        assert_eq!((state.current_state, state.previous_state), (0, 1));
    }

    #[test]
    fn setting_a_value_takes_the_binding_away() {
        let window = window();
        let w = window.as_pin_ref();
        w.double.set(3);
        w.source.set(1);
        assert!(!w.double.has_binding() && !w.double.is_dirty());
        assert_eq!(property!(w, Window.double).get(), 3);
        // Also with the value it has already
        button(&window).height.set(0);
        assert!(!button(&window).height.has_binding());
        w.animated.set(0);
        w.double.set_binding(|| 7);
        assert_eq!(property!(w, Window.double).get(), 7);
        if DEFERS {
            assert_eq!(created(&window), []);
        }
    }

    #[test]
    fn an_animated_value_starts_at_the_binding() {
        let window = window();
        let w = window.as_pin_ref();
        window.source.set(50);
        let start = crate::animations::current_tick();
        property!(w, Window.double).set_animated_value(200, window_animation(w, &()).0);
        CURRENT_ANIMATION_DRIVER.with(|driver| {
            driver.update_animations(start + core::time::Duration::from_millis(500))
        });
        assert_eq!(property!(w, Window.double).get(), 150);
    }

    #[test]
    fn marking_dirty_changes_nothing() {
        let window = window();
        window.double.mark_dirty();
        assert_eq!(is_deferred(&window.double), DEFERS);
        assert_eq!(window.double.get_internal(), 0);
        assert_eq!(is_deferred(&window.double), DEFERS);
    }

    #[test]
    fn constant_properties() {
        const CONSTANT: [ErasedPropertyOffset<Window>; 1] =
            [ErasedPropertyOffset::new(Window::FIELD_OFFSETS.double())];
        let window = window();
        let w = window.as_pin_ref();
        w.source.set(6);
        set_constant_properties(w, &CONSTANT);
        assert!(w.double.is_constant());
        let tracker = Box::pin(<PropertyTracker>::default());
        assert_eq!(tracker.as_ref().evaluate(|| property!(w, Window.double).get()), 12);
        assert!(w.double.is_constant());
    }

    #[test]
    fn a_two_way_binding_takes_over_the_binding() {
        // To the binding of the other property, whichever side it is on
        let window = window();
        let w = window.as_pin_ref();
        window.source.set(1);
        let other = Rc::pin(Property::new(0));
        Property::link_two_way(other.as_ref(), property!(w, Window.double));
        assert_eq!(other.as_ref().get(), 2);
        window.source.set(2);
        assert_eq!(other.as_ref().get(), 4);
        other.as_ref().set(9);
        assert_eq!(property!(w, Window.double).get(), 9);

        // The one on the left loses its own.
        let other = Rc::pin(Property::new(33));
        let b = button(&window);
        Property::link_two_way(property!(b, Button.height), other.as_ref());
        assert_eq!(property!(b, Button.height).get(), 33);
        b.height.set(34);
        assert_eq!(other.as_ref().get(), 34);
    }

    #[test]
    fn a_binding_deferred_after_a_two_way_binding() {
        let window = without_window_bindings();
        let w = window.as_pin_ref();
        let other = Rc::pin(Property::new(0));
        Property::link_two_way(property!(w, Window.double), other.as_ref());
        defer_bindings(w, 0, &WINDOW);
        assert_eq!(created(&window)[0], 0);
        window.source.set(4);
        assert_eq!(other.as_ref().get(), 8);
        assert_eq!(property!(w, Window.double).get(), 8);
    }

    #[test]
    fn two_way_bindings_with_a_map() {
        let window = window();
        let w = window.as_pin_ref();
        window.source.set(2);
        // The value and the binding of the first are kept.
        let text = Rc::pin(Property::new(std::string::String::new()));
        Property::link_two_way_with_map(
            property!(w, Window.double),
            text.as_ref(),
            |n| std::format!("{n}"),
            |n, s| *n = s.parse().unwrap(),
        );
        assert_eq!(text.as_ref().get(), "4");
        window.source.set(3);
        assert_eq!(text.as_ref().get(), "6");
        text.as_ref().set("11".into());
        assert_eq!(property!(w, Window.double).get(), 11);

        // The binding of the second is dropped.
        let number = Rc::pin(Property::new(21));
        let b = button(&window);
        Property::link_two_way_with_map(
            number.as_ref(),
            property!(b, Button.text),
            |n| crate::format!("{n}"),
            |n, s| *n = s.parse().unwrap(),
        );
        assert_eq!(property!(b, Button.text).get(), "21");
    }

    #[test]
    fn a_two_way_binding_with_a_map_that_keeps_the_other_binding() {
        let window = window();
        window.source.set(1);
        let common = Rc::pin(Property::new(0i64));
        Property::link_two_way_with_map_to_common_property(
            common.clone(),
            property!(button(&window), Button.width),
            |n| *n as i32,
            |n, w| *n = *w as i64,
            true,
        );
        assert_eq!(common.as_ref().get(), 101);
        window.source.set(2);
        assert_eq!(common.as_ref().get(), 102);
    }

    #[test]
    fn change_trackers_and_deferred_bindings() {
        let window = window();
        let seen = Rc::new(Cell::new(0));
        let tracker = ChangeTracker::default();
        tracker.init(
            (window.clone(), seen.clone()),
            |(w, _)| property!(w.as_pin_ref(), Window.double).get(),
            |(_, seen), value| seen.set(*value),
        );
        window.source.set(21);
        ChangeTracker::run_change_handlers();
        assert_eq!(seen.get(), 42);
        drop(tracker);
    }

    #[test]
    fn a_component_that_is_gone_gives_the_default_value() {
        let window = window();
        window.source.set(5);
        let weak = VRcMapped::downgrade(&window);
        let object: *const Window = &*window;
        let seen = Rc::new(Cell::new(None));
        let _ = window.drops.0.set(Box::new({
            let seen = seen.clone();
            move || {
                // Safety: the other fields of the component are dropped after this one
                let window = unsafe { Pin::new_unchecked(&*object) };
                assert!(window.self_weak.get().unwrap().upgrade().is_none());
                seen.set(Some(property!(window, Window.double).get()));
            }
        }));
        drop(window);
        assert_eq!(seen.get(), Some(0));
        assert!(weak.upgrade().is_none());
    }
}
