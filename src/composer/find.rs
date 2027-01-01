//! Finding text in the message being written, and replacing it
//! (ui/components/composer-find.slint).

use super::*;
use crate::FindInText;

/// What the find bar says about the places that say what is looked for.
#[derive(Default)]
struct Found {
    /// Which of them is selected, from 1, and how many there are.
    place: usize,
    places: usize,
    /// How many were just replaced at once.
    replaced: usize,
}

impl Found {
    fn at(place: Option<(usize, usize)>) -> Self {
        let (place, places) = place.unwrap_or_default();
        Self {
            place,
            places,
            replaced: 0,
        }
    }

    fn show(&self, ui: &FindInText<'_>) {
        let number = |count| i32::try_from(count).unwrap_or(i32::MAX);
        ui.set_place(number(self.place));
        ui.set_places(number(self.places));
        ui.set_replaced(number(self.replaced));
    }
}

impl ComposeSession {
    pub(super) fn connect_find(self: &Rc<Self>, host: &HostRef) {
        let ui = host.global::<FindInText>();
        let weak = self.reference();
        ui.on_opening(move || {
            if let Some(session) = weak.upgrade() {
                session.find_selected_words();
            }
        });
        let weak = self.reference();
        ui.on_find(move |sought, direction| {
            if let Some(session) = weak.upgrade() {
                session.show_found(move |_, document| Found::at(document.find(&sought, direction)));
            }
        });
        let weak = self.reference();
        ui.on_replace(move |sought, with| {
            if let Some(session) = weak.upgrade() {
                session.show_replaced(move |_, document| {
                    Found::at(document.replace_found(&sought, &with))
                });
            }
        });
        let weak = self.reference();
        ui.on_replace_all(move |sought, with| {
            if let Some(session) = weak.upgrade() {
                session.show_replaced(move |session, document| {
                    let signature = session.signature.borrow();
                    let signature = signature_in(document.text(), signature.as_deref());
                    match document.replace_all(&sought, &with, signature) {
                        // The ones that are left are only replaced one by one.
                        0 => Found::at(document.find(&sought, 0)),
                        replaced => Found {
                            replaced,
                            ..Found::default()
                        },
                    }
                });
            }
        });
    }

    /// The bar for another message starts out closed and empty.
    pub(super) fn reset_find(host: &HostRef) {
        let ui = host.global::<FindInText>();
        ui.set_open(false);
        ui.set_query(SharedString::default());
        ui.set_substitute(SharedString::default());
        Found::default().show(&ui);
    }

    /// The bar opens with the words that are selected, and else empty.
    fn find_selected_words(self: &Rc<Self>) {
        let Some(host) = self.host() else {
            return;
        };
        self.take_field_selection();
        let ui = host.global::<FindInText>();
        let sought: SharedString = match self.document.borrow().selected_words() {
            Some(words) => words.into(),
            // Its field gets the cursor back as it is.
            None if ui.get_open() => return,
            None => SharedString::default(),
        };
        ui.set_query(sought.clone());
        self.show_found(move |_, document| Found::at(document.find(&sought, 0)));
    }

    /// Changes the text as `replace` does, unless the message is on its way by then or an external
    /// editor has it.
    fn show_replaced(
        self: &Rc<Self>,
        replace: impl FnOnce(&Self, &mut RichComposeDocument) -> Found + 'static,
    ) {
        self.show_found(move |session, document| {
            let is_sending = session.host().is_none_or(|host| host.ui().get_sending());
            if is_sending || session.is_edited_outside() {
                Found::default()
            } else {
                replace(session, document)
            }
        });
    }

    /// Shows the place that `find` selects, and says in the bar which one it is.
    fn show_found(
        self: &Rc<Self>,
        find: impl FnOnce(&Self, &mut RichComposeDocument) -> Found + 'static,
    ) {
        self.after_unfinished_word(move |session| {
            let mut found = Found::default();
            // Finding moves only the selection, also while an external
            // editor has the text.
            session.take_field_selection();
            session.edit_now(|document| {
                found = find(session, document);
                document.selection()
            });
            session.place_field_cursor();
            if let Some(host) = session.host() {
                let ui = host.global::<FindInText>();
                found.show(&ui);
                // As the composer has it, to tell when the text is another one.
                ui.set_text_revision(session.document.borrow().revision() as i32);
            }
        });
    }
}

/// Where the signature is in `text`: the `managed` one the composer put in, or one it doesn't
/// know, such as an edited one, from its `-- ` line to the quotation below it. The signature in
/// a forwarded message is part of that message.
pub(super) fn signature_in(text: &str, managed: Option<&str>) -> Option<std::ops::Range<usize>> {
    use flectar_mail_core::signatures::insertion_point;
    let original = insertion_point(text);
    let forwards = text[original..].trim_start().starts_with("---------- ");
    let own = &text[..if forwards { original } else { text.len() }];
    if let Some(block) = managed
        && let Some(start) = account_mail_preferences::managed_signature(text, block)
        && start < own.len()
    {
        return Some(start..start + block.len());
    }
    let start = own.rfind("\n-- \n")? + 1;
    let signature = &own[start..start + insertion_point(&own[start..])];
    // Quoted lines end it too where no empty line or no name is left above them.
    let quoted = signature
        .match_indices('\n')
        .map(|(at, _)| at)
        .find(|at| signature[at + 1..].starts_with(['>', '│']));
    let end = quoted.map_or(signature.len(), |at| {
        signature[..at].trim_end_matches('\n').len()
    });
    Some(start..start + end)
}

#[cfg(all(test, desktop))]
mod tests {
    use super::super::cursor_tests::Writing;
    use super::super::tests::{CLIPBOARD, click_button, find_item};
    use super::*;
    use i_slint_core::accessibility::AccessibleStringProperty;
    use i_slint_core::input::FocusReason;
    use i_slint_core::item_tree::ItemRc;
    use i_slint_core::items::TextInput;
    use i_slint_core::window::WindowInner;
    use slint::platform::Key;

    impl Writing {
        fn find(&self) -> FindInText<'_> {
            self.host.global()
        }

        /// What the bar shows: the place, how many there are, and how many were replaced.
        fn found(&self) -> (i32, i32, i32) {
            self.settle();
            let ui = self.find();
            (ui.get_place(), ui.get_places(), ui.get_replaced())
        }

        /// What the bar says of it, which a screen reader reads with the field.
        fn status(&self) -> String {
            self.settle();
            self.labelled("Find in message")
                .accessible_string_property(AccessibleStringProperty::Description)
                .unwrap_or_default()
                .into()
        }

        fn labelled(&self, label: &str) -> ItemRc {
            find_item(self.host.window(), |item| {
                item.downcast::<TextInput>().is_some()
                    && item
                        .accessible_string_property(AccessibleStringProperty::Label)
                        .is_some_and(|name| name == label)
            })
            .unwrap_or_else(|| panic!("no {label}"))
        }

        fn focus(&self, label: &str) {
            let field = self.labelled(label);
            WindowInner::from_pub(self.host.window()).set_focus_item(
                &field,
                true,
                FocusReason::PointerClick,
            );
        }

        /// The words that are selected in the message itself.
        fn selected(&self) -> String {
            let selection = self.session.document.borrow().selection();
            let ui = self.host.ui();
            let shown = (ui.get_selection_start(), ui.get_selection_end());
            assert_eq!(shown, (selection.start, selection.end));
            self.body()[selection.start as usize..selection.end as usize].to_owned()
        }
    }

    #[test]
    fn the_find_bar_says_which_match_it_shows_and_how_many_were_replaced() {
        let writing = Writing::new("cat and cat");
        writing.control("f");
        assert!(writing.find().get_open());
        assert_eq!(writing.found(), (0, 0, 0));
        for letter in "CAT".chars() {
            writing.key(letter);
        }
        assert_eq!(writing.body(), "cat and cat", "typing goes to the bar");
        assert_eq!(writing.found(), (1, 2, 0));
        assert_eq!(writing.selected(), "cat");

        let find = writing.find();
        find.invoke_find("dog".into(), 1);
        assert_eq!(writing.found(), (0, 0, 0));
        find.invoke_find("cat".into(), 0);
        find.invoke_replace("cat".into(), "dog".into());
        assert_eq!(writing.found(), (1, 1, 0));
        assert_eq!(writing.body(), "dog and cat");
        writing.host.ui().invoke_history("undo".into());
        find.invoke_replace_all("cat".into(), "dog".into());
        assert_eq!(writing.found(), (0, 0, 2));
        assert_eq!(writing.body(), "dog and dog");
        writing.host.ui().invoke_history("undo".into());
        assert_eq!(writing.body(), "cat and cat", "one undo brings all back");
    }

    /// The numbers are for the text they were counted in.
    #[test]
    fn the_find_bar_says_nothing_of_a_text_that_has_changed() {
        let writing = Writing::new("cat and cat");
        writing.control("f");
        for letter in "cat".chars() {
            writing.key(letter);
        }
        assert_eq!(writing.status(), "1/2");
        click_button(writing.host.window(), "Replace all");
        assert_eq!(writing.body(), " and ");
        assert_eq!(writing.status(), "2 matches replaced");
        click_button(writing.host.window(), "Undo");
        assert_eq!(writing.body(), "cat and cat");
        assert_eq!(writing.status(), "");

        writing.find().invoke_find("cat".into(), 0);
        assert_eq!(writing.status(), "1/2");
        writing.focus_text();
        writing.control(Key::End);
        assert_eq!(writing.status(), "1/2", "the cursor changes no text");
        writing.key("s");
        assert_eq!(writing.status(), "");
        writing.find().invoke_find("dog".into(), 1);
        assert_eq!(writing.status(), "No matches");
    }

    #[test]
    fn escape_closes_the_bar_and_not_the_message() {
        let writing = Writing::new("cat");
        for in_text in [false, true] {
            writing.control("f");
            if in_text {
                writing.focus_text();
            }
            assert!(writing.find().get_open());
            writing.key(Key::Escape);
            assert!(!writing.find().get_open());
            assert!(writing.host.ui().get_open());
        }
        writing.control(Key::End);
        writing.key("s");
        assert_eq!(writing.body(), "cats", "the cursor is in the text again");
    }

    #[test]
    fn the_bar_opens_from_the_fields_above_the_text() {
        let writing = Writing::new("cat");
        for field in ["To", "Subject"] {
            writing.focus(field);
            writing.control("f");
            assert!(writing.find().get_open(), "from {field}");
            writing.key("t");
            assert_eq!(writing.find().get_query(), "t", "from {field}");
            assert_eq!(writing.selected(), "t");
            writing.key(Key::Escape);
            assert!(!writing.find().get_open());
        }
    }

    /// A line that was copied whole comes with its line break.
    #[test]
    fn a_pasted_line_has_no_line_break_at_its_ends() {
        let writing = Writing::new("a cat sat");
        let paste = |text: &str| {
            CLIPBOARD.set(Some(text.into()));
            writing.control("v");
        };
        writing.control("f");
        paste("cat\r\n");
        assert_eq!(writing.find().get_query(), "cat");
        assert_eq!(writing.found(), (1, 1, 0));
        writing.focus("Replace with");
        paste("\nlion\n");
        assert_eq!(writing.find().get_substitute(), "lion");
        writing.key(Key::Return);
        assert_eq!(writing.body(), "a lion sat");

        // A space is no line break, and one between words still becomes a space.
        writing.control("f");
        paste("lion\nsat ");
        assert_eq!(writing.find().get_query(), "lion sat ");
    }

    #[test]
    fn return_goes_on_and_shift_return_goes_back() {
        let writing = Writing::new("cat, cat, cat");
        writing.control("f");
        writing.find().set_query("cat".into());
        writing.key(Key::Return);
        assert_eq!(writing.found(), (1, 3, 0));
        writing.key(Key::Return);
        assert_eq!(writing.found(), (2, 3, 0));
        writing.held(Key::Shift, Key::Return);
        assert_eq!(writing.found(), (1, 3, 0));
        writing.held(Key::Shift, Key::Return);
        assert_eq!(writing.found(), (3, 3, 0), "round again");
    }

    #[test]
    fn selected_words_are_what_to_find() {
        let writing = Writing::new("a cat and a cat");
        for _ in "cat".chars() {
            writing.held(Key::Shift, Key::LeftArrow);
        }
        writing.control("f");
        assert_eq!(writing.find().get_query(), "cat");
        assert_eq!(writing.found(), (2, 2, 0));
        assert_eq!(writing.selected(), "cat");

        // Back in the text without words selected, the bar keeps what it had.
        writing.focus_text();
        writing.control(Key::Home);
        writing.control("f");
        assert_eq!(writing.find().get_query(), "cat");
        writing.key("s");
        assert_eq!(
            writing.find().get_query(),
            "s",
            "the field's text was selected"
        );
        assert_eq!(writing.body(), "a cat and a cat");
    }

    #[test]
    fn replace_all_leaves_the_signature() {
        assert_replaces_above_the_signature(Some("\n\n-- \nAna, Ana & Co"));
    }

    #[test]
    fn replace_all_leaves_a_signature_that_was_typed() {
        assert_replaces_above_the_signature(None);
    }

    #[test]
    fn replace_all_leaves_the_signature_above_a_forwarded_message() {
        assert_replaces_above_a_forward("\n\n-- \nAna A.", None);
    }

    /// A forwarded message can end with a signature too, even with the same one.
    #[test]
    fn replace_all_leaves_the_same_signature_in_a_forwarded_message() {
        assert_replaces_above_a_forward("", Some("\n\n-- \nAna"));
    }

    fn assert_replaces_above_a_forward(own: &str, managed: Option<&str>) {
        let forwarded = "---------- Forwarded message ----------\nFrom: Pat\n\nHi\n\n-- \nAna";
        let writing = Writing::new(&format!("Ana writes{own}\n\n{forwarded}"));
        *writing.session.signature.borrow_mut() = managed.map(Into::into);
        writing
            .find()
            .invoke_replace_all("ana".into(), "Eve".into());
        assert_eq!(writing.body(), format!("Eve writes{own}\n\n{forwarded}"));
    }

    fn assert_replaces_above_the_signature(managed: Option<&str>) {
        let text = "Ana writes\n\n-- \nAna, Ana & Co\n\nOn Friday Ana wrote:\n│ Ana";
        let writing = Writing::new(text);
        *writing.session.signature.borrow_mut() = managed.map(Into::into);
        writing
            .find()
            .invoke_replace_all("ana".into(), "Eve".into());
        assert_eq!(writing.found(), (0, 0, 1));
        assert_eq!(writing.body(), text.replacen("Ana", "Eve", 1));
        // Only those that stay are left, which the bar still shows one by one.
        writing
            .find()
            .invoke_replace_all("ana".into(), "Eve".into());
        let (place, places, replaced) = writing.found();
        assert!(place > 0);
        assert_eq!((places, replaced), (4, 0));
        writing.find().invoke_replace("ana".into(), "Eve".into());
        assert_eq!(writing.body().matches("Eve").count(), 2);
    }

    /// An input method's word isn't in the text yet, and the cursor has to stay at it.
    #[test]
    fn replacing_waits_for_an_unfinished_word() {
        let writing = Writing::new("cat 안");
        writing.compose("녕");
        writing
            .find()
            .invoke_replace_all("cat".into(), "lion".into());
        assert_eq!(writing.found(), (0, 0, 0));
        assert_eq!(writing.body(), "cat 안");
        assert!(crate::input_method::finish_word(writing.host.window()));
        assert_eq!(writing.found(), (0, 0, 1));
        assert_eq!(writing.body(), "lion 안녕");
    }

    #[test]
    fn a_message_on_its_way_stays_as_it_is() {
        let writing = Writing::new("cat");
        writing.host.ui().set_sending(true);
        writing
            .find()
            .invoke_replace_all("cat".into(), "dog".into());
        assert_eq!(writing.found(), (0, 0, 0));
        assert_eq!(writing.body(), "cat");
    }

    #[test]
    fn the_next_message_opens_without_the_bar() {
        let writing = Writing::new("cat");
        writing.control("f");
        writing.find().set_query("cat".into());
        writing.session.clear_fields(&writing.host);
        assert!(!writing.find().get_open());
        assert_eq!(writing.find().get_query(), "");
    }
}
