# Calendars over JMAP

A JMAP account whose server offers calendars (draft-ietf-jmap-calendars)
syncs them over its JMAP session, with nothing to set up. Their events are
kept as iCalendar, converted from and to JSCalendar
(draft-ietf-calext-jscalendarbis) by the `jscalendar` module, so the calendar
view, the event editor, reminders and invitations treat them as they treat the
events of CalDAV calendars.

## Storage

The server is a calendar connection of the `jmap` kind in
`calendar_connections`. It keeps the session account that holds the calendars,
the one `primaryAccounts` names for `urn:ietf:params:jmap:calendars`
(`remote_account_id`), and how far the sync got (`calendar_state` and
`event_state`). Everyone else whose calendars sync here has a connection of
their own beside it (see [Calendars of other
people](#calendars-of-other-people)).

- `jmap_calendars` keeps every Calendar object of that account as the server
  last sent it. The ones the user subscribes to (`isSubscribed`) are calendars
  here too, whose `url` is the calendar's id.
- `jmap_calendar_events` keeps each event of those calendars as the server
  last sent it, with its UID, its recurrence id, the calendars it is in,
  whether it takes their default alerts, and the iCalendar it converts to.
- An event in several calendars shows once, in its home calendar, and each UID
  is one row of `calendar_events` there, as one CalDAV resource is. The home
  is the first of its calendars here, shown ones first, then the server's
  default, then by `sortOrder`, name and id. A row keeps its id when its home
  changes, so its reminders and its links to mail stay. Occurrences the server
  sends without their series show as one event.
- `jmap_calendar_offers` notes that the server offers calendars, also while a
  CalDAV connection syncs them instead (see [Switching from
  CalDAV](#switching-from-caldav)).

## Sync

- The account's mail worker keeps the connection as the server's session
  says, after each pass of its mail. It's there while the server offers
  calendars in JSCalendar 2.0, which has the `version` member. Cyrus 3.12 and
  other servers of the earlier drafts refuse to be asked for it, so their
  calendars don't sync over JMAP. When the server stops offering calendars,
  or the account no longer reads its mail over JMAP, the calendars go from
  this device. Events linked to messages, and edits that never reached the
  server, stay as events only this device has. An account whose server or
  calendar account changes starts over with the calendars it finds there.
- The account's calendar task syncs the connection with the account's other
  calendar connections, at the app's sync interval, and signs in each time
  with the account's password, as mail does, once for all of the account's JMAP
  connections. A push of calendar or event changes on the account's event
  stream wakes it.
- The first sync lists the calendars, then the events with
  CalendarEvent/query and /get in pages of at most 500, and keeps those of the
  calendars the user subscribes to. Later syncs ask for the changes of both in
  one request. When the server answers a get with `requestTooLarge`, the sync
  asks for half as many again, down to one, and keeps to the size that worked
  until it ends. An event it doesn't send alone either fails the sync, and
  Settings says so. JMAP contacts sync with the same pages. Calendars are few,
  so any doubt about their changes lists them again. A server that can't tell
  its events' changes any more (`cannotCalculateChanges`) lists its events
  again, and so does a calendar the user subscribes to again, as no change
  tells of the events that were left out.
- Whether a calendar shows (`isVisible`) and its color start as the server
  says, follow when they change there, and otherwise stay as the user chose
  here. So does the calendar new events go to, when the account has none or
  the server's default moves. A color the server refused stays on this device
  (`calendars.own_color`) and hides the server's, which `calendars.color`
  follows meanwhile.
- An event that takes the default alerts of its calendars
  (`useDefaultAlerts`) gets them from the calendars' `defaultAlertsWithTime`
  or `defaultAlertsWithoutTime`, as Cyrus sends no alerts for such events,
  and converts again when they change.

## Edits

- Uploads start after a pull. An edit is converted back to JSCalendar and
  compared with the server's event as it was when the edit was made and as it
  is now, and only the members the edit changed go up, as a patch. A change
  the server made meanwhile merges when it touches other members. When both
  changed the same one, the server's version wins, and the user's stays beside
  it as a conflict copy, an event only this device has, as with CalDAV.
- CalendarEvent/set carries `ifInState`, and a `stateMismatch` pulls and sends
  again, three times at most. Members the server sets, such as `created`,
  `updated`, `sequence` and `iCalendar`, never go up. A new event the server
  refuses for vendor members goes once more without them. Any other refusal
  keeps the change pending, to go again at the next sync, and the server's
  reason shows on the account's calendar row in Settings.
- A calendar can only be read here unless `myRights` lets the user write all
  its events or their own (`mayWriteAll`, `mayWriteOwn`). In an event the user
  doesn't organize (`isOrigin` false), they may change only what is theirs
  alone, such as their reminders and their answer. An edit that changes more
  becomes a conflict copy, and changed dates of a series give way as in a
  calendar that turned read-only, below.
- A calendar may turn read-only while a change made here waits. An event takes
  a change only when `myRights` allow it in each calendar it is in, so an edit
  they don't allow becomes a conflict copy too, and a deleted event comes back.
  Neither is sent, as the server would refuse it every time. The changed dates of
  a series follow the same rule. They stay in one copy of the series, deleted
  dates come back, and the changes stop waiting. Dates the server had refused
  for good before give way at the next sync, as no later change could make up
  for them there. A new event goes to the account's default calendar when that
  takes events, and waits otherwise. The sync that finds it out says so on the
  calendar row in Settings.
- A notice in the window names each event whose server's version won over a
  change or deletion made here, and says whether the change stays in a copy.
  From three events on it gives their number. It stays until the user closes
  it.
- A series may no longer have a date changed here, as when its organizer moved
  it meanwhile. No server takes such a change, whether it waited or had failed
  before, so the date stays in a conflict copy of its own, an event made from
  the series as it reads now with the change on top. It is made after a pull,
  over CalDAV too. A deleted date that is gone ends without a word. When a
  series of whole days got a time, or the other way round, the change stays
  failed with its message in Settings, as the series doesn't say any more how
  long the date was or on which day.
- When the server deleted a whole series, or moved it to a calendar that
  doesn't show here, its dates changed here stay the same way, each in a copy
  of its own made as the pull takes the series away, over CalDAV and from
  Outlook too. A notice of its own names the series. Nothing stays of a series
  that was deleted here.
- An event deleted here that the server changed since stays, as the server has
  it, and one also in calendars that don't sync here only leaves those that
  do. An edit of an event the server deleted meanwhile goes up as a new one.

## Scheduling

- The user's scheduling addresses are the `mailto:` addresses of their
  participant identities (ParticipantIdentity/get, `calendarAddress`), asked
  for in the request each sync makes for changes and stored when they changed.
  A server that starts or stops scheduling counts from the next sync on. One
  with none schedules for no one, and the app mails invitations and answers
  itself, as for a CalDAV server that doesn't schedule. A server is
  also asked on its own when that is unknown or a day old, a shared account's
  for whose account it is.
- Whether the server tells the guests of a change is decided when the change
  is made and kept with it (`calendar_events.server_schedules`, and the
  queued answers and occurrence changes), so an address learned meanwhile
  can't double or drop a message. When the server does, the change goes with
  `sendSchedulingMessages` if the event has guests and the change isn't of
  what is the user's alone. So does the deletion of a meeting made here that
  isn't over, which has the server cancel it with its guests. Deleting one that
  is over, or taking someone else's cancelled event off the calendar, tells no
  one.
- A change the server refuses while asked to send its messages, as Stalwart
  does for a guest without an email address (`noSupportedScheduleMethods`) or
  with scheduling turned off (`forbidden`), goes again without them. When the
  server takes it then, the app mails the invitation, update, cancellation or
  answer it owes (`calendar_mail` pending actions). Cyrus never refuses, and its
  delivery failures never reach the app.
- An answer to an invitation patches the user's `participationStatus` only.
  JSCalendar 2.0 has no member for a comment, so one goes by mail. An answer the
  server refuses is tried again for about two hours. The server's reason shows
  on the account's calendar row in Settings until it takes an answer, the event
  is over or a week has passed.

## Reminders

- Reminders chosen here go up as the user's own alerts, and replace the
  calendar's default ones (`useDefaultAlerts` false). A dismissal sets the
  alerts' `acknowledged` to its time (draft section 6.2), and a snooze adds an
  alert at the time it ends, related to the one it snoozes (section 6.3). On a
  repeating event they go on the series, unless the occurrence has alerts of
  its own, and the app reads a snooze on the series for the occurrence whose
  reminder it snoozed.
- They go to the server when `myRights` has `mayUpdatePrivate` or
  `mayWriteAll` in each calendar of the event, also in a calendar the user may
  otherwise only read. Elsewhere they stay on this device.
- Cyrus refuses a change that takes alerts out of a series unless the
  occurrences changed on their own go along, so they go along whole, as the
  server has them. Nested `iCalendar` members, which Cyrus refuses in alerts,
  never go up.

## Shared mailboxes

A [shared mailbox](features.md#jmap-shared-mailboxes) is another account of the
JMAP session, a team's or another person's. When that account has calendars for
the user, the mailbox gets a calendar connection of its own, whose
`remote_account_id` is the shared account, and everything above holds for it
with these differences.

- The session doesn't always tell whether calendars are shared. Cyrus lists
  them only for an account that shares some, and Stalwart for every account
  that shares anything, answering `accountNotSupportedByMethod` when asked for
  its events. So the mailbox's worker asks, once for each session, and again
  when `sessionState` changes, as it does when someone starts or stops sharing.
  The connection and its events come and go with that answer. New events and
  changed ones that never reached the server stay on this device.
- The user's own `isSubscribed` says which of the calendars sync. It starts
  false for another person's calendars on Stalwart and true on Cyrus.
- A calendar shared later comes in Calendar/changes as an updated one, and no
  change of events tells of those it has. So the events are listed again for
  each calendar that comes here without being among the created ones.
- The calendars are marked `shared_in`, as another's calendars are over
  CalDAV. New events start in a calendar of the user's own, or on this device
  for someone who has none, unless they're made from a message in the mailbox.
  An invitation to the user is checked for conflicts with the events of all
  accounts but the shared mailboxes, and one to a mailbox with those of its
  own account.
- Meetings are the account owner's. Stalwart and Cyrus make them the organizer
  of a meeting whoever adds it, and invite its guests in their name. Their
  address is the `calendarAddress` of their principal (draft section 2.1),
  which the account names in `urn:ietf:params:jmap:principals:owner` (RFC 9670
  section 1.5.2). Cyrus gives the address in the account's
  `urn:ietf:params:jmap:principals` capability instead. ParticipantIdentity/get
  answers with the user's own identity there, so it isn't asked.
- With `mayWriteAll` the user changes the owner's meetings, removes cancelled
  events and answers invitations for the owner, as the servers take such an
  answer with that right alone. With `mayWriteOwn` and no `mayWriteAll` they
  write only events without guests, and the event editor says so in place of the
  attendees field. Stalwart takes these when nobody is named in them, so they go
  up without an organizer. Cyrus refuses every new event then, which the
  account's calendar settings tell.
- An answer for the owner reaches the organizer from the server when it
  schedules for the owner, and by mail otherwise. Where it does neither, as the
  user may not send from the mailbox, the invitation can't be answered. For the
  same reason, a change or an answer that the server refuses while asked to send
  its messages doesn't go again without them there. It is refused like any
  other.
- Another person's private event comes with its times and nothing of what it
  is. It shows as **Private event**, and it can't be changed, answered or
  deleted, nor can its reminders. That holds also when a message in the mailbox
  told more of it. A team's members see the team's private events in full.
- Another person's reminders don't come along, and the ones the user chooses
  are theirs alone. In a team's calendar an event has one set of alerts for all
  members. So a dismissal or a snooze in a shared mailbox's calendar stays on
  this device, and the app reads none from the server's copy.
- Servers push the changes of a team's calendars to its members, and none of
  another person's, which come at the app's sync interval.
- A CalDAV server lists the calendars shared with a user among their own. While
  the account that opens the mailbox syncs one of the mailbox's calendars over
  CalDAV from the same site, the mailbox's JMAP connection gives way with all
  of its calendars, as below. The calendar's address tells whose it is. Stalwart
  keeps the calendars of an account in a folder with its name, and Cyrus calls a
  shared one `owner.calendar`. The name is the one the session gives the
  account, or the mailbox's address.

## Calendars of other people

People, and teams, also share calendars with a user without sharing their mail,
or with someone who doesn't open their mailbox here. Each of them whose
calendars the user subscribes to has a calendar connection of the user's own
account, whose `remote_account_id` is their account and whose `owner_name` and
`owner_address` say who they are. Everything above holds for it, what is said of
shared mailboxes too, with these differences.

- The account's mail worker asks every other account of the session that has the
  calendars capability for its calendars, with one Calendar/get each, in as few
  requests as the server's limits allow. It leaves out those the session calls
  the user's own (`isPersonal`), and those whose calendars come to this device
  with another account here, a shared mailbox or an account of the owner's, or
  from a CalDAV server on the same site signed in as the owner, unless its
  address is that of a single calendar.
- It asks once for each session, and again when `sessionState` changes, when
  what is here does, as when a mailbox or a CalDAV server comes or goes or the
  user turns a calendar on or off, and every six hours, as no server tells of a
  calendar the user subscribed to on another device. When an account can't say,
  what it shared stays, and the worker asks again after five minutes.
- An account gets a connection once the user subscribes to one of its calendars,
  and loses it with the last one. Another person's calendars start unsubscribed
  on Stalwart, so what a company shares with everyone stays off this device
  there until the user turns it on. On Cyrus they start subscribed.
  **Calendars** in Settings lists them all.
- An owner's name is their principal's (`name`, or `description` where the name
  is an email address, as on Stalwart), else the name the session gives the
  account. Cyrus finds no principal for others, so there it is the account's
  name. Their address is the `calendarAddress` that the server schedules for, as
  above, and an owner without one organizes no meetings here.
- When an owner's mailbox opens here, or a JMAP account of theirs, their
  calendars move to it from every account that has them, in one transaction, so
  no event shows twice. Where a CalDAV server signed in to as the owner syncs
  them here, they leave the other accounts when those next ask, as they do once
  it is added. Once any of these is removed here, the ones that sync come back.
- The account's calendar task syncs its own calendars first, then one owner's
  after another's, as a server takes only so many requests of a user at once
  (`maxConcurrentRequests`). Stalwart takes 4 and refuses any over that, the
  mail's too. Once the server asks to wait, or can't be reached for two in a
  row, the rest wait for the next sync and come before the others then.
- The connections stand and fall with the account's own one. A CalDAV server
  that syncs the account's calendars lists those of others too, and pausing the
  account's calendars pauses all.
- In someone's calendar only the owner's address counts, and the user is a guest
  like any other. The server alone may tell guests and organizers of a change
  there, in the owner's name, and nothing is ever mailed from the user's
  address. Where the server doesn't schedule for the owner, an event with
  guests, a change they should hear of and an answer are refused, with the
  reason, and a deleted event goes without anyone hearing of it.
- What never reached the server stays on this device when an owner stops
  sharing, in no account, so nothing of the owner's meeting goes to a calendar
  of the user's or to its guests.
- Invitations and answers in the user's mail never touch a copy of the event in
  someone else's calendar. They are about the user's own part in it.
- Someone else's calendar never becomes the default, and its events don't count
  when an invitation to the user is checked for conflicts.

## Switching from CalDAV

An account that already syncs its calendars over CalDAV from the same site,
signed in as the same user, keeps doing so, as every event would show twice.
The CalDAV connection is the same user when its user name is the account's
login name or address, or when its principal schedules for one of those
(`calendar-user-address-set`, RFC 6638 section 2.4.1, which the connection's
syncs keep in `schedule_addresses`), without regard to case, and it has the
same events. It has them when every event of the JMAP calendars is in its
calendars that show, by UID, and five of them at least have no guests, as
everybody invited to a meeting has it. A calendar with fewer never counts as
the same, and both sync then, as a server may schedule for the user's address
in other calendars too. While a change made here waits to go up to the JMAP
server, both sync as well. Only the connection the calendars gave way to
(`jmap_calendar_offers.gave_way_to`) stands for them afterwards, as no other
was compared, until it signs in elsewhere. The address lets Nextcloud's own CalDAV, signed in with
a user name such as `jdoe`, stand for a JMAP server that knows the user as
`jane.doe@example.com`. A server that doesn't schedule says no addresses, and
only the user name counts. Until both have synced, the JMAP calendars sync too,
and they give way at the next pass of mail, for as long as the CalDAV
connection stays. Its syncs ask again at most once a day, so a changed address
takes up to a day to count, and a connection edited to sign in to another
server, as another user or to another principal forgets the addresses until its
next sync asks. The JMAP connection gives way, and `jmap_calendar_offers` keeps
the offer for **Switch to JMAP** on that CalDAV row in Settings. A CalDAV
server signed in as someone else, such as a team's account, is other calendars,
and syncs beside the JMAP ones. So is one whose principal schedules for an
address in another domain, even with the same user name.

**Switch to JMAP** runs a last CalDAV sync, then makes these changes in one
transaction.

- An edit that never reached the CalDAV server becomes a conflict copy, and
  its row goes back to the server's copy, as the server's event is the JMAP
  server's too. A new event that never reached it stays on this device alone.
- The other events in the user's own calendars stay without a calendar, shown
  under **Local calendar** until the first listing has them. Those not known
  from mail are marked with the connection they go to
  (`calendar_events.switched_to`).
- The names, shown state and default the user chose for the calendars go to the
  offer (`carried`), with the colors that only this device had and what the
  calendar's filter hid, until the first listing or until a CalDAV server syncs
  the calendars again.
- The CalDAV connections go, with the events in other people's calendars, which
  aren't in the user's own account, and the JMAP connection comes.

The first listing gives what was carried to the calendars of the same names,
where a name is one calendar's alone on either side. The event listing then
takes each of these events over by its UID, keeping its row, so its reminders,
their dismissals and its links to mail stay, and no reminder or new event notice
comes again. Marked events the server doesn't have go once the listing
finishes.

A CalDAV server lists other people's calendars among the user's. Cyrus leaves
out those the user isn't subscribed to over JMAP, and Stalwart doesn't. So that
those shown before still show, the mail worker looks for each of them when it
next asks for what others share, by its owner, whom its CalDAV address names as
above, and its name. It subscribes the user to the ones that were shown, and
gives each its shown state, the color that only this device had and its place in
the filter, also those of a mailbox that opens here. When an account can't
answer, its calendars wait in `carried` for the next time, unless the user
changes them first. One the server refuses stays off.

## Managing calendars

**Calendars** on the account's row in Settings reads the account's calendars
on the server with Calendar/get, and makes each change with Calendar/set and
a Calendar/get in one request, then asks for a calendar sync, which brings the
events along. Those of other people come after the account's own, under their
owners' names, and a change goes to the account that has the calendar.

- **New calendar** shows where the account's capability has
  `mayCreateCalendar`. New calendars are subscribed, and the account's own.
- Name and color are the user's own, so they can change them in calendars
  others share with them too. In a team's calendar on Stalwart they are the
  same for all members. The colors offered are the 24 in `calendar_colors.rs`.
  The draft has no right for either, so both are always offered, and the
  window says why when the server refuses the change: in the server's words, or
  that it doesn't allow it when it only answers `forbidden` or
  `accountReadOnly`.
- **Make default** sets `onSuccessSetIsDefault`. It shows where the server
  lists a default, for a calendar the user may write to that syncs here. In a
  shared mailbox it shows only where the user may create calendars too, as a
  team's default is its members' to choose and another person's is their own.
  It never shows for a calendar of other people in the account's own list.
- **Delete…** shows where `myRights` has `mayDelete`, which Cyrus never gives
  its default calendar. It sets `onDestroyRemoveEvents`, so events only in
  that calendar go with it, without scheduling messages (draft section 4.3),
  and those also in others stay there.
- The **Sync** switch sets `isSubscribed`. Cyrus keeps the user's own
  calendars subscribed, so turning one off there says the server always keeps
  it synced.

## Release check

Mocked protocol tests do not show compatibility with a particular server.
Before release, test against a disposable account on a Stalwart server, then
on a Cyrus server.

1. Run the ignored core tests in `calendar_live_tests` one at a time
   (`--test-threads=1`), with the server and the account named by
   `FLECTAR_CONTACTS_TEST_URL`, `FLECTAR_CONTACTS_TEST_USER` and
   `FLECTAR_CONTACTS_TEST_PASSWORD`. The edits test also needs a second
   account on the same server as a guest, named by
   `FLECTAR_CONTACTS_TEST_OTHER_USER` and
   `FLECTAR_CONTACTS_TEST_OTHER_PASSWORD`. Each test starts by taking every
   event out of the account.
2. Run `real_server_shares_calendars_and_address_books_with_mail` and
   `real_server_shares_a_calendar_without_mail` on both servers, each with two
   new accounts named the same way, of which the second shares with the first.
   On Stalwart, also run `real_server_pushes_a_teams_events`, with the first
   account in a group whose address `FLECTAR_SHARED_MAILBOX_TEST_ADDRESS` names.
3. Add the account in the app and check that its calendars and events show,
   and that **Calendars** on its row in Settings → Accounts lists, creates,
   renames, recolors and deletes calendars as the server has them. Share a
   calendar with it from another account, and check that it is listed there
   under the other account's name, and shows once it syncs.
4. Add the account's calendars over CalDAV too, check that their row offers
   **Switch to JMAP**, and switch. Each event must show once and keep its
   dismissed reminders.
