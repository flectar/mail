//! Sidebar rows that open while mail from the list is held over them. A drop
//! keeps them open, and a drag that ends without one closes them again, so a
//! drag given up leaves the sidebar as it was, as macOS outlines and
//! Thunderbird's folder pane do after a failed drop.

use std::collections::HashSet;

/// The rows opened during the drag of mail in flight.
#[derive(Debug, Default)]
pub(crate) struct DragOpenedRows {
    /// Mail from the list is being dragged.
    dragging: bool,
    sections: Vec<String>,
    folders: Vec<i64>,
}

impl DragOpenedRows {
    /// Mail from the list is being dragged, so rows it opens may still close.
    pub(crate) fn dragging(&self) -> bool {
        self.dragging
    }

    /// Mail from the list starts being dragged. Rows an earlier drag opened
    /// stay as they are, even if that drag's end never came.
    pub(crate) fn start(&mut self) {
        *self = Self {
            dragging: true,
            ..Self::default()
        };
    }

    /// Opens a section, which the drag in flight closes again if nothing
    /// takes the mail.
    pub(crate) fn open_section(&mut self, collapsed: &mut HashSet<String>, key: &str) {
        if collapsed.remove(key) && self.dragging {
            self.sections.push(key.to_owned());
        }
    }

    /// Opens a folder with folders in it, which the drag in flight closes
    /// again if nothing takes the mail.
    pub(crate) fn open_folder(&mut self, collapsed: &mut HashSet<i64>, folder_id: i64) {
        if collapsed.remove(&folder_id) && self.dragging {
            self.folders.push(folder_id);
        }
    }

    /// The drag ends, with a drop or without one. Without one, the rows it
    /// opened close again; returns whether any did.
    pub(crate) fn finish(
        &mut self,
        dropped: bool,
        collapsed_sections: &mut HashSet<String>,
        collapsed_folders: &mut HashSet<i64>,
    ) -> bool {
        let rows = std::mem::take(self);
        if dropped || (rows.sections.is_empty() && rows.folders.is_empty()) {
            return false;
        }
        collapsed_sections.extend(rows.sections);
        collapsed_folders.extend(rows.folders);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Sidebar {
        rows: DragOpenedRows,
        sections: HashSet<String>,
        folders: HashSet<i64>,
    }

    impl Sidebar {
        /// More and the account are closed, and so is folder 7.
        fn new() -> Self {
            Self {
                rows: DragOpenedRows::default(),
                sections: HashSet::from(["more".to_owned(), "account:1".to_owned()]),
                folders: HashSet::from([7]),
            }
        }

        fn open_section(&mut self, key: &str) {
            self.rows.open_section(&mut self.sections, key);
        }

        fn open_folder(&mut self, folder_id: i64) {
            self.rows.open_folder(&mut self.folders, folder_id);
        }

        fn finish(&mut self, dropped: bool) -> bool {
            self.rows
                .finish(dropped, &mut self.sections, &mut self.folders)
        }

        fn closed(&self) -> (Vec<&str>, Vec<i64>) {
            let mut sections: Vec<_> = self.sections.iter().map(String::as_str).collect();
            sections.sort_unstable();
            let mut folders: Vec<_> = self.folders.iter().copied().collect();
            folders.sort_unstable();
            (sections, folders)
        }
    }

    #[test]
    fn a_drag_without_a_drop_closes_the_rows_it_opened() {
        let mut sidebar = Sidebar::new();
        sidebar.rows.start();
        sidebar.open_section("more");
        sidebar.open_section("account:1");
        sidebar.open_folder(7);
        assert_eq!(sidebar.closed(), (vec![], vec![]));

        assert!(sidebar.finish(false));
        assert_eq!(sidebar.closed(), (vec!["account:1", "more"], vec![7]));
    }

    #[test]
    fn a_drop_keeps_the_rows_open() {
        let mut sidebar = Sidebar::new();
        sidebar.rows.start();
        sidebar.open_section("more");
        sidebar.open_folder(7);

        assert!(!sidebar.finish(true));
        assert_eq!(sidebar.closed(), (vec!["account:1"], vec![]));
    }

    #[test]
    fn rows_opened_outside_a_drag_or_open_before_it_stay_open() {
        let mut sidebar = Sidebar::new();
        sidebar.open_section("more");
        sidebar.rows.start();
        // Already open, so the drag didn't open it.
        sidebar.open_section("more");
        assert!(!sidebar.finish(false));
        assert_eq!(sidebar.closed(), (vec!["account:1"], vec![7]));

        // After the drag ends, the next one never closes what it couldn't.
        sidebar.open_folder(7);
        assert!(!sidebar.finish(false));
        assert_eq!(sidebar.closed(), (vec!["account:1"], vec![]));
    }

    #[test]
    fn a_drag_whose_end_never_came_is_forgotten_by_the_next() {
        let mut sidebar = Sidebar::new();
        sidebar.rows.start();
        sidebar.open_section("more");
        sidebar.rows.start();
        sidebar.open_section("account:1");

        assert!(sidebar.finish(false));
        assert_eq!(sidebar.closed(), (vec!["account:1"], vec![7]));
    }
}
