//! Search boxes and multi-line fields show their current value: a query or
//! text reset or filled in after the user typed reaches the field. A
//! search's clear button and Escape empty it and tell the list, and the
//! field keeps the focus for the next search.

use i_slint_common::unicode_utils::byte_offset_to_utf16_offset;
use i_slint_core::accessibility::{
    AccessibilityAction, AccessibleStringProperty, SupportedAccessibilityAction,
};
use i_slint_core::input::{InternalKeyEvent, KeyEventType};
use i_slint_core::item_tree::{ItemRc, ParentItemTraversalMode};
use i_slint_core::items::Clip;
use i_slint_core::window::WindowInner;
use slint::platform::{
    Key, Platform, PointerEventButton, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, LogicalPosition, SharedString};
use std::{ops::ControlFlow, rc::Rc};

#[path = "../crates/i-slint-backend-android-activity/ime.rs"]
mod android_ime;
use android_ime::ImeEditState;

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    import { WorkspaceSearchToolbar } from "../ui/components/workspace-layout.slint";
    import { SidebarSearch } from "../ui/components/sidebar-controls.slint";
    import { TextEdit } from "../ui/components/controls.slint";

    export component SearchFieldsHarness inherits Window {
        preferred-width: 900px;
        preferred-height: 400px;
        in-out property <string> query;
        in-out property <string> searched;
        in-out property <string> folders;
        in-out property <string> folders-searched;
        in-out property <string> notes;
        // Escapes that reached the page, as Settings closes on one.
        in-out property <int> page-escapes;
        out property <bool> search-focused: toolbar.search-focused;

        FocusScope {
            key-pressed(event) => {
                if event.text == Key.Escape {
                    root.page-escapes += 1;
                    return accept;
                }
                reject
            }

            VerticalLayout {
                toolbar := WorkspaceSearchToolbar {
                    height: 56px;
                    text <=> root.query;
                    placeholder-text: "Search mail";
                    filter-tooltip: "Filter mail";
                    filter-accessible-id: "harness-filter-button";
                    clear-accessible-id: "harness-clear-search-button";
                    edited(value) => { root.searched = value; }
                }
                SidebarSearch {
                    query <=> root.folders;
                    placeholder: "Find folder or label";
                    clear-tooltip: "Clear folder filter";
                    edited(value) => { root.folders-searched = value; }
                }
                TextEdit {
                    height: 120px;
                    text <=> root.notes;
                    placeholder-text: "Notes about this contact";
                }
            }
        }
    }
}

struct Headless;

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
    }
}

fn shown_harness(width: u32) -> SearchFieldsHarness {
    slint::platform::set_platform(Box::new(Headless)).unwrap();
    let ui = SearchFieldsHarness::new().unwrap();
    ui.window().set_size(slint::PhysicalSize::new(width, 400));
    ui.show().unwrap();
    ui
}

/// The shown text input whose placeholder reads `placeholder`: the input
/// labelled so, or else the one just after the placeholder, which is its own
/// element.
fn field(ui: &SearchFieldsHarness, placeholder: &str) -> ItemRc {
    let inner = WindowInner::from_pub(ui.window());
    let mut after_placeholder = false;
    ItemRc::new_root(inner.component())
        .visit_descendants(|item| {
            let label = item.accessible_string_property(AccessibleStringProperty::Label);
            let is_input = item
                .accessible_string_property(AccessibleStringProperty::Value)
                .is_some();
            if label.as_deref() == Some(placeholder) && !is_input {
                after_placeholder = true;
            } else if (after_placeholder || label.as_deref() == Some(placeholder)) && is_input {
                if item.is_visible() {
                    return ControlFlow::Break(item.clone());
                }
                after_placeholder = false;
            }
            ControlFlow::Continue(())
        })
        .unwrap_or_else(|| panic!("no shown field with placeholder {placeholder:?}"))
}

/// Replaces the field's text the way typing does.
fn type_into(ui: &SearchFieldsHarness, placeholder: &str, text: &str) {
    field(ui, placeholder).accessible_action(&AccessibilityAction::SetValue(text.into()));
}

fn shows(ui: &SearchFieldsHarness, placeholder: &str) -> String {
    field(ui, placeholder)
        .accessible_string_property(AccessibleStringProperty::Value)
        .unwrap_or_default()
        .to_string()
}

/// Where `item` starts and ends across the window.
fn horizontal_bounds(item: &ItemRc) -> (f32, f32) {
    let geometry = item.geometry();
    let left = item.map_to_window(geometry.origin).x;
    (left, left + geometry.width())
}

/// Presses and releases the left button over the middle of `item`.
fn click(ui: &SearchFieldsHarness, item: &ItemRc) {
    let geometry = item.geometry();
    let origin = item.map_to_window(geometry.origin);
    let position = LogicalPosition::new(
        origin.x + geometry.width() / 2.,
        origin.y + geometry.height() / 2.,
    );
    let window = ui.window();
    window.dispatch_event(WindowEvent::PointerMoved { position });
    for event in [
        WindowEvent::PointerPressed {
            position,
            button: PointerEventButton::Left,
        },
        WindowEvent::PointerReleased {
            position,
            button: PointerEventButton::Left,
        },
    ] {
        window.dispatch_event(event);
    }
}

fn press(ui: &SearchFieldsHarness, key: impl Into<SharedString>) {
    let text = key.into();
    ui.window()
        .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    ui.window()
        .dispatch_event(WindowEvent::KeyReleased { text });
}

fn type_keys(ui: &SearchFieldsHarness, text: &str) {
    for character in text.chars() {
        press(ui, character.to_string());
    }
}

#[test]
fn android_keys_edit_the_word_still_being_composed() {
    let ui = shown_harness(900);
    click(&ui, &field(&ui, "Search mail"));
    let word = ImeEditState::new("hello".into(), 5, 5, 0, 5);
    let finished = ImeEditState::new("hello".into(), 5, 5, -1, -1);
    word.apply(ui.window(), true);
    press(&ui, ".");
    // The IME ended the composition before the key reached its copy of the text.
    finished.apply(ui.window(), false);
    assert_eq!(ui.get_query(), "hello.");
    assert_eq!(ui.get_searched(), "hello.");

    word.apply(ui.window(), true);
    assert_eq!(ui.get_searched(), "hello");
    press(&ui, Key::Backspace);
    finished.apply(ui.window(), false);
    assert_eq!(ui.get_query(), "hell");
    press(&ui, Key::Backspace);
    assert_eq!(ui.get_searched(), "hel");
}

#[test]
fn android_composition_and_selection_can_move_independently() {
    let ui = shown_harness(900);
    click(&ui, &field(&ui, "Search mail"));
    // The IME itself inserted the period. Its cursor is past the composing word.
    ImeEditState::new("hello.".into(), 6, 6, 0, 5).apply(ui.window(), true);
    assert_eq!(ui.get_query(), "hello.");

    // Finishing composition and selecting backwards mustn't run another search.
    ui.set_searched("".into());
    ImeEditState::new("hello.".into(), 0, 5, -1, -1).apply(ui.window(), false);
    assert_eq!(ui.get_searched(), "");
    press(&ui, Key::Backspace);
    assert_eq!(ui.get_query(), ".");
}

#[test]
fn android_corrections_and_deletions_keep_the_caret_in_the_word() {
    let ui = shown_harness(900);
    click(&ui, &field(&ui, "Notes about this contact"));
    // The emoji occupies two UTF-16 units. The correction changes just the
    // last byte of a multibyte character, with unchanged text on both sides.
    for word in ["café", "cafè"] {
        let text = format!("😀 {word} later");
        let start = byte_offset_to_utf16_offset(&text, "😀 ".len()) as i32;
        let end = byte_offset_to_utf16_offset(&text, "😀 ".len() + word.len()) as i32;
        ImeEditState::new(text, end, end, start, end).apply(ui.window(), true);
    }
    press(&ui, ".");
    assert_eq!(ui.get_notes(), "😀 cafè. later");
    ImeEditState::new("😀 caf later".into(), 6, 6, -1, -1).apply(ui.window(), true);
    assert_eq!(ui.get_notes(), "😀 caf later");
    press(&ui, Key::Backspace);
    assert_eq!(ui.get_notes(), "😀 ca later");
}

/// Show a word that an input method is still at, as it does.
fn compose(ui: &SearchFieldsHarness, word: &str) {
    let event = InternalKeyEvent {
        event_type: KeyEventType::UpdateComposition,
        preedit_text: word.into(),
        ..InternalKeyEvent::default()
    };
    ui.window().dispatch_event(WindowEvent::internal(event));
}

/// Whether the field shows its hint, which is an element of its own.
fn hint_shows(ui: &SearchFieldsHarness, placeholder: &str) -> bool {
    let inner = WindowInner::from_pub(ui.window());
    ItemRc::new_root(inner.component())
        .visit_descendants(|item| {
            let text = |property| item.accessible_string_property(property);
            if text(AccessibleStringProperty::Label).as_deref() == Some(placeholder)
                && text(AccessibleStringProperty::Value).is_none()
                && item.is_visible()
            {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        })
        .is_some()
}

/// A word that an input method is still at stands where the hint was, although
/// the field's text doesn't have it yet.
#[test]
fn a_hint_makes_room_for_a_word_being_composed() {
    let ui = shown_harness(900);
    for placeholder in [
        "Search mail",
        "Find folder or label",
        "Notes about this contact",
    ] {
        click(&ui, &field(&ui, placeholder));
        assert!(hint_shows(&ui, placeholder));
        compose(&ui, "Spar");
        assert!(!hint_shows(&ui, placeholder), "{placeholder} stays");
        assert_eq!(shows(&ui, placeholder), "");
        compose(&ui, "");
        assert!(hint_shows(&ui, placeholder), "{placeholder} is gone");
    }
}

/// Whether the keyboard focus is on `item` or inside it.
fn focus_is_in(ui: &SearchFieldsHarness, item: &ItemRc) -> bool {
    let mut current = WindowInner::from_pub(ui.window())
        .focus_item
        .borrow()
        .upgrade();
    while let Some(focused) = current {
        if focused == *item {
            return true;
        }
        current = focused.parent_item(ParentItemTraversalMode::StopAtPopups);
    }
    false
}

#[test]
fn fields_follow_values_set_after_typing() {
    let ui = shown_harness(900);

    type_into(&ui, "Search mail", "invoice");
    assert_eq!(ui.get_query(), "invoice");
    assert_eq!(ui.get_searched(), "invoice");
    // Switching folder or account clears the query, and a saved search
    // fills it in.
    ui.set_query("".into());
    assert_eq!(shows(&ui, "Search mail"), "");
    ui.set_query("from:alice".into());
    assert_eq!(shows(&ui, "Search mail"), "from:alice");

    type_into(&ui, "Notes about this contact", "Met at the conference");
    assert_eq!(ui.get_notes(), "Met at the conference");
    // Opening another contact shows its notes.
    ui.set_notes("Prefers email".into());
    assert_eq!(shows(&ui, "Notes about this contact"), "Prefers email");
}

/// Screen readers say what a field is for, a longer text's field as much as a
/// search box.
#[test]
fn fields_are_named_by_their_placeholders() {
    let ui = shown_harness(900);
    for placeholder in [
        "Search mail",
        "Find folder or label",
        "Notes about this contact",
    ] {
        assert_eq!(
            field(&ui, placeholder)
                .accessible_string_property(AccessibleStringProperty::Label)
                .as_deref(),
            Some(placeholder)
        );
    }
}

/// The shown element with this accessible string, such as its id or label.
fn with_property(
    ui: &SearchFieldsHarness,
    property: AccessibleStringProperty,
    value: &str,
) -> Option<ItemRc> {
    let inner = WindowInner::from_pub(ui.window());
    ItemRc::new_root(inner.component()).visit_descendants(|item| {
        if item.is_visible() && item.accessible_string_property(property).as_deref() == Some(value)
        {
            ControlFlow::Break(item.clone())
        } else {
            ControlFlow::Continue(())
        }
    })
}

/// Whether no `visible: false` clip hides `item`, so assistive technology
/// and the pointer can reach it.
fn reachable(item: &ItemRc) -> bool {
    let mut current = Some(item.clone());
    while let Some(ancestor) = current {
        if let Some(clip) = ancestor.downcast::<Clip>() {
            let clip = clip.as_pin_ref();
            if clip.is_visibility_clip() && clip.clip() {
                return false;
            }
        }
        current = ancestor.parent_item(ParentItemTraversalMode::StopAtPopups);
    }
    true
}

fn is_button(item: &ItemRc) -> bool {
    item.supported_accessibility_actions()
        .contains(SupportedAccessibilityAction::Default)
}

/// The button with this accessible id, reachable or not.
fn button(ui: &SearchFieldsHarness, id: &str) -> Option<ItemRc> {
    with_property(ui, AccessibleStringProperty::Id, id).filter(is_button)
}

/// The button screen readers name `label`.
fn labelled_button(ui: &SearchFieldsHarness, label: &str) -> Option<ItemRc> {
    with_property(ui, AccessibleStringProperty::Label, label).filter(is_button)
}

#[test]
fn the_search_field_clears_with_its_button_once_it_has_text() {
    let ui = shown_harness(900);

    // An empty field has nothing to clear.
    assert!(button(&ui, "harness-clear-search-button").is_none());

    // Text set from elsewhere, as a saved search fills it in, offers it too.
    ui.set_query("from:alice".into());
    assert!(button(&ui, "harness-clear-search-button").is_some());
    ui.set_query("".into());
    assert!(button(&ui, "harness-clear-search-button").is_none());

    type_into(&ui, "Search mail", "invoice");
    let clear =
        button(&ui, "harness-clear-search-button").expect("the field offers a clear button");
    assert!(
        reachable(&clear),
        "the clear button is reachable while the field has text"
    );
    assert_eq!(
        clear
            .accessible_string_property(AccessibleStringProperty::Label)
            .as_deref(),
        Some("Clear search"),
        "screen readers hear what the button does"
    );

    // It sits inside the field, before the filter button, without covering it,
    // and the text stops before it.
    let filter = button(&ui, "harness-filter-button").expect("the toolbar has a filter button");
    let (_, clear_right) = horizontal_bounds(&clear);
    let (filter_left, _) = horizontal_bounds(&filter);
    assert!(
        clear_right <= filter_left,
        "the clear button ends at {clear_right}px, past the filter button's {filter_left}px"
    );
    assert_eq!(
        clear.geometry().width(),
        filter.geometry().width(),
        "both buttons are the same size"
    );
    let (_, editor_right) = horizontal_bounds(&field(&ui, "Search mail"));
    let (clear_left, _) = horizontal_bounds(&clear);
    assert!(
        editor_right <= clear_left,
        "the text ends at {editor_right}px, under the clear button at {clear_left}px"
    );

    // Assistive technology activating it empties the field and reaches the
    // callback the list searches on.
    clear.accessible_action(&AccessibilityAction::Default);
    assert_eq!(ui.get_query(), "");
    assert_eq!(ui.get_searched(), "");
    assert_eq!(shows(&ui, "Search mail"), "");
    // The button goes away with the text, so the field takes the focus for
    // the next search.
    assert!(ui.get_search_focused(), "the field has the focus");
    assert!(button(&ui, "harness-clear-search-button").is_none());
}

#[test]
fn a_click_on_the_clear_button_leaves_the_caret_in_the_field() {
    let ui = shown_harness(900);
    click(&ui, &field(&ui, "Search mail"));
    type_keys(&ui, "invoice");
    assert_eq!(ui.get_query(), "invoice");

    let clear = button(&ui, "harness-clear-search-button").expect("a clear button");
    click(&ui, &clear);
    assert_eq!(ui.get_query(), "");
    assert_eq!(
        ui.get_searched(),
        "",
        "the list hears that the field was cleared"
    );
    assert!(
        ui.get_search_focused(),
        "the click leaves the focus in the field"
    );

    // The next search can be typed at once.
    type_keys(&ui, "receipt");
    assert_eq!(ui.get_query(), "receipt");
    assert_eq!(ui.get_notes(), "");
}

#[test]
fn tab_goes_from_the_text_past_the_clear_button() {
    // Escape clears from the keyboard, so the button is not a Tab stop.
    let ui = shown_harness(900);
    click(&ui, &field(&ui, "Search mail"));
    type_keys(&ui, "invoice");
    assert!(button(&ui, "harness-clear-search-button").is_some());

    press(&ui, Key::Tab);
    let filter = button(&ui, "harness-filter-button").expect("the toolbar has a filter button");
    assert!(
        focus_is_in(&ui, &filter),
        "Tab moves on to the filter button"
    );
    assert_eq!(ui.get_query(), "invoice");
}

#[test]
fn escape_clears_the_search_before_the_page_gets_it() {
    let ui = shown_harness(900);
    click(&ui, &field(&ui, "Search mail"));
    type_keys(&ui, "invoice");

    press(&ui, Key::Escape);
    assert_eq!(ui.get_query(), "");
    assert_eq!(
        ui.get_searched(),
        "",
        "the list hears that the field was cleared"
    );
    assert_eq!(
        ui.get_page_escapes(),
        0,
        "the first Escape only clears the field"
    );
    assert!(ui.get_search_focused(), "the field keeps the focus");

    // An empty field passes Escape on, so the page can close.
    press(&ui, Key::Escape);
    assert_eq!(ui.get_page_escapes(), 1);
    assert!(ui.get_search_focused());
}

#[test]
fn a_narrow_search_field_still_offers_the_clear_button() {
    // A 198 px field, as Files' list has at its default width.
    let ui = shown_harness(240);
    type_into(&ui, "Search mail", "report");

    let clear = button(&ui, "harness-clear-search-button").expect("a clear button");
    let (editor_left, editor_right) = horizontal_bounds(&field(&ui, "Search mail"));
    let (clear_left, _) = horizontal_bounds(&clear);
    assert!(
        editor_right <= clear_left,
        "the text ends at {editor_right}px, under the clear button at {clear_left}px"
    );
    assert!(
        editor_right - editor_left >= 70.,
        "the text keeps {}px",
        editor_right - editor_left
    );
}

#[test]
fn the_sidebar_search_clears_the_same_way() {
    let ui = shown_harness(900);
    let folders = field(&ui, "Find folder or label");
    click(&ui, &folders);
    type_keys(&ui, "arch");
    assert_eq!(ui.get_folders(), "arch");

    let clear = labelled_button(&ui, "Clear folder filter").expect("a clear button");
    click(&ui, &clear);
    assert_eq!(ui.get_folders(), "");
    assert_eq!(ui.get_folders_searched(), "");
    assert!(
        focus_is_in(&ui, &folders),
        "the click leaves the focus in the field"
    );
    type_keys(&ui, "inbox");
    assert_eq!(ui.get_folders(), "inbox");

    press(&ui, Key::Escape);
    assert_eq!(ui.get_folders(), "");
    assert_eq!(ui.get_folders_searched(), "");
    assert_eq!(ui.get_page_escapes(), 0);
    press(&ui, Key::Escape);
    assert_eq!(ui.get_page_escapes(), 1);
}
