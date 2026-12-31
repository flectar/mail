//! A click on a free part of a form's card, however often, leaves the form open
//! with what was typed in it. Only a click beside the card closes it.
use i_slint_core::accessibility::{AccessibilityAction, AccessibleStringProperty};
use i_slint_core::item_tree::{ItemRc, ParentItemTraversalMode};
use i_slint_core::items::{AccessibleRole, Clip};
use i_slint_core::lengths::{LogicalPoint, LogicalRect, LogicalVector};
use i_slint_core::window::WindowInner;
use slint::platform::{
    Platform, PointerEventButton, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, LogicalPosition, LogicalSize, Rgb8Pixel};
use std::{
    ops::ControlFlow,
    rc::Rc,
    time::{Duration, Instant},
};

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    import { CalendarEditorForm } from "../ui/components/calendar-editor-extras.slint";
    import { CompanyDirectory } from "../ui/company-directory.slint";
    import { CalendarDetailsDialog } from "../ui/dialogs/calendar-details-dialog.slint";
    import { CalendarEventDialog } from "../ui/dialogs/calendar-event-dialog.slint";
    import { CompanyDirectoryDialog } from "../ui/dialogs/company-directory-dialog.slint";
    import { MoveDialog, MovePickerUi } from "../ui/dialogs/move-dialog.slint";
    import { SettingsDialog } from "../ui/dialogs/settings-dialog.slint";
    import { WhenDialog, WhenUi } from "../ui/dialogs/when-dialog.slint";
    import { ProfileEditor } from "../ui/profile-editor.slint";
    import { SharedMailboxes } from "../ui/shared-mailboxes.slint";
    export { CalendarEditorForm, CompanyDirectory, MovePickerUi, ProfileEditor, SharedMailboxes, WhenUi }

    export component Forms inherits Window {
        in property <string> tab: "Accounts";
        in-out property <int> account: -1;
        in property <bool> connecting;
        in-out property <string> email;
        in-out property <string> password;
        in-out property <bool> account-form-open;
        in-out property <int> caldav-account-id: -1;
        in-out property <int> carddav-account-id: -1;
        in-out property <bool> calendar-editor-open;
        in-out property <string> event-title;
        in-out property <bool> details;
        in-out property <bool> directory;

        SettingsDialog {
            settings_tab: root.tab;
            open-account <=> root.account;
            account_form_open <=> root.account-form-open;
            account_email <=> root.email;
            account_password <=> root.password;
            account_protocol: "jmap";
            account_setup_in_progress: root.connecting;
            caldav_account_id <=> root.caldav-account-id;
            carddav_account_id <=> root.carddav-account-id;
            connected_accounts: [{
                id: 1,
                email: "person@example.com",
                provider: "generic",
                mail_protocol: "jmap",
                jmap_contacts: true,
                jmap_contacts_enabled: true,
                calendar_connections: [{ id: 1, kind: "jmap", calendar_count: 2, enabled: true }],
            }, {
                id: 2,
                email: "someone@example.com",
                provider: "generic",
                mail_protocol: "imap",
            }];
        }
        CalendarEventDialog {
            visible: root.calendar-editor-open;
            calendar_editor_open <=> root.calendar-editor-open;
            calendar_event_title <=> root.event-title;
        }
        CalendarDetailsDialog {
            visible: root.details;
            open <=> root.details;
            title: "Planning";
        }
        if WhenUi.open : WhenDialog { }
        if MovePickerUi.open : MoveDialog { }
        if root.directory : CompanyDirectoryDialog { }
    }
}

struct Headless(Rc<MinimalSoftwareWindow>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

/// The window, and what draws frames of it until it is at rest, or for a second
/// where something keeps turning.
fn forms() -> (Forms, impl Fn()) {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let ui = Forms::new().unwrap();
    ui.window().set_size(LogicalSize::new(1320., 800.));
    ui.show().unwrap();
    let draw = move || {
        let started = Instant::now();
        for frame in 0.. {
            slint::platform::update_timers_and_animations();
            window.request_redraw();
            let size = window.size();
            window.draw_if_needed(|renderer| {
                let width = size.width as usize;
                let mut pixels = vec![Rgb8Pixel::default(); width * size.height as usize];
                renderer.render(&mut pixels, width);
            });
            let moves =
                window.has_active_animations() && started.elapsed() < Duration::from_secs(1);
            if frame > 0 && !moves {
                break;
            }
        }
    };
    draw();
    (ui, draw)
}

/// Whether something hides `item`, and not only the end of a page that scrolls.
fn hidden(item: &ItemRc) -> bool {
    let mut current = Some(item.clone());
    while let Some(item) = current {
        if let Some(clip) = item.downcast::<Clip>() {
            let clip = clip.as_pin_ref();
            if clip.is_visibility_clip() && clip.clip() {
                return true;
            }
        }
        current = item.parent_item(ParentItemTraversalMode::StopAtPopups);
    }
    false
}

/// What has `role`, and a name or a value that starts with `words`, in the
/// order it stands in.
fn all(ui: &Forms, role: AccessibleRole, words: &str) -> Vec<ItemRc> {
    let window = ItemRc::new_root(WindowInner::from_pub(ui.window()).component());
    all_in(&window, role, words)
}

fn all_in(part: &ItemRc, role: AccessibleRole, words: &str) -> Vec<ItemRc> {
    let mut found = Vec::new();
    part.visit_descendants(|item| {
        let says = |property| {
            let text = item.accessible_string_property(property);
            text.is_some_and(|text| text.starts_with(words))
        };
        if item.accessible_role() == role
            && (says(AccessibleStringProperty::Label) || says(AccessibleStringProperty::Value))
            && !hidden(item)
        {
            found.push(item.clone());
        }
        ControlFlow::<()>::Continue(())
    });
    found
}

fn place(item: &ItemRc) -> LogicalRect {
    let geometry = item.geometry();
    LogicalRect::new(item.map_to_window(geometry.origin), geometry.size)
}

/// The card of the form `name`, if that is open.
fn card(ui: &Forms, name: &str) -> Option<ItemRc> {
    all(ui, AccessibleRole::Groupbox, name).pop()
}

fn press(ui: &Forms, name: &str) {
    all(ui, AccessibleRole::Button, name)
        .first()
        .unwrap_or_else(|| panic!("no button {name:?}"))
        .accessible_action(&AccessibilityAction::Default);
}

fn click(ui: &Forms, at: LogicalPoint) {
    let position = LogicalPosition::new(at.x, at.y);
    let button = PointerEventButton::Left;
    for event in [
        WindowEvent::PointerMoved { position },
        WindowEvent::PointerPressed { position, button },
        WindowEvent::PointerReleased { position, button },
    ] {
        ui.window().dispatch_event(event);
    }
}

/// What the form is called on the screen, the account whose settings are shown,
/// and what opens the form.
type Form = (&'static str, i32, fn(&Forms));

/// Those that a click beside them closes.
const FORMS: [Form; 16] = [
    ("Connect a mail account", -1, |ui| {
        ui.set_account_form_open(true)
    }),
    ("Add CalDAV calendar", -1, |ui| ui.set_caldav_account_id(1)),
    ("Connect CardDAV", -1, |ui| ui.set_carddav_account_id(1)),
    ("Create profile", -1, |ui| {
        ui.global::<ProfileEditor>().invoke_start(
            "".into(),
            "".into(),
            slint::Color::default(),
            false,
        )
    }),
    ("Add a shared mailbox", -1, |ui| {
        ui.global::<SharedMailboxes>().set_account_id(1)
    }),
    ("Choose a profile for", 1, |ui| press(ui, "No profile")),
    ("Folders of person@", 1, |ui| press(ui, "Choose…")),
    ("Special folders of someone@", 2, |ui| press(ui, "Choose…")),
    ("Address books of", 1, |ui| press(ui, "Address books")),
    ("Calendars of", 1, |ui| press(ui, "Calendars")),
    ("Shortcut for Reply", -1, |ui| press(ui, "Reply, ")),
    ("New calendar event", -1, |ui| {
        ui.set_calendar_editor_open(true)
    }),
    ("Event details", -1, |ui| ui.set_details(true)),
    ("Snooze", -1, |ui| ui.global::<WhenUi>().set_open(true)),
    ("Move to", -1, |ui| {
        ui.global::<MovePickerUi>().set_open(true)
    }),
    ("Company directory", -1, |ui| ui.set_directory(true)),
];

#[test]
fn clicks_on_a_free_part_leave_a_form_open() {
    let (ui, draw) = forms();
    // These close through the app.
    let weak = ui.as_weak();
    ui.global::<WhenUi>()
        .on_dismissed(move || weak.unwrap().global::<WhenUi>().set_open(false));
    let weak = ui.as_weak();
    ui.global::<CompanyDirectory>()
        .on_close(move || weak.unwrap().set_directory(false));

    let mut wrong = Vec::new();
    for (name, account, open) in FORMS {
        let shortcut = name.starts_with("Shortcut");
        ui.set_tab(if shortcut { "Shortcuts" } else { "Accounts" }.into());
        ui.set_account(account);
        draw();
        // Its title, and the room beside it.
        for title in [true, false] {
            open(&ui);
            draw();
            let Some(card) = card(&ui, name) else {
                wrong.push(format!("{name}: doesn't open"));
                break;
            };
            let words = all_in(&card, AccessibleRole::Text, "");
            let card = place(&card);
            let free = match words
                .iter()
                .map(place)
                .find(|text| card.contains(text.center()))
            {
                Some(text) if title => text.center(),
                _ => card.origin + LogicalVector::new(7., 7.),
            };
            for _ in 0..3 {
                click(&ui, free);
                draw();
            }
            if self::card(&ui, name).as_ref().map(place) != Some(card) {
                wrong.push(format!(
                    "{name}: closes with clicks at {free:?} of {card:?}"
                ));
                continue;
            }
            click(&ui, card.origin - LogicalVector::new(7., 7.));
            draw();
            // The event editor asks first.
            let editor = ui.global::<CalendarEditorForm>();
            if editor.get_confirm_discard() {
                editor.set_confirm_discard(false);
                ui.set_calendar_editor_open(false);
                draw();
            }
            if self::card(&ui, name).is_some() {
                wrong.push(format!("{name}: a click beside it doesn't close it"));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// What was typed stays, also while the account connects, and the first click
/// takes the cursor out of its field.
#[test]
fn clicks_on_the_account_form_keep_what_was_typed() {
    let (ui, draw) = forms();
    ui.set_account_form_open(true);
    draw();
    let card = place(&card(&ui, "Connect a mail account").unwrap());
    let free = card.origin + LogicalVector::new(7., 7.);
    let type_in = |text: &str| {
        for letter in text.chars() {
            let text = slint::SharedString::from(letter);
            ui.window()
                .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
            ui.window()
                .dispatch_event(WindowEvent::KeyReleased { text });
        }
    };
    let field = place(&all(&ui, AccessibleRole::TextInput, "Email address")[0]);
    click(&ui, field.center());
    type_in("me@example.com");
    assert_eq!(ui.get_email(), "me@example.com");
    ui.set_password("secret".into());

    click(&ui, free);
    type_in("x");
    assert_eq!(ui.get_email(), "me@example.com", "no field has the cursor");
    ui.set_connecting(true);
    draw();
    let connecting = all(&ui, AccessibleRole::Button, "Connecting…");
    let greyed = place(connecting.last().unwrap()).center();
    for at in [free, free, greyed, greyed] {
        click(&ui, at);
        draw();
        assert!(ui.get_account_form_open(), "a click at {at:?} closes it");
    }
    assert_eq!(
        all(&ui, AccessibleRole::TextInput, "me@example.com").len(),
        1
    );
    assert_eq!(ui.get_password(), "secret");

    ui.set_connecting(false);
    click(&ui, LogicalPoint::new(card.min_x() - 7., card.center().y));
    draw();
    assert!(!ui.get_account_form_open(), "a click beside it closes it");
}
