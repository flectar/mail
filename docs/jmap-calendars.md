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
`event_state`).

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
  with the account's password, as mail does. A push of calendar or event
  changes on the account's event stream wakes it.
- The first sync lists the calendars, then the events with
  CalendarEvent/query and /get in pages of at most 500, and keeps those of the
  calendars the user subscribes to. Later syncs ask for the changes of both in
  one request. Calendars are few, so any doubt about their changes lists them
  again. A server that can't tell its events' changes any more
  (`cannotCalculateChanges`) lists its events again, and so does a calendar
  the user subscribes to again, as no change tells of the events that were
  left out.
- Whether a calendar shows (`isVisible`) and its color start as the server
  says, follow when they change there, and otherwise stay as the user chose
  here. So does the calendar new events go to, when the account has none or
  the server's default moves.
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
  becomes a conflict copy.
- An event deleted here that the server changed since stays, as the server has
  it, and one also in calendars that don't sync here only leaves those that
  do. An edit of an event the server deleted meanwhile goes up as a new one.

## Scheduling

- The user's scheduling addresses are the `mailto:` addresses of their
  participant identities (ParticipantIdentity/get, `calendarAddress`),
  refreshed when unknown or a day old. A server with none schedules for no
  one, and the app mails invitations and answers itself, as for a CalDAV
  server that doesn't schedule.
- Whether the server tells the guests of a change is decided when the change
  is made and kept with it (`calendar_events.server_schedules`, and the
  queued answers and occurrence changes), so an address learned meanwhile
  can't double or drop a message. When the server does, the change goes with
  `sendSchedulingMessages` if the event has guests and the change isn't of
  what is the user's alone.
- A change the server refuses while asked to send its messages, as Stalwart
  does for a guest without an email address (`noSupportedScheduleMethods`) or
  with scheduling turned off (`forbidden`), goes again without them. When the
  server takes it then, the app mails the updated invitation or the answer it
  owes (`calendar_mail` pending actions). Cyrus never refuses, and its delivery
  failures never reach the app.
- An answer to an invitation patches the user's `participationStatus` only.
  JSCalendar 2.0 has no member for a comment, so one goes by mail.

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

## Switching from CalDAV

An account that already syncs its calendars over CalDAV from the same site,
signed in as the same user (a user name that is the account's login name or
address, without regard to case), keeps doing so, as every event would show
twice. Its JMAP connection gives way, and `jmap_calendar_offers` keeps the
offer for **Switch to JMAP** on that CalDAV row in Settings. A CalDAV server
signed in as someone else, such as a team's account, is other calendars, and
syncs beside the JMAP ones.

**Switch to JMAP** runs a last CalDAV sync, then makes these changes in one
transaction.

- An edit that never reached the CalDAV server becomes a conflict copy, and
  its row goes back to the server's copy, as the server's event is the JMAP
  server's too.
- The other events stay without a calendar, marked with the connection they
  go to (`calendar_events.switched_to`), and the names, colors, shown state
  and default the user chose for the calendars go to the offer (`carried`).
- The CalDAV connections go, and the JMAP connection comes.

The first listing gives what was carried to the calendars of the same names,
where a name matches one carried calendar only. The event listing then takes
each marked event over by its UID, keeping its row, so its reminders, their
dismissals and its links to mail stay, and no reminder or new event notice
comes again. Marked events the server doesn't have go once the listing
finishes.

## Managing calendars

**Calendars** on the account's row in Settings reads the account's calendars
on the server with Calendar/get, and makes each change with Calendar/set and
a Calendar/get in one request, then asks for a calendar sync, which brings the
events along.

- **New calendar** shows where the account's capability has
  `mayCreateCalendar`. New calendars are subscribed.
- Name and color are the user's own, so they can change them in calendars
  others share with them too. The colors offered are the four the calendar
  view draws.
- **Make default** sets `onSuccessSetIsDefault`. It shows where the server
  lists a default, for a calendar the user may write to that syncs here.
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
2. Add the account in the app and check that its calendars and events show,
   and that **Calendars** on its row in Settings → Accounts lists, creates,
   renames, recolors and deletes calendars as the server has them.
3. Add the account's calendars over CalDAV too, check that their row offers
   **Switch to JMAP**, and switch. Each event must show once and keep its
   dismissed reminders.
