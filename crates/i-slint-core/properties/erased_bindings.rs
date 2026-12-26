// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

//! Install property bindings and callback handlers on a component without
//! monomorphizing the machinery per component type.
//!
//! The generated code of every component would otherwise instantiate its own
//! copy of the binding holder machinery for each property type it uses. The
//! functions here keep the component behind an [`ErasedWeakFn`], which pairs a
//! type-erased weak reference with the binding function so that everything past
//! the `#[inline]` shims is monomorphized per property type only, not per
//! component. The erasure and its safety live in the `vtable` crate; this module
//! is entirely safe.
//!
//! The functions behind the shims are not inlined, as the generated code of a
//! component calls them once per binding.
//!
//! The binding functions all take an extra `&Arg` (`&()` for those without a
//! meaningful argument), so that erasing them never changes the function's arity.

use super::Property;
use crate::callbacks::Callback;
use core::pin::Pin;
use vtable::{ErasedFn, VRcMapped, VTableMetaDropInPlace, VWeakMapped};

/// Sets the binding of `property` to evaluate `binding` on the component
/// `self_weak`, or to produce the default value once the component is gone.
#[inline]
pub fn set_property_binding_erased<
    T: Clone + Default + 'static,
    VT: VTableMetaDropInPlace + 'static,
    X,
>(
    property: Pin<&Property<T>>,
    self_weak: &VWeakMapped<VT, X>,
    binding: fn(Pin<&X>, &()) -> T,
) {
    set_property_binding_impl(property, VWeakMapped::erased_fn(self_weak, binding))
}

#[inline(never)]
fn set_property_binding_impl<T: Clone + Default + 'static, VT: VTableMetaDropInPlace + 'static>(
    property: Pin<&Property<T>>,
    binding: ErasedFn<VT, T>,
) {
    let binding = binding.downgrade();
    property.set_binding(move || binding.upgrade_and_call(&()).unwrap_or_default())
}

/// Like [`set_property_binding_erased`], for an animated binding.
/// The component must outlive the binding.
#[inline]
pub fn set_animated_property_binding_erased<
    T: Clone + super::InterpolatedPropertyValue + 'static,
    VT: VTableMetaDropInPlace + 'static,
    X,
>(
    property: Pin<&Property<T>>,
    self_weak: &VWeakMapped<VT, X>,
    binding: fn(Pin<&X>, &()) -> T,
    compute_animation_details: fn(
        Pin<&X>,
        &(),
    ) -> (
        crate::items::PropertyAnimation,
        Option<crate::animations::Instant>,
    ),
) {
    set_animated_property_binding_impl(
        property,
        VWeakMapped::erased_fn(self_weak, binding),
        VWeakMapped::erased_fn(self_weak, compute_animation_details),
    )
}

#[inline(never)]
fn set_animated_property_binding_impl<
    T: Clone + super::InterpolatedPropertyValue + 'static,
    VT: VTableMetaDropInPlace + 'static,
>(
    property: Pin<&Property<T>>,
    binding: ErasedFn<VT, T>,
    compute_animation_details: ErasedFn<
        VT,
        (crate::items::PropertyAnimation, Option<crate::animations::Instant>),
    >,
) {
    let binding = binding.downgrade();
    let compute_animation_details = compute_animation_details.downgrade();
    property.set_animated_binding(
        move || binding.upgrade_and_call(&()).expect("binding evaluated on dropped component"),
        move || {
            compute_animation_details
                .upgrade_and_call(&())
                .expect("binding evaluated on dropped component")
        },
    )
}

/// Like [`set_property_binding_erased`], for a state binding.
/// The component must outlive the binding.
#[inline]
pub fn set_property_state_binding_erased<VT: VTableMetaDropInPlace + 'static, X>(
    property: Pin<&Property<super::StateInfo>>,
    self_weak: &VWeakMapped<VT, X>,
    binding: fn(Pin<&X>, &()) -> i32,
) {
    set_property_state_binding_impl(property, VWeakMapped::erased_fn(self_weak, binding))
}

#[inline(never)]
fn set_property_state_binding_impl<VT: VTableMetaDropInPlace + 'static>(
    property: Pin<&Property<super::StateInfo>>,
    binding: ErasedFn<VT, i32>,
) {
    let binding = binding.downgrade();
    super::set_state_binding(property, move || {
        binding.upgrade_and_call(&()).expect("binding evaluated on dropped component")
    })
}

/// Initialize `change_tracker` to evaluate `eval` on the component `self_rc`
/// and call `notify` when the result changes. The component must outlive the
/// change tracker.
#[inline]
pub fn change_tracker_init_erased<
    T: Default + PartialEq + 'static,
    VT: VTableMetaDropInPlace + 'static,
    X,
>(
    change_tracker: &super::ChangeTracker,
    self_rc: &VRcMapped<VT, X>,
    eval: fn(Pin<&X>, &()) -> T,
    notify: fn(Pin<&X>, &T),
) {
    change_tracker_init_impl(
        change_tracker,
        VRcMapped::erased_fn(self_rc, eval),
        VRcMapped::erased_fn(self_rc, notify),
    )
}

#[inline(never)]
fn change_tracker_init_impl<
    T: Default + PartialEq + 'static,
    VT: VTableMetaDropInPlace + 'static,
>(
    change_tracker: &super::ChangeTracker,
    eval: ErasedFn<VT, T>,
    notify: ErasedFn<VT, (), T>,
) {
    change_tracker.init(
        (eval.downgrade(), notify.downgrade()),
        |(eval, _)| eval.upgrade_and_call(&()).expect("change tracker on dropped component"),
        |(_, notify), value| {
            notify.upgrade_and_call(value).expect("change tracker on dropped component");
        },
    )
}

/// Sets the handler of `callback` to evaluate `handler` on the component
/// `self_rc`. The component must outlive the callback handler.
#[inline]
pub fn set_callback_handler_erased<
    Arg: ?Sized + 'static,
    Ret: Default + 'static,
    VT: VTableMetaDropInPlace + 'static,
    X,
>(
    callback: Pin<&Callback<Arg, Ret>>,
    self_rc: &VRcMapped<VT, X>,
    handler: fn(Pin<&X>, &Arg) -> Ret,
) {
    set_callback_handler_impl(callback, VRcMapped::erased_fn(self_rc, handler))
}

#[inline(never)]
fn set_callback_handler_impl<
    Arg: ?Sized + 'static,
    Ret: Default + 'static,
    VT: VTableMetaDropInPlace + 'static,
>(
    callback: Pin<&Callback<Arg, Ret>>,
    handler: ErasedFn<VT, Ret, Arg>,
) {
    let handler = handler.downgrade();
    callback.set_handler(move |arg| {
        handler.upgrade_and_call(arg).expect("callback invoked on a dropped component")
    })
}
