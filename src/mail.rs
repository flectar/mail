use crate::favicon::domain_from_address;
use crate::list_columns::Columns;
use crate::mail_scope::{LabelKind, Scope, StandardMailbox};
use crate::recipient_field::{parse_address, recipient_entries};
pub(crate) use flectar_mail_core::mime::own_html;
use flectar_mail_core::repeated_text::RepeatedEnd;
use flectar_mail_core::{
    ArchiveAnswered, Core, DraftHold, NotArchived, Opened, ReminderChoice,
    calendar_subscriptions::{CalendarSubscription, Login},
    config::Paths,
    error::CoreError,
    events::CoreEvent,
    missing_files::{FetchedFile, WhyMissing},
    models::{
        Account, AccountConfig, ActionKind, ActionParams, ActionResult, ActionTarget,
        AddExchangeOAuthArgs, AddPasswordAccountArgs, Address, AddressBookChange, Archivable,
        ArchiveFrom, BlockOffer, BlockResult, Calendar, CalendarChange, CalendarConnection,
        CalendarEvent, CancelledSend, CardDavConnection, ConnectCaldavArgs, ConnectCardDavArgs,
        ContactRecordCursor, ContactRecordPage, CreateEventArgs, CustomTheme, DraftAttachmentIn,
        Favorite, FolderInfo, ForwardedMessage, Importance, InTrash, InvitationCard,
        JmapAddressBooks, JmapCalendars, JmapContacts, KeptForSending, Label, ListOrder, ListOwner,
        ListedMail, MailGrouping, MailHistory, MailProfile, MailProtocol, MailRights, MailRule,
        MailboxBadgeCounts, MessageCursor, MessageDetail, MessageSearchCursor, MessageSummary,
        MissingFile, PerformActionArgs, PortableAccountConfig, Provider, QueueSendArgs,
        QueueSendResult, RowRights, RsvpEventArgs, SaveDraftArgs, ScheduledSend, SearchCursor,
        SenderIdentity, ServerRules, ServerRulesAnswer, ServerSearchCursor, Settings, ShownMail,
        Snippet, ThreadCursor, ThreadSummary, UnfinishedRecipients, UnsubscribeOffer,
        UnsubscribeOutcome, View, normalized_workspace_list_pane_width,
        normalized_workspace_sidebar_width, roles,
    },
    open_messages::{OpenMessage, OpenSave},
    reply_to_line::list_to_reply_to,
};
use std::borrow::Cow;
use std::pin::Pin;
use std::slice;
use std::sync::Arc;
use std::time::Duration;

pub(crate) mod backup;

/// How long an opened message may wait to know which of its end repeats an
/// earlier one: less than two frames on the screen.
pub(crate) const REPEATED_END_WAIT: Duration = Duration::from_millis(20);

/// How long opening a reply or forward waits for the original's own images
/// to download, so they go along with it; the thread's copy serves after.
pub(crate) const COMPOSE_IMAGES_WAIT: Duration = Duration::from_secs(3);

#[cfg(test)]
#[derive(serde::Deserialize)]
pub struct EmailFixture {
    pub id: i32,
    pub account: String,
    pub folder: String,
    pub sender: String,
    pub address: String,
    pub initials: String,
    pub subject: String,
    pub preview: String,
    #[serde(default)]
    pub to: String,
    #[serde(rename = "label_summary")]
    pub label: String,
    pub unread: bool,
    pub starred: bool,
    pub has_attachments: bool,
    #[serde(default)]
    pub has_replied: bool,
    #[serde(default)]
    pub high_importance: bool,
    #[serde(skip)]
    pub html: String,
}

/// A read receipt the open message asks for, and which message that is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReceiptAsk {
    pub message_id: i64,
    pub request: flectar_mail_core::models::ReceiptRequest,
}

/// What only the columns of a list show of a row. A conversation has the
/// recipients and the folder of its latest message, and the size of all its
/// messages together.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RowDetails {
    /// Named as the sender of a row is.
    pub recipients: String,
    pub size: Option<u64>,
    pub folder: String,
    /// The folder is the account's own Inbox, Sent and so on, which the
    /// window names in its language.
    pub standard_folder: bool,
}

/// Owned view data used by the Slint shell.
#[derive(Clone, Debug, Default)]
pub struct MailMessage {
    pub id: i32,
    pub thread_id: Option<i64>,
    /// The message this row shows on its own, in mail lists without
    /// conversations; `None` for a conversation's row.
    pub message_id: Option<i64>,
    pub account_id: i64,
    pub account: String,
    pub folder: String,
    pub sender: String,
    /// `sender` names the people the user's own mail went to.
    pub to_others: bool,
    pub address: String,
    pub domain: String,
    pub initials: String,
    pub subject: String,
    pub preview: String,
    /// Milliseconds since the Unix epoch. Views format it when they project
    /// the message, so the text follows the current language.
    pub date_ms: i64,
    /// When a snoozed conversation comes back, in ms since the epoch.
    pub snoozed_until: Option<i64>,
    /// When a scheduled draft goes out, in ms since the epoch.
    pub send_at: Option<i64>,
    /// Why a scheduled draft could not go out.
    pub send_error: Option<String>,
    /// Its send may have gone out: the mail server never confirmed it, so
    /// it isn't sent again by itself.
    pub send_uncertain: bool,
    /// Its send was tried and is tried again by itself, as after a sign-in
    /// the server refused. Of a scheduled one, `send_error` says why it hasn't
    /// gone out yet.
    pub send_waiting: bool,
    /// It is a draft on its way out, whose send hasn't failed so far.
    pub being_sent: bool,
    /// When the user asked to be reminded unless someone replies.
    pub reply_reminder_at: Option<i64>,
    /// That time came with no reply.
    pub reply_reminder_due: bool,
    /// Everyone the message went to, on one line: see [`recipients_line`].
    pub to: String,
    /// Its To and Cc recipients, as the message names them, for the
    /// reader's details. Mail-list pages know only the To recipients.
    pub to_people: Vec<Address>,
    pub cc_people: Vec<Address>,
    /// The message's whole Reply-To, which its details list.
    pub reply_to_people: Vec<Address>,
    /// Where Reply sends an answer, when the reader shows it under the
    /// sender (#1111). Loaded with the open message.
    pub reply_to_line: Option<flectar_mail_core::reply_to_line::ReplyToLine>,
    /// How its body ends where it repeats an earlier message of the
    /// conversation, which the reader folds away. Loaded with the open message.
    pub repeated_end: RepeatedEnd,
    pub label: String,
    pub unread: bool,
    pub starred: bool,
    pub has_attachments: bool,
    pub message_count: i64,
    pub attachments: Vec<flectar_mail_core::models::AttachmentMeta>,
    pub has_replied: bool,
    pub high_importance: bool,
    pub is_outgoing: bool,
    pub labels: Vec<i64>,
    pub html: Option<String>,
    pub text: Option<String>,
    /// The message has HTML of its own, beside or instead of its text. Mail
    /// with only text always shows as plain text (#544).
    pub html_part: bool,
    /// The row is showing its snippet while the core fetches the real MIME
    /// body. The shell uses this to retry a missed/late MailUpdated event.
    pub body_pending: bool,
    /// Why the pending body couldn't be downloaded: "unreachable" or
    /// "failed". Empty while it loads (#1116).
    pub body_failure: String,
    /// Empty, or the strongest receiver-reported authentication kind:
    /// domain, microsoft, bimi, or brand.
    pub sender_verification: String,
    /// Only a received message outside Spam can supply a domain-authenticated
    /// sender. Block status can change while the message is open.
    pub remote_image_sender: Option<flectar_mail_core::remote_images::RemoteImageRule>,
    /// The message names a way to leave the mailing list it came from, and
    /// is neither one's own nor in the spam folder.
    pub can_unsubscribe: bool,
    /// Someone else sent the message, from an address that can be blocked.
    pub can_block: bool,
    /// The mailing list's address that Reply to list writes to, when that
    /// is offered.
    pub reply_list: Option<String>,
    /// The `mid:` link to the message, or to a conversation's newest one.
    pub link: Option<String>,
    /// For a message of the open conversation, that it is in its account's
    /// Drafts, and for a list row, that Drafts lists it. A draft's row in any
    /// other list is known by its rights ([`RowRights::unsent`]).
    pub in_drafts: bool,
    /// Scheduled lists it, as a row, for what waits there to be sent.
    pub in_scheduled: bool,
    /// It is in a mailbox that others use too, where blocking its sender
    /// does nothing.
    pub in_shared_mailbox: bool,
    /// Its sender is blocked: their mail goes to Spam.
    pub sender_blocked: bool,
    /// It is in Spam. Only a message of the open conversation says so, not a
    /// list row.
    pub in_spam: bool,
    /// Some of a list row's mail is in Spam or from a blocked sender.
    pub unwanted: bool,
    /// What its menu offers for the encoding of its text (#883).
    pub text_repair: flectar_mail_core::models::TextRepair,
    /// The calendar the message carries, as the card above it shows it
    /// (#228). Loaded with the message's body.
    pub invitation: Option<flectar_mail_core::models::InvitationCard>,
    /// The read receipt it asks for, when one may still be sent (RFC 8098).
    pub receipt: Option<ReceiptAsk>,
    /// For a message the user sent, the read receipts that came back.
    pub returned_receipts: Vec<flectar_mail_core::models::ReturnedReceipt>,
    /// For a message the user sent, the recipients that the server refused.
    pub refused_recipients: Vec<flectar_mail_core::models::RefusedRecipient>,
    /// The one-time code the message asks its reader to enter.
    pub verification_code: Option<String>,
    /// Gmail labels are tags; other accounts file labels like folders.
    pub account_uses_labels: bool,
    /// What the user may do with the row's mail.
    pub rights: RowRights,
    /// How much of the row's mail is in Trash.
    pub in_trash: InTrash,
    /// The row is from a list of the mail in Trash.
    pub from_trash: bool,
    /// Which messages of a conversation the list the row is from is about.
    pub listed: ShownMail,
    /// What the row has to archive.
    pub archivable: Archivable,
    /// The list the row is from, as Archive sees it.
    pub archive_list: ArchiveList,
    /// The conversation's first file and how many files it holds, for the
    /// list; `attachments` holds the open message's files.
    pub first_attachment: Option<flectar_mail_core::models::AttachmentMeta>,
    pub attachment_total: i64,
    /// Read only for a list with columns that show them.
    pub details: Option<RowDetails>,
    /// The reader's conversation, listed on its own after rows that are not
    /// loaded: mail that arrived since pushed it further down than a refresh
    /// reads. Only the list's last row is ever this.
    pub detached: bool,
}

impl MailMessage {
    #[cfg(test)]
    pub fn from_fixture(email: EmailFixture) -> Self {
        Self {
            id: email.id,
            thread_id: None,
            message_id: None,
            account_id: -1,
            account: email.account.to_owned(),
            folder: email.folder.to_owned(),
            sender: email.sender.to_owned(),
            to_others: false,
            address: email.address.to_owned(),
            domain: domain_from_address(&email.address).unwrap_or_default(),
            initials: email.initials.to_owned(),
            subject: email.subject.to_owned(),
            preview: email.preview.to_owned(),
            date_ms: (chrono::Local::now() - chrono::Duration::days(i64::from(email.id - 1)))
                .timestamp_millis(),
            snoozed_until: None,
            send_at: None,
            send_error: None,
            send_uncertain: false,
            send_waiting: false,
            being_sent: false,
            reply_reminder_at: None,
            reply_reminder_due: false,
            to: email.to.to_owned(),
            to_people: Vec::new(),
            cc_people: Vec::new(),
            reply_to_people: Vec::new(),
            reply_to_line: None,
            repeated_end: Default::default(),
            label: email.label.to_owned(),
            unread: email.unread,
            starred: email.starred,
            has_attachments: email.has_attachments,
            message_count: 1,
            attachments: Vec::new(),
            has_replied: email.has_replied,
            high_importance: email.high_importance,
            is_outgoing: false,
            labels: Vec::new(),
            html: Some(email.html.to_owned()),
            text: None,
            html_part: true,
            body_pending: false,
            body_failure: String::new(),
            sender_verification: String::new(),
            remote_image_sender: None,
            can_unsubscribe: false,
            can_block: false,
            link: None,
            reply_list: None,
            in_drafts: email.folder == "Drafts",
            in_scheduled: false,
            in_shared_mailbox: false,
            sender_blocked: false,
            in_spam: false,
            unwanted: false,
            text_repair: Default::default(),
            invitation: None,
            receipt: None,
            returned_receipts: Vec::new(),
            refused_recipients: Vec::new(),
            verification_code: None,
            account_uses_labels: false,
            rights: RowRights::ALL,
            in_trash: InTrash::None,
            from_trash: false,
            listed: ShownMail::default(),
            archivable: Archivable::None,
            archive_list: ArchiveList::Inbox,
            first_attachment: None,
            attachment_total: 0,
            details: None,
            detached: false,
        }
    }

    /// Whether Delete is for good, as nothing is left to move to Trash. Of a
    /// conversation only some of which is there, a list of the mail in Trash
    /// shows that part, and Delete is for it.
    pub fn deletes_for_good(&self) -> bool {
        match self.in_trash {
            InTrash::None => false,
            InTrash::Part => self.from_trash,
            InTrash::All => true,
        }
    }

    /// The mail Archive takes from here, or None where it has nothing to do.
    /// It is also done with a conversation that is snoozed or waits for a
    /// reply, wherever its mail is, unless that is only drafts in Drafts.
    pub fn archives(&self) -> Option<ArchiveFrom> {
        if self.archivable == Archivable::Never || self.rights.unsent {
            return None;
        }
        let waits = self.snoozed_until.is_some() || self.reply_reminder_due;
        let in_inbox = self.archivable == Archivable::Inbox || waits;
        match self.archive_list {
            ArchiveList::Inbox => Some(ArchiveFrom::Inbox),
            ArchiveList::InboxPart => in_inbox.then_some(ArchiveFrom::Inbox),
            ArchiveList::Folder(id) => {
                (!self.account_uses_labels || in_inbox).then_some(ArchiveFrom::Folder(id))
            }
            ArchiveList::Wherever => {
                (in_inbox || self.archivable != Archivable::None).then_some(ArchiveFrom::Wherever)
            }
            ArchiveList::Nowhere => None,
        }
    }

    /// Whether it opens in a composer, to be edited or sent. A draft in a
    /// shared mailbox that the user can't send from opens like other mail,
    /// but for one still waiting to be sent, which can be stopped there.
    pub fn opens_as_draft(&self) -> bool {
        self.send_at.is_some() || (self.rights.edit_drafts && self.is_draft())
    }

    /// Whether it is a draft, or a row that stands for the drafts of its
    /// conversation.
    pub(crate) fn is_draft(&self) -> bool {
        self.label == "DRAFT"
    }

    /// Whether it is a draft that is neither scheduled nor being sent, and that
    /// can't have gone out already. One whose send failed stays a draft while
    /// it waits to be tried again.
    pub(crate) fn is_unsent_draft(&self) -> bool {
        self.is_draft() && self.send_at.is_none() && !self.being_sent && !self.send_uncertain
    }

    /// Whether Continue editing opens it from another message of its
    /// conversation. One in Trash, or kept in a folder of the user's own, is
    /// opened from its card, as is one whose send is tried again by itself.
    pub(crate) fn goes_on_from_beside(&self) -> bool {
        self.is_unsent_draft() && !self.send_waiting && self.in_drafts && self.opens_as_draft()
    }

    /// Whether nobody sent it yet. The name of its list doesn't say so, as a
    /// folder of the user's own can be named "Drafts" too.
    pub(crate) fn is_unsent(&self) -> bool {
        self.send_at.is_some() || self.is_draft()
    }

    /// Makes it a row of Drafts, which lists a conversation for its drafts.
    /// Those can be deleted, but there is no archive or spam for what nobody
    /// sent yet, and in Gmail no label for it either.
    fn list_in_drafts(&mut self) {
        self.in_drafts = true;
        if self.message_id.is_none() {
            self.label = "DRAFT".to_owned();
        }
        self.rights = self.rights.for_drafts(self.account_uses_labels);
        self.archive_list = ArchiveList::Nowhere;
    }

    /// Makes it a row of Scheduled, which lists a conversation for its
    /// scheduled messages. As in Drafts, there is no archive or spam for
    /// those.
    fn list_in_scheduled(&mut self) {
        self.in_scheduled = true;
        self.rights = self.rights.for_drafts(self.account_uses_labels);
    }

    /// Takes on what the list has now for the same mail, `current`, and stays
    /// a row of the list it is from: Drafts, Scheduled or another.
    #[cfg(desktop)]
    pub(crate) fn update_from(&mut self, current: &Self) {
        let before = std::mem::replace(self, current.clone());
        let lists = |row: &Self| (row.in_drafts, row.in_scheduled);
        if lists(&before) == lists(self) {
            return;
        }
        let from_drafts = std::mem::take(&mut self.in_drafts);
        self.in_scheduled = false;
        if before.in_drafts {
            self.list_in_drafts();
            return;
        }
        if from_drafts {
            self.label = before.label;
        }
        if before.in_scheduled {
            self.list_in_scheduled();
        } else {
            self.rights = before.rights;
        }
    }

    /// Whether `action` is one there isn't for the drafts this row stands for,
    /// in Drafts and in any other list, so that its key does nothing. For an
    /// archive [`Self::archives`] says so.
    pub(crate) fn drafts_lack(&self, action: &str) -> bool {
        self.rights.unsent
            && match action {
                "spam" => true,
                "move" => self.account_uses_labels,
                _ => false,
            }
    }

    /// What its list shows it for, as a row.
    pub(crate) fn listed_for(&self) -> ListedFor {
        if self.send_at.is_some() {
            ListedFor::Send
        } else if self.is_draft() {
            ListedFor::Draft
        } else if self.from_trash {
            ListedFor::Trash
        } else {
            ListedFor::Mail
        }
    }

    /// Whether it is a draft that Move to can put back into Drafts: one in
    /// another folder that isn't waiting to be sent.
    pub fn is_draft_elsewhere(&self) -> bool {
        self.is_draft() && !self.in_drafts && self.send_at.is_none()
    }
}

/// A list, by which of a row's mail Archive takes there.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ArchiveList {
    #[default]
    Inbox,
    /// Archive, Sent and All Mail: only mail of the conversation that is in
    /// the Inbox.
    InboxPart,
    /// A folder of the user's own.
    Folder(i64),
    /// A list of no folder: a search, Starred, Snoozed or a label.
    Wherever,
    /// Drafts, Scheduled, Trash and Spam.
    Nowhere,
}

impl ArchiveList {
    /// The list of `query` in the mailbox `resolved`.
    fn of(query: &str, resolved: &ScopeResolution) -> Self {
        // A search of Drafts, wherever it was started, finds drafts alone.
        if stays_in(query, resolved.view, roles::DRAFTS) {
            return Self::Nowhere;
        }
        let query = query.trim();
        if !query.is_empty() {
            // A search started in Trash or Spam finds the mail there alone.
            let there = matches!(resolved.view, View::Trash | View::Spam)
                && !names_folder_positively(&flectar_mail_core::search::parse(query));
            return if there { Self::Nowhere } else { Self::Wherever };
        }
        match resolved.view {
            View::Inbox => Self::Inbox,
            View::Sent | View::Done => Self::InboxPart,
            View::Drafts | View::Scheduled | View::Trash | View::Spam => Self::Nowhere,
            View::Starred | View::Snoozed => Self::Wherever,
            View::All if resolved.all_mail => Self::InboxPart,
            View::All => resolved.folder_id.map_or(Self::Wherever, Self::Folder),
        }
    }
}

/// What became of an action on mail.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Acted {
    Done {
        /// The actions queued for it. [`CoreMailSource::undo_actions`] takes
        /// back a move or a change of marks.
        action_ids: Vec<i64>,
        /// Some of the mail stays as it was, as its folders allow no such
        /// change.
        partly: bool,
    },
    /// All of the mail stays as it was for that reason.
    NotAllowed,
    /// So does mail to archive, as the account with this address has no
    /// archive folder.
    NoArchive(String),
    /// A move or a copy found none of it in the folder whose list showed it.
    Gone,
}

impl Acted {
    /// An action that no folder limits.
    pub fn done() -> Self {
        Self::Done {
            action_ids: Vec::new(),
            partly: false,
        }
    }

    fn from_core(result: Result<ActionResult, CoreError>) -> Result<Self, String> {
        match result {
            Ok(result) if result.gone && result.action_ids.is_empty() => Ok(Self::Gone),
            Ok(result) => Ok(Self::Done {
                action_ids: result.action_ids,
                partly: !result.refused.is_empty(),
            }),
            // It's the folder a copy would go to that takes no mail.
            Err(error @ CoreError::NotAllowed(ActionKind::Copy)) => Err(error.to_string()),
            Err(CoreError::NotAllowed(_)) => Ok(Self::NotAllowed),
            Err(CoreError::NoArchive(address)) => Ok(Self::NoArchive(address)),
            Err(error) => Err(error.to_string()),
        }
    }
}

#[derive(Clone, Debug)]
pub struct MailboxEntry {
    pub account_id: i64,
    pub folder_id: i64,
    pub parent_folder_id: i64,
    pub depth: usize,
    pub has_children: bool,
    pub is_standard: bool,
    pub is_selectable: bool,
    pub can_create_children: bool,
    pub can_rename: bool,
    pub can_delete: bool,
    /// A folder the user can hide from the sidebar (#253).
    pub can_hide: bool,
    /// What its folder lets the user do with its mail.
    pub mail_rights: MailRights,
    pub label: String,
    /// Absent for account headings, which are not navigation targets.
    pub scope: Option<Scope>,
    pub context: String,
    pub detail: String,
    pub avatar: String,
    pub is_account: bool,
    /// Part of this folder's badge unread only in Spam or Trash.
    pub spam_trash_overlap: u32,
    /// The badge: unread conversations or messages of the list the row opens,
    /// or every draft for Drafts. Zero shows none.
    pub count: u32,
}

/// Badges of the sidebar rows that are not mailboxes: labels, categories and
/// the inbox's Important and Other halves, for the shown accounts.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SidebarBadges {
    /// Unread per label id.
    pub labels: std::collections::HashMap<i64, u32>,
    pub important: u32,
    pub other: u32,
}

/// Borrowed compose fields passed together so draft and send operations share
/// one validated input shape without a long, error-prone positional argument
/// list.
pub struct ComposeMessage<'a> {
    pub draft_id: Option<i64>,
    pub account_id: i64,
    pub sender_email: Option<&'a str>,
    pub to: &'a str,
    pub cc: &'a str,
    pub bcc: &'a str,
    pub subject: &'a str,
    pub body: &'a str,
    pub body_html: Option<&'a str>,
    pub attachments: &'a [DraftAttachmentIn],
    pub mode: &'a str,
    pub in_reply_to_message_id: Option<i64>,
    /// The Message-ID answered when that message is not stored here.
    pub in_reply_to_header: Option<&'a str>,
    /// The message asks for a read receipt.
    pub request_read_receipt: bool,
    pub importance: Importance,
}

/// The latest concrete message in a selected thread, with the addressing data
/// needed to start a reply or forward without teaching the Slint view about
/// provider/thread internals.
#[derive(Clone, Debug)]
pub struct ComposeSource {
    pub message_id: i64,
    pub account_id: i64,
    pub account_email: String,
    pub sender_identities: Vec<flectar_mail_core::models::SenderIdentity>,
    pub default_sender_email: String,
    pub from: Address,
    pub to: Vec<Address>,
    pub cc: Vec<Address>,
    /// Where the author asks replies to go, in place of `from`.
    pub reply_to: Vec<Address>,
    /// The mailing list's address that Reply to list writes to.
    pub reply_list: Option<String>,
    pub subject: String,
    pub date: i64,
    pub text_body: String,
    /// The HTML the reader shows, inline images as `data:` URIs, which a
    /// reply quotes and a forward carries.
    pub html_body: Option<String>,
    /// The message's files, for a forward or an edited copy to carry along.
    pub attachments: Vec<flectar_mail_core::models::AttachmentMeta>,
    /// Its files that `html_body` shows. An edited copy carries those the composer can't.
    pub pictures: Vec<flectar_mail_core::models::AttachmentMeta>,
    /// The reader shows messages it carries below what was written, which a
    /// reply, a forward and an edited copy take without them (#257).
    pub shows_messages: bool,
}

/// A message to reply to, as this device has it stored.
#[derive(Clone, Debug)]
pub struct StoredSource {
    pub source: ComposeSource,
    /// Its text is here, and not only its preview.
    pub read: bool,
    /// Its HTML lacks images that can still be fetched.
    pub lacks_images: bool,
}

#[derive(Clone, Debug)]
pub struct MailPage {
    pub account_revision: u64,
    /// The order the rows are in. Search results are newest first.
    pub order: ListOrder,
    /// Where the rows start: after this cursor, or at the list's start.
    pub start: Option<MailCursor>,
    pub messages: Vec<MailMessage>,
    pub labels: Vec<Label>,
    pub mailboxes: Vec<MailboxEntry>,
    pub next_cursor: Option<MailCursor>,
    pub account_count: usize,
    pub unified_mailboxes: Vec<MailboxEntry>,
    /// The reader's conversation, when a refresh looked for it past these
    /// rows: see [`CoreMailSource::refresh_page`]. In a box, since a row is
    /// several times the size of the rest of a page and few pages have one.
    pub open_row: Option<Box<OpenRow>>,
    /// The messages of the conversations opened in the list, by their rows:
    /// see [`CoreMailSource::read_opened_along`].
    pub opened: Vec<(i32, Vec<MailMessage>)>,
}

/// A conversation opened in the list, with what its messages have of its row.
#[derive(Clone, Debug)]
pub struct OpenedRow {
    id: i32,
    thread_id: i64,
    account: String,
    account_uses_labels: bool,
    folder: String,
    from_trash: bool,
    listed: ShownMail,
    archive_list: ArchiveList,
}

impl OpenedRow {
    /// None for a row that has no messages to show: a single message, or the
    /// drafts of a conversation.
    pub fn of(row: &MailMessage) -> Option<Self> {
        let opens = row.message_count > 1
            && row.message_id.is_none()
            && !row.in_drafts
            && !row.in_scheduled;
        Some(Self {
            id: row.id,
            thread_id: row.thread_id.filter(|_| opens)?,
            account: row.account.clone(),
            account_uses_labels: row.account_uses_labels,
            folder: row.folder.clone(),
            from_trash: row.from_trash,
            listed: row.listed,
            // Of a conversation in the Inbox only some can be there.
            archive_list: match row.archive_list {
                ArchiveList::Inbox => ArchiveList::InboxPart,
                list => list,
            },
        })
    }
}

/// The reader's conversation as a refresh found it, when the rows it read
/// leave it out and more rows follow them, or the list is a search.
#[derive(Clone, Debug)]
pub struct OpenRow {
    pub id: i32,
    /// Its row as the list has it now, or None once the list no longer has
    /// it.
    pub row: Option<MailMessage>,
    /// The list is a search that found it only until it was read.
    pub read_since: bool,
}

/// What a search of the servers found, for the mail list.
pub struct ServerFound {
    /// The list rows it found: conversations, or messages in a list without
    /// them.
    pub rows: Vec<i32>,
    /// Where each account's search goes on from. An account that found all
    /// its server has isn't here.
    pub cursors: Vec<(i64, ServerSearchCursor)>,
    /// The accounts whose search failed, with why.
    pub failed: Vec<(i64, String)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MailCursor {
    Thread(ThreadCursor),
    Search(SearchCursor),
    Message(MessageCursor),
    MessageSearch(MessageSearchCursor),
}

/// Why a draft doesn't open in a composer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DraftRefused {
    /// Its folders don't let it go back into Drafts.
    NotAllowed,
    /// The user has to sign in to its account again first.
    SignIn,
    /// Some of it is still on the server, which can't be reached.
    Unreachable,
    /// The server doesn't send its text.
    NotDownloaded,
    Failed(String),
}

impl DraftRefused {
    fn from_core(error: CoreError) -> Self {
        match error {
            CoreError::NotAllowed(_) => Self::NotAllowed,
            CoreError::NeedsReauth => Self::SignIn,
            CoreError::Offline | CoreError::NotConnected(_) => Self::Unreachable,
            CoreError::NotFound(what) if what == flectar_mail_core::DRAFT_TEXT => {
                Self::NotDownloaded
            }
            error => Self::Failed(error.to_string()),
        }
    }
}

/// What an action on a mail-list row applies to: its conversation, or the one
/// message the row shows. Tab routing and snooze are a conversation's either way.
/// A row in Drafts stands for the drafts of its conversation: what takes mail
/// away takes those alone, and marks are the conversation's. So does a row of
/// any list whose conversation is only drafts in Drafts. A row in Scheduled
/// stands for the scheduled messages of its conversation in the same way.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MailTarget {
    Thread(i64),
    Message { id: i64, thread_id: i64 },
    Drafts(i64),
    Scheduled(i64),
}

impl MailTarget {
    /// The target of a row, when it is backed by the mail core.
    pub fn of(row: &MailMessage) -> Option<Self> {
        let thread_id = row.thread_id?;
        Some(match row.message_id {
            Some(id) => Self::Message { id, thread_id },
            None if row.in_scheduled => Self::Scheduled(thread_id),
            None if row.is_draft() => Self::Drafts(thread_id),
            // With one in Trash as well, Delete is for that too.
            None if row.rights.unsent && row.in_trash == InTrash::None => Self::Drafts(thread_id),
            None => Self::Thread(thread_id),
        })
    }

    pub fn thread_id(self) -> i64 {
        match self {
            Self::Thread(thread_id)
            | Self::Message { thread_id, .. }
            | Self::Drafts(thread_id)
            | Self::Scheduled(thread_id) => thread_id,
        }
    }

    fn action_target(self) -> ActionTarget {
        match self {
            Self::Thread(thread_id) | Self::Drafts(thread_id) | Self::Scheduled(thread_id) => {
                ActionTarget::Threads(vec![thread_id])
            }
            Self::Message { id, .. } => ActionTarget::Messages(vec![id]),
        }
    }

    /// What a move or a deletion takes.
    fn taken_target(self) -> ActionTarget {
        match self {
            Self::Drafts(thread_id) => ActionTarget::Drafts(vec![thread_id]),
            // The queue of mail actions names these messages before it takes
            // them.
            Self::Scheduled(_) => ActionTarget::Messages(Vec::new()),
            target => target.action_target(),
        }
    }

    /// What an action of `kind` applies to.
    fn target_of(self, kind: ActionKind) -> ActionTarget {
        if kind.moves_mail() || kind == ActionKind::DeletePermanently {
            self.taken_target()
        } else {
            self.action_target()
        }
    }
}

/// What a list shows a conversation for, which its reader opens on: its
/// soonest scheduled draft in Scheduled, its newest draft in Drafts, its last
/// message in Trash, and its last one that isn't an unsent draft elsewhere.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ListedFor {
    Send,
    Draft,
    Trash,
    Mail,
}

#[derive(Clone, Debug)]
pub struct MailConversation {
    pub messages: Vec<MailMessage>,
    /// The message it opens on, whose body it has: the one asked for, else
    /// the one its list is about.
    pub opens_on: i64,
}

impl MailConversation {
    /// Where the message it opens on is in `messages`.
    pub fn opening_index(&self) -> usize {
        self.messages
            .iter()
            .position(|message| i64::from(message.id) == self.opens_on)
            .unwrap_or(self.messages.len().saturating_sub(1))
    }
}

/// The accounts and the scheduled sends, which conversation windows that load
/// at once read once for all of them.
#[cfg(desktop)]
#[derive(Default)]
pub struct WindowReads(tokio::sync::OnceCell<(Vec<Account>, Vec<ScheduledSend>)>);

#[derive(Clone, Debug)]
pub struct MailMetadata {
    pub account_revision: u64,
    pub scope: Scope,
    pub inbox_count: usize,
    pub mailboxes: Vec<MailboxEntry>,
    pub unified_mailboxes: Vec<MailboxEntry>,
    pub sidebar_badges: SidebarBadges,
    /// The built-in mailboxes of the shown accounts that hold mail, for the
    /// sidebar's "If not empty" (#665).
    pub non_empty_views: crate::sidebar_views::NonEmptyViews,
    pub saved_searches: Vec<SavedSearchEntry>,
    /// The folders and labels kept at the top of the sidebar, in their order.
    pub favorites: Vec<Favorite>,
    /// The account of local mail, which an import or its first folder
    /// creates.
    pub local_mail: Option<i64>,
    /// Unread mail of `scope` older than the mail history this device
    /// keeps, which only the server has.
    pub server_only_unread: u32,
    /// What the server said of each folder whose sync it turns down, by
    /// folder id (#979).
    pub folder_refusals: std::collections::HashMap<i64, String>,
}

/// A search kept in the sidebar, with the unread mail it finds here.
#[derive(Clone, Debug, PartialEq)]
pub struct SavedSearchEntry {
    pub id: i64,
    pub name: String,
    pub query: String,
    pub profile_id: Option<String>,
    pub unread: i64,
}

struct PageLoadContext<'a> {
    scope: Scope,
    query: &'a str,
    cursor: Option<MailCursor>,
    limit: i64,
    /// Read toward the list's start from `cursor`, for the rows before the
    /// ones shown. The page still lists them in the list's order.
    backward: bool,
    include_counts: bool,
    /// The reader's conversation, which a refresh looks for when its rows
    /// leave it out.
    open: Option<i32>,
    /// The accounts and folders the mail view shows.
    accounts: &'a [Account],
    folders: &'a [FolderInfo],
    /// The account of local mail, if there is any.
    local_mail: Option<i64>,
    /// The active profile's accounts, if one is set.
    profile: Option<&'a [i64]>,
    /// Every connected account, shown or not.
    account_count: usize,
}

/// What a page read is for.
#[derive(Clone, Copy)]
enum PageRead {
    /// The rows from the cursor on, with the sidebar's counts when asked.
    Rows { include_counts: bool },
    /// The rows before the cursor, toward the list's start.
    Earlier,
    /// The rows from the cursor on, and the reader's conversation `open`
    /// when they leave it out.
    Refresh { open: Option<i32> },
}

/// The mailbox or search a page's rows are of.
#[derive(Clone, Copy)]
struct ListRead<'a> {
    grouping: MailGrouping,
    resolved: &'a ScopeResolution,
    /// The profile's accounts, for a list that covers them all.
    profile_accounts: Option<&'a [i64]>,
    query: &'a str,
    accounts: &'a [Account],
    sends: &'a [ScheduledSend],
    /// The folders that the rows' details name, for a list with columns that
    /// show them.
    details: Option<&'a [FolderInfo]>,
}

/// Whether the mail view shows `account_id`: every account does unless a
/// profile, given by its sorted accounts, is active.
fn profile_shows(profile: Option<&[i64]>, account_id: i64) -> bool {
    profile.is_none_or(|accounts| accounts.binary_search(&account_id).is_ok())
}

/// Local mail belongs to no account, so every profile shows it.
fn with_local_mail(profile: Option<Arc<[i64]>>, local_mail: Option<i64>) -> Option<Arc<[i64]>> {
    match (profile, local_mail) {
        (Some(accounts), Some(local)) => match accounts.binary_search(&local) {
            Ok(_) => Some(accounts),
            Err(position) => {
                let mut accounts = accounts.to_vec();
                accounts.insert(position, local);
                Some(accounts.into())
            }
        },
        (profile, _) => profile,
    }
}

/// Keep the accounts and folders the mail view shows with `profile`.
fn retain_profile_accounts(
    profile: Option<&[i64]>,
    accounts: &mut Vec<Account>,
    folders: &mut Vec<FolderInfo>,
) {
    accounts.retain(|account| profile_shows(profile, account.id));
    folders.retain(|folder| profile_shows(profile, folder.account_id));
}

/// Keep shared labels and the labels of accounts shown with `profile`.
fn retain_profile_labels(profile: Option<&[i64]>, labels: &mut Vec<Label>) {
    labels.retain(|label| {
        label
            .owner_account_id
            .is_none_or(|owner| profile_shows(profile, owner))
    });
}

/// The preview line of a message in the list and in a conversation. It stays
/// empty while nothing is known of the text, as with only headers downloaded,
/// and for a message without any.
pub fn display_preview(preview: &str) -> &str {
    if preview.trim().is_empty() {
        ""
    } else {
        preview
    }
}

/// What the reader shows of a message whose body hasn't arrived: its
/// preview, which is the message's own text, so it goes in escaped.
pub fn preview_document(preview: &str) -> String {
    format!(
        "<html><body style=\"font-family:Arial,sans-serif;padding:32px;line-height:1.6;color:#303348\"><p>{}</p></body></html>",
        crate::email_document::escape(display_preview(preview))
    )
}

/// How long a refresh the user asked for waits for the servers, as the core
/// waits for an Inbox. Changes that come later still show.
const REFRESH_LIMIT: std::time::Duration = std::time::Duration::from_secs(45);

/// Why the core did not start.
#[derive(Debug)]
pub struct StartFailure {
    /// The core's words for it, which the diagnostics hold.
    pub message: String,
    /// The store SQLite called damaged, when that stopped the start (#869).
    pub damaged: Option<flectar_mail_core::db::StoreKind>,
}

/// Thin native host adapter over the existing offline-first mail core.
/// Authentication, synchronization, persistence, folder discovery, draft
/// saving, and sending remain owned by flectar-mail-core rather than being
/// copied
/// into the Slint application.
#[derive(Clone)]
pub struct CoreMailSource {
    core: Arc<Core>,
    account_revision: Arc<std::sync::atomic::AtomicU64>,
    /// The active profile's accounts, sorted; the mail view shows only these.
    /// `None` shows every account.
    profile_accounts: Arc<std::sync::Mutex<Option<Arc<[i64]>>>>,
    /// Whether mail lists show conversations or each message on its own.
    grouping: Arc<std::sync::Mutex<MailGrouping>>,
    /// The lists shown oldest first; every other list is newest first.
    oldest_first: Arc<std::sync::Mutex<std::collections::HashSet<Scope>>>,
    pub(crate) repeated_ends: Arc<crate::repeated_ends::RepeatedEnds>,
    list_columns: Arc<std::sync::Mutex<ListColumns>>,
}

/// The columns of every mail list.
#[derive(Default)]
struct ListColumns {
    own: std::collections::HashMap<Scope, Columns>,
    /// Those of a list without its own.
    rest: Columns,
}

/// Accounts changed outside the window, such as on another device through
/// Flectar Mail Sync.
#[derive(Clone)]
pub(crate) struct AccountChangeNotice(Arc<std::sync::atomic::AtomicU64>);

impl AccountChangeNotice {
    /// Snapshots of the accounts read before must not be applied.
    pub(crate) fn note(&self) {
        self.0.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    }
}

pub struct AccountSnapshot {
    pub revision: u64,
    pub accounts: Vec<Account>,
    pub configs: Vec<AccountConfig>,
}

impl CoreMailSource {
    pub fn account_revision(&self) -> u64 {
        self.account_revision
            .load(std::sync::atomic::Ordering::Acquire)
    }

    /// Show only these accounts in the mail view, or every account with
    /// `None`. Returns whether that changed; pages and counts loaded for the
    /// previous accounts are then out of date.
    pub fn set_profile_accounts(&self, accounts: Option<Vec<i64>>) -> bool {
        let accounts = accounts.map(|mut accounts| {
            accounts.sort_unstable();
            accounts.dedup();
            Arc::<[i64]>::from(accounts)
        });
        {
            let mut current = self
                .profile_accounts
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if *current == accounts {
                return false;
            }
            *current = accounts;
        }
        // After the new accounts are in place: a load that reads the new
        // revision also reads them.
        self.account_revision
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        true
    }

    /// Show conversations, or each message on its own. Returns whether that
    /// changed; pages and counts loaded in the other grouping are then out of
    /// date.
    pub fn set_grouping(&self, grouping: MailGrouping) -> bool {
        {
            let mut current = self
                .grouping
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if *current == grouping {
                return false;
            }
            *current = grouping;
        }
        // After the new grouping is in place: a load that reads the new
        // revision also reads it.
        self.account_revision
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        true
    }

    pub fn grouping(&self) -> MailGrouping {
        *self
            .grouping
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The order `scope` lists its mail in.
    pub fn order(&self, scope: Scope) -> ListOrder {
        let oldest_first = self
            .oldest_first
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if oldest_first.contains(&scope) {
            ListOrder::OldestFirst
        } else {
            ListOrder::NewestFirst
        }
    }

    /// List `scope` in `order` from now on. Returns whether that changed;
    /// pages loaded in the other order are then out of date. `save_order`
    /// keeps it for later sessions.
    pub fn set_order(&self, scope: Scope, order: ListOrder) -> bool {
        {
            let mut oldest_first = self
                .oldest_first
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let changed = match order {
                ListOrder::OldestFirst => oldest_first.insert(scope),
                ListOrder::NewestFirst => oldest_first.remove(&scope),
            };
            if !changed {
                return false;
            }
        }
        // After the new order is in place: a load that reads the new
        // revision also reads it.
        self.account_revision
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        true
    }

    /// Every list is newest first again and without columns, as after deleting
    /// all local data.
    pub fn forget_list_choices(&self) {
        self.oldest_first
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
        *self.list_columns() = ListColumns::default();
        self.account_revision
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    }

    fn list_columns(&self) -> std::sync::MutexGuard<'_, ListColumns> {
        self.list_columns
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The columns `scope` shows its mail with.
    pub(crate) fn columns(&self, scope: Scope) -> Columns {
        let columns = self.list_columns();
        columns.own.get(&scope).unwrap_or(&columns.rest).clone()
    }

    /// Whether any list shows as a table.
    pub(crate) fn has_tables(&self) -> bool {
        let columns = self.list_columns();
        let mut all = columns.own.values().chain([&columns.rest]);
        all.any(Columns::is_table)
    }

    /// Show `scope` with `columns` from now on. Returns whether they show
    /// details that its rows were loaded without; those rows are then out of
    /// date. `save_columns` keeps them for later sessions.
    pub(crate) fn set_columns(&self, scope: Scope, columns: Columns) -> bool {
        let lacks_details = columns.show_details() && !self.columns(scope).show_details();
        self.list_columns().own.insert(scope, columns);
        if lacks_details {
            // After the new columns are in place: a load that reads the new
            // revision also reads them.
            self.account_revision
                .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        }
        lacks_details
    }

    /// Show every list with the columns of `scope`, also one without any.
    pub(crate) fn show_columns_everywhere(&self, scope: Scope) {
        let rest = self.columns(scope);
        *self.list_columns() = ListColumns {
            rest,
            ..ListColumns::default()
        };
    }

    /// Keep the columns `scope` has by now for later sessions. Fails for a
    /// list whose folder, label or account is gone.
    pub(crate) async fn save_columns(&self, scope: Scope) -> Result<(), String> {
        let columns = self.columns(scope).to_string();
        self.core
            .set_list_columns(scope.to_string(), list_owner(scope), columns)
            .await
            .map_err(|error| error.to_string())
    }

    /// Keep the columns of `scope` as those of every list.
    pub(crate) async fn save_columns_everywhere(&self, scope: Scope) -> Result<(), String> {
        self.core
            .set_every_list_columns(self.columns(scope).to_string())
            .await
            .map_err(|error| error.to_string())
    }

    /// Keep `scope` in `order` for later sessions. Fails for a list whose
    /// folder, label or account is gone.
    pub async fn save_order(&self, scope: Scope, order: ListOrder) -> Result<(), String> {
        self.core
            .set_list_order(scope.to_string(), list_owner(scope), order)
            .await
            .map_err(|error| error.to_string())
    }

    fn profile_accounts(&self) -> Option<Arc<[i64]>> {
        self.profile_accounts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub async fn load_local_mail(
        &self,
    ) -> Result<Option<flectar_mail_core::models::LocalMail>, String> {
        self.core
            .local_mail()
            .await
            .map_err(|error| error.to_string())
    }

    async fn load_local_mail_account(&self) -> Result<Option<i64>, String> {
        self.core
            .local_mail_account()
            .await
            .map_err(|error| error.to_string())
    }

    /// The accounts as they are now. A second read settles one that failed or
    /// that a change overtook, so an account just added isn't missing.
    pub async fn load_account_snapshot(&self) -> Result<AccountSnapshot, String> {
        match self.read_account_snapshot().await {
            Ok(snapshot) if snapshot.revision == self.account_revision() => Ok(snapshot),
            _ => self.read_account_snapshot().await,
        }
    }

    async fn read_account_snapshot(&self) -> Result<AccountSnapshot, String> {
        let revision = self.account_revision();
        let (accounts, configs) =
            tokio::try_join!(self.load_accounts(), self.load_account_configs())?;
        Ok(AccountSnapshot {
            revision,
            accounts,
            configs,
        })
    }

    /// Whether the notification an account showed for a message is still
    /// about the message that has its number.
    pub(crate) async fn notification_names_its_message(
        &self,
        account_id: i64,
        message_id: i64,
    ) -> Result<bool, String> {
        self.core
            .notification_names_its_message(account_id, message_id)
            .await
            .map_err(|error| error.to_string())
    }

    pub(crate) fn account_preferences_core(&self) -> Arc<Core> {
        Arc::clone(&self.core)
    }

    pub(crate) fn file_core(&self) -> Arc<Core> {
        Arc::clone(&self.core)
    }

    /// Flectar Mail Sync's settings call the core directly.
    pub(crate) fn device_sync_core(&self) -> Arc<Core> {
        Arc::clone(&self.core)
    }

    /// A way to say accounts changed outside this window, which doesn't keep
    /// the core alive.
    pub(crate) fn account_change_notice(&self) -> AccountChangeNotice {
        AccountChangeNotice(Arc::clone(&self.account_revision))
    }
    pub async fn start(
        paths: Paths,
        credentials: flectar_mail_core::accounts::credentials::CredentialStoreHandle,
        oauth_redirects: flectar_mail_core::oauth::redirect::OAuthRedirectBrokerHandle,
    ) -> Result<Self, StartFailure> {
        let core = Core::start_mail_ui_with_platform(paths, credentials, oauth_redirects)
            .await
            .map_err(|error| StartFailure {
                damaged: error.damaged_store(),
                message: error.to_string(),
            })?;
        // A list whose saved order can't be read is newest first, as before
        // it was turned around.
        let oldest_first =
            oldest_first_scopes(core.oldest_first_lists().await.unwrap_or_else(|error| {
                tracing::warn!(%error, "mail list orders could not be read");
                Vec::new()
            }));
        // Without its saved columns a list shows its mail as rows of text.
        let list_columns = saved_columns(core.list_columns().await.unwrap_or_else(|error| {
            tracing::warn!(%error, "mail list columns could not be read");
            Vec::new()
        }));
        Ok(Self {
            core: Arc::new(core),
            account_revision: Arc::default(),
            profile_accounts: Arc::default(),
            grouping: Arc::default(),
            oldest_first: Arc::new(std::sync::Mutex::new(oldest_first)),
            repeated_ends: Arc::default(),
            list_columns: Arc::new(std::sync::Mutex::new(list_columns)),
        })
    }

    /// Release background synchronization only after Slint has accepted the
    /// startup snapshot. This keeps sync from competing with the first visible
    /// frame.
    pub fn notify_ui_ready(&self) {
        self.core.notify_ui_ready();
    }

    /// Searches the servers of `accounts` for `query`, past the mail kept
    /// here, going on from `cursors`. The list's search shows what they find
    /// from then on.
    pub async fn search_server(
        &self,
        query: String,
        accounts: Vec<i64>,
        cursors: Vec<(i64, ServerSearchCursor)>,
    ) -> Result<ServerFound, String> {
        let page = self
            .core
            .search_server(query, accounts, cursors, crate::server_search::PAGE)
            .await
            .map_err(|error| error.to_string())?;
        let rows = match self.grouping() {
            MailGrouping::Conversations => page
                .threads
                .iter()
                .filter_map(|thread| i32::try_from(thread.id).ok())
                .collect(),
            MailGrouping::Messages => page
                .messages
                .iter()
                .filter_map(|message| i32::try_from(message.id).ok())
                .collect(),
        };
        Ok(ServerFound {
            rows,
            cursors: page.cursors,
            failed: page.failed,
        })
    }

    pub async fn load_page(
        &self,
        scope: Scope,
        query: &str,
        cursor: Option<MailCursor>,
        limit: i64,
        include_counts: bool,
    ) -> Result<MailPage, String> {
        self.read_page(
            scope,
            query,
            cursor,
            limit,
            PageRead::Rows { include_counts },
        )
        .await
    }

    /// The rows of `scope` before the shown ones, which start with the row
    /// whose own cursor is `first`, in the list's order. The page's
    /// `next_cursor` reads on toward the list's start, and is None once that
    /// is reached.
    pub async fn load_earlier(
        &self,
        scope: Scope,
        first: MailCursor,
        limit: i64,
    ) -> Result<MailPage, String> {
        self.read_page(scope, "", Some(first), limit, PageRead::Earlier)
            .await
    }

    /// The rows of `scope` from list row `row` on, for a row further down
    /// than one read goes. A row that is gone gives the list's start.
    pub async fn load_page_from_row(
        &self,
        scope: Scope,
        row: i32,
        limit: i64,
    ) -> Result<MailPage, String> {
        let grouping = self.grouping();
        let start = self
            .core
            .row_time(grouping, i64::from(row))
            .await
            .map_err(|error| error.to_string())?
            .map(|time| cursor_before(grouping, time, i64::from(row), self.order(scope)));
        self.load_page(scope, "", start, limit, false).await
    }

    /// The rows a refresh reads, as [`Self::load_page`] gives them. When they
    /// leave out `open`, the reader's conversation, and more rows follow, it
    /// also looks for that conversation: mail that arrived since may have
    /// pushed its row further down, and then it has not left the list. A
    /// search looks in any case, as one for unread mail stops finding the
    /// conversation by the reader showing it.
    pub async fn refresh_page(
        &self,
        scope: Scope,
        query: &str,
        cursor: Option<MailCursor>,
        limit: i64,
        open: Option<i32>,
    ) -> Result<MailPage, String> {
        self.read_page(scope, query, cursor, limit, PageRead::Refresh { open })
            .await
    }

    async fn read_page(
        &self,
        scope: Scope,
        query: &str,
        cursor: Option<MailCursor>,
        limit: i64,
        read: PageRead,
    ) -> Result<MailPage, String> {
        let (include_counts, backward, open) = match read {
            PageRead::Rows { include_counts } => (include_counts, false, None),
            PageRead::Earlier => (false, true, None),
            PageRead::Refresh { open } => (false, false, open),
        };
        let revision = self.account_revision();
        let profile = self.profile_accounts();
        let mut accounts = self
            .core
            .list_accounts()
            .await
            .map_err(|error| error.to_string())?;
        let mut folders = self
            .core
            .list_shown_folders(None)
            .await
            .map_err(|error| error.to_string())?;
        let local_mail = self.load_local_mail_account().await?;
        let profile = with_local_mail(profile, local_mail);
        let account_count = accounts.len();
        retain_profile_accounts(profile.as_deref(), &mut accounts, &mut folders);
        self.load_page_with_context(PageLoadContext {
            scope,
            query,
            cursor,
            limit,
            backward,
            include_counts,
            open,
            accounts: &accounts,
            folders: &folders,
            local_mail,
            profile: profile.as_deref(),
            account_count,
        })
        .await
        .map(|mut page| {
            page.account_revision = revision;
            page
        })
    }

    /// Mark everything `scope` lists as read (#234): a whole mailbox on its
    /// server too, part of one as ordinary read actions. The list is the one
    /// [`Self::load_page`] shows for the scope.
    pub async fn mark_all_read(&self, scope: Scope) -> Result<Acted, String> {
        let profile = self.profile_accounts();
        let mut accounts = self
            .core
            .list_accounts()
            .await
            .map_err(|error| error.to_string())?;
        let mut folders = self
            .core
            .list_shown_folders(None)
            .await
            .map_err(|error| error.to_string())?;
        let local_mail = self.load_local_mail_account().await?;
        let profile = with_local_mail(profile, local_mail);
        retain_profile_accounts(profile.as_deref(), &mut accounts, &mut folders);
        let mut labels = self
            .core
            .list_labels()
            .await
            .map_err(|error| error.to_string())?;
        retain_profile_labels(profile.as_deref(), &mut labels);
        let mut resolved = resolve_scope(scope, &folders, &labels);
        if resolved
            .account_id
            .is_some_and(|account_id| !profile_shows(profile.as_deref(), account_id))
        {
            resolved = resolve_scope(Scope::UNIFIED_INBOX, &folders, &labels);
        }
        let profile_accounts = profile
            .as_deref()
            .filter(|_| resolved.account_id.is_none())
            .map(<[i64]>::to_vec);
        Acted::from_core(
            self.core
                .mark_all_read(
                    resolved.view,
                    resolved.split_id,
                    resolved.account_id,
                    profile_accounts,
                    resolved.label_id,
                    resolved.folder_id,
                )
                .await,
        )
    }

    /// Startup needs the account list and first page together. Loading them in
    /// one adapter call avoids querying accounts a second time while retaining
    /// the account list if folder/page projection happens to fail.
    pub async fn load_startup_page(
        &self,
        preferred_scope: Scope,
        limit: i64,
    ) -> Result<(Vec<Account>, Scope, Option<MailPage>), String> {
        let profile = self.profile_accounts();
        let accounts = self
            .core
            .list_accounts()
            .await
            .map_err(|error| error.to_string())?;
        let mut shown = accounts.clone();
        let local_mail = self.load_local_mail_account().await?;
        let profile = with_local_mail(profile, local_mail);
        let (scope, page) = match self.core.list_shown_folders(None).await {
            Ok(mut folders) => {
                retain_profile_accounts(profile.as_deref(), &mut shown, &mut folders);
                let mut labels = self.core.list_labels().await.unwrap_or_default();
                retain_profile_labels(profile.as_deref(), &mut labels);
                let scope =
                    validated_startup_scope(preferred_scope, &shown, &folders, local_mail, &labels);
                let page = self
                    .load_page_with_context(PageLoadContext {
                        scope,
                        query: "",
                        cursor: None,
                        limit,
                        backward: false,
                        include_counts: false,
                        open: None,
                        accounts: &shown,
                        folders: &folders,
                        local_mail,
                        profile: profile.as_deref(),
                        account_count: accounts.len(),
                    })
                    .await
                    .ok();
                (scope, page)
            }
            Err(_) => {
                shown.retain(|account| profile_shows(profile.as_deref(), account.id));
                (Scope::UNIFIED_INBOX.visible_for(&shown), None)
            }
        };
        Ok((accounts, scope, page))
    }

    /// Load exact sidebar badges independently of the latency-sensitive message
    /// page. Core events can therefore update counters live without delaying
    /// list rendering.
    pub async fn load_mail_metadata(&self, scope: Scope) -> Result<MailMetadata, String> {
        let revision = self.account_revision();
        let profile = self.profile_accounts();
        let mut accounts = self
            .core
            .list_accounts()
            .await
            .map_err(|error| error.to_string())?;
        let mut folders = self
            .core
            .list_shown_folders(None)
            .await
            .map_err(|error| error.to_string())?;
        let local_mail = self.load_local_mail_account().await?;
        let profile = with_local_mail(profile, local_mail);
        retain_profile_accounts(profile.as_deref(), &mut accounts, &mut folders);
        self.load_mail_metadata_with_context(
            scope,
            &accounts,
            &folders,
            local_mail,
            profile.as_deref(),
        )
        .await
        .map(|mut metadata| {
            metadata.account_revision = revision;
            metadata
        })
    }

    /// The saved searches the sidebar shows with the profile in view, each
    /// with its unread mail.
    pub async fn saved_searches(&self) -> Result<Vec<SavedSearchEntry>, String> {
        let local_mail = self.load_local_mail_account().await?;
        let shown = with_local_mail(self.profile_accounts(), local_mail);
        self.saved_searches_for(shown.as_deref()).await
    }

    /// The saved searches of the profile in view and those of every profile,
    /// counted in `shown`, the accounts the view shows, or every account.
    async fn saved_searches_for(
        &self,
        shown: Option<&[i64]>,
    ) -> Result<Vec<SavedSearchEntry>, String> {
        let settings = self
            .core
            .get_settings()
            .await
            .map_err(|error| error.to_string())?;
        if settings.saved_searches.is_empty() {
            return Ok(Vec::new());
        }
        let counts = self
            .core
            .saved_search_counts(
                self.grouping() == MailGrouping::Conversations,
                shown.map(<[i64]>::to_vec),
            )
            .await
            .map_err(|error| error.to_string())?;
        let active = settings.active_mail_profile;
        Ok(settings
            .saved_searches
            .into_iter()
            .filter(|saved| saved.profile_id.is_none() || saved.profile_id == active)
            .map(|saved| SavedSearchEntry {
                unread: counts
                    .iter()
                    .find(|(id, _)| *id == saved.id)
                    .map_or(0, |(_, unread)| *unread),
                id: saved.id,
                name: saved.name,
                query: saved.query,
                profile_id: saved.profile_id,
            })
            .collect())
    }

    /// Keeps a search in the sidebar, or changes one kept there.
    pub async fn save_search(
        &self,
        id: Option<i64>,
        name: String,
        query: String,
        profile_id: Option<String>,
    ) -> Result<(), String> {
        self.core
            .save_search(id, name, query, profile_id)
            .await
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    /// Takes a search out of the sidebar. Its mail stays where it is.
    pub async fn delete_saved_search(&self, id: i64) -> Result<(), String> {
        self.core
            .delete_saved_search(id)
            .await
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    /// Moves a saved search to `index` in the sidebar's order.
    pub async fn move_saved_search(&self, id: i64, index: usize) -> Result<(), String> {
        self.core
            .move_saved_search(id, index)
            .await
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    async fn load_mail_metadata_with_context(
        &self,
        scope: Scope,
        accounts: &[Account],
        folders: &[FolderInfo],
        local_mail: Option<i64>,
        profile: Option<&[i64]>,
    ) -> Result<MailMetadata, String> {
        let mut badges = self
            .core
            .mailbox_badge_counts(self.grouping())
            .await
            .map_err(|error| error.to_string())?;
        // Unified totals add up the shown accounts only.
        badges.retain(|counts| profile_shows(profile, counts.account_id));
        let server_only = server_only_folders(scope, folders);
        let server_only_unread = if server_only.is_empty() {
            0
        } else {
            self.core
                .server_only_unread(server_only)
                .await
                .map_err(|error| error.to_string())?
                .map_or(0, badge)
        };
        let saved_searches = self.saved_searches_for(profile).await?;
        let favorites = self.favorites().await?;
        let folder_refusals = self
            .core
            .folder_refusals()
            .await
            .map_err(|error| error.to_string())?;
        Ok(MailMetadata {
            account_revision: self.account_revision(),
            scope,
            saved_searches,
            favorites,
            inbox_count: badges
                .iter()
                .map(|counts| counts.inbox.max(0) as usize)
                .sum(),
            mailboxes: mailbox_entries_with_counts(accounts, folders, local_mail, &badges),
            unified_mailboxes: unified_mailbox_entries(&badges),
            sidebar_badges: sidebar_badges(&badges),
            non_empty_views: crate::sidebar_views::NonEmptyViews::of(&badges),
            local_mail,
            server_only_unread,
            folder_refusals,
        })
    }

    async fn load_page_with_context(
        &self,
        context: PageLoadContext<'_>,
    ) -> Result<MailPage, String> {
        let PageLoadContext {
            scope,
            query,
            cursor,
            limit,
            backward,
            include_counts,
            open,
            accounts,
            folders,
            local_mail,
            profile,
            account_count,
        } = context;
        let mut labels = self
            .core
            .list_labels()
            .await
            .map_err(|error| error.to_string())?;
        retain_profile_labels(profile, &mut labels);
        let metadata = if include_counts {
            Some(
                self.load_mail_metadata_with_context(scope, accounts, folders, local_mail, profile)
                    .await?,
            )
        } else {
            None
        };
        let mailboxes = metadata
            .as_ref()
            .map(|metadata| metadata.mailboxes.clone())
            .unwrap_or_else(|| mailbox_entries(accounts, folders, local_mail));
        let mut resolved = resolve_scope(scope, folders, &labels);
        // The mailbox of an account the profile leaves out shows the
        // profile's inbox instead.
        if resolved
            .account_id
            .is_some_and(|account_id| !profile_shows(profile, account_id))
        {
            resolved = resolve_scope(Scope::UNIFIED_INBOX, folders, &labels);
        }
        // Unified mailboxes, categories and shared labels cover the profile's
        // accounts; an account's own mailboxes need no more than its id.
        let profile_accounts = profile.filter(|_| resolved.account_id.is_none());
        // Search results span folders, so they keep to newest first.
        let order = if query.trim().is_empty() {
            self.order(scope)
        } else {
            ListOrder::NewestFirst
        };
        // Rows before the shown ones come nearest first from the other order.
        let read_order = if backward { order.reversed() } else { order };
        let start = (!backward).then_some(cursor).flatten();

        // The Scheduled view shows when each draft goes out.
        let sends = if resolved.view == View::Scheduled {
            self.core
                .scheduled_sends()
                .await
                .map_err(|error| error.to_string())?
        } else {
            Vec::new()
        };
        let list = ListRead {
            grouping: self.grouping(),
            resolved: &resolved,
            profile_accounts,
            query,
            accounts,
            sends: &sends,
            details: self.columns(scope).show_details().then_some(folders),
        };
        let (mut messages, next_cursor) = self.list_rows(list, cursor, limit, read_order).await?;
        if backward {
            messages.reverse();
        }
        // Mail that arrives pushes the reader's conversation down the list,
        // past these rows when there is much of it. Then it is missing from
        // them without having left the list, which only the store can say.
        let open_row = match open {
            Some(id)
                if (next_cursor.is_some() || !query.trim().is_empty())
                    && !messages.iter().any(|row| row.id == id) =>
            {
                Some(self.open_row(list, order, next_cursor, id).await?)
            }
            _ => None,
        };

        Ok(MailPage {
            account_revision: self.account_revision(),
            order,
            start,
            messages,
            labels,
            mailboxes,
            next_cursor,
            account_count,
            unified_mailboxes: metadata
                .map(|metadata| metadata.unified_mailboxes)
                .unwrap_or_default(),
            open_row,
            opened: Vec::new(),
        })
    }

    /// One page of a list's rows from `cursor` on in `order`, and where the
    /// next page starts.
    async fn list_rows(
        &self,
        list: ListRead<'_>,
        cursor: Option<MailCursor>,
        limit: i64,
        order: ListOrder,
    ) -> Result<(Vec<MailMessage>, Option<MailCursor>), String> {
        let ListRead {
            grouping,
            resolved,
            profile_accounts,
            query,
            accounts,
            sends,
            details: _,
        } = list;
        let title = resolved.title.as_str();
        let (rows, next_cursor): (Vec<MailMessage>, _) = match grouping {
            MailGrouping::Messages => {
                let (rows, next_cursor) = self
                    .load_message_rows(resolved, profile_accounts, query, cursor, limit, order)
                    .await?;
                let rows = rows
                    .into_iter()
                    .filter_map(|row| message_summary_to_message(row, accounts, title))
                    .collect();
                (rows, next_cursor)
            }
            MailGrouping::Conversations => {
                let (threads, next_cursor) = self
                    .load_thread_rows(resolved, profile_accounts, query, cursor, limit, order)
                    .await?;
                let listed = self.shown_mail(query, resolved).await?;
                let rows = threads
                    .into_iter()
                    .filter_map(|thread| summary_to_message(thread, accounts, title, listed))
                    .collect();
                (rows, next_cursor)
            }
        };
        let from_trash = stays_in(query, resolved.view, roles::TRASH);
        let in_drafts = stays_in(query, resolved.view, roles::DRAFTS);
        let archive_list = ArchiveList::of(query, resolved);
        // A search there finds mail of every folder.
        let in_scheduled = resolved.view == View::Scheduled && query.trim().is_empty();
        let mut rows: Vec<_> = rows
            .into_iter()
            .map(|mut message| {
                if in_drafts {
                    message.list_in_drafts();
                } else if in_scheduled {
                    message.list_in_scheduled();
                }
                MailMessage {
                    from_trash,
                    archive_list,
                    ..shown_times(message, resolved.view, sends)
                }
            })
            .collect();
        if in_drafts || in_scheduled {
            Box::pin(self.count_unsent(&mut rows)).await?;
        }
        self.read_details(list, &mut rows).await?;
        Ok((rows, next_cursor))
    }

    /// Fills in what only the list's columns show of `rows`, which one query
    /// reads for them all.
    async fn read_details(
        &self,
        list: ListRead<'_>,
        rows: &mut [MailMessage],
    ) -> Result<(), String> {
        let Some(folders) = list.details.filter(|_| !rows.is_empty()) else {
            return Ok(());
        };
        let ids = rows.iter().map(|row| i64::from(row.id)).collect();
        let archived = match list.resolved.view {
            View::Done => {
                let accounts = list.accounts.iter().map(|account| account.id).collect();
                let archived = self.core.archived_folders(accounts).await;
                archived.map_err(|error| error.to_string())?
            }
            _ => Vec::new(),
        };
        let listed = listed_mail(list, folders, archived);
        let details = self
            .core
            .row_details(list.grouping, ids, listed.clone())
            .await
            .map_err(|error| error.to_string())?;
        for row in rows {
            row.details = details
                .get(&i64::from(row.id))
                .map(|details| shown_details(details, row.account_id, &listed, folders));
        }
        Ok(())
    }

    /// Counts for each conversation of Drafts or Scheduled the messages its
    /// row stands for, rather than all it has.
    async fn count_unsent(&self, rows: &mut [MailMessage]) -> Result<(), String> {
        let scheduled = rows.first().is_some_and(|row| row.in_scheduled);
        let threads = rows.iter().filter_map(|row| row.thread_id).collect();
        let counts = self.core.unsent_counts(threads, scheduled).await;
        let counts = counts.map_err(|error| error.to_string())?;
        for row in rows.iter_mut().filter(|row| row.message_id.is_none()) {
            let count = row.thread_id.and_then(|id| counts.get(&id)).copied();
            row.message_count = count.map_or(1, |count| count.max(1) as i64);
        }
        Ok(())
    }

    /// The reader's conversation `id` as [`Self::listed_row`] finds it.
    ///
    /// Few refreshes look, and a row is large. Inline, the look and its row
    /// made every page's read bigger, in its stack frames as in its future.
    /// So both go in boxes of their own, made here and not in that read,
    /// which holds only a pointer to them.
    #[inline(never)]
    fn open_row<'a>(
        &'a self,
        list: ListRead<'a>,
        order: ListOrder,
        next: Option<MailCursor>,
        id: i32,
    ) -> Pin<Box<dyn Future<Output = Result<Box<OpenRow>, String>> + Send + 'a>> {
        Box::pin(async move {
            // A search read to its end has only what stopped matching.
            let mut row = match next {
                Some(_) => self.listed_row(list, order, next, id, false).await?,
                None => None,
            };
            let mut read_since = false;
            if row.is_none() && !list.query.trim().is_empty() {
                row = self.listed_row(list, order, next, id, true).await?;
                read_since = row.is_some();
            }
            Ok(Box::new(OpenRow {
                id,
                row,
                read_since,
            }))
        })
    }

    /// Row `id` as the list has it now, wherever in the list that is, or
    /// None when the list no longer has it. `next` is where the list's rows
    /// go on. With `read_too` a search also has what it found until that was
    /// read.
    async fn listed_row(
        &self,
        list: ListRead<'_>,
        order: ListOrder,
        next: Option<MailCursor>,
        id: i32,
        read_too: bool,
    ) -> Result<Option<MailMessage>, String> {
        let relaxed = match next {
            Some(MailCursor::Search(cursor)) => cursor.relaxed,
            Some(MailCursor::MessageSearch(cursor)) => cursor.relaxed,
            // A search read to its end doesn't say, and any of its words
            // match whatever all of them do.
            None => true,
            Some(MailCursor::Thread(_) | MailCursor::Message(_)) => {
                // Mail that arrives in the conversation between the two
                // reads moves it, so a look that misses it is made again from
                // where it is by then. A few times at most, were it to keep
                // moving.
                let mut missed_at = None;
                for _ in 0..3 {
                    let time = self
                        .core
                        .row_time(list.grouping, i64::from(id))
                        .await
                        .map_err(|error| error.to_string())?;
                    // Gone, or still where the last look missed it.
                    let Some(time) = time.filter(|time| missed_at != Some(*time)) else {
                        break;
                    };
                    // A mailbox from that row on starts with it, if it has it.
                    let start = cursor_before(list.grouping, time, i64::from(id), order);
                    let (rows, _) = self.list_rows(list, Some(start), 1, order).await?;
                    if let Some(row) = rows.into_iter().next().filter(|row| row.id == id) {
                        return Ok(Some(row));
                    }
                    missed_at = Some(time);
                }
                return Ok(None);
            }
        };
        // A search lists a row for as long as it matches.
        let query = scoped_search_query(list.query, list.resolved.view);
        let (account_id, account_ids) = match list.profile_accounts {
            Some(accounts) => (None, Some(accounts.to_vec())),
            None => (list.resolved.account_id, None),
        };
        let title = list.resolved.title.as_str();
        let listed = self.shown_mail(list.query, list.resolved).await?;
        let row = match list.grouping {
            MailGrouping::Conversations => self
                .core
                .search_thread_row(
                    query,
                    account_id,
                    account_ids,
                    i64::from(id),
                    relaxed,
                    read_too,
                )
                .await
                .map_err(|error| error.to_string())?
                .and_then(|thread| summary_to_message(thread, list.accounts, title, listed)),
            MailGrouping::Messages => self
                .core
                .search_message_row(
                    query,
                    account_id,
                    account_ids,
                    i64::from(id),
                    relaxed,
                    read_too,
                )
                .await
                .map_err(|error| error.to_string())?
                .and_then(|message| message_summary_to_message(message, list.accounts, title)),
        };
        let from_trash = stays_in(list.query, list.resolved.view, roles::TRASH);
        let in_drafts = stays_in(list.query, list.resolved.view, roles::DRAFTS);
        let mut row = row.map(|mut message| {
            if in_drafts {
                message.list_in_drafts();
            }
            MailMessage {
                from_trash,
                archive_list: ArchiveList::of(list.query, list.resolved),
                ..shown_times(message, list.resolved.view, list.sends)
            }
        });
        if in_drafts {
            self.count_unsent(row.as_mut_slice()).await?;
        }
        self.read_details(list, row.as_mut_slice()).await?;
        Ok(row)
    }

    /// Which messages of a conversation the list of `query` in `resolved` is
    /// about.
    async fn shown_mail(
        &self,
        query: &str,
        resolved: &ScopeResolution,
    ) -> Result<ShownMail, String> {
        if stays_in(query, resolved.view, roles::TRASH) {
            return Ok(ShownMail::Trash);
        }
        if stays_in(query, resolved.view, roles::SPAM) {
            return Ok(ShownMail::Spam);
        }
        match (resolved.view, resolved.folder_id) {
            // A search from any other folder looks in all of them.
            (View::All, Some(folder)) if query.trim().is_empty() => self
                .core
                .shown_in_folder(folder)
                .await
                .map_err(|error| error.to_string()),
            _ => Ok(ShownMail::Kept),
        }
    }

    /// One page of the mailbox or search as conversations.
    async fn load_thread_rows(
        &self,
        resolved: &ScopeResolution,
        profile_accounts: Option<&[i64]>,
        query: &str,
        cursor: Option<MailCursor>,
        limit: i64,
        order: ListOrder,
    ) -> Result<(Vec<ThreadSummary>, Option<MailCursor>), String> {
        Ok(if query.trim().is_empty() {
            let cursor = match cursor {
                None => None,
                Some(MailCursor::Thread(cursor)) => Some(cursor),
                Some(_) => return Err("this cursor belongs to another list".into()),
            };
            let page = flectar_mail_core::ThreadPageRequest {
                cursor,
                limit,
                order,
            };
            let page = match profile_accounts {
                Some(accounts) => {
                    self.core
                        .list_threads_for_accounts(
                            resolved.view,
                            resolved.split_id,
                            accounts.to_vec(),
                            resolved.label_id,
                            resolved.folder_id,
                            page,
                        )
                        .await
                }
                None => {
                    self.core
                        .list_threads(
                            resolved.view,
                            resolved.split_id,
                            resolved.account_id,
                            resolved.label_id,
                            resolved.folder_id,
                            page,
                        )
                        .await
                }
            }
            .map_err(|error| error.to_string())?;
            (page.threads, page.next_cursor.map(MailCursor::Thread))
        } else {
            // The mail list is a timeline: search narrows it, then presents
            // the newest matching threads first. Relevance-ranked retrieval
            // remains available to non-UI core consumers.
            let cursor = match cursor {
                None => None,
                Some(MailCursor::Search(cursor)) => Some(cursor),
                Some(_) => return Err("this cursor belongs to another list".into()),
            };
            let query = scoped_search_query(query, resolved.view);
            let page = match profile_accounts {
                Some(accounts) => {
                    self.core
                        .search_chronological_page_for_accounts(
                            query,
                            accounts.to_vec(),
                            cursor,
                            limit,
                        )
                        .await
                }
                None => {
                    self.core
                        .search_chronological_page(query, resolved.account_id, cursor, limit)
                        .await
                }
            }
            .map_err(|error| error.to_string())?;
            (page.threads, page.next_cursor.map(MailCursor::Search))
        })
    }

    /// One page of the mailbox or search as single messages, for mail lists
    /// without conversations.
    async fn load_message_rows(
        &self,
        resolved: &ScopeResolution,
        profile_accounts: Option<&[i64]>,
        query: &str,
        cursor: Option<MailCursor>,
        limit: i64,
        order: ListOrder,
    ) -> Result<(Vec<MessageSummary>, Option<MailCursor>), String> {
        if query.trim().is_empty() {
            let cursor = match cursor {
                None => None,
                Some(MailCursor::Message(cursor)) => Some(cursor),
                Some(_) => return Err("this cursor belongs to another list".into()),
            };
            let page = flectar_mail_core::MessagePageRequest {
                cursor,
                limit,
                order,
            };
            let page = match profile_accounts {
                Some(accounts) => {
                    self.core
                        .list_messages_for_accounts(
                            resolved.view,
                            resolved.split_id,
                            accounts.to_vec(),
                            resolved.label_id,
                            resolved.folder_id,
                            page,
                        )
                        .await
                }
                None => {
                    self.core
                        .list_messages(
                            resolved.view,
                            resolved.split_id,
                            resolved.account_id,
                            resolved.label_id,
                            resolved.folder_id,
                            page,
                        )
                        .await
                }
            }
            .map_err(|error| error.to_string())?;
            return Ok((page.messages, page.next_cursor.map(MailCursor::Message)));
        }
        let cursor = match cursor {
            None => None,
            Some(MailCursor::MessageSearch(cursor)) => Some(cursor),
            Some(_) => return Err("this cursor belongs to another list".into()),
        };
        let query = scoped_search_query(query, resolved.view);
        let page = match profile_accounts {
            Some(accounts) => {
                self.core
                    .search_messages_page_for_accounts(query, accounts.to_vec(), cursor, limit)
                    .await
            }
            None => {
                self.core
                    .search_messages_page(query, resolved.account_id, cursor, limit)
                    .await
            }
        }
        .map_err(|error| error.to_string())?;
        Ok((
            page.messages,
            page.next_cursor.map(MailCursor::MessageSearch),
        ))
    }

    /// Match the list's grouping even when the notified mail isn't in the
    /// list. The row determines what marking read, archiving and deleting do.
    #[cfg(desktop)]
    pub async fn notification_row(
        &self,
        account_id: i64,
        thread_id: i64,
        message_id: i64,
    ) -> Result<Option<MailMessage>, String> {
        let Some(message) = self
            .core
            .get_message_summary(message_id)
            .await
            .map_err(|error| error.to_string())?
            .filter(|message| message.account_id == account_id && message.thread_id == thread_id)
        else {
            // The notification may have outlived its message or its account.
            return Ok(None);
        };
        let accounts = self
            .core
            .list_accounts()
            .await
            .map_err(|error| error.to_string())?;
        let folder = StandardMailbox::Inbox.label();
        Ok(match self.grouping() {
            MailGrouping::Messages => message_summary_to_message(message, &accounts, folder),
            MailGrouping::Conversations => self
                .core
                .get_thread_summary(thread_id)
                .await
                .map_err(|error| error.to_string())?
                .filter(|thread| thread.account_id == account_id)
                .and_then(|thread| {
                    summary_to_message(thread, &accounts, folder, ShownMail::default())
                }),
        })
    }

    /// Load the selected thread as independent messages. Bodies are still
    /// fetched lazily by the core and the UI expands only one message at a
    /// time, so opening a long conversation does not create a renderer per
    /// message.
    pub async fn load_conversation(
        &self,
        row: &MailMessage,
        selected_message_id: Option<i64>,
    ) -> Result<MailConversation, String> {
        self.conversation(row, selected_message_id, false, None, REPEATED_END_WAIT)
            .await?
            .ok_or_else(|| "message body is unavailable".to_owned())
    }

    /// The messages of a conversation opened in the list that the list is about,
    /// oldest first, as rows of their own with no text read.
    pub async fn read_opened(&self, row: &OpenedRow) -> Result<Vec<MailMessage>, String> {
        let messages = self
            .core
            .list_thread_messages(row.thread_id, row.listed)
            .await
            .map_err(|error| error.to_string())?;
        let sends = if messages.iter().any(|message| message.is_draft) {
            self.core
                .scheduled_sends()
                .await
                .map_err(|error| error.to_string())?
        } else {
            Vec::new()
        };
        let messages = messages.into_iter().filter_map(|message| {
            let message = message_summary_to_message(message, &[], &row.folder)?;
            let send = sends
                .iter()
                .find(|send| Some(send.draft_id) == message.message_id);
            Some(MailMessage {
                id: crate::opened_threads::row_id(message.id),
                account: row.account.clone(),
                account_uses_labels: row.account_uses_labels,
                from_trash: row.from_trash,
                listed: row.listed,
                archive_list: row.archive_list,
                snoozed_until: None,
                ..with_send(message, send)
            })
        });
        Ok(messages.collect())
    }

    /// Reads the conversations opened in the list along with a refresh of it.
    /// One that can't be read keeps the messages it shows.
    pub async fn read_opened_along(&self, page: &mut MailPage, opened: Vec<OpenedRow>) {
        for row in opened {
            match self.read_opened(&row).await {
                Ok(messages) => page.opened.push((row.id, messages)),
                Err(error) => {
                    tracing::warn!(%error, "an opened conversation could not be read again");
                }
            }
        }
    }

    /// The conversation of a window of its own, and the window's row as the
    /// core has it now. No list may show the row, or only later, so its
    /// labels can't wait for one (#1397).
    #[cfg(desktop)]
    pub async fn load_window(
        &self,
        row: &MailMessage,
        selected_message_id: Option<i64>,
        reads: &WindowReads,
    ) -> Result<(MailMessage, MailConversation), String> {
        let (accounts, sends) = reads
            .0
            .get_or_try_init(|| async {
                Ok::<_, CoreError>((
                    self.core.list_accounts().await?,
                    self.core.scheduled_sends().await?,
                ))
            })
            .await
            .map_err(|error| error.to_string())?;
        let mut current = self
            .current_row(row, accounts)
            .await?
            .unwrap_or_else(|| row.clone());
        let waits = row.in_scheduled && self.waits_in_scheduled(row).await?;
        current.in_scheduled = false;
        if waits {
            current.list_in_scheduled();
        }
        // Once its sends are cancelled, the row stands for its drafts, and
        // once they went out for the whole conversation.
        let ended = row.in_scheduled && !waits;
        if ended {
            current.send_at = None;
        }
        let mut listed = current.clone();
        if row.in_drafts || ended && !self.scheduled_went_out(row).await? {
            listed.list_in_drafts();
        }
        let conversation = self
            .conversation(
                &listed,
                selected_message_id,
                false,
                Some(sends),
                REPEATED_END_WAIT,
            )
            .await?
            .ok_or_else(|| "message body is unavailable".to_owned())?;
        // Once Drafts has nothing of it, the row stands for its other mail.
        let has_drafts = conversation
            .messages
            .iter()
            .any(|message| message.in_drafts && message.is_draft());
        let mut shown = if has_drafts { listed } else { current };
        // That is in no list, and Archive takes it from wherever it is.
        if (row.in_drafts || row.in_scheduled) && !shown.in_drafts && !shown.in_scheduled {
            shown.archive_list = ArchiveList::Wherever;
        }
        Ok((shown, conversation))
    }

    /// Whether the scheduled message that `row` showed was sent, rather than
    /// made a draft again.
    #[cfg(desktop)]
    async fn scheduled_went_out(&self, row: &MailMessage) -> Result<bool, String> {
        match (row.message_id, row.thread_id) {
            (Some(id), _) => Ok(self.went_out(id).await?.unwrap_or(true)),
            (None, Some(thread_id)) => self.last_scheduled_went_out(thread_id).await,
            (None, None) => Ok(true),
        }
    }

    /// Whether what `row` shows, its message or any of its conversation, is in
    /// Scheduled.
    #[cfg(desktop)]
    async fn waits_in_scheduled(&self, row: &MailMessage) -> Result<bool, String> {
        let Some(thread_id) = row.thread_id else {
            return Ok(false);
        };
        let scheduled = self.scheduled_messages(thread_id).await?;
        Ok(match row.message_id {
            Some(id) => scheduled.contains(&id),
            None => !scheduled.is_empty(),
        })
    }

    /// `row` as the core has it now, or None when its mail is gone.
    #[cfg(desktop)]
    async fn current_row(
        &self,
        row: &MailMessage,
        accounts: &[Account],
    ) -> Result<Option<MailMessage>, String> {
        let text = |error: CoreError| error.to_string();
        let current = match (row.message_id, row.thread_id) {
            (Some(message), _) => self
                .core
                .get_message_summary(message)
                .await
                .map_err(text)?
                .and_then(|message| message_summary_to_message(message, accounts, &row.folder)),
            (None, Some(thread)) => self
                .core
                .get_thread_summary(thread)
                .await
                .map_err(text)?
                .and_then(|thread| summary_to_message(thread, accounts, &row.folder, row.listed)),
            (None, None) => None,
        };
        Ok(current.map(|mut current| {
            // Only its list says these: whether it shows what is in Trash, what
            // Archive takes, when it comes back, and when it is sent.
            current.from_trash = row.from_trash;
            current.archive_list = row.archive_list;
            current.snoozed_until = row.snoozed_until;
            current.send_at = row.send_at;
            current
        }))
    }

    /// The conversation of a row about to be opened, as `load_conversation`
    /// loads it, but only from what is stored on this device: `None` when the
    /// body it would show isn't stored yet. Nothing is asked of the server
    /// (#1066). `wait` is how long it may take to find which end of the message
    /// repeats an earlier one, once all else is loaded.
    pub async fn load_stored_conversation(
        &self,
        row: &MailMessage,
        wait: Duration,
    ) -> Result<Option<MailConversation>, String> {
        self.conversation(row, None, true, None, wait).await
    }

    /// `sends` are the scheduled sends when they were read already.
    async fn conversation(
        &self,
        row: &MailMessage,
        selected_message_id: Option<i64>,
        stored_only: bool,
        sends: Option<&[ScheduledSend]>,
        repeated_end_wait: Duration,
    ) -> Result<Option<MailConversation>, String> {
        // A row of a list without conversations opens only its message.
        if let Some(message_id) = row.message_id {
            if !stored_only {
                self.repeated_ends.open(message_id);
            }
            let Some(message) = self.reader_body(message_id, stored_only).await? else {
                return Ok(None);
            };
            let search = self
                .repeated_ends
                .search(&self.core, &message, repeated_end_wait)
                .await;
            let reply_list = self.reply_list(&message).await;
            let reply_to_line = self.reply_to_line(&message).await;
            let sends = self.sends_for(slice::from_ref(&message), sends).await?;
            let mut message = detail_to_conversation_message(row, &message, &sends, true)
                .ok_or_else(|| "message id is out of range".to_owned())?;
            message.invitation = self.invitation_card(message_id).await;
            message.repeated_end = self
                .repeated_ends
                .result(message_id, search, repeated_end_wait, !stored_only)
                .await;
            message.reply_to_line = reply_to_line;
            message.reply_list = reply_list;
            let summary = self
                .core
                .get_message_summary(message_id)
                .await
                .map_err(|error| error.to_string())?;
            if let Some(summary) = summary {
                message.starred = summary.is_starred;
                message.reply_reminder_at = summary.reply_reminder_at;
                message.reply_reminder_due = summary.reply_reminder_due;
                message.rights = summary.rights;
                message.in_trash = summary.in_trash;
                message.archivable = summary.archivable;
            }
            return Ok(Some(MailConversation {
                messages: vec![message],
                opens_on: message_id,
            }));
        }
        let thread_id = row
            .thread_id
            .ok_or_else(|| "message is not backed by a core thread".to_owned())?;
        let mut thread = self
            .core
            .get_thread_outline(thread_id)
            .await
            .map_err(|error| error.to_string())?;
        let sends = self.sends_for(&thread.messages, sends).await?;
        let selected_message_id = selected_message_id
            .filter(|id| thread.messages.iter().any(|message| message.id == *id))
            .or_else(|| opening_message(row.listed_for(), &thread.messages, &sends))
            .ok_or_else(|| "thread has no messages".to_owned())?;
        if !stored_only {
            self.repeated_ends.open(selected_message_id);
            let unread = thread
                .messages
                .iter()
                .filter(|message| !message.is_read && !message.is_outgoing);
            self.repeated_ends
                .note_unread(thread_id, unread.map(|message| message.id));
        }
        let Some(selected) = self.reader_body(selected_message_id, stored_only).await? else {
            return Ok(None);
        };
        let search = self
            .repeated_ends
            .search(&self.core, &selected, repeated_end_wait)
            .await;
        let reply_list = self.reply_list(&selected).await;
        let reply_to_line = self.reply_to_line(&selected).await;
        if let Some(message) = thread
            .messages
            .iter_mut()
            .find(|message| message.id == selected_message_id)
        {
            *message = selected;
        }
        let mut messages = thread
            .messages
            .iter()
            .filter_map(|message| {
                let body_loaded = message.id == selected_message_id;
                detail_to_conversation_message(row, message, &sends, body_loaded)
            })
            .collect::<Vec<_>>();
        if messages.is_empty() {
            return Err("thread has no messages".to_owned());
        }
        // The list may not have read the change yet that this load is for, so
        // what the conversation has as a whole comes from the core, not `row`.
        for message in &mut messages {
            message.starred = thread.thread.is_starred;
            message.reply_reminder_at = thread.thread.reply_reminder_at;
            message.reply_reminder_due = thread.thread.reply_reminder_due;
            message.rights = thread.thread.rights;
            message.in_trash = thread.thread.in_trash;
            message.archivable = thread.thread.archivable;
        }
        // The open message's card comes with its body, so the message
        // doesn't move down when the card arrives.
        let card = self.invitation_card(selected_message_id).await;
        let repeated_end = self
            .repeated_ends
            .result(selected_message_id, search, repeated_end_wait, !stored_only)
            .await;
        if let Some(message) = messages
            .iter_mut()
            .find(|message| i64::from(message.id) == selected_message_id)
        {
            message.invitation = card;
            message.reply_to_line = reply_to_line;
            message.repeated_end = repeated_end;
            message.reply_list = reply_list;
        }
        Ok(Some(MailConversation {
            messages,
            opens_on: selected_message_id,
        }))
    }

    /// The message the reader opens, with the Reply-To that Reply answers and
    /// the address of its mailing list: mail stored before they were kept has
    /// them only in the original kept on this device, which a reply reads, so
    /// the reader reads it too. With
    /// `stored_only`, only what is stored on this device: `None` when its
    /// body isn't (#1066).
    async fn reader_body(
        &self,
        message_id: i64,
        stored_only: bool,
    ) -> Result<Option<MessageDetail>, String> {
        let body = if stored_only {
            self.core.get_stored_body(message_id).await
        } else {
            self.core.get_body(message_id).await.map(Some)
        };
        let Some(mut message) = body.map_err(|error| error.to_string())? else {
            return Ok(None);
        };
        let _ = self.core.fill_reply_addresses(&mut message).await;
        Ok(Some(message))
    }

    /// Where Reply would send an answer to `message`, when the reader says
    /// so under its sender (#1111). It tells one's own addresses with the
    /// identities of the account Reply answers from, as Reply does.
    async fn reply_to_line(
        &self,
        message: &MessageDetail,
    ) -> Option<flectar_mail_core::reply_to_line::ReplyToLine> {
        if message.reply_to.is_empty() {
            return None;
        }
        let identities = self.answering_identities(message).await;
        flectar_mail_core::reply_to_line::reply_to_line(message, |email| {
            flectar_mail_core::sender_identities::is_own_address(&identities, email)
        })
    }

    /// The mailing list that Reply to list writes to, when it is offered.
    async fn reply_list(&self, message: &MessageDetail) -> Option<String> {
        message.list_post.as_ref()?;
        let identities = self.answering_identities(message).await;
        list_to_reply_to(message, |email| {
            flectar_mail_core::sender_identities::is_own_address(&identities, email)
        })
    }

    /// The identities of the account Reply answers `message` from. Without
    /// one, Reply can't send, and no address is one's own.
    async fn answering_identities(&self, message: &MessageDetail) -> Vec<SenderIdentity> {
        self.answering_account(message)
            .await
            .map(|(_, identities, _)| identities)
            .unwrap_or_default()
    }

    /// The message to reply to, forward or edit as new, with what this device
    /// has of it, or gets in a moment.
    pub async fn load_compose_source(
        &self,
        row: &MailMessage,
        message_id: Option<i64>,
    ) -> Result<StoredSource, String> {
        // A single message's row answers that message.
        let message_id = message_id.or(row.message_id);
        let thread_id = row
            .thread_id
            .ok_or_else(|| "message is not backed by a core thread".to_owned())?;
        let thread = self
            .core
            .get_thread(thread_id)
            .await
            .map_err(|error| error.to_string())?;
        let message = thread
            .messages
            .iter()
            .find(|message| Some(message.id) == message_id)
            // A reply that is scheduled or may be out isn't one to answer either.
            .or_else(|| newest_mail(row.listed_for(), &thread.messages, |_| false))
            .ok_or_else(|| "thread has no messages".to_owned())?;
        self.source_of(message).await
    }

    /// `message` of a loaded conversation to reply to, forward or edit as new.
    async fn source_of(&self, message: &MessageDetail) -> Result<StoredSource, String> {
        let answering = self.answering_account(message).await?;
        // The original's own images come inline, fetched now if they weren't
        // yet: the thread leaves those still downloading as cid: links, which
        // a reply or forward could not carry. Its body is as it was written,
        // without the messages the reader shows below it (#257). Should that
        // take too long, it's what the reader shows.
        let for_compose = tokio::time::timeout(
            COMPOSE_IMAGES_WAIT,
            self.core.get_body_for_compose(message.id),
        )
        .await;
        let mut answered = message.clone();
        let mut shows_messages = false;
        let mut read = message.body_state == "cached";
        if let Ok(Ok(detail)) = for_compose {
            // Read from the original for mail stored without them.
            answered.reply_to = detail.reply_to;
            answered.list_post = detail.list_post;
            if detail.body_state == "cached"
                || detail.html_body.is_some()
                || detail.text_body.is_some()
            {
                // The text written differs from the reader's when the
                // reader shows messages below it.
                // The text may have come between the two looks.
                shows_messages = read && detail.text_body != message.text_body;
                read = true;
                answered.text_body = detail.text_body;
                answered.html_body = detail.html_body;
                answered.attachments = detail.attachments;
            }
        }
        if read {
            answered.body_state = "cached".into();
        }
        let lacks_images = answered
            .html_body
            .as_deref()
            .is_some_and(|html| !flectar_mail_core::mime::referenced_cids(html).is_empty());
        Ok(StoredSource {
            source: compose_source(answered, shows_messages, answering),
            read,
            lacks_images,
        })
    }

    /// Message `message_id` to reply to as this device has it, without waiting
    /// for the server.
    pub async fn stored_compose_source(&self, message_id: i64) -> Result<StoredSource, String> {
        let stored = self
            .core
            .get_stored_body_for_compose(message_id)
            .await
            .map_err(|error| error.to_string())?;
        let answering = self.answering_account(&stored.detail).await?;
        Ok(StoredSource {
            read: stored.detail.body_state == "cached",
            lacks_images: stored.lacks_images,
            source: compose_source(stored.detail, stored.shows_messages, answering),
        })
    }

    /// The message whose text `missing` stands for, as
    /// [`Self::load_compose_source`] gives it, once its text and its images are
    /// fetched, for as long as that takes. `again` tries a download that
    /// failed once more.
    pub async fn whole_compose_source(
        &self,
        missing: &MissingFile,
        again: bool,
    ) -> Result<ComposeSource, WhyMissing> {
        let fetched = self.core.fetch_original_text(missing, again).await?;
        let read = async {
            let thread = self
                .core
                .get_thread(fetched.thread_id)
                .await
                .map_err(|error| error.to_string())?;
            let message = thread
                .messages
                .iter()
                .find(|message| message.id == fetched.id)
                .ok_or("its conversation is without it")?;
            self.source_of(message).await
        };
        read.await
            .map(|whole: StoredSource| whole.source)
            .map_err(|error: String| {
                tracing::warn!(%error, "the original of a message could not be read");
                WhyMissing::Failed
            })
    }

    /// The message whose text `missing` stands for, as this device has it.
    pub async fn known_compose_source(&self, missing: &MissingFile) -> Option<ComposeSource> {
        let message_id = self.core.original_of(missing).await?;
        let stored = self.stored_compose_source(message_id).await;
        stored.ok().map(|stored| stored.source)
    }

    /// Message `message_id` to edit as new when no list shows it, with its
    /// images as far as they come in time.
    pub async fn sent_compose_source(&self, message_id: i64) -> Result<ComposeSource, String> {
        let message = MissingFile::text_of(message_id, Vec::new());
        let whole = self.whole_compose_source(&message, false);
        if let Ok(Ok(source)) = tokio::time::timeout(COMPOSE_IMAGES_WAIT, whole).await {
            return Ok(source);
        }
        let stored = self.stored_compose_source(message_id).await?;
        // Its preview alone would go out as all there is.
        if !stored.read {
            return Err("the message is not on this device".to_owned());
        }
        Ok(stored.source)
    }

    /// The recipients of message `message_id` that the server refused, in the
    /// fields they were in.
    pub async fn refused_as_addressed(
        &self,
        message_id: i64,
    ) -> Result<flectar_mail_core::models::RefusedAsAddressed, String> {
        self.core
            .refused_as_addressed(message_id)
            .await
            .map_err(|error| error.to_string())
    }

    /// The messages of `target` to forward as attachments, with their subjects.
    pub async fn forwarded_messages(
        &self,
        target: ActionTarget,
    ) -> Result<Vec<ForwardedMessage>, String> {
        self.core
            .forwarded_messages(target)
            .await
            .map_err(|error| error.to_string())
    }

    /// The scheduled sends for `messages` to find their own in: `known` when
    /// they were read already, and none when no message is a draft.
    async fn sends_for<'a>(
        &self,
        messages: &[MessageDetail],
        known: Option<&'a [ScheduledSend]>,
    ) -> Result<Cow<'a, [ScheduledSend]>, String> {
        match known {
            Some(sends) => Ok(Cow::Borrowed(sends)),
            None if !messages.iter().any(|message| message.is_draft) => Ok(Cow::Borrowed(&[])),
            None => self
                .core
                .scheduled_sends()
                .await
                .map(Cow::Owned)
                .map_err(|error| error.to_string()),
        }
    }

    /// The scheduled send of a row's draft, if it waits for one. A row that
    /// names no message stands for its conversation's soonest.
    pub async fn scheduled_send_of(
        &self,
        row: &MailMessage,
    ) -> Result<Option<ScheduledSend>, String> {
        let sends = self
            .core
            .scheduled_sends()
            .await
            .map_err(|error| error.to_string())?;
        Ok(sends
            .into_iter()
            .filter(|send| match row.message_id {
                Some(draft) => send.draft_id == draft,
                None => send.thread_id.is_some() && send.thread_id == row.thread_id,
            })
            .min_by_key(|send| send.send_at))
    }

    /// Stop a row's scheduled send; its draft stays. Says whether one
    /// waited, and whether another of the user's devices may still send it.
    pub async fn cancel_scheduled_row(&self, row: &MailMessage) -> Result<CancelledSend, String> {
        let Some(send) = self.scheduled_send_of(row).await? else {
            return Ok(CancelledSend::NotScheduled);
        };
        self.core
            .cancel_scheduled_send(send.draft_id)
            .await
            .map_err(|error| error.to_string())
    }

    /// Send a row's scheduled draft now. Returns whether one waited.
    pub async fn send_scheduled_row_now(&self, row: &MailMessage) -> Result<bool, String> {
        let Some(send) = self.scheduled_send_of(row).await? else {
            return Ok(false);
        };
        self.core
            .send_now(send.action_id)
            .await
            .map_err(|error| error.to_string())
    }

    /// Move a row's scheduled draft to `send_at`.
    pub async fn reschedule_row(&self, row: &MailMessage, send_at: i64) -> Result<(), NotSent> {
        let send = self
            .scheduled_send_of(row)
            .await
            .map_err(NotSent::Failed)?
            .ok_or_else(|| NotSent::Failed("this message is not scheduled".to_owned()))?;
        self.core
            .reschedule_send(send.action_id, send.draft_id, send_at)
            .await
            .map_err(Into::into)
    }

    /// The storage services files go by link from.
    pub async fn link_services(
        &self,
    ) -> Result<Vec<flectar_mail_core::links::LinkService>, String> {
        self.core
            .link_services()
            .await
            .map_err(|error| error.to_string())
    }

    /// Starts signing in to a storage service in the browser.
    pub async fn start_link_service_login(
        &self,
        server_url: String,
    ) -> Result<flectar_mail_core::links::LinkLogin, String> {
        self.core
            .start_link_service_login(&server_url)
            .await
            .map_err(|error| error.to_string())
    }

    /// Waits for a sign-in in the browser to finish, and keeps the service.
    pub async fn finish_link_service_login(
        &self,
        login: flectar_mail_core::links::LinkLogin,
    ) -> Result<flectar_mail_core::links::LinkService, String> {
        self.core
            .finish_link_service_login(login)
            .await
            .map_err(|error| error.to_string())
    }

    /// Keeps a storage service signed in with an app password.
    pub async fn add_link_service(
        &self,
        server_url: String,
        login_name: String,
        app_password: String,
    ) -> Result<flectar_mail_core::links::LinkService, String> {
        self.core
            .add_link_service(&server_url, &login_name, &app_password)
            .await
            .map_err(|error| error.to_string())
    }

    /// The storage service a message from the account with id `account_id` sends files by
    /// link from: the account's own when that's on, else the Nextcloud or ownCloud server.
    pub async fn link_service_for_account(
        &self,
        account_id: i64,
    ) -> Result<Option<flectar_mail_core::links::LinkService>, String> {
        self.core
            .link_service_for_account(account_id)
            .await
            .map_err(|error| error.to_string())
    }

    /// Turns on sending files by link from the account's Google Drive or OneDrive, widening
    /// its sign-in in the browser, which `open_url` opens.
    pub async fn add_cloud_link_service<F>(
        &self,
        account_id: i64,
        open_url: F,
    ) -> Result<flectar_mail_core::links::LinkService, String>
    where
        F: FnOnce(String) -> Result<(), String> + Send + 'static,
    {
        self.core
            .add_cloud_link_service(account_id, open_url)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn remove_link_service(&self, id: i64) -> Result<(), String> {
        self.core
            .remove_link_service(id)
            .await
            .map_err(|error| error.to_string())
    }

    /// Uploads a file and shares it by link.
    pub async fn share_by_link(
        &self,
        service_id: i64,
        path: std::path::PathBuf,
        name: String,
    ) -> Result<flectar_mail_core::links::SharedLink, String> {
        self.core
            .share_by_link(service_id, &path, &name)
            .await
            .map_err(|error| error.to_string())
    }

    /// Takes back a link and the file it shares.
    pub async fn unshare_link(
        &self,
        link: flectar_mail_core::links::SharedLink,
    ) -> Result<(), String> {
        self.core
            .unshare_link(&link)
            .await
            .map_err(|error| error.to_string())
    }

    /// Gets the files a forward lacks, downloading what isn't here, or says why each
    /// couldn't be fetched.
    pub async fn fetch_missing_files(
        &self,
        files: Vec<MissingFile>,
    ) -> Vec<(MissingFile, Result<Vec<FetchedFile>, WhyMissing>)> {
        self.core.fetch_missing_files(files).await
    }

    /// The account a reply or forward of `message` goes from, with its sender identities and
    /// the address it sends from by default: the message's own account, or for mail of one
    /// that doesn't send, the one [`Self::reply_account`] finds.
    async fn answering_account(
        &self,
        message: &MessageDetail,
    ) -> Result<(Account, Vec<SenderIdentity>, String), String> {
        let accounts = self
            .core
            .list_accounts()
            .await
            .map_err(|error| error.to_string())?;
        let configs = self
            .core
            .list_account_configs()
            .await
            .map_err(|error| error.to_string())?;
        let sending: Vec<Account> = accounts
            .iter()
            .filter(|account| {
                configs
                    .iter()
                    .any(|config| config.id == account.id && config.sends_mail())
            })
            .cloned()
            .collect();
        let account = match sending
            .iter()
            .find(|account| account.id == message.account_id)
        {
            Some(account) => account.clone(),
            // Local mail, and mail of an account that only receives (#252)
            // or of a shared mailbox the user can't send from, is answered
            // from an account that sends.
            None => {
                if !accounts
                    .iter()
                    .any(|account| account.id == message.account_id)
                    && self.load_local_mail_account().await? != Some(message.account_id)
                {
                    return Err("message account is no longer connected".to_owned());
                }
                // The account whose sign-in opens the shared mailbox.
                let opener = configs
                    .iter()
                    .find(|config| config.id == message.account_id)
                    .and_then(|shared| {
                        configs
                            .iter()
                            .find(|config| config.opens_shared_mailbox(shared))
                    })
                    .map(|config| config.id);
                self.reply_account(&sending, message, opener).await?
            }
        };
        let sender_identities = self
            .core
            .list_sender_identities(account.id)
            .await
            .map_err(|error| error.to_string())?;
        let default_sender_email = self
            .core
            .default_sender_identity(account.id)
            .await
            .map_err(|error| error.to_string())?
            .email;
        Ok((account, sender_identities, default_sender_email))
    }

    /// The account a forward of `message` goes from, and the address: the one the message
    /// reached, as a forward that quotes it would.
    pub async fn forward_sender(
        &self,
        message: &ForwardedMessage,
    ) -> Result<(Account, String), String> {
        let thread_id = message
            .thread_id
            .ok_or_else(|| "message is not backed by a core thread".to_owned())?;
        let thread = self
            .core
            .get_thread_outline(thread_id)
            .await
            .map_err(|error| error.to_string())?;
        let detail = thread
            .messages
            .iter()
            .find(|detail| detail.id == message.message_id)
            .ok_or_else(|| "message not found".to_owned())?;
        let (account, identities, default_sender_email) = self.answering_account(detail).await?;
        let sender = flectar_mail_core::sender_identities::reply_sender(
            &identities,
            detail.to.iter().chain(detail.cc.iter()),
        )
        .unwrap_or(default_sender_email);
        Ok((account, sender))
    }

    /// The account of `accounts` that answers mail whose own account doesn't
    /// send, such as local mail. It's the one with an address the message
    /// was sent to or from, or else `opener`, the account a shared mailbox
    /// opens with, or else the first.
    async fn reply_account(
        &self,
        accounts: &[Account],
        message: &flectar_mail_core::models::MessageDetail,
        opener: Option<i64>,
    ) -> Result<Account, String> {
        for account in accounts {
            let identities = self
                .core
                .list_sender_identities(account.id)
                .await
                .map_err(|error| error.to_string())?;
            let addressed = message
                .to
                .iter()
                .chain(&message.cc)
                .chain(std::iter::once(&message.from))
                .any(|address| {
                    identities
                        .iter()
                        .any(|identity| identity.email.eq_ignore_ascii_case(&address.email))
                });
            if addressed {
                return Ok(account.clone());
            }
        }
        accounts
            .iter()
            .find(|account| Some(account.id) == opener)
            .or(accounts.first())
            .cloned()
            .ok_or_else(|| "no account can send mail".to_owned())
    }

    /// The draft that `row` lists, to edit in a composer, as `draft_to_edit`
    /// gives it. One in Trash or Spam goes back into Drafts, and stays closed
    /// if it can't.
    pub async fn load_draft(
        &self,
        row: &MailMessage,
    ) -> Result<(SaveDraftArgs, DraftHold), DraftRefused> {
        let draft_id = self.draft_of(row).await.map_err(DraftRefused::Failed)?;
        let hold = self.core.hold_draft(draft_id);
        let draft = self.core.draft_to_go_on_with(draft_id).await;
        draft
            .map(|draft| (draft, hold))
            .map_err(DraftRefused::from_core)
    }

    /// The newest draft that answers message `message_id`, and how its text
    /// starts. None in a mailbox the user can't send from, where it doesn't
    /// open.
    pub async fn draft_answering(&self, message_id: i64) -> Result<Option<(i64, String)>, String> {
        let draft = self
            .core
            .draft_answering(message_id)
            .await
            .map_err(|error| error.to_string())?;
        let Some((id, _)) = draft else {
            return Ok(None);
        };
        let row = self.draft_row(id).await?;
        Ok(draft.filter(|_| row.is_some_and(|row| row.opens_as_draft())))
    }

    /// The row of draft `draft_id` alone, to open it by.
    pub async fn draft_row(&self, draft_id: i64) -> Result<Option<MailMessage>, String> {
        let text = |error: CoreError| error.to_string();
        let accounts = self.core.list_accounts().await.map_err(text)?;
        let summary = self
            .core
            .get_message_summary(draft_id)
            .await
            .map_err(text)?;
        Ok(summary.and_then(|draft| {
            message_summary_to_message(draft, &accounts, StandardMailbox::Drafts.label())
        }))
    }

    /// Whether the mail of `rows` is all drafts, as far as the folder beside
    /// each has it: only drafts move into Drafts.
    pub async fn all_drafts(&self, rows: Vec<(MailTarget, Option<i64>)>) -> bool {
        let mail = rows
            .into_iter()
            .map(|(target, folder)| (target.action_target(), folder))
            .collect();
        self.core
            .all_drafts(mail)
            .await
            .inspect_err(|error| tracing::warn!(%error, "could not tell drafts from other mail"))
            .unwrap_or_default()
    }

    /// The folders that all of each of `mail` is in, in its order.
    pub async fn folders_of_all(&self, mail: &[MailTarget]) -> Vec<Vec<i64>> {
        self.core
            .folders_of_all(mail.iter().map(|target| target.taken_target()).collect())
            .await
            .inspect_err(|error| tracing::warn!(%error, "could not tell where mail is"))
            .unwrap_or_default()
    }

    /// Whether the list of folder `folder_id` still has any of `mail`.
    pub async fn folder_lists(&self, mail: MailTarget, folder_id: i64) -> bool {
        self.core
            .folder_lists(mail.taken_target(), folder_id)
            .await
            .inspect_err(|error| tracing::warn!(%error, "could not tell where mail is"))
            .unwrap_or(true)
    }

    async fn draft_of(&self, row: &MailMessage) -> Result<i64, String> {
        // A draft listed on its own is the one to edit.
        if let Some(draft_id) = row.message_id {
            return Ok(draft_id);
        }
        let thread_id = row
            .thread_id
            .ok_or_else(|| "draft is not backed by a core thread".to_owned())?;
        let thread = self
            .core
            .get_thread(thread_id)
            .await
            .map_err(|error| error.to_string())?;
        thread
            .messages
            .iter()
            .rev()
            .find(|message| message.is_draft)
            .map(|message| message.id)
            .ok_or_else(|| "thread has no editable draft".to_owned())
    }

    /// Subscribe before opening a message so the native shell can replace the
    /// temporary header/snippet view as soon as the asynchronously fetched
    /// body is committed by the sync engine.
    pub fn subscribe_events(&self) -> tokio::sync::broadcast::Receiver<CoreEvent> {
        self.core.bus.subscribe()
    }

    pub async fn set_load_remote_images(&self, enabled: bool) -> Result<(), String> {
        self.update_settings(move |settings| settings.load_remote_images = enabled)
            .await
    }

    pub async fn load_accounts(&self) -> Result<Vec<Account>, String> {
        self.core
            .list_accounts()
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn create_folder(
        &self,
        account_id: i64,
        parent_folder_id: Option<i64>,
        name: String,
    ) -> Result<(), String> {
        self.core
            .create_folder(account_id, parent_folder_id, name)
            .await
            .map_err(|error| error.to_string())
    }

    /// Create a folder at the top of the mail kept on this device, which
    /// starts with it when there's none yet (#590). Returns the folder's id.
    pub async fn create_device_folder(&self, name: String) -> Result<i64, String> {
        self.core
            .create_device_folder(name)
            .await
            .map_err(|error| error.to_string())
    }

    /// The favorites at the top of the sidebar, in their order.
    pub async fn favorites(&self) -> Result<Vec<Favorite>, String> {
        self.core
            .favorites()
            .await
            .map_err(|error| error.to_string())
    }

    /// Keep a folder or Gmail label at the top of the sidebar, or take it off
    /// again.
    pub async fn set_favorite(&self, favorite: Favorite, kept: bool) -> Result<(), String> {
        self.core
            .set_favorite(favorite, kept)
            .await
            .map_err(|error| error.to_string())
    }

    /// Put a folder or Gmail label above the favorite `before`, or below them
    /// all.
    pub async fn place_favorite(
        &self,
        moved: Favorite,
        before: Option<Favorite>,
    ) -> Result<(), String> {
        self.core
            .place_favorite(moved, before)
            .await
            .map_err(|error| error.to_string())
    }

    /// Hide a folder, with the folders in it, from the sidebar and the Move
    /// to list, or show it again (#253).
    pub async fn set_folder_hidden(&self, folder_id: i64, hidden: bool) -> Result<(), String> {
        self.core
            .set_folder_hidden(folder_id, hidden)
            .await
            .map_err(|error| error.to_string())
    }

    /// Show a Gmail label in Gmail's label list, or move it under More
    /// (#253).
    pub async fn set_label_list_visibility(
        &self,
        label_id: i64,
        visibility: flectar_mail_core::models::LabelListVisibility,
    ) -> Result<(), String> {
        self.core
            .set_label_list_visibility(label_id, visibility)
            .await
            .map_err(|error| error.to_string())
    }

    /// Choose whether this device syncs an IMAP or JMAP account's folder
    /// (#253).
    pub async fn set_folder_synced(&self, folder_id: i64, synced: bool) -> Result<(), String> {
        self.core
            .set_folder_synced(folder_id, synced)
            .await
            .map_err(|error| error.to_string())
    }

    /// Check a folder this device doesn't sync, as it's opened (#253).
    pub async fn check_folder(&self, folder_id: i64) -> Result<Vec<i64>, String> {
        self.core
            .check_folder(folder_id)
            .await
            .map_err(|error| error.to_string())
    }

    /// Check the folders this device doesn't sync of what `scope` shows, in
    /// the profile's accounts. One that needs a new sign-in is left alone
    /// unless the user `asked` for its mail. Returns the folders to check.
    pub async fn check_opened(&self, scope: Scope, asked: bool) -> Result<Vec<i64>, String> {
        let mut accounts = self.profile_accounts().map(|accounts| accounts.to_vec());
        let opened = match scope {
            Scope::Folder(folder_id) => Opened::Folder(folder_id),
            Scope::Unified(mailbox) => Opened::Mailbox(standard_mailbox_view(mailbox)),
            Scope::Account {
                account_id,
                mailbox,
            } => {
                let hidden = accounts.is_some_and(|shown| !shown.contains(&account_id));
                accounts = Some(if hidden { Vec::new() } else { vec![account_id] });
                Opened::Mailbox(standard_mailbox_view(mailbox))
            }
            Scope::Important
            | Scope::Other
            | Scope::Snoozed
            | Scope::Scheduled
            | Scope::Label { .. } => return Ok(Vec::new()),
        };
        self.core
            .check_opened(opened, accounts, asked)
            .await
            .map_err(|error| error.to_string())
    }

    /// An account's folders, to choose which show (#253).
    pub async fn account_folders(
        &self,
        account_id: i64,
    ) -> Result<Vec<flectar_mail_core::models::AccountFolder>, String> {
        self.core
            .account_folders(account_id)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn rename_folder(&self, folder_id: i64, name: String) -> Result<(), String> {
        self.core
            .rename_folder(folder_id, name)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn delete_folder(&self, folder_id: i64) -> Result<(), CoreError> {
        self.core.delete_folder(folder_id).await
    }

    pub async fn load_account_configs(&self) -> Result<Vec<AccountConfig>, String> {
        self.core
            .list_account_configs()
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn import_accounts(
        &self,
        drafts: Vec<flectar_mail_core::migration::AccountDraft>,
    ) -> Result<flectar_mail_core::migration::AccountImportReport, String> {
        self.core
            .import_accounts(drafts)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn import_mail(
        &self,
        request: flectar_mail_core::mail_import::MailImportRequest,
        progress: tokio::sync::watch::Sender<flectar_mail_core::mail_import::MailImportProgress>,
        stop: Arc<std::sync::atomic::AtomicBool>,
    ) -> Result<flectar_mail_core::mail_import::MailImportReport, String> {
        self.core
            .import_mail(request, progress, stop)
            .await
            .map_err(|error| error.to_string())
    }

    /// Returns why something stays for now, if so, once all else is gone.
    pub async fn delete_all_local_data(&self) -> Result<Option<String>, String> {
        self.core
            .delete_all_local_data()
            .await
            .map(|left| left.map(|error| error.to_string()))
            .map_err(|error| error.to_string())
    }

    pub async fn create_database_snapshot(
        &self,
        destination: std::path::PathBuf,
    ) -> Result<flectar_mail_core::DatabaseSnapshotManifest, String> {
        self.core
            .create_database_snapshot(destination)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn export_account_mail(
        &self,
        account_id: i64,
        destination: std::path::PathBuf,
    ) -> Result<flectar_mail_core::models::MailExport, String> {
        self.core
            .export_account_mail(account_id, destination)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn load_settings(&self) -> Result<Settings, String> {
        self.core
            .get_settings()
            .await
            .map_err(|error| error.to_string())
    }

    /// Change the saved settings in one write, so a save made meanwhile,
    /// such as preferences from another device, isn't undone by an older
    /// copy (#642).
    pub async fn update_settings<T: Send + 'static>(
        &self,
        change: impl FnOnce(&mut Settings) -> T + Send + 'static,
    ) -> Result<T, String> {
        self.core
            .update_settings(change)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn set_notification_settings(
        &self,
        notifications_enabled: bool,
        sound_enabled: bool,
        notification_scope: &str,
    ) -> Result<(), String> {
        let notification_scope = match notification_scope {
            "all" => "all",
            _ => "important",
        };
        self.update_settings(move |settings| {
            settings.notifications_enabled = notifications_enabled;
            settings.sound_enabled = sound_enabled;
            settings.notification_scope = notification_scope.to_owned();
        })
        .await
    }

    pub async fn set_unread_badge(&self, enabled: bool) -> Result<(), String> {
        self.update_settings(move |settings| settings.unread_badge_enabled = enabled)
            .await
    }

    pub async fn set_notification_open_in_window(&self, enabled: bool) -> Result<(), String> {
        self.update_settings(move |settings| settings.notification_open_in_window = enabled)
            .await
    }

    pub async fn set_remove_link_tracking(&self, enabled: bool) -> Result<(), String> {
        self.update_settings(move |settings| settings.remove_link_tracking = enabled)
            .await
    }

    pub async fn set_single_key_shortcuts(&self, enabled: bool) -> Result<(), String> {
        self.update_settings(move |settings| settings.single_key_shortcuts = enabled)
            .await
    }

    /// Give actions new keys on one operating system: `None` puts an action
    /// back to its default keys, and an empty list leaves it with none. The
    /// other actions and systems keep theirs, so a change synced from
    /// another device meanwhile stays.
    pub async fn set_keyboard_shortcuts(
        &self,
        system: &'static str,
        changes: Vec<(String, Option<Vec<Vec<String>>>)>,
    ) -> Result<(), String> {
        self.update_settings(move |settings| {
            let keys = settings
                .keyboard_shortcuts
                .entry(system.to_owned())
                .or_default();
            for (action, change) in changes {
                match change {
                    Some(list) => keys.insert(action, list),
                    None => keys.remove(&action),
                };
            }
            if keys.is_empty() {
                settings.keyboard_shortcuts.remove(system);
            }
        })
        .await
    }

    pub async fn set_check_for_updates(&self, enabled: bool) -> Result<(), String> {
        self.update_settings(move |settings| settings.check_for_updates = enabled)
            .await
    }

    /// Keep the address flectar.com got for news about Flectar Mail, or
    /// forget it with an empty one.
    pub async fn set_news_address(&self, address: String) -> Result<(), String> {
        self.update_settings(move |settings| settings.news_address = address)
            .await
    }

    pub async fn set_sync_interval_minutes(&self, minutes: i64) -> Result<(), String> {
        self.core
            .set_sync_interval_minutes(minutes)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn set_account_mail_history(
        &self,
        account_id: i64,
        value: &str,
    ) -> Result<(), String> {
        let mail_history = MailHistory::from_storage(value)
            .ok_or_else(|| format!("unsupported mail history window: {value}"))?;
        self.core
            .set_account_mail_history(account_id, mail_history)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn set_account_keep_on_server(
        &self,
        account_id: i64,
        value: &str,
    ) -> Result<(), String> {
        let keep = flectar_mail_core::models::KeepOnServer::from_storage(value)
            .ok_or_else(|| format!("unsupported choice for mail on the server: {value}"))?;
        self.core
            .set_account_keep_on_server(account_id, keep)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn set_account_subscribed_folders_only(
        &self,
        account_id: i64,
        enabled: bool,
    ) -> Result<(), String> {
        self.core
            .set_account_subscribed_folders_only(account_id, enabled)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn set_account_check_interval(
        &self,
        account_id: i64,
        interval: flectar_mail_core::models::CheckInterval,
    ) -> Result<(), String> {
        self.core
            .set_account_check_interval(account_id, interval)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn set_account_push(&self, account_id: i64, push: bool) -> Result<(), String> {
        self.core
            .set_account_push(account_id, push)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn set_account_notifications(
        &self,
        account_id: i64,
        enabled: bool,
    ) -> Result<(), String> {
        self.core
            .set_account_notifications(account_id, enabled)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn set_account_download(&self, account_id: i64, value: &str) -> Result<(), String> {
        let download = flectar_mail_core::models::DownloadPolicy::from_storage(value)
            .ok_or_else(|| format!("unsupported download setting: {value}"))?;
        self.core
            .set_account_download(account_id, download)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn set_account_server_timeout(
        &self,
        account_id: i64,
        seconds: u32,
    ) -> Result<(), String> {
        self.core
            .set_account_server_timeout(account_id, seconds)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn account_folder_roles(
        &self,
        account_id: i64,
    ) -> Result<flectar_mail_core::models::AccountFolderRoles, String> {
        self.core
            .account_folder_roles(account_id)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn set_account_folder_role(
        &self,
        account_id: i64,
        role: String,
        folder_id: Option<i64>,
    ) -> Result<(), String> {
        self.core
            .set_account_folder_role(account_id, role, folder_id)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn set_account_name(&self, account_id: i64, name: &str) -> Result<(), String> {
        self.core
            .set_account_name(account_id, name)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn set_account_sent_copy_policy(
        &self,
        account_id: i64,
        value: &str,
    ) -> Result<(), String> {
        let policy = flectar_mail_core::models::SentCopyPolicy::from_storage(value)
            .ok_or_else(|| format!("unsupported Sent copy policy: {value}"))?;
        self.core
            .set_account_sent_copy_policy(account_id, policy)
            .await
            .map_err(|e| e.to_string())
    }

    pub async fn set_mark_read(
        &self,
        choice: flectar_mail_core::models::MarkRead,
    ) -> Result<(), String> {
        self.update_settings(move |settings| settings.mark_read = choice)
            .await
    }

    pub async fn set_after_removal(
        &self,
        choice: flectar_mail_core::models::AfterRemoval,
    ) -> Result<(), String> {
        self.update_settings(move |settings| settings.after_removal = choice)
            .await
    }

    pub async fn set_message_view(
        &self,
        view: flectar_mail_core::models::MessageView,
    ) -> Result<(), String> {
        self.update_settings(move |settings| settings.message_view = view)
            .await
    }

    pub async fn set_attachments_place(
        &self,
        place: flectar_mail_core::models::AttachmentsPlace,
    ) -> Result<(), String> {
        self.update_settings(move |settings| settings.attachments_place = place)
            .await
    }

    pub async fn set_plain_text_fixed_width(&self, fixed_width: bool) -> Result<(), String> {
        self.update_settings(move |settings| settings.plain_text_fixed_width = fixed_width)
            .await
    }

    pub async fn set_contact_discovery_settings(
        &self,
        collect_outgoing: bool,
        collect_incoming: bool,
        suggest_all_accounts: bool,
        suggest_learned: bool,
    ) -> Result<(), String> {
        self.update_settings(move |settings| {
            settings.collect_outgoing_contacts = collect_outgoing;
            settings.collect_incoming_contacts = collect_incoming;
            settings.contact_suggest_all_accounts = suggest_all_accounts;
            settings.suggest_learned_contacts = suggest_learned;
        })
        .await
    }

    pub async fn clear_contact_suggestions(&self) -> Result<usize, String> {
        self.core
            .clear_contact_suggestions()
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn set_theme(&self, theme: &str) -> Result<(), String> {
        let theme = match theme {
            "dark" => "carbon",
            "light" => "snow",
            _ => "system",
        };
        self.update_settings(move |settings| settings.theme = theme.to_owned())
            .await
    }

    pub async fn set_theme_preset(&self, preset: &str) -> Result<(), String> {
        let preset = match preset {
            "teal" | "green" | "purple" | "custom" => preset,
            _ => "default",
        }
        .to_owned();
        self.update_settings(move |settings| settings.theme_preset = preset)
            .await
    }

    /// Stores the directory desktop save dialogs open in. The path is not
    /// checked here: a location can be unavailable later, such as an unmounted
    /// network share, and downloads fall back to the platform default instead
    /// of failing.
    #[cfg(desktop)]
    pub async fn set_download_directory(&self, directory: &str) -> Result<(), String> {
        let directory = directory.trim().to_owned();
        self.update_settings(move |settings| settings.download_directory = directory)
            .await
    }

    pub async fn set_message_appearance(&self, preference: &str) -> Result<(), String> {
        if !flectar_mail_core::models::Settings::default().set_message_colors(preference) {
            return Err("Unknown message appearance".to_owned());
        }
        let preference = preference.to_owned();
        self.update_settings(move |settings| {
            settings.set_message_colors(&preference);
        })
        .await
    }

    pub async fn answer_read_receipt(
        &self,
        message_id: i64,
        answer: flectar_mail_core::models::ReceiptAnswer,
    ) -> Result<(), String> {
        self.core
            .answer_read_receipt(message_id, answer)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn set_read_receipts(&self, policy: &str) -> Result<(), String> {
        let policy = flectar_mail_core::models::ReadReceiptPolicy::parse(policy)
            .ok_or("Unknown read receipt preference")?;
        self.update_settings(move |settings| settings.read_receipts = policy)
            .await
    }

    /// Keep the zoom that messages are written at, in percent.
    /// Saves what `percent` gives as the settings are written, so that the last choice is the one
    /// that is kept, in whatever order several are saved.
    pub async fn set_compose_zoom(
        &self,
        percent: impl FnOnce() -> u16 + Send + 'static,
    ) -> Result<(), String> {
        self.update_settings(move |settings| settings.compose_zoom = percent())
            .await
    }

    pub async fn set_interface_text_size(&self, size: &str) -> Result<(), String> {
        let size = flectar_mail_core::models::InterfaceTextSize::parse(size)
            .ok_or("Unknown interface text size")?;
        self.update_settings(move |settings| settings.interface_text_size = size)
            .await
    }

    pub async fn set_toolbar_names(
        &self,
        names: flectar_mail_core::models::ToolbarNames,
    ) -> Result<(), String> {
        self.update_settings(move |settings| settings.toolbar_names = names)
            .await
    }

    pub async fn set_corners(&self, corners: &str) -> Result<(), String> {
        let corners =
            flectar_mail_core::models::Corners::parse(corners).ok_or("Unknown corners")?;
        self.update_settings(move |settings| settings.corners = corners)
            .await
    }

    pub async fn set_look(&self, look: flectar_mail_core::models::Look) -> Result<(), String> {
        self.update_settings(move |settings| settings.look = look)
            .await
    }

    pub async fn set_reduce_motion(&self, preference: &str) -> Result<(), String> {
        let preference = flectar_mail_core::models::ReduceMotion::parse(preference)
            .ok_or("Unknown reduce motion preference")?;
        self.update_settings(move |settings| settings.reduce_motion = preference)
            .await
    }

    /// Which invitations found in mail join the calendar before an answer:
    /// "everyone", "known" or "answered".
    pub async fn set_add_invitations(&self, choice: &str) -> Result<(), String> {
        let choice = flectar_mail_core::models::AddInvitations::parse(choice)
            .ok_or("Unknown invitations choice")?;
        self.update_settings(move |settings| settings.add_invitations = choice)
            .await
    }

    /// Keep this device's reminder settings. Turning the sound back on
    /// keeps a sound already chosen.
    pub async fn set_event_reminders(
        &self,
        enabled: bool,
        defaults: Vec<i64>,
        snooze_minutes: i64,
        sound: bool,
    ) -> Result<(), String> {
        self.update_settings(move |settings| {
            settings.event_reminders = enabled;
            settings.default_reminders = defaults;
            settings.reminder_snooze_minutes = snooze_minutes;
            if !sound {
                settings.reminder_sound = "none".into();
            } else if settings.reminder_sound == "none" {
                settings.reminder_sound.clear();
            }
        })
        .await
    }

    pub async fn set_custom_theme(&self, custom_theme: CustomTheme) -> Result<(), String> {
        self.update_settings(move |settings| settings.custom_theme = custom_theme)
            .await
    }

    pub async fn set_language(&self, language: &str) -> Result<(), String> {
        let language = crate::normalized_language_preference(language).to_owned();
        self.update_settings(move |settings| settings.language = language)
            .await
    }

    pub async fn set_app_icon(
        &self,
        icon: flectar_mail_core::models::AppIcon,
    ) -> Result<(), String> {
        self.update_settings(move |settings| settings.app_icon = icon)
            .await
    }

    pub async fn set_monochrome_sidebar_icons(&self, enabled: bool) -> Result<(), String> {
        self.update_settings(move |settings| settings.monochrome_sidebar_icons = enabled)
            .await
    }

    pub async fn set_show_avatars(&self, enabled: bool) -> Result<(), String> {
        self.update_settings(move |settings| settings.show_avatars = enabled)
            .await
    }

    /// How tightly the mail list packs its rows, and how many lines of each
    /// message's text they show.
    pub async fn set_list_rows(
        &self,
        density: flectar_mail_core::models::ListDensity,
        preview_lines: u8,
    ) -> Result<(), String> {
        self.update_settings(move |settings| {
            settings.list_density = density;
            settings.preview_lines =
                preview_lines.min(flectar_mail_core::models::MAX_PREVIEW_LINES);
        })
        .await
    }

    /// What swipes across a message to the left and to the right do.
    pub async fn set_swipe_actions(
        &self,
        left: flectar_mail_core::models::SwipeAction,
        right: flectar_mail_core::models::SwipeAction,
    ) -> Result<(), String> {
        self.update_settings(move |settings| {
            settings.swipe_left_action = left;
            settings.swipe_right_action = right;
        })
        .await
    }

    pub async fn set_spelling(
        &self,
        enabled: bool,
        languages: Option<Vec<String>>,
    ) -> Result<(), String> {
        self.update_settings(move |settings| {
            settings.spelling_enabled = enabled;
            settings.spelling_languages = languages;
        })
        .await
    }

    pub async fn set_show_tabs(&self, enabled: bool) -> Result<(), String> {
        self.update_settings(move |settings| settings.show_tabs = enabled)
            .await
    }

    pub async fn set_compose_in_window(&self, enabled: bool) -> Result<(), String> {
        self.update_settings(move |settings| settings.compose_in_window = enabled)
            .await
    }

    pub async fn set_compose_markdown(&self, enabled: bool) -> Result<(), String> {
        self.update_settings(move |settings| settings.compose_markdown = enabled)
            .await
    }

    pub async fn set_reply_under_message(&self, enabled: bool) -> Result<(), String> {
        self.update_settings(move |settings| settings.reply_under_message = enabled)
            .await
    }

    pub async fn set_show_quote_in_replies(&self, enabled: bool) -> Result<(), String> {
        self.update_settings(move |settings| settings.show_quote_in_replies = enabled)
            .await
    }

    pub async fn set_send_and_archive(&self, enabled: bool) -> Result<(), String> {
        self.update_settings(move |settings| settings.send_and_archive = enabled)
            .await
    }

    /// Start new mail from `account` on this device, or from the account the mail view
    /// shows when there is none (#571).
    pub async fn set_new_mail_account(&self, account: Option<i64>) -> Result<(), String> {
        self.update_settings(move |settings| settings.new_mail_account = account)
            .await
    }

    pub async fn set_conversation_view(&self, enabled: bool) -> Result<(), String> {
        self.update_settings(move |settings| settings.conversation_view = enabled)
            .await
    }

    pub async fn set_keep_messages_open(&self, enabled: bool) -> Result<(), String> {
        self.update_settings(move |settings| settings.keep_messages_open = enabled)
            .await
    }

    pub async fn set_group_mail_by_date(&self, enabled: bool) -> Result<(), String> {
        self.core
            .set_group_mail_by_date(enabled)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn set_time_format(
        &self,
        format: flectar_mail_core::models::TimeFormat,
    ) -> Result<(), String> {
        self.core
            .set_time_format(format)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn set_first_weekday(
        &self,
        first_weekday: flectar_mail_core::models::FirstWeekday,
    ) -> Result<(), String> {
        self.core
            .set_first_weekday(first_weekday)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn set_workspace_layout(&self, layout: &str) -> Result<(), String> {
        let layout = match layout {
            "minimal" => "minimal",
            _ => "default",
        };
        self.update_settings(move |settings| settings.workspace_layout = layout.to_owned())
            .await
    }

    /// `before_table` is the width a table took the place of, until somebody
    /// chooses another one.
    pub async fn set_workspace_list_pane_width(
        &self,
        width: i64,
        before_table: Option<i64>,
    ) -> Result<(), String> {
        self.update_settings(move |settings| {
            settings.workspace_list_pane_width = normalized_workspace_list_pane_width(width);
            settings.list_pane_width_before_table = before_table;
        })
        .await
    }

    /// `None` goes back to the look's own width.
    pub async fn set_workspace_sidebar_width(&self, width: Option<i64>) -> Result<(), String> {
        self.update_settings(move |settings| {
            settings.workspace_sidebar_width = width.map(normalized_workspace_sidebar_width)
        })
        .await
    }

    pub async fn save_mail_profile(
        &self,
        profile_id: Option<String>,
        name: String,
        color: String,
    ) -> Result<(Settings, MailProfile), String> {
        self.core
            .save_mail_profile(profile_id, name, color)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn assign_account_profile(
        &self,
        account_id: i64,
        profile_id: Option<String>,
    ) -> Result<Settings, String> {
        self.core
            .assign_account_profile(account_id, profile_id)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn delete_mail_profile(&self, profile_id: String) -> Result<Settings, String> {
        self.core
            .delete_mail_profile(profile_id)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn set_active_mail_profile(
        &self,
        profile_id: Option<String>,
    ) -> Result<Settings, String> {
        self.core
            .set_active_mail_profile(profile_id)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn set_show_account_badges(&self, enabled: bool) -> Result<Settings, String> {
        self.core
            .set_show_account_badges(enabled)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn set_account_color(
        &self,
        account_id: i64,
        color: Option<String>,
    ) -> Result<Settings, String> {
        self.core
            .set_account_color(account_id, color)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn set_window_frame(&self, frame: &str) -> Result<(), String> {
        let frame = frame.to_owned();
        self.update_settings(move |settings| settings.window_frame = frame)
            .await
    }

    pub async fn set_hide_from_screen_sharing(&self, hidden: bool) -> Result<(), String> {
        self.update_settings(move |settings| settings.hide_from_screen_sharing = hidden)
            .await
    }

    pub async fn reorder_account(
        &self,
        source_id: i64,
        target_id: i64,
        after: bool,
    ) -> Result<(), String> {
        self.core
            .reorder_account(source_id, target_id, after)
            .await
            .map_err(|error| error.to_string())
    }

    /// Add the shared mailbox at `address` to the account `owner_id`, whose
    /// sign-in opens it: a Microsoft 365 one to an Outlook account, or one
    /// its server shares to a JMAP account.
    pub async fn add_shared_mailbox(
        &self,
        owner_id: i64,
        address: &str,
        open_url: impl FnOnce(String) -> Result<(), String> + Send,
    ) -> Result<Result<Account, flectar_mail_core::shared_mailboxes::SharedMailboxRefusal>, String>
    {
        self.core
            .add_shared_mailbox_with_consent(owner_id, address, Some(open_url))
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn remove_account(&self, account_id: i64) -> Result<(), String> {
        let result = self
            .core
            .remove_account(account_id)
            .await
            .map_err(|error| error.to_string());
        // Includes partial failures: snapshots read before the cross-store
        // operation finished must never restore deleted account data.
        self.account_revision
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        result
    }

    pub async fn list_contacts(
        &self,
        prefix: String,
        account_id: Option<i64>,
        limit: i64,
    ) -> Result<Vec<Address>, String> {
        self.core
            .list_contacts(prefix, account_id, limit)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn list_email_templates(&self) -> Result<Vec<Snippet>, String> {
        self.core
            .list_snippets()
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn save_email_template(
        &self,
        id: Option<i64>,
        name: String,
        shortcut: Option<String>,
        subject: Option<String>,
        body: String,
    ) -> Result<Snippet, String> {
        self.core
            .save_snippet(id, name, shortcut, subject, body)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn delete_email_template(&self, id: i64) -> Result<(), String> {
        self.core
            .delete_snippet(id)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn use_email_template(&self, id: i64) -> Result<(), String> {
        self.core
            .use_snippet(id)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn load_contact_page(
        &self,
        scope: String,
        query: String,
        cursor: Option<ContactRecordCursor>,
        limit: i64,
    ) -> Result<ContactRecordPage, String> {
        let favorites_only = scope == "Favorites";
        let suggestions_only = scope == "Suggestions";
        let account_id = scope
            .strip_prefix("Account:")
            .and_then(|value| value.parse().ok());
        self.core
            .list_contact_record_page(
                query,
                account_id,
                favorites_only,
                suggestions_only,
                cursor,
                limit,
            )
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn preview_contact_import(
        &self,
        file: Vec<u8>,
    ) -> Result<flectar_mail_core::models::ContactImportPreview, String> {
        self.core
            .preview_contact_import(file)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn import_contacts(
        &self,
        file: Vec<u8>,
        account_id: Option<i64>,
        duplicates: flectar_mail_core::models::ImportedDuplicates,
    ) -> Result<flectar_mail_core::models::ContactImportOutcome, String> {
        self.core
            .import_contacts(file, account_id, duplicates)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn export_contacts(&self) -> Result<(String, usize), String> {
        self.core
            .export_contacts()
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn contact_destination(&self, account_id: i64) -> Result<Option<String>, String> {
        self.core
            .contact_destination(account_id)
            .await
            .map_err(|e| e.to_string())
    }

    /// Check the address books with their servers now, and return once each
    /// check has finished or the time for them is up.
    pub async fn sync_contacts_now(&self) {
        let _ = tokio::time::timeout(REFRESH_LIMIT, self.core.sync_contacts_now()).await;
    }

    pub async fn contact_photo(&self, hash: String) -> Result<Option<Vec<u8>>, String> {
        self.core
            .contact_photo(hash)
            .await
            .map_err(|e| e.to_string())
    }
    pub async fn resolve_contact_conflict(
        &self,
        id: i64,
        revision: i64,
        keep_local: bool,
    ) -> Result<(), String> {
        self.core
            .resolve_contact_conflict(id, revision, keep_local)
            .await
            .map_err(|e| e.to_string())
    }

    pub async fn open_contact(
        &self,
        id: i64,
    ) -> Result<Option<flectar_mail_core::models::ContactRecord>, String> {
        self.core
            .open_contact(id)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn save_contact(
        &self,
        opened: flectar_mail_core::models::ContactRecord,
        contact: flectar_mail_core::models::ContactRecord,
    ) -> Result<Option<flectar_mail_core::models::ContactRecord>, String> {
        self.core
            .save_edited_contact(Some(opened), contact)
            .await
            .map_err(|error| error.to_string())
    }

    /// Save someone a message of `account_id` is from or to as a contact, or
    /// find the contact that has their address already.
    pub async fn add_contact_from_message(
        &self,
        account_id: i64,
        name: &str,
        address: &str,
    ) -> Result<flectar_mail_core::models::ContactRecord, String> {
        self.core
            .add_contact_from_message(account_id, name, address)
            .await
            .map_err(|error| error.to_string())
    }

    /// The saved contact of each of `addresses` that has one, by the address
    /// in lowercase.
    pub async fn saved_contacts_with(
        &self,
        account_id: i64,
        addresses: Vec<String>,
    ) -> Result<std::collections::HashMap<String, i64>, String> {
        self.core
            .saved_contacts_with(account_id, addresses)
            .await
            .map_err(|error| error.to_string())
    }

    /// Contact `id`, unless it no longer exists.
    pub async fn contact_record(
        &self,
        id: i64,
    ) -> Result<Option<flectar_mail_core::models::ContactRecord>, String> {
        self.core
            .contact_record(id)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn delete_contact(&self, id: i64, revision: i64) -> Result<(), String> {
        self.core
            .delete_contact(id, revision)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn connect_carddav(
        &self,
        account_id: i64,
        url: String,
        username: String,
        password: String,
    ) -> Result<(), String> {
        self.core
            .connect_carddav(ConnectCardDavArgs {
                account_id,
                url,
                username,
                password,
            })
            .await
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    pub async fn load_carddav_connections(&self) -> Result<Vec<CardDavConnection>, String> {
        self.core
            .list_carddav_connections()
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn set_account_carddav_enabled(
        &self,
        account_id: i64,
        enabled: bool,
    ) -> Result<(), String> {
        self.core
            .set_account_carddav_enabled(account_id, enabled)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn disconnect_carddav(&self, account_id: i64) -> Result<(), String> {
        self.core
            .disconnect_carddav(account_id)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn load_jmap_contacts(&self) -> Result<Vec<JmapContacts>, String> {
        self.core
            .list_jmap_contacts()
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn set_jmap_contacts_enabled(
        &self,
        account_id: i64,
        enabled: bool,
    ) -> Result<(), String> {
        self.core
            .set_jmap_contacts_enabled(account_id, enabled)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn use_jmap_contacts(&self, account_id: i64) -> Result<(), String> {
        self.core
            .use_jmap_contacts(account_id)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn jmap_address_books(&self, account_id: i64) -> Result<JmapAddressBooks, String> {
        self.core
            .jmap_address_books(account_id)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn change_jmap_address_books(
        &self,
        account_id: i64,
        change: AddressBookChange,
    ) -> Result<JmapAddressBooks, String> {
        self.core
            .change_jmap_address_books(account_id, change)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn jmap_calendars(&self, account_id: i64) -> Result<JmapCalendars, String> {
        self.core
            .jmap_calendars(account_id)
            .await
            .map_err(|error| error.to_string())
    }

    /// `sharer` is the server's id of whom the calendar belongs to, where
    /// someone shares it with the account.
    pub async fn change_jmap_calendars(
        &self,
        account_id: i64,
        sharer: Option<&str>,
        change: CalendarChange,
    ) -> Result<JmapCalendars, String> {
        self.core
            .change_jmap_calendars(account_id, sharer, change)
            .await
            .map_err(|error| flectar_mail_core::jmap::client::change_text(&error))
    }

    /// Ask the account's provider for delegated contacts access.
    pub async fn connect_provider_contacts<F>(
        &self,
        account_id: i64,
        outlook: bool,
        open_url: F,
    ) -> Result<(), String>
    where
        F: FnOnce(String) -> Result<(), String> + Send + 'static,
    {
        if outlook {
            self.core
                .connect_outlook_contacts(account_id, open_url)
                .await
        } else {
            self.core
                .connect_google_contacts(account_id, open_url)
                .await
        }
        .map(|_| ())
        .map_err(|error| error.to_string())
    }

    /// Mark mail read that was opened. The user isn't told should the server
    /// refuse it, as they didn't ask for it. Whether the end of a message
    /// repeats an earlier one depends on what was unread until then, so that
    /// is noted first. A row of one message opens nothing that another could
    /// repeat.
    pub async fn mark_opened(&self, target: MailTarget) -> Result<Acted, String> {
        if let MailTarget::Thread(thread_id) = target {
            let unread = self
                .core
                .unread_in_thread(thread_id)
                .await
                .map_err(|error| error.to_string())?;
            self.repeated_ends.note_unread(thread_id, unread);
        }
        let params = ActionParams {
            automatic: true,
            ..Default::default()
        };
        self.perform(ActionKind::MarkRead, target.action_target(), Some(params))
            .await
    }

    async fn perform_named_action(
        &self,
        target: ActionTarget,
        action: &str,
    ) -> Result<Acted, String> {
        let kind = ActionKind::parse(action)
            .ok_or_else(|| format!("unsupported message action: {action}"))?;
        self.perform(kind, target, None).await
    }

    async fn perform(
        &self,
        kind: ActionKind,
        target: ActionTarget,
        params: Option<ActionParams>,
    ) -> Result<Acted, String> {
        Acted::from_core(
            self.core
                .perform_action(PerformActionArgs {
                    kind,
                    target,
                    params,
                })
                .await,
        )
    }

    /// Carry out one action on each of `targets` by itself, many to a
    /// transaction. Returns what came of each, in their order.
    pub async fn perform_on_each(
        &self,
        kind: ActionKind,
        targets: Vec<MailTarget>,
        params: Option<ActionParams>,
    ) -> Vec<Result<Acted, String>> {
        let count = targets.len();
        let targets = targets
            .into_iter()
            .map(|target| target.target_of(kind))
            .collect();
        match self
            .core
            .perform_action_on_each(kind, targets, params)
            .await
        {
            Ok(results) => results.into_iter().map(Acted::from_core).collect(),
            Err(error) => vec![Err(error.to_string()); count],
        }
    }

    /// What each move or permanent deletion would keep back because it waits
    /// to be sent: its kind, the mail it acts on and the folders of a move to
    /// one (see `Core::kept_for_sending`).
    pub async fn kept_for_sending(
        &self,
        moves: Vec<(ActionKind, MailTarget, Option<ActionParams>)>,
    ) -> Result<Vec<Option<KeptForSending>>, String> {
        let moves = moves
            .into_iter()
            .map(|(kind, target, params)| (kind, target.target_of(kind), params))
            .collect();
        self.core
            .kept_for_sending(moves)
            .await
            .map_err(|error| error.to_string())
    }

    /// The drafts in Trash, of one account or of every account, that wait to
    /// be sent, which emptying it can't keep back (see
    /// `Core::waiting_in_trash`).
    pub async fn waiting_in_trash(
        &self,
        account_id: Option<i64>,
    ) -> Result<Option<KeptForSending>, String> {
        self.core
            .waiting_in_trash(account_id)
            .await
            .map_err(|error| error.to_string())
    }

    /// The messages that a conversation has in Scheduled.
    pub async fn scheduled_messages(&self, thread_id: i64) -> Result<Vec<i64>, String> {
        self.core
            .scheduled_messages(thread_id)
            .await
            .map_err(|error| error.to_string())
    }

    /// Whether a message that was a draft has been sent or is on its way out.
    /// None when it is gone.
    pub async fn went_out(&self, message_id: i64) -> Result<Option<bool>, String> {
        let went_out = self.core.went_out(message_id).await;
        went_out.map_err(|error| error.to_string())
    }

    /// Whether the last scheduled send of the conversation to end went out.
    pub async fn last_scheduled_went_out(&self, thread_id: i64) -> Result<bool, String> {
        let went_out = self.core.last_scheduled_went_out(thread_id).await;
        went_out.map_err(|error| error.to_string())
    }

    /// Stop the scheduled send of a draft, which stays.
    pub async fn cancel_scheduled_send(&self, draft_id: i64) -> Result<CancelledSend, String> {
        self.core
            .cancel_scheduled_send(draft_id)
            .await
            .map_err(|error| error.to_string())
    }

    /// The message to leave a mailing list from: the open one, or while its
    /// conversation loads, the newest that names a way to. The entry is off
    /// until then, so that is only a safety net.
    pub async fn unsubscribe_message_of(&self, target: MailTarget) -> Result<Option<i64>, String> {
        match target {
            MailTarget::Message { id, .. } => Ok(Some(id)),
            MailTarget::Thread(thread_id)
            | MailTarget::Drafts(thread_id)
            | MailTarget::Scheduled(thread_id) => self
                .core
                .thread_unsubscribe_message(thread_id)
                .await
                .map_err(|error| error.to_string()),
        }
    }

    pub async fn unsubscribe_offer(
        &self,
        message_id: i64,
    ) -> Result<Option<UnsubscribeOffer>, String> {
        self.core
            .unsubscribe_offer(message_id)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn unsubscribe(&self, message_id: i64) -> Result<UnsubscribeOutcome, String> {
        self.core
            .unsubscribe_message(message_id)
            .await
            .map_err(|error| error.to_string())
    }

    /// Ask again for a body that couldn't be downloaded (#1116).
    pub async fn retry_body(&self, message_id: i64) {
        if let Err(error) = self.core.retry_body(message_id).await {
            tracing::warn!(message_id, %error, "could not ask again for a message");
        }
    }

    /// The inbox messages from the list `message_id` came from.
    pub async fn list_inbox_messages(&self, message_id: i64) -> Result<Vec<i64>, String> {
        self.core
            .list_inbox_messages(message_id)
            .await
            .map_err(|error| error.to_string())
    }

    /// Archive or delete these messages.
    pub async fn act_on_messages(
        &self,
        message_ids: Vec<i64>,
        action: &str,
    ) -> Result<Acted, String> {
        self.perform_named_action(ActionTarget::Messages(message_ids), action)
            .await
    }

    /// `address` as it would be blocked, for the confirmation first.
    pub async fn block_offer(&self, address: &str) -> Result<Option<BlockOffer>, String> {
        self.core
            .block_offer(address)
            .await
            .map_err(|error| error.to_string())
    }

    /// Block `address`; what moved to Spam, for Undo.
    pub async fn block_sender(&self, address: &str) -> Result<BlockResult, String> {
        self.core
            .block_sender(address)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn unblock_sender(&self, address: &str) -> Result<(), String> {
        self.core
            .unblock_sender(address)
            .await
            .map_err(|error| error.to_string())
    }

    /// Every blocked address, alphabetically.
    pub async fn blocked_addresses(&self) -> Result<Vec<String>, String> {
        self.core
            .blocked_senders()
            .await
            .map(|senders| senders.into_iter().map(|sender| sender.address).collect())
            .map_err(|error| error.to_string())
    }

    /// Every rule that sorts new mail, in order (#238).
    pub async fn mail_rules(&self) -> Result<Vec<MailRule>, String> {
        self.core
            .mail_rules()
            .await
            .map_err(|error| error.to_string())
    }

    /// What a rule can name: the accounts, their folders and the labels.
    pub async fn rule_choices(
        &self,
    ) -> Result<(Vec<Account>, Vec<FolderInfo>, Vec<Label>), String> {
        let accounts = self
            .core
            .list_accounts()
            .await
            .map_err(|error| error.to_string())?;
        let folders = self
            .core
            .list_folders(None)
            .await
            .map_err(|error| error.to_string())?;
        let labels = self
            .core
            .list_labels()
            .await
            .map_err(|error| error.to_string())?;
        Ok((accounts, folders, labels))
    }

    pub async fn save_mail_rule(&self, rule: MailRule) -> Result<MailRule, String> {
        self.core
            .save_mail_rule(rule)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn delete_mail_rule(&self, id: i64) -> Result<(), String> {
        self.core
            .delete_mail_rule(id)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn set_mail_rule_enabled(&self, id: i64, enabled: bool) -> Result<(), String> {
        self.core
            .set_mail_rule_enabled(id, enabled)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn reorder_mail_rules(&self, ids: Vec<i64>) -> Result<(), String> {
        self.core
            .reorder_mail_rules(ids)
            .await
            .map_err(|error| error.to_string())
    }

    /// The Inbox mail `rule` matches now.
    pub async fn mail_rule_matches(
        &self,
        rule: MailRule,
    ) -> Result<flectar_mail_core::rules::InboxMatches, String> {
        self.core
            .mail_rule_matches(rule)
            .await
            .map_err(|error| error.to_string())
    }

    /// Run `rule` on the Inbox mail it matches now.
    pub async fn run_mail_rule(
        &self,
        rule: MailRule,
    ) -> Result<flectar_mail_core::rules::RuleRun, String> {
        self.core
            .run_mail_rule(rule)
            .await
            .map_err(|error| error.to_string())
    }

    /// A new rule for mail like `target`'s.
    pub async fn rule_from(&self, target: MailTarget) -> Result<MailRule, String> {
        match target {
            MailTarget::Message { id, .. } => self.core.rule_from_message(id).await,
            MailTarget::Thread(thread_id)
            | MailTarget::Drafts(thread_id)
            | MailTarget::Scheduled(thread_id) => self.core.rule_from_thread(thread_id).await,
        }
        .map_err(|error| error.to_string())
    }

    /// Keep mail in Trash and Junk for these days, 0 for ever, and empty
    /// them of older mail now.
    pub async fn set_folder_cleanup(&self, trash_days: u32, junk_days: u32) -> Result<(), String> {
        self.core
            .set_folder_cleanup(trash_days, junk_days)
            .await
            .map_err(|error| error.to_string())
    }

    /// The accounts whose old mail stays in Trash and Junk, as their server
    /// can't delete single messages.
    pub async fn keeps_old_mail(&self) -> Result<Vec<i64>, String> {
        self.core
            .keeps_old_mail()
            .await
            .map_err(|error| error.to_string())
    }

    /// Where each account's rules run, as last checked.
    pub async fn server_rules(&self) -> Result<Vec<ServerRules>, String> {
        self.core
            .server_rules()
            .await
            .map_err(|error| error.to_string())
    }

    /// Put account `account_id`'s rules on its server now, with the user's
    /// `answer` to what the last try asked.
    pub async fn put_rules_on_server(
        &self,
        account_id: i64,
        answer: Option<ServerRulesAnswer>,
    ) -> Result<(), String> {
        self.core
            .put_rules_on_server(account_id, answer)
            .await
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    /// Take back the actions of one gesture. False when none could be.
    pub async fn undo_actions(
        &self,
        action_ids: Vec<i64>,
    ) -> flectar_mail_core::error::Result<bool> {
        self.core.undo_actions(action_ids).await
    }

    pub async fn empty_trash(&self, account_id: Option<i64>) -> Result<Acted, String> {
        Acted::from_core(self.core.empty_trash(account_id).await)
    }

    pub async fn perform_label_action(
        &self,
        target: MailTarget,
        label_id: i64,
        add: bool,
    ) -> Result<Acted, String> {
        let kind = if add {
            ActionKind::AddLabel
        } else {
            ActionKind::RemoveLabel
        };
        let params = ActionParams {
            label_id: Some(label_id),
            ..Default::default()
        };
        self.perform(kind, target.action_target(), Some(params))
            .await
    }

    /// Remind the user at `remind_at` (ms since the epoch) unless someone
    /// replies to what they sent in a row's conversation, on every device
    /// with Flectar Mail Sync.
    pub async fn set_reply_reminder(
        &self,
        row: &MailMessage,
        remind_at: i64,
    ) -> Result<(), String> {
        let thread_id = row
            .thread_id
            .ok_or_else(|| "this message is not in a conversation".to_owned())?;
        // A message listed on its own waits for replies to itself.
        let message_id = row.message_id.filter(|_| row.is_outgoing);
        self.core
            .set_reply_reminder(thread_id, message_id, remind_at)
            .await
            .map_err(|error| error.to_string())
    }

    /// End the reply reminders of a row's conversation.
    pub async fn dismiss_reply_reminder(&self, row: &MailMessage) -> Result<(), String> {
        let thread_id = row
            .thread_id
            .ok_or_else(|| "this message is not in a conversation".to_owned())?;
        self.core
            .dismiss_reply_reminder(thread_id)
            .await
            .map_err(|error| error.to_string())
    }

    /// Snooze the conversation until `wake_at` (ms since the epoch), on
    /// every device with Flectar Mail Sync; `None` ends its snooze.
    pub async fn snooze(&self, target: MailTarget, wake_at: Option<i64>) -> Result<(), String> {
        self.core
            .perform_action(PerformActionArgs {
                kind: if wake_at.is_some() {
                    ActionKind::Snooze
                } else {
                    ActionKind::Unsnooze
                },
                target: target.action_target(),
                params: wake_at.map(|wake_at| ActionParams {
                    wake_at: Some(wake_at),
                    ..Default::default()
                }),
            })
            .await
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    /// The folders mail was moved or copied into most recently, of every
    /// account, newest first.
    pub async fn recent_move_targets(&self, limit: usize) -> Result<Vec<i64>, String> {
        self.core
            .recent_move_targets(limit)
            .await
            .map_err(|error| error.to_string())
    }

    /// Copies or moves mail to a folder of another account. The original of
    /// a move goes once the copy is in place.
    pub async fn transfer_to_folder(
        &self,
        target: MailTarget,
        folder_id: i64,
        is_move: bool,
    ) -> Result<Acted, String> {
        let target = if is_move {
            target.taken_target()
        } else {
            target.action_target()
        };
        let started = self.core.transfer_mail(target, folder_id, is_move).await;
        Acted::from_core(started.map(|started| ActionResult {
            refused: started.refused,
            ..Default::default()
        }))
    }

    /// Inbox tabs route conversations, so a message's routes its conversation.
    pub async fn route_to_tab(&self, target: MailTarget, tab: String) -> Result<(), String> {
        self.core
            .route_thread_to_tab(target.thread_id(), tab)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn save_label(
        &self,
        id: Option<i64>,
        name: &str,
        color: &str,
        owner_account_id: Option<i64>,
    ) -> Result<Label, String> {
        let name = name.trim();
        if name.is_empty() {
            return Err("enter a label name".to_owned());
        }
        let labels = self
            .core
            .list_labels()
            .await
            .map_err(|error| error.to_string())?;
        let position = match id {
            Some(id) => labels
                .iter()
                .find(|label| label.id == id)
                .map(|label| label.position)
                .ok_or_else(|| "label no longer exists".to_owned())?,
            None => labels
                .iter()
                .filter(|label| !label.is_auto && label.owner_account_id == owner_account_id)
                .map(|label| label.position)
                .max()
                .unwrap_or(-1)
                .saturating_add(1),
        };
        self.core
            .save_label(
                id,
                name.to_owned(),
                color.to_owned(),
                position,
                owner_account_id,
            )
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn delete_label(&self, id: i64) -> Result<(), String> {
        self.core
            .delete_label(id)
            .await
            .map_err(|error| error.to_string())
    }

    /// Checks these accounts for new mail, or every account with `None`.
    pub async fn sync_accounts(&self, account_ids: Option<&[i64]>) -> Result<(), String> {
        self.core
            .check_accounts(account_ids)
            .await
            .map_err(|error| error.to_string())
    }

    /// Adds or edits a password account. The error stays whole, so that a
    /// certificate issued for other names can be shown (#891). A new one
    /// sends with `sender_name`.
    pub async fn add_password_account(
        &self,
        args: AddPasswordAccountArgs,
        sender_name: Option<String>,
    ) -> Result<Account, flectar_mail_core::error::CoreError> {
        self.core
            .add_account_password_named(args, sender_name)
            .await
    }

    /// Add an Exchange account that signs in through its organization's
    /// sign-in page, which `open_url` opens (#809).
    pub async fn add_exchange_account_oauth<F>(
        &self,
        args: AddExchangeOAuthArgs,
        open_url: F,
    ) -> Result<Account, String>
    where
        F: FnOnce(String) -> Result<(), String> + Send + 'static,
    {
        self.core
            .add_exchange_account_oauth(args, open_url)
            .await
            .map_err(|error| error.to_string())
    }

    /// Add an Exchange account that signs in with the Kerberos sign-in this
    /// computer holds (#809).
    pub async fn add_exchange_account_device(
        &self,
        args: flectar_mail_core::models::AddExchangeDeviceArgs,
    ) -> Result<Account, String> {
        self.core
            .add_exchange_account_device(args)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn start_oauth_with_calendar<F>(
        &self,
        provider: Provider,
        connect_calendar: bool,
        open_url: F,
    ) -> Result<flectar_mail_core::OAuthAccountAdded, String>
    where
        F: Fn(String) -> Result<(), String> + Clone + Send + 'static,
    {
        self.core
            .start_oauth_with_calendar(provider, connect_calendar, open_url)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn load_events(
        &self,
        start_ms: i64,
        end_ms: i64,
    ) -> Result<Vec<CalendarEvent>, String> {
        self.core
            .list_events(start_ms, end_ms)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn create_event(&self, args: CreateEventArgs) -> Result<CalendarEvent, String> {
        self.core
            .create_event(args)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn update_event(
        &self,
        args: flectar_mail_core::models::UpdateEventArgs,
    ) -> Result<CalendarEvent, String> {
        self.core
            .update_event(args)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn event_editor_details(
        &self,
        id: i64,
        occurrence: Option<i64>,
    ) -> Result<flectar_mail_core::calendar::editor::EventEditorDetails, String> {
        self.core
            .event_editor_details(id, occurrence)
            .await
            .map_err(|e| e.to_string())
    }

    pub async fn event_category_suggestions(
        &self,
        account_id: i64,
        calendar_id: Option<i64>,
    ) -> Result<Vec<String>, String> {
        self.core
            .event_category_suggestions(account_id, calendar_id)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn create_event_with_details(
        &self,
        args: CreateEventArgs,
        details: flectar_mail_core::calendar::editor::EventEditorPatch,
    ) -> Result<CalendarEvent, String> {
        if details.is_empty() {
            return self.create_event(args).await;
        }
        self.core
            .create_event_with_details(args, details)
            .await
            .map_err(|e| e.to_string())
    }

    pub async fn update_event_with_details(
        &self,
        args: flectar_mail_core::models::UpdateEventArgs,
        details: flectar_mail_core::calendar::editor::EventEditorPatch,
    ) -> Result<CalendarEvent, String> {
        if details.is_empty() {
            return self.update_event(args).await;
        }
        self.core
            .update_event_with_details(args, details)
            .await
            .map_err(|e| e.to_string())
    }

    /// The card above a message that carries a calendar. One that can't be
    /// read leaves the message without a card.
    pub async fn invitation_card(&self, message_id: i64) -> Option<InvitationCard> {
        self.core
            .invitation_card(message_id)
            .await
            .unwrap_or_else(|error| {
                tracing::warn!(message_id, %error, "an invitation's card is unavailable");
                None
            })
    }

    /// Answer the invitation a message carries, or with `occurrence` one
    /// occurrence of it, adding it to the calendar when it isn't there yet.
    pub async fn answer_invitation(
        &self,
        message_id: i64,
        response: &str,
        occurrence: Option<i64>,
    ) -> Result<(), String> {
        self.core
            .answer_invitation(message_id, response, occurrence)
            .await
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    /// Add the event a message carries to the calendar without answering it.
    pub async fn add_invitation(&self, message_id: i64) -> Result<(), String> {
        self.core
            .add_invitation(message_id)
            .await
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    /// Change the calendar's event as a message says, although its sender
    /// wasn't confirmed: the user chose to trust it.
    pub async fn trust_invitation(&self, message_id: i64) -> Result<(), String> {
        self.core
            .trust_invitation(message_id)
            .await
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    /// What an event made from a message starts with (#260): from the
    /// message itself, or a conversation's newest one.
    pub async fn event_from_message(
        &self,
        target: MailTarget,
    ) -> Result<flectar_mail_core::models::EventFromMessage, String> {
        let message_id = self.message_of(target).await?;
        self.core
            .event_from_message(message_id)
            .await
            .map_err(|error| error.to_string())
    }

    /// What an email template made from a message starts with (#1668), of the
    /// same message. None for an encrypted one.
    pub async fn template_from_message(
        &self,
        target: MailTarget,
    ) -> Result<Option<flectar_mail_core::models::TemplateFromMessage>, String> {
        let message_id = self.message_of(target).await?;
        self.core
            .template_from_message(message_id)
            .await
            .map_err(|error| error.to_string())
    }

    /// The message itself, or a conversation's newest one.
    async fn message_of(&self, target: MailTarget) -> Result<i64, String> {
        match target {
            MailTarget::Message { id, .. } => Ok(id),
            MailTarget::Thread(thread_id)
            | MailTarget::Drafts(thread_id)
            | MailTarget::Scheduled(thread_id) => self
                .core
                .get_latest_thread_body(thread_id)
                .await
                .map(|message| message.id)
                .map_err(|error| error.to_string()),
        }
    }

    /// The message here that an event's `mid:` link names, looked for in the
    /// event's account first.
    pub async fn message_for_link(
        &self,
        link: String,
        account_id: i64,
    ) -> Result<Option<flectar_mail_core::models::LinkedMessage>, String> {
        self.core
            .message_for_link(&link, account_id)
            .await
            .map_err(|error| error.to_string())
    }

    /// Answer an invitation, or with `occurrence` (a RECURRENCE-ID) one
    /// occurrence of it; the core tells its organizer.
    pub async fn rsvp_event(
        &self,
        event_id: i64,
        response: &str,
        occurrence: Option<i64>,
    ) -> Result<(), String> {
        self.core
            .rsvp_event(RsvpEventArgs {
                event_id,
                response: response.to_owned(),
                comment: None,
                notify: true,
                occurrence,
            })
            .await
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    /// The reminders of an event, or of `occurrence` (a RECURRENCE-ID) of
    /// it, and whether the user can change them.
    pub async fn event_reminder_choice(
        &self,
        event_id: i64,
        occurrence: Option<i64>,
    ) -> Result<ReminderChoice, String> {
        self.core
            .event_reminder_choice(event_id, occurrence)
            .await
            .map_err(|error| error.to_string())
    }

    /// Choose an event's reminders, in minutes before it starts, for every
    /// occurrence of it; the core sends them to its calendar's server. What
    /// it, or `occurrence` of it, has then comes back.
    pub async fn choose_event_reminders(
        &self,
        event_id: i64,
        occurrence: Option<i64>,
        minutes: Vec<i64>,
    ) -> Result<ReminderChoice, String> {
        self.core
            .choose_event_reminders(event_id, occurrence, minutes)
            .await
            .map_err(|error| error.to_string())
    }

    /// Whether the guests of an event hear that it is deleted (see
    /// [`Core::cancellation_notice`]).
    pub async fn cancellation_notice(
        &self,
        event_id: i64,
        occurrence: Option<i64>,
    ) -> Result<flectar_mail_core::models::CancellationNotice, String> {
        self.core
            .cancellation_notice(event_id, occurrence)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn delete_event(&self, event_id: i64) -> Result<(), String> {
        self.core
            .delete_event(event_id, false)
            .await
            .map_err(|error| error.to_string())
    }

    /// Delete one occurrence of a repeating event, the one with this
    /// RECURRENCE-ID.
    pub async fn delete_occurrence(&self, event_id: i64, occurrence: i64) -> Result<(), String> {
        self.core
            .delete_occurrence(event_id, occurrence)
            .await
            .map_err(|error| error.to_string())
    }

    /// Check the calendars with their servers now, and return once each check
    /// has finished or the time for them is up.
    pub async fn refresh_calendars(&self) {
        // A check that takes longer goes on without anyone waiting for it.
        if let Ok(Err(error)) =
            tokio::time::timeout(REFRESH_LIMIT, self.core.refresh_calendars()).await
        {
            tracing::warn!(%error, "refreshing the calendars failed");
        }
    }

    /// The calendars published on the web that this device subscribed to.
    pub async fn calendar_subscriptions(&self) -> Result<Vec<CalendarSubscription>, String> {
        self.core
            .calendar_subscriptions()
            .await
            .map_err(|error| error.to_string())
    }

    /// Subscribe to the calendar published at `address`. An error reads as a
    /// connection's `last_error` does.
    pub async fn subscribe_to_calendar(
        &self,
        address: String,
        login: Option<Login>,
        name: String,
        from_link: bool,
    ) -> Result<(), String> {
        self.core
            .subscribe_to_calendar(&address, login, name, from_link)
            .await
            .map_err(|error| flectar_mail_core::caldav::task::error_text(&error))
    }

    /// Read a subscription's file with another `login`, and keep that.
    pub async fn sign_in_to_subscription(&self, id: i64, login: Login) -> Result<(), String> {
        self.core
            .sign_in_to_subscription(id, login)
            .await
            .map_err(|error| flectar_mail_core::caldav::task::error_text(&error))
    }

    pub async fn set_subscription_reminders(
        &self,
        connection_id: i64,
        on: bool,
    ) -> Result<(), String> {
        self.core
            .set_subscription_reminders(connection_id, on)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn load_calendar_connections(&self) -> Result<Vec<CalendarConnection>, String> {
        self.core
            .list_calendar_connections()
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn load_calendars(
        &self,
        account_id: Option<i64>,
    ) -> Result<Vec<flectar_mail_core::models::Calendar>, String> {
        self.core
            .list_calendars(account_id)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn connect_provider_calendar<F>(
        &self,
        account_id: i64,
        provider: Provider,
        open_url: F,
    ) -> Result<(), String>
    where
        F: FnOnce(String) -> Result<(), String> + Send + 'static,
    {
        match provider {
            Provider::Gmail => self
                .core
                .connect_google_calendar(account_id, open_url)
                .await
                .map_err(|error| error.to_string())?,
            Provider::Microsoft => self
                .core
                .connect_microsoft_calendar(account_id, open_url)
                .await
                .map_err(|error| error.to_string())?,
            Provider::Generic => return Err("add a CalDAV calendar for this account".into()),
        };
        Ok(())
    }

    /// Add a CalDAV server to the account, or change the connection with
    /// `connection_id`; an empty password keeps the one saved for it.
    pub async fn connect_caldav(
        &self,
        account_id: i64,
        connection_id: Option<i64>,
        url: String,
        username: String,
        password: String,
    ) -> Result<(), String> {
        self.core
            .connect_caldav(ConnectCaldavArgs {
                account_id,
                connection_id,
                url,
                username,
                password: Some(password),
            })
            .await
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    pub async fn set_calendar_connection_enabled(
        &self,
        connection_id: i64,
        enabled: bool,
    ) -> Result<(), String> {
        self.core
            .set_calendar_connection_enabled(connection_id, enabled)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn remove_calendar_connection(&self, connection_id: i64) -> Result<(), String> {
        self.core
            .remove_calendar_connection(connection_id)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn use_jmap_calendars(&self, account_id: i64) -> Result<(), String> {
        self.core
            .use_jmap_calendars(account_id)
            .await
            .map_err(|error| error.to_string())
    }

    /// The calendars the calendar's filter hides, as
    /// [`crate::calendar::LocalCalendarState::agenda_hidden`] has them.
    pub async fn hidden_calendars(&self) -> Result<std::collections::HashSet<i64>, String> {
        let hidden = self.core.calendars_out_of_view().await;
        hidden
            .map(|ids| {
                ids.into_iter()
                    .map(|id| id.unwrap_or(crate::calendar::ON_THIS_DEVICE))
                    .collect()
            })
            .map_err(|error| error.to_string())
    }

    /// Hide a calendar with the calendar's filter or show it again, or show
    /// them all with no `id`.
    pub async fn filter_calendar(&self, id: Option<i64>, shown: bool) -> Result<(), String> {
        match id {
            Some(id) => {
                let id = (id != crate::calendar::ON_THIS_DEVICE).then_some(id);
                self.core.set_calendar_in_view(id, shown).await
            }
            None => self.core.show_calendars_in_view().await,
        }
        .map_err(|error| error.to_string())
    }

    /// Show and sync a calendar, or do neither. One that is shown again
    /// isn't left to the filter to hide.
    pub async fn set_calendar_enabled(
        &self,
        calendar_id: i64,
        enabled: bool,
    ) -> Result<(), String> {
        self.core
            .set_calendar_enabled(calendar_id, enabled)
            .await
            .map_err(|error| error.to_string())?;
        if enabled {
            self.filter_calendar(Some(calendar_id), true).await?;
        }
        Ok(())
    }

    /// Gives a calendar `color`, or without one the server's instead of the
    /// one this device alone has.
    pub async fn set_calendar_color(
        &self,
        calendar_id: i64,
        color: Option<&str>,
    ) -> Result<Calendar, String> {
        match color {
            Some(color) => self.core.set_calendar_color(calendar_id, color).await,
            None => self.core.drop_own_calendar_color(calendar_id).await,
        }
        .map_err(|error| error.to_string())
    }

    pub fn cancel_oauth(&self) {
        self.core.cancel_oauth();
    }

    pub async fn set_oauth_apps(
        &self,
        google: Option<(String, String)>,
        microsoft: Option<String>,
    ) -> Result<flectar_mail_core::models::Settings, String> {
        self.core
            .set_oauth_apps(google, microsoft)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn reauth_account<F>(&self, account_id: i64, open_url: F) -> Result<Account, String>
    where
        F: FnOnce(String) -> Result<(), String> + Send + 'static,
    {
        self.core
            .reauth_account(account_id, open_url)
            .await
            .map_err(|error| error.to_string())
    }

    pub async fn save_draft(&self, args: SaveDraftArgs) -> Result<i64, String> {
        self.core
            .save_draft(args)
            .await
            .map_err(|error| error.to_string())
    }

    /// Send or schedule the saved draft `args` names; `as_opened` says that it is as its
    /// server has it.
    pub async fn queue_send(
        &self,
        args: QueueSendArgs,
        as_opened: bool,
    ) -> Result<QueueSendResult, NotQueued> {
        self.queue_send_and_archive(args, as_opened, None).await
    }

    /// [`Self::queue_send`], which also archives the conversation in `archive`.
    async fn queue_send_and_archive(
        &self,
        args: QueueSendArgs,
        as_opened: bool,
        archive: Option<ArchiveAnswered>,
    ) -> Result<QueueSendResult, NotQueued> {
        let draft_id = Some(args.draft_id);
        let queued = self
            .core
            .queue_send_and_archive(args, as_opened, archive)
            .await;
        queued.map_err(|error| NotQueued {
            error: error.into(),
            draft_id,
        })
    }

    pub async fn message_by_header_id(
        &self,
        account_id: i64,
        message_id: &str,
    ) -> Result<Option<i64>, String> {
        self.core
            .message_by_header_id(account_id, message_id)
            .await
            .map_err(|error| error.to_string())
    }

    /// Save the composer's message as a draft, with all it holds: also what
    /// is typed as a recipient and is no address yet, and which files of the
    /// message it forwards are still to come. `kept` is the key of what was
    /// kept of it while it was written, which the draft takes the place of.
    pub async fn save_new_draft(
        &self,
        message: ComposeMessage<'_>,
        missing_files: Vec<MissingFile>,
        kept: Option<&str>,
    ) -> Result<i64, String> {
        let message = open_message(message, missing_files)?;
        match kept {
            Some(key) => {
                self.core
                    .save_open_message(key, message, OpenSave::Closes)
                    .await
            }
            None => {
                self.core
                    .save_incomplete_draft(message.draft, message.unfinished, message.missing_files)
                    .await
            }
        }
        .map_err(|error| error.to_string())
    }

    /// Save the composer's message, all of it, as the draft that goes out.
    async fn save_to_send(
        &self,
        message: ComposeMessage<'_>,
        kept: Option<&str>,
    ) -> Result<i64, NotQueued> {
        let refused = |error| NotQueued {
            error: NotSent::Failed(error),
            draft_id: None,
        };
        let draft = compose_args(message, true).map_err(refused)?;
        let Some(key) = kept else {
            return self.save_draft(draft).await.map_err(refused);
        };
        let message = OpenMessage {
            draft,
            unfinished: UnfinishedRecipients::default(),
            missing_files: Vec::new(),
        };
        self.core
            .save_open_message(key, message, OpenSave::ToSend)
            .await
            .map_err(|error| refused(error.to_string()))
    }

    /// The recipients of a saved draft that are no addresses yet.
    pub async fn unfinished_recipients(
        &self,
        draft_id: i64,
    ) -> Result<UnfinishedRecipients, String> {
        self.core
            .unfinished_recipients(draft_id)
            .await
            .map_err(|error| error.to_string())
    }

    /// The files of the message it forwards that a draft was saved without.
    pub async fn missing_files(&self, draft_id: i64) -> Result<Vec<MissingFile>, String> {
        self.core
            .missing_files(draft_id)
            .await
            .map_err(|error| error.to_string())
    }

    /// Save the composer's message and send it at `send_at`; `remind_at`
    /// reminds the user unless someone replies by then. `as_opened` says that nothing
    /// changed in a draft that its server has.
    pub async fn schedule_new_message(
        &self,
        message: ComposeMessage<'_>,
        send_at: i64,
        remind_at: Option<i64>,
        kept: Option<&str>,
        as_opened: bool,
    ) -> Result<QueueSendResult, NotQueued> {
        let draft_id = self.save_to_send(message, kept).await?;
        let args = QueueSendArgs {
            draft_id,
            send_at: Some(send_at),
            remind_at,
        };
        self.queue_send(args, as_opened).await
    }

    /// Save the message and queue it to leave once the user's undo delay
    /// has passed (`dispatch_at`), which is at once when it is off;
    /// `remind_at` reminds the user unless someone replies by then. `as_opened` is as for
    /// [`Self::schedule_new_message`]. The conversation in `archive` is archived with it.
    pub async fn send_new_message(
        &self,
        message: ComposeMessage<'_>,
        remind_at: Option<i64>,
        kept: Option<&str>,
        as_opened: bool,
        archive: Option<ArchiveAnswered>,
    ) -> Result<QueueSendResult, NotQueued> {
        let draft_id = self.save_to_send(message, kept).await?;
        let args = QueueSendArgs {
            draft_id,
            send_at: None,
            remind_at,
        };
        self.queue_send_and_archive(args, as_opened, archive).await
    }

    /// What archives with an answer that is begun now (see
    /// [`flectar_mail_core::Core::archive_answered`]).
    pub async fn archive_answered(
        &self,
        thread_id: i64,
        message_id: Option<i64>,
        alone: bool,
        from: ArchiveFrom,
    ) -> Result<Option<ArchiveAnswered>, String> {
        self.core
            .archive_answered(thread_id, message_id, alone, from)
            .await
            .map_err(|error| error.to_string())
    }

    /// The actions that archived a conversation with the send `action_id`, or
    /// None while it is where it was.
    pub async fn archived_with(&self, action_id: i64) -> Result<Option<Vec<i64>>, String> {
        self.core
            .archived_with(action_id)
            .await
            .map_err(|error| error.to_string())
    }

    /// Why the conversation that was to go with the send `action_id` stays, as
    /// Archive would say it.
    pub async fn not_archived_with(&self, action_id: i64) -> Result<Option<Acted>, String> {
        let why = self.core.not_archived_with(action_id).await;
        why.map(|why| {
            why.map(|why| match why {
                NotArchived::NoArchive(address) => Acted::NoArchive(address),
                NotArchived::NotAllowed => Acted::NotAllowed,
            })
        })
        .map_err(|error| error.to_string())
    }

    /// Send a queued message without waiting for the rest of its delay.
    pub async fn send_now(&self, action_id: i64) -> Result<bool, String> {
        self.core
            .send_now(action_id)
            .await
            .map_err(|error| error.to_string())
    }

    /// Take back a queued message before it leaves. False when it is already
    /// on its way, or gone.
    pub async fn cancel_send(&self, action_id: i64) -> Result<bool, String> {
        self.core
            .cancel_send(action_id)
            .await
            .map_err(|error| error.to_string())
    }

    /// Draft `draft_id`, to edit in a composer. An AI agent may replace the
    /// draft's files meanwhile, so the hold keeps the files it names until
    /// the composer holds the draft itself (#1023).
    pub async fn draft_to_edit(&self, draft_id: i64) -> Result<(SaveDraftArgs, DraftHold), String> {
        let hold = self.core.hold_draft(draft_id);
        let draft = self
            .core
            .get_draft(draft_id)
            .await
            .map_err(|error| error.to_string())?;
        Ok((draft, hold))
    }

    pub async fn set_compose_text_style(&self, font: String, size: String) -> Result<(), String> {
        self.update_settings(move |settings| {
            settings.compose_font = font;
            settings.compose_text_size = size;
        })
        .await
    }

    /// How many days links to files sent by link work, 0 for as long as the file is kept, and
    /// whether they ask for a password.
    pub async fn set_link_preferences(
        &self,
        expiry_days: u32,
        password: bool,
    ) -> Result<(), String> {
        self.update_settings(move |settings| {
            settings.link_expiry_days = expiry_days;
            settings.link_password = password;
        })
        .await
    }

    pub async fn set_undo_send_seconds(&self, seconds: i64) -> Result<(), String> {
        self.update_settings(move |settings| settings.undo_send_seconds = seconds)
            .await
    }

    pub async fn wait_for_send(&self, action_id: i64) -> Result<(), NotSent> {
        self.core.wait_for_send(action_id).await.map_err(Into::into)
    }
}

/// Why a send ended without the message known to be out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotSent {
    /// It may have gone out, as the mail server never confirmed it.
    MayBeOut,
    Failed(String),
}

impl From<CoreError> for NotSent {
    fn from(error: CoreError) -> Self {
        match error {
            CoreError::SendUncertain(_) => Self::MayBeOut,
            error => Self::Failed(error.to_string()),
        }
    }
}

impl NotSent {
    /// What the user reads when the message couldn't even be queued: what
    /// `failed` makes of the error, or the question whether it was sent.
    pub(crate) fn not_queued(
        self,
        failed: impl FnOnce(String) -> crate::UiMessage,
    ) -> crate::UiMessage {
        match self {
            Self::MayBeOut => self.message(),
            Self::Failed(error) => failed(error),
        }
    }

    /// What the user reads of it. The draft stays in both cases.
    pub(crate) fn message(self) -> crate::UiMessage {
        match self {
            Self::MayBeOut => crate::UiMessage::plain(
                "This message may already have been sent. If you send it again, it may arrive twice. Your draft is kept.",
            ),
            Self::Failed(mut error) => {
                error.truncate(error.trim_end().len());
                // Another sentence follows it.
                if !error.ends_with(['.', '!', '?', '…', '。']) {
                    error.push('.');
                }
                crate::UiMessage::detail("Message was not sent: {} Your draft is preserved.", error)
            }
        }
    }
}

/// Why a message didn't go to be sent, and the draft it is in, if it was
/// saved to one by then.
#[derive(Debug)]
pub struct NotQueued {
    pub error: NotSent,
    pub draft_id: Option<i64>,
}

/// The composer's message with all it holds, finished or not.
pub(crate) fn open_message(
    message: ComposeMessage<'_>,
    missing_files: Vec<MissingFile>,
) -> Result<OpenMessage, String> {
    let unfinished = unfinished_recipients(&message);
    Ok(OpenMessage {
        draft: compose_args(message, false)?,
        unfinished,
        missing_files,
    })
}

/// The composer's message as the core saves it. One that goes out
/// (`require_recipient`) needs addresses only. A draft leaves out what isn't
/// one yet, which [`unfinished_recipients`] gives.
pub(crate) fn compose_args(
    message: ComposeMessage<'_>,
    require_recipient: bool,
) -> Result<SaveDraftArgs, String> {
    let parse_recipients = |field: &str| {
        if require_recipient {
            parse_recipients(field)
        } else {
            Ok(split_recipients(field).0)
        }
    };
    let recipients = parse_recipients(message.to)?;
    if require_recipient && recipients.is_empty() {
        return Err("enter at least one recipient".to_owned());
    }
    let (cc, bcc) = (
        parse_recipients(message.cc)?,
        parse_recipients(message.bcc)?,
    );
    // Before anything is saved: a message that can't go out stays open in the
    // composer, and each try would leave one more draft.
    if require_recipient {
        flectar_mail_core::mime::check_addresses(recipients.iter().chain(&cc).chain(&bcc))
            .map_err(|error| error.to_string())?;
    }
    Ok(SaveDraftArgs {
        draft_id: message.draft_id,
        account_id: message.account_id,
        from: message.sender_email.map(|email| Address {
            name: None,
            email: email.to_owned(),
        }),
        to: recipients,
        cc,
        bcc,
        subject: message.subject.trim().to_owned(),
        body_text: message.body.to_owned(),
        // Plain text has none, and goes out without.
        body_html: message.body_html.map(str::to_owned),
        mode: message.mode.to_owned(),
        in_reply_to_message_id: message.in_reply_to_message_id,
        in_reply_to_header: message.in_reply_to_header.map(str::to_owned),
        attachments: message.attachments.to_vec(),
        request_read_receipt: message.request_read_receipt,
        importance: message.importance,
    })
}

fn parse_recipients(value: &str) -> Result<Vec<Address>, String> {
    recipient_entries(value).map(parse_address).collect()
}

/// The addresses in a recipient field, and its entries that are none yet.
pub(crate) fn split_recipients(value: &str) -> (Vec<Address>, Vec<String>) {
    let (mut addresses, mut unfinished) = (Vec::new(), Vec::new());
    for entry in recipient_entries(value) {
        match parse_address(entry) {
            Ok(address) => addresses.push(address),
            Err(_) => unfinished.push(entry.to_owned()),
        }
    }
    (addresses, unfinished)
}

/// What the message's recipient fields hold that is no address yet.
pub(crate) fn unfinished_recipients(message: &ComposeMessage<'_>) -> UnfinishedRecipients {
    UnfinishedRecipients {
        to: split_recipients(message.to).1,
        cc: split_recipients(message.cc).1,
        bcc: split_recipients(message.bcc).1,
    }
}

const fn standard_mailbox_view(mailbox: StandardMailbox) -> View {
    match mailbox {
        StandardMailbox::Inbox => View::Inbox,
        StandardMailbox::Starred => View::Starred,
        StandardMailbox::Sent => View::Sent,
        StandardMailbox::Archive => View::Done,
        StandardMailbox::Spam => View::Spam,
        StandardMailbox::Trash => View::Trash,
        StandardMailbox::Drafts => View::Drafts,
    }
}

/// Scope a search inside Trash, Spam or Drafts to that folder unless the user
/// already named a positive folder operator (such as `in:anywhere` or
/// `in:inbox`).
pub(super) fn scoped_search_query(query: &str, view: View) -> String {
    let trimmed = query.trim();
    let role = match view {
        View::Trash => "trash",
        View::Spam => "spam",
        View::Drafts => "drafts",
        _ => return trimmed.to_owned(),
    };
    if trimmed.is_empty() {
        return trimmed.to_owned();
    }
    let parsed = flectar_mail_core::search::parse(trimmed);
    if names_folder_positively(&parsed) {
        return trimmed.to_owned();
    }
    format!("in:{role} ({trimmed})")
}

/// Whether everything the list of `query` in `view` finds is in the mailbox of
/// `role`, which is Trash, Spam or Drafts. The view says so and not the list's
/// title, which a folder of any name can have.
fn stays_in(query: &str, view: View, role: &str) -> bool {
    use flectar_mail_core::search::{Expr, Filter};
    fn only(expr: &Expr, role: &str) -> bool {
        match expr {
            Expr::Filter(filter) => matches!(filter, Filter::In(named) if *named == role),
            Expr::And(parts) => parts.iter().any(|part| only(part, role)),
            Expr::Or(parts) => !parts.is_empty() && parts.iter().all(|part| only(part, role)),
            Expr::Not(_) | Expr::Text(_) => false,
        }
    }
    let query = scoped_search_query(query, view);
    if query.is_empty() {
        return match view {
            View::Trash => role == roles::TRASH,
            View::Spam => role == roles::SPAM,
            View::Drafts => role == roles::DRAFTS,
            _ => false,
        };
    }
    let parsed = flectar_mail_core::search::parse(&query);
    let named = |filter: &Filter| matches!(filter, Filter::In(named) if *named == role);
    parsed.filters.iter().any(named)
        || parsed.expression.as_ref().is_some_and(|expr| only(expr, role))
}

/// Whether `query` says itself which folders it looks in.
fn names_folder(query: &str) -> bool {
    names_folder_positively(&flectar_mail_core::search::parse(query.trim()))
}

pub(super) fn scoped_search_query_for_scope(query: &str, scope: Scope) -> String {
    let view = resolve_scope(scope, &[], &[]).view;
    scoped_search_query(query, view)
}

/// Whether the list of `query` in `scope` is a search, which finds mail in
/// every folder. One in Trash, Spam or Drafts stays there.
pub(super) fn searches_every_folder(query: &str, scope: Scope) -> bool {
    let query = query.trim();
    !query.is_empty() && scoped_search_query_for_scope(query, scope) == query
}

fn names_folder_positively(parsed: &flectar_mail_core::search::ParsedQuery) -> bool {
    use flectar_mail_core::search::Filter;
    parsed
        .filters
        .iter()
        .any(|filter| matches!(filter, Filter::In(_) | Filter::Anywhere))
        || parsed
            .expression
            .as_ref()
            .is_some_and(expr_names_folder_positively)
}

fn expr_names_folder_positively(expr: &flectar_mail_core::search::Expr) -> bool {
    use flectar_mail_core::search::{Expr, Filter};
    match expr {
        Expr::Filter(Filter::In(_) | Filter::Anywhere) => true,
        Expr::And(parts) | Expr::Or(parts) => parts.iter().any(expr_names_folder_positively),
        Expr::Not(_) | Expr::Text(_) | Expr::Filter(_) => false,
    }
}

/// Provider folder role backing a standard mailbox. Starred is a flag, not a
/// folder.
const fn standard_mailbox_role(mailbox: StandardMailbox) -> Option<&'static str> {
    match mailbox {
        StandardMailbox::Inbox => Some("inbox"),
        StandardMailbox::Starred => None,
        StandardMailbox::Sent => Some("sent"),
        StandardMailbox::Archive => Some("archive"),
        StandardMailbox::Spam => Some("spam"),
        StandardMailbox::Trash => Some("trash"),
        StandardMailbox::Drafts => Some("drafts"),
    }
}

/// Whether the sidebar shows the folder as one of its own mailboxes rather
/// than in the folder tree: a standard mailbox, or the account's Scheduled
/// mailbox (RFC 9979), whose mail Scheduled shows.
fn is_built_in_folder(folder: &FolderInfo) -> bool {
    matches!(
        folder.role.as_deref(),
        Some("inbox" | "sent" | "archive" | "spam" | "trash" | "drafts" | "scheduled")
    )
}

#[derive(Clone, Copy)]
struct FolderTreeRoot<'a> {
    folder: &'a FolderInfo,
    depth: usize,
    parent_folder_id: i64,
    standard_mailbox: Option<StandardMailbox>,
}

/// `hides` says whether the account's folders can be hidden (#253).
fn append_folder_tree<'a>(
    entries: &mut Vec<MailboxEntry>,
    root: FolderTreeRoot<'a>,
    account_label: &str,
    hides: bool,
    children: &std::collections::HashMap<i64, Vec<&'a FolderInfo>>,
    visited: &mut std::collections::HashSet<i64>,
) {
    let mut pending = vec![root];
    while let Some(FolderTreeRoot {
        folder,
        depth,
        parent_folder_id,
        standard_mailbox,
    }) = pending.pop()
    {
        if !visited.insert(folder.id) {
            continue;
        }
        let descendants = children.get(&folder.id);
        let has_children = descendants.is_some_and(|descendants| {
            descendants
                .iter()
                .any(|descendant| !visited.contains(&descendant.id))
        });
        let is_standard = standard_mailbox.is_some();
        let label = standard_mailbox
            .map(|mailbox| mailbox.label().to_owned())
            .unwrap_or_else(|| folder_label(folder));
        entries.push(MailboxEntry {
            account_id: folder.account_id,
            folder_id: folder.id,
            parent_folder_id,
            depth,
            has_children,
            is_standard,
            is_selectable: folder.selectable,
            can_create_children: folder.can_create_children,
            can_rename: folder.can_rename,
            can_delete: folder.can_delete,
            // The Inbox and the folders with a role always show.
            can_hide: hides
                && !is_standard
                && folder.role.is_none()
                && !folder.path.eq_ignore_ascii_case("INBOX"),
            mail_rights: folder.mail_rights,
            label,
            scope: Some(
                standard_mailbox.map_or(Scope::Folder(folder.id), |mailbox| Scope::Account {
                    account_id: folder.account_id,
                    mailbox,
                }),
            ),
            context: account_label.to_owned(),
            detail: String::new(),
            avatar: String::new(),
            is_account: false,
            spam_trash_overlap: 0,
            count: 0,
        });

        if let Some(descendants) = descendants {
            for descendant in descendants.iter().rev() {
                if !visited.contains(&descendant.id) {
                    pending.push(FolderTreeRoot {
                        folder: descendant,
                        depth: depth + 1,
                        parent_folder_id: folder.id,
                        standard_mailbox: None,
                    });
                }
            }
        }
    }
}

fn mailbox_entries(
    accounts: &[Account],
    folders: &[FolderInfo],
    local_mail: Option<i64>,
) -> Vec<MailboxEntry> {
    let mut entries = Vec::new();
    for account in accounts {
        let account_label = account_label(account);
        entries.push(MailboxEntry {
            account_id: account.id,
            folder_id: -1,
            parent_folder_id: -1,
            depth: 0,
            has_children: false,
            is_standard: false,
            is_selectable: false,
            can_create_children: account.can_create_top_level_mailbox,
            can_rename: false,
            can_delete: false,
            can_hide: false,
            mail_rights: MailRights::ALL,
            label: account_label.clone(),
            scope: None,
            context: account_label.clone(),
            detail: account.email.clone(),
            avatar: avatar_initials(&account_label),
            is_account: true,
            spam_trash_overlap: 0,
            count: 0,
        });
        append_mailboxes(
            &mut entries,
            account.id,
            &account_label,
            folders,
            match account.mail_protocol {
                MailProtocol::Gmail => Listed::Gmail,
                MailProtocol::Jmap if account.shared => Listed::Shared,
                _ => Listed::Account,
            },
        );
    }
    // Local mail follows the accounts, with only the folders it has: those
    // imported into it and its Trash. The view names its heading.
    if let Some(account_id) = local_mail.filter(|account_id| {
        folders
            .iter()
            .any(|folder| folder.account_id == *account_id)
    }) {
        entries.push(MailboxEntry {
            account_id,
            folder_id: -1,
            parent_folder_id: -1,
            depth: 0,
            has_children: false,
            is_standard: false,
            is_selectable: false,
            can_create_children: true,
            can_rename: false,
            can_delete: false,
            can_hide: false,
            mail_rights: MailRights::ALL,
            label: String::new(),
            scope: None,
            context: String::new(),
            detail: String::new(),
            avatar: String::new(),
            is_account: true,
            spam_trash_overlap: 0,
            count: 0,
        });
        append_mailboxes(&mut entries, account_id, "", folders, Listed::Local);
    }
    entries
}

/// Whose mailboxes [`append_mailboxes`] lists.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Listed {
    Account,
    /// Only folders with a role; its other labels are labels.
    Gmail,
    /// A JMAP shared mailbox: of the standard mailboxes without a folder only
    /// the Inbox, where the account opens, and Starred, as its owner may
    /// share just some of its folders.
    Shared,
    /// Mail kept on this device: the folders it was given first, then only
    /// the standard mailboxes it has.
    Local,
}

/// One account's mailboxes: its standard mailboxes, each listed even
/// without a folder, then its own folders as a tree.
fn append_mailboxes(
    entries: &mut Vec<MailboxEntry>,
    account_id: i64,
    account_label: &str,
    folders: &[FolderInfo],
    listed: Listed,
) {
    let (gmail, local) = (listed == Listed::Gmail, listed == Listed::Local);
    let account_folders = folders
        .iter()
        .filter(|folder| folder.account_id == account_id)
        .collect::<Vec<_>>();
    // Gmail's labels are its own, and local mail has no settings to show a
    // hidden folder again (#253).
    let hides = !gmail && !local;
    let role_folders = StandardMailbox::ALL
        .into_iter()
        .filter_map(|mailbox| {
            let role = standard_mailbox_role(mailbox)?;
            account_folders
                .iter()
                .copied()
                .find(|folder| folder.role.as_deref() == Some(role))
                .map(|folder| (mailbox, folder))
        })
        .collect::<std::collections::HashMap<_, _>>();
    let role_folder_ids = role_folders
        .values()
        .map(|folder| folder.id)
        .collect::<std::collections::HashSet<_>>();
    let mut tree_folders = account_folders
        .into_iter()
        .filter(|folder| {
            role_folder_ids.contains(&folder.id) || (!gmail && !is_built_in_folder(folder))
        })
        .collect::<Vec<_>>();
    // Lowercase once per folder: `sort_by_key` would re-allocate the key on
    // every comparison (O(n log n) allocations for n folders).
    tree_folders.sort_by_cached_key(|folder| (folder.display_name.to_lowercase(), folder.id));

    // Fresh discovery provides explicit local parent ids. Path inference
    // preserves an upgraded database's existing hierarchy until its first
    // authoritative provider discovery populates those new ids.
    let ids_by_name = tree_folders
        .iter()
        .map(|folder| (folder.path.as_str(), folder.id))
        .collect::<std::collections::HashMap<_, _>>();
    let folder_ids = tree_folders
        .iter()
        .map(|folder| folder.id)
        .collect::<std::collections::HashSet<_>>();
    let parent_ids = tree_folders
        .iter()
        .map(|folder| {
            let path_parent_id = folder
                .is_jmap
                .then_some(" / ")
                .or(folder.delimiter.as_deref())
                .filter(|delimiter| !delimiter.is_empty())
                .and_then(|delimiter| folder.path.rsplit_once(delimiter))
                .and_then(|(parent, _)| ids_by_name.get(parent).copied());
            let parent_id = folder
                .parent_id
                .filter(|parent| *parent != folder.id && folder_ids.contains(parent))
                .or(path_parent_id)
                .unwrap_or(-1);
            // Special-use mailboxes remain pinned roots, matching the
            // standard ordering used by major desktop mail clients.
            (
                folder.id,
                if role_folder_ids.contains(&folder.id) {
                    -1
                } else {
                    parent_id
                },
            )
        })
        .collect::<std::collections::HashMap<_, _>>();
    // Children inherit `tree_folders`' name order, so they need no sort.
    let mut children = std::collections::HashMap::<i64, Vec<&FolderInfo>>::new();
    for folder in &tree_folders {
        let parent_id = parent_ids.get(&folder.id).copied().unwrap_or(-1);
        if parent_id >= 0 {
            children.entry(parent_id).or_default().push(folder);
        }
    }

    let mut visited = std::collections::HashSet::new();
    let append_standard = |entries: &mut Vec<MailboxEntry>,
                           visited: &mut std::collections::HashSet<i64>| {
        for mailbox in StandardMailbox::ALL {
            if let Some(folder) = role_folders.get(&mailbox).copied() {
                append_folder_tree(
                    entries,
                    FolderTreeRoot {
                        folder,
                        depth: 0,
                        parent_folder_id: -1,
                        standard_mailbox: Some(mailbox),
                    },
                    account_label,
                    hides,
                    &children,
                    visited,
                );
                continue;
            }
            let always = match listed {
                Listed::Account | Listed::Gmail => true,
                Listed::Shared => {
                    matches!(mailbox, StandardMailbox::Inbox | StandardMailbox::Starred)
                }
                Listed::Local => false,
            };
            if !always {
                continue;
            }
            entries.push(MailboxEntry {
                account_id,
                folder_id: -1,
                parent_folder_id: -1,
                depth: 0,
                has_children: false,
                is_standard: true,
                is_selectable: true,
                can_create_children: false,
                can_rename: false,
                can_delete: false,
                can_hide: false,
                mail_rights: MailRights::ALL,
                label: mailbox.label().to_owned(),
                scope: Some(Scope::Account {
                    account_id,
                    mailbox,
                }),
                context: account_label.to_owned(),
                detail: String::new(),
                avatar: String::new(),
                is_account: false,
                spam_trash_overlap: 0,
                count: 0,
            });
        }
    };
    // Accounts lead with their standard mailboxes; local mail ends with them.
    if !local {
        append_standard(entries, &mut visited);
    }

    let roots = tree_folders
        .iter()
        .copied()
        .filter(|folder| {
            !role_folder_ids.contains(&folder.id)
                && parent_ids.get(&folder.id).copied().unwrap_or(-1) < 0
        })
        .collect::<Vec<_>>();
    for root in roots {
        append_folder_tree(
            entries,
            FolderTreeRoot {
                folder: root,
                depth: 0,
                parent_folder_id: -1,
                standard_mailbox: None,
            },
            account_label,
            hides,
            &children,
            &mut visited,
        );
    }
    if local {
        append_standard(entries, &mut visited);
    }

    // Broken or cyclic provider data must not make a mailbox disappear.
    // Promote one unvisited node at a time to a safe root; the visited set
    // then bounds traversal and prevents duplicates.
    for folder in tree_folders {
        if !visited.contains(&folder.id) {
            append_folder_tree(
                entries,
                FolderTreeRoot {
                    folder,
                    depth: 0,
                    parent_folder_id: -1,
                    standard_mailbox: None,
                },
                account_label,
                hides,
                &children,
                &mut visited,
            );
        }
    }
}

fn mailbox_entries_with_counts(
    accounts: &[Account],
    folders: &[FolderInfo],
    local_mail: Option<i64>,
    badges: &[MailboxBadgeCounts],
) -> Vec<MailboxEntry> {
    let mut entries = mailbox_entries(accounts, folders, local_mail);
    let mut counts = None::<&MailboxBadgeCounts>;
    for entry in &mut entries {
        if counts.is_none_or(|counts| counts.account_id != entry.account_id) {
            counts = badges
                .iter()
                .find(|counts| counts.account_id == entry.account_id);
        }
        let Some(counts) = counts else {
            continue;
        };
        let overlap = &counts.spam_trash_overlap;
        entry.spam_trash_overlap = badge(match entry.scope {
            Some(Scope::Account { mailbox, .. }) => match mailbox {
                StandardMailbox::Inbox => overlap.inbox,
                StandardMailbox::Sent => overlap.sent,
                StandardMailbox::Archive => overlap.archive,
                _ => 0,
            },
            Some(Scope::Folder(id)) => overlap.folders.get(&id).copied().unwrap_or(0),
            _ => 0,
        });
        entry.count = match entry.scope {
            Some(Scope::Account { mailbox, .. }) => mailbox_badge(mailbox, counts),
            Some(Scope::Folder(folder_id)) => counts
                .folders
                .binary_search_by_key(&folder_id, |(id, _)| *id)
                .map_or(0, |index| badge(counts.folders[index].1)),
            _ => 0,
        };
    }
    entries
}

fn unified_mailbox_entries(badges: &[MailboxBadgeCounts]) -> Vec<MailboxEntry> {
    let sum = |count: fn(&MailboxBadgeCounts) -> i64| badges.iter().map(count).sum();
    let total = MailboxBadgeCounts {
        inbox: sum(|counts| counts.inbox),
        starred: sum(|counts| counts.starred),
        drafts: sum(|counts| counts.drafts),
        sent: sum(|counts| counts.sent),
        archive: sum(|counts| counts.archive),
        spam: sum(|counts| counts.spam),
        trash: sum(|counts| counts.trash),
        ..Default::default()
    };
    // The unified inbox has a dedicated sidebar row.
    let mailboxes = StandardMailbox::ALL
        .into_iter()
        .filter(|mailbox| *mailbox != StandardMailbox::Inbox);
    let mut entries = Vec::with_capacity(StandardMailbox::ALL.len() - 1);
    for mailbox in mailboxes {
        entries.push(MailboxEntry {
            account_id: 0,
            folder_id: -1,
            parent_folder_id: -1,
            depth: 0,
            has_children: false,
            is_standard: true,
            is_selectable: true,
            can_create_children: false,
            can_rename: false,
            can_delete: false,
            can_hide: false,
            mail_rights: MailRights::ALL,
            label: mailbox.label().to_owned(),
            scope: Some(Scope::Unified(mailbox)),
            context: "Unified".to_owned(),
            detail: String::new(),
            avatar: String::new(),
            is_account: false,
            spam_trash_overlap: 0,
            count: mailbox_badge(mailbox, &total),
        });
    }
    entries
}

/// Label, category and Important/Other badges of the shown accounts.
fn sidebar_badges(badges: &[MailboxBadgeCounts]) -> SidebarBadges {
    let mut sidebar = SidebarBadges::default();
    for counts in badges {
        sidebar.important = sidebar.important.saturating_add(badge(counts.important));
        sidebar.other = sidebar.other.saturating_add(badge(counts.other));
        for (label, count) in &counts.labels {
            let total = sidebar.labels.entry(*label).or_default();
            *total = total.saturating_add(badge(*count));
        }
    }
    sidebar
}

fn mailbox_badge(mailbox: StandardMailbox, counts: &MailboxBadgeCounts) -> u32 {
    badge(match mailbox {
        StandardMailbox::Inbox => counts.inbox,
        StandardMailbox::Starred => counts.starred,
        StandardMailbox::Sent => counts.sent,
        StandardMailbox::Archive => counts.archive,
        StandardMailbox::Spam => counts.spam,
        StandardMailbox::Trash => counts.trash,
        StandardMailbox::Drafts => counts.drafts,
    })
}

fn badge(count: i64) -> u32 {
    u32::try_from(count).unwrap_or(if count < 0 { 0 } else { u32::MAX })
}

/// The folders of `scope` whose unread mail only on the server its list
/// mentions at its end: inboxes, archives and the user's own folders, where
/// older unread mail is worth downloading. Sent mail, drafts, spam and trash
/// are not, and labels and inbox halves span folders.
fn server_only_folders(scope: Scope, folders: &[FolderInfo]) -> Vec<i64> {
    let role = |mailbox| match mailbox {
        StandardMailbox::Inbox => Some(roles::INBOX),
        StandardMailbox::Archive => Some(roles::ARCHIVE),
        _ => None,
    };
    let (account, role) = match scope {
        Scope::Unified(mailbox) => (None, role(mailbox)),
        Scope::Account {
            account_id,
            mailbox,
        } => (Some(account_id), role(mailbox)),
        Scope::Folder(id) => {
            return folders
                .iter()
                .filter(|folder| {
                    folder.id == id
                        && folder
                            .role
                            .as_deref()
                            .is_none_or(|role| [roles::INBOX, roles::ARCHIVE].contains(&role))
                })
                .map(|folder| folder.id)
                .collect();
        }
        Scope::Important
        | Scope::Other
        | Scope::Snoozed
        | Scope::Scheduled
        | Scope::Label { .. } => {
            return Vec::new();
        }
    };
    let Some(role) = role else {
        return Vec::new();
    };
    folders
        .iter()
        .filter(|folder| {
            folder.role.as_deref() == Some(role)
                && account.is_none_or(|account| folder.account_id == account)
        })
        .map(|folder| folder.id)
        .collect()
}

/// The cursor of a list row: its timeline time and id, in `grouping`.
pub fn row_cursor(grouping: MailGrouping, time: i64, id: i64) -> MailCursor {
    match grouping {
        MailGrouping::Conversations => MailCursor::Thread(ThreadCursor {
            last_message_at: time,
            thread_id: id,
        }),
        MailGrouping::Messages => MailCursor::Message(MessageCursor {
            date: time,
            message_id: id,
        }),
    }
}

/// Whether a loaded row is a conversation or a single message.
fn row_grouping(row: &MailMessage) -> MailGrouping {
    if row.message_id.is_some() {
        MailGrouping::Messages
    } else {
        MailGrouping::Conversations
    }
}

/// The cursor of a loaded row.
pub fn cursor_of(row: &MailMessage) -> MailCursor {
    row_cursor(row_grouping(row), row.date_ms, i64::from(row.id))
}

/// The cursor a page in `order` reads from to start with a loaded `row`.
pub fn cursor_before_row(row: &MailMessage, order: ListOrder) -> MailCursor {
    cursor_before(row_grouping(row), row.date_ms, i64::from(row.id), order)
}

/// The cursor a page in `order` reads from to start with the row of `time`
/// and `id`: the same time and the next id toward the list's start. Ids are
/// whole numbers, so that leaves out no other row.
pub fn cursor_before(grouping: MailGrouping, time: i64, id: i64, order: ListOrder) -> MailCursor {
    let id = match order {
        ListOrder::OldestFirst => id - 1,
        ListOrder::NewestFirst => id + 1,
    };
    row_cursor(grouping, time, id)
}

/// The lists with these saved keys. A key the app no longer knows is left
/// out, and its list is newest first.
fn oldest_first_scopes(keys: Vec<String>) -> std::collections::HashSet<Scope> {
    keys.into_iter()
        .filter_map(|key| key.parse::<Scope>().ok())
        .collect()
}

/// The columns the store has for each list's key, and for every other list
/// under an empty one. A key the app no longer knows is left out.
fn saved_columns(saved: Vec<(String, String)>) -> ListColumns {
    let mut columns = ListColumns::default();
    for (key, shown) in saved {
        let shown = Columns::parse(&shown);
        if key.is_empty() {
            columns.rest = shown;
        } else if let Ok(scope) = key.parse() {
            columns.own.insert(scope, shown);
        }
    }
    columns
}

/// What `scope` belongs to, which its saved order and columns go with.
fn list_owner(scope: Scope) -> ListOwner {
    match scope {
        Scope::Unified(_) | Scope::Important | Scope::Other | Scope::Snoozed | Scope::Scheduled => {
            ListOwner::Unified
        }
        Scope::Label { id, .. } => ListOwner::Label(id),
        Scope::Folder(id) => ListOwner::Folder(id),
        Scope::Account { account_id, .. } => ListOwner::Account(account_id),
    }
}

struct ScopeResolution {
    account_id: Option<i64>,
    folder_id: Option<i64>,
    /// The folder is All Mail, not one of the user's own.
    all_mail: bool,
    split_id: Option<i64>,
    label_id: Option<i64>,
    view: View,
    title: String,
}

fn resolve_scope(scope: Scope, folders: &[FolderInfo], labels: &[Label]) -> ScopeResolution {
    let unfiltered = |view, title: &str| ScopeResolution {
        account_id: None,
        folder_id: None,
        all_mail: false,
        split_id: None,
        label_id: None,
        view,
        title: title.to_owned(),
    };
    match scope {
        Scope::Unified(mailbox) => unfiltered(standard_mailbox_view(mailbox), mailbox.label()),
        Scope::Important => ScopeResolution {
            split_id: Some(-1),
            ..unfiltered(View::Inbox, "Important")
        },
        Scope::Other => ScopeResolution {
            split_id: Some(-2),
            ..unfiltered(View::Inbox, "Other")
        },
        Scope::Snoozed => unfiltered(View::Snoozed, "Snoozed"),
        Scope::Scheduled => unfiltered(View::Scheduled, "Scheduled"),
        Scope::Label { id, .. } => match labels.iter().find(|label| label.id == id) {
            Some(label) => ScopeResolution {
                account_id: label.owner_account_id,
                label_id: Some(id),
                ..unfiltered(
                    if label.is_auto {
                        View::Inbox
                    } else {
                        View::All
                    },
                    &label.name,
                )
            },
            None => resolve_scope(Scope::UNIFIED_INBOX, folders, labels),
        },
        Scope::Folder(id) => match folders.iter().find(|folder| folder.id == id) {
            Some(folder) => ScopeResolution {
                account_id: Some(folder.account_id),
                folder_id: Some(folder.id),
                all_mail: folder.role.as_deref() == Some(roles::ALL),
                ..unfiltered(view_for_folder(folder), &folder_label(folder))
            },
            None => resolve_scope(Scope::UNIFIED_INBOX, folders, labels),
        },
        Scope::Account {
            account_id,
            mailbox,
        } => ScopeResolution {
            account_id: Some(account_id),
            ..unfiltered(standard_mailbox_view(mailbox), mailbox.label())
        },
    }
}

/// A warm-start scope is presentation data and can outlive an account,
/// folder or label. Accept only scopes represented by the current local
/// database; otherwise fall back to the visible inbox before querying its
/// first page.
fn validated_startup_scope(
    preferred: Scope,
    accounts: &[Account],
    folders: &[FolderInfo],
    local_mail: Option<i64>,
    labels: &[Label],
) -> Scope {
    let scope = match preferred {
        Scope::Unified(_) | Scope::Important | Scope::Other | Scope::Snoozed | Scope::Scheduled => {
            Some(preferred)
        }
        // A label can move between sections, e.g. when it becomes automatic.
        Scope::Label { id, .. } => {
            labels
                .iter()
                .find(|label| label.id == id)
                .map(|label| Scope::Label {
                    kind: LabelKind::of(label.is_auto, label.owner_account_id),
                    id,
                })
        }
        Scope::Folder(_) => mailbox_entries(accounts, folders, local_mail)
            .iter()
            .any(|mailbox| mailbox.scope == Some(preferred))
            .then_some(preferred),
        Scope::Account { account_id, .. } => mailbox_entries(accounts, folders, local_mail)
            .iter()
            .any(|mailbox| mailbox.account_id == account_id && mailbox.scope == Some(preferred))
            .then_some(preferred),
    };
    scope.unwrap_or(Scope::UNIFIED_INBOX).visible_for(accounts)
}

/// Rows show when snoozed mail comes back only in the Snoozed view, and when
/// a draft goes out only in the Scheduled view; other views show their usual
/// dates.
///
/// A conversation's row shows its soonest send.
fn shown_times(mut message: MailMessage, view: View, sends: &[ScheduledSend]) -> MailMessage {
    if view != View::Snoozed {
        message.snoozed_until = None;
    }
    let send = sends
        .iter()
        .filter(|send| match message.message_id {
            Some(draft) => send.draft_id == draft,
            None => send.thread_id.is_some() && send.thread_id == message.thread_id,
        })
        .min_by_key(|send| send.send_at);
    with_send(message, send)
}

/// `message` with when `send` sends it, or why it hasn't gone out.
fn with_send(mut message: MailMessage, send: Option<&ScheduledSend>) -> MailMessage {
    message.send_at = send.map(|send| send.send_at);
    // A send that was tried and waits to be tried again keeps the reason it
    // hasn't gone out yet.
    let waiting = send.is_some_and(|send| send.state == "pending" && send.error.is_some());
    message.send_error = send
        .filter(|send| waiting || matches!(send.state.as_str(), "failed" | "uncertain"))
        .map(|send| send.error.clone().unwrap_or_default());
    message.send_uncertain = send.is_some_and(|send| send.state == "uncertain");
    message.send_waiting = waiting;
    message
}

/// The row of a conversation in `folder`, in a list about its `listed` mail.
fn summary_to_message(
    thread: ThreadSummary,
    accounts: &[Account],
    folder: &str,
    listed: ShownMail,
) -> Option<MailMessage> {
    let id = i32::try_from(thread.id).ok()?;
    let message_count = thread.message_count_in(listed).max(1);
    // A conversation can be visible in Inbox and Sent at the same time. Keep
    // the row identified by the people on the other side of the exchange so a
    // newly sent reply does not make an Inbox row look like mail from oneself.
    // Until someone else has written, those are the people it went to.
    let mut display_participants = thread
        .participants
        .iter()
        .filter(|person| {
            !thread
                .account_addresses
                .iter()
                .any(|own| own.eq_ignore_ascii_case(&person.email))
        })
        .collect::<Vec<_>>();
    if !thread.sent_to.is_empty() {
        display_participants = thread.sent_to.iter().collect();
    } else if display_participants.is_empty() {
        display_participants.extend(thread.participants.iter());
    }
    let (sender, address) = display_people(&display_participants);
    let thread_account = accounts
        .iter()
        .find(|account| account.id == thread.account_id);
    let account = thread_account
        .map(account_label)
        .unwrap_or_else(|| thread.account_email.clone().unwrap_or_default());
    let domain = domain_from_address(&address).unwrap_or_default();

    let initials = initials(&sender);
    Some(MailMessage {
        id,
        thread_id: Some(thread.id),
        message_id: None,
        account_id: thread.account_id,
        account,
        folder: folder.to_owned(),
        sender,
        to_others: !thread.sent_to.is_empty(),
        address,
        domain,
        initials,
        subject: display_thread_subject(&thread.subject),
        preview: thread.snippet,
        date_ms: thread.last_message_at,
        snoozed_until: thread.snoozed_until,
        send_at: None,
        send_error: None,
        send_uncertain: false,
        send_waiting: false,
        being_sent: false,
        reply_reminder_at: thread.reply_reminder_at,
        reply_reminder_due: thread.reply_reminder_due,
        to: String::new(),
        to_people: Vec::new(),
        cc_people: Vec::new(),
        reply_to_people: Vec::new(),
        reply_to_line: None,
        repeated_end: Default::default(),
        label: if thread.unread_count > 0 {
            "UNREAD".to_owned()
        } else {
            "MAIL".to_owned()
        },
        unread: thread.unread_count > 0,
        starred: thread.is_starred,
        has_attachments: thread.has_attachments,
        message_count,
        attachments: Vec::new(),
        has_replied: thread.has_replied,
        high_importance: thread.high_importance,
        is_outgoing: false,
        labels: thread.labels,
        html: None,
        html_part: false,
        text: None,
        body_pending: true,
        body_failure: String::new(),
        sender_verification: String::new(),
        remote_image_sender: None,
        can_unsubscribe: false,
        can_block: false,
        link: thread.link,
        reply_list: None,
        in_drafts: false,
        in_scheduled: false,
        in_shared_mailbox: false,
        sender_blocked: false,
        in_spam: false,
        unwanted: thread.unwanted,
        text_repair: Default::default(),
        invitation: None,
        receipt: None,
        returned_receipts: Vec::new(),
        refused_recipients: Vec::new(),
        verification_code: thread.verification_code,
        account_uses_labels: thread_account
            .is_some_and(|account| account.mail_protocol == MailProtocol::Gmail),
        rights: thread.rights,
        in_trash: thread.in_trash,
        archivable: thread.archivable,
        from_trash: false,
        listed,
        archive_list: ArchiveList::Inbox,
        first_attachment: thread.first_attachment,
        attachment_total: thread.attachment_total,
        details: None,
        detached: false,
    })
}

/// What a message calls someone: their name where it gives one, else their
/// address.
pub(crate) fn display_name(person: &Address) -> &str {
    person
        .name
        .as_deref()
        .filter(|name| !name.trim().is_empty())
        .unwrap_or(&person.email)
}

/// Everyone a message went to, on one line, its To recipients before its Cc
/// ones, as in "Ada, Grace, alan@example.com".
fn recipients_line(to: &[Address], cc: &[Address]) -> String {
    to.iter()
        .chain(cc)
        .map(display_name)
        .collect::<Vec<_>>()
        .join(", ")
}

/// A row's people, named as "A", "A, B" or "A, B +N", and the first one's
/// address, which names the row's avatar.
fn display_people(people: &[&Address]) -> (String, String) {
    let address = people
        .first()
        .map(|person| person.email.clone())
        .unwrap_or_default();
    let sender = match people {
        [] => address.clone(),
        [only] => display_name(only).to_owned(),
        [first, second] => format!("{}, {}", display_name(first), display_name(second)),
        [first, second, rest @ ..] => format!(
            "{}, {} +{}",
            display_name(first),
            display_name(second),
            rest.len()
        ),
    };
    (sender, address)
}

/// One message as its own mail-list row. A row is named by the other side of
/// the exchange: the sender, or for mail sent from the account, the people it
/// went to. The subject keeps its reply prefixes, which tell messages of a
/// conversation apart.
fn message_summary_to_message(
    message: MessageSummary,
    accounts: &[Account],
    folder: &str,
) -> Option<MailMessage> {
    let id = i32::try_from(message.id).ok()?;
    let people = if message.sent_to.is_empty() {
        vec![&message.from]
    } else {
        message.sent_to.iter().collect::<Vec<_>>()
    };
    let (sender, address) = display_people(&people);
    let message_account = accounts
        .iter()
        .find(|account| account.id == message.account_id);
    let account = message_account
        .map(account_label)
        .unwrap_or_else(|| message.account_email.clone().unwrap_or_default());
    let domain = domain_from_address(&address).unwrap_or_default();
    let initials = initials(&sender);
    Some(MailMessage {
        id,
        thread_id: Some(message.thread_id),
        message_id: Some(message.id),
        account_id: message.account_id,
        account,
        folder: folder.to_owned(),
        sender,
        to_others: !message.sent_to.is_empty(),
        address,
        domain,
        initials,
        subject: message.subject.trim().to_owned(),
        preview: message.snippet,
        date_ms: message.date,
        snoozed_until: message.snoozed_until,
        send_at: None,
        send_error: None,
        send_uncertain: false,
        send_waiting: false,
        being_sent: false,
        reply_reminder_at: message.reply_reminder_at,
        reply_reminder_due: message.reply_reminder_due,
        to: recipients_line(&message.to, &[]),
        to_people: message.to.clone(),
        cc_people: Vec::new(),
        reply_to_people: Vec::new(),
        reply_to_line: None,
        repeated_end: Default::default(),
        label: if message.is_draft {
            "DRAFT".to_owned()
        } else if !message.is_read {
            "UNREAD".to_owned()
        } else {
            "MAIL".to_owned()
        },
        unread: !message.is_read && !message.is_draft,
        starred: message.is_starred,
        has_attachments: message.has_attachments,
        message_count: 1,
        attachments: Vec::new(),
        has_replied: message.has_replied,
        high_importance: message.high_importance,
        is_outgoing: message.is_outgoing,
        labels: message.labels,
        html: None,
        html_part: false,
        text: None,
        body_pending: true,
        body_failure: String::new(),
        sender_verification: String::new(),
        remote_image_sender: None,
        can_unsubscribe: false,
        can_block: false,
        link: message.link,
        reply_list: None,
        in_drafts: false,
        in_scheduled: false,
        in_shared_mailbox: false,
        sender_blocked: false,
        in_spam: false,
        unwanted: message.unwanted,
        text_repair: Default::default(),
        invitation: None,
        receipt: None,
        returned_receipts: Vec::new(),
        refused_recipients: Vec::new(),
        verification_code: message.verification_code,
        account_uses_labels: message_account
            .is_some_and(|account| account.mail_protocol == MailProtocol::Gmail),
        rights: message.rights,
        in_trash: message.in_trash,
        archivable: message.archivable,
        from_trash: false,
        listed: ShownMail::default(),
        archive_list: ArchiveList::Inbox,
        first_attachment: message.first_attachment,
        attachment_total: message.attachment_total,
        details: None,
        detached: false,
    })
}

/// Keep the newest message's display casing and local prefixes while removing
/// transport reply prefixes that belong to individual messages, not the
/// conversation title.
fn display_thread_subject(subject: &str) -> String {
    let mut remaining = subject.trim();
    let mut leading_tags = String::new();
    while let Some(tag_end) = remaining
        .strip_prefix('[')
        .and_then(|rest| rest.find(']').map(|index| index + 1))
    {
        let (tag, rest) = remaining.split_at(tag_end + 1);
        if !leading_tags.is_empty() {
            leading_tags.push(' ');
        }
        leading_tags.push_str(tag.trim());
        remaining = rest.trim_start();
    }
    while let Some(colon) = remaining.find(':') {
        let prefix = remaining[..colon].trim();
        let token = prefix
            .split_once('[')
            .map_or(prefix, |(token, _)| token)
            .trim();
        if !matches!(
            token.to_ascii_lowercase().as_str(),
            "re" | "fw" | "fwd" | "aw" | "sv"
        ) {
            break;
        }
        remaining = remaining[colon + 1..].trim_start();
    }
    match (leading_tags.is_empty(), remaining.is_empty()) {
        (true, _) => remaining.to_owned(),
        (false, true) => leading_tags,
        (false, false) => format!("{leading_tags} {remaining}"),
    }
}

/// The newest message of a conversation that isn't an unsent draft, which has
/// nothing to archive, star or answer. Drafts for which `sent` holds count as
/// mail. Trash also lists a conversation for a draft thrown away there, so its
/// newest message can be one, as can that of a conversation of drafts alone.
fn newest_mail(
    listed_for: ListedFor,
    messages: &[MessageDetail],
    sent: impl Fn(&MessageDetail) -> bool,
) -> Option<&MessageDetail> {
    messages
        .iter()
        .rfind(|message| listed_for == ListedFor::Trash || !message.is_draft || sent(message))
        .or_else(|| messages.last())
}

/// The message a conversation opens on when none was asked for. One without
/// the draft its list is about, as when that was sent meanwhile, opens on its
/// newest mail.
fn opening_message(
    listed_for: ListedFor,
    messages: &[MessageDetail],
    sends: &[ScheduledSend],
) -> Option<i64> {
    let drafts = || messages.iter().rev().filter(|message| message.is_draft);
    let draft = match listed_for {
        ListedFor::Send => sends
            .iter()
            .filter(|send| drafts().any(|draft| draft.id == send.draft_id))
            .min_by_key(|send| send.send_at)
            .map(|send| send.draft_id),
        // One in Trash is a draft too, but not what Drafts lists.
        ListedFor::Draft => drafts()
            .find(|draft| draft.in_drafts)
            .or_else(|| drafts().next())
            .map(|draft| draft.id),
        ListedFor::Mail | ListedFor::Trash => None,
    };
    // A scheduled reply, and one that may have gone out, tell so when they open.
    // Once thrown away, the latter has told it.
    let sent = |message: &MessageDetail| {
        message.in_drafts && message.send_state.as_deref() == Some("uncertain")
            || sends.iter().any(|send| send.draft_id == message.id)
    };
    draft.or_else(|| newest_mail(listed_for, messages, sent).map(|message| message.id))
}

/// `message` of the conversation that `row` lists. A draft has its own send
/// of `sends`, not one of another draft in the conversation.
fn detail_to_message(
    row: &MailMessage,
    message: &MessageDetail,
    sends: &[ScheduledSend],
    body_loaded: bool,
) -> MailMessage {
    let sender = message
        .from
        .name
        .clone()
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| message.from.email.clone());
    let html = body_loaded.then(|| {
        readable_message_html(
            message.html_body.as_deref(),
            message.text_body.as_deref(),
            &message.snippet,
        )
    });
    let html_part = body_loaded
        && own_html(message.html_body.as_deref(), message.text_body.as_deref()).is_some();

    let initials = initials(&sender);
    let send = sends
        .iter()
        .find(|send| message.is_draft && send.draft_id == message.id);
    let shown = MailMessage {
        id: row.id,
        thread_id: row.thread_id,
        message_id: row.message_id,
        account_id: row.account_id,
        account: row.account.clone(),
        folder: row.folder.clone(),
        sender,
        to_others: false,
        address: message.from.email.clone(),
        domain: domain_from_address(&message.from.email).unwrap_or_default(),
        initials,
        subject: message.subject.clone(),
        preview: message.snippet.clone(),
        date_ms: message.date,
        snoozed_until: row.snoozed_until,
        send_at: None,
        send_error: None,
        send_uncertain: false,
        send_waiting: false,
        being_sent: false,
        reply_reminder_at: row.reply_reminder_at,
        reply_reminder_due: row.reply_reminder_due,
        to: recipients_line(&message.to, &message.cc),
        to_people: message.to.clone(),
        cc_people: message.cc.clone(),
        reply_to_people: message.reply_to.clone(),
        reply_to_line: None,
        repeated_end: Default::default(),
        label: if message.is_draft {
            "DRAFT".to_owned()
        } else if message.is_outgoing {
            "SENT".to_owned()
        } else if message.is_read {
            "MAIL".to_owned()
        } else {
            "UNREAD".to_owned()
        },
        unread: !message.is_read,
        starred: row.starred,
        has_attachments: !message.attachments.is_empty(),
        message_count: row.message_count,
        attachments: if body_loaded {
            message.attachments.clone()
        } else {
            Vec::new()
        },
        has_replied: row.has_replied,
        high_importance: row.high_importance,
        is_outgoing: message.is_outgoing,
        labels: row.labels.clone(),
        html,
        html_part,
        text: if body_loaded {
            message.text_body.clone()
        } else {
            None
        },
        body_pending: message.body_state != "cached",
        body_failure: message
            .body_failure
            .filter(|_| message.body_state != "cached")
            .map(|failure| failure.as_str().to_owned())
            .unwrap_or_default(),
        sender_verification: message.sender_verification.as_str().to_owned(),
        // The messages a body carries come from their own senders, whom an
        // exception for this one doesn't cover.
        remote_image_sender: if message.is_draft
            || message.is_outgoing
            || message.in_spam
            || message.shows_messages_inside
        {
            None
        } else {
            flectar_mail_core::remote_images::RemoteImageRule::for_sender(
                &message.from.email,
                message.sender_verification,
            )
        },
        can_unsubscribe: !message.is_draft
            && !message.is_outgoing
            && !message.in_spam
            && message.list_unsubscribe.as_deref().is_some_and(|header| {
                // The core says when an account that only receives can't
                // send the request.
                flectar_mail_core::unsubscribe::plan(header, false, true).is_some()
            }),
        can_block: !message.is_draft && !message.is_outgoing && message.from.email.contains('@'),
        link: message.link.clone(),
        reply_list: None,
        in_drafts: message.in_drafts,
        in_scheduled: false,
        in_shared_mailbox: message.in_shared_mailbox,
        sender_blocked: message.sender_blocked,
        in_spam: message.in_spam,
        unwanted: false,
        text_repair: message.text_repair,
        invitation: None,
        receipt: message.receipt_request.clone().map(|request| ReceiptAsk {
            message_id: message.id,
            request,
        }),
        returned_receipts: message.returned_receipts.clone(),
        refused_recipients: message.refused_recipients.clone(),
        verification_code: row.verification_code.clone(),
        account_uses_labels: row.account_uses_labels,
        rights: row.rights,
        in_trash: row.in_trash,
        archivable: row.archivable,
        from_trash: row.from_trash,
        listed: row.listed,
        archive_list: row.archive_list,
        first_attachment: row.first_attachment.clone(),
        attachment_total: row.attachment_total,
        details: row.details.clone(),
        detached: false,
    };
    let mut shown = with_send(shown, send);
    let send_is = |state| message.is_draft && message.send_state.as_deref() == Some(state);
    shown.being_sent = send_is("queued");
    // Also of one sent at once, which isn't among the scheduled ones.
    shown.send_waiting |= send_is("retrying");
    shown.send_uncertain |= send_is("uncertain");
    shown
}

fn detail_to_conversation_message(
    row: &MailMessage,
    message: &MessageDetail,
    sends: &[ScheduledSend],
    body_loaded: bool,
) -> Option<MailMessage> {
    let mut projected = detail_to_message(row, message, sends, body_loaded);
    projected.id = i32::try_from(message.id).ok()?;
    projected.thread_id = Some(message.thread_id);
    projected.account_id = message.account_id;
    projected.message_count = 1;
    projected.is_outgoing = message.is_outgoing;
    Some(projected)
}

pub(crate) fn readable_message_html(
    html: Option<&str>,
    text: Option<&str>,
    snippet: &str,
) -> String {
    own_html(html, text)
        .map(str::to_owned)
        .or_else(|| {
            text.filter(|value| !value.trim().is_empty())
                .map(text_to_html)
        })
        // A newly opened message can have an allocated, but still empty,
        // body row while its MIME sections are in flight. Its preview shows
        // meanwhile.
        .unwrap_or_else(|| text_to_html(display_preview(snippet)))
}

pub(crate) fn account_label(account: &Account) -> String {
    account.label().to_owned()
}

fn avatar_initials(label: &str) -> String {
    let mut words = label
        .split_whitespace()
        .filter_map(|word| word.chars().next());
    let Some(first) = words.next() else {
        return "?".to_owned();
    };
    let second = words.next();
    second.map_or_else(
        || first.to_uppercase().collect(),
        |second| format!("{}{}", first.to_uppercase(), second.to_uppercase()),
    )
}

fn folder_label(folder: &FolderInfo) -> String {
    match folder.role.as_deref() {
        Some("inbox") => "Inbox".to_owned(),
        Some("sent") => "Sent".to_owned(),
        Some("archive") => "Archive".to_owned(),
        Some("drafts") => "Drafts".to_owned(),
        Some("trash") => "Trash".to_owned(),
        Some("spam") => "Spam".to_owned(),
        _ => folder
            .names()
            .last()
            .map(|name| name.trim().to_owned())
            .unwrap_or_default(),
    }
}

/// The mail that `list` is of, whose folder and recipients its rows show.
/// `archived` are the folders whose mail Archive lists.
///
/// A search finds mail of every folder, unless it is kept to Drafts, or to the
/// Trash or Spam it was started in.
fn listed_mail(list: ListRead<'_>, folders: &[FolderInfo], archived: Vec<i64>) -> ListedMail {
    let ScopeResolution {
        view, folder_id, ..
    } = *list.resolved;
    let searches = !list.query.trim().is_empty();
    let only_drafts = stays_in(list.query, view, roles::DRAFTS);
    let role = match view {
        _ if only_drafts => Some(roles::DRAFTS),
        View::Trash | View::Spam if searches && names_folder(list.query) => None,
        View::Trash => Some(roles::TRASH),
        View::Spam => Some(roles::SPAM),
        _ if searches => None,
        View::Inbox => Some(roles::INBOX),
        View::Sent => Some(roles::SENT),
        View::Scheduled => Some(roles::SCHEDULED),
        View::Drafts | View::Done | View::Starred | View::Snoozed | View::All => None,
    };
    let scheduled = view == View::Scheduled && !searches;
    ListedMail {
        folders: match folder_id.filter(|_| !searches) {
            Some(folder) => vec![folder],
            None if view == View::Done && !searches => archived,
            None => folders
                .iter()
                .filter(|folder| role.is_some() && folder.role.as_deref() == role)
                .map(|folder| folder.id)
                .collect(),
        },
        scheduled,
        alone: scheduled || only_drafts,
    }
}

/// The details of a row of `account_id` as its list shows them. Gmail and JMAP
/// keep a message in several folders, of which it names the one listed.
fn shown_details(
    details: &flectar_mail_core::models::RowDetails,
    account_id: i64,
    listed: &ListedMail,
    folders: &[FolderInfo],
) -> RowDetails {
    let recipients = details.to.iter().collect::<Vec<_>>();
    let main = details.folder_id;
    let elsewhere = details.listed && !main.is_some_and(|main| listed.folders.contains(&main));
    let of_list = |folder: &&FolderInfo| {
        elsewhere && folder.account_id == account_id && listed.folders.contains(&folder.id)
    };
    let folder = folders
        .iter()
        .find(of_list)
        .or_else(|| folders.iter().find(|folder| main == Some(folder.id)));
    RowDetails {
        recipients: display_people(&recipients).0,
        size: details.size.and_then(|size| u64::try_from(size).ok()),
        folder: folder.map(folder_label).unwrap_or_default(),
        standard_folder: folder.is_some_and(|folder| folder.role.is_some()),
    }
}

fn view_for_folder(folder: &FolderInfo) -> View {
    match folder.role.as_deref() {
        Some("inbox") => View::Inbox,
        Some("sent") => View::Sent,
        Some("drafts") => View::Drafts,
        Some("archive") => View::Done,
        Some("trash") => View::Trash,
        Some("spam") => View::Spam,
        _ => View::All,
    }
}

fn initials(name: &str) -> String {
    let mut letters = name
        .split_whitespace()
        .filter_map(|part| part.chars().next())
        .take(2)
        .collect::<String>()
        .to_uppercase();
    if letters.is_empty() {
        letters.push('?');
    }
    letters
}

fn text_to_html(text: &str) -> String {
    crate::plain_text_view::document(text, crate::plain_text_view::look())
}

/// Translated text follows the target language, even when a paragraph
/// starts with a name in another script (#240).
pub(crate) fn text_to_html_in(text: &str, right_to_left: bool) -> String {
    crate::plain_text_view::document(
        text,
        crate::plain_text_view::Look {
            direction: if right_to_left {
                parley::BaseDirection::Rtl
            } else {
                parley::BaseDirection::Ltr
            },
            ..crate::plain_text_view::look()
        },
    )
}

/// `message` to reply to, forward or edit as new, from `account`, which has
/// `sender_identities` and sends from `default_sender_email` by default.
fn compose_source(
    message: MessageDetail,
    shows_messages: bool,
    (account, sender_identities, default_sender_email): (Account, Vec<SenderIdentity>, String),
) -> ComposeSource {
    let reply_list = list_to_reply_to(&message, |email| {
        flectar_mail_core::sender_identities::is_own_address(&sender_identities, email)
    });
    let read = message.body_state == "cached";
    let html_body = message.html_body.filter(|html| !html.trim().is_empty());
    let pictures = message
        .attachments
        .iter()
        .filter(|file| html_body.is_some() && file.in_body && !file.inside_message)
        .cloned()
        .collect();
    let attachments = files_to_carry(message.attachments, html_body.is_some());
    ComposeSource {
        message_id: message.id,
        account_id: account.id,
        account_email: account.email,
        sender_identities,
        default_sender_email,
        from: message.from,
        to: message.to,
        cc: message.cc,
        reply_to: message.reply_to,
        reply_list,
        subject: message.subject,
        date: message.date,
        // The preview stands for the text of one that has only HTML, but not
        // of one that isn't here yet, nor of one whose text is all the
        // messages it carries.
        text_body: message
            .text_body
            .filter(|body| !body.trim().is_empty())
            .or_else(|| (read && !shows_messages).then_some(message.snippet))
            .unwrap_or_default(),
        html_body,
        attachments,
        pictures,
        shows_messages,
    }
}

/// The files of a message that a forward, or a copy edited as new, carries:
/// those the HTML it carries doesn't show, whatever their disposition says,
/// and none inside a message among them, which that message carries (#257).
fn files_to_carry(
    attachments: Vec<flectar_mail_core::models::AttachmentMeta>,
    carries_html: bool,
) -> Vec<flectar_mail_core::models::AttachmentMeta> {
    attachments
        .into_iter()
        .filter(|attachment| !(carries_html && attachment.in_body) && !attachment.inside_message)
        .collect()
}

/// Fixture rows with one stable id per fixture account, in first-seen order.
#[cfg(test)]
pub fn fixture_messages() -> Vec<MailMessage> {
    let mut accounts = Vec::new();
    fixtures()
        .into_iter()
        .map(|fixture| {
            let mut message = MailMessage::from_fixture(fixture);
            let index = accounts
                .iter()
                .position(|account| *account == message.account)
                .unwrap_or_else(|| {
                    accounts.push(message.account.clone());
                    accounts.len() - 1
                });
            message.account_id = index as i64 + 1;
            message
        })
        .collect()
}

#[cfg(test)]
pub fn fixtures() -> Vec<EmailFixture> {
    #[derive(serde::Deserialize)]
    struct DemoData {
        emails: Vec<EmailFixture>,
        selected_to: String,
    }
    let mut data: DemoData =
        serde_json::from_str(include_str!("../resources/screenshots/demo-data.json"))
            .expect("valid shared screenshot fixture");
    for email in &mut data.emails {
        email.to.clone_from(&data.selected_to);
        // Renderer tests need an HTML document; screenshots render the shared
        // demo-email.html instead. Build test HTML from the same rows.
        email.html = format!(
            "<html><body><h1>{}</h1><p>{}</p><p><a href=\"https://{}\">Open message</a> · \
             <a href=\"https://flectar.com\">Flectar Mail</a></p></body></html>",
            email.subject,
            email.preview,
            domain_from_address(&email.address).unwrap_or_default()
        );
    }
    data.emails
}

#[cfg(test)]
mod tests {
    use super::{
        ComposeMessage, MailTarget, SidebarBadges, compose_args, detail_to_message,
        display_thread_subject, files_to_carry, mailbox_entries, mailbox_entries_with_counts,
        message_summary_to_message, readable_message_html, recipients_line, resolve_scope,
        server_only_folders, shown_times, sidebar_badges, summary_to_message,
        unified_mailbox_entries, validated_startup_scope, with_local_mail,
    };
    use crate::mail_scope::{LabelKind, Scope, StandardMailbox};
    use flectar_mail_core::models::{
        Account, ActionTarget, Address, AuthKind, FolderInfo, Importance, Label, MailProtocol,
        MailboxBadgeCounts, MessageDetail, MessageSummary, Provider, ScheduledSend,
        SenderVerification, ShownMail, ThreadSummary, View,
    };
    use std::collections::HashMap;
    use std::sync::Arc;

    fn test_account() -> Account {
        Account {
            id: 1,
            email: "person@example.com".into(),
            display_name: Some("Person".into()),
            name: None,
            avatar_url: None,
            provider: Provider::Generic,
            auth_kind: AuthKind::Password,
            mail_protocol: MailProtocol::Imap,
            sync_state: "idle".into(),
            sync_error: None,
            sync_retry_at: None,
            can_create_top_level_mailbox: true,
            server_keeps_mail_days: None,
            caught_up_at: None,
            shared: false,
            read_only: false,
        }
    }

    /// Only received mail outside Spam, whose From domain passed DMARC and an
    /// aligned DKIM signature and whose body is all its sender's own, names a
    /// sender whose remote images may load without asking (#988).
    #[test]
    fn only_a_senders_own_confirmed_mail_may_always_load_images() {
        type Change = fn(&mut MessageDetail);
        let row = super::fixtures()
            .into_iter()
            .map(super::MailMessage::from_fixture)
            .next()
            .unwrap();
        let sender = |change: Change| {
            let mut message = MessageDetail {
                id: 5,
                link: None,
                thread_id: 9,
                account_id: 1,
                from: Address {
                    name: Some("Shop".into()),
                    email: "News@shop.example".into(),
                },
                to: Vec::new(),
                cc: Vec::new(),
                reply_to: Vec::new(),
                subject: "Offers".into(),
                date: 1_700_000_000_000,
                is_read: true,
                is_starred: false,
                is_draft: false,
                is_outgoing: false,
                snippet: String::new(),
                body_state: "cached".into(),
                body_failure: None,
                text_body: None,
                html_body: Some("<p>Offers</p>".into()),
                automation_note: None,
                attachments: Vec::new(),
                list_unsubscribe: None,
                list_unsubscribe_post: None,
                list_post: None,
                via: None,
                sender_verification: SenderVerification::Domain,
                send_state: None,
                send_error: None,
                in_spam: false,
                in_drafts: false,
                in_shared_mailbox: false,
                sender_blocked: false,
                receipt_request: None,
                returned_receipts: Vec::new(),
                refused_recipients: Vec::new(),
                shows_messages_inside: false,
                text_repair: Default::default(),
            };
            change(&mut message);
            detail_to_message(&row, &message, &[], true)
                .remote_image_sender
                .map(|sender| sender.as_str().to_owned())
        };
        assert_eq!(sender(|_| {}).as_deref(), Some("news@shop.example"));

        // Each differs from the allowed message in one thing.
        let refused: [(&str, Change); 6] = [
            ("a draft", |message| message.is_draft = true),
            ("sent mail", |message| message.is_outgoing = true),
            ("mail in Spam", |message| message.in_spam = true),
            ("mail that carries other messages", |message| {
                message.shows_messages_inside = true
            }),
            ("mail that passed only Microsoft's own check", |message| {
                message.sender_verification = SenderVerification::Microsoft
            }),
            ("mail from an unconfirmed sender", |message| {
                message.sender_verification = SenderVerification::None
            }),
        ];
        for (mail, change) in refused {
            assert_eq!(sender(change), None, "{mail} names no sender to allow");
        }
    }

    #[test]
    fn only_inboxes_archives_and_own_folders_mention_mail_on_the_server() {
        let folder = |id, account_id, role: Option<&str>| FolderInfo {
            id,
            account_id,
            parent_id: None,
            display_name: String::new(),
            is_jmap: false,
            path: format!("folder-{id}"),
            delimiter: Some("/".into()),
            role: role.map(str::to_owned),
            selectable: true,
            can_create_children: true,
            can_rename: true,
            can_delete: true,
            mail_rights: Default::default(),
        };
        let folders = [
            folder(1, 1, Some("inbox")),
            folder(2, 1, Some("archive")),
            folder(3, 1, Some("sent")),
            folder(4, 1, None),
            folder(5, 1, Some("spam")),
            folder(6, 2, Some("inbox")),
        ];
        let account = |account_id, mailbox| Scope::Account {
            account_id,
            mailbox,
        };
        assert_eq!(server_only_folders(Scope::UNIFIED_INBOX, &folders), [1, 6]);
        assert_eq!(
            server_only_folders(account(2, StandardMailbox::Inbox), &folders),
            [6]
        );
        assert_eq!(
            server_only_folders(account(1, StandardMailbox::Archive), &folders),
            [2]
        );
        assert_eq!(server_only_folders(Scope::Folder(4), &folders), [4]);
        assert_eq!(server_only_folders(Scope::Folder(1), &folders), [1]);
        for scope in [
            Scope::Unified(StandardMailbox::Sent),
            account(1, StandardMailbox::Spam),
            Scope::Folder(3),
            Scope::Folder(5),
            Scope::Important,
            Scope::Label {
                kind: LabelKind::Global,
                id: 1,
            },
        ] {
            assert!(server_only_folders(scope, &folders).is_empty(), "{scope:?}");
        }
    }

    #[test]
    fn every_mailbox_and_folder_gets_the_badge_of_its_list() {
        let folder = |id, path: &str, role: Option<&str>| FolderInfo {
            id,
            account_id: 1,
            parent_id: None,
            display_name: path.into(),
            is_jmap: false,
            path: path.into(),
            delimiter: Some("/".into()),
            role: role.map(str::to_owned),
            selectable: true,
            can_create_children: true,
            can_rename: true,
            can_delete: true,
            mail_rights: Default::default(),
        };
        let folders = [
            folder(1, "INBOX", Some("inbox")),
            folder(2, "Archive", Some("archive")),
            folder(3, "Projects", None),
            // A custom folder only shares the Inbox's name.
            folder(4, "Inbox", None),
        ];
        let badges = [
            MailboxBadgeCounts {
                account_id: 1,
                inbox: 4,
                starred: 2,
                drafts: 1,
                sent: 1,
                archive: 3,
                spam: 5,
                trash: 6,
                spam_trash_overlap: flectar_mail_core::models::SpamTrashOverlap {
                    inbox: 2,
                    folders: HashMap::from([(3, 1)]),
                    ..Default::default()
                },
                important: 3,
                other: 1,
                // The Inbox row counts its view, which leaves out snoozes.
                folders: vec![(1, 9), (2, 3), (3, 2)],
                labels: vec![(20, 2)],
                non_empty: Default::default(),
            },
            MailboxBadgeCounts {
                account_id: 2,
                inbox: 1,
                archive: 1,
                other: 1,
                labels: vec![(20, 1), (30, 4)],
                ..Default::default()
            },
        ];

        let entries = mailbox_entries_with_counts(&[test_account()], &folders, None, &badges);
        let count = |scope| {
            entries
                .iter()
                .find(|entry| entry.scope == Some(scope))
                .unwrap()
                .count
        };
        let standard = |mailbox| Scope::Account {
            account_id: 1,
            mailbox,
        };
        for (mailbox, expected) in [
            (StandardMailbox::Inbox, 4),
            (StandardMailbox::Starred, 2),
            (StandardMailbox::Sent, 1),
            (StandardMailbox::Archive, 3),
            (StandardMailbox::Spam, 5),
            (StandardMailbox::Trash, 6),
            (StandardMailbox::Drafts, 1),
        ] {
            assert_eq!(count(standard(mailbox)), expected, "{mailbox:?}");
        }
        assert_eq!(count(Scope::Folder(3)), 2);
        assert_eq!(count(Scope::Folder(4)), 0);
        let overlaps = entries
            .iter()
            .filter(|entry| entry.spam_trash_overlap > 0)
            .map(|entry| (entry.scope.unwrap(), entry.spam_trash_overlap))
            .collect::<Vec<_>>();
        assert_eq!(
            overlaps,
            [(standard(StandardMailbox::Inbox), 2), (Scope::Folder(3), 1)]
        );
        assert!(
            entries
                .iter()
                .filter(|entry| entry.is_account)
                .all(|entry| entry.count == 0)
        );

        let unified = unified_mailbox_entries(&badges);
        let unified_count = |mailbox| {
            unified
                .iter()
                .find(|entry| entry.scope == Some(Scope::Unified(mailbox)))
                .unwrap()
                .count
        };
        assert_eq!(unified_count(StandardMailbox::Archive), 4);
        assert_eq!(unified_count(StandardMailbox::Trash), 6);
        assert_eq!(
            sidebar_badges(&badges),
            SidebarBadges {
                labels: HashMap::from([(20, 3), (30, 4)]),
                important: 3,
                other: 2,
            }
        );
    }

    #[test]
    fn a_jmap_scheduled_mailbox_is_scheduled_rather_than_a_folder() {
        let folder = |id, name: &str, role: Option<&str>| FolderInfo {
            id,
            account_id: 1,
            parent_id: None,
            display_name: name.into(),
            is_jmap: true,
            path: name.into(),
            delimiter: None,
            role: role.map(str::to_owned),
            selectable: true,
            can_create_children: true,
            can_rename: true,
            can_delete: true,
            mail_rights: Default::default(),
        };
        let folders = [
            folder(1, "Inbox", Some("inbox")),
            folder(2, "Scheduled", Some("scheduled")),
            folder(3, "Projects", None),
        ];
        let entries = mailbox_entries_with_counts(&[test_account()], &folders, None, &[]);
        let shown = entries
            .iter()
            .filter_map(|entry| match entry.scope {
                Some(Scope::Folder(id)) => Some(id),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(shown, [3]);
        assert!(entries.iter().all(|entry| entry.folder_id != 2));
    }

    #[test]
    fn single_account_scopes_preserve_every_standard_view() {
        for (provider, mail_protocol) in [
            (Provider::Generic, MailProtocol::Imap),
            (Provider::Gmail, MailProtocol::Gmail),
            (Provider::Microsoft, MailProtocol::Imap),
            (Provider::Microsoft, MailProtocol::Graph),
        ] {
            let mut account = test_account();
            account.provider = provider;
            account.mail_protocol = mail_protocol;
            account.display_name = Some("Work / Personal".into());
            let accounts = [account];
            let entries = mailbox_entries(&accounts, &[], None);
            for mailbox in StandardMailbox::ALL {
                let unified = Scope::Unified(mailbox);
                let scope = unified.visible_for(&accounts);
                assert!(entries.iter().any(|entry| entry.scope == Some(scope)));
                assert_eq!(
                    validated_startup_scope(unified, &accounts, &[], None, &[]),
                    scope
                );
                let before = resolve_scope(unified, &[], &[]);
                let after = resolve_scope(scope, &[], &[]);
                assert_eq!(after.view, before.view);
                assert_eq!(after.account_id, Some(1));
                assert_eq!(after.folder_id, None);
                assert_eq!(after.title, mailbox.label());
            }
            let removed = Scope::Account {
                account_id: 2,
                mailbox: StandardMailbox::Sent,
            };
            assert_eq!(
                validated_startup_scope(removed, &accounts, &[], None, &[]),
                Scope::Account {
                    account_id: 1,
                    mailbox: StandardMailbox::Inbox
                }
            );
        }
    }

    #[test]
    fn startup_keeps_known_navigation_and_drops_stale_targets() {
        let mut second = test_account();
        second.id = 2;
        let accounts = [test_account(), second];
        let folders = [FolderInfo {
            id: 42,
            account_id: 2,
            parent_id: None,
            display_name: "Receipts".into(),
            is_jmap: false,
            path: "Receipts".into(),
            delimiter: Some("/".into()),
            role: None,
            selectable: true,
            can_create_children: true,
            can_rename: true,
            can_delete: true,
            mail_rights: Default::default(),
        }];
        let kept = [
            Scope::Unified(StandardMailbox::Drafts),
            Scope::Important,
            Scope::Other,
            Scope::Folder(42),
            Scope::Account {
                account_id: 2,
                mailbox: StandardMailbox::Spam,
            },
        ];
        for scope in kept {
            assert_eq!(
                validated_startup_scope(scope, &accounts, &folders, None, &[]),
                scope
            );
        }
        let stale = [
            Scope::Folder(43),
            Scope::Account {
                account_id: 3,
                mailbox: StandardMailbox::Inbox,
            },
            Scope::Label {
                kind: LabelKind::Global,
                id: 9,
            },
        ];
        for scope in stale {
            assert_eq!(
                validated_startup_scope(scope, &accounts, &folders, None, &[]),
                Scope::UNIFIED_INBOX
            );
        }
    }

    #[test]
    fn empty_in_flight_body_falls_back_to_the_message_snippet() {
        let html = readable_message_html(Some("  \n"), Some(""), "Instagram message preview");

        assert!(html.contains("Instagram message preview"));
        assert!(!html.trim().is_empty());
    }

    #[test]
    fn rich_body_wins_when_it_is_available() {
        let html = readable_message_html(
            Some("<main><strong>Rich message</strong></main>"),
            Some("plain message"),
            "preview",
        );

        assert_eq!(html, "<main><strong>Rich message</strong></main>");
    }

    #[test]
    fn gmail_text_bodies_show_as_plain_text() {
        // The Gmail sync stores a message that has only text as that text in
        // a `<pre>`, which reads like plain-text mail from other accounts.
        let text = "مرحباً <Ana> & team,\n\n> Earlier reply";
        let stored = "<pre>مرحباً &lt;Ana&gt; &amp; team,\n\n&gt; Earlier reply</pre>";
        let plain = readable_message_html(None, Some(text), "preview");
        assert!(plain.contains("unicode-bidi:plaintext"));
        assert_eq!(
            readable_message_html(Some(stored), Some(text), "preview"),
            plain
        );
        // A sender's own preformatted HTML is left as it is.
        let authored = "<pre style=\"color:#333\">Hi</pre>";
        assert_eq!(
            readable_message_html(Some(authored), Some("Hi"), "preview"),
            authored
        );
    }

    #[test]
    fn plain_text_body_preserves_reply_lines_and_quote_depth() {
        // Each quote level shows as a bar instead of its marks (#544). A
        // reply quotes the text as it was written, marks and all.
        let text = "Hi Tomas,\n\n> Earlier reply\n>> Older reply";
        let html = readable_message_html(None, Some(text), "preview");
        let prepared = crate::renderer::prepare_email_html(&html).unwrap();

        assert!(html.contains("white-space:pre-wrap"));
        assert!(html.contains(
            "<div>Hi Tomas,</div><div><br></div><blockquote dir=\"ltr\"><div>Earlier reply</div>\
             <blockquote dir=\"ltr\"><div>Older reply</div></blockquote></blockquote>"
        ));
        let lines: Vec<&str> = prepared
            .plain_text
            .lines()
            .filter(|line| !line.is_empty())
            .collect();
        assert_eq!(lines, ["Hi Tomas,", "Earlier reply", "Older reply"]);
    }

    fn message_summary(from: &str, sent_to: &[&str], outgoing: bool) -> MessageSummary {
        MessageSummary {
            id: 41,
            link: None,
            thread_id: 22,
            account_id: 1,
            account_email: Some("person@example.com".into()),
            subject: "Re: Launch review".into(),
            snippet: "Tuesday works.".into(),
            from: Address {
                name: None,
                email: from.into(),
            },
            to: Vec::new(),
            sent_to: sent_to
                .iter()
                .map(|email| Address {
                    name: None,
                    email: (*email).into(),
                })
                .collect(),
            date: 5,
            is_read: false,
            is_starred: true,
            is_draft: false,
            is_outgoing: outgoing,
            has_attachments: false,
            has_replied: false,
            high_importance: false,
            snoozed_until: None,
            reply_reminder_at: None,
            reply_reminder_due: false,
            labels: vec![3],
            verification_code: None,
            first_attachment: None,
            attachment_total: 0,
            rights: Default::default(),
            in_trash: Default::default(),
            archivable: Default::default(),
            unwanted: false,
        }
    }

    #[test]
    fn a_message_row_shows_that_message_and_acts_on_it_alone() {
        let row = message_summary_to_message(
            message_summary("maya@example.com", &[], false),
            &[test_account()],
            "Inbox",
        )
        .unwrap();
        assert_eq!(row.id, 41);
        assert_eq!(row.message_id, Some(41));
        assert_eq!(row.thread_id, Some(22));
        assert_eq!(row.sender, "maya@example.com");
        // Reply prefixes tell the messages of a conversation apart.
        assert_eq!(row.subject, "Re: Launch review");
        assert_eq!(row.message_count, 1);
        assert!(row.unread && row.starred);
        assert_eq!(row.labels, [3]);
        assert_eq!(
            MailTarget::of(&row),
            Some(MailTarget::Message {
                id: 41,
                thread_id: 22
            })
        );
        assert_eq!(
            MailTarget::of(&row).unwrap().action_target(),
            ActionTarget::Messages(vec![41])
        );

        // Mail the account sent is named by the people it went to, also when
        // its To names none of them (#1395).
        let sent = message_summary(
            "person@example.com",
            &["maya@example.com", "alex@example.com"],
            true,
        );
        let row = message_summary_to_message(sent, &[test_account()], "Sent").unwrap();
        assert_eq!(row.sender, "maya@example.com, alex@example.com");
        assert_eq!(row.address, "maya@example.com");
        let to_oneself = message_summary("person@example.com", &[], true);
        let row = message_summary_to_message(to_oneself, &[test_account()], "Sent").unwrap();
        assert_eq!(row.sender, "person@example.com");
    }

    /// A scheduled draft says when it goes out, why it hasn't yet while its
    /// send is tried again, or why it didn't.
    #[test]
    fn a_scheduled_draft_says_why_its_send_waits() {
        let shown = |state: &str, error: Option<&str>| {
            let mut draft = message_summary("person@example.com", &["maya@example.com"], true);
            draft.is_draft = true;
            let row = message_summary_to_message(draft, &[test_account()], "Scheduled").unwrap();
            let send = ScheduledSend {
                action_id: 9,
                draft_id: 41,
                thread_id: Some(22),
                account_id: 1,
                send_at: 1_000,
                state: state.into(),
                error: error.map(str::to_owned),
            };
            shown_times(row, View::Scheduled, &[send])
        };
        let refused = "smtp.example.com rejected the username person or its password";
        let waiting = shown("pending", Some(refused));
        assert_eq!(waiting.send_at, Some(1_000));
        assert_eq!(waiting.send_error.as_deref(), Some(refused));
        assert!(waiting.send_waiting && !waiting.send_uncertain);
        // Not tried yet, or being tried right now: only its time.
        for (state, error) in [("pending", None), ("inflight", Some(refused))] {
            let row = shown(state, error);
            assert_eq!((row.send_error, row.send_waiting), (None, false), "{state}");
        }
        // A send that failed waits for the user instead.
        let failed = shown("failed", Some(refused));
        assert_eq!(failed.send_error.as_deref(), Some(refused));
        assert!(!failed.send_waiting);
    }

    #[test]
    fn the_reader_names_everyone_a_message_went_to() {
        let person = |name: Option<&str>, email: &str| Address {
            name: name.map(str::to_owned),
            email: email.into(),
        };
        assert_eq!(
            recipients_line(
                &[
                    person(Some("Ada"), "ada@example.com"),
                    person(Some(" "), "grace@example.com"),
                ],
                &[person(Some("Alan Turing"), "alan@example.com")],
            ),
            "Ada, grace@example.com, Alan Turing"
        );
        assert_eq!(recipients_line(&[], &[]), "");
    }

    #[test]
    fn thread_summary_projects_participants_and_message_count() {
        let thread = ThreadSummary {
            id: 22,
            link: None,
            account_id: 1,
            account_email: Some("person@example.com".into()),
            account_addresses: vec!["PERSON@EXAMPLE.COM".into()],
            subject: "Re: Launch review".into(),
            snippet: "Tuesday works for everyone.".into(),
            participants: vec![
                Address {
                    name: Some("Me".into()),
                    email: "person@example.com".into(),
                },
                Address {
                    name: Some("Maya".into()),
                    email: "maya@example.com".into(),
                },
                Address {
                    name: Some("Alex".into()),
                    email: "alex@example.com".into(),
                },
                Address {
                    name: None,
                    email: "lee@example.com".into(),
                },
            ],
            sent_to: Vec::new(),
            last_message_at: 0,
            message_count: 4,
            unread_count: 1,
            is_starred: false,
            has_attachments: false,
            has_replied: true,
            high_importance: false,
            snoozed_until: None,
            reply_reminder_at: None,
            reply_reminder_due: false,
            labels: Vec::new(),
            verification_code: Some("482913".into()),
            first_attachment: Some(flectar_mail_core::models::AttachmentMeta {
                id: 7,
                filename: Some("Launch plan.pdf".into()),
                mime_type: Some("application/pdf".into()),
                size: Some(2048),
                is_inline: false,
                in_body: false,
                holds_files: false,
                inside_message: false,
            }),
            attachment_total: 2,
            rights: Default::default(),
            in_trash: Default::default(),
            archivable: Default::default(),
            unwanted: false,
            listed: Default::default(),
        };
        let row = summary_to_message(thread.clone(), &[test_account()], "Inbox", ShownMail::Kept)
            .unwrap();

        assert_eq!(
            row.account, "Person",
            "the owner's name without a name of its own"
        );
        let named = Account {
            name: Some("Shop".into()),
            ..test_account()
        };
        assert_eq!(
            summary_to_message(thread.clone(), &[named], "Inbox", ShownMail::Kept)
                .unwrap()
                .account,
            "Shop"
        );
        assert_eq!(row.sender, "Maya, Alex +1");
        assert!(!row.unwanted);
        let unwanted = ThreadSummary {
            unwanted: true,
            ..thread.clone()
        };
        let unwanted =
            summary_to_message(unwanted, &[test_account()], "Search", ShownMail::Kept).unwrap();
        assert!(unwanted.unwanted);
        assert_eq!(row.address, "maya@example.com");
        assert_eq!(MailTarget::of(&row), Some(MailTarget::Thread(22)));
        assert_eq!(row.subject, "Launch review");
        assert_eq!(row.message_count, 4);
        assert_eq!(row.id, 22);
        assert_eq!(row.verification_code.as_deref(), Some("482913"));
        assert_eq!(row.first_attachment.as_ref().map(|file| file.id), Some(7));
        assert_eq!(row.attachment_total, 2);
        assert!(
            !row.account_uses_labels,
            "IMAP labels are filed like folders"
        );
        // Mail nobody has answered names the people it went to (#1385).
        let person = |name: &str, email: &str| Address {
            name: Some(name.into()),
            email: email.into(),
        };
        let sent = ThreadSummary {
            participants: vec![person("Me", "person@example.com")],
            sent_to: vec![
                person("Ben Okoro", "ben@example.net"),
                person("Ada", "ada@example.com"),
            ],
            ..thread.clone()
        };
        let row =
            summary_to_message(sent.clone(), &[test_account()], "Sent", ShownMail::Kept).unwrap();
        assert_eq!(row.sender, "Ben Okoro, Ada");
        assert_eq!(row.address, "ben@example.net");
        assert_eq!(row.domain, "example.net");
        assert_eq!(row.initials, super::initials("Ben Okoro, Ada"));
        let to_oneself = ThreadSummary {
            sent_to: Vec::new(),
            ..sent
        };
        let row =
            summary_to_message(to_oneself, &[test_account()], "Sent", ShownMail::Kept).unwrap();
        assert_eq!(row.sender, "Me");
        let gmail = Account {
            provider: Provider::Gmail,
            mail_protocol: MailProtocol::Gmail,
            ..test_account()
        };
        assert!(
            summary_to_message(thread, &[gmail], "Inbox", ShownMail::Kept)
                .unwrap()
                .account_uses_labels
        );
    }

    #[test]
    fn conversation_subject_drops_reply_prefixes_and_keeps_local_tags() {
        assert_eq!(display_thread_subject("Re: Re[2]: Launch"), "Launch");
        assert_eq!(
            display_thread_subject("[INVOICE] Re: Payment"),
            "[INVOICE] Payment"
        );
        assert_eq!(
            display_thread_subject("Re: [team] Standup"),
            "[team] Standup"
        );
    }

    /// A forward carries a message among the files whole, and not the files
    /// listed after it as that message's again (#257). An image the HTML it
    /// carries shows goes with that HTML.
    #[test]
    fn a_forward_carries_the_files_of_a_message_inside_it_once() {
        let file = |id, in_body, inside_message| flectar_mail_core::models::AttachmentMeta {
            id,
            filename: None,
            mime_type: None,
            size: None,
            is_inline: in_body,
            in_body,
            holds_files: false,
            inside_message,
        };
        let files = || {
            vec![
                file(1, false, false),
                file(2, true, false),
                file(3, false, false),
                // The files of the message that file 3 is.
                file(4, true, true),
                file(5, false, true),
            ]
        };
        let ids = |files: Vec<flectar_mail_core::models::AttachmentMeta>| {
            files.iter().map(|file| file.id).collect::<Vec<_>>()
        };
        assert_eq!(ids(files_to_carry(files(), true)), [1, 3]);
        assert_eq!(ids(files_to_carry(files(), false)), [1, 2, 3]);
    }

    #[test]
    fn incomplete_drafts_do_not_require_a_recipient() {
        let message = || ComposeMessage {
            draft_id: None,
            account_id: 7,
            sender_email: None,
            to: "",
            cc: "",
            bcc: "",
            subject: "",
            body: "notes",
            body_html: None,
            attachments: &[],
            mode: "new",
            in_reply_to_message_id: None,
            in_reply_to_header: None,
            request_read_receipt: false,
            importance: Importance::Normal,
        };
        let draft = compose_args(message(), false).unwrap();

        assert!(draft.to.is_empty());
        assert_eq!(draft.account_id, 7);
        assert_eq!(draft.body_text, "notes");
        assert_eq!(draft.body_html, None);
        assert!(compose_args(message(), true).is_err());
    }

    #[test]
    fn a_draft_keeps_a_recipient_that_is_no_address_yet() {
        let message = || ComposeMessage {
            draft_id: None,
            account_id: 7,
            sender_email: None,
            to: "ben@example.test, anna",
            cc: "\"Doe, Ja",
            bcc: "",
            subject: "Plan",
            body: "notes",
            body_html: None,
            attachments: &[],
            mode: "new",
            in_reply_to_message_id: None,
            in_reply_to_header: None,
            request_read_receipt: false,
            importance: Importance::Normal,
        };
        let draft = compose_args(message(), false).unwrap();
        assert_eq!(draft.to.len(), 1);
        assert!(draft.cc.is_empty());
        let unfinished = super::unfinished_recipients(&message());
        assert_eq!(unfinished.to, ["anna"]);
        assert_eq!(unfinished.cc, ["\"Doe, Ja"]);
        // The fields show again as they were typed.
        let reopened = crate::compose_controller::reopened_recipients;
        assert_eq!(
            reopened(&draft.to, &unfinished.to),
            "ben@example.test, anna"
        );
        assert_eq!(reopened(&draft.cc, &unfinished.cc), "\"Doe, Ja");
        // It never goes out.
        assert!(compose_args(message(), true).is_err());
    }

    #[test]
    fn a_message_to_an_address_with_a_broken_part_saves_as_a_draft_only() {
        let args = |to: &str, cc: &str, bcc: &str, sends| {
            compose_args(
                ComposeMessage {
                    draft_id: None,
                    account_id: 7,
                    sender_email: None,
                    to,
                    cc,
                    bcc,
                    subject: "Plan",
                    body: "Hi",
                    body_html: None,
                    attachments: &[],
                    mode: "new",
                    in_reply_to_message_id: None,
                    in_reply_to_header: None,
                    request_read_receipt: false,
                    importance: Importance::Normal,
                },
                sends,
            )
        };
        let (whole, broken) = (r#""a b"@x.test"#, r#""a"b"@x.test"#);
        assert!(args(whole, whole, whole, true).is_ok());
        for (to, cc, bcc) in [(broken, "", ""), (whole, broken, ""), (whole, "", broken)] {
            assert_eq!(
                args(to, cc, bcc, true).err().as_deref(),
                Some(r#""a"b"@x.test is not an address a message can go to"#)
            );
            assert!(args(to, cc, bcc, false).is_ok());
        }
    }

    #[test]
    fn compose_uses_selected_account_and_direct_rich_html() {
        let draft = compose_args(
            ComposeMessage {
                draft_id: Some(17),
                account_id: 42,
                sender_email: Some("work@example.com"),
                to: "maya@example.com",
                cc: "",
                bcc: "",
                subject: "Update",
                body: "Hello Maya",
                body_html: Some("<div>Hello <strong>Maya</strong></div>"),
                attachments: &[],
                mode: "reply",
                in_reply_to_message_id: Some(99),
                in_reply_to_header: None,
                request_read_receipt: true,
                importance: Importance::High,
            },
            true,
        )
        .unwrap();

        assert_eq!(draft.account_id, 42);
        assert_eq!(draft.draft_id, Some(17));
        assert_eq!(draft.body_text, "Hello Maya");
        assert_eq!(draft.mode, "reply");
        assert_eq!(draft.in_reply_to_message_id, Some(99));
        assert!(draft.request_read_receipt);
        assert_eq!(draft.importance, Importance::High);
        assert_eq!(
            draft.body_html.as_deref(),
            Some("<div>Hello <strong>Maya</strong></div>")
        );
    }

    #[test]
    fn mailbox_entries_preserve_unicode_hierarchy_and_stable_ids() {
        let folders = vec![
            FolderInfo {
                id: 10,
                account_id: 1,
                parent_id: None,
                display_name: "☺ Projects".into(),
                is_jmap: false,
                path: "&Jjo- Projects".into(),
                delimiter: Some("/".into()),
                role: None,
                selectable: true,
                can_create_children: true,
                can_rename: true,
                can_delete: true,
                mail_rights: Default::default(),
            },
            FolderInfo {
                id: 11,
                account_id: 1,
                parent_id: Some(10),
                display_name: "☺ Projects/2026".into(),
                is_jmap: false,
                path: "&Jjo- Projects/2026".into(),
                delimiter: Some("/".into()),
                role: None,
                selectable: true,
                can_create_children: true,
                can_rename: true,
                can_delete: true,
                mail_rights: Default::default(),
            },
            FolderInfo {
                id: 12,
                account_id: 1,
                parent_id: None,
                display_name: "Archive copy/2026".into(),
                is_jmap: false,
                path: "Archive copy/2026".into(),
                delimiter: Some("/".into()),
                role: None,
                selectable: true,
                can_create_children: true,
                can_rename: true,
                can_delete: true,
                mail_rights: Default::default(),
            },
            FolderInfo {
                id: 13,
                account_id: 1,
                parent_id: None,
                display_name: "Inbox".into(),
                is_jmap: false,
                path: "Inbox".into(),
                delimiter: Some("/".into()),
                role: None,
                selectable: true,
                can_create_children: true,
                can_rename: true,
                can_delete: true,
                mail_rights: Default::default(),
            },
        ];

        let entries = mailbox_entries(&[test_account()], &folders, None);
        let parent = entries.iter().find(|entry| entry.folder_id == 10).unwrap();
        let child = entries.iter().find(|entry| entry.folder_id == 11).unwrap();
        let duplicate_leaf = entries.iter().find(|entry| entry.folder_id == 12).unwrap();
        let custom_inbox = entries.iter().find(|entry| entry.folder_id == 13).unwrap();
        assert_eq!(parent.label, "☺ Projects");
        assert!(parent.has_children);
        assert_eq!(child.label, "2026");
        assert_eq!(child.parent_folder_id, parent.folder_id);
        assert_eq!(child.depth, 1);
        assert_eq!(child.scope, Some(Scope::Folder(11)));
        assert_eq!(duplicate_leaf.scope, Some(Scope::Folder(12)));
        assert_eq!(custom_inbox.scope, Some(Scope::Folder(13)));
        assert_eq!(custom_inbox.count, 0);
    }

    #[test]
    fn recipients_split_on_commas_semicolons_and_newlines() {
        let parsed = super::parse_recipients(
            "Ada <ada@example.com>,\nGrace <grace@example.com>; alan@example.com\n\n",
        )
        .unwrap();
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[0].email, "ada@example.com");
        assert_eq!(parsed[0].name.as_deref(), Some("Ada"));
        assert_eq!(parsed[1].email, "grace@example.com");
        assert_eq!(parsed[2].email, "alan@example.com");
        assert!(parsed[2].name.is_none());
    }

    #[test]
    fn quoted_names_keep_their_separators() {
        let parsed = super::parse_recipients(
            "\"Doe, Jane\" <jane@example.com>; \"Say \\\"hi\\\"; bye\" <x@example.com>, bob@example.com",
        )
        .unwrap();
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[0].name.as_deref(), Some("Doe, Jane"));
        assert_eq!(parsed[0].email, "jane@example.com");
        assert_eq!(parsed[1].name.as_deref(), Some("Say \"hi\"; bye"));
        assert_eq!(parsed[1].email, "x@example.com");
        assert_eq!(parsed[2].email, "bob@example.com");
        assert!(parsed[2].name.is_none());
    }

    #[test]
    fn received_names_with_separators_round_trip_through_the_field() {
        let received = [
            Address {
                name: Some("Boss\"".into()),
                email: "boss@example.com".into(),
            },
            Address {
                name: Some("Doe, Jane".into()),
                email: "jane@example.com".into(),
            },
            Address {
                name: Some("Back\\slash <x>".into()),
                email: "x@example.com".into(),
            },
            Address {
                name: Some("Ann\r\nBcc".into()),
                email: "ann@example.com".into(),
            },
        ];
        let field = received
            .iter()
            .map(crate::compose_controller::format_address)
            .collect::<Vec<_>>()
            .join(", ");
        let parsed = super::parse_recipients(&field).unwrap();
        assert_eq!(
            parsed
                .iter()
                .map(|address| (address.name.as_deref(), address.email.as_str()))
                .collect::<Vec<_>>(),
            vec![
                (Some("Boss\""), "boss@example.com"),
                (Some("Doe, Jane"), "jane@example.com"),
                (Some("Back\\slash <x>"), "x@example.com"),
                (Some("AnnBcc"), "ann@example.com"),
            ],
            "{field}"
        );
    }

    #[test]
    fn recipient_addresses_reject_embedded_control_characters() {
        assert!(super::parse_recipients("ok@example.com").is_ok());
        assert!(super::parse_recipients("a@example.com\rb@example.com").is_err());
    }

    #[test]
    fn mailbox_entries_sort_folders_and_subfolders_by_name() {
        let folder = |id: i64, parent_id: Option<i64>, display_name: &str, path: &str| FolderInfo {
            id,
            account_id: 1,
            parent_id,
            display_name: display_name.into(),
            is_jmap: false,
            path: path.into(),
            delimiter: Some("/".into()),
            role: None,
            selectable: true,
            can_create_children: true,
            can_rename: true,
            can_delete: true,
            mail_rights: Default::default(),
        };
        let folders = vec![
            folder(30, None, "Zeta", "Zeta"),
            folder(23, Some(20), "beta", "Projects/beta"),
            folder(20, None, "Projects", "Projects"),
            folder(24, Some(20), "gamma", "Projects/gamma"),
            folder(22, Some(20), "alpha", "Projects/alpha"),
            folder(21, Some(20), "Alpha", "Projects/Alpha"),
        ];

        let order = mailbox_entries(&[test_account()], &folders, None)
            .into_iter()
            .filter(|entry| entry.folder_id >= 20)
            .map(|entry| entry.folder_id)
            .collect::<Vec<_>>();
        assert_eq!(order, [20, 21, 22, 23, 24, 30]);
    }

    #[test]
    fn gmail_user_labels_are_not_duplicated_as_account_folders() {
        let mut account = test_account();
        account.provider = Provider::Gmail;
        account.auth_kind = AuthKind::Oauth2;
        account.mail_protocol = MailProtocol::Gmail;
        let folders = vec![FolderInfo {
            id: 10,
            account_id: account.id,
            parent_id: None,
            display_name: "Travel".into(),
            is_jmap: false,
            path: "Travel".into(),
            delimiter: Some("/".into()),
            role: None,
            selectable: true,
            can_create_children: true,
            can_rename: true,
            can_delete: true,
            mail_rights: Default::default(),
        }];

        let entries = mailbox_entries(&[account], &folders, None);

        assert!(entries.iter().all(|entry| entry.folder_id != 10));
        assert_eq!(
            entries.iter().filter(|entry| !entry.is_account).count(),
            StandardMailbox::ALL.len()
        );
    }

    #[test]
    fn local_mail_follows_the_accounts_with_only_its_own_folders() {
        let folder = |id, account_id, path: &str, role: Option<&str>| FolderInfo {
            id,
            account_id,
            parent_id: None,
            display_name: path.into(),
            is_jmap: false,
            path: path.into(),
            delimiter: Some("/".into()),
            role: role.map(str::to_owned),
            selectable: true,
            can_create_children: true,
            can_rename: role.is_none(),
            can_delete: role.is_none(),
            mail_rights: Default::default(),
        };
        let folders = vec![
            folder(20, 9, "Trash", Some("trash")),
            folder(21, 9, "Inbox", None),
            folder(10, 1, "Projects", None),
        ];

        let entries = mailbox_entries(&[test_account()], &folders, Some(9));

        let heading = entries
            .iter()
            .position(|entry| entry.account_id == 9)
            .unwrap();
        assert!(entries[..heading].iter().all(|entry| entry.account_id == 1));
        let local = &entries[heading..];
        // The view names the heading; there is no address to show.
        assert!(local[0].is_account && local[0].label.is_empty() && local[0].detail.is_empty());
        assert!(local[0].can_create_children);
        // Only the folders it has: no placeholders for the others.
        let folder_ids = local[1..]
            .iter()
            .map(|entry| entry.folder_id)
            .collect::<Vec<_>>();
        // Its Trash follows the folders it was given.
        assert_eq!(folder_ids, [21, 20]);
        // Thunderbird's local Inbox is an ordinary folder here.
        let inbox = local.iter().find(|entry| entry.folder_id == 21).unwrap();
        assert_eq!(inbox.scope, Some(Scope::Folder(21)));
        assert_eq!(
            validated_startup_scope(Scope::Folder(21), &[], &folders, Some(9), &[]),
            Scope::Folder(21)
        );

        // Without local mail's folders, or local mail, it has no section.
        let entries = mailbox_entries(&[test_account()], &folders[2..], Some(9));
        assert!(entries.iter().all(|entry| entry.account_id == 1));
        let entries = mailbox_entries(&[test_account()], &folders, None);
        assert!(entries.iter().all(|entry| entry.account_id == 1));
        assert_eq!(
            validated_startup_scope(Scope::Folder(21), &[], &folders, None, &[]),
            Scope::UNIFIED_INBOX
        );
    }

    #[test]
    fn every_profile_shows_local_mail() {
        let profile = Some(Arc::<[i64]>::from(vec![2, 7]));
        assert_eq!(
            with_local_mail(profile.clone(), Some(5)).as_deref(),
            Some(&[2, 5, 7][..])
        );
        assert_eq!(
            with_local_mail(profile.clone(), Some(7)).as_deref(),
            Some(&[2, 7][..])
        );
        assert_eq!(with_local_mail(profile, None).as_deref(), Some(&[2, 7][..]));
        assert_eq!(with_local_mail(None, Some(5)), None);
    }

    #[test]
    fn standard_archive_is_the_parent_of_its_complete_folder_tree() {
        let folder = |id, parent_id, name: &str, role: Option<String>, selectable| FolderInfo {
            id,
            account_id: 1,
            parent_id,
            display_name: name.into(),
            is_jmap: false,
            path: name.into(),
            delimiter: Some("/".into()),
            role: role.clone(),
            selectable,
            can_create_children: true,
            can_rename: role.is_none(),
            can_delete: role.is_none(),
            mail_rights: Default::default(),
        };
        let folders = vec![
            folder(10, None, "Archive", Some("archive".into()), true),
            folder(11, Some(10), "Archive/2025", None, false),
            folder(12, Some(11), "Archive/2025/GitHub", None, true),
            folder(13, Some(10), "Archive/2026", None, false),
            folder(14, Some(13), "Archive/2026/GitHub", None, true),
        ];

        let entries = mailbox_entries(&[test_account()], &folders, None);
        let projected = entries
            .iter()
            .filter(|entry| !entry.is_account)
            .map(|entry| {
                (
                    entry.folder_id,
                    entry.parent_folder_id,
                    entry.depth,
                    entry.label.as_str(),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            projected,
            vec![
                (-1, -1, 0, "Inbox"),
                (-1, -1, 0, "Starred"),
                (-1, -1, 0, "Sent"),
                (10, -1, 0, "Archive"),
                (11, 10, 1, "2025"),
                (12, 11, 2, "GitHub"),
                (13, 10, 1, "2026"),
                (14, 13, 2, "GitHub"),
                (-1, -1, 0, "Spam"),
                (-1, -1, 0, "Trash"),
                (-1, -1, 0, "Drafts"),
            ]
        );

        let archive = entries.iter().find(|entry| entry.folder_id == 10).unwrap();
        let year = entries.iter().find(|entry| entry.folder_id == 11).unwrap();
        assert!(archive.is_standard);
        assert!(archive.has_children);
        assert!(archive.can_create_children);
        assert!(!archive.can_rename);
        assert!(!archive.can_delete);
        assert!(!year.is_selectable);
        assert!(year.has_children);
        assert!(year.can_create_children);
    }

    #[test]
    fn category_and_label_scopes_keep_their_core_filters() {
        let labels = vec![
            Label {
                id: 31,
                name: "Projects".into(),
                color: "#16a765".into(),
                keyword: "Projects".into(),
                position: 0,
                owner_account_id: None,
                is_auto: false,
                list_visibility: Default::default(),
            },
            Label {
                id: 32,
                name: "Newsletters".into(),
                color: "#a479e2".into(),
                keyword: "newsletters".into(),
                position: 1,
                owner_account_id: None,
                is_auto: true,
                list_visibility: Default::default(),
            },
        ];

        let label = |kind, id| Scope::Label { kind, id };
        let important = resolve_scope(Scope::Important, &[], &labels);
        assert_eq!(important.view, View::Inbox);
        assert_eq!(important.split_id, Some(-1));

        let manual = resolve_scope(label(LabelKind::Global, 31), &[], &labels);
        assert_eq!(manual.view, View::All);
        assert_eq!(manual.label_id, Some(31));
        assert_eq!(manual.account_id, None);
        assert_eq!(manual.title, "Projects");

        let automatic = resolve_scope(label(LabelKind::Category, 32), &[], &labels);
        assert_eq!(automatic.view, View::Inbox);
        assert_eq!(automatic.label_id, Some(32));
        assert_eq!(automatic.title, "Newsletters");
        // Saved selections follow a label into its current sidebar section.
        assert_eq!(
            validated_startup_scope(label(LabelKind::Global, 32), &[], &[], None, &labels),
            label(LabelKind::Category, 32)
        );
        assert_eq!(
            validated_startup_scope(label(LabelKind::Category, 31), &[], &[], None, &labels),
            label(LabelKind::Global, 31)
        );
        assert_eq!(
            validated_startup_scope(label(LabelKind::Global, 999), &[], &[], None, &labels),
            Scope::UNIFIED_INBOX
        );

        let account_label = Label {
            id: 33,
            name: "Travel".into(),
            color: "#2563eb".into(),
            keyword: "Travel".into(),
            position: 0,
            owner_account_id: Some(7),
            is_auto: false,
            list_visibility: Default::default(),
        };
        let account_scope = resolve_scope(
            label(LabelKind::Account, 33),
            &[],
            std::slice::from_ref(&account_label),
        );
        assert_eq!(account_scope.account_id, Some(7));
        assert_eq!(account_scope.label_id, Some(33));
        assert_eq!(
            validated_startup_scope(
                label(LabelKind::Global, 33),
                &[],
                &[],
                None,
                &[account_label]
            ),
            label(LabelKind::Account, 33)
        );
    }
}

#[cfg(test)]
mod search_pagination_adapter_tests {
    use super::*;
    use flectar_mail_core::accounts::credentials::DevelopmentFileCredentialStore;

    /// A source with one account whose inbox has threads 1 to 27, each one
    /// message from that time, all matching "needle".
    async fn source_with_27_threads(dir: &std::path::Path) -> CoreMailSource {
        let source = CoreMailSource::start(
            Paths::for_tests(dir),
            Arc::new(DevelopmentFileCredentialStore::new(
                dir.join("credentials.json"),
            )),
            Arc::new(flectar_mail_core::oauth::redirect::LoopbackRedirectBroker::default()),
        )
        .await
        .unwrap();
        source
            .core
            .db
            .write(|conn| {
                conn.execute(
                    "INSERT INTO accounts (id,email,provider,auth_kind,username,incoming_host,incoming_port,smtp_host,smtp_port,created_at,mail_protocol,settings_json)
                     VALUES (1,'fixture@example.test','generic','password','fixture','imap.example.test',993,'smtp.example.test',465,0,'imap','{\"connection\":{\"incomingSecurity\":\"tls\",\"smtpSecurity\":\"tls\"}}')",
                    [],
                )?;
                conn.execute(
                    "INSERT INTO folders (id,account_id,path,role) VALUES (1,1,'INBOX','inbox')",
                    [],
                )?;
                for id in 1..=27_i64 {
                    conn.execute(
                        "INSERT INTO threads (id,account_id,subject_norm,last_message_at,message_count)
                         VALUES (?1,1,'needle paging',?1,1)",
                        [id],
                    )?;
                    conn.execute(
                        "INSERT INTO messages (id,account_id,thread_id,folder_id,uid,subject,from_addr,date,is_read,body_state)
                         VALUES (?1,1,?1,1,?1,'Needle paging','sender@example.test',?1,1,'cached')",
                        [id],
                    )?;
                    flectar_mail_core::db::repo::search::index_message(conn, id)?;
                }
                Ok(())
            })
            .await
            .unwrap();
        source
    }

    /// A search for what is in Trash is about that, as the list of Trash is:
    /// its number, what opens below it and what Delete takes.
    #[tokio::test]
    async fn a_search_in_trash_is_about_the_mail_in_trash() {
        let dir = tempfile::tempdir().unwrap();
        let source = source_with_27_threads(dir.path()).await;
        source
            .core
            .db
            .write(|conn| {
                conn.execute_batch(
                    "INSERT INTO folders (id, account_id, path, role)
                     VALUES (2, 1, 'Trash', 'trash'), (3, 1, 'Spam', 'spam');
                     UPDATE messages SET thread_id = 27 WHERE id BETWEEN 22 AND 26;
                     UPDATE messages SET folder_id = 2 WHERE id IN (25, 26);
                     UPDATE messages SET folder_id = 3 WHERE id = 24;
                     UPDATE threads SET message_count = 6 WHERE id = 27;
                     DELETE FROM threads WHERE id BETWEEN 22 AND 26;",
                )?;
                Ok(())
            })
            .await
            .unwrap();
        for (query, opens, for_good) in [
            ("needle", vec![22, 23, 27], false),
            ("in:trash needle", vec![25, 26], true),
            ("in:spam needle", vec![24], false),
            ("in:anywhere needle", vec![22, 23, 27], false),
            ("(in:trash needle) OR (in:spam needle)", vec![22, 23, 27], false),
        ] {
            let page = source.load_page(Scope::UNIFIED_INBOX, query, None, 50, false);
            let rows = page.await.unwrap().messages;
            let row = rows.into_iter().find(|row| row.id == 27);
            let mut row = row.unwrap_or_else(|| panic!("{query} finds it"));
            assert_eq!(row.message_count, opens.len() as i64, "{query}");
            assert_eq!(row.deletes_for_good(), for_good, "{query}");
            // One message opens nothing in the list, but is read alike.
            row.message_count = 2;
            let opened = OpenedRow::of(&row).unwrap();
            let opened = source.read_opened(&opened).await.unwrap();
            let messages = opened.iter().map(|row| -1 - row.id).collect::<Vec<_>>();
            assert_eq!(messages, opens, "{query}");
        }
    }

    #[tokio::test]
    async fn search_and_inbox_pages_keep_their_own_cursors() {
        let dir = tempfile::tempdir().unwrap();
        let source = source_with_27_threads(dir.path()).await;

        for query in ["needle", ""] {
            let first = source
                .load_page(Scope::UNIFIED_INBOX, query, None, 25, false)
                .await
                .unwrap();
            assert_eq!(first.messages.len(), 25);
            let cursor = first.next_cursor.expect("more mail remains");
            assert_eq!(matches!(cursor, MailCursor::Search(_)), !query.is_empty());
            let second = source
                .load_page(Scope::UNIFIED_INBOX, query, Some(cursor), 25, false)
                .await
                .unwrap();
            assert_eq!(second.messages.len(), 2);
            assert!(second.next_cursor.is_none());
            let ids = first
                .messages
                .into_iter()
                .chain(second.messages)
                .map(|message| message.id)
                .collect::<Vec<_>>();
            assert_eq!(ids, (1..=27).rev().collect::<Vec<_>>());
        }
    }

    /// A message kept open keeps its own HTML when the conversation loads
    /// again for another message, whose body is the only one that comes.
    #[tokio::test]
    async fn a_message_kept_open_keeps_its_formatting() {
        let dir = tempfile::tempdir().unwrap();
        let source = source_with_27_threads(dir.path()).await;
        source
            .core
            .db
            .write(|conn| {
                conn.execute_batch(
                    "INSERT INTO messages (id,account_id,thread_id,folder_id,uid,subject,from_addr,date,is_read,body_state)
                     VALUES (28,1,27,1,28,'Needle paging','sender@example.test',28,1,'cached');
                     UPDATE threads SET last_message_at = 28, message_count = 2 WHERE id = 27;
                     INSERT INTO message_bodies (message_id,html_body)
                     VALUES (27,'<h1>First</h1>'), (28,'<h1>Second</h1>');",
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let page = source
            .load_page(Scope::UNIFIED_INBOX, "", None, 1, false)
            .await
            .unwrap();
        let row = &page.messages[0];
        let mut kept = crate::kept_messages::KeptMessages::default();
        kept.open.open(27, true);
        let mut first = source.load_conversation(row, Some(27)).await.unwrap();
        let line = flectar_mail_core::reply_to_line::ReplyToLine {
            addresses: vec![Address {
                name: None,
                email: "desk@example.test".into(),
            }],
            warning: false,
        };
        let list = Some("users@lists.example".to_owned());
        let open = first
            .messages
            .iter_mut()
            .find(|message| message.id == 27)
            .unwrap();
        open.reply_to_line = Some(line.clone());
        open.reply_list = list.clone();
        kept.open.open(28, true);
        let mut second = source.load_conversation(row, Some(28)).await.unwrap();
        crate::kept_messages::keep_bodies(&kept, &first.messages, &mut second.messages);
        assert_eq!(
            second
                .messages
                .iter()
                .map(|message| (message.id, message.html.is_some(), message.html_part))
                .collect::<Vec<_>>(),
            [(27, true, true), (28, true, true)]
        );
        let kept = second.messages.iter().find(|message| message.id == 27);
        assert_eq!(kept.unwrap().reply_to_line, Some(line));
        assert_eq!(kept.unwrap().reply_list, list);
    }

    /// Drafts is the folder with that role, whatever it is called. A folder or
    /// a label that only has the name holds a draft that Move to can put back,
    /// and other mail that is no draft.
    #[tokio::test]
    async fn drafts_goes_by_its_role_and_not_by_its_name() {
        let dir = tempfile::tempdir().unwrap();
        let source = source_with_27_threads(dir.path()).await;
        source
            .core
            .db
            .write(|conn| {
                conn.execute_batch(
                    "INSERT INTO folders (id,account_id,path,role)
                     VALUES (2,1,'Unfinished','drafts'), (3,1,'Drafts',NULL);
                     INSERT INTO labels (id,name,color,keyword,position,is_auto)
                     VALUES (900,'Drafts','#6b7280','OwnDrafts',0,0);
                     UPDATE messages SET is_draft = 1 WHERE id IN (1, 2);
                     UPDATE messages SET folder_id = 2 WHERE id = 1;
                     UPDATE messages SET folder_id = 3 WHERE id IN (2, 3);
                     UPDATE message_folders SET folder_id = 2 WHERE message_id = 1;
                     UPDATE message_folders SET folder_id = 3 WHERE message_id IN (2, 3);
                     INSERT INTO message_labels (message_id,label_id) VALUES (2,900), (3,900);",
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let label = Scope::Label {
            kind: LabelKind::of(false, None),
            id: 900,
        };
        for grouping in [MailGrouping::Messages, MailGrouping::Conversations] {
            source.set_grouping(grouping);
            // Each row's id, whether it is in Drafts, and whether it is
            // listed as a draft.
            let rows = async |scope| {
                let page = source.load_page(scope, "", None, 25, false).await.unwrap();
                page.messages
                    .iter()
                    .map(|row| (row.id, row.in_drafts, row.label == "DRAFT"))
                    .collect::<Vec<_>>()
            };
            assert_eq!(rows(Scope::Folder(2)).await, [(1, true, true)]);
            assert_eq!(
                rows(Scope::Unified(StandardMailbox::Drafts)).await,
                [(1, true, true)]
            );
            // A conversation is listed for its mail there, not for a draft.
            let draft = grouping == MailGrouping::Messages;
            let named = [(3, false, false), (2, false, draft)];
            assert_eq!(rows(Scope::Folder(3)).await, named);
            assert_eq!(rows(label).await, named);
        }
    }

    #[tokio::test]
    async fn a_refresh_looks_for_the_open_conversation_past_its_rows() {
        let dir = tempfile::tempdir().unwrap();
        let source = source_with_27_threads(dir.path()).await;
        let inbox = Scope::UNIFIED_INBOX;
        let refresh = |query: &'static str, limit: i64, open: Option<i32>| {
            let source = source.clone();
            async move {
                source
                    .refresh_page(inbox, query, None, limit, open)
                    .await
                    .unwrap()
            }
        };

        // Ten rows, 27 down to 18: a conversation among them needs no look.
        let page = refresh("", 10, Some(20)).await;
        assert_eq!(page.messages.len(), 10);
        assert!(page.open_row.is_none());
        // One further down is still in the list, as the row says.
        let found = refresh("", 10, Some(5)).await.open_row.expect("looked");
        assert_eq!(found.id, 5);
        assert_eq!(found.row.map(|row| row.id), Some(5));
        // One that is gone, or in another folder by now, is not.
        let found = refresh("", 10, Some(404)).await.open_row.expect("looked");
        assert_eq!((found.id, found.row.is_none()), (404, true));
        source
            .core
            .db
            .write(|conn| {
                conn.execute(
                    "INSERT INTO folders (id,account_id,path,role) VALUES (2,1,'Archive','archive')",
                    [],
                )?;
                conn.execute("UPDATE messages SET folder_id = 2 WHERE id = 5", [])?;
                Ok(())
            })
            .await
            .unwrap();
        let found = refresh("", 10, Some(5)).await.open_row.expect("looked");
        assert_eq!((found.id, found.row.is_none()), (5, true));
        // A list read to its end leaves nothing to look past, and a reader
        // that shows nothing does not ask.
        let page = refresh("", 50, Some(404)).await;
        assert!(page.next_cursor.is_none() && page.open_row.is_none());
        assert!(refresh("", 10, None).await.open_row.is_none());
        assert!(refresh("needle", 10, None).await.open_row.is_none());

        // A search looks among what it finds, which is mail of any folder,
        // for as long as it finds the conversation.
        let page = refresh("needle", 10, Some(20)).await;
        assert!(page.next_cursor.is_some() && page.open_row.is_none());
        let found = refresh("needle", 10, Some(5))
            .await
            .open_row
            .expect("looked");
        assert_eq!(found.row.map(|row| row.id), Some(5));
        let found = refresh("needle", 10, Some(404))
            .await
            .open_row
            .expect("looked");
        assert_eq!((found.id, found.row.is_none()), (404, true));
        source
            .core
            .db
            .write(|conn| {
                conn.execute("UPDATE messages SET subject = 'Other' WHERE id = 4", [])?;
                flectar_mail_core::db::repo::search::index_message(conn, 4)?;
                Ok(())
            })
            .await
            .unwrap();
        let found = refresh("needle", 10, Some(4))
            .await
            .open_row
            .expect("looked");
        assert_eq!((found.id, found.row.is_none()), (4, true));

        // A list of single messages looks for a message's row.
        assert!(source.set_grouping(MailGrouping::Messages));
        let found = refresh("", 10, Some(4)).await.open_row.expect("looked");
        assert_eq!(found.row.map(|row| row.id), Some(4));
        let found = refresh("needle", 10, Some(5))
            .await
            .open_row
            .expect("looked");
        assert_eq!(found.row.map(|row| row.id), Some(5));
        let found = refresh("needle", 10, Some(4))
            .await
            .open_row
            .expect("looked");
        assert_eq!((found.id, found.row.is_none()), (4, true));

        // A search for unread mail also finds what it listed until that was
        // read, whether or not more rows follow.
        source
            .core
            .db
            .write(|conn| {
                conn.execute("UPDATE messages SET is_read = id IN (6, 7)", [])?;
                Ok(())
            })
            .await
            .unwrap();
        for grouping in [MailGrouping::Conversations, MailGrouping::Messages] {
            source.set_grouping(grouping);
            for limit in [10, 50] {
                let look = async |query, id| {
                    let page = refresh(query, limit, Some(id)).await;
                    let found = page.open_row.expect("looked");
                    (found.row.map(|row| row.id), found.read_since)
                };
                assert_eq!(look("is:unread", 6).await, (Some(6), true));
                assert_eq!(look("needle is:unread", 7).await, (Some(7), true));
                assert_eq!(look("needle is:unread", 4).await, (None, false));
                assert_eq!(look("is:unread", 404).await, (None, false));
            }
            let page = refresh("is:unread", 10, Some(5)).await;
            assert!(!page.open_row.expect("looked").read_since);
        }
    }

    #[tokio::test]
    async fn a_list_turned_around_pages_oldest_first_and_keeps_that() {
        let dir = tempfile::tempdir().unwrap();
        let source = source_with_27_threads(dir.path()).await;
        let inbox = Scope::UNIFIED_INBOX;
        assert_eq!(source.order(inbox), ListOrder::NewestFirst);
        let row_ids = |page: MailPage| page.messages.iter().map(|row| row.id).collect::<Vec<_>>();
        // A list can open at any row, in either order.
        let from_20 = source.load_page_from_row(inbox, 20, 3).await.unwrap();
        assert!(from_20.start.is_some());
        assert_eq!(row_ids(from_20), [20, 19, 18]);

        let revision = source.account_revision();
        assert!(source.set_order(inbox, ListOrder::OldestFirst));
        assert_ne!(
            source.account_revision(),
            revision,
            "pages loaded newest first are out of date"
        );
        assert!(!source.set_order(inbox, ListOrder::OldestFirst));
        let first = source.load_page(inbox, "", None, 25, false).await.unwrap();
        assert_eq!(first.order, ListOrder::OldestFirst);
        let second = source
            .load_page(inbox, "", first.next_cursor, 25, false)
            .await
            .unwrap();
        assert!(second.next_cursor.is_none());
        let ids = first
            .messages
            .into_iter()
            .chain(second.messages)
            .map(|message| message.id)
            .collect::<Vec<_>>();
        assert_eq!(ids, (1..=27).collect::<Vec<_>>());

        let from_20 = source.load_page_from_row(inbox, 20, 3).await.unwrap();
        assert_eq!(row_ids(from_20.clone()), [20, 21, 22]);
        // The rows before come nearest last, as the list shows them.
        let first = cursor_of(&from_20.messages[0]);
        let earlier = source.load_earlier(inbox, first, 3).await.unwrap();
        assert!(earlier.next_cursor.is_some());
        assert_eq!(row_ids(earlier), [17, 18, 19]);
        let first = cursor_of(
            &source
                .load_page_from_row(inbox, 2, 1)
                .await
                .unwrap()
                .messages[0],
        );
        let earliest = source.load_earlier(inbox, first, 3).await.unwrap();
        assert!(
            earliest.next_cursor.is_none(),
            "the list's start is reached"
        );
        assert_eq!(row_ids(earliest), [1]);
        // A row that is gone gives the list's start.
        let gone = source.load_page_from_row(inbox, 404, 3).await.unwrap();
        assert!(gone.start.is_none());
        assert_eq!(row_ids(gone), [1, 2, 3]);

        // Search results span folders, so they stay newest first.
        let search = source
            .load_page(inbox, "needle", None, 25, false)
            .await
            .unwrap();
        assert_eq!(search.order, ListOrder::NewestFirst);
        assert_eq!(search.messages[0].id, 27);
        // Every other list keeps its own order.
        assert_eq!(
            source.order(Scope::Unified(StandardMailbox::Sent)),
            ListOrder::NewestFirst
        );

        // The next session starts with the saved orders.
        source
            .save_order(inbox, ListOrder::OldestFirst)
            .await
            .unwrap();
        let saved = source.core.oldest_first_lists().await.unwrap();
        assert_eq!(saved, [inbox.to_string()]);
        assert_eq!(
            oldest_first_scopes(saved),
            std::collections::HashSet::from([inbox])
        );
        // A folder that is gone can't keep an order.
        assert!(
            source
                .save_order(Scope::Folder(404), ListOrder::OldestFirst)
                .await
                .is_err()
        );
        source.set_order(inbox, ListOrder::NewestFirst);
        source
            .save_order(inbox, ListOrder::NewestFirst)
            .await
            .unwrap();
        assert!(source.core.oldest_first_lists().await.unwrap().is_empty());
    }

    /// Opening Archive, Trash or Spam checks what this device leaves out of
    /// its sync, from an account's own row and from that of all accounts, as
    /// opening a folder does. A profile's row leaves other accounts alone.
    #[tokio::test]
    async fn opening_a_mailbox_checks_its_folders_that_do_not_sync() {
        let dir = tempfile::tempdir().unwrap();
        let source = source_with_27_threads(dir.path()).await;
        source
            .core
            .db
            .write(|conn| {
                conn.execute_batch(
                    "INSERT INTO accounts (id, email, provider, auth_kind, username, incoming_host,
                       incoming_port, smtp_host, smtp_port, created_at, mail_protocol, settings_json)
                     SELECT 2, 'two@example.test', provider, auth_kind, 'two', incoming_host,
                       incoming_port, smtp_host, smtp_port, created_at, 'imap', settings_json
                     FROM accounts WHERE id = 1;
                     UPDATE accounts SET mail_protocol = 'imap', settings_json = json_set(
                       settings_json, '$.unsyncedFolders',
                       json('[\"Archive\", \"Junk\", \"Trash\", \"Lists\"]'));
                     INSERT INTO folders (id, account_id, path, role) VALUES
                       (101, 1, 'Archive', 'archive'), (102, 1, 'Junk', 'spam'),
                       (103, 1, 'Trash', 'trash'), (104, 1, 'Lists', NULL),
                       (105, 1, 'Projects', NULL), (201, 2, 'Archive', 'archive');",
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let of = |account_id, mailbox| Scope::Account {
            account_id,
            mailbox,
        };
        for (scope, expected) in [
            (of(1, StandardMailbox::Archive), vec![101]),
            (of(1, StandardMailbox::Spam), vec![102]),
            (of(1, StandardMailbox::Trash), vec![103]),
            (of(2, StandardMailbox::Archive), vec![201]),
            (Scope::Unified(StandardMailbox::Archive), vec![101, 201]),
            (Scope::Unified(StandardMailbox::Trash), vec![103]),
            (Scope::Folder(104), vec![104]),
            // These sync, or are no folder.
            (Scope::Folder(105), vec![]),
            (Scope::UNIFIED_INBOX, vec![]),
            (Scope::Unified(StandardMailbox::Starred), vec![]),
        ] {
            assert_eq!(
                source.check_opened(scope, true).await.unwrap(),
                expected,
                "{scope}"
            );
        }
        source.set_profile_accounts(Some(vec![2]));
        let archive = Scope::Unified(StandardMailbox::Archive);
        assert_eq!(source.check_opened(archive, true).await.unwrap(), [201]);
        for hidden in [of(1, StandardMailbox::Archive), Scope::Folder(104)] {
            assert_eq!(source.check_opened(hidden, true).await.unwrap(), [0; 0]);
        }
    }

    #[tokio::test]
    async fn lists_keep_their_columns_and_read_details_only_for_those_that_show_them() {
        let dir = tempfile::tempdir().unwrap();
        let source = source_with_27_threads(dir.path()).await;
        source
            .core
            .db
            .write(|conn| {
                Ok(conn.execute(
                    "UPDATE messages SET size = 3000,
                       to_json = '[{\"name\":\"Ada Moss\",\"email\":\"ada@example.test\"}]'
                     WHERE id = 27",
                    [],
                )?)
            })
            .await
            .unwrap();
        let (inbox, folder) = (Scope::UNIFIED_INBOX, Scope::Folder(1));
        let revision = source.account_revision();
        let details = async |scope: Scope, query: &str| {
            let page = source.load_page(scope, query, None, 3, false).await;
            page.unwrap().messages.remove(0).details
        };

        // Columns every row has the values of cost a page nothing.
        assert!(!source.set_columns(inbox, Columns::parse("sender,subject,date")));
        assert_eq!(source.account_revision(), revision);
        assert_eq!(details(inbox, "").await, None);

        assert!(source.set_columns(inbox, Columns::parse("subject,recipient,size,folder")));
        assert_ne!(
            source.account_revision(),
            revision,
            "the loaded rows have no details"
        );
        let shown = RowDetails {
            recipients: "Ada Moss".into(),
            size: Some(3000),
            folder: "Inbox".into(),
            standard_folder: true,
        };
        assert_eq!(details(inbox, "").await, Some(shown.clone()));
        assert_eq!(details(inbox, "needle").await, Some(shown.clone()));
        assert_eq!(
            details(folder, "").await,
            None,
            "each list has columns of its own"
        );

        // The next session starts with the saved columns.
        source.save_columns(inbox).await.unwrap();
        let saved = saved_columns(source.core.list_columns().await.unwrap());
        assert_eq!(saved.own[&inbox], source.columns(inbox));
        assert_eq!(saved.rest, Columns::default());
        assert!(
            source.save_columns(Scope::Folder(404)).await.is_err(),
            "a folder that is gone can't keep any"
        );

        source.set_columns(folder, Columns::parse("subject,date"));
        source.show_columns_everywhere(inbox);
        source.save_columns_everywhere(inbox).await.unwrap();
        assert_eq!(details(folder, "").await, Some(shown));
        let saved = saved_columns(source.core.list_columns().await.unwrap());
        assert!(saved.own.is_empty());
        assert_eq!(saved.rest, source.columns(folder));
    }

    /// A folder that goes takes its table along, and with the last one the
    /// width that was made for it.
    #[tokio::test]
    async fn the_next_start_gives_the_lists_width_back_without_a_table() {
        let dir = tempfile::tempdir().unwrap();
        let source = source_with_27_threads(dir.path()).await;
        let projects = Scope::Folder(9);
        source
            .core
            .db
            .write(|conn| {
                Ok(conn.execute(
                    "INSERT INTO folders (id, account_id, path) VALUES (9, 1, 'Projects')",
                    [],
                )?)
            })
            .await
            .unwrap();
        source.set_columns(projects, Columns::parse("sender,subject"));
        source.save_columns(projects).await.unwrap();
        source
            .set_workspace_list_pane_width(720, Some(420))
            .await
            .unwrap();
        drop(source);

        let start = async || {
            let started = crate::startup::load_startup_snapshot(
                Paths::for_tests(dir.path()),
                Arc::new(DevelopmentFileCredentialStore::new(
                    dir.path().join("credentials.json"),
                )),
                Arc::new(flectar_mail_core::oauth::redirect::LoopbackRedirectBroker::default()),
                Scope::UNIFIED_INBOX,
                &crate::startup_metrics::StartupMetrics::from_environment(),
            )
            .await
            .unwrap();
            let widths = |settings: &Settings| {
                (
                    settings.workspace_list_pane_width,
                    settings.list_pane_width_before_table,
                )
            };
            let shown = widths(started.settings.as_ref().unwrap());
            let saved = widths(&started.core.load_settings().await.unwrap());
            assert_eq!(shown, saved);
            (started.core, shown)
        };
        let (source, widths) = start().await;
        assert_eq!(widths, (720, Some(420)), "the folder is a table");
        source
            .core
            .db
            .write(|conn| Ok(conn.execute("DELETE FROM folders WHERE id = 9", [])?))
            .await
            .unwrap();
        drop(source);
        assert_eq!(start().await.1, (420, None));
    }

    /// A row names the folder and the people of the mail that its list or
    /// search found, not of whatever came last in the conversation.
    #[tokio::test]
    async fn details_are_of_the_mail_a_list_or_search_is_of() {
        let dir = tempfile::tempdir().unwrap();
        let source = source_with_27_threads(dir.path()).await;
        source
            .core
            .db
            .write(|conn| {
                // 27 is answered in the inbox and 26 in the archive's folder
                // for a month. 25 has a draft.
                conn.execute_batch(
                    r#"UPDATE accounts SET settings_json = json_set(settings_json, '$.archivedByDate', json('true'));
                       INSERT INTO folders (id, account_id, parent_id, path, delimiter, role)
                       VALUES (2, 1, NULL, 'Sent', '/', 'sent'),
                              (3, 1, NULL, 'Drafts', '/', 'drafts'),
                              (4, 1, NULL, 'Archive', '/', 'archive'),
                              (5, 1, 4, 'Archive/2025', '/', NULL),
                              (6, 1, 5, 'Archive/2025/2025-03', '/', NULL);
                       UPDATE messages SET size = 5000,
                              to_json = '[{"name":"Me","email":"me@example.test"}]';
                       UPDATE messages SET folder_id = 6 WHERE id = 26;
                       INSERT INTO messages (id, account_id, thread_id, folder_id, uid, subject,
                                             from_addr, to_json, date, is_read, is_draft, size, body_state)
                       VALUES (127, 1, 27, 2, 1, 'Needle paging', 'me@example.test',
                               '[{"name":"Ben","email":"ben@example.test"}]', 40, 1, 0, 300, 'cached'),
                              (126, 1, 26, 2, 2, 'Needle paging', 'me@example.test',
                               '[{"name":"Ben","email":"ben@example.test"}]', 41, 1, 0, 300, 'cached'),
                              (125, 1, 25, 3, 1, 'Needle paging', 'me@example.test',
                               '[{"name":"Ben","email":"ben@example.test"}]', 5, 1, 1, 70, 'cached');"#,
                )?;
                for id in 125..=127 {
                    flectar_mail_core::db::repo::search::index_message(conn, id)?;
                }
                Ok(())
            })
            .await
            .unwrap();
        source.set_columns(
            Scope::UNIFIED_INBOX,
            Columns::parse("subject,recipient,size,folder"),
        );
        source.show_columns_everywhere(Scope::UNIFIED_INBOX);
        let row = async |mailbox, query: &str, id: i32| {
            let scope = Scope::Unified(mailbox);
            let page = source.load_page(scope, query, None, 50, false).await;
            let rows = page.unwrap().messages;
            let row = rows.into_iter().find(|row| row.id == id);
            let details = row.expect("the row").details.expect("its details");
            (details.folder, details.recipients, details.size)
        };
        let shown = |folder: &str, recipients: &str, size| {
            (folder.to_owned(), recipients.to_owned(), Some(size))
        };
        use StandardMailbox::{Archive, Inbox, Sent, Trash};

        assert_eq!(row(Inbox, "", 27).await, shown("Inbox", "Me", 5300));
        assert_eq!(row(Sent, "", 27).await, shown("Sent", "Ben", 5300));
        // A search is of every folder, wherever it was started.
        for mailbox in [Inbox, Sent] {
            let found = row(mailbox, "needle", 27).await;
            assert_eq!(found, shown("Sent", "Ben", 5300));
        }
        assert_eq!(row(Archive, "", 26).await, shown("2025-03", "Me", 5300));
        // One of Drafts finds the draft, though it isn't the latest here.
        for (mailbox, query) in [(Inbox, "in:drafts"), (Trash, "in:drafts needle")] {
            let draft = row(mailbox, query, 25).await;
            assert_eq!(draft, shown("Drafts", "Ben", 70), "{mailbox:?}");
        }
    }

    #[tokio::test]
    async fn profile_accounts_limit_pages_search_counts_and_scopes() {
        let dir = tempfile::tempdir().unwrap();
        let source = CoreMailSource::start(
            Paths::for_tests(dir.path()),
            Arc::new(DevelopmentFileCredentialStore::new(
                dir.path().join("credentials.json"),
            )),
            Arc::new(flectar_mail_core::oauth::redirect::LoopbackRedirectBroker::default()),
        )
        .await
        .unwrap();
        // Account 1 has threads 1-3 and account 2 threads 11-12, all unread
        // in their inboxes and matching "needle".
        source
            .core
            .db
            .write(|conn| {
                for account in [1_i64, 2] {
                    conn.execute(
                        "INSERT INTO accounts (id,email,provider,auth_kind,username,incoming_host,incoming_port,smtp_host,smtp_port,created_at,mail_protocol,settings_json)
                         VALUES (?1,'fixture'||?1||'@example.test','generic','password','fixture','imap.example.test',993,'smtp.example.test',465,0,'imap','{\"connection\":{\"incomingSecurity\":\"tls\",\"smtpSecurity\":\"tls\"}}')",
                        [account],
                    )?;
                    conn.execute(
                        "INSERT INTO folders (id,account_id,path,role) VALUES (?1,?1,'INBOX','inbox')",
                        [account],
                    )?;
                }
                for (account, id) in [(1_i64, 1_i64), (1, 2), (1, 3), (2, 11), (2, 12)] {
                    conn.execute(
                        "INSERT INTO threads (id,account_id,subject_norm,last_message_at,message_count,unread_count)
                         VALUES (?2,?1,'needle',?2,1,1)",
                        [account, id],
                    )?;
                    conn.execute(
                        "INSERT INTO messages (id,account_id,thread_id,folder_id,uid,subject,from_addr,date,is_read,body_state)
                         VALUES (?2,?1,?2,?1,?2,'Needle','sender@example.test',?2,0,'cached')",
                        [account, id],
                    )?;
                    flectar_mail_core::db::repo::search::index_message(conn, id)?;
                }
                Ok(())
            })
            .await
            .unwrap();
        let listed = |page: &MailPage| {
            page.messages
                .iter()
                .map(|message| message.id)
                .collect::<Vec<_>>()
        };
        let shown_accounts = |mailboxes: &[MailboxEntry]| {
            let mut accounts = mailboxes
                .iter()
                .map(|mailbox| mailbox.account_id)
                .collect::<Vec<_>>();
            accounts.dedup();
            accounts
        };

        let all = source
            .load_page(Scope::UNIFIED_INBOX, "", None, 25, false)
            .await
            .unwrap();
        assert_eq!(listed(&all), vec![12, 11, 3, 2, 1]);
        assert_eq!(
            source
                .load_mail_metadata(Scope::UNIFIED_INBOX)
                .await
                .unwrap()
                .inbox_count,
            5
        );

        let revision = source.account_revision();
        assert!(source.set_profile_accounts(Some(vec![2])));
        assert!(!source.set_profile_accounts(Some(vec![2, 2])));
        assert_ne!(
            source.account_revision(),
            revision,
            "older pages are retired"
        );

        let inbox = source
            .load_page(Scope::UNIFIED_INBOX, "", None, 25, false)
            .await
            .unwrap();
        assert_eq!(listed(&inbox), vec![12, 11]);
        assert_eq!(shown_accounts(&inbox.mailboxes), vec![2]);
        assert_eq!(inbox.account_count, 2, "startup still sees every account");
        let search = source
            .load_page(Scope::UNIFIED_INBOX, "needle", None, 25, false)
            .await
            .unwrap();
        assert_eq!(listed(&search), vec![12, 11]);
        // An account the profile leaves out shows the profile's inbox.
        let hidden = source
            .load_page(
                Scope::Account {
                    account_id: 1,
                    mailbox: StandardMailbox::Inbox,
                },
                "",
                None,
                25,
                false,
            )
            .await
            .unwrap();
        assert_eq!(listed(&hidden), vec![12, 11]);
        let metadata = source
            .load_mail_metadata(Scope::UNIFIED_INBOX)
            .await
            .unwrap();
        assert_eq!(metadata.inbox_count, 2);
        assert_eq!(shown_accounts(&metadata.mailboxes), vec![2]);

        // Startup opens a saved mailbox of a hidden account at the shown
        // account's inbox, but still reports every account.
        let (accounts, scope, page) = source
            .load_startup_page(
                Scope::Account {
                    account_id: 1,
                    mailbox: StandardMailbox::Inbox,
                },
                25,
            )
            .await
            .unwrap();
        assert_eq!(accounts.len(), 2);
        assert_eq!(
            scope,
            Scope::Account {
                account_id: 2,
                mailbox: StandardMailbox::Inbox,
            }
        );
        assert_eq!(listed(&page.unwrap()), vec![12, 11]);

        assert!(source.set_profile_accounts(None));
        let all = source
            .load_page(Scope::UNIFIED_INBOX, "needle", None, 25, false)
            .await
            .unwrap();
        assert_eq!(listed(&all), vec![12, 11, 3, 2, 1]);
    }
}

#[cfg(test)]
mod account_removal_snapshot_tests {
    use super::*;
    use flectar_mail_core::accounts::credentials::{
        CredentialStore, DevelopmentFileCredentialStore, Slot,
    };
    use flectar_mail_core::error::{CoreError, Result as CoreResult};
    use std::sync::atomic::{AtomicBool, Ordering};

    struct FailingCredentials {
        inner: DevelopmentFileCredentialStore,
        fail: AtomicBool,
    }
    impl CredentialStore for FailingCredentials {
        fn store(&self, account: i64, slot: Slot, value: &str) -> CoreResult<()> {
            self.inner.store(account, slot, value)
        }
        fn load(&self, account: i64, slot: Slot) -> CoreResult<String> {
            self.inner.load(account, slot)
        }
        fn delete(&self, account: i64, slot: Slot) -> CoreResult<()> {
            self.inner.delete(account, slot)
        }
        fn delete_all(&self, account: i64) -> CoreResult<()> {
            if self.fail.load(Ordering::Relaxed) {
                return Err(CoreError::CredentialStoreUnavailable(
                    "fixture failure".into(),
                ));
            }
            self.inner.delete_all(account)
        }
    }
    async fn seed(source: &CoreMailSource) {
        source.core.db.write(|conn| {
            conn.execute("INSERT INTO accounts (id, email, provider, auth_kind, username, incoming_host, incoming_port, smtp_host, smtp_port, created_at, mail_protocol, settings_json)
                VALUES (1, 'fixture@example.test', 'generic', 'password', 'fixture', 'imap.example.test', 993, 'smtp.example.test', 465, 0, 'imap', '{\"connection\":{\"incomingSecurity\":\"tls\",\"smtpSecurity\":\"tls\"}}')", [])?;
            Ok(())
        }).await.unwrap();
    }
    /// The files store can't be read, so the account stays.
    #[tokio::test]
    async fn account_removal_failure_preserves_account() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::for_tests(dir.path());
        paths.ensure().unwrap();
        std::fs::write(paths.files_db_file(), [0xA5; 2 * 4096]).unwrap();
        let source = CoreMailSource::start(
            paths,
            Arc::new(DevelopmentFileCredentialStore::new(
                dir.path().join("credentials.json"),
            )),
            Arc::new(flectar_mail_core::oauth::redirect::LoopbackRedirectBroker::default()),
        )
        .await
        .unwrap();
        seed(&source).await;
        let before = source.account_revision();
        let result = source.remove_account(1).await;
        assert!(result.is_err());
        let after = source.load_account_snapshot().await.unwrap();
        assert!(!crate::account_controller::account_was_removed(
            1,
            &result,
            Some(&after)
        ));
        assert_eq!(after.accounts.len(), 1);
        assert_ne!(source.account_revision(), before);
    }
    #[tokio::test]
    async fn account_removal_with_a_locked_keyring_invalidates_old_snapshots() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(FailingCredentials {
            inner: DevelopmentFileCredentialStore::new(dir.path().join("credentials.json")),
            fail: AtomicBool::new(false),
        });
        let source = CoreMailSource::start(
            Paths::for_tests(dir.path()),
            store.clone(),
            Arc::new(flectar_mail_core::oauth::redirect::LoopbackRedirectBroker::default()),
        )
        .await
        .unwrap();
        seed(&source).await;
        let before = source.load_account_snapshot().await.unwrap();
        let metadata = source
            .load_mail_metadata(Scope::UNIFIED_INBOX)
            .await
            .unwrap();
        let page = source
            .load_page(Scope::UNIFIED_INBOX, "", None, 50, false)
            .await
            .unwrap();
        // A locked keyring keeps the sign-in for now, and not the account.
        store.fail.store(true, Ordering::Relaxed);
        let result = source.remove_account(1).await;
        assert!(result.is_err());
        let after = source.load_account_snapshot().await.unwrap();
        assert!(crate::account_controller::account_was_removed(
            1,
            &result,
            Some(&after)
        ));
        assert!(after.accounts.is_empty());
        assert_ne!(source.account_revision(), before.revision);
        assert_ne!(source.account_revision(), metadata.account_revision);
        assert_ne!(source.account_revision(), page.account_revision);
        store.fail.store(false, Ordering::Relaxed);
        // Account IDs may be reused by SQLite. Revisions must not act as
        // permanent tombstones that hide a newly connected account.
        seed(&source).await;
        let replacement = source.load_account_snapshot().await.unwrap();
        assert_eq!(replacement.accounts.len(), 1);
        assert_eq!(replacement.revision, source.account_revision());
    }
    #[tokio::test]
    async fn account_removal_late_failure_reflects_deleted_account() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::for_tests(dir.path());
        let source = CoreMailSource::start(
            paths.clone(),
            Arc::new(DevelopmentFileCredentialStore::new(
                dir.path().join("credentials.json"),
            )),
            Arc::new(flectar_mail_core::oauth::redirect::LoopbackRedirectBroker::default()),
        )
        .await
        .unwrap();
        seed(&source).await;
        let cache = paths.mail_dir(1);
        std::fs::create_dir_all(cache.parent().unwrap()).unwrap();
        std::fs::write(cache, b"not a directory").unwrap();
        let result = source.remove_account(1).await;
        assert!(result.is_err());
        let after = source.load_account_snapshot().await.unwrap();
        assert!(crate::account_controller::account_was_removed(
            1,
            &result,
            Some(&after)
        ));
        assert!(after.accounts.is_empty());
    }

    #[test]
    fn delete_follows_where_the_mail_is() {
        let row = |in_trash, from_trash| MailMessage {
            in_trash,
            from_trash,
            ..MailMessage::default()
        };
        // Mail in Trash found from another list is deleted for good, and
        // mail elsewhere goes to Trash.
        for from_trash in [false, true] {
            assert!(row(InTrash::All, from_trash).deletes_for_good());
            assert!(!row(InTrash::None, from_trash).deletes_for_good());
        }
        // Trash shows the part of a conversation that is there.
        assert!(row(InTrash::Part, true).deletes_for_good());
        assert!(!row(InTrash::Part, false).deletes_for_good());

        let trash = |query, view| stays_in(query, view, roles::TRASH);
        assert!(trash("", View::Trash) && trash("invoice", View::Trash));
        assert!(!trash("in:anywhere invoice", View::Trash));
        assert!(!trash("invoice", View::Inbox) && !trash("", View::Spam));
    }

    #[test]
    fn a_list_is_of_drafts_by_its_view_or_by_what_its_search_keeps() {
        let drafts = |query| stays_in(query, View::Drafts, roles::DRAFTS);
        assert!(drafts("") && drafts("  ") && drafts("plan") && drafts("plan OR trip"));
        assert!(!drafts("in:anywhere plan") && !drafts("in:inbox plan"));
        let inbox = |query| stays_in(query, View::Inbox, roles::DRAFTS);
        assert!(inbox("in:drafts") && inbox("in:drafts (plan OR trip)"));
        assert!(inbox("(in:drafts plan) OR (in:drafts trip)"));
        assert!(!inbox("") && !inbox("drafts") && !inbox("-in:drafts plan"));
        // OR binds tighter than the space between parts.
        assert!(inbox("in:drafts plan OR trip") && !inbox("(in:drafts plan) OR trip"));
        assert!(!inbox("in:drafts OR in:sent"));
    }

    #[test]
    fn archive_follows_the_list_and_what_the_row_has() {
        use Archivable::{Elsewhere, Inbox, Never, None as Nothing};
        let resolved = |view, folder_id| ScopeResolution {
            view,
            folder_id,
            ..resolve_scope(Scope::Snoozed, &[], &[])
        };
        let list = |query, view| ArchiveList::of(query, &resolved(view, None));
        let row = |archive_list, archivable| MailMessage {
            archive_list,
            archivable,
            ..MailMessage::default()
        };
        let archives = |list| [Nothing, Elsewhere, Inbox].map(|has| row(list, has).archives());
        let none = [None; 3];

        assert_eq!(
            archives(list("", View::Inbox)),
            [Some(ArchiveFrom::Inbox); 3]
        );
        let folder = ArchiveList::of("", &resolved(View::All, Some(7)));
        assert_eq!(archives(folder), [Some(ArchiveFrom::Folder(7)); 3]);
        // Conversations in Archive, Sent and All Mail can have mail in the
        // Inbox.
        let mut all_mail = resolved(View::All, Some(8));
        all_mail.all_mail = true;
        for list in [
            list("", View::Done),
            list("", View::Sent),
            ArchiveList::of("", &all_mail),
        ] {
            assert_eq!(archives(list), [None, None, Some(ArchiveFrom::Inbox)]);
        }
        for view in [View::Drafts, View::Trash, View::Spam, View::Scheduled] {
            assert_eq!(archives(list("", view)), none);
        }
        let wherever = Some(ArchiveFrom::Wherever);
        for list in [
            list("", View::Starred),
            list("", View::Snoozed),
            list("", View::All),
            list("invoice", View::Inbox),
            list("invoice", View::Sent),
            list("in:anywhere invoice", View::Trash),
        ] {
            assert_eq!(archives(list), [None, wherever, wherever]);
        }
        // A search started in Trash or Spam finds only the mail there.
        assert_eq!(archives(list("invoice", View::Trash)), none);
        assert_eq!(archives(list("invoice", View::Spam)), none);
        // One of Drafts finds only drafts, wherever it was started.
        assert_eq!(archives(list("invoice", View::Drafts)), none);
        assert_eq!(archives(list("in:drafts invoice", View::Inbox)), none);
        let elsewhere = archives(list("in:anywhere invoice", View::Drafts));
        assert_eq!(elsewhere, [None, wherever, wherever]);

        // Gmail's mail outside the Inbox is archived already.
        let label = |archivable| MailMessage {
            account_uses_labels: true,
            ..row(folder, archivable)
        };
        assert_eq!(label(Nothing).archives(), None);
        assert!(label(Inbox).archives().is_some());

        // It also ends a wait, for a reply or for the time a snooze ends.
        let due = MailMessage {
            reply_reminder_due: true,
            ..row(ArchiveList::InboxPart, Nothing)
        };
        assert_eq!(due.archives(), Some(ArchiveFrom::Inbox));
        let snoozed = MailMessage {
            snoozed_until: Some(1),
            ..row(ArchiveList::Wherever, Nothing)
        };
        assert_eq!(snoozed.archives(), wherever);
        // But not of a draft in Drafts.
        let draft = MailMessage {
            rights: RowRights::ALL.for_drafts(false),
            ..snoozed
        };
        assert_eq!(draft.archives(), None);

        // Mail kept on this device is in no list to archive.
        for list in [folder, list("", View::Starred), list("invoice", View::All)] {
            assert_eq!(row(list, Never).archives(), None);
            let snoozed = MailMessage {
                snoozed_until: Some(1),
                ..row(list, Never)
            };
            assert_eq!(snoozed.archives(), None);
        }
    }

    #[test]
    fn search_query_is_scoped_to_trash_spam_or_drafts_view() {
        // Only a search that stays in the folder says where its mail is.
        let everywhere = |query, mailbox| searches_every_folder(query, Scope::Unified(mailbox));
        assert!(everywhere("invoice", StandardMailbox::Inbox));
        assert!(everywhere("in:anywhere invoice", StandardMailbox::Trash));
        assert!(!everywhere(" invoice ", StandardMailbox::Trash));
        assert!(!everywhere(" ", StandardMailbox::Inbox));
        assert_eq!(
            scoped_search_query("invoice", View::Drafts),
            "in:drafts (invoice)"
        );
        assert_eq!(
            scoped_search_query("invoice", View::Trash),
            "in:trash (invoice)"
        );
        assert_eq!(
            scoped_search_query("  invoice ", View::Spam),
            "in:spam (invoice)"
        );
        assert_eq!(scoped_search_query("invoice", View::Inbox), "invoice");
        assert_eq!(scoped_search_query("  ", View::Trash), "");
        assert_eq!(
            scoped_search_query("invoice OR receipt", View::Trash),
            "in:trash (invoice OR receipt)"
        );
        assert_eq!(
            scoped_search_query("OR invoice", View::Trash),
            "in:trash (OR invoice)"
        );
        assert_eq!(
            scoped_search_query("in:anywhere invoice", View::Trash),
            "in:anywhere invoice"
        );
        assert_eq!(
            scoped_search_query("in:inbox invoice", View::Spam),
            "in:inbox invoice"
        );
        assert_eq!(
            scoped_search_query("-in:inbox invoice", View::Trash),
            "in:trash (-in:inbox invoice)"
        );
        assert_eq!(
            scoped_search_query_for_scope("invoice", Scope::Unified(StandardMailbox::Trash)),
            "in:trash (invoice)"
        );
        assert_eq!(
            scoped_search_query_for_scope(
                "invoice",
                Scope::Account {
                    account_id: 1,
                    mailbox: StandardMailbox::Trash,
                },
            ),
            "in:trash (invoice)"
        );
        assert_eq!(
            scoped_search_query_for_scope(
                "invoice",
                Scope::Account {
                    account_id: 1,
                    mailbox: StandardMailbox::Spam,
                },
            ),
            "in:spam (invoice)"
        );
    }
}
