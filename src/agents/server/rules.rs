//! The rules that sort mail, for agents (#1020). An agent sees the rules of
//! the accounts it can read, and can count the mail a rule matches. A rule it
//! writes opens in the rule editor, and is stored only when the user saves it
//! there. The user's own filters on a mail server stay out of it.

use super::{
    Answer, Arguments, Changes, Failure, NOT_SHARED, Scope, between_markers, message_count,
    one_line, turned_off,
};
use crate::agents::{
    RuleReviewAnswer, request_rule_review,
    rule_words::{
        ACTIONS, MAX_ACTIONS, MAX_CONDITIONS, MAX_NAME_CHARS, MAX_VALUE_CHARS, comparison,
        comparison_word, comparison_words, field, field_word, field_words,
    },
};
use flectar_mail_core::{
    Core,
    ai::clean_untrusted,
    models::{
        AgentAccess, Label, MailProtocol, MailRule, RuleAction, RuleCondition, RuleField,
        RuleHereWhy, RuleOp, ServerRules, ServerRulesState, roles,
    },
    rules::{files_away, is_valid_header_name, is_valid_pattern},
};
use serde_json::{Map, Value, json};

fn failed<T>(text: impl Into<String>) -> Result<T, Failure> {
    Err(Failure::Failed(text.into()))
}

fn refused<T>(text: impl Into<String>) -> Result<T, Failure> {
    Err(Failure::Refused(text.into()))
}

/// Whether agents may see `rule`: one for an account they can read, or for
/// every account when they can read them all. A rule that names a folder
/// they cannot read would tell them of it, so it stays out. So does one
/// whose folder is gone, which may be a folder the user hid.
fn shows_rule(scope: &Scope, rule: &MailRule) -> bool {
    let shows_account = match rule.account_id {
        Some(account_id) => scope.account(account_id).is_some(),
        None => scope.every_account,
    };
    shows_account
        && rule
            .actions
            .iter()
            .filter_map(folder_of)
            .all(|folder_id| scope.folder(folder_id).is_some())
}

/// The folder `action` names, if it names one.
fn folder_of(action: &RuleAction) -> Option<i64> {
    match action {
        RuleAction::Move { folder } | RuleAction::Copy { folder } => Some(*folder),
        _ => None,
    }
}

/// The rule `rule_id`. A hidden one gets the same answer as one that is not
/// there, so agents do not learn of it.
async fn visible_rule(core: &Core, scope: &Scope, rule_id: i64) -> Result<MailRule, Failure> {
    core.mail_rules()
        .await?
        .into_iter()
        .find(|rule| rule.id == rule_id && shows_rule(scope, rule))
        .ok_or_else(|| {
            Failure::Refused(format!(
                "There's no rule {rule_id} agents can read. list_rules gives those there are."
            ))
        })
}

/// Checks that the rule editor can show `rule` as it is, with places agents
/// may name. The folders of `before`, the rule it changes, can stay.
fn check(
    scope: &Scope,
    labels: &[Label],
    rule: &MailRule,
    before: Option<&MailRule>,
) -> Result<(), Failure> {
    let account = match rule.account_id {
        Some(account_id) => match scope.account(account_id) {
            Some(account) if account.protocol == MailProtocol::Local => {
                return failed("Mail on this device doesn't arrive, so rules can't sort it.");
            }
            Some(account) => Some(account),
            None => return refused(NOT_SHARED),
        },
        None if !scope.every_account => {
            return refused(
                "Agents can write a rule for every account only when they can read every \
                 account. Pass the account_id of one from list_accounts.",
            );
        }
        None if sorted_accounts(scope, rule).is_empty() => {
            return failed("There's no email account for a rule to sort.");
        }
        None => None,
    };
    for (index, action) in rule.actions.iter().enumerate() {
        let number = index + 1;
        match action {
            RuleAction::Move { folder: folder_id } | RuleAction::Copy { folder: folder_id } => {
                let Some(account) = account else {
                    return failed(format!(
                        "Action {number}: folders belong to one account, so only a rule with an \
                         account_id can move or copy mail."
                    ));
                };
                let Some(folder) = scope
                    .folder(*folder_id)
                    .filter(|folder| folder.account_id == account.id)
                else {
                    return refused(format!(
                        "Action {number}: folder {folder_id} isn't one of account {} that agents \
                         can read. Use one from list_folders.",
                        account.id
                    ));
                };
                if folder.role.is_some() {
                    return failed(format!(
                        "Action {number}: a rule moves or copies mail only to a folder without a \
                         role. Use the action archive, trash or junk for those places."
                    ));
                }
                let had = before.is_some_and(|rule| {
                    rule.actions.iter().any(|a| folder_of(a) == Some(folder.id))
                });
                if !had && !scope.owns(folder.id) {
                    return refused(format!(
                        "Action {number}: agents' rules file mail only in an account's own \
                         folders, and folder {folder_id} may be one other people share. The user \
                         can make that rule in Flectar Mail."
                    ));
                }
                if matches!(action, RuleAction::Copy { .. })
                    && account.protocol != MailProtocol::Jmap
                {
                    return failed(format!(
                        "Action {number}: this account keeps each message in one folder, so it \
                         can't copy mail. Use move."
                    ));
                }
            }
            RuleAction::Label { label: label_id } => {
                let usable = labels.iter().any(|label| {
                    label.id == *label_id
                        && !label.is_auto
                        && (label.owner_account_id.is_none()
                            || label.owner_account_id == rule.account_id)
                });
                if !usable {
                    return failed(format!(
                        "Action {number}: there's no label {label_id} this rule can add. Use one \
                         from list_labels that belongs to its account or to none. For a \
                         category, use show_in."
                    ));
                }
            }
            RuleAction::ShowIn { tab } => {
                if !categories(labels).iter().any(|(key, _)| key == tab) {
                    return failed(format!(
                        "Action {number}: category must be important, other or another one \
                         list_rules gives."
                    ));
                }
            }
            RuleAction::MarkRead
            | RuleAction::Star
            | RuleAction::Archive
            | RuleAction::Trash
            | RuleAction::Junk => {}
        }
    }
    let count = |of: fn(&RuleAction) -> bool| rule.actions.iter().filter(|a| of(a)).count();
    if count(files_away) > 1 {
        return failed("A rule takes only one of move, archive, trash and junk.");
    }
    if count(|action| matches!(action, RuleAction::ShowIn { .. })) > 1 {
        return failed("A rule takes show_in only once.");
    }
    Ok(())
}

/// The Inbox's categories a rule can show mail in, by key, with their names.
fn categories(labels: &[Label]) -> Vec<(String, String)> {
    let mut categories = vec![
        ("important".to_owned(), "Important".to_owned()),
        ("other".to_owned(), "Other".to_owned()),
    ];
    categories.extend(
        labels
            .iter()
            .filter(|label| label.is_auto)
            .map(|label| (format!("label:{}", label.id), one_line(&label.name))),
    );
    categories
}

// What agents pass.

/// The arguments or fields `given` holds. One that is null is left out, as
/// [`Arguments`] reads it.
fn given_keys(given: &Map<String, Value>) -> impl Iterator<Item = &str> {
    given
        .iter()
        .filter(|(_, value)| !value.is_null())
        .map(|(key, _)| key.as_str())
}

/// Fails on an argument or field `known` does not name. Left out in silence,
/// one that turns a condition around would make another rule.
fn only_known(what: &str, given: &Map<String, Value>, known: &[&str]) -> Result<(), Failure> {
    match given_keys(given).find(|key| !known.contains(key)) {
        Some(key) => failed(format!(
            "{what} takes no {}. It takes {}.",
            one_line(key),
            known.join(", ")
        )),
        None => Ok(()),
    }
}

/// One line of text the user can read whole in the editor.
fn line(name: &str, text: &str, longest: usize) -> Result<String, Failure> {
    if text.chars().count() > longest {
        return failed(format!("{name} takes {longest} characters at most."));
    }
    if text
        .chars()
        .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
    {
        return failed(format!("{name} must be one line."));
    }
    if clean_untrusted(text) != text {
        return failed(format!(
            "{name} holds invisible characters, which the user couldn't check."
        ));
    }
    Ok(text.to_owned())
}

fn rule_name(arguments: Arguments<'_>) -> Result<Option<String>, Failure> {
    let Some(name) = arguments.string("name")? else {
        return Ok(None);
    };
    let name = line("name", name.trim(), MAX_NAME_CHARS)?;
    if name.is_empty() {
        return failed("name is empty.");
    }
    Ok(Some(name))
}

/// Whose mail the rule sorts: `Some(None)` for every account's, and `None`
/// when the agent does not say.
fn sorted_account(arguments: Arguments<'_>) -> Result<Option<Option<i64>>, Failure> {
    match (
        arguments.integer("account_id")?,
        arguments.boolean("all_accounts")?,
    ) {
        (Some(_), true) => failed("Pass account_id or all_accounts, not both."),
        (Some(account_id), false) => Ok(Some(Some(account_id))),
        (None, true) => Ok(Some(None)),
        (None, false) => Ok(None),
    }
}

fn required_account(arguments: Arguments<'_>) -> Result<Option<i64>, Failure> {
    sorted_account(arguments)?.ok_or_else(|| {
        Failure::Failed("Pass account_id, or all_accounts as true for every account.".into())
    })
}

fn match_all(arguments: Arguments<'_>) -> Result<Option<bool>, Failure> {
    match arguments.string("match")? {
        None => Ok(None),
        Some("all") => Ok(Some(true)),
        Some("any") => Ok(Some(false)),
        Some(_) => failed("match must be all or any."),
    }
}

/// What `read` makes of each object in the list `name`, which holds 1 to
/// `most`. `None` when the list is left out.
fn each<T>(
    arguments: Arguments<'_>,
    name: &str,
    most: usize,
    read: fn(usize, &Map<String, Value>) -> Result<T, Failure>,
) -> Result<Option<Vec<T>>, Failure> {
    let wrong = || Failure::Failed(format!("{name} must be a list of 1 to {most} objects."));
    match arguments.0.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(list)) if (1..=most).contains(&list.len()) => list
            .iter()
            .enumerate()
            .map(|(index, item)| read(index + 1, item.as_object().ok_or_else(wrong)?))
            .collect::<Result<Vec<_>, _>>()
            .map(Some),
        Some(_) => Err(wrong()),
    }
}

fn conditions(arguments: Arguments<'_>) -> Result<Option<Vec<RuleCondition>>, Failure> {
    each(arguments, "conditions", MAX_CONDITIONS, condition)
}

fn condition(number: usize, given: &Map<String, Value>) -> Result<RuleCondition, Failure> {
    let what = format!("Condition {number}");
    only_known(&what, given, &["field", "comparison", "value", "header"])?;
    let given = Arguments(given);
    let Some(field) = given.string("field")?.and_then(field) else {
        return failed(format!(
            "{what}: field must be one of {}.",
            field_words().join(", ")
        ));
    };
    let Some((op, negate)) = given
        .string("comparison")?
        .and_then(|word| comparison(field, word))
    else {
        return failed(format!(
            "{what}: the comparison for {} must be one of {}.",
            field_word(field),
            comparison_words(field).join(", ")
        ));
    };
    let header = given.string("header")?.unwrap_or_default().trim();
    if field == RuleField::Header {
        if !is_valid_header_name(header) {
            return failed(format!(
                "{what}: header must name a header, such as X-Spam-Flag."
            ));
        }
    } else if !header.is_empty() {
        return failed(format!("{what}: only the field header takes a header."));
    }
    // A size comes as a number too.
    let value = match given.0.get("value") {
        Some(Value::Number(number)) if field == RuleField::Size => number.to_string(),
        _ => given.string("value")?.unwrap_or_default().to_owned(),
    };
    // Spaces can matter in a pattern, so it is kept as written, as in the
    // editor.
    let value = match op {
        RuleOp::Matches => value.as_str(),
        _ => value.trim(),
    };
    let value = line(&format!("{what}: value"), value, MAX_VALUE_CHARS)?;
    match op {
        RuleOp::Exists if !value.is_empty() => {
            return failed(format!(
                "{what}: {} takes no value.",
                comparison_word(op, negate)
            ));
        }
        RuleOp::Exists => {}
        RuleOp::Over | RuleOp::Under => {
            if value.parse::<u32>().is_err() {
                return failed(format!("{what}: value must be a size in KB, such as 500."));
            }
        }
        RuleOp::Matches => {
            if value.trim().is_empty() || !is_valid_pattern(&value) {
                return failed(format!(
                    "{what}: value isn't a regular expression Flectar Mail can use. It takes no \
                     look-around and no backreferences."
                ));
            }
        }
        _ => {
            if value.is_empty() {
                return failed(format!("{what}: value must say what to look for."));
            }
        }
    }
    Ok(RuleCondition {
        field,
        header: header.to_owned(),
        op,
        value,
        negate,
    })
}

fn actions(arguments: Arguments<'_>) -> Result<Option<Vec<RuleAction>>, Failure> {
    each(arguments, "actions", MAX_ACTIONS, action)
}

fn action(number: usize, given: &Map<String, Value>) -> Result<RuleAction, Failure> {
    let what = format!("Action {number}");
    let fields = Arguments(given);
    let word = fields.string("action")?.unwrap_or_default();
    let id = |name: &str| {
        fields
            .integer(name)?
            .ok_or_else(|| Failure::Failed(format!("{what}: {word} needs {name}.")))
    };
    let (action, target) = match word {
        "move" => {
            let folder = id("folder_id")?;
            (RuleAction::Move { folder }, Some("folder_id"))
        }
        "copy" => {
            let folder = id("folder_id")?;
            (RuleAction::Copy { folder }, Some("folder_id"))
        }
        "label" => {
            let label = id("label_id")?;
            (RuleAction::Label { label }, Some("label_id"))
        }
        "show_in" => {
            let tab = fields
                .string("category")?
                .ok_or_else(|| Failure::Failed(format!("{what}: show_in needs category.")))?
                .to_owned();
            (RuleAction::ShowIn { tab }, Some("category"))
        }
        "mark_read" => (RuleAction::MarkRead, None),
        "star" => (RuleAction::Star, None),
        "archive" => (RuleAction::Archive, None),
        "trash" => (RuleAction::Trash, None),
        "junk" => (RuleAction::Junk, None),
        _ => {
            return failed(format!(
                "{what}: action must be one of {}.",
                ACTIONS.join(", ")
            ));
        }
    };
    let mut known = vec!["action"];
    known.extend(target);
    only_known(&format!("{what}: {word}"), given, &known)?;
    Ok(action)
}

// What agents read.

/// The value of `condition` as agents read it: cleaned, though a pattern
/// keeps the spaces around it.
fn shown(condition: &RuleCondition) -> String {
    let clean = one_line(&condition.value);
    if condition.op == RuleOp::Matches && clean == condition.value.trim_matches(' ') {
        condition.value.clone()
    } else {
        clean
    }
}

/// `given`, with each condition of `before` that came back as agents read it
/// as it is there: what was cleaned away for agents stays in the rule.
fn kept(before: &[RuleCondition], given: Vec<RuleCondition>) -> Vec<RuleCondition> {
    given
        .into_iter()
        .map(|given| {
            before
                .iter()
                .find(|condition| {
                    given
                        == RuleCondition {
                            header: one_line(&condition.header),
                            value: shown(condition),
                            ..(*condition).clone()
                        }
                })
                .cloned()
                .unwrap_or(given)
        })
        .collect()
}

/// Where an account runs `rule`: "server", "app" with why, or "off".
fn place(rule: &MailRule, server: Option<&ServerRules>) -> (&'static str, Option<&'static str>) {
    if !rule.enabled {
        return ("off", None);
    }
    let Some(server) = server else {
        return (
            "app",
            Some("Flectar Mail hasn't checked yet whether the server runs rules"),
        );
    };
    let why = match &server.state {
        ServerRulesState::Runs if server.on_server.contains(&rule.id) => return ("server", None),
        ServerRulesState::Runs => server
            .here
            .iter()
            .find(|here| here.rule_id == rule.id)
            .map_or("it isn't on the server yet", |here| here_why(here.why)),
        ServerRulesState::Unavailable => "the server can't run rules",
        ServerRulesState::Failed(_) => {
            "the server didn't take the rules, and Settings, Rules tells the user why"
        }
        ServerRulesState::Allow
        | ServerRulesState::Changed
        | ServerRulesState::Others
        | ServerRulesState::RunBefore(_)
        | ServerRulesState::Edited
        | ServerRulesState::Alongside => {
            "only the user can let the server run it, in Flectar Mail, in Settings, Rules"
        }
    };
    ("app", Some(why))
}

/// Why the server doesn't run a rule. That can lie in another rule, which
/// agents may not see, so those reasons read as one that lies in this rule.
fn here_why(why: RuleHereWhy) -> &'static str {
    match why {
        RuleHereWhy::Pattern => "the server can't look for patterns as Flectar Mail does",
        RuleHereWhy::Attachments => "the server can't tell attachments as Flectar Mail does",
        RuleHereWhy::Case => "the server can't ignore the case of this text",
        RuleHereWhy::Name => {
            "the server can't compare names, only addresses, such as @example.com with its @"
        }
        RuleHereWhy::Folder => "the server can't file mail into one of its folders",
        RuleHereWhy::Label => "the server can't keep one of its labels",
        RuleHereWhy::Unsupported | RuleHereWhy::After | RuleHereWhy::Order => {
            "the server can't run it as Flectar Mail does"
        }
        RuleHereWhy::Text => "the server doesn't compare text as Flectar Mail does",
        RuleHereWhy::Address => "the server only compares whole addresses in From, or in To or Cc",
        RuleHereWhy::Combined => "the server can't combine its conditions as Flectar Mail does",
        RuleHereWhy::Size => "the server measures message size another way",
    }
}

/// The accounts agents can read whose arriving mail `rule` sorts. Only its
/// own rules sort a shared mailbox.
fn sorted_accounts(scope: &Scope, rule: &MailRule) -> Vec<i64> {
    scope
        .accounts
        .iter()
        .filter(|account| account.protocol != MailProtocol::Local)
        .filter(|account| match rule.account_id {
            Some(account_id) => account_id == account.id,
            None => !account.shared,
        })
        .map(|account| account.id)
        .collect()
}

/// Where `rule` runs for each account it sorts.
fn places(
    scope: &Scope,
    servers: &[ServerRules],
    rule: &MailRule,
) -> Vec<(i64, &'static str, Option<&'static str>)> {
    sorted_accounts(scope, rule)
        .into_iter()
        .map(|account_id| {
            let server = servers
                .iter()
                .find(|server| server.account_id == account_id);
            let (place, why) = place(rule, server);
            (account_id, place, why)
        })
        .collect()
}

/// What keeps `rule` from running as written, as Settings marks it. The
/// folders of a rule agents may see are there.
fn problem(labels: &[Label], rule: &MailRule) -> Option<&'static str> {
    rule.actions.iter().find_map(|action| match action {
        RuleAction::Label { label } => {
            (!labels.iter().any(|known| known.id == *label)).then_some("its label is gone")
        }
        RuleAction::ShowIn { tab } => (!categories(labels).iter().any(|(key, _)| key == tab))
            .then_some("its category is gone"),
        _ => None,
    })
}

/// `rule` as data, in the words the tools that write a rule take.
fn rule_json(scope: &Scope, labels: &[Label], servers: &[ServerRules], rule: &MailRule) -> Value {
    let conditions = rule
        .conditions
        .iter()
        .map(|condition| {
            let mut given = json!({
                "field": field_word(condition.field),
                "comparison": comparison_word(condition.op, condition.negate),
            });
            if condition.field == RuleField::Header {
                given["header"] = one_line(&condition.header).into();
            }
            if condition.op != RuleOp::Exists {
                given["value"] = shown(condition).into();
            }
            given
        })
        .collect::<Vec<_>>();
    let actions = rule
        .actions
        .iter()
        .map(|action| match action {
            RuleAction::Move { folder } => json!({ "action": "move", "folder_id": folder }),
            RuleAction::Copy { folder } => json!({ "action": "copy", "folder_id": folder }),
            RuleAction::Label { label } => json!({ "action": "label", "label_id": label }),
            RuleAction::MarkRead => json!({ "action": "mark_read" }),
            RuleAction::Star => json!({ "action": "star" }),
            RuleAction::Archive => json!({ "action": "archive" }),
            RuleAction::Trash => json!({ "action": "trash" }),
            RuleAction::Junk => json!({ "action": "junk" }),
            RuleAction::ShowIn { tab } => {
                json!({ "action": "show_in", "category": one_line(tab) })
            }
        })
        .collect::<Vec<_>>();
    json!({
        "id": rule.id,
        "name": one_line(&rule.name),
        "enabled": rule.enabled,
        "account_id": rule.account_id,
        "all_accounts": rule.account_id.is_none(),
        "match": if rule.match_all { "all" } else { "any" },
        "conditions": conditions,
        "actions": actions,
        "stop": rule.stop,
        "problem": problem(labels, rule),
        "runs": places(scope, servers, rule)
            .into_iter()
            .map(|(account_id, place, why)| {
                json!({ "account_id": account_id, "where": place, "why": why })
            })
            .collect::<Vec<_>>(),
    })
}

/// `rule` for an agent to read, in lines of their own.
fn rule_text(scope: &Scope, labels: &[Label], servers: &[ServerRules], rule: &MailRule) -> String {
    let conditions = rule
        .conditions
        .iter()
        .map(|condition| {
            let mut words = vec![field_word(condition.field).to_owned()];
            if condition.field == RuleField::Header {
                words.push(one_line(&condition.header));
            }
            words.push(comparison_word(condition.op, condition.negate).to_owned());
            if condition.op != RuleOp::Exists {
                words.push(format!("\"{}\"", shown(condition)));
            }
            words.join(" ")
        })
        .collect::<Vec<_>>()
        .join(if rule.match_all { " and " } else { " or " });
    let folder = |folder_id: i64| match scope.folder(folder_id) {
        Some(folder) => format!("folder {folder_id} ({})", one_line(&folder.display_name)),
        None => format!("folder {folder_id}"),
    };
    let actions = rule
        .actions
        .iter()
        .map(|action| match action {
            RuleAction::Move { folder: id } => format!("move to {}", folder(*id)),
            RuleAction::Copy { folder: id } => format!("copy to {}", folder(*id)),
            RuleAction::Label { label: id } => match labels.iter().find(|label| label.id == *id) {
                Some(label) => format!("label {id} ({})", one_line(&label.name)),
                None => "a label that is gone".to_owned(),
            },
            RuleAction::MarkRead => "mark_read".to_owned(),
            RuleAction::Star => "star".to_owned(),
            RuleAction::Archive => "archive".to_owned(),
            RuleAction::Trash => "trash".to_owned(),
            RuleAction::Junk => "junk".to_owned(),
            RuleAction::ShowIn { tab } => {
                match categories(labels).into_iter().find(|(key, _)| key == tab) {
                    Some((key, name)) => format!("show_in {key} ({name})"),
                    None => "show_in a category that is gone".to_owned(),
                }
            }
        })
        .collect::<Vec<_>>()
        .join(", ");
    let mut lines = vec![
        format!(
            "Rule {}: {} ({}, {})",
            rule.id,
            one_line(&rule.name),
            match rule.account_id {
                Some(account_id) => format!("account {account_id}"),
                None => "every account".to_owned(),
            },
            if rule.enabled { "on" } else { "off" },
        ),
        format!("If: {conditions}"),
        format!(
            "Then: {actions}{}",
            if rule.stop {
                ", and stop the rules after it"
            } else {
                ""
            }
        ),
    ];
    for (account_id, place, why) in places(scope, servers, rule) {
        match (place, why) {
            ("server", _) => lines.push(format!(
                "Runs for account {account_id} on the server, also while Flectar Mail is closed"
            )),
            (_, Some(why)) => lines.push(format!(
                "Runs for account {account_id} only in the app, as {why}"
            )),
            _ => {}
        }
    }
    lines.join("\n")
}

// The tools.

pub(super) async fn list_rules(core: &Core, scope: &Scope) -> Result<Answer, Failure> {
    let rules = core.mail_rules().await?;
    let visible = rules
        .iter()
        .filter(|rule| shows_rule(scope, rule))
        .collect::<Vec<_>>();
    let labels = core.list_labels().await?;
    let servers = core.server_rules().await?;
    let list = if visible.is_empty() {
        "There are no rules agents can read.".to_owned()
    } else {
        // "Create rule…" names a rule after a sender, so its words can be
        // anyone's.
        between_markers(
            "holds the user's rules, whose names and words can come from email",
            &visible
                .iter()
                .map(|rule| rule_text(scope, &labels, &servers, rule))
                .collect::<Vec<_>>()
                .join("\n\n"),
        )
    };
    let categories = categories(&labels);
    Ok(Answer {
        text: format!(
            "{list}\n\nCategories for show_in: {}.",
            categories
                .iter()
                .map(|(key, name)| format!("{key} ({name})"))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        structured: json!({
            "rules": visible
                .iter()
                .map(|rule| rule_json(scope, &labels, &servers, rule))
                .collect::<Vec<_>>(),
            "categories": categories
                .iter()
                .map(|(key, name)| json!({ "category": key, "name": name }))
                .collect::<Vec<_>>(),
        }),
        account_id: None,
        folder_id: None,
        items: visible.len(),
        changes: Changes::NONE,
    })
}

pub(super) async fn preview_rule(
    core: &Core,
    scope: &Scope,
    arguments: Arguments<'_>,
) -> Result<Answer, Failure> {
    only_known(
        "preview_rule",
        arguments.0,
        &[
            "rule_id",
            "account_id",
            "all_accounts",
            "match",
            "conditions",
        ],
    )?;
    let rule = match (arguments.integer("rule_id")?, conditions(arguments)?) {
        (Some(rule_id), None) if given_keys(arguments.0).count() == 1 => {
            visible_rule(core, scope, rule_id).await?
        }
        (None, Some(conditions)) => MailRule {
            id: 0,
            account_id: required_account(arguments)?,
            name: "Preview".into(),
            enabled: true,
            match_all: match_all(arguments)?.unwrap_or(true),
            conditions,
            actions: Vec::new(),
            stop: false,
        },
        _ => {
            return failed(
                "Pass only a rule_id, or conditions with an account_id or all_accounts.",
            );
        }
    };
    // The actions do not matter for the count.
    let rule = MailRule {
        actions: vec![RuleAction::MarkRead],
        ..rule
    };
    check(scope, &[], &rule, None)?;
    let accounts = sorted_accounts(scope, &rule);
    let reads_an_inbox = scope.folders.iter().any(|folder| {
        folder.role.as_deref() == Some(roles::INBOX) && accounts.contains(&folder.account_id)
    });
    if !reads_an_inbox {
        return refused(NOT_SHARED);
    }
    let account_id = rule.account_id;
    let found = core.agent_rule_matches(rule, scope.readable()).await?;
    let matches = found.message_ids.len();
    let unknown = match found.unknown {
        0 => String::new(),
        unknown => format!(
            " It can't tell about {} yet, since a part it looks at isn't downloaded.",
            message_count(unknown)
        ),
    };
    Ok(Answer {
        text: format!(
            "It matches {} agents can read in the Inbox now.{unknown}",
            message_count(matches)
        ),
        structured: json!({ "matches": matches, "unknown": found.unknown }),
        account_id,
        folder_id: None,
        items: matches,
        changes: Changes::NONE,
    })
}

pub(super) async fn create_rule(
    core: &Core,
    access: &AgentAccess,
    scope: &Scope,
    arguments: Arguments<'_>,
    agent: &str,
) -> Result<Answer, Failure> {
    allowed(access)?;
    only_known(
        "create_rule",
        arguments.0,
        &[
            "name",
            "account_id",
            "all_accounts",
            "match",
            "conditions",
            "actions",
            "stop",
        ],
    )?;
    let missing = |name: &str| Failure::Failed(format!("{name} is missing."));
    let rule = MailRule {
        id: 0,
        account_id: required_account(arguments)?,
        name: rule_name(arguments)?.ok_or_else(|| missing("name"))?,
        enabled: true,
        match_all: match_all(arguments)?.unwrap_or(true),
        conditions: conditions(arguments)?.ok_or_else(|| missing("conditions"))?,
        actions: actions(arguments)?.ok_or_else(|| missing("actions"))?,
        stop: arguments.boolean("stop")?,
    };
    check(scope, &core.list_labels().await?, &rule, None)?;
    ask_user(
        rule,
        agent,
        "Opened the new rule in Flectar Mail for the user to check. It's made only if they save \
         it themselves."
            .to_owned(),
    )
    .await
}

pub(super) async fn update_rule(
    core: &Core,
    access: &AgentAccess,
    scope: &Scope,
    arguments: Arguments<'_>,
    agent: &str,
) -> Result<Answer, Failure> {
    allowed(access)?;
    only_known(
        "update_rule",
        arguments.0,
        &[
            "rule_id",
            "name",
            "account_id",
            "all_accounts",
            "match",
            "conditions",
            "actions",
            "stop",
        ],
    )?;
    let rule_id = arguments.required_integer("rule_id")?;
    let before = visible_rule(core, scope, rule_id).await?;
    let rule = MailRule {
        id: before.id,
        account_id: sorted_account(arguments)?.unwrap_or(before.account_id),
        // A name that came back as agents read it is the one it had.
        name: rule_name(arguments)?
            .filter(|name| *name != one_line(&before.name))
            .unwrap_or_else(|| before.name.clone()),
        enabled: before.enabled,
        match_all: match_all(arguments)?.unwrap_or(before.match_all),
        conditions: conditions(arguments)?.map_or_else(
            || before.conditions.clone(),
            |given| kept(&before.conditions, given),
        ),
        actions: actions(arguments)?.unwrap_or_else(|| before.actions.clone()),
        stop: arguments.optional_boolean("stop")?.unwrap_or(before.stop),
    };
    if rule == before {
        return failed(format!(
            "Rule {rule_id} is like that already. Pass what to change, such as name, conditions \
             or actions."
        ));
    }
    check(scope, &core.list_labels().await?, &rule, Some(&before))?;
    ask_user(
        rule,
        agent,
        format!(
            "Opened rule {rule_id} in Flectar Mail, as you'd change it, for the user to check. It \
             stays as it was unless they save it themselves."
        ),
    )
    .await
}

fn allowed(access: &AgentAccess) -> Result<(), Failure> {
    if access.can_write_rules {
        Ok(())
    } else {
        refused(turned_off("Writing rules"))
    }
}

/// Opens `rule` in the rule editor for the user to save or not, and tells
/// the agent `opened`.
async fn ask_user(rule: MailRule, agent: &str, opened: String) -> Result<Answer, Failure> {
    let account_id = rule.account_id;
    let rule_id = (rule.id != 0).then_some(rule.id);
    match request_rule_review(rule, agent.to_owned()).await {
        RuleReviewAnswer::Opened => Ok(Answer {
            text: opened,
            structured: json!({ "rule_id": rule_id, "status": "waiting_for_user" }),
            account_id,
            folder_id: None,
            items: 1,
            changes: Changes::NONE,
        }),
        RuleReviewAnswer::Busy => failed(
            "The user has another rule or a dialog open in Flectar Mail, which stays as it is, so \
             this rule didn't open. Ask again once they're done with it.",
        ),
        RuleReviewAnswer::NoEditor => failed(
            "Flectar Mail couldn't show the rule, so nothing changed. Try again once its window \
             is open.",
        ),
    }
}
