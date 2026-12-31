//! What a pass asks Gmail for, and in which order.

use super::stand_in::Account;
use super::*;
use crate::models::ActionKind;

const INBOX: &[&str] = &["INBOX"];
const SETTINGS: [&str; 2] = ["settings/sendAs", "settings/vacation"];

/// An account with one conversation in the Inbox, caught up with Gmail.
async fn account() -> Account {
    let account = Account::with(&[("old", "old", INBOX)]).await;
    account.answer_together(&SETTINGS);
    account
}

/// `asked` with the two questions that go out together in one order.
fn in_order(asked: &[String]) -> Vec<&str> {
    let mut asked = asked.iter().map(String::as_str).collect::<Vec<_>>();
    for pair in [["history", "labels"], SETTINGS] {
        if let Some(at) = asked.windows(2).position(|two| two == [pair[1], pair[0]]) {
            asked.swap(at, at + 1);
        }
    }
    asked
}

async fn stored(account: &Account) -> Vec<String> {
    account
        .read(|conn| {
            let mut ids = conn.prepare("SELECT gm_msgid FROM messages ORDER BY gm_msgid")?;
            let ids = ids.query_map([], |row| row.get(0))?;
            Ok(ids.collect::<rusqlite::Result<_>>()?)
        })
        .await
}

async fn senders(account: &Account) -> Vec<String> {
    account
        .read(|conn| {
            let senders = repo::sender_identities::list(conn, 1)?;
            Ok(senders.into_iter().map(|sender| sender.email).collect())
        })
        .await
}

/// A start with stored mail has a new message after two answers one after the
/// other: the history's, which comes with the labels, and the conversation's.
#[tokio::test]
async fn a_start_asks_for_new_mail_first() {
    let account = account().await;
    account.answer_together(&["history", "labels"]);
    account.gmail.lock().unwrap().receive("new", "new", INBOX);
    let (done, asked) = account.pass(true).await;
    assert_eq!(done.unwrap(), (false, Reached::End));
    assert_eq!(
        in_order(&asked),
        [
            "history",
            "labels",
            "threads/new",
            "drafts",
            "labels/INBOX",
            "settings/sendAs",
            "settings/vacation",
        ]
    );
    assert_eq!(stored(&account).await, ["new", "old"]);
}

/// A check that the mailbox's signal woke doesn't ask for the settings.
#[tokio::test]
async fn a_signal_brings_new_mail_after_two_answers() {
    let account = account().await;
    account.answer_together(&["history", "labels"]);
    account.gmail.lock().unwrap().receive("new", "new", INBOX);
    let (done, asked) = account.pass(false).await;
    assert_eq!(done.unwrap(), (false, Reached::End));
    assert_eq!(
        in_order(&asked),
        ["history", "labels", "threads/new", "drafts", "labels/INBOX"]
    );
    assert_eq!(stored(&account).await, ["new", "old"]);
}

/// A label made on Gmail is here before the first message that has it.
#[tokio::test]
async fn a_new_label_comes_with_its_first_message() {
    let account = account().await;
    {
        let mut gmail = account.gmail.lock().unwrap();
        gmail.user_labels.insert("Label_3".into(), "Trips".into());
        gmail.receive("new", "new", &["INBOX", "Label_3"]);
        gmail.change("old", &["Label_3"], &[]);
    }
    account.pass(true).await.0.unwrap();
    let filed = account.filed().await;
    for id in ["new", "old"] {
        let labeled = format!("{id} is labeled Trips");
        assert!(filed.contains(&labeled), "{filed:?}");
    }
}

/// What the user did goes out before the history is read, which then tells of
/// it, and only from addresses that are up to date.
#[tokio::test]
async fn a_change_that_waits_goes_out_first() {
    let account = account().await;
    account.gmail.lock().unwrap().receive("new", "new", INBOX);
    account.act(ActionKind::Archive, &["old"], None).await;
    let (done, asked) = account.pass(true).await;
    assert_eq!(done.unwrap(), (false, Reached::End));
    let asked = in_order(&asked);
    assert_eq!(
        asked[..3],
        ["settings/sendAs", "settings/vacation", "labels"]
    );
    let history = asked.iter().position(|path| *path == "history").unwrap();
    assert_eq!(history, 4, "{asked:?}");
    assert_eq!(stored(&account).await, ["new", "old"]);
    assert!(account.labels("old").is_empty());
}

/// A new account has its labels and senders before its first mail.
#[tokio::test]
async fn a_first_sync_asks_for_the_settings_first() {
    let account = account().await;
    account
        .write(|conn| {
            conn.execute("DELETE FROM gmail_labels", [])?;
            Ok(())
        })
        .await;
    let (done, asked) = account.pass(true).await;
    done.unwrap();
    assert_eq!(in_order(&asked[..2]), SETTINGS);
    // One after the other, so `in_order` would be wrong here.
    assert_eq!(asked[2..4], ["labels", "history"]);
}

/// Senders that can't be read fail a pass as before, but new mail is here by
/// then. The automatic reply never fails one.
#[tokio::test]
async fn new_mail_comes_without_the_settings() {
    let account = account().await;
    {
        let mut gmail = account.gmail.lock().unwrap();
        gmail.aliases.push("other@test.dev".into());
        gmail.receive("new", "new", INBOX);
        gmail.refused.insert(SETTINGS[1].into(), 403);
    }
    account.pass(true).await.0.unwrap();
    assert_eq!(stored(&account).await, ["new", "old"]);
    assert!(senders(&account).await.contains(&"other@test.dev".into()));

    {
        let mut gmail = account.gmail.lock().unwrap();
        gmail.receive("newer", "newer", INBOX);
        gmail.refused = [(SETTINGS[0].to_owned(), 500)].into();
    }
    account.pass(true).await.0.unwrap_err();
    assert_eq!(stored(&account).await, ["new", "newer", "old"]);
    assert!(senders(&account).await.contains(&"other@test.dev".into()));
}

/// The senders are still read when the mail can't be, but not from a Gmail
/// that asks to wait.
#[tokio::test]
async fn senders_come_without_the_mail() {
    for (status, asked_for) in [(500, true), (429, false)] {
        let account = account().await;
        {
            let mut gmail = account.gmail.lock().unwrap();
            gmail.aliases.push("other@test.dev".into());
            gmail.refused.insert("history".into(), status);
        }
        let (done, asked) = account.pass(true).await;
        done.unwrap_err();
        assert_eq!(asked.contains(&SETTINGS[0].to_owned()), asked_for);
        let known = senders(&account).await.contains(&"other@test.dev".into());
        assert_eq!(known, asked_for);
    }
}

/// Labels that can't be read fail the pass before its new mail is stored, and
/// the next one finds it.
#[tokio::test]
async fn new_mail_waits_for_the_labels() {
    let account = account().await;
    {
        let mut gmail = account.gmail.lock().unwrap();
        gmail.receive("new", "new", INBOX);
        gmail.refused.insert("labels".into(), 500);
    }
    account.pass(false).await.0.unwrap_err();
    assert_eq!(stored(&account).await, ["old"]);
    account.gmail.lock().unwrap().refused.clear();
    account.pass(false).await.0.unwrap();
    assert_eq!(stored(&account).await, ["new", "old"]);
}

/// A history that no longer reaches back as far starts the full sync again.
#[tokio::test]
async fn an_expired_history_starts_over() {
    let account = account().await;
    {
        let mut gmail = account.gmail.lock().unwrap();
        gmail.refused.insert("history".into(), 404);
    }
    let (done, _) = account.pass(false).await;
    assert_eq!(done.unwrap().1, Reached::OlderMail);
    let state = account.read(|conn| repo::gmail::state(conn, 1)).await;
    assert!(!state.backfill_done);
}

/// A pass without news writes only that the account is caught up, once the
/// labels were stored by one before.
#[tokio::test]
async fn a_pass_without_news_stores_no_labels() {
    let account = account().await;
    account.pass(false).await.0.unwrap();
    let writes = account.ctx.db.writes();
    let before = now_ms();
    let (done, asked) = account.pass(false).await;
    assert_eq!(done.unwrap(), (false, Reached::End));
    assert_eq!(in_order(&asked), ["history", "labels"]);
    assert!(!writes.has_changed().unwrap());
    let caught_up = account.read(|conn| repo::accounts::caught_up(conn)).await;
    assert!(caught_up[&1] >= before);
    // What comes after it is still seen.
    account.gmail.lock().unwrap().receive("new", "new", INBOX);
    account.pass(false).await.0.unwrap();
    assert_eq!(stored(&account).await, ["new", "old"]);
}

/// A label that is different here or on Gmail is stored as Gmail has it, also
/// when no mail changed.
#[tokio::test]
async fn labels_are_as_on_gmail_after_a_pass_without_news() {
    let account = account().await;
    account.pass(false).await.0.unwrap();
    let paths = async || {
        account
            .read(|conn| {
                let sql = "SELECT path FROM folders WHERE role IS NULL ORDER BY path";
                let mut paths = conn.prepare(sql)?;
                let paths = paths.query_map([], |row| row.get(0))?;
                Ok(paths.collect::<rusqlite::Result<Vec<String>>>()?)
            })
            .await
    };
    let here = paths().await;
    assert!(here.contains(&"Work".into()), "{here:?}");
    account
        .write(|conn| {
            conn.execute("UPDATE folders SET path = 'Job' WHERE path = 'Work'", [])?;
            Ok(())
        })
        .await;
    account.pass(false).await.0.unwrap();
    assert_eq!(paths().await, here);
    let trips = ("Label_1".to_owned(), "Trips".to_owned());
    account.gmail.lock().unwrap().user_labels.extend([trips]);
    account.pass(false).await.0.unwrap();
    assert!(paths().await.contains(&"Trips".into()));
}

/// What waits here has its turn in a pass without news.
#[tokio::test]
async fn a_pass_without_news_still_does_what_waits() {
    let account = account().await;
    account.pass(false).await.0.unwrap();
    account.act(ActionKind::Archive, &["old"], None).await;
    account.pass(false).await.0.unwrap();
    assert!(account.labels("old").is_empty());
    account.pass(false).await.0.unwrap();
    // A conversation that an earlier pass left to read.
    account
        .write(|conn| {
            let sql = "INSERT INTO gmail_history_threads (account_id, thread_id, added)
                       VALUES (1, 'old', '[]')";
            conn.execute(sql, [])?;
            Ok(())
        })
        .await;
    let (_, asked) = account.pass(false).await;
    assert!(asked.contains(&"threads/old".to_owned()), "{asked:?}");
}
