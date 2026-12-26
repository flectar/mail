//! The words agents use for a rule (#1020), as the rule tools take and give
//! them: the fields, comparisons and actions of the rule editor, and the
//! schemas that name them.

use crate::mail_rules::{FIELDS, ops};
use flectar_mail_core::models::{RuleField, RuleOp};
use serde_json::{Value, json};

/// The longest name of a rule an agent makes.
pub(super) const MAX_NAME_CHARS: usize = 200;
/// The longest text or pattern a condition of an agent's rule looks for.
pub(super) const MAX_VALUE_CHARS: usize = 1000;
/// The most conditions and actions an agent's rule has.
pub(super) const MAX_CONDITIONS: usize = 50;
pub(super) const MAX_ACTIONS: usize = 20;

pub(super) const ACTIONS: [&str; 9] = [
    "move",
    "label",
    "mark_read",
    "star",
    "archive",
    "trash",
    "junk",
    "show_in",
    "copy",
];

pub(super) fn field_word(field: RuleField) -> &'static str {
    match field {
        RuleField::From => "from",
        RuleField::To => "to",
        RuleField::Cc => "cc",
        RuleField::ToOrCc => "to_or_cc",
        RuleField::Subject => "subject",
        RuleField::MailingList => "mailing_list",
        RuleField::Size => "size",
        RuleField::Header => "header",
        RuleField::Body => "body",
        RuleField::Attachments => "attachments",
    }
}

pub(super) fn field(word: &str) -> Option<RuleField> {
    FIELDS.into_iter().find(|field| field_word(*field) == word)
}

pub(super) fn field_words() -> Vec<&'static str> {
    FIELDS.into_iter().map(field_word).collect()
}

pub(super) fn comparison_word(op: RuleOp, negate: bool) -> &'static str {
    match (op, negate) {
        (RuleOp::Contains, false) => "contains",
        (RuleOp::Contains, true) => "not_contains",
        (RuleOp::Is, false) => "is",
        (RuleOp::Is, true) => "is_not",
        (RuleOp::StartsWith, false) => "starts_with",
        (RuleOp::StartsWith, true) => "not_starts_with",
        (RuleOp::EndsWith, false) => "ends_with",
        (RuleOp::EndsWith, true) => "not_ends_with",
        (RuleOp::Matches, false) => "matches",
        (RuleOp::Matches, true) => "not_matches",
        (RuleOp::Exists, false) => "exists",
        (RuleOp::Exists, true) => "not_exists",
        (RuleOp::Over, false) => "over",
        (RuleOp::Over, true) => "not_over",
        (RuleOp::Under, false) => "under",
        (RuleOp::Under, true) => "not_under",
    }
}

/// The comparison `word` names for `field`, among those the editor offers,
/// so the user can open the rule there.
pub(super) fn comparison(field: RuleField, word: &str) -> Option<(RuleOp, bool)> {
    ops(field)
        .into_iter()
        .find(|(op, negate)| comparison_word(*op, *negate) == word)
}

pub(super) fn comparison_words(field: RuleField) -> Vec<&'static str> {
    ops(field)
        .into_iter()
        .map(|(op, negate)| comparison_word(op, negate))
        .collect()
}

fn every_comparison() -> Vec<&'static str> {
    let mut words = Vec::new();
    for word in FIELDS.into_iter().flat_map(comparison_words) {
        if !words.contains(&word) {
            words.push(word);
        }
    }
    words
}

fn rule_id() -> Value {
    json!({ "type": "integer", "description": "From list_rules." })
}

fn account_id() -> Value {
    json!({
        "type": "integer",
        "description": "The account whose new mail the rule sorts. Pass this or all_accounts.",
    })
}

fn all_accounts() -> Value {
    json!({
        "type": "boolean",
        "description": "true for a rule that sorts the mail of every account but the shared \
    mailboxes. It can't move or copy mail to a folder, since folders belong to one account.",
    })
}

fn match_words() -> Value {
    json!({
        "type": "string",
        "enum": ["all", "any"],
        "description": "Whether mail must meet all of the conditions or any one. A new rule \
    takes all unless given.",
    })
}

fn conditions() -> Value {
    json!({
        "type": "array",
        "minItems": 1,
        "maxItems": MAX_CONDITIONS,
        "items": {
            "type": "object",
            "properties": {
                "field": {
                    "type": "string",
                    "enum": field_words(),
                    "description": "from, to, cc and to_or_cc test an address or its name. \
    mailing_list tests the List-Id, size the size in KB, header the header that header names, body \
    the text, and attachments whether files are attached.",
                },
                "comparison": {
                    "type": "string",
                    "enum": every_comparison(),
                    "description": "size takes over and under. attachments takes exists and \
    not_exists. body takes contains, not_contains, matches and not_matches. The others take every \
    comparison of text, whatever its case, and mailing_list and header also take exists and \
    not_exists. matches looks for a regular expression.",
                },
                "value": {
                    "type": "string",
                    "maxLength": MAX_VALUE_CHARS,
                    "description": "The text or the regular expression, or the KB for size, such \
    as \"500\". Leave it out for exists and not_exists.",
                },
                "header": {
                    "type": "string",
                    "maxLength": 64,
                    "description": "Only for the field header: its name, such as X-Spam-Flag.",
                },
            },
            "required": ["field", "comparison"],
            "additionalProperties": false,
        },
    })
}

fn actions() -> Value {
    json!({
        "type": "array",
        "minItems": 1,
        "maxItems": MAX_ACTIONS,
        "description": "What happens to mail that matches. Only one of move, archive, trash and \
    junk, which take mail out of the Inbox and end the rules for it.",
        "items": {
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ACTIONS,
                    "description": "junk moves mail to Spam, and star flags it. show_in shows \
    the conversation under a category of the Inbox. copy works only for accounts that keep a \
    message in several folders (JMAP).",
                },
                "folder_id": {
                    "type": "integer",
                    "description": "For move and copy: a folder of the rule's account, without \
    a role, from list_folders.",
                },
                "label_id": {
                    "type": "integer",
                    "description": "For label: from list_labels.",
                },
                "category": {
                    "type": "string",
                    "description": "For show_in: important, other, or one of the categories \
    list_rules gives, such as label:3.",
                },
            },
            "required": ["action"],
            "additionalProperties": false,
        },
    })
}

fn name() -> Value {
    json!({ "type": "string", "minLength": 1, "maxLength": MAX_NAME_CHARS })
}

fn stop() -> Value {
    json!({
        "type": "boolean",
        "description": "true to keep the rules after this one from mail it matches.",
    })
}

pub(super) fn create_rule() -> Value {
    json!({
        "type": "object",
        "properties": {
            "name": name(),
            "account_id": account_id(),
            "all_accounts": all_accounts(),
            "match": match_words(),
            "conditions": conditions(),
            "actions": actions(),
            "stop": stop(),
        },
        "required": ["name", "conditions", "actions"],
        "additionalProperties": false,
    })
}

pub(super) fn update_rule() -> Value {
    json!({
        "type": "object",
        "properties": {
            "rule_id": rule_id(),
            "name": name(),
            "account_id": account_id(),
            "all_accounts": all_accounts(),
            "match": match_words(),
            "conditions": conditions(),
            "actions": actions(),
            "stop": stop(),
        },
        "required": ["rule_id"],
        "additionalProperties": false,
    })
}

pub(super) fn preview_rule() -> Value {
    json!({
        "type": "object",
        "properties": {
            "rule_id": {
                "type": "integer",
                "description": "A rule from list_rules, or leave it out and pass conditions.",
            },
            "account_id": account_id(),
            "all_accounts": all_accounts(),
            "match": match_words(),
            "conditions": conditions(),
        },
        "additionalProperties": false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_schemas_name_each_field_comparison_and_action_of_the_editor() {
        let schema = create_rule();
        let condition = &schema["properties"]["conditions"]["items"]["properties"];
        assert_eq!(
            condition["field"]["enum"],
            json!([
                "from",
                "to",
                "cc",
                "to_or_cc",
                "subject",
                "mailing_list",
                "size",
                "header",
                "body",
                "attachments"
            ])
        );
        assert_eq!(
            condition["comparison"]["enum"],
            json!([
                "contains",
                "not_contains",
                "is",
                "is_not",
                "starts_with",
                "ends_with",
                "matches",
                "not_matches",
                "exists",
                "not_exists",
                "over",
                "under"
            ])
        );
        for offered in FIELDS {
            assert_eq!(field(field_word(offered)), Some(offered));
            for (op, negate) in ops(offered) {
                assert!(flectar_mail_core::rules::op_fits(offered, op));
                assert_eq!(
                    comparison(offered, comparison_word(op, negate)),
                    Some((op, negate))
                );
            }
        }
        assert_eq!(comparison(RuleField::Size, "contains"), None);
        // The editor does not offer it, so it would show another rule.
        assert_eq!(comparison(RuleField::From, "not_starts_with"), None);
    }
}
