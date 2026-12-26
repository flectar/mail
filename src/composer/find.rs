//! Finding text in the message being written, and replacing it
//! (ui/components/composer-find.slint).

use super::*;
use crate::FindInText;

impl ComposeSession {
    pub(super) fn connect_find(self: &Rc<Self>, host: &HostRef) {
        let ui = host.global::<FindInText>();
        let weak = self.reference();
        ui.on_find(move |sought, direction| {
            weak.upgrade().map_or_else(SharedString::new, |session| {
                session.show_found(|document| document.find(&sought, direction))
            })
        });
        let weak = self.reference();
        ui.on_replace(move |sought, with| {
            weak.upgrade().map_or_else(SharedString::new, |session| {
                session.show_found(|document| document.replace_found(&sought, &with))
            })
        });
        let weak = self.reference();
        ui.on_replace_all(move |sought, with| {
            weak.upgrade().map_or_else(SharedString::new, |session| {
                session.show_found(|document| {
                    document.replace_all(&sought, &with);
                    document.find(&sought, 0)
                })
            })
        });
    }

    /// Shows the place `find` selects, and gives which of them all it is.
    fn show_found(
        &self,
        find: impl FnOnce(&mut RichComposeDocument) -> Option<(usize, usize)>,
    ) -> SharedString {
        let mut found = None;
        self.edit(|document| {
            found = find(document);
            document.selection()
        });
        let (place, places) = found.unwrap_or_default();
        format!("{place}/{places}").into()
    }
}

#[cfg(all(test, desktop))]
mod tests {
    use super::super::tests::{Setup, setup};
    use super::*;

    #[test]
    fn the_find_bar_says_which_match_it_shows() {
        let Setup {
            app,
            composers,
            _runtime,
            _dir,
        } = setup();
        app.invoke_open_compose("ana@example.test".into());
        let session = composers.in_app().unwrap();
        let ui = app.global::<ComposerUi>();
        let find = app.global::<FindInText>();

        session.load_text("cat and cat");
        assert_eq!(find.invoke_find("CAT".into(), 1), "1/2");
        assert_eq!((ui.get_selection_start(), ui.get_selection_end()), (0, 3));
        assert_eq!(find.invoke_find("dog".into(), 1), "0/0");
        assert_eq!(find.invoke_replace("cat".into(), "dog".into()), "1/1");
        assert_eq!(ui.get_body(), "dog and cat");
        assert_eq!(find.invoke_replace_all("cat".into(), "dog".into()), "0/0");
        assert_eq!(ui.get_body(), "dog and dog");

        find.set_open(true);
        session.close();
        app.invoke_open_compose("ana@example.test".into());
        assert!(!find.get_open(), "the next message opens without the bar");
    }
}
