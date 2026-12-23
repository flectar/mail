//! What an alert of the system's says and which buttons it has. Nothing here
//! needs an Apple system, so tests/system_menus.rs checks it on any.

use crate::AlertRequest;

/// The answers, as `SystemAlert` has them.
#[allow(dead_code, reason = "only AppKit takes an alert away by itself")]
pub(super) const NONE: i32 = -1;
pub(super) const CANCEL: i32 = 0;
pub(super) const ALTERNATIVE: i32 = 1;
pub(super) const CONFIRM: i32 = 2;

/// What the question says after its title.
pub(super) fn message(request: &AlertRequest) -> String {
    [&request.subject, &request.description, &request.detail]
        .into_iter()
        .map(|text| text.as_str())
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// A button of an alert.
pub(super) struct Button<'a> {
    pub(super) answer: i32,
    pub(super) label: &'a str,
    pub(super) destructive: bool,
    /// Return presses it.
    pub(super) preferred: bool,
}

/// The buttons from the most to the least prominent, as the systems want them,
/// but for the one that cancels. Return presses the first one, and none where
/// that one destroys something or asks for care, so that people read the
/// question
/// (<https://developer.apple.com/design/human-interface-guidelines/alerts>).
pub(super) fn buttons(request: &AlertRequest) -> Vec<Button<'_>> {
    let confirm = Button {
        answer: CONFIRM,
        label: &request.confirm_label,
        destructive: request.destructive,
        preferred: !request.alternative_first && !request.destructive && !request.safe_default,
    };
    let alternative = Button {
        answer: ALTERNATIVE,
        label: &request.alternative_label,
        destructive: false,
        preferred: request.alternative_first,
    };
    let mut buttons = vec![confirm];
    if !alternative.label.is_empty() {
        let place = usize::from(!request.alternative_first);
        buttons.insert(place, alternative);
    }
    buttons
}
