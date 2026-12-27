//! Bringing a list's rows up to date without starting the list over.

use slint::{Model, VecModel};
use std::collections::HashMap;

/// Reconcile a retained Slint model by stable row id.
///
/// Keeping the same `VecModel` lets `ListView` retain its virtualization and
/// scroll anchor. The common pagination path is one batched tail insertion;
/// live updates near the top use granular insert/remove notifications so the
/// row currently under the pointer does not move on screen. A row that moves
/// goes and comes back alone, whichever way it goes.
pub(super) fn reconcile_model_rows<T>(model: &VecModel<T>, rows: Vec<T>, key: impl Fn(&T) -> i32)
where
    T: Clone + PartialEq + 'static,
{
    reconcile_model_rows_by(model, rows, key, PartialEq::eq);
}

pub(super) fn reconcile_model_rows_by<T: Clone + 'static, K: Eq + std::hash::Hash>(
    model: &VecModel<T>,
    rows: Vec<T>,
    key: impl Fn(&T) -> K,
    same: impl Fn(&T, &T) -> bool,
) {
    let current_len = model.row_count();

    if rows.is_empty() {
        if current_len != 0 {
            model.clear();
        }
        return;
    }
    if current_len == 0 {
        model.extend(rows);
        return;
    }

    // Most refreshes keep the same row IDs. Inspect one old row at a time so
    // their strings/images are not all cloned into a second retained vector.
    let common_len = current_len.min(rows.len());
    let mut changed = Vec::new();
    let mut shared_prefix = 0;
    for (index, row) in rows.iter().take(common_len).enumerate() {
        let old = model.row_data(index).expect("index is within row_count");
        if key(&old) != key(row) {
            break;
        }
        if !same(&old, row) {
            changed.push(index);
        }
        shared_prefix += 1;
    }
    if shared_prefix == common_len {
        for index in changed {
            model.set_row_data(index, rows[index].clone());
        }
        if rows.len() > current_len {
            model.extend(rows[current_len..].iter().cloned());
        } else {
            for index in (rows.len()..current_len).rev() {
                model.remove(index);
            }
        }
        return;
    }

    // Only row identities are needed for reordering. Keeping whole rows here
    // would deep-clone every retained string and selected body until refresh
    // completes.
    let places = rows
        .iter()
        .enumerate()
        .map(|(place, row)| (key(row), place))
        .collect::<HashMap<_, _>>();
    let places = model
        .iter()
        .map(|row| places.get(&key(&row)).copied())
        .collect::<Vec<_>>();
    // Unrelated result sets should reset in one notification. Related sets
    // (new mail inserted, a thread removed, or rows reordered) are edited by
    // id so Slint can keep the visible delegate anchored.
    let overlap = places.iter().flatten().count();
    if overlap.saturating_mul(2) < current_len.min(rows.len()) {
        model.set_vec(rows);
        return;
    }

    // A row that moved, as a conversation does when a reply comes, goes and
    // comes back alone. The rows it passes stay, or a scrolled list would lose
    // the row it is at.
    let staying = longest_in_order(&places);
    let mut kept = staying.iter().rev().copied().peekable();
    for index in (0..current_len).rev() {
        if kept.next_if_eq(&index).is_none() {
            model.remove(index);
        }
    }
    let mut kept = staying.iter().filter_map(|&index| places[index]).peekable();
    for (index, row) in rows.iter().enumerate() {
        if kept.next_if_eq(&index).is_some() {
            let old = model.row_data(index).expect("the row stayed");
            if !same(&old, row) {
                model.set_row_data(index, row.clone());
            }
        } else if kept.peek().is_none() {
            model.extend(rows[index..].iter().cloned());
            break;
        } else {
            model.insert(index, row.clone());
        }
    }
}

/// The most rows that can stay where they are, by their index now. `places`
/// has the place each of them is to have, or none for a row that goes, and
/// these are the longest run of them that rises.
pub(super) fn longest_in_order(places: &[Option<usize>]) -> Vec<usize> {
    // The row that ends the best run of each length, and the row before each
    // one in its run.
    let mut ends: Vec<usize> = Vec::new();
    let mut before = vec![None; places.len()];
    for (index, place) in places.iter().enumerate() {
        if place.is_none() {
            continue;
        }
        let length = ends.partition_point(|&end| places[end] < *place);
        before[index] = length.checked_sub(1).map(|shorter| ends[shorter]);
        if length == ends.len() {
            ends.push(index);
        } else {
            ends[length] = index;
        }
    }
    let mut run =
        std::iter::successors(ends.last().copied(), |&index| before[index]).collect::<Vec<_>>();
    run.reverse();
    run
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model_values(model: &VecModel<i32>) -> Vec<i32> {
        model.iter().collect()
    }

    #[test]
    fn retained_list_model_reconciles_pages_and_live_head_changes() {
        let model = VecModel::from(vec![1, 2, 3]);

        reconcile_model_rows(&model, vec![1, 2, 3, 4, 5], |value| *value);
        assert_eq!(model_values(&model), [1, 2, 3, 4, 5]);

        // A new first row and a bounded refresh that drops the old tail are
        // the combination that used to make a scrolled ListView jump.
        reconcile_model_rows(&model, vec![0, 1, 2, 3, 4], |value| *value);
        assert_eq!(model_values(&model), [0, 1, 2, 3, 4]);

        reconcile_model_rows(&model, vec![0, 2, 3, 4], |value| *value);
        assert_eq!(model_values(&model), [0, 2, 3, 4]);
    }

    #[test]
    fn rows_come_out_as_asked_however_they_change() {
        let before = [1, 2, 3, 4, 5, 6];
        for after in [
            vec![5, 1, 2, 3, 4, 6],
            vec![2, 3, 4, 5, 1, 6],
            vec![7, 5, 1, 3, 4, 6, 8, 9],
            vec![6, 5, 4, 3, 2, 1],
            vec![4, 2, 6],
            vec![9, 8, 3, 7],
            vec![1, 2, 3, 6],
        ] {
            let model = VecModel::from(before.to_vec());
            reconcile_model_rows(&model, after.clone(), |value| *value);
            assert_eq!(model_values(&model), after);
        }
        // Rows that appear twice.
        let model = VecModel::from(vec![1, 2, 2, 3]);
        for after in [vec![2, 1, 2, 3], vec![3, 3, 2, 1, 1], vec![1, 2, 3]] {
            reconcile_model_rows(&model, after.clone(), |value| *value);
            assert_eq!(model_values(&model), after);
        }
    }

    #[test]
    fn unchanged_and_reordered_refreshes_do_not_clone_all_retained_rows() {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };

        #[derive(Default)]
        struct CloneCounts {
            live: AtomicUsize,
            peak: AtomicUsize,
        }

        impl CloneCounts {
            fn add(&self) {
                let live = self.live.fetch_add(1, Ordering::Relaxed) + 1;
                self.peak.fetch_max(live, Ordering::Relaxed);
            }
        }

        struct Row {
            id: usize,
            payload: String,
            counts: Arc<CloneCounts>,
        }

        impl Row {
            fn new(id: usize, counts: &Arc<CloneCounts>) -> Self {
                counts.add();
                Self {
                    id,
                    payload: "x".repeat(1024),
                    counts: counts.clone(),
                }
            }
        }

        impl Clone for Row {
            fn clone(&self) -> Self {
                self.counts.add();
                Self {
                    id: self.id,
                    payload: self.payload.clone(),
                    counts: self.counts.clone(),
                }
            }
        }

        impl Drop for Row {
            fn drop(&mut self) {
                self.counts.live.fetch_sub(1, Ordering::Relaxed);
            }
        }

        let counts = Arc::new(CloneCounts::default());
        let model = VecModel::from(
            (0..1_000)
                .map(|id| Row::new(id, &counts))
                .collect::<Vec<_>>(),
        );
        let rows = (0..1_000)
            .map(|id| Row::new(id, &counts))
            .collect::<Vec<_>>();
        let initial_live = counts.live.load(Ordering::Relaxed);
        counts.peak.store(initial_live, Ordering::Relaxed);

        reconcile_model_rows_by(&model, rows, |row| row.id, |a, b| a.payload == b.payload);

        assert_eq!(model.row_count(), 1_000);
        assert!(
            counts.peak.load(Ordering::Relaxed) <= initial_live + 2,
            "refresh should hold only one temporary row clone at a time"
        );

        let mut reordered = (0..1_000)
            .map(|id| Row::new(id, &counts))
            .collect::<Vec<_>>();
        reordered.swap(0, 1);
        let initial_live = counts.live.load(Ordering::Relaxed);
        counts.peak.store(initial_live, Ordering::Relaxed);

        reconcile_model_rows_by(
            &model,
            reordered,
            |row| row.id,
            |a, b| a.payload == b.payload,
        );

        assert_eq!(model.row_count(), 1_000);
        assert_eq!(model.row_data(0).unwrap().id, 1);
        assert_eq!(model.row_data(1).unwrap().id, 0);
        assert!(
            counts.peak.load(Ordering::Relaxed) <= initial_live + 2,
            "reorder should not clone every retained row payload"
        );
    }
}
