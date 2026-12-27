//! Mail lists as tables (#1270).
//!
//! A list shows its mail as rows of text, or as a table with columns that can
//! be shown, hidden, moved and resized. Each list keeps its own, and one
//! command gives them all the same. The subject always stays, and takes the
//! room the other columns leave. What only the columns show is read with a
//! page, and only for a list that shows it.

use super::*;

const SUBJECT: &str = "subject";
/// Names the people a row does, as every list has it: who wrote the mail, and
/// for the user's own mail those it is to.
const SENDER: &str = "sender";
const RECIPIENT: &str = "recipient";

/// Every column in the order they are offered in, as the window names it, and
/// the width it starts with. The subject has none of its own.
const COLUMNS: [(&str, i32); 11] = [
    ("starred", 32),
    ("importance", 32),
    ("attachments", 32),
    (SENDER, 200),
    (RECIPIENT, 200),
    (SUBJECT, 0),
    ("date", 120),
    ("size", 80),
    ("account", 140),
    ("folder", 140),
    ("labels", 140),
];

/// What a list shows once it is a table.
const FIRST_SHOWN: [&str; 5] = ["starred", "attachments", SENDER, SUBJECT, "date"];

const NARROWEST: i32 = 32;
const WIDEST: i32 = 800;

/// Where `key` is in [`COLUMNS`].
fn place(key: &str) -> Option<usize> {
    COLUMNS.iter().position(|(column, _)| *column == key)
}

/// The columns a list shows, from left to right, or none for the list without
/// them. The store has them as "sender:200,subject:0,date:120", and with a "-"
/// before them once the list is no table any more, for when it is one again.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Columns(Vec<(&'static str, i32)>, /* put away */ bool);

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
        let shown = text.strip_prefix('-');
        columns.1 = shown.is_some();
        for column in shown.unwrap_or(text).split(',') {
            let (key, width) = column.split_once(':').unwrap_or((column, ""));
            let Some(place) = place(key).filter(|_| !columns.shows(key)) else {
                continue;
            };
            let (key, first_width) = COLUMNS[place];
            columns.0.push((key, first_width));
            if let Ok(width) = width.parse() {
                columns.resize(key, width, false);
            }
        }
        if !columns.shows(SUBJECT) {
            columns.0.push((SUBJECT, 0));
        }
        columns
    }

    /// Whether the list is a table.
    pub(crate) fn is_table(&self) -> bool {
        !self.0.is_empty() && !self.1
    }

    /// Makes the list a table, with the columns it had when it last was one,
    /// or no table.
    fn show_table(&mut self, shown: bool) {
        if shown && self.0.is_empty() {
            *self = Self::table();
        }
        self.1 = !shown;
    }

    /// The same for a list of the user's own mail. Its senders column names
    /// the recipients, so it has no other one for them.
    pub(crate) fn of_own_mail(mut self) -> Self {
        if let Some(recipient) = self.position(RECIPIENT) {
            if self.shows(SENDER) {
                self.0.remove(recipient);
            } else {
                self.0[recipient].0 = SENDER;
            }
        }
        self
    }

    fn position(&self, key: &str) -> Option<usize> {
        self.0.iter().position(|(shown, _)| *shown == key)
    }

    fn shows(&self, key: &str) -> bool {
        self.position(key).is_some()
    }

    /// The column that a list, of the user's own mail or not, shows as `key`.
    /// See [`of_own_mail`](Self::of_own_mail).
    fn shown_as<'a>(&self, key: &'a str, own_mail: bool) -> &'a str {
        if own_mail && key == SENDER && !self.shows(SENDER) && self.shows(RECIPIENT) {
            RECIPIENT
        } else {
            key
        }
    }

    /// Hides a column, or shows it before those it is offered before.
    fn toggle(&mut self, key: &str, own_mail: bool) {
        if key == SUBJECT || self.0.is_empty() {
            return;
        }
        let shown = self.shown_as(key, own_mail);
        if self.shows(shown) {
            // The recipients would take the senders' place in own mail.
            let both = own_mail && key == SENDER;
            self.0
                .retain(|(column, _)| *column != shown && !(both && *column == RECIPIENT));
        } else if let Some(offered) = place(key) {
            let before = |(shown, _): &(&str, i32)| place(shown) > Some(offered);
            let at = self.0.iter().position(before).unwrap_or(self.0.len());
            self.0.insert(at, COLUMNS[offered]);
        }
    }

    /// Moves a column `by` places to the right, or to the left below zero,
    /// among those that the list shows.
    fn shift(&mut self, key: &str, by: i32, own_mail: bool) {
        let key = self.shown_as(key, own_mail);
        let hides_recipient = own_mail && self.shows(SENDER);
        let shown = (0..self.0.len())
            .filter(|&index| !(hides_recipient && self.0[index].0 == RECIPIENT))
            .collect::<Vec<_>>();
        let Some(from) = shown.iter().position(|&index| self.0[index].0 == key) else {
            return;
        };
        let to = from.saturating_add_signed(by as isize).min(shown.len() - 1);
        let column = self.0.remove(shown[from]);
        self.0.insert(shown[to], column);
    }

    fn resize(&mut self, key: &str, width: i32, own_mail: bool) {
        let key = self.shown_as(key, own_mail);
        if let Some(shown) = self.position(key).filter(|_| key != SUBJECT) {
            self.0[shown].1 = width.clamp(NARROWEST, WIDEST);
        }
    }

    /// Whether a page is read with [`mail::RowDetails`] for these columns.
    pub(crate) fn show_details(&self) -> bool {
        self.is_table()
            && [RECIPIENT, "size", "folder"]
                .iter()
                .any(|key| self.shows(key))
    }
}

impl std::fmt::Display for Columns {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.1 && !self.0.is_empty() {
            formatter.write_str("-")?;
        }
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
    let handler = |change: fn(&mut Columns, &str, i32, /* own mail */ bool), saves: bool| {
        let (weak, state, runtime) = (app.as_weak(), Rc::clone(state), runtime.clone());
        move |key: &str, by: i32| {
            if let Some(app) = weak.upgrade() {
                change_columns(&app, &state, &runtime, saves, |columns, own_mail| {
                    change(columns, key, by, own_mail);
                });
            }
        }
    };
    let show_table = handler(|columns, _, shown, _| columns.show_table(shown != 0), true);
    let (weak, pane_state, handle) = (app.as_weak(), Rc::clone(state), runtime.clone());
    ui.on_show_table(move |shown| {
        show_table("", i32::from(shown));
        if let Some(app) = weak.upgrade().filter(|_| !shown) {
            give_room_back(&app, &pane_state, &handle);
        }
    });
    let toggle = handler(
        |columns, key, _, own_mail| columns.toggle(key, own_mail),
        true,
    );
    ui.on_toggle(move |key| toggle(&key, 0));
    let shift = handler(Columns::shift, true);
    ui.on_move(move |key, by| shift(&key, by));
    // A drag resizes the column at every step, and is saved once.
    let resize = handler(Columns::resize, false);
    ui.on_resize(move |key, width| resize(&key, width.round() as i32));
    let resized = handler(|_, _, _, _| {}, true);
    ui.on_resized(move || resized("", 0));

    let (weak, pane_state, handle) = (app.as_weak(), Rc::clone(state), runtime.clone());
    ui.on_make_room(move |width| {
        if let Some(app) = weak.upgrade() {
            // A table that needs still more keeps the width from before them all.
            let kept = app.global::<ListColumnsUi>().get_width_before();
            let before = if kept > 0.0 {
                kept
            } else {
                app.get_workspace_list_pane_width()
            };
            set_pane_width(&app, &pane_state, &handle, width, before);
        }
    });

    let (weak, pane_state, runtime) = (app.as_weak(), Rc::clone(state), runtime.clone());
    ui.on_show_everywhere(move || {
        let Some((core, scope)) = shown_list(&pane_state.borrow()) else {
            return;
        };
        core.show_columns_everywhere(scope);
        if let Some(app) = weak.upgrade() {
            show(&app, &pane_state.borrow());
            give_room_back(&app, &pane_state, &runtime);
        }
        save(&weak, &runtime, async move {
            core.save_columns_everywhere(scope).await
        });
    });
}

/// Makes the pane of the lists `width` wide and saves that, with the width it
/// had `before` a table needed more.
fn set_pane_width(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
    width: f32,
    before: f32,
) {
    app.set_workspace_list_pane_width(width);
    app.global::<ListColumnsUi>().set_width_before(before);
    let Some(core) = state.borrow().core.clone() else {
        return;
    };
    let before = (before > 0.0).then_some(before.round() as i64);
    save(&app.as_weak(), runtime, async move {
        core.set_workspace_list_pane_width(width.round() as i64, before)
            .await
    });
}

/// Gives the lists the width from before their tables, once the last of them
/// is gone.
fn give_room_back(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
) {
    let before = app.global::<ListColumnsUi>().get_width_before();
    let tables = shown_list(&state.borrow()).is_none_or(|(core, _)| core.has_tables());
    if before > 0.0 && !tables {
        set_pane_width(app, state, runtime, before, 0.0);
    }
}

/// The same when the app starts. The last table can have gone with its folder,
/// label or account, or the app can have ended before it saved one.
pub(super) async fn give_room_back_at_start(core: &CoreMailSource, settings: &mut Settings) {
    let Some(before) = settings.list_pane_width_before_table else {
        return;
    };
    if core.has_tables() {
        return;
    }
    if let Err(error) = core.set_workspace_list_pane_width(before, None).await {
        tracing::warn!(%error, "the width of the mail lists could not be saved");
    }
    settings.workspace_list_pane_width = before;
    settings.list_pane_width_before_table = None;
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
    change: impl FnOnce(&mut Columns, bool),
) {
    let Some((core, scope)) = shown_list(&state.borrow()) else {
        return;
    };
    // The change goes into the saved columns, of which own mail shows fewer.
    let mut columns = core.columns(scope);
    let own_mail = scope.lists_own_mail(&state.borrow().query);
    change(&mut columns, own_mail);
    let lacks_details = core.set_columns(scope, columns);
    show(app, &state.borrow());
    if lacks_details {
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
                undo::warn(
                    &app,
                    UiMessage::detail("Could not save the columns of this list: {}", error),
                );
            });
        }
    });
}

/// The columns of the list in view, and whether it is of the user's own mail.
fn columns_in_view(core: &CoreMailSource, state: &InboxState) -> (Columns, bool) {
    let columns = core.columns(state.scope);
    if state.scope.lists_own_mail(&state.query) {
        (columns.of_own_mail(), true)
    } else {
        (columns, false)
    }
}

/// Shows the list in view with its columns.
pub(super) fn show(app: &AppWindow, state: &InboxState) {
    if let Some(core) = &state.core {
        let (columns, own_mail) = columns_in_view(core, state);
        show_columns(app, &columns, state.scope, own_mail);
        app.global::<ListColumnsUi>().set_tables(core.has_tables());
    }
}

/// The longest texts of the column of sizes, one in each line.
fn longest_sizes() -> String {
    let sizes = (0..4_u32).map(|step| crate::number_format::bytes(1000_u64 << (10 * step)));
    mail_view_model::in_the_widest_digits(sizes)
}

/// Shows the list of `scope` with `columns`, of the user's own mail or not.
pub(super) fn show_columns(app: &AppWindow, columns: &Columns, scope: Scope, own_mail: bool) {
    let ui = app.global::<ListColumnsUi>();
    ui.set_own_mail(own_mail);
    if columns.is_table() {
        let ahead = matches!(scope, Scope::Snoozed | Scope::Scheduled);
        ui.set_longest_dates(mail_view_model::longest_list_times(ahead).into());
        ui.set_longest_sizes(longest_sizes().into());
    }
    let subject = columns.position(SUBJECT);
    let shown = columns.is_table().then_some(&columns.0);
    let rows = shown.into_iter().flatten().enumerate();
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
    fn a_column_of_sizes_knows_the_longest_it_can_show() {
        let longest = longest_sizes();
        for text in ["0,000\u{a0}B", "8,888\u{a0}MB"] {
            assert!(longest.lines().any(|line| line == text), "{longest}");
        }
        crate::number_format::set_language("ar", "ar-EG");
        let longest = longest_sizes();
        assert!(
            longest.lines().any(|line| line == "٨٬٨٨٨\u{a0}بايت"),
            "{longest}"
        );
    }

    #[test]
    fn a_list_is_the_table_again_that_it_was() {
        let mut columns = Columns::default();
        columns.show_table(false);
        assert_eq!(columns.to_string(), "");
        columns.show_table(true);
        assert_eq!(columns, Columns::table());

        columns = Columns::parse("subject:0,size:90");
        columns.show_table(false);
        assert!(!columns.is_table() && !columns.show_details());
        assert_eq!(columns.to_string(), "-subject:0,size:90");
        columns = Columns::parse(&columns.to_string());
        assert!(!columns.is_table());
        columns.show_table(true);
        assert_eq!(columns.to_string(), "subject:0,size:90");
        assert!(columns.show_details());
    }

    #[test]
    fn a_list_of_own_mail_names_its_recipients_once() {
        let of = |saved: &str| Columns::parse(saved).of_own_mail().to_string();
        assert_eq!(
            of("sender:210,recipient:90,subject:0"),
            "sender:210,subject:0"
        );
        assert_eq!(of("subject:0,recipient:90"), "subject:0,sender:90");
        assert_eq!(of("subject:0,date:120"), "subject:0,date:120");
        assert_eq!(of(""), "");

        let account = |mailbox| Scope::Account {
            account_id: 1,
            mailbox,
        };
        let sent = [Scope::Unified(StandardMailbox::Sent), Scope::Scheduled];
        assert!(sent.into_iter().all(|scope| scope.lists_own_mail("")));
        assert!(!Scope::Scheduled.lists_own_mail("plans"), "of every folder");
        assert!(account(StandardMailbox::Drafts).lists_own_mail(""));
        assert!(!account(StandardMailbox::Trash).lists_own_mail(""));
        assert!(!Scope::UNIFIED_INBOX.lists_own_mail(""));
    }

    /// The column that own mail doesn't show keeps its place and width there,
    /// for the lists that do.
    #[test]
    fn a_change_in_own_mail_keeps_the_saved_recipients() {
        let saved = "sender:210,recipient:90,subject:0,date:120";
        let after = |change: fn(&mut Columns)| {
            let mut columns = Columns::parse(saved);
            change(&mut columns);
            columns.to_string()
        };
        assert_eq!(
            after(|columns| columns.resize("sender", 150, true)),
            "sender:150,recipient:90,subject:0,date:120"
        );
        assert_eq!(
            after(|columns| columns.toggle("date", true)),
            "sender:210,recipient:90,subject:0"
        );
        // One place is past the subject, the next that shows.
        assert_eq!(
            after(|columns| columns.shift("sender", 1, true)),
            "recipient:90,subject:0,sender:210,date:120"
        );
        assert_eq!(
            after(|columns| columns.shift("sender", 1, false)),
            "recipient:90,sender:210,subject:0,date:120"
        );
        // Hidden, its people don't come back under the other name.
        assert_eq!(
            after(|columns| columns.toggle("sender", true)),
            "subject:0,date:120"
        );

        // The recipients alone are what own mail shows as its people.
        let mut columns = Columns::parse("recipient:90,subject:0");
        columns.resize("sender", 100, true);
        columns.shift("sender", 1, true);
        assert_eq!(columns.to_string(), "subject:0,recipient:100");
        columns.toggle("sender", true);
        assert_eq!(columns.to_string(), "subject:0");
        columns.toggle("sender", true);
        assert_eq!(columns.to_string(), "sender:200,subject:0");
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

        columns.toggle("size", false);
        columns.toggle("recipient", false);
        columns.toggle("attachments", false);
        columns.toggle(SUBJECT, false);
        assert_eq!(keys(&columns), "starred sender recipient subject date size");
        assert!(columns.show_details());

        columns.shift("date", -2, false);
        columns.shift("starred", -1, false);
        columns.shift("size", 1, false);
        assert_eq!(keys(&columns), "starred sender date recipient subject size");

        columns.resize("date", 5000, false);
        columns.resize("size", 0, false);
        columns.resize(SUBJECT, 300, false);
        assert_eq!(
            columns.to_string(),
            "starred:32,sender:200,date:800,recipient:200,subject:0,size:32"
        );
    }
}
