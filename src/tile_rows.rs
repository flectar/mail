//! The rows a surface shows its painted tiles in.

use slint::{Model, VecModel};

/// Show `tiles` in `rows`, where `place` tells the top and the height of one.
/// The tiles that stayed as they were keep their rows, so only the others are
/// drawn again, which take the rows of tiles that are gone. Rows left over
/// stay, empty, since a row more or less makes a screen reader go through the
/// whole window again.
pub(crate) fn show_tiles<T: Clone + Default + PartialEq + 'static>(
    rows: &VecModel<T>,
    mut tiles: Vec<T>,
    place: impl Fn(&T) -> (f32, f32),
) {
    let mut free = Vec::new();
    for (index, row) in rows.iter().enumerate() {
        let (top, height) = place(&row);
        let same = |tile: &T| height > 0.0 && place(tile).0 == top;
        match tiles.iter().position(same).map(|at| tiles.swap_remove(at)) {
            Some(tile) if tile != row => rows.set_row_data(index, tile),
            Some(_) => {}
            None => free.push((index, row)),
        }
    }
    for (index, row) in free {
        let tile = tiles.pop().unwrap_or_default();
        if tile != row {
            rows.set_row_data(index, tile);
        }
    }
    if !tiles.is_empty() {
        rows.extend(tiles);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Debug, Default, PartialEq)]
    struct Tile {
        top: f32,
        height: f32,
        pixels: i32,
    }

    #[test]
    fn a_scroll_reuses_the_rows_of_the_tiles_it_leaves() {
        let mut tiles: Vec<_> = (0..9)
            .map(|index| Tile {
                top: index as f32 * 256.0,
                height: 256.0,
                pixels: index,
            })
            .collect();
        let rows = VecModel::default();
        let show = |tiles: &[Tile]| {
            show_tiles(&rows, tiles.to_vec(), |tile| (tile.top, tile.height));
            let rows: Vec<Tile> = rows.iter().collect();
            let shown = rows.iter().filter(|row| row.height > 0.0);
            assert_eq!(shown.count(), tiles.len());
            assert!(tiles.iter().all(|tile| rows.contains(tile)));
            rows
        };
        let top = show(&tiles[..6]);
        let scrolled = show(&tiles[2..8]);
        assert_eq!(scrolled[2..], top[2..], "tiles still shown stay in place");
        assert_eq!(scrolled.len(), 6);
        // One painted again stays in place as well.
        tiles[4].pixels = 40;
        let mut painted = scrolled;
        painted[4].pixels = 40;
        assert_eq!(show(&tiles[2..8]), painted);
        // Fewer tiles leave empty rows, and the first tile isn't taken for one.
        assert_eq!(show(&tiles[7..]).len(), 6);
        assert_eq!(show(&[]).len(), 6);
        assert_eq!(show(&tiles[..3]).len(), 6);
        assert_eq!(show(&tiles).len(), 9);
    }
}
