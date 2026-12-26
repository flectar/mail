//! Mail lists as tables (#1270).
//!
//! A list shows its mail as rows of text, or as a table with columns that can
//! be shown, hidden, moved and resized. Each list keeps its own, and one
//! command gives them all the same. The subject always stays, and takes the
//! room the other columns leave. What only the columns show is read with a
//! page, and only for a list that shows it.

use super::*;

const SUBJECT: &str = "subject";

/// Every column in the order they are offered in, as the window names it, and
/// the width it starts with. The subject has none of its own.
const COLUMNS: [(&str, i32); 11] = [
    ("starred", 32),
    ("importance", 32),
    ("attachments", 32),
    ("sender", 200),
    ("recipient", 200),
    (SUBJECT, 0),
    ("date", 120),
    ("size", 80),
    ("account", 140),
    ("folder", 140),
    ("labels", 140),
];

/// What a list shows once it is a table.
const FIRST_SHOWN: [&str; 5] = ["starred", "attachments", "sender", SUBJECT, "date"];

const NARROWEST: i32 = 32;
const WIDEST: i32 = 800;

/// Where `key` is in [`COLUMNS`].
fn place(key: &str) -> Option<usize> {
    COLUMNS.iter().position(|(column, _)| *column == key)
}

/// The columns a list shows, from left to right, or none for the list without
/// them. The store has them as "sender:200,subject:0,date:120".
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Columns(Vec<(&'static str, i32)>);

impl Columns {
    fn table() -> Self {
        Self::parse(&FIRST_SHOWN.join(","))
    }

    /// Reads what [`Display`](std::fmt::Display) wrote. Columns this version
    /// doesn't know are left out.
    pub(crate) fn parse(text: &str) -> Self {
        let mut columns = Self::default();
        if text.is_empty() {
            return columns;
        }
        for column in text.split(',') {
            let (key, width) = column.split_once(':').unwrap_or((column, ""));
            let Some(place) = place(key).filter(|_| !columns.shows(key)) else {
                continue;
            };
            let (key, first_width) = COLUMNS[place];
            columns.0.push((key, first_width));
            if let Ok(width) = width.parse() {
                columns.resize(key, width);
            }
        }
        if !columns.shows(SUBJECT) {
            columns.0.push((SUBJECT, 0));
        }
        columns
    }

    fn position(&self, key: &str) -> Option<usize> {
        self.0.iter().position(|(shown, _)| *shown == key)
    }

    fn shows(&self, key: &str) -> bool {
        self.position(key).is_some()
    }

    /// Hides a column, or shows it before those it is offered before.
    fn toggle(&mut self, key: &str) {
        if key == SUBJECT || self.0.is_empty() {
            return;
        }
        if let Some(shown) = self.position(key) {
            self.0.remove(shown);
        } else if let Some(offered) = place(key) {
            let before = |(shown, _): &(&str, i32)| place(shown) > Some(offered);
            let at = self.0.iter().position(before).unwrap_or(self.0.len());
            self.0.insert(at, COLUMNS[offered]);
        }
    }

    /// Moves a column `by` places to the right, or to the left below zero.
    fn shift(&mut self, key: &str, by: i32) {
        let Some(from) = self.position(key) else {
            return;
        };
        let to = from.saturating_add_signed(by as isize);
        let to = to.min(self.0.len() - 1);
        let column = self.0.remove(from);
        self.0.insert(to, column);
    }

    fn resize(&mut self, key: &str, width: i32) {
        if let Some(shown) = self.position(key).filter(|_| key != SUBJECT) {
            self.0[shown].1 = width.clamp(NARROWEST, WIDEST);
        }
    }

    /// Whether a page is read with [`mail::RowDetails`] for these columns.
    pub(crate) fn show_details(&self) -> bool {
        ["recipient", "size", "folder"]
            .iter()
            .any(|key| self.shows(key))
    }
}

impl std::fmt::Display for Columns {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for (index, (key, width)) in self.0.iter().enumerate() {
            let comma = if index == 0 { "" } else { "," };
            write!(formatter, "{comma}{key}:{width}")?;
        }
        Ok(())
    }
}

pub(super) fn install(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
) {
    let ui = app.global::<ListColumnsUi>();
    let handler = |change: fn(&mut Columns, &str, i32), saves: bool| {
        let (weak, state, runtime) = (app.as_weak(), Rc::clone(state), runtime.clone());
        move |key: &str, by: i32| {
            if let Some(app) = weak.upgrade() {
                change_columns(&app, &state, &runtime, saves, |columns| {
                    change(columns, key, by);
                });
            }
        }
    };
    let show_table = handler(
        |columns, _, shown| {
            *columns = match shown {
                0 => Columns::default(),
                _ => Columns::table(),
            }
        },
        true,
    );
    ui.on_show_table(move |shown| show_table("", i32::from(shown)));
    let toggle = handler(|columns, key, _| columns.toggle(key), true);
    ui.on_toggle(move |key| toggle(&key, 0));
    let shift = handler(Columns::shift, true);
    ui.on_move(move |key, by| shift(&key, by));
    // A drag resizes the column at every step, and is saved once.
    let resize = handler(Columns::resize, false);
    ui.on_resize(move |key, width| resize(&key, width.round() as i32));
    let resized = handler(|_, _, _| {}, true);
    ui.on_resized(move || resized("", 0));

    let (weak, state, runtime) = (app.as_weak(), Rc::clone(state), runtime.clone());
    ui.on_show_everywhere(move || {
        let Some((core, scope)) = shown_list(&state.borrow()) else {
            return;
        };
        core.show_columns_everywhere(scope);
        save(&weak, &runtime, async move {
            core.save_columns_everywhere(scope).await
        });
    });
}

/// The list in view, once the store is open.
fn shown_list(state: &InboxState) -> Option<(CoreMailSource, Scope)> {
    let core = state.core.clone().filter(|_| state.using_core)?;
    Some((core, state.scope))
}

fn change_columns(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
    saves: bool,
    change: impl FnOnce(&mut Columns),
) {
    let Some((core, scope)) = shown_list(&state.borrow()) else {
        return;
    };
    let mut columns = core.columns(scope);
    change(&mut columns);
    show_columns(app, &columns);
    if core.set_columns(scope, columns) {
        // The rows stay where they are while they are read again. More of
        // them than one refresh reads start over at the list's top.
        let keeps_rows = state.borrow().messages.len() <= mail_work::MAX_REFRESH_ROWS;
        if let Err(error) = refresh_from_source(app, state, runtime, keeps_rows, &[]) {
            app.set_render_status(UiMessage::detail("Mail refresh failed: {}", error));
        }
    }
    if saves {
        state.borrow().queue_warm_start_update();
        save(&app.as_weak(), runtime, async move {
            core.save_columns(scope).await
        });
    }
}

/// Saves columns in the background, and says so when it fails.
fn save(
    app: &slint::Weak<AppWindow>,
    runtime: &tokio::runtime::Handle,
    saving: impl Future<Output = Result<(), String>> + Send + 'static,
) {
    let app = app.clone();
    runtime.spawn(async move {
        if let Err(error) = saving.await {
            let _ = app.upgrade_in_event_loop(move |app| {
                app.set_render_status(UiMessage::detail(
                    "Could not save the columns of this list: {}",
                    error,
                ));
            });
        }
    });
}

/// Shows the list in view with its columns.
pub(super) fn show(app: &AppWindow, state: &InboxState) {
    if let Some(core) = &state.core {
        show_columns(app, &core.columns(state.scope));
    }
}

pub(super) fn show_columns(app: &AppWindow, columns: &Columns) {
    let ui = app.global::<ListColumnsUi>();
    let subject = columns.position(SUBJECT);
    let rows = columns.0.iter().enumerate();
    let rows = rows.map(|(index, &(key, width))| ListColumn {
        key: key.into(),
        width: width as f32,
        trailing: Some(index) > subject,
    });
    let shown = ui.get_columns();
    // A column that is being resized keeps its place under the pointer.
    if shown
        .iter()
        .map(|column| column.key)
        .eq(rows.clone().map(|column| column.key))
    {
        for (index, column) in rows.enumerate() {
            if shown.row_data(index).as_ref() != Some(&column) {
                shown.set_row_data(index, column);
            }
        }
    } else {
        ui.set_columns(ModelRc::new(rows.collect::<VecModel<_>>()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_columns_read_back_and_always_have_the_subject() {
        let kept = "starred:32,sender:210,subject:0,size:80";
        assert_eq!(Columns::parse(kept).to_string(), kept);
        assert_eq!(Columns::parse("").to_string(), "");
        for (saved, read) in [
            (
                "thread:50,size:80,size:90,sender:9999",
                "size:80,sender:800,subject:0",
            ),
            (
                "sender:1,subject:70,date:wide",
                "sender:32,subject:0,date:120",
            ),
        ] {
            assert_eq!(Columns::parse(saved).to_string(), read);
        }
    }

    #[test]
    fn columns_show_hide_move_and_resize_around_the_subject() {
        let mut columns = Columns::table();
        let keys = |columns: &Columns| {
            let keys = columns.0.iter().map(|(key, _)| *key);
            keys.collect::<Vec<_>>().join(" ")
        };
        assert_eq!(keys(&columns), "starred attachments sender subject date");
        assert!(!columns.show_details());

        columns.toggle("size");
        columns.toggle("recipient");
        columns.toggle("attachments");
        columns.toggle(SUBJECT);
        assert_eq!(keys(&columns), "starred sender recipient subject date size");
        assert!(columns.show_details());

        columns.shift("date", -2);
        columns.shift("starred", -1);
        columns.shift("size", 1);
        assert_eq!(keys(&columns), "starred sender date recipient subject size");

        columns.resize("date", 5000);
        columns.resize("size", 0);
        columns.resize(SUBJECT, 300);
        assert_eq!(
            columns.to_string(),
            "starred:32,sender:200,date:800,recipient:200,subject:0,size:32"
        );
    }
}
