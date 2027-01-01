# Contacts, CardDAV, Microsoft Graph and JMAP

## Storage

Each saved contact is a row in `contact_entries`, and each row stores the
contact's complete vCard in `document`. That document is the contact. The other
columns and `contact_values` (every EMAIL and TEL property) are a projection of
it for listing, search, and autocomplete. They are rewritten in the same
transaction whenever the document changes. Embedded photos are decoded within
the existing image limits and stored once per content hash in
`contact_photos`. Photos given as URLs stay in the document and are never
fetched.

Editing changes only the properties the editor shows. Structured values,
parameters, photos, and properties the app does not model survive unchanged.
Email is optional and repeatable. It never identifies a contact, so two address
books can hold entries with the same address and they stay separate.

The full name (FN) and its parts (N) are kept apart. An edit rewrites only the
components of N that changed, and a second surname or a generation in both
places RFC 9554 section 2.2 gives it. A part stored as several values, such as
two middle names, becomes one value when it is edited. The full name follows an
edited part where it has it (`contact_name::follow`).

A name that is only known as a whole gets no parts on its own. For someone who
isn't saved yet, the form suggests a first and last name when the name is
exactly two words of letters (`contact_name::suggest`), which may have a hyphen
or an apostrophe inside but no point as in "Dr." or "J.", so the user sees them
before saving. Two words in katakana give no suggestion, as foreign names are
written there with the first name first. A name that still has no parts goes to Outlook and JMAP servers
as the full name alone, which
[RFC 9553 section 2.2.1.1](https://www.rfc-editor.org/rfc/rfc9553.html#section-2.2.1.1)
allows. A contact made in the form for a CardDAV address book has it as N's
given name too, as clients that show N alone would show no name otherwise. The
form shows such a contact's whole name as its first name, where it can be
corrected. An imported vCard keeps the name parts its file has, even none.

`contact_entries::save_edit` puts an edit on top of what a sync changed in the
contact while it was open. Where the server changed the same field to something
else, both versions are kept as a conflict for the user to choose, as when a
pending upload meets a newer version on the server.

`Core::add_contact_from_message` saves someone a message is from or to, unless
an entry has their address already. Where several have it, an entry of the
message's account comes first, then one stored only on this device, then
another account's, and last one that someone else shares
(`contacts::saved_with_emails`).

`contacts` keeps only per-address mail history for suggestions and ranking.
Mail never changes a saved contact.

## Import and export

A vCard file brought from elsewhere may hold many cards, come from vCard 2.1,
and lack UIDs or names. `carddav::import` turns each card into a vCard 3.0 or
4.0 document like the others. Quoted-printable values are decoded to UTF-8,
vCard 2.1's bare types become `TYPE` parameters, a missing UID is generated,
and a missing FN is taken from N, the organization, an email address or a
phone number. Every other property is kept. New entries join the address book of
the account in view, or of whoever shares the contacts in view, when it has one
that takes them. A card counts as already saved when an entry has its UID or any
of its email addresses. It's looked for where it goes when that is someone
else's (`ContactDetails::shared_in`): among the contacts of that person or shared
mailbox, or in that address book of a CardDAV server. Else it's looked for among
all but those in someone else's address books (`contact_entries::among`). The
user chooses whether such cards are left out, merged into that entry (addresses,
numbers and tags it lacks, and fields it leaves empty), or saved again as copies
with new UIDs. Export writes every entry's document into one file.

## Synchronization

A `carddav_objects` row links an entry to a server resource. It holds the
href, the ETag, and the pending state. An entry without an object is stored
only on this device.

- An edit marks the object dirty and increments its `revision`. Uploads use
  `If-Match`, or `If-None-Match: *` for a new resource. An acknowledgement
  clears pending work only if no edit followed the uploaded revision. If the
  server normalized the upload, its version replaces the document.
- When the server version differs from a pending change, the server version is
  kept in `conflict_vcard` (or `conflict_deleted`). Nothing uploads until the
  user keeps one complete version. Keeping the local version uploads it over
  the server's current ETag.
- A server response matching the pending document is an acknowledgement whose
  original response was lost.
- A resource that cannot be downloaded or parsed records `last_error` and is
  downloaded again on the next sync, even if the collection is unchanged. It
  never blocks other resources. Multiget batches that exceed the response
  limit are split, and a single oversized resource is recorded and skipped.
- An address book missing from the server becomes unavailable. Its contacts
  stay visible but read-only until it returns.

Disconnecting CardDAV or removing the account deletes the address books. A
trigger turns their entries into local contacts and marks the ones with
unsynced changes. Contacts the user deleted while the deletion was waiting to
upload are removed. After reconnecting, a downloaded card whose UID matches a
kept contact is linked to it again instead of being added twice. If the kept
contact changed in the meantime, both versions wait for the user's choice, as
in any other conflict. Nothing is uploaded until then.

## Google Contacts

A Gmail account that signs in with Google can sync its Google Contacts.
Google's CardDAV interface accepts only OAuth, with the undocumented scope
`https://www.googleapis.com/auth/carddav` that every peer client uses.
Connecting asks Google for it in the browser along with the other permissions
the account uses, since Android grants only what each sign-in lists, and the
connection's `kind` (migration 77) becomes `google`. Every sync takes the
account's current access token, and signing in again keeps asking for the
scope while contacts sync.

Google documents one address book, `/carddav/v1/principals/{email}/lists/default/`
on `www.googleapis.com`. Its well-known address answers with a 301 there,
which an HTTP client follows as a GET, so the connection names the book
directly. Google has left out `resourcetype`, so any successful PROPFIND
answer counts.

Google's sync departs from the RFCs, so address books on Google's servers
take their own path, as peer clients' do, whichever way they sign in.

- A first sync reads the sync token with a PROPFIND, lists the book with a
  PROPFIND at Depth 1, and downloads cards with addressbook-multiget. Google
  answers an empty sync token with a 400 and doesn't implement
  addressbook-query.
- Later syncs send sync-collection with the stored token at Depth 1. RFC 6578
  requires Depth 0, but Google answers that as though nothing changed. Polling
  getctag is throttled, so the state is read only to start over.
- An expired token, a 400 with `DAV:valid-sync-token`, starts over from a fresh
  one. Google's tokens last 29 days.
- New contacts go in by POST to the book's `DAV:add-member` address
  (RFC 5995), since Google files a PUT under another address and UID, which
  the next sync would bring back as a second contact. The answer's `Location`
  becomes the contact's href, and a multiget brings Google's version, whose UID
  replaces the local one. If the answer names no address, the contact is never
  posted again, and the next sync lists the book in full, which replaces it
  with Google's copy.
- Google refuses some requests with JSON instead of WebDAV. A missing contacts
  scope asks the account to sign in again, a turned-off Google Contacts CardDAV
  API asks for it to be turned on in the app's Google Cloud project, and a rate
  limit waits for the next sync.

Google ignores CATEGORIES over CardDAV, so tags on its contacts don't sync and
can disappear when Google's version comes back. An account syncs one contacts
server, so a Gmail account syncs either Google Contacts or another CardDAV
server.

## Outlook Contacts

**Connect Outlook Contacts** uses Microsoft Graph v1.0 with the signed-in
user's delegated [`Contacts.ReadWrite` permission](https://learn.microsoft.com/en-us/graph/permissions-reference#contactsreadwrite).
It works with Microsoft sign-in for both Graph and IMAP mail. The contacts
worker caches a separate access token and uses the account's existing refresh
lock. Mail setup and background sync never open a contacts consent prompt.
Organization policies can require administrator approval.

Only the user's own Outlook.com or Microsoft 365 contact folders sync. Shared
mailboxes, the company directory and on-premises Exchange Server are outside
this connection. Disconnect an existing CardDAV server before switching to
Outlook Contacts.

- The worker follows [folder changes](https://learn.microsoft.com/en-us/graph/api/contactfolder-delta?view=graph-rest-1.0)
  and a separate [contact delta](https://learn.microsoft.com/en-us/graph/api/contact-delta?view=graph-rest-1.0)
  for each book. The default folder receives new entries. Each cursor is
  checked against its collection before use and storage. All pages must
  succeed before a single transaction applies the changes and advances the
  cursors. An expired token starts a fresh listing of that collection.
- [Immutable IDs](https://learn.microsoft.com/en-us/graph/outlook-immutable-id)
  keep a contact's local identity when Outlook moves it between folders.
  A missing folder keeps its entries read-only. A contact deleted on the
  server while a local edit is pending waits for conflict resolution.
- Updates compare the current server version with the stored one and use
  `If-Match` on PATCH and DELETE. A [PATCH](https://learn.microsoft.com/en-us/graph/api/contact-update?view=graph-rest-1.0)
  sends changed fields and the display name, which Outlook can otherwise
  recalculate. Of the name's parts it sends those the user changed, and all of
  them while Outlook has none, as for contacts it only got a display name of.
  A refresh leaves such parts alone while the display name is the same. An edit
  made during upload remains pending.
- Before a create, the worker durably records a random request ID. It sends
  that ID in one [named extended property](https://learn.microsoft.com/en-us/graph/api/singlevaluelegacyextendedproperty-post-singlevalueextendedproperties?view=graph-rest-1.0).
  If the response is lost, the worker looks up the ID before importing
  new entries. It never blindly repeats a POST. An unconfirmed entry stays
  on this device with a warning while other changes continue to sync.

The fields that sync are the display name and its parts, email addresses,
mobile, home and work numbers, company, job title, website, birthday, notes, tags (Outlook
categories) and one postal address. The editor shows the first populated
address in home, business, other order. Changing it replaces that address
with free-form text. Other addresses and Outlook-only fields stay on the
server. Favorites, embedded vCard photos and custom vCard properties stay
local. The connection does not transfer Outlook contact photos.

## Microsoft 365 company directory

Flectar Mail searches the signed-in work or school account's Microsoft Entra
[users](https://learn.microsoft.com/en-us/graph/api/user-list?view=graph-rest-1.0).
This covers Microsoft sign-in for Graph and IMAP mail. Personal accounts and
shared mailboxes have no directory option. Guest users can be denied access.
The results can differ from Exchange's global address list and its address
book policies. The search covers user records with an email address and
excludes distribution lists and organizational contacts.

Enabling search requests delegated
[`User.ReadBasic.All`](https://learn.microsoft.com/en-us/graph/permissions-reference#userreadbasicall)
and checks access before saving the setting. The basic grant covers display,
first and last names, email addresses and [photos](https://learn.microsoft.com/en-us/graph/api/profilephoto-get?view=graph-rest-1.0).
Contacts shows job title and department only if the service returns them.
Turning search off stops lookups on this device and clears the cached
directory token. It leaves the consent recorded by Microsoft in place.

Searches match the beginning of a display name, given name, surname or
email address. Contacts requests up to 20 results at a time. Type more
to narrow the list. With avatars enabled, Contacts requests small photos
for the results. The composer searches only the unfinished entry in the
active field and makes room for up to six suggestions including local
matches. Flectar Mail keeps directory results in memory and discards them
when the search closes. Saving a contact or using an address in a message
follows the usual contact and mail storage rules.

## JMAP

A JMAP account whose server offers contacts (RFC 9610) syncs them over its
JMAP connection, with nothing to set up. They may live in another account of
the session than the mail, the one `primaryAccounts` names for
`urn:ietf:params:jmap:contacts`. `jmap_contact_accounts` keeps that account
and how far the sync got, `jmap_address_books` the address books, and
`jmap_cards` each card with the JSContact object the server last sent and the
entry that shows it. A card can be in several address books
(`jmap_card_books`). Everyone else whose address books sync here has a row of
their own beside the account's (see [Address books of other
people](#address-books-of-other-people)).

The entry's document is the card converted to vCard (RFC 9555, `jscontact`),
so the contacts view, the editor, import and export treat it like a CardDAV
card. A JSContact map has no order but `pref`, so emails, numbers and the
other entries go into the vCard most preferred first, then by key. An edit is
converted back and compared with the card, and only the members that changed
go up, as a patch.

- Contacts sync in the account's JMAP connection when the mail leaves it
  idle. With push on, one event stream carries the changes of mail, address
  books and cards, and a push of contacts alone checks only contacts.
  Checking for mail now, or at the account's interval, checks contacts too.
- The first sync lists the address books, then the cards of those the user
  subscribes to (`isSubscribed`), with ContactCard/query and /get in pages of
  at most 500. Later syncs ask for both kinds of changes in one request. A
  server that can't tell its changes any more (`cannotCalculateChanges`) lists
  its cards again, and the ones it no longer has go.
- Photos the server keeps as blobs download once, up to 1 MiB, and stay while
  their blob does. Edits never change a card's photos, and those of new
  contacts go up inline as `data:` URIs.
- Uploads start after a pull. ContactCard/set carries `ifInState`, and a
  `stateMismatch` pulls and sends again, three times at most. A change the
  server made meanwhile merges when it touches other members, or waits beside
  the local one for the user's choice, as CardDAV conflicts do. A refused
  change shows the server's reason and goes again at every sync.
- New contacts go to the default address book with their UID and
  `addressBookIds`. Cyrus 3.12, from before RFC 9610, takes version 1.0 and
  one `addressBookId` instead. Its cards tell, or while it has none its
  capability, which lacks `maxAddressBooksPerCard`. Later Cyrus refuses
  version 2.0, and Stalwart the vCard members at the top, so a new card
  refused for those goes once more as version 1.0, or without them. One
  refused for a UID the server has already, as when the answer to an earlier
  upload got lost, links to that card.
- A card can be changed here only while every address book it names is here and
  lets the user write (`mayWrite`). A server refuses changes of one that is also
  in an address book the user can't see, as when someone shares only one of the
  two.
- **Address books** in the account's settings reads and changes the address
  books on the server, then asks for a contacts sync, which brings the cards
  along. Make default shows only where the server lists `isDefault`, and in a
  shared mailbox only where the user may create address books too, as in a
  team's. Delete shows only where `myRights` has `mayDelete`, which Cyrus never
  gives its default address book. Cyrus also keeps the user's own address books
  synced, so turning one off there says the server always keeps it synced.

A [shared mailbox](features.md#jmap-shared-mailboxes) has the address books of
its own account on the server, a team's or another person's. Stalwart's session
lists contacts for an account that shares only its mail too, so the first sync
asks for its address books first, and an answer of `accountNotSupportedByMethod`
means it has none. A book shared later comes in AddressBook/changes as an
updated one, and its cards are listed, as no change of cards tells of them. The
contacts are someone else's, so they go from this device when they are no
longer shared or the mailbox is removed, but for changes that never reached the
server. A contact goes to such an address book only when it's made among the
mailbox's contacts, and a saved suggestion never does. A CardDAV server lists
the address books shared with a user among their own. While the account that
opens the mailbox syncs one of the mailbox's over CardDAV from the same site,
the mailbox's contacts stay with it. The book's address tells whose it is, as
[for calendars](jmap-calendars.md#shared-mailboxes). Once CardDAV is
disconnected, the mailbox's cards link the entries kept from its address books,
and none of the account's own. That takes a book whose address names the
mailbox's. The entries of one that names its account otherwise stay beside the
mailbox's cards.

An account syncs its contacts over CardDAV or JMAP. While CardDAV is
connected, its JMAP contacts stay off, and **Switch to JMAP** runs a last
CardDAV sync, disconnects it keeping the entries, and turns JMAP on. The
first JMAP sync links each kept entry to the card with its UID. An entry that
didn't change here since takes the card as the server writes it over JMAP,
which may label addresses and numbers otherwise than over CardDAV. One that
did waits for the user's choice when it differs from its card. Turned off, an
account's JMAP contacts stay as they are and changes made here wait. Removing
the account or moving it to another server keeps its entries as contacts on
this device.

## Address books of other people

People, and teams, also share address books with a user without sharing their
mail, or with someone who doesn't open their mailbox here. Each of them whose
address books the user subscribes to has a row of the user's own account in
`jmap_contact_accounts`, whose `remote_account_id` is their account and whose
`owner_name` and `owner_address` say who they are. `directory_accounts` tells
whose contact an entry is (`shared_by`), and Contacts has a section for each of
them. Everything above holds for theirs, what is said of shared mailboxes too,
with these differences.

- The account's mail worker finds them as it finds [calendars of other
  people](jmap-calendars.md#calendars-of-other-people). It asks every other
  account of the session that has the contacts capability for its address books
  with one AddressBook/get each, once for each session, again when
  `sessionState` or what is here changes, and every six hours. It leaves out the
  user's own accounts (`isPersonal`), and those whose contacts come to this
  device with another account here, or from a CardDAV server on the same site
  signed in as the owner, unless its address is that of a single address book.
- An account gets a row once the user subscribes to one of its address books,
  and loses it with the last one. On Stalwart they start unsubscribed, a team's
  default one too, and on Cyrus subscribed. **Address books** in the account's
  settings lists them all under their owners' names. None of them can be made
  the default there, as that is for their owner's own new contacts.
- An owner's name is found as for calendars. Their address is the one the server
  schedules for, else their principal's `email`. Cyrus tells none of whoever
  shares address books alone.
- When an owner's mailbox opens here, or a JMAP account of theirs, it takes the
  row over with its cards, so that favorites and changes that never reached the
  server stay with them, and lists its address books and cards again. What other
  accounts here had of them goes. Once the mailbox or account is removed here,
  the ones that sync come back.
- The worker syncs the account's own contacts first, then one owner's after
  another's, and mail and whatever the user asks for go in between. Once the
  server asks to wait, refuses the sign-in or can't be reached for two in a row,
  the rest miss their turn. Like whoever's sync failed, they have it with the
  next check, where they come first, or after an earlier pass for something
  else, such as a change made here. A wait the server asks for holds for the
  whole account, its mail too.
- Another person's changes come with the account's checks, as servers push only
  those of a team.
- Turning off the account's contacts pauses all of them. While CardDAV syncs the
  account's contacts there are none over JMAP, as that server lists other
  people's address books among the user's.
- A contact goes to someone's address book only when it's made or imported while
  their contacts are the ones in view. It goes to their default one, or else to
  the first that takes it, and to the account's own when none does. For an
  address that several entries have, suggestions show the name in the user's
  own.
- What never reached the server stays on this device when an owner stops
  sharing, and their card links it again when they share it later. So do an edit
  of a contact that none of their address books here has any more, and a new
  contact that none of them takes now. While one has a contact but the server
  takes no more changes of it, the edit waits beside the server's version for
  the user to choose, and a contact the user deleted there shows again
  (`jmap_contacts::settle_refused`).

A CardDAV server lists the address books shared with a user among their own
(`carddav_addressbooks.shared_in`). Cyrus leaves out those the user isn't
subscribed to over JMAP, and Stalwart doesn't. So that all that showed over
CardDAV still show after **Switch to JMAP**, the account keeps the address and
the name of each (`carried`), and their contacts stay meanwhile. When the worker
next asks for what others share, it looks for each by its owner, whom its
CardDAV address names, and its name, and subscribes the user to it. The cards
then link the contacts by UID, as the account's own do. What no card links goes
once all of the owner's are listed (`jmap_contacts::left_over`), or at once when
none of the owner's sync here, but for changes that never reached the server.
When an owner's account can't answer, or an outdated session lacks it or has it
without contacts, its address books wait in `carried` for the next time, unless
the user changes them first. The contacts of an owner whose mailbox opens here
come along the same way, with the mailbox's own sync. So they do when a JMAP
account of theirs is added here, and what no card links stays on this device as
that account's own. All of that is for those at the JMAP server's own address.
Contacts that someone shares on another CardDAV server, such as a Nextcloud,
stay on this device as the account's own from there do.

## Upgrading from earlier versions

Migration 13 converts the old email-keyed directory in one transaction:

- Contacts saved in the app become local entries, unless the old directory
  had linked them to a card. Those become that card's entry.
- Every cached card becomes its own entry, including cards the old directory
  hid because they had no email address.
- A pending edit, which lived only in the old contact row, is applied to its
  card and stays pending. A changed email or phone replaces the value the old
  version showed. An edit shared by several cards cannot be assigned
  to one of them, so each of those cards asks the user to choose a version.
- Pending deletions stay pending. Cards that cannot be parsed are retried.

Profile columns are then dropped from `contacts`, and rows without mail
history are removed.

## Release check

Mocked protocol tests do not show compatibility with a particular server.
Before release, test against a disposable Nextcloud address book:

1. Create a phone-only contact with an embedded photo, a structured name and
   address, two phone numbers, and an extension property.
2. Connect Flectar and confirm the entry and photo appear. Add two emails and
   choose the preferred one. Check that the server href and UID are
   unchanged, every other property survives, and recipient suggestions offer
   the usable emails.
3. Restart offline, check the contact and photo, edit, reconnect, and sync
   twice. The edit must arrive without duplicate contacts.
4. Edit the same contact in both clients and try each conflict choice,
   including a deletion against a server edit. Neither version may disappear
   before a choice is made.
5. Repeat from a database created before migration 13, with an unchanged ETag,
   a cached phone-only contact, a pending edit, and a pending deletion. Check
   favorites and mail counts.
6. Disconnect, or remove the account, while offline changes are pending.
   Check that the contacts stay on this device and deleted contacts stay
   deleted.
7. With a Gmail account, app keys of your own and the Google Contacts CardDAV
   API turned on, choose **Connect Google Contacts**. Check that a contact made
   in Google Contacts appears, that one added here shows up in Google once and
   stays one contact here after two syncs, that edits go both ways, and that a
   deletion here removes it from Google.
8. Run the ignored core tests
   `real_server_takes_contacts_and_address_books_both_ways` and
   `real_server_contacts_switch_from_carddav_without_copies` against two
   disposable accounts on one Stalwart server, then on one Cyrus server, named
   by `FLECTAR_CONTACTS_TEST_URL`, `FLECTAR_CONTACTS_TEST_USER`,
   `FLECTAR_CONTACTS_TEST_PASSWORD`, `FLECTAR_CONTACTS_TEST_OTHER_USER` and
   `FLECTAR_CONTACTS_TEST_OTHER_PASSWORD`.
9. Run `real_server_shares_an_address_book_without_mail` on both servers, each
   with two new accounts named the same way, of which the second shares with the
   first. On Stalwart, also run `real_server_pushes_a_teams_contacts`, with the
   first account in a group whose address `FLECTAR_SHARED_MAILBOX_TEST_ADDRESS`
   names.
