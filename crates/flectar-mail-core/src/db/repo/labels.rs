use crate::autolabel::Category;
use crate::error::{CoreError, Result};
use crate::models::{Label, LabelListVisibility};
use rusqlite::{Connection, OptionalExtension, Row, params};
use sha2::{Digest, Sha256};
use std::fmt::Write as _;

const DEFAULT_AUTO_LABELS: [(&str, &str, &str, i64); 4] = [
    (
        Category::Marketing.default_name(),
        "#e0708a",
        Category::Marketing.keyword(),
        1000,
    ),
    (
        Category::News.default_name(),
        "#5b9dd9",
        Category::News.keyword(),
        1001,
    ),
    (
        Category::Social.default_name(),
        "#7bc47f",
        Category::Social.keyword(),
        1002,
    ),
    (
        Category::Pitch.default_name(),
        "#c9a04e",
        Category::Pitch.keyword(),
        1003,
    ),
];

fn from_row(row: &Row) -> rusqlite::Result<Label> {
    Ok(Label {
        id: row.get("id")?,
        name: row.get("name")?,
        color: row.get("color")?,
        keyword: row.get("keyword")?,
        position: row.get("position")?,
        owner_account_id: row.get("owner_account_id")?,
        is_auto: row.get::<_, i64>("is_auto")? != 0,
        list_visibility: LabelListVisibility::from_gmail(
            row.get::<_, Option<String>>("list_visibility")?.as_deref(),
        ),
    })
}

/// Selects what [`from_row`] reads of `labels`, with how Gmail's label list
/// shows a Gmail label (#253).
macro_rules! label_select {
    ($rest:literal) => {
        concat!(
            "SELECT id, name, color, keyword, position, owner_account_id, is_auto,
               (SELECT g.list_visibility FROM gmail_labels g
                 WHERE g.local_label_id = labels.id LIMIT 1) AS list_visibility
             FROM labels ",
            $rest
        )
    };
}

/// The longest keyword a label gets. Dovecot refuses longer ones unless set
/// otherwise (`mail_max_keyword_length`), and Thunderbird keeps its tags'
/// keywords to it.
const MAX_KEYWORD_LEN: usize = 50;

/// The keyword that marks mail with a label named `name` on an IMAP server,
/// and on a JMAP one, which shares IMAP's keywords. A keyword is an atom, so
/// ASCII without the characters atoms leave out (RFC 3501 section 9, RFC 8621
/// section 4.1.1), and servers tell keywords apart without case. This is the
/// keyword Thunderbird gives a tag of the same name, so the two mark the same
/// mail: the name with its ASCII letters in lower case, and each byte of its
/// UTF-8 that isn't printable ASCII, or is one of the few characters
/// Thunderbird leaves out, `=` among them, as `=` and its hex. A name that runs
/// past [`MAX_KEYWORD_LEN`] that way is hashed instead. Unlike Thunderbird's,
/// it has no `/` or `~` either: a JMAP change names the keyword in a JSON
/// Pointer (RFC 8620 section 5.3), which the JMAP client doesn't escape, and
/// Cyrus refuses `/` in JMAP keywords.
pub fn keyword_for(name: &str) -> String {
    let mut keyword = String::with_capacity(name.len());
    for byte in name.bytes() {
        match byte {
            b'=' | b'(' | b')' | b'[' | b']' | b'{' | b'}' | b'%' | b'*' | b'"' | b'\\' | b'<'
            | b'>' | b';' | b'&' | b'/' | b'~' => escape_byte(&mut keyword, byte),
            b'!'..=b'~' => keyword.push(char::from(byte.to_ascii_lowercase())),
            _ => escape_byte(&mut keyword, byte),
        }
    }
    if keyword.is_empty() {
        "tag".to_owned()
    } else if keyword.len() > MAX_KEYWORD_LEN {
        hashed_keyword(name)
    } else {
        keyword
    }
}

/// Whether IMAP allows `keyword` as one: an atom, so printable ASCII without
/// the characters atoms leave out (RFC 3501 section 9).
pub(crate) fn is_atom(keyword: &str) -> bool {
    !keyword.is_empty()
        && keyword
            .bytes()
            .all(|byte| byte.is_ascii_graphic() && !b"(){%*\"\\]".contains(&byte))
}

fn escape_byte(keyword: &mut String, byte: u8) {
    let _ = write!(keyword, "={byte:02x}");
}

/// Thunderbird's keyword for a tag whose name is too long to spell out: the
/// first half of the name's SHA-256 in hex, after a prefix no spelled-out
/// keyword starts with, as those escape `&`.
fn hashed_keyword(name: &str) -> String {
    let mut keyword = String::with_capacity(39);
    keyword.push_str("&x-moz-");
    for byte in &Sha256::digest(name.as_bytes())[..16] {
        let _ = write!(keyword, "{byte:02x}");
    }
    keyword
}

/// A keyword for a new label named `name` that no other label beside it has,
/// told apart without case as servers tell them apart, so the two never mark
/// the same mail: [`keyword_for`], then `_1`, `_2` and on after it while that
/// is taken, as Thunderbird numbers its tags' keywords, hashed once it runs
/// past [`MAX_KEYWORD_LEN`].
pub(crate) fn unused_keyword(
    conn: &Connection,
    name: &str,
    owner_account_id: Option<i64>,
) -> Result<String> {
    let mut stem = keyword_for(name);
    let mut keyword = stem.clone();
    let mut number = 0u32;
    loop {
        if keyword.len() > MAX_KEYWORD_LEN {
            stem = hashed_keyword(name);
            keyword = stem.clone();
            number = 0;
        }
        let taken: bool = conn.query_row(
            "SELECT EXISTS(
               SELECT 1 FROM labels
                WHERE keyword = ?1 COLLATE NOCASE
                  AND owner_account_id IS ?2 AND is_auto = 0
             )",
            params![keyword, owner_account_id],
            |row| row.get(0),
        )?;
        if !taken {
            return Ok(keyword);
        }
        number += 1;
        keyword = format!("{stem}_{number}");
    }
}

pub fn list(conn: &Connection) -> Result<Vec<Label>> {
    let mut stmt = conn.prepare(label_select!(
        "ORDER BY CASE scope WHEN 'automatic' THEN 0 WHEN 'global' THEN 1 ELSE 2 END,
                  owner_account_id, position, name"
    ))?;
    let rows = stmt
        .query_map([], from_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

pub fn get(conn: &Connection, id: i64) -> Result<Option<Label>> {
    let mut stmt = conn.prepare(label_select!("WHERE id = ?1"))?;
    Ok(stmt.query_row(params![id], from_row).optional()?)
}

pub fn save(
    conn: &Connection,
    id: Option<i64>,
    name: &str,
    color: &str,
    position: i64,
    owner_account_id: Option<i64>,
) -> Result<Label> {
    let owner_account_id = match id {
        Some(id) => {
            get(conn, id)?
                .ok_or_else(|| CoreError::NotFound(format!("label {id}")))?
                .owner_account_id
        }
        None => owner_account_id,
    };
    let duplicate: bool = match owner_account_id {
        Some(account_id) => conn.query_row(
            "SELECT EXISTS(
               SELECT 1 FROM labels
                WHERE name = ?1 COLLATE NOCASE
                  AND scope = 'account' AND owner_account_id = ?2
                  AND (?3 IS NULL OR id != ?3)
             )",
            params![name, account_id, id],
            |row| row.get(0),
        )?,
        None => conn.query_row(
            "SELECT EXISTS(
               SELECT 1 FROM labels
                WHERE name = ?1 COLLATE NOCASE AND scope = 'global'
                  AND (?2 IS NULL OR id != ?2)
             )",
            params![name, id],
            |row| row.get(0),
        )?,
    };
    if duplicate {
        return Err(CoreError::Other(format!(
            "a label named '{name}' already exists in this scope"
        )));
    }
    let id = match id {
        // Rename/recolor: keep the existing keyword so the server mapping is
        // stable even when the display name changes.
        Some(id) => {
            super::favorite_folders::rename_label(conn, id, Some(name))?;
            conn.execute(
                "UPDATE labels SET name=?2, color=?3, position=?4 WHERE id=?1",
                params![id, name, color, position],
            )?;
            id
        }
        None => {
            conn.execute(
                "INSERT INTO labels (
                   name, color, keyword, position, scope, owner_account_id, origin
                 ) VALUES (?1,?2,?3,?4,?5,?6,'user')",
                params![
                    name,
                    color,
                    unused_keyword(conn, name, owner_account_id)?,
                    position,
                    if owner_account_id.is_some() {
                        "account"
                    } else {
                        "global"
                    },
                    owner_account_id,
                ],
            )?;
            conn.last_insert_rowid()
        }
    };
    let mut stmt = conn.prepare(label_select!("WHERE id = ?1"))?;
    Ok(stmt.query_row(params![id], from_row)?)
}

/// Rename/recolor one label and, when requested, keep every slash-delimited
/// descendant attached to it. Gmail exposes labels as flat names even though
/// its standard UI treats `Parent/Child` as a tree, so parent renames have to
/// update the complete subtree explicitly when performed through the API.
///
/// Descendants are renamed deepest-first. This avoids transient collisions for
/// valid moves such as renaming `A` to `A/B`, where the existing `A/B` child
/// must move out of the way before the root takes that name.
pub fn save_with_descendants(
    conn: &Connection,
    id: Option<i64>,
    name: &str,
    color: &str,
    position: i64,
    owner_account_id: Option<i64>,
    cascade_descendants: bool,
) -> Result<(Label, Vec<Label>)> {
    let Some(id) = id else {
        return Ok((
            save(conn, None, name, color, position, owner_account_id)?,
            Vec::new(),
        ));
    };
    let previous = get(conn, id)?.ok_or_else(|| CoreError::NotFound(format!("label {id}")))?;
    if !cascade_descendants || previous.name == name {
        return Ok((
            save(conn, Some(id), name, color, position, owner_account_id)?,
            Vec::new(),
        ));
    }

    let prefix = format!("{}/", previous.name);
    let replacement_prefix = format!("{name}/");
    let all_labels = list(conn)?;
    let mut descendants = all_labels
        .iter()
        .filter(|label| {
            label.owner_account_id == previous.owner_account_id
                && label.id != previous.id
                && label.name.starts_with(&prefix)
        })
        .collect::<Vec<_>>();
    let subtree_ids = std::iter::once(previous.id)
        .chain(descendants.iter().map(|label| label.id))
        .collect::<std::collections::HashSet<_>>();
    let target_names =
        std::iter::once(std::borrow::Cow::Borrowed(name)).chain(descendants.iter().map(|label| {
            std::borrow::Cow::Owned(format!(
                "{replacement_prefix}{}",
                label.name.strip_prefix(&prefix).unwrap_or(&label.name)
            ))
        }));

    for target in target_names {
        if all_labels.iter().any(|label| {
            label.owner_account_id == previous.owner_account_id
                && !subtree_ids.contains(&label.id)
                && label.name.eq_ignore_ascii_case(&target)
        }) {
            return Err(CoreError::Other(format!(
                "a label named '{target}' already exists in this scope"
            )));
        }
    }

    descendants.sort_by_key(|label| std::cmp::Reverse(label.name.len()));
    let mut renamed_descendants = Vec::with_capacity(descendants.len());
    for descendant in descendants {
        let suffix = descendant
            .name
            .strip_prefix(&prefix)
            .unwrap_or(&descendant.name);
        renamed_descendants.push(save(
            conn,
            Some(descendant.id),
            &format!("{replacement_prefix}{suffix}"),
            &descendant.color,
            descendant.position,
            descendant.owner_account_id,
        )?);
    }
    let root = save(conn, Some(id), name, color, position, owner_account_id)?;
    Ok((root, renamed_descendants))
}

/// Return one slash-delimited label subtree deepest-first. Matching is scoped
/// to the root's owner so identical paths in other accounts stay independent.
pub fn subtree(conn: &Connection, root: &Label) -> Result<Vec<Label>> {
    let prefix = format!("{}/", root.name);
    let mut labels = list(conn)?
        .into_iter()
        .filter(|label| {
            label.owner_account_id == root.owner_account_id
                && (label.id == root.id || label.name.starts_with(&prefix))
        })
        .collect::<Vec<_>>();
    labels.sort_by_key(|label| std::cmp::Reverse(label.name.len()));
    Ok(labels)
}

pub fn delete(conn: &Connection, id: i64) -> Result<()> {
    let key = format!("label:{id}");
    // Any thread routed into this label (an auto category) must fall back to
    // Important/Other, so clear its routed tab before the row goes. Chip
    // memberships in message_labels cascade via the foreign key.
    conn.execute(
        "UPDATE threads SET routed_tab = NULL WHERE routed_tab = ?1",
        params![key],
    )?;
    // Threads a rule or the user put there are free to go elsewhere.
    conn.execute(
        "UPDATE threads SET pinned_tab = NULL WHERE pinned_tab = ?1",
        params![key],
    )?;
    super::favorite_folders::rename_label(conn, id, None)?;
    conn.execute("DELETE FROM labels WHERE id = ?1", params![id])?;
    Ok(())
}

/// Recreate any missing built-in auto categories. Existing categories and
/// their user-defined order are left untouched. A conflicting user label with
/// the same display name is also left untouched.
pub fn restore_auto_defaults(conn: &Connection) -> Result<i64> {
    let mut restored = 0;
    for (name, color, keyword, position) in DEFAULT_AUTO_LABELS {
        let exists: bool = conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM labels WHERE keyword = ?1 AND is_auto = 1)",
            params![keyword],
            |row| row.get::<_, i64>(0).map(|value| value != 0),
        )?;
        if exists {
            continue;
        }
        restored += conn.execute(
            "INSERT OR IGNORE INTO labels (
               name, color, keyword, position, is_auto, scope, origin
             ) VALUES (?1, ?2, ?3, ?4, 1, 'automatic', 'system')",
            params![name, color, keyword, position],
        )? as i64;
    }
    Ok(restored)
}

/// Label ids applied to any message in a thread.
pub fn for_thread(conn: &Connection, thread_id: i64) -> Result<Vec<i64>> {
    let mut stmt = conn.prepare(
        "SELECT DISTINCT ml.label_id FROM message_labels ml
         JOIN messages m ON m.id = ml.message_id
         WHERE m.thread_id = ?1 ORDER BY ml.label_id",
    )?;
    let rows = stmt
        .query_map(params![thread_id], |r| r.get(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// Why Undo can't put a label back that was deleted since.
pub const GONE: &str = "the label was deleted";

pub fn is_on_message(conn: &Connection, message_id: i64, label_id: i64) -> Result<bool> {
    Ok(conn
        .prepare_cached(
            "SELECT EXISTS (SELECT 1 FROM message_labels WHERE message_id = ?1 AND label_id = ?2)",
        )?
        .query_row(params![message_id, label_id], |row| row.get(0))?)
}

/// The messages of a conversation that don't have the label, without drafts, as
/// Gmail takes no change of labels on these.
pub fn lacking(conn: &Connection, thread_id: i64, label_id: i64) -> Result<Vec<i64>> {
    let mut stmt = conn.prepare_cached(
        "SELECT id FROM messages m WHERE thread_id = ?1 AND m.is_draft = 0 AND NOT EXISTS (
             SELECT 1 FROM message_labels WHERE message_id = m.id AND label_id = ?2)
         ORDER BY id",
    )?;
    let ids = stmt
        .query_map(params![thread_id, label_id], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(ids)
}

pub fn add_to_message(conn: &Connection, message_id: i64, label_id: i64) -> Result<()> {
    conn.prepare_cached(
        "INSERT OR IGNORE INTO message_labels (message_id, label_id) VALUES (?1, ?2)",
    )?
    .execute(params![message_id, label_id])?;
    Ok(())
}

pub fn remove_from_message(conn: &Connection, message_id: i64, label_id: i64) -> Result<()> {
    conn.prepare_cached("DELETE FROM message_labels WHERE message_id = ?1 AND label_id = ?2")?
        .execute(params![message_id, label_id])?;
    Ok(())
}

/// Reconcile a message's label memberships against the IMAP keywords the server
/// reports. Only labels we know about are touched - unknown server keywords are
/// left alone so foreign keywords never masquerade as labels. Servers tell
/// keywords apart without case and needn't report one as it was set: JMAP
/// servers report them in lower case (RFC 8621 section 4.1.1), and Dovecot as
/// the mailbox first stored them. Returns true if anything changed. IMAP sync
/// asks for each of a folder's newest messages at every flag check, so the
/// statement stays prepared.
pub fn reconcile_keywords(conn: &Connection, message_id: i64, keywords: &[String]) -> Result<bool> {
    // Auto labels are local-only (classified at sync, never pushed to IMAP):
    // reconciling them against server keywords would strip their memberships
    // on every flag pass. They have no owner, so the join leaves them out.
    let mut stmt = conn.prepare_cached(
        "SELECT l.id, l.keyword,
                EXISTS (SELECT 1 FROM message_labels ml
                         WHERE ml.message_id = m.id AND ml.label_id = l.id)
         FROM messages m JOIN labels l ON l.owner_account_id = m.account_id
         WHERE m.id = ?1",
    )?;
    let changes = stmt
        .query_map(params![message_id], |row| {
            let keyword = row.get_ref(1)?.as_str()?;
            let present = keywords.iter().any(|k| k.eq_ignore_ascii_case(keyword));
            let has: bool = row.get(2)?;
            Ok((present != has).then_some((row.get::<_, i64>(0)?, present)))
        })?
        .filter_map(|change| change.transpose())
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for &(label_id, present) in &changes {
        if present {
            add_to_message(conn, message_id, label_id)?;
        } else {
            remove_from_message(conn, message_id, label_id)?;
        }
    }
    Ok(!changes.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::testutil;

    /// Thunderbird's keys for tags of these names, from its own tests
    /// (mailnews/base/test/unit/test_nsIMsgTagService.js at 9d11b97d36e3).
    #[test]
    fn keywords_are_the_keys_thunderbird_gives_tags() {
        for (name, keyword) in [
            ("Short Tag", "short=20tag"),
            ("Привет", "=d0=9f=d1=80=d0=b8=d0=b2=d0=b5=d1=82"),
            ("&x-moz- literal", "=26x-moz-=20literal"),
            ("A".repeat(49).as_str(), "a".repeat(49).as_str()),
            ("a".repeat(50).as_str(), "a".repeat(50).as_str()),
            (
                "A".repeat(51).as_str(),
                "&x-moz-1d31616e307323bd80775ae7483fce65",
            ),
            (
                "a".repeat(51).as_str(),
                "&x-moz-bfc5fe0e360152ca98c50fab4ed7e307",
            ),
            (
                "This is a sufficiently long tag whose encoded key exceeds fifty characters.",
                "&x-moz-79f650b223d8665b0bd06b965c7ce9e0",
            ),
            ("ああああああ", "&x-moz-69955d16ec9b7ca468fb4b17a7bb6353"),
            ("ПриветПривет", "&x-moz-07f0a316b0335e9a82afc8c75c565dd1"),
            (
                "tütütütütütütütüt",
                "&x-moz-b7b208eb278fdab9683804dfce4354bd",
            ),
            (
                "é".repeat(9).as_str(),
                "&x-moz-322feef3144cd0e5187e89584c64eb82",
            ),
            (
                "e\u{301}".repeat(9).as_str(),
                "&x-moz-7b280c26142fad0006977c3a60dff33b",
            ),
        ] {
            assert_eq!(keyword_for(name), keyword, "{name}");
        }
    }

    #[test]
    fn keywords_spell_out_what_servers_refuse() {
        assert_eq!(keyword_for("Work"), "work");
        assert_eq!(keyword_for("仕事"), "=e4=bb=95=e4=ba=8b");
        assert_eq!(keyword_for("Déjà"), "d=c3=a9j=c3=a0");
        assert_eq!(keyword_for("(a) {b} \"c\""), "=28a=29=20=7bb=7d=20=22c=22");
        assert_eq!(keyword_for("R&D"), "r=26d");
        assert_eq!(keyword_for("a=b"), "a=3db");
        assert_eq!(keyword_for("x<y>;z"), "x=3cy=3e=3bz");
        assert_eq!(keyword_for(""), "tag");
        // Kept by Thunderbird, but not by JMAP's paths or Cyrus.
        assert_eq!(keyword_for("Work/Home"), "work=2fhome");
        assert_eq!(keyword_for("a~b"), "a=7eb");
        // Each character is three bytes, and each byte three letters.
        assert_eq!(keyword_for("仕事仕事仕事"), hashed_keyword("仕事仕事仕事"));
    }

    #[test]
    fn keywords_are_atoms_servers_take() {
        for name in ["仕事", "Déjà", "a]b", "tab\there", "x".repeat(400).as_str()] {
            let keyword = keyword_for(name);
            assert!(keyword.len() <= MAX_KEYWORD_LEN, "{keyword}");
            assert!(is_atom(&keyword), "{keyword}");
        }
    }

    #[test]
    fn migration_seeds_four_auto_labels() {
        let c = testutil::conn();
        let auto: Vec<Label> = list(&c)
            .unwrap()
            .into_iter()
            .filter(|l| l.is_auto)
            .collect();
        let keywords: Vec<&str> = auto.iter().map(|l| l.keyword.as_str()).collect();
        assert_eq!(auto.len(), 4);
        for k in [
            "FlectarMailAutoMarketing",
            "FlectarMailAutoNews",
            "FlectarMailAutoSocial",
            "FlectarMailAutoPitch",
        ] {
            assert!(keywords.contains(&k), "missing seed {k}");
        }
    }

    #[test]
    fn save_keeps_keyword_on_rename() {
        let c = testutil::conn();
        let l = save(&c, None, "Follow up", "#fff", 0, None).unwrap();
        assert_eq!(l.keyword, "follow=20up");
        let renamed = save(&c, Some(l.id), "Chase later", "#000", 1, None).unwrap();
        assert_eq!(renamed.keyword, "follow=20up");
        assert_eq!(renamed.name, "Chase later");
    }

    #[test]
    fn a_new_label_takes_no_keyword_another_label_beside_it_has() {
        let c = testutil::conn();
        testutil::seed_account(&c);
        let occupy = |name: &str, keyword: &str| {
            c.execute(
                "INSERT INTO labels (name, keyword, scope, owner_account_id)
                 VALUES (?1, ?2, 'account', 1)",
                params![name, keyword],
            )
            .unwrap();
        };
        let keyword = |name: &str, owner: Option<i64>| {
            save(&c, None, name, "#fff", 0, owner).unwrap().keyword
        };
        // As Thunderbird numbers a tag's key that a renamed tag kept.
        let first = save(&c, None, "Auto Tag", "#fff", 0, Some(1)).unwrap();
        assert_eq!(first.keyword, "auto=20tag");
        save(&c, Some(first.id), "Renamed Auto Tag", "#fff", 0, None).unwrap();
        assert_eq!(keyword("Auto Tag", Some(1)), "auto=20tag_1");
        // A global label may have it.
        assert_eq!(keyword("Auto Tag", None), "auto=20tag");
        // One labelled before keywords were Thunderbird's, which a server
        // tells from follow_up no more than FOLLOW_UP.
        occupy("Follow up", "Follow_up");
        assert_eq!(keyword("follow_up", Some(1)), "follow_up_1");
        assert_eq!(keyword("FOLLOW_UP_1", Some(1)), "follow_up_1_1");
        // A number that fits, and one past the limit, which is hashed.
        occupy("Occupier", &"d".repeat(48));
        assert_eq!(
            keyword(&"D".repeat(48), Some(1)),
            format!("{}_1", "d".repeat(48))
        );
        let spaced = format!("{}x", " ".repeat(16));
        occupy("Other occupier", &format!("{}x", "=20".repeat(16)));
        assert_eq!(keyword(&spaced, Some(1)), hashed_keyword(&spaced));
    }

    #[test]
    fn reconcile_matches_keywords_in_any_case_the_server_reports() {
        let c = testutil::conn();
        testutil::seed_account(&c);
        let (_t, msg) = testutil::seed_message(&c, "a@b.c", "hello", false);
        c.execute(
            "INSERT INTO labels (name, keyword, scope, owner_account_id)
             VALUES ('Follow up', 'Follow_up', 'account', 1)",
            [],
        )
        .unwrap();
        let label: i64 = c.last_insert_rowid();
        add_to_message(&c, msg, label).unwrap();
        // As a JMAP server reports it, in lower case.
        assert!(!reconcile_keywords(&c, msg, &["follow_up".to_string()]).unwrap());
        assert!(for_thread(&c, 1).unwrap().contains(&label));
        remove_from_message(&c, msg, label).unwrap();
        assert!(reconcile_keywords(&c, msg, &["FOLLOW_UP".to_string()]).unwrap());
        assert!(for_thread(&c, 1).unwrap().contains(&label));
    }

    #[test]
    fn gmail_style_parent_rename_keeps_the_complete_label_tree() {
        let c = testutil::conn();
        testutil::seed_account(&c);
        let root = save(&c, None, "Projects", "#111111", 1, Some(1)).unwrap();
        let child = save(&c, None, "Projects/Launch", "#222222", 2, Some(1)).unwrap();
        let leaf = save(&c, None, "Projects/Launch/Design", "#333333", 3, Some(1)).unwrap();
        save(&c, None, "Other", "#444444", 4, Some(1)).unwrap();

        let (renamed, descendants) =
            save_with_descendants(&c, Some(root.id), "Work", "#555555", 5, None, true).unwrap();

        assert_eq!(renamed.name, "Work");
        assert_eq!(get(&c, child.id).unwrap().unwrap().name, "Work/Launch");
        assert_eq!(
            get(&c, leaf.id).unwrap().unwrap().name,
            "Work/Launch/Design"
        );
        assert_eq!(
            descendants.iter().map(|label| label.id).collect::<Vec<_>>(),
            [leaf.id, child.id]
        );
        assert_eq!(
            subtree(&c, &renamed)
                .unwrap()
                .iter()
                .map(|label| label.id)
                .collect::<Vec<_>>(),
            [leaf.id, child.id, root.id]
        );
    }

    #[test]
    fn subtree_rename_rejects_collisions_before_changing_any_name() {
        let c = testutil::conn();
        testutil::seed_account(&c);
        let root = save(&c, None, "Projects", "#111111", 1, Some(1)).unwrap();
        let child = save(&c, None, "Projects/Launch", "#222222", 2, Some(1)).unwrap();
        save(&c, None, "Work/Launch", "#333333", 3, Some(1)).unwrap();

        let error =
            save_with_descendants(&c, Some(root.id), "Work", "#444444", 4, None, true).unwrap_err();

        assert!(error.to_string().contains("already exists"));
        assert_eq!(get(&c, root.id).unwrap().unwrap().name, "Projects");
        assert_eq!(get(&c, child.id).unwrap().unwrap().name, "Projects/Launch");
    }

    #[test]
    fn delete_removes_auto_rows_and_clears_routed_tab() {
        use crate::db::repo::threads;
        let c = testutil::conn();
        // Match production (db::open sets this): chip memberships cascade on delete.
        c.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
        testutil::seed_account(&c);
        let auto_id: i64 = c
            .query_row("SELECT id FROM labels WHERE is_auto = 1 LIMIT 1", [], |r| {
                r.get(0)
            })
            .unwrap();
        // A thread routed into that auto category.
        let (thread, _msg) = testutil::seed_message(&c, "x@shop.example", "sale", true);
        crate::route::apply_tab(&c, thread, Some(&format!("label:{auto_id}"))).unwrap();

        delete(&c, auto_id).unwrap();
        assert!(
            get(&c, auto_id).unwrap().is_none(),
            "auto label must delete"
        );
        // The orphaned thread falls back to Important/Other (routed_tab cleared).
        let routed: Option<String> = c
            .query_row(
                "SELECT routed_tab FROM threads WHERE id = ?1",
                params![thread],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(routed, None);
        assert!(
            threads::get_summary(&c, thread)
                .unwrap()
                .unwrap()
                .labels
                .is_empty()
        );

        let manual = save(&c, None, "Temp", "#fff", 0, None).unwrap();
        delete(&c, manual.id).unwrap();
        assert!(get(&c, manual.id).unwrap().is_none());
    }

    #[test]
    fn restore_auto_defaults_recreates_only_missing_categories() {
        let c = testutil::conn();
        let social_id = c
            .query_row(
                "SELECT id FROM labels WHERE keyword = 'FlectarMailAutoSocial'",
                [],
                |row| row.get::<_, i64>(0),
            )
            .unwrap();
        delete(&c, social_id).unwrap();

        assert_eq!(restore_auto_defaults(&c).unwrap(), 1);
        assert_eq!(restore_auto_defaults(&c).unwrap(), 0);
        let auto = list(&c)
            .unwrap()
            .into_iter()
            .filter(|label| label.is_auto)
            .collect::<Vec<_>>();
        assert_eq!(auto.len(), 4);
        assert!(
            auto.iter()
                .any(|label| label.keyword == "FlectarMailAutoSocial")
        );
    }

    #[test]
    fn delete_frees_conversations_put_in_the_category() {
        let c = testutil::conn();
        testutil::seed_account(&c);
        let (thread, _) = testutil::seed_message(&c, "a@shop.example", "Sale", true);
        let auto_id = c
            .query_row(
                "SELECT id FROM labels WHERE keyword = 'FlectarMailAutoMarketing'",
                [],
                |r| r.get::<_, i64>(0),
            )
            .unwrap();
        // A rule put the conversation there.
        crate::route::pin_tab(&c, thread, Some(&format!("label:{auto_id}"))).unwrap();

        delete(&c, auto_id).unwrap();

        // Routing may put it anywhere again.
        let pinned: Option<String> = c
            .query_row(
                "SELECT pinned_tab FROM threads WHERE id = ?1",
                [thread],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(pinned, None);
    }

    /// Regression: server reconcile must never strip local-only auto labels.
    #[test]
    fn reconcile_skips_auto_labels() {
        let c = testutil::conn();
        testutil::seed_account(&c);
        let (_t, msg) = testutil::seed_message(&c, "a@b.c", "hello", false);

        let manual = save(&c, None, "Work", "#fff", 0, Some(1)).unwrap();
        let auto_id: i64 = c
            .query_row(
                "SELECT id FROM labels WHERE keyword = 'FlectarMailAutoNews'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        add_to_message(&c, msg, manual.id).unwrap();
        add_to_message(&c, msg, auto_id).unwrap();

        // Server reports no keywords at all: manual membership is removed,
        // auto membership survives.
        let changed = reconcile_keywords(&c, msg, &[]).unwrap();
        assert!(changed);
        let remaining = for_thread(&c, 1).unwrap();
        assert!(
            remaining.contains(&auto_id),
            "auto label was stripped by reconcile"
        );
        assert!(!remaining.contains(&manual.id));

        // Server later reports the manual keyword: membership comes back.
        reconcile_keywords(&c, msg, &["Work".to_string()]).unwrap();
        assert!(for_thread(&c, 1).unwrap().contains(&manual.id));
    }

    #[test]
    fn reconcile_leaves_other_accounts_labels_alone() {
        let c = testutil::conn();
        testutil::seed_account(&c);
        let (_t, msg) = testutil::seed_message(&c, "a@b.c", "hello", false);
        c.execute(
            "INSERT INTO accounts (id, email, provider, auth_kind, username, incoming_host,
                                   incoming_port, smtp_host, smtp_port, created_at,
                                   mail_protocol, settings_json)
             SELECT 2, 'other@test.dev', provider, auth_kind, 'other', incoming_host,
                    incoming_port, smtp_host, smtp_port, created_at, mail_protocol, settings_json
             FROM accounts WHERE id = 1",
            [],
        )
        .unwrap();
        let label =
            |name: &str, account: i64| save(&c, None, name, "#fff", 0, Some(account)).unwrap();
        let (added, kept, removed) = (label("Work", 1), label("Home", 1), label("Later", 1));
        let theirs = [label("Work", 2), label("Later", 2)];
        assert_eq!(theirs[0].keyword, added.keyword);
        for id in [kept.id, removed.id, theirs[1].id] {
            add_to_message(&c, msg, id).unwrap();
        }

        let reported = [added.keyword, kept.keyword, "$Forwarded".to_string()];
        assert!(reconcile_keywords(&c, msg, &reported).unwrap());
        let mut expected = [added.id, kept.id, theirs[1].id];
        expected.sort_unstable();
        assert_eq!(for_thread(&c, 1).unwrap(), expected);
        assert!(!reconcile_keywords(&c, msg, &reported).unwrap());
    }
}
