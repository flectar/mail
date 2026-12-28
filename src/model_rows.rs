//! Bringing a list's rows up to date without starting the list over.

use slint::{Model, VecModel};
use std::collections::HashSet;

/// Reconcile a retained Slint model by stable row id.
///
/// Keeping the same `VecModel` lets `ListView` retain its virtualization and
/// scroll anchor. The common pagination path is one batched tail insertion;
/// live updates near the top use granular insert/remove notifications so the
/// row currently under the pointer does not move on screen.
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
    let mut current_keys = model.iter().map(|row| key(&row)).collect::<Vec<_>>();
    // Unrelated result sets should reset in one notification. Related sets
    // (new mail inserted, a thread removed, or rows reordered) are edited by
    // id so Slint can keep the visible delegate anchored.
    let current_ids = current_keys.iter().collect::<HashSet<_>>();
    let overlap = rows
        .iter()
        .filter(|row| current_ids.contains(&key(row)))
        .count();
    if overlap.saturating_mul(2) < current_keys.len().min(rows.len()) {
        model.set_vec(rows);
        return;
    }

    let mut index = 0;
    while index < rows.len() {
        if index >= current_keys.len() {
            model.extend(rows[index..].iter().cloned());
            break;
        }
        if current_keys[index] == key(&rows[index]) {
            let old = model.row_data(index).expect("index is within row_count");
            if !same(&old, &rows[index]) {
                model.set_row_data(index, rows[index].clone());
            }
            index += 1;
            continue;
        }
        if let Some(relative) = current_keys[index + 1..]
            .iter()
            .position(|old_key| *old_key == key(&rows[index]))
        {
            let found = index + 1 + relative;
            for _ in index..found {
                current_keys.remove(index);
                model.remove(index);
            }
        } else {
            current_keys.insert(index, key(&rows[index]));
            model.insert(index, rows[index].clone());
        }
    }
    while current_keys.len() > rows.len() {
        current_keys.pop();
        model.remove(current_keys.len());
    }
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
