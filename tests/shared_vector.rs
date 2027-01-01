//! Slint's `SharedVector`, which holds the pixels of every picture, writes its
//! elements before it counts them
//! (`patches/slint-core/0047-fill-pixel-buffers-at-once.patch`). It has to hold
//! the same as a `Vec` for every length and kind of element, and to drop each
//! element once when making one panics.

use i_slint_core::SharedVector;
use std::cell::Cell;
use std::fmt::Debug;
use std::iter::repeat_n;
use std::panic::{AssertUnwindSafe, catch_unwind};

fn same_as_a_vec<T: Clone + PartialEq + Debug>(element: impl Fn(u8) -> T) {
    for length in 0..=40_u8 {
        let expected: Vec<T> = (0..length).map(&element).collect();
        let vector = SharedVector::from(expected.as_slice());
        assert_eq!(vector.as_slice(), expected);
        assert_eq!(
            expected
                .iter()
                .cloned()
                .collect::<SharedVector<T>>()
                .as_slice(),
            expected
        );
        // An iterator that can't tell how many there are.
        let unknown: SharedVector<T> = expected.iter().filter(|_| true).cloned().collect();
        assert_eq!(unknown.as_slice(), expected);
        assert_eq!(
            repeat_n(element(7), length.into())
                .collect::<SharedVector<T>>()
                .as_slice(),
            vec![element(7); length.into()]
        );

        // A shared vector is copied before it changes, one of its own grows.
        for shared in [true, false] {
            for new_length in [0, 1, 7, 40, 41] {
                let mut resized = SharedVector::from(expected.as_slice());
                let other = shared.then(|| resized.clone());
                resized.resize(new_length, element(9));
                let mut expected_resized = expected.clone();
                expected_resized.resize(new_length, element(9));
                assert_eq!(resized.as_slice(), expected_resized);
                assert!(other.is_none_or(|other| other.as_slice() == expected));
            }
        }
        let mut changed = vector.clone();
        assert_eq!(changed.make_mut_slice(), expected);
        assert!(length == 0 || changed.as_slice().as_ptr() != vector.as_slice().as_ptr());
        changed.push(element(3));
        assert_eq!(changed.len(), expected.len() + 1);
        assert_eq!(changed.as_slice()[..expected.len()], expected);
    }
}

#[test]
fn elements_of_every_size() {
    same_as_a_vec(|n| n);
    same_as_a_vec(|n| [n, n + 1, n + 2]);
    same_as_a_vec(|n| u32::from(n) * 0x0101_0101);
    same_as_a_vec(|n| [n, 1, 2, 3]);
    same_as_a_vec(|n| u64::from(n) << 40);
    same_as_a_vec(|_| ());
    same_as_a_vec(|n| n.to_string());
}

/// Says it has `hint` elements, whatever it has. Once it ended it goes on, as
/// an iterator may.
struct Claims {
    hint: usize,
    left: u32,
}

impl Iterator for Claims {
    type Item = u32;

    fn next(&mut self) -> Option<u32> {
        if self.left == 0 {
            self.left = 5;
            return None;
        }
        self.left -= 1;
        Some(self.left)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.hint, None)
    }
}

#[test]
fn an_iterator_that_is_wrong_about_its_length() {
    for left in 0..=20 {
        for hint in 0..=25 {
            let vector: SharedVector<u32> = Claims { hint, left }.collect();
            let expected: Vec<u32> = (0..left).rev().collect();
            assert_eq!(vector.as_slice(), expected, "{left} instead of {hint}");
        }
    }
}

thread_local! {
    static ALIVE: Cell<i32> = const { Cell::new(0) };
    static UNTIL_PANIC: Cell<i32> = const { Cell::new(0) };
}

fn count_down() {
    UNTIL_PANIC.set(UNTIL_PANIC.get() - 1);
    assert!(UNTIL_PANIC.get() != 0, "asked to panic");
}

/// Counted as it is made and dropped.
#[derive(Debug, PartialEq)]
struct Counted<T>(T);

impl<T> Counted<T> {
    fn new(value: T) -> Self {
        ALIVE.set(ALIVE.get() + 1);
        Self(value)
    }
}

impl<T: Clone> Clone for Counted<T> {
    fn clone(&self) -> Self {
        count_down();
        Self::new(self.0.clone())
    }
}

impl<T> Drop for Counted<T> {
    fn drop(&mut self) {
        ALIVE.set(ALIVE.get() - 1);
    }
}

/// Nothing to drop, and its clone may panic all the same.
#[derive(Debug, PartialEq)]
struct Plain(u32);

impl Clone for Plain {
    fn clone(&self) -> Self {
        count_down();
        Self(self.0)
    }
}

fn panics_at_each_element<T: Clone + PartialEq + Debug>(element: impl Fn(u8) -> T) {
    let elements: Vec<T> = (0..6).map(&element).collect();
    let alive = ALIVE.get();
    // 0 is never.
    for at in 0..=8 {
        let fails = |work: &mut dyn FnMut()| {
            UNTIL_PANIC.set(at);
            let failed = catch_unwind(AssertUnwindSafe(work)).is_err();
            UNTIL_PANIC.set(0);
            failed
        };
        let within = |count| (1..=count).contains(&at);

        assert_eq!(
            fails(&mut || {
                assert_eq!(SharedVector::from(elements.as_slice()).as_slice().len(), 6);
            }),
            within(6)
        );
        for known in [true, false] {
            assert_eq!(
                fails(&mut || {
                    let items = (0..6).map(|n| {
                        count_down();
                        element(n)
                    });
                    let vector: SharedVector<T> = if known {
                        items.collect()
                    } else {
                        items.filter(|_| true).collect()
                    };
                    assert_eq!(vector.len(), 6);
                }),
                within(6)
            );
        }
        assert_eq!(ALIVE.get(), alive);

        // What is left of a vector holds only elements that were made.
        let mut grown = SharedVector::<T>::with_capacity(8);
        grown.push(element(0));
        let failed = fails(&mut || grown.resize(8, element(1)));
        assert_eq!(failed, within(7));
        assert!(grown.len() <= 8);
        assert_eq!(grown.as_slice()[0], element(0));
        assert!(grown.as_slice()[1..].iter().all(|made| *made == element(1)));
        drop(grown);

        let shared: SharedVector<T> = (0..6).map(&element).collect();
        let mut changed = shared.clone();
        let failed = fails(&mut || {
            changed.make_mut_slice();
        });
        assert_eq!(failed, within(6));
        assert_eq!(shared.as_slice(), elements);
        assert_eq!(changed.as_slice(), &elements[..changed.len()]);
        drop((shared, changed));
        assert_eq!(ALIVE.get(), alive);
    }
}

#[test]
fn a_panic_while_an_element_is_made() {
    panics_at_each_element(|n| Plain(n.into()));
    panics_at_each_element(|n| Counted::new(n.to_string()));
    panics_at_each_element(|_| Counted::new(()));
    assert_eq!(ALIVE.get(), 0);
}
