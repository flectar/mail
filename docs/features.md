# Flectar Mail features

A closer look at what the [README](../README.md) summarizes.

- [Conversation threads](#conversation-threads)
- [Tabs](#tabs)
- [Search](#search)
- [Checking for mail](#checking-for-mail)
- [Server settings for new accounts](#server-settings-for-new-accounts)
- [Editing an account](#editing-an-account)
- [Advanced account settings](#advanced-account-settings)
- [Special folders](#special-folders)
- [Choosing folders](#choosing-folders)
- [Mailboxes in the sidebar](#mailboxes-in-the-sidebar)
- [Sender addresses](#sender-addresses)
- [Shared mailboxes](#shared-mailboxes)
- [Automatic Cc and Bcc](#automatic-cc-and-bcc)
- [New-mail notifications](#new-mail-notifications)
- [Event reminders](#event-reminders)
- [Profiles and account colors](#profiles-and-account-colors)
- [Appearance](#appearance)
- [Frameless window](#frameless-window)
- [Calendar, contacts, and files](#calendar-contacts-and-files)
- [Signatures and OpenPGP](#signatures-and-openpgp)
- [Automatic replies](#automatic-replies)
- [Text formatting](#text-formatting)
- [Spell check](#spell-check)
- [Undo](#undo)
- [Before sending](#before-sending)
- [Undo send](#undo-send)
- [Snooze](#snooze)
- [Send later](#send-later)
- [Reply reminders](#reply-reminders)
- [Unsubscribing](#unsubscribing)
- [Blocking senders](#blocking-senders)
- [Rules](#rules)
- [Importance](#importance)
- [Read receipts](#read-receipts)
- [Remote images](#remote-images)
- [Hiding from screen sharing](#hiding-from-screen-sharing)
- [Links to a message](#links-to-a-message)
- [Calendar invitations](#calendar-invitations)
- [Translation](#translation)
- [AI](#ai)
- [AI agents](#ai-agents)
- [Flectar Mail Sync](#flectar-mail-sync)
- [Storage and backups](#storage-and-backups)
- [Log and diagnostics](#log-and-diagnostics)
- [Network and proxies](#network-and-proxies)
- [Importing accounts and mail](#importing-accounts-and-mail)
- [News about Flectar Mail](#news-about-flectar-mail)
- [HTML rendering](#html-rendering)
- [Smaller screens](#smaller-screens)

## Conversation threads

Replies stay grouped in chronological order, with the active message expanded
inside the reading pane. When a reply ends with the message it answers, and that
message is in the conversation too, the repeated part folds behind a button with
three dots. Click it, or press **Enter** on it, to show that part. The dots mean
that the quote says nothing new. It has the same words, numbers, columns,
list numbers, links, pictures, colors, markings and quotes within it. Only what
mail programs and mailing lists change on their own may differ, such as an
address written out beside its link, or the footer of a list.

Any other quote at the end of a reply folds behind a button that says so in
words, **Quoted text with changes** or **Quoted text that isn't in this
conversation**. A link that leads elsewhere than in the message counts as a
change, too. Such a quote stays open where someone may have written in it or
below it, or where nothing but a header stands above it. Where the message isn't
in the conversation, words with a color of their own keep it open as well.

Forwarded messages are left open on purpose, as you may not have seen what they
carry. A message you had not read yet when you opened the
conversation is never folded away that time. One that you marked as read without
opening it, or that was read on another device, counts as one you know.
A message that opens together with its list, as after switching folders or a
search, shows whole that first time and folds from the next time you open it.

The list shows how many messages a conversation has. Click that number, or press
**Right**, to see them below the conversation, each with its sender, its date
and whether you read it. Click it again to close them. **Left** goes from a
message back to its conversation, and closes the conversation when pressed once
more. You see the messages that the list is about, and the number counts those.
In Trash and the folders inside it they are the ones in Trash, in Spam the ones
in Spam, and everywhere else the ones in neither.

A message you mark there opens in the reading pane, and Delete, Archive, the
star, labels and **Move to** then take that message alone. Once it is gone, the
row after it opens. To act on the whole conversation, mark its own row. A
selection of several rows always takes whole conversations.

To list, open and act on every message on its own, turn off
**Conversation view** in Settings → General → Reading.

With **Keep messages open** in Settings → General → Reading, a message you open
stays open when you open another one, so you can read several at once. The one
you opened last has the zoom and find controls and the reply buttons, and
clicking another open message moves them there. The arrow at the right of an
open message's header closes it.

Opening an unread message marks it read. **Mark messages as read** in Settings →
General → Reading can wait 2 or 5 seconds instead, so messages you only pass
over, such as with the arrow keys, stay unread. **Never** leaves marking to you.

When the open message leaves the list, because you delete, archive, move or
snooze it or mark it as spam, the next one opens. **After deleting or archiving**
in Settings → General → Reading can open the previous message instead, or the
next unread one, which is the nearest above or below, or go back to the list. A
message in a window of its own closes the window, as before.

From the keyboard, **M** marks the message read or unread, and **S** stars it
or takes its star away. **Shift+I** marks it read, **Shift+U** marks it unread
and **Insert** stars it too. With messages checked, **M** marks them all read,
or all unread when they're all read already, and **S** stars them all, or takes
all their stars away when they all have one. **Ctrl+R** replies,
**Ctrl+Shift+R** replies to everyone, **Ctrl+Shift+L** replies to the mailing
list the message came from, and **Ctrl+L** or **Ctrl+Shift+F** forwards. On a
Mac they're **Command-R**, **Shift-Command-R** and **Shift-Command-F**,
**Shift-Command-U** marks mail read or unread too, and **Shift-Command-L** stars
it in place of **Insert**, so replying to the list has no key of its own there
until you give it one.

Mail from a mailing list has **Reply to** with the list's address in its menu.
The reply goes to the list alone, not to the person who wrote. It is there when
the message is addressed to the list, in To or Cc, and names it as the address
for posting (List-Post). When **Reply** already goes to the list, the menu
leaves it out, as it does for drafts and mail in Spam. Mail that was here before
Flectar Mail read these addresses has it only when the whole message is kept on
this device.

**1** to **9** put a label on the message, or take it off again: each stands for
the label at that place in **Manage labels**, not counting the categories, and
the list there shows its key. **0** takes all its labels off, but leaves the
categories. With messages checked, they all get the label when any of them lacks
it, and otherwise all lose it. After **Select all** that goes for the whole
list, and the app asks first. The number pad works too, and on a computer so
does the row above the letters where it types digits only with **Shift**, as on
French keyboards.

Settings → Keyboard shortcuts lists every key, and choosing an action there
changes its keys. **Add a shortcut** takes the keys you press next, up to four
for each action, and **Reset to default** brings back the ones it came with. A
key that another action has moves only once you choose **Use instead**, so one
key never does two things. Keys the app needs for itself, such as Tab, Esc,
the arrow keys and copy and paste, are refused with the reason. **Reset all
shortcuts…** puts every key back. Letter keys, such as **A** to archive or
**M**, and **/** for search can be turned off there with **Single-key
shortcuts**, for when they get pressed by accident, and keys of one character
you add follow that switch too. With Flectar Mail Sync, the keys you change
reach your other devices with the same operating system.

To mark everything in a mailbox read, right-click it in the sidebar, or press
and hold it on a phone, and choose **Mark all as read…**. In an Inbox, a folder
or a Gmail label this happens on the server too, including older mail this
device doesn't keep, up to the last check, so mail that arrives after that stays
unread. In a split inbox half, Starred or a category it marks the messages this
device shows. It can't be undone, so it asks first.

| Keys | Action |
| --- | --- |
| **Up/Down** | Move between messages |
| **Home/End** | Jump to the first or last loaded message |
| **Page Up/Page Down** | Move a page at a time |
| **Enter** | Open the current message and focus its content |
| **Space** | Check or uncheck the message for bulk actions |
| **Shift+Up/Down** | Check every message from where you started to the next one |
| **Shift+Home/End** and **Shift+Page Up/Page Down** | Check every message from where you started to the first, the last, or a page away |
| **Ctrl+A** (**⌘A** on a Mac) | Select the whole list |
| **Tab/Shift+Tab** | Move between controls |
| **F6** and **Shift+F6** | Move to the next or the previous pane: the message list, the message, and the folders while the sidebar shows |

In the folders, the arrow keys, **Home**, **End**, **Page Up** and **Page Down**
move between the rows.
**Right** opens an account or a folder with folders in it and **Left** closes it.
**Enter** or **Space** opens the mailbox and goes to its messages. **Down** goes
from **Find folder or label** to the first folder or label it found.

With the mouse, **Ctrl+click** (**⌘-click** on a Mac) checks or unchecks a
message, and the first one also checks the message you have open. **Shift+click**
a message or its checkbox to check every message from the one you last clicked
or checked to it. Going back toward that message unchecks what's past it again,
with the mouse or the keyboard.

**Ctrl+A** or the checkbox above the list selects the whole list, including
messages further down that haven't loaded yet, and the toolbar shows how many
are selected. A search or a filter limits it to what it finds. You can then
uncheck the messages to leave out. Mail that arrives later isn't selected. When
the selection goes past the loaded messages, an action asks first and says how
many it affects, and Undo takes it back where it can. Such a selection can't be
opened in tabs, forwarded as attachments or snoozed.

In the minimal layout, arrow keys highlight messages and **Enter** opens them;
**Escape** or **F6** returns to the list.

Android's back gesture or button goes back one step: out of a selection, from
a message to the list, out of Settings, a drawer or a dialog, or up a folder in
Files. From the list it leaves the app, as Android apps do. A mouse's back
button does the same on a desktop and closes the open message, and its forward
button opens that message again.

On an iPhone, swipe in from the left edge of the screen to go back from a
message, a contact, a file or an event's details, or up a folder in Files. In
the mail list the swipe brings in the folders, and in Settings its sections.

Lists start with the newest mail. To read a mailbox from its oldest mail
instead, choose **Oldest first** from the filter button next to the search
field. Each mailbox, folder and label keeps the order you chose for it, and
search results stay newest first. A notification about new mail opens such a
list at that message when it is far down, with **Show earlier mail** above it.

The same button turns a list into a table with **Show as table**. Beside an open
message the lists get wider for it. They share one width, and are as wide as
they were once you turn the last table off. A list keeps its columns for the
next time. Phones and small windows keep the list as it is.

**Columns** chooses from star, importance, attachments, sender, recipient, date,
size, account, folder and labels. The subject always shows and takes the room
that is left. Click in the star's column to star a message. A table leaves out
the preview, the sender's picture and the buttons for files and verification
codes.

Drag a column's head to move it, or the line beside it to resize it. A right
click on a head has the same and the other columns to show or hide. With the
keyboard, press **Tab** until a head is outlined and go to another with the
arrow keys. **Ctrl+Left/Right** (**⌘←/→** on a Mac) moves the column,
**Shift+Left/Right** resizes it, and **Enter** opens its menu. The heads don't
sort the list.

Each mailbox, folder and label keeps its own columns. **Show every folder like
this** gives all of them the view of the list you are in. For a conversation,
the recipient and the folder are those of its latest message in the list, and
the size is that of all its messages together. In Sent, Drafts and Scheduled the
sender's column names the recipients. Elsewhere it says "To:" before them for
mail that you sent. Search results name the latest message of all. A search in
Drafts, Trash or Spam names the message there. The columns stay on this device
and aren't in a backup.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../resources/screenshots/desktop-thread-dark.png">
  <source media="(prefers-color-scheme: light)" srcset="../resources/screenshots/desktop-thread-light.png">
  <img src="../resources/screenshots/desktop-thread-light.png" alt="Flectar Mail conversation with incoming and replied messages">
</picture>

## Tabs

Keep several places open at once with browser-style tabs. Each tab remembers
its own place: a mailbox, search, or open conversation, the calendar,
contacts, files, or Settings, along with how far you scrolled the list and the
message you were reading. Pick up where you left off the next time you open
Flectar Mail.

| Action | How |
| --- | --- |
| Open a message in a background tab | Middle-click it, or choose **Open in new tab** from its menu |
| Open it and switch to it | Add Shift to the middle-click |
| New tab | **Ctrl/⌘+T** |
| Close the current tab | **Ctrl/⌘+W**, or middle-click the tab |
| Reopen the last closed tab | **Ctrl/⌘+Shift+T** |
| Cycle through tabs | **Ctrl+Tab** and **Ctrl+Shift+Tab** |
| Jump to a tab | **Ctrl/⌘+1–8**; **Ctrl/⌘+9** jumps to the last |
| Reorder tabs | Drag them |
| Close other tabs, or those to the right | Right-click a tab |

On phones and in narrow windows, the button at the end of the toolbar shows
how many tabs are open and lays them out as cards. Tap a card to switch to it,
tap × or swipe it aside to close it, and use **+** for a new tab. Select
messages and choose **Open in new tabs** from the selection menu to open them
in the background. If you'd rather work without tabs, turn off **Tabs** in
Settings → General → Appearance.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../resources/screenshots/desktop-tabs-dark.png">
  <source media="(prefers-color-scheme: light)" srcset="../resources/screenshots/desktop-tabs-light.png">
  <img src="../resources/screenshots/desktop-tabs-light.png" alt="Flectar Mail with tabs for several conversations, the calendar, contacts, and files">
</picture>

## Conversation windows

On the desktop, double-click a conversation, press **Shift+Enter**, or choose
**Open in new window** from its menu to read it in a window of its own. The
window shows everything the reader does, with the same actions, and stays on
its conversation while you go through the rest of your mail. Opening a
conversation that already has a window brings that window forward. Archiving,
deleting, moving or snoozing the conversation from its window closes it, and
so does **Esc**. Replies and forwards from the window open in a window of their
own. A conversation window opens at the size the last one had.

## Search

The search field finds mail stored on this device. Every word has to match,
in the subject, the sender and recipients, or the text, and a word also finds
the longer words it starts. Put words in quotes to find them as a phrase. When
nothing has every word, the list shows mail with any of them. To start over,
clear the field with the × at its end or with **Esc**.

Operators narrow a search, as in Gmail:

- `from:` and `to:` match a name or address, and `subject:` and `body:` a word
  in that part.
- `is:unread`, `is:starred` and `has:attachment` keep those messages, and
  `filename:pdf` messages with an attachment whose name has that text.
- `in:inbox`, `in:sent`, `in:drafts`, `in:archive`, `in:spam` and `in:trash`
  search one kind of folder. Trash and Spam, with the folders inside them, are
  left out unless a search names them, and `in:anywhere` takes them in too. A
  search started in Trash, Spam or Drafts looks in that folder, and
  `in:anywhere` or another `in:` looks elsewhere.
- `after:2026/01/31` and `before:2026/02/28` keep mail received from the start
  of that day, or before it, in your time zone. `newer_than:7d` and
  `older_than:1y` count back from now in days (`d`), months (`m`) or years
  (`y`).
- `larger:5M` and `smaller:100K` keep mail of at least, or under, that many
  bytes, with `K`, `M` and `G` for thousands, millions and billions.
- `rfc822msgid:` finds the message with that Message-ID, written with or
  without its angle brackets. So does a [link to a message](#links-to-a-message),
  pasted as it is.

`OR` in capitals finds either part, as in `from:ana OR from:ben`, and binds
tighter than the space between parts, so `invoice OR receipt 2026` finds either
word in mail that has 2026. Parentheses group parts, and a dash before a word,
a phrase, an operator or a group leaves out what it matches, as in
`-from:billing` or `-(draft OR old)`. **Search tips** in the menu beside the
search field lists them.

**Find mail from this sender** fills in `from:` with their address, so you can
add more words. It is in the menu of a message in the list, and in the menu
that a click on the sender's name opens above a message. By touch it is only in
the second one.

At the end of the results, **Search on server** asks the servers of the
accounts in view for mail this device doesn't have: mail older than it keeps,
or in folders it doesn't download. Each account's server brings up to 25 such
messages, newest first, with any of its matches here that it passed on the
way, and **Search further** brings the next. The messages come as their
headers, and a message's text when it's opened. The list then shows them with
the results here, in date order, until Flectar Mail quits. IMAP, JMAP, Gmail
and Microsoft Graph accounts can be searched this way, Graph's shared
mailboxes too, but not Exchange Server or POP3 accounts, or mail kept only on
this device. IMAP servers can't look for attachments or file names, so with
`has:attachment` or `filename:` their results also have mail without them.

Microsoft Graph finds words, names, addresses and file names by whole words or
the start of one, so `from:` with letters from the middle of an address finds
nothing more there. It can't look for words and for unread mail, starred mail or
a Message-ID at once, so Flectar Mail checks those in what it finds, and a
search with them can take more than one **Search further**. When `OR` joins one
of them, or a folder, to a word, as in `invoice OR is:unread`, the results also
have mail that matches neither.

**Save search…** in the menu beside the search field keeps the search in the
sidebar, under **Saved searches**, with a name. Its row counts the unread mail
it finds on this device. Opening it runs the search again in the accounts in
view, so new mail that matches shows up in it, and its list works like any
other search. Right-click a saved search, or hold a finger on it on a phone, to
edit its name or what it searches for, move it up or down, or delete it.
Deleting a saved search leaves its mail where it is. With mail profiles, a saved
search can show in one profile or in all of them.

## Checking for mail

Flectar Mail checks every account for new mail on its own: as soon as the
server announces new mail, where it can, and otherwise every 5 minutes, or as
often as **Check for new mail** in Settings → General → System says. To check
now, press F5 for the accounts the mail view shows, or Shift+F5 or the refresh
button beside the search field for every account. On a phone, pull the mail list
down from its top to check the accounts it shows, or choose **Check for new
mail** at the end of the search field's menu to check every account. An
account's menu in the sidebar (right-click, or hold a finger on it on a phone)
checks just that account.

While a check runs for more than a moment, a small spinner turns beside the
account's name in the sidebar; while motion is reduced, it pulses in place. When
the server doesn't accept an account's sign-in, or its checks keep failing for a
minute, a red marker takes its place. Click or tap the marker to see why, with
**Try again** to check right away, or **Sign in again** when the sign-in needs
renewing. After a check you asked for, the marker shows at once. Flectar Mail
keeps trying a failing account on its own, and the marker goes away with the
next check that works. When the sidebar is hidden, as on a phone, a red dot on
the folders button says an account has a problem.

The account's menu also tells when it last checked mail, and so does its card in
Settings → Accounts, together with the account's state and the server's own
words about a failure. A card opens to the account's settings with a click, and
closes the one open before. **Account settings** in the account's menu in the
sidebar opens Settings on that card.

Each account can check at its own pace. In its card in Settings → Accounts,
**Check for new mail** keeps the interval from Settings → General → System, or
checks every minute, 5, 15 or 30 minutes, or every hour, or only when the app
starts and when you ask. **Instant updates** lets an IMAP or JMAP server tell
Flectar Mail of new mail as soon as it arrives. A Gmail account then keeps one
IMAP connection to Gmail that only waits for news of its Inbox, and checks
through Gmail's API within seconds of it; when Gmail's IMAP can't be reached, as
when a Google Workspace admin has turned IMAP off, the account checks at its
interval. On Android and iOS, a Gmail account keeps this connection only while
the app is open in front of you. Mail that Gmail's filters move past the Inbox
still comes in with the next check at the interval. Turned off, the account
checks at its interval, which saves battery and data, and helps with a server
that drops waiting connections. An account that checks only when you ask doesn't
wait for updates either. **Server timeout** sets how long an IMAP, POP3 or JMAP
account waits for a slow server, or a slow connection to it, before it gives up.
Every wait grows alike, from connecting and signing in to downloading
attachments, and a change takes effect at once.

An IMAP, JMAP or Gmail account downloads its messages in the background, as
far back as its **Mail history** goes, so they open at once and without a
connection. **Download** in the account's card changes what comes ahead of time.
**Headers only** leaves each message on the server until you open it,
**Messages** is where every account starts, and **Messages and attachments**
also downloads attachments up to 25 MB, one at a time, so they open offline
too. Larger ones download when you open them, and each device keeps its own
choice. Google limits how much an app may ask of a Gmail account in a minute,
so a Gmail account downloads with at most a third of that and leaves the rest
for opening mail and for your other devices. A large mailbox can take some
hours the first time.

On a metered connection, such as mobile data or a hotspot, downloading ahead of
time can wait. With **Pause downloads** on in Settings → Network, accounts
still check for new mail, and messages and attachments download when you open
them until the connection isn't metered anymore. Each device keeps its own
choice. Windows tells from the connection's data plan, macOS and iOS from
cellular data, a hotspot or Low Data Mode, Android and HarmonyOS from mobile
data or a network marked as metered, and Linux from the desktop portal or
NetworkManager.

When a computer wakes from sleep, or the network comes back or changes to
another one, accounts check their connection within seconds, look for new mail
and send what waited for the network. Calendars, contacts, files and Flectar
Mail Sync do the same. With many accounts, a few go at once and the others
follow within half a minute. A phone does this when Flectar Mail comes back to
the front after a minute or more, and on Android and iOS also when the network
changes while it is there. Accounts that check only when asked still wait for
you. Where the system doesn't report its network, accounts find out by
themselves at their next check.

A server can ask Flectar Mail to slow down, when an account has too many
connections open or makes too many requests, or while another app is using a
POP3 mailbox. Flectar Mail then waits before it asks that server again, for as
long as the server said, or else for a minute that grows while the server keeps
asking, up to an hour, and a little longer or shorter for each account so they
don't all return at once. The account shows **Waiting for the server** with the
time it checks again, and a marker beside its name explains why. **Try now**
checks at once, unless the server named its wait, as Gmail and Exchange often
do. Asking again early would only make that wait longer. Changes you make
meanwhile wait too and go to the server once it's ready. When an IMAP server
turns down a connection for having too many open, Flectar Mail opens one fewer
for downloading in the background from then on. When many accounts start
together, they take turns connecting, and a few at a time download their older
mail. When a server refuses an account's sign-in, as after its password
changed somewhere else, downloading in the background tries again only after 5
minutes, then twice as long each time up to 5 hours, and one connection at a
time, since servers lock accounts or block addresses that keep failing to sign
in. Signing in again, or opening a message, tries at once.

## Server settings for new accounts

When you type the address of a new IMAP, POP3 or JMAP account, Flectar Mail
looks up its servers. It asks the address's domain for its own configuration
file, over HTTPS first and then over plain HTTP, and otherwise looks the domain
up in the public provider database at autoconfig.thunderbird.net. When neither
knows the domain, it asks your device's DNS which server takes the domain's
mail, and looks up the provider of that server the same way. That step is
skipped while a proxy is set, because DNS questions can't go through one. Only
the domain is sent, never the whole address. Servers it finds fill in the form
as long as you haven't changed them, and the form says where they came from.
Settings that came over plain HTTP or through DNS could have been changed on
the way, so **Connect account** waits until you check the server names and tick
**I checked these servers and trust them**. Your other accounts on the same domain, and
Gmail's servers for a Gmail address, fill in the form without a lookup.

Adding a CalDAV calendar or connecting CardDAV contacts to one of these accounts
fills in the server address the same way. The provider's configuration file
comes first, then the domain's CalDAV or CardDAV records in DNS (RFC 6764), and
then the domain's own `/.well-known/caldav` or `/.well-known/carddav` address
over HTTPS. Only servers that use TLS are filled in, and the DNS step is skipped
while a proxy is set. A DNS record that points to a server outside the
address's domain could have been forged, so **Connect** waits until you tick
**I checked this server and trust it**. Google and Microsoft accounts reach
their own calendars and contacts through their sign-in, so their CalDAV and
CardDAV dialogs stay empty.

## Editing an account

**Edit**, the pencil on an IMAP, POP3 or JMAP account's card in Settings →
Accounts, opens the form the account was added with. Leaving the password empty
keeps the saved one, as an empty SMTP password does. An account that shows
**Sign-in required** is the exception, since its server refused the saved
password or this device has none yet, as after a restore. The form then asks
for the password, and **Sign in again** opens it that way. Flectar Mail signs in
to the servers with the new settings before it saves them. The address stays as
it is, because another address is another account. Other addresses an account
sends from go on its **Signatures** tab, as
[Sender addresses](#sender-addresses) describes.

## Certificates issued for other names

Some providers serve their own certificate for every domain they host, so a
school's or company's mail server presents a certificate for the provider's
name instead of its own. Flectar Mail refuses such a server by default, as
someone impersonating it would look the same. When connecting fails only for
that reason, the account form shows the names the certificate is issued for,
its organization, issuer, validity, SHA-256 fingerprint and a certification
path, with a warning. Flectar Mail builds that path from the roots that come
with the app and the account's imported certificates, and says which of them it
ends at, or that the rest of the path couldn't be shown. The system's own check
may have used another path. The focus starts on **Don't trust**, which leaves
it untrusted, and **Trust this certificate** accepts it for that server and
port. The other checks still apply, so the certificate has to come from an
authority the device trusts or from a certificate imported for the account, and
be within its validity period.

Each trusted certificate is listed in the account's form, where **Remove**
takes it back. A trusted certificate covers one server and port. The warning
also names the account's other server, and when that server presents the same
certificate, trusting it once covers both. When the server presents another
certificate later, such as a renewed one, the account stops connecting and says
the certificate changed. Providers renew certificates every few months, and
each renewed certificate has to be trusted again the same way. Saving the
account's form shows the new certificate beside the trusted one, with any
difference in names, organization or issuer marked, and it's trusted only from
there. Flectar Mail Sync takes trusted certificates to your other devices.

## Servers that offer only older encryption

A few providers' servers, such as Sina's, still offer only an older kind of
encryption, DHE key exchange, which current standards no longer allow because
a client usually can't check the parameters a server sends. Flectar Mail
doesn't offer it by default, so such a server can't connect at first. When
you set up the account, or save its settings, and a server turns down all the
encryption Flectar Mail offers, it asks the server once more, before signing
in, whether it offers DHE with parameters Flectar Mail has checked in
advance. If it does, the account form explains this and offers **Allow for
this server**. **Cancel** leaves it off.

An allowed server gets DHE after everything else Flectar Mail offers, so it
moves to current encryption by itself once the server supports it. The
server's certificate is checked as for any other server, and DHE is used only
with the parameters checked in advance: if the server's parameters change, the
account stops connecting and says so. Each allowed server is listed in the
account's form, where **Remove** takes it back. It covers one server and port,
so the incoming and SMTP servers are asked about one by one. Flectar Mail Sync
takes allowed servers to your other devices.

## Advanced account settings

When you add or edit an IMAP or POP3 account, **Advanced settings** at the end
of the form holds what few accounts need. It opens on its own for an account
that uses any of it.

Turning off **Send mail** sets up an account that only receives mail, with no
SMTP server. It isn't offered as a sender, replies to its mail start from an
account that sends, and it's never asked for read receipts. Its answers to
invitations stay in its calendar without a reply by mail, it can't invite
anyone, and it leaves a mailing list only through the list's web page.

**IMAP sign-in**, **POP3 sign-in** and **SMTP sign-in** choose how Flectar Mail
signs in to each server. **Automatic** uses SASL PLAIN where the server offers
it and the plain login command otherwise, or when PLAIN fails. **PLAIN** and
**LOGIN** (**USER/PASS** for POP3) use only that way, for a server that offers
one it can't handle. Over an unencrypted connection, a password goes out only
in a way the server offers. **No sign-in** sends through an SMTP server that
takes mail from its own network without one.

An SMTP server that signs in with another username, such as your provider's or
company's relay, takes it in **SMTP username**, with its own **SMTP password**,
which stays in the system keyring like the account's. Without one, the SMTP
server signs in with the account's password.

## Special folders

An IMAP account keeps sent mail, drafts, deleted mail, spam and archived mail
in the folders its server marks for each (RFC 6154), or else in the ones named
for them, such as Sent or Trash. Where those aren't the right ones, as on a
server that marks none or names them in another language, **Special folders**
in the account's card in Settings → Accounts chooses others. **Sent**,
**Drafts**, **Trash**, **Spam** and **Archive** each go to the folder chosen
for them. The first choice, **Automatic**, keeps the server's folder, and reads
**No folder** where the server has none. A folder holds one of them at a time,
so choosing it for another frees it from the first.

From then on, sent mail and drafts are saved in the chosen folders, and **Move
to spam**, deleting and archiving move mail into them. The sidebar shows them
under the names of what they hold. A chosen folder renamed in Flectar Mail keeps
its place, one deleted gives it back to the server's folder, and with
**Subscribed folders only** a chosen folder is listed though you haven't
subscribed to it. Flectar Mail Sync takes the choices to your other devices.

## Choosing folders

Folders an account never uses, such as one for notes or an old archive, can
leave the sidebar. **Hide folder** in a folder's menu in the sidebar hides it,
with the folders in it, and **Folders** in the account's card in Settings →
Accounts lists every folder with a switch to show or hide it. A hidden folder
also leaves the **Move to** list, and its mail still downloads and turns up in
searches. The Inbox and the folders for sent mail, drafts and the like always
show. A hidden folder renamed in Flectar Mail stays hidden, and Flectar Mail
Sync hides it on your other devices too. This works for IMAP, JMAP and POP3
accounts.

A Gmail account's labels show as Gmail's own label list shows them, which
**Show in label list** in Gmail's settings sets. A label Gmail hides waits under
**More**, after the account's other labels, and opening **More** lists it below.
One Gmail shows only while it has unread mail waits there while it has none.
**Hide label** and **Show label** in a label's menu change it in Gmail too, so
Gmail on the web and your other devices follow.

**Folders** also chooses how archived mail is filed: all in the Archive, or in a
folder inside it for each year (`2026`), or for each month inside its year
(`2026/2026-06`), by the date the mail list shows for it, in this device's time
zone. Folders you have already are used, and missing ones are made on the server
when the first message for them is archived. Without a connection the message
waits in the Archive until then. If the server refuses the folder, it stays
there, and **Folders** says why. The Archive also lists the mail in these
folders. A message whose date is before 1980, or more than a day after it
arrived, goes by the day it arrived. Rules file mail the same way, but those
that run on the server itself archive it without folders by date. Gmail has no
such choice, as archiving there only takes the Inbox label off.

An IMAP or JMAP account can also leave folders out of what this device syncs,
such as a large archive. Turn off a folder's **Sync** switch in **Folders**, and
its mail stops downloading in the background, while the mail already here
stays. Opening the folder checks it then, and so does checking for new mail
while it's open. That also brings its older mail, as far as **Mail history**
goes. Mail that's in a synced folder too keeps syncing. The Inbox, Sent, Drafts
and Scheduled always sync, and each device keeps its own choice.

## Mailboxes in the sidebar

**Add to Favorites** in the menu of a folder or a Gmail label keeps it at the
top of the sidebar, above **All accounts**. With several accounts, the row says
which one it's in. It stays in its account too. The number on a favorite counts
its own unread mail, without that of the folders or labels in it. **Move up**
and **Move down** in a favorite's menu put favorites in any order, and **Remove
from Favorites** takes one off the list. With a mouse, you can also drag a
favorite to another place, or drag any other folder or Gmail label in between.
Flectar Mail Sync takes favorites to your other devices, except folders of mail
kept on this device.

On a computer, drag the sidebar's edge to change its width. Mail,
Calendar, Contacts and Files share the width, and it's the same the next time
you open the app. Double-click the edge to go back to the usual width. With the
keyboard, press **Tab** until the edge is highlighted, then use the left and
right arrow keys.

Starred, Snoozed, Sent, Scheduled, Archive, Spam, Trash and Drafts each show in
the sidebar when you choose. **Show in sidebar** in a mailbox's menu offers
**Always**, **If not empty**, which shows it only while it holds mail, and
**Under More**, which keeps it under a **More** row after the other mailboxes,
shut until you open it. Starred also offers **Never**, as its mail is in its
folders too. **Sidebar** in Settings → General → Appearance lists every mailbox
with its choice, and brings Starred back. A choice applies to the mailbox in
every account and in All accounts, and Flectar Mail Sync takes it to your other
devices.

Snoozed and Scheduled show only while they hold mail, and the others always,
until you choose otherwise. Sent holds mail from an account's first days, so it
offers no **If not empty**. The Inbox always shows, and so does the mailbox you
have open, below **More** when it's under it. A mailbox with folders in it keeps
its row while it's empty. Archive also counts older mail that is only on the
server. With JMAP and Exchange it can't tell when all of that mail is read, and
counts as empty if there is no other.

The **Categories** section holds Important, Other and the app's own categories.
To hide it, turn off **Show the Categories section** in Settings → General →
Appearance → Sidebar. Only the sidebar changes. Mail stays in its categories,
and rules go on filing it there. **Find folder or label** still finds the app's
own categories, but not Important and Other. To open those two, show the section
again. The choice goes to your other devices with Flectar Mail Sync.

Starred, Sent and labels leave out mail in Trash and Spam, and in the folders
inside them, such as one that was deleted as a whole. Such a folder still shows
its mail when you open it. An archive or another mailbox inside Trash isn't left
out, nor are the folders in it.

With more than one account, the **Accounts** heading has a button beside **Add
account** that collapses every account while any is expanded, and expands them
all when every account is collapsed. Its tooltip reads **Collapse all accounts**
or **Expand all accounts**. Expanding brings back each account's previous labels
and **More** rows. A new account starts expanded.

The arrow beside a folder or label with others in it opens and closes it. Where
the sidebar stands beside the list, so does a double click on its row. The next
start shows the accounts, folders and sections expanded or collapsed as you left
them on this device.

A collapsed account shows the sum of its folders' unread counts, except for
Starred and Drafts. To leave out Spam and Trash too, turn off **Include Spam and
Trash in account unread counts** in Settings → General → Appearance → Sidebar.
This also leaves out conversations whose only unread mail is in Spam or Trash.
Folders inside Spam and Trash are left out with them. Each folder keeps its own
count when you expand the account. The choice syncs across devices and is
included in account backups.

Mail dragged from the list to a mailbox, folder or label in the sidebar goes
there. Held for a second over a closed row, such as **More**, an account, or a
folder or label with others in it, the mail opens the row, so it can go to one
inside. Let go where it can't go, and the rows it opened close again. Held near
the top or bottom of the sidebar, the mail scrolls it to the mailboxes out of
view.

Moving a conversation out of a folder, by dragging or with **Move to**, takes
the messages it has in that folder. Its messages in other folders, such as your
replies in Sent, stay where they are. From a search, a label or Starred, all of
the conversation moves, except your sent replies and what is in Trash or Spam.
**Copy to** another folder of the same account takes the same messages.

## Sender addresses

An account can send from more addresses than the one it signs in with. Gmail's
send-as addresses and a JMAP server's identities come from the provider, and for
other servers you add the aliases they let you send from on the **Signatures**
tab of the account's card in Settings → Accounts, which also chooses the one new
messages start from. In the composer, the **From** menu lists your accounts and
then the chosen account's addresses. An account keeps up to 1,000. Past ten, the
menu's **Choose another address…** and Settings' **Default sender identity**
open a picker that finds an address by its name or address as you type, and
Settings lists 50 at a time with a search for the others.

Recipients see a name next to the address your mail comes from. Your sign-in
address takes the one your provider gives, such as your Google account's name.
To send with another, choose **Edit** next to the address on the **Signatures**
tab and type it. Leave the field empty to use your provider's again. Flectar
Mail Sync takes the name you choose to your other devices. The account's name in
lists and the names of your other addresses stay as they are. Outlook, Microsoft
365 and Exchange accounts don't offer this, since Microsoft sends their mail
with the name on your Microsoft account or the one your organization gives you.

New messages start from the account whose mailbox, folder or label you're
viewing. In a view across accounts, such as the unified Inbox or a profile, they
start from the account you last wrote from while the view shows it. To start
every new message from one account, choose it under **Send new messages from**
in Settings → General → Composing, and each device keeps its own choice. Replies
and forwards go from the address the message reached either way.

## Microsoft Graph mail

New Outlook accounts [sign in with Microsoft Graph](install.md#signing-in-to-gmail-and-outlook).
Flectar checks each folder for changes. It searches on this device, so
results depend on the mail history and bodies you've downloaded, and **Search
on server** at the end of the results [finds the rest](#search). Graph
downloads each message with all its attachments. With **Messages** selected,
messages with attachments wait until you open them. Choose **Messages and
attachments** to download whole messages up to 25 MiB ahead of time. Drafts
you compose stay on this device until you send. You can move mail between
folders in the mailbox, but you can't import messages or copy them from
another account into a Graph mailbox.

If you already use IMAP with a Microsoft sign-in, Flectar keeps reading mail
over IMAP. When Microsoft refuses SMTP sign-in with `535 5.7.139`, Flectar
tries [sending through Graph](https://learn.microsoft.com/en-us/graph/api/user-sendmail?view=graph-rest-1.0).
If Microsoft requires permission, choose **Allow** and finish signing in to
send the waiting messages. Closing the request leaves unsent mail in Drafts.
Scheduled messages stay in Scheduled. Choose **Send now** to reopen the request.

Direct sends use `Mail.Send`. Uploading large attachments to a temporary
draft also needs `Mail.ReadWrite`. After a successful Graph send, Flectar
remembers that choice for this account on this device. Shared IMAP mailboxes
and read receipts still use SMTP. Your organization must allow the app to
use Graph, and IMAP must still be available to receive mail.

For large files, Flectar can [upload attachments to a temporary draft](https://learn.microsoft.com/en-us/graph/outlook-large-attachments)
before sending. Microsoft documents a limitation with large uploads in
shared mailboxes. Signed and encrypted messages must fit in a single request
so their contents stay protected. If the complete signed or encrypted message
exceeds 3 MiB, reduce the attachments or share a link instead.

## Shared mailboxes

A work or school Outlook account can open the Microsoft 365 shared mailboxes
your organization shares with it, such as a team's address. Choose **Add…**
next to **Shared mailboxes** on the account's card in Settings → Accounts, or
**Add shared mailbox…** in the account's menu in the sidebar, and type the
shared mailbox's address. It opens with the Outlook account's sign-in and
gets a card and a place in the sidebar like any other account. With Graph,
Microsoft may ask you to allow `Mail.ReadWrite.Shared` and `Mail.Send.Shared`
when you add a shared mailbox. Personal Microsoft accounts, such as
Outlook.com ones, have no shared mailboxes.

Opening the mailbox takes Full Access to it, which the Microsoft 365 admin
center calls Read and manage. To send as the mailbox, ask for Send As.
Graph also supports Send on Behalf, which shows your name to recipients. New
permissions can take up to an hour to apply. Full Access given to a
mail-enabled security group you're in works too. Type the mailbox's main
address, as an alias doesn't open it.

With Graph, [Microsoft normally files the sent copy](https://learn.microsoft.com/en-us/graph/outlook-send-mail-from-other-user#sent-items-behavior)
in the shared mailbox's Sent Items. With IMAP and SMTP, Microsoft keeps a
copy in the Outlook account's Sent Items and Flectar Mail files one in the
shared mailbox's Sent folder. If SMTP refuses to send as the shared mailbox,
Flectar Mail holds its other outgoing mail for an hour to give new permissions
time to apply.

A Microsoft 365 shared mailbox opens for mail only. Its calendar, Teams
meetings, automatic replies and OneDrive storage aren't available in Flectar
Mail, as Microsoft would reach the Outlook account's own instead. Set its
automatic replies in Outlook on the web, after opening it with **Open another
mailbox**. Rules made for it sort its mail on this device, and Outlook doesn't
run them.

Others use a shared mailbox too, so what Flectar Mail does by itself in all
your accounts leaves it alone. [Rules](#rules) for all accounts don't sort its
mail, mail from [senders you block](#blocking-senders) stays in its inbox, and
**Clean up** doesn't empty its Trash and Junk.

When the Outlook account needs to sign in again, so do its shared mailboxes.
**Reconnect** on either card signs in the Outlook account, and the shared
mailboxes go on with it. Removing the Outlook account removes its shared
mailboxes from the device too. Flectar Mail Sync takes them to your other
devices, where they open once the Outlook account is signed in there.

### JMAP shared mailboxes

A JMAP server can share other mail accounts with yours, such as a team's
address that Stalwart shares with the members of a group, or some folders of
another person's mail. Flectar Mail adds them by itself: each time it reads the
JMAP account's session from the server, every mailbox shared with it gets a
card and a place in the sidebar like any other account, and one the server no
longer shares, or deleted, goes with its mail on this device. A new share shows
at one of the account's next checks of its mail, as Flectar Mail reads the
session again whenever the server says it changed, and after 15 minutes
otherwise. The mailbox opens with the JMAP account's password and keeps none of
its own, and its mail, folders and sent mail stay apart from the account's own.
It takes the address the server lets you send from there, or else the name the
server gives it.

The server decides what you can do in each folder of a shared mailbox, and
Flectar Mail offers only that. Where a folder lets you read its mail and no
more, you can still copy a message elsewhere, reply to it and forward it, and
dragging it to another folder makes a copy. When you select several messages,
an action changes the ones that allow it and a notice says that others stayed
as they were. A shared mailbox in which you can only read shows **Read-only**
on its card. Opening a message marks it read only where the server lets you
mark it, and some servers keep one read state for everyone who shares the
folder.

When the server doesn't let you send from a shared mailbox, it isn't among the
sender addresses. Replies to its mail go from the account the mail was
addressed to, or else from the account the mailbox opens with.

Calendars and address books shared along with the mail open with the mailbox.
Its events show in the calendar and its contacts among yours. They go from this
device once they're no longer shared, but for new events and contacts, and
changes, that never reached the server, which stay on this device. Drafts that
never reached the server, and messages still waiting to be sent, move to the
Drafts of the account the mailbox opened with, and nothing sends them by itself.
**Calendars** and **Address books** on the mailbox's card choose which ones
sync. Some servers, such as Stalwart, keep another person's calendars and
address books, and a team's address book, turned off until you turn them on
there. While the JMAP account syncs one of the mailbox's calendars over CalDAV,
the mailbox syncs none of them itself, until you remove that CalDAV server or
choose **Switch to JMAP** for it. The same goes for its address books and
CardDAV. [Calendars shared without any mail](#calendar-contacts-and-files) show
beside your own. Address books shared without any don't open yet.

The server decides what you can change in a shared mailbox's calendars too, and
their meetings belong to whoever the mailbox belongs to. When you invite people
to a new event there, the server invites them in that person's name, and when
you answer an invitation there, you answer for that person. Both take the right
to change every event in the calendar. With the right to change only your own,
you can add events without guests, though some servers, such as Cyrus, take none
then. An event its owner keeps private shows as **Private event** with its time
alone.

The card of an invitation in a shared mailbox says so when you can't answer it
for the mailbox. That's also the case when its organizer wouldn't hear of the
answer, as the server doesn't send it and you may not send mail from the
mailbox. An invitation to you is checked against your own events, and one to a
shared mailbox against the events in its calendars. New events go to a calendar
of your own unless you choose another or make one from a message in the mailbox.

A shared mailbox you remove isn't added again by itself. To bring it back,
choose **Add…** next to **Shared mailboxes** on the JMAP account's card, or
**Add shared mailbox…** in its menu in the sidebar, and type its address or
the name the server gives it. When the server shares no such mailbox, Flectar
Mail lists the ones it does share.

**Edit** on the shared mailbox's card edits the JMAP account it opens with: a
new password or server there goes for the shared mailboxes too. Removing the
JMAP account removes its shared mailboxes from the device, and Flectar Mail Sync
takes them to your other devices, where they open once the JMAP account has its
password there.

## Automatic Cc and Bcc

Every message you write from an account can start with copies to the same
addresses, such as a colleague in Cc or your archive in Bcc. Set them under
**Automatic Cc and Bcc** on the **Signatures** tab of the account's card in
Settings → Accounts. **Edit** on a sender address adds copies of its own, and an
address a JMAP server gives also gets the Bcc the server keeps for it (RFC
8621).

New messages, replies, replies to all and forwards start with the copies, in Cc
and Bcc, where you see them and can take them out before sending. An address the
message already goes to isn't added again. Choosing another sender swaps the
copies for that sender's and keeps the addresses you typed, while a draft you
open again keeps the ones it had. Read receipts, answers to invitations and
other mail Flectar Mail sends for you get none. Flectar Mail Sync takes the
copies to your other devices.

## New-mail notifications

Flectar Mail lets you know when new mail reaches your Inbox while it's running,
and on Android and iOS when it checks in the background: one notification per
message, with its sender and subject. When more than three messages reach one
account at once, a single notification sums them up. Choose which mail notifies
with **Desktop notifications** in Settings → Notifications (**New mail
notifications** on Android and iOS): **Important mail**, the default, leaves out
newsletters and other automated mail, **All new mail** includes it, and **Off**
turns notifications off. On a computer, mail that came in while Flectar Mail
wasn't running waits quietly in the Inbox, and mail that reaches the inbox
you're looking at simply appears in the list.

An account or shared mailbox can stay quiet while the others notify you. Turn
off **New mail notifications** in its card in Settings → Accounts. Its mail still
arrives and counts in the sidebar, but not on the app icon. What it already
showed goes away, and turning it on again doesn't bring back older mail. Each
device keeps its own choice, and event reminders aren't affected.

Click a notification to open its conversation, or use its buttons to mark the
message as read or move it to the archive, or to the trash for accounts without
an archive, without opening the window. On a computer, turn on **Open in a new
window** in Settings → Notifications to open the conversation in its own window.
With **Conversation view** off, only the notified message opens. A summary of
several messages still opens the Inbox.

A notification goes away by itself once its message is read, leaves the Inbox,
is snoozed, or is deleted, here or on another device. Only mail from people
plays a sound, once per batch. Turn it off with **Notification sounds** in
Settings → Notifications. To keep getting notifications with the window closed,
turn on **Keep running in the background** in Settings → General → System.

**Ignore conversation**, in a message's **More** menu, in the menu of a row of
the list and in the **More** menu for several checked messages, keeps a
conversation you don't follow quiet. **Ignore replies to this message** does the
same for one branch of a conversation, the mail that answers the message shown.
The notice that follows offers **Undo**, and the same menus end it later. The
list marks an ignored conversation **Ignored**.

- New mail in it arrives read, shows no notification and doesn't count as new.
  It stays in its folder, and that holds in every folder, also one that a filter
  on the server sorts mail into.
- Replies are recognized by the messages they answer, so one with a new subject
  is ignored too. So is one that comes after you deleted the conversation for
  good, if it names a message that was here.
- Mail that was already there and unread stays unread.
- In a shared mailbox, new mail in an ignored conversation is quiet but stays
  unread, as other people read that mailbox too. It also stays unread in a
  folder where you may not mark mail as read.

Flectar Mail keeps the choice for each account on this device. With JMAP, and on
IMAP servers that let mail programs add keywords, it also sets the keyword
`$muted` (RFC 9979) on the conversation's mail on the server. What you ignore in
another program that uses the keyword is then ignored here, and the other way
round, for recent mail. Such a server may itself archive, delete or mark as read
the mail that comes into a muted conversation. A conversation that another
program marks as followed (`$followed`) isn't quiet while it is, except for the
replies to a message that you ignore with **Ignore replies to this message**.
The choice stays on this device alone with Gmail, Microsoft accounts, Exchange
and POP3, on other IMAP servers, and for shared mailboxes.

macOS asks for permission the first time Flectar Mail has a notification to
show. If notifications are turned off for Flectar Mail in the system's settings,
Settings → Notifications says so, and on Windows and macOS its **Open system
settings** button goes straight there. On Linux, the desktop's notification
server shows them, or the notification portal in the Flatpak, where the desktop
also decides whether they play a sound.

On Android, Flectar Mail asks for permission once an account is set up, as
Android 13 and later want apps to. It checks for new mail about every 15
minutes in the background, which also tells you about mail that came in while
the app was closed, and less often while the phone is idle. Android pauses the
checks while Battery Saver is on or while Flectar Mail is restricted in the
background, which Settings → Notifications says, with a way to its settings.
Mail that may play the sound arrives in the **New mail** channel and the rest in
**New mail without sound**, which you can each change in Android's settings.

On iOS, Flectar Mail asks for permission once an account is set up. It checks
for new mail in the background when iOS lets it, which also tells you about mail
that came in while the app was closed. iOS decides how often from how you use
the app, so a notification can come well after its mail. It doesn't check while
Low Power Mode is on or Background App Refresh is off for Flectar Mail, and it
may not until you open the app again after closing it in the app switcher.
Settings → Notifications says when iOS isn't checking. Archiving or deleting
from a notification asks you to unlock the device first.

The app icon shows how many unread messages are in the Inbox, counting the
same mail as notifications: Important mail, or every message with **All new
mail**, in the accounts that notify you. The number stays until the mail is
read, here or on another device; turn it off with **Unread count on the app
icon** in Settings → Notifications. macOS shows it on the Dock and iOS on the
Home Screen icon when badges are allowed for Flectar Mail in its notification
settings, Windows on the taskbar button, and Linux on docks that show counts,
such as KDE Plasma's, Ubuntu Dock and Dash to Dock, elementary OS's and Plank.
With **Show tray icon** on, the tray icon shows the count too on Windows and
Linux, so it stays in sight while the window is closed. Pointing at the tray
icon shows the number as well, except in GNOME, whose top bar has no tooltips.

## Event reminders

Flectar Mail reminds you of events before they start, on Windows, macOS,
Android and iOS even when it isn't running and on Linux while it is, with a
notification that says when the event is and where. **Join** opens the event's
online meeting, when it has one, **Snooze** shows the reminder again a few
minutes later, and **Dismiss** takes it away. Click the reminder to see the
event in the calendar. A reminder goes away by itself once the event ends, is
moved, cancelled or deleted, or you decline it.
When Flectar Mail starts after a reminder was due, it still shows it until the
event ends.

Events from Google, Microsoft, CalDAV and JMAP calendars remind you when their
calendar says, so the reminders you set in their own apps work here too. In your
own Outlook, CalDAV and JMAP calendars, a reminder you dismiss or snooze is
dismissed or snoozed on your other devices and in the calendar's other apps too,
and one dismissed or snoozed in another app follows here where the calendar
keeps track of that. In Google calendars, and in the calendars someone shares
with you, each device keeps its own. Events you make in Flectar Mail, and
invitations from mail that only Flectar Mail keeps, use the **Default
reminders** in Settings → Notifications: 15 minutes before the event unless you
change them, and none for all-day events. An event you make in a Google,
Microsoft, CalDAV or JMAP calendar takes them along, so the calendar's other
apps remind you too.

To change an event's reminders, open it in the calendar and choose them under
**Reminders**, up to five, or one in an Outlook calendar. They apply to every
event of a repeating series, and an event on a calendar server keeps them
there, so your other devices remind you at the same times. In a team's calendar
an event has the same reminders for all members. Reminders another app set for a
fixed time or for when the event ends stay as they are, and events in a calendar
you can only read keep theirs, unless it's a JMAP calendar that lets you change
your own reminders there. Those in a [calendar you subscribed
to](#calendar-contacts-and-files) stay off until you turn on **Show the
reminders in this calendar** for it in Settings.

**Snooze for** sets how long a snoozed reminder waits, 5 minutes by default.
Reminders play a sound, once when several show together, which **Reminder
sound** turns off, and **Event reminders** turns them all off. On Windows and
most Linux desktops a reminder stays on screen until you answer it. On macOS it
does when Flectar Mail's notifications use the **Alerts** style in System
Settings → Notifications. On Android it pops up at the top of the screen, in
the **Event reminders** channel when it may play the sound and in **Event
reminders without sound** otherwise, which you can each change in Android's
settings. Flectar Mail checks your calendars in the background about every 15
minutes, and less often while the phone is idle, so an event added, moved or
cancelled on another device reminds you as it now is. While Android restricts
Flectar Mail in the background, reminders come only while the app is open. On
iOS a reminder stays on screen when Flectar Mail's **Banner Style** is
**Persistent** in iOS Settings → Notifications. Flectar Mail schedules its next
56 reminders with iOS, which shows each at its time even while the app is
closed. It checks your calendars when iOS lets it, as it checks for new mail, so
an event added, moved or cancelled on another device reminds you as it now is
once it has checked. While Low Power Mode is on or Background App Refresh is off
for Flectar Mail, the reminders it scheduled still come, and the rest wait until
you open the app. On Windows and macOS, Flectar Mail schedules its next 56
reminders with the system, which shows each at its time even after you quit the
app, and answering one then starts Flectar Mail to carry out your answer. The
system shows them as they were when Flectar Mail last ran, so an event added,
moved or cancelled on another device after you quit reminds you as it now is
once the app runs again. If Windows can't show a reminder at its time, as when
the computer is off, Flectar Mail shows it once it runs, until the event ends.
On Linux, to get reminders with the window closed, turn on **Keep running in
the background** in Settings → General → System.

## Profiles and account colors

Group related accounts into named profiles such as Work or Personal, then give
each profile its own color. Create a profile from the profile menu at the start
of the tab bar, or in Settings → Accounts → Profiles, and check the accounts
that belong to it. Choose a profile in that menu to focus the mail view on its
accounts: the unified inbox, search, counts, and sidebar show only their mail,
while your tabs stay the same. **All accounts** shows everything again.

Each account can also have a name of its own, such as Office or Shop. Type it
in **Account name** under the account in Settings → Accounts. The sidebar, the
unified inbox and every list of accounts then show it instead of the address,
and it never appears on the mail you send.

You can also override an individual account's color and show the effective
color along the left edge of every message. The markers make accounts easy to
tell apart while working in the unified inbox; the example below uses purple
for Work and orange for Support.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../resources/screenshots/desktop-profiles-dark.png">
  <source media="(prefers-color-scheme: light)" srcset="../resources/screenshots/desktop-profiles-light.png">
  <img src="../resources/screenshots/desktop-profiles-light.png" alt="Flectar Mail unified inbox with purple and orange profile color markers">
</picture>

## Appearance

Choose the workspace that fits the way you handle email. Keep the detailed
three-pane layout, switch to a streamlined minimal view, choose a light or dark
theme, select a built-in color palette or create a custom one, and show or hide
sender avatars. You can also give the app icon a different color: on the
taskbar or Dock, in the system tray, in the Linux app launcher, and on Android
and iOS home screens. On Windows, Flectar Mail's Start menu shortcut, taskbar
pins and desktop shortcuts change color with it. On macOS, the color shows in the
Dock, the app switcher and the menu bar while Flectar Mail is running.
Notifications and the Finder keep the default icon.

The full workspace keeps your folders, message list, and selected email visible
together. The minimal layout reduces visual noise and gives each part of your
inbox more room when you need it.

Message appearance can follow the app theme or stay light or dark independently.
It uses your selected color palette for HTML, plain text, and Reader mode.
**Original** shows every message in its sender's colors, on white where the
sender chose no background, also while the app is dark.

Formatted mail follows the sender's reading direction and alignment. When
the sender asks for automatic direction, a paragraph or table cell can
start on either side. An isolated name or link keeps its punctuation
together, and right-to-left lists put bullets and numbers on the right.

When a selection crosses from Arabic into English, the highlight can split
into two areas on the same line. Copy keeps the letters in reading order.
On the desktop, **Copy formatted selection** also keeps bold and the other
marks, links, lists, tables, headings and quotes, and the direction of each
paragraph and isolated phrase, in the HTML it puts on the clipboard.

Plain-text mail written as format=flowed (RFC 3676) shows each paragraph as
one, wrapping with the window rather than at the sender's line length. Mail
downloaded before this was supported reads its text again when it's opened.
Each plain-text paragraph follows its own reading direction. An Arabic reply
can start on the right and the English text it quotes on the left. Each
quote level has a colored bar on the side where that quote starts.
Plain-text mail links web and email addresses and sets the signature apart. **Plain
text in a fixed-width font** in Settings → General → Reading keeps the columns
senders lined up. It's on by default on the desktop and off on phones, and each
device keeps its own choice.

**Show messages as** in Settings → General → Reading chooses how messages open,
as their senders formatted them, in Reader mode, or as plain text. Plain text
shows the text a sender wrote beside the HTML, or else the HTML's text. **View
plain text** in a message's menu switches one message, and **Show formatted
message** switches it back. A reply to a message shown as plain text quotes
its text as it was written, quote marks included.

A message's files show in one line of cards with their type and size, and a
button shows the rest. **Attachments** in Settings → General → Reading puts them
below the message, the default, or above it. The choice goes to your other
devices with Flectar Mail Sync. A digital signature that is the only file always
stays below, and beside other files it comes last. Click a card to preview the
file, or to save one that has no preview. Right-click it, or press the menu key
or Shift+F10, to open the file in another program, preview it or save it.
**Save all** puts all of the message's files in a folder you pick. It replaces
nothing there, so a file whose name is taken gets a number. The computer apps
have **Open** and **Save all**, phones don't yet.

**Open** is there for documents, tables, slides, pictures, sound and film. The
end of the file's name decides, whatever type the message gives it, and on Linux
the contents have to fit as well. Programs, scripts, web pages, archives and
Office files made for macros can only be saved. The other program gets a
read-only copy, which the app deletes after a day, so save your changes
somewhere else.

A message that doesn't say which text encoding it is in is read in the one its
letters show, and so are its sender and its subject. One that names the wrong
encoding shows other letters in place of the accented ones. **Repair text
encoding** in its menu reads it again by its letters alone and keeps the result,
so the list, search, replies and translations have it too.
**Undo text encoding repair** in the same place takes that back. The menu has
the entry only where a repair could change something, and it needs a connection
when the original message isn't on the device.

To temporarily show the sender's original colors, use the contrast icon between
Find and Reader mode in the desktop message toolbar, or choose **Show original
colors** from the message's three-dot menu on any screen size. If Message
appearance is set to **Original**, both show the message in the app's colors
instead. The next message opens as the setting says.

A message's subject can be selected and copied like its text, and right-clicking
it offers **Copy** for the whole subject. Right-click the sender for **Copy email
address** or **Copy name and email address**, and click the sender to see whom
the message went to, where every address can be selected and copied too.

Turn on **Reduce motion** in Settings → General → Appearance, or leave it on
System to follow Animation effects on Windows, Reduce motion on macOS and iOS,
the desktop's reduced motion setting on Linux, Remove animations on Android, or
animation reduction on HarmonyOS. Panels, rows and dialogs then appear at once
instead of sliding or growing, and only fades remain. Choose **No animations**
there to drop the fades too: colors change at once, and a turn of the mouse
wheel scrolls at once instead of gliding. Only the loading indicator still
fades in and out, so it doesn't look stuck.

**Interface text size**, in the same place, makes the text in menus, lists and
settings smaller or larger, from 90% to 150% of your device's text size. Message
zoom and the text size of new messages stay separate.

While you write, Ctrl (Command on a Mac) with plus or minus makes the text of
your message larger or smaller on your screen, from 100% to 200%, and with 0 as
large as before. Pictures, tables and the original below a reply grow with it as
far as they fit. **Zoom in**, **Zoom out** and **Reset zoom** are under **More
options** too. This device keeps your choice for the next message. The message
you send, save or print stays the same.

**Corners**, there too, makes the whole app squarer or rounder: **Square**,
**Small**, **Default**, **Large** or **Larger**. Buttons, fields, cards, menus and
rows follow it together, while avatars, switches and dots stay round. It follows
you to your other devices, like the theme.

**Toolbar buttons**, there too, shows names beside the icons over a message.
**Names on the main buttons** are those of Reply, Archive and Delete, and
**Names on all buttons** adds Reply all, Forward, Spam and Labels. Where there's
no room for all of them the main ones show, and below that the icons alone, as
in narrow windows and on phones. **Icons only** is how it starts, and each
device keeps its own choice.

On Omarchy, **Look** in Settings → General → Appearance offers **Omarchy**
beside Flectar Mail's own look. It shows the colors of the theme Omarchy shows,
light or dark as that theme is, with square corners and sidebar icons of one
color, and follows the theme as soon as you change it. Your own theme, corners
and icon style stay saved and show again with **Default**, and each device
keeps its own look. It needs Omarchy 3.3 or later, whose themes name their
colors, and the Flatpak, which can't read them, doesn't offer it.

On Windows, **Look** offers **Windows** beside **Default**. It shows the app
in the style of Windows 11, with the system's font, its icons, its accent
color and its material behind the window. On a Mac it offers **Apple**, in
the style of macOS, with the system's font, its symbols and its accent color,
and on an iPhone or iPad the same look in the style of iOS. On Android it
offers **Material**, in the style of Android. Such a look is a second build
of the app that comes with the download, so it starts the next time Flectar
Mail does, and each device keeps its own choice. On Android that is once you
have closed the app, with Back or from the recent apps, and opened it again,
and on an iPhone or iPad once you have closed it from the app switcher. Should
Flectar Mail not finish starting in such a look, it opens in its own look the
next time and **Look** says so. Choosing the look again tries it again.

**Message list density**, also there, makes the list's rows **Compact** to fit
more messages on the screen, and **Message preview** shows up to three lines of
each message's text below its subject. With **None**, a row is the sender and
the subject, with any codes, attachments and labels beside the subject and the
account beside the time.

## Frameless window

Flectar Mail replaces the system title bar with window controls in the toolbar
by default; turn off **Frameless window** in Settings → General → Appearance to
bring the system title bar back. Each platform keeps its own behavior: macOS
keeps the native traffic lights, Windows keeps Snap Layouts and the system menu,
and Linux follows the button order and title-bar actions configured for GNOME or
KDE.

The window opens at the size it had when you last closed it, and maximized
again if it was. Windows and macOS also put it back where it was, as long as
that is still on a screen, while on Linux the window manager places it. A
message moved into a window of its own opens at the size the last one had. With
**Write in a new window** on in Settings → General → Composing, new messages,
replies, forwards and drafts open in a window of their own, so your mail stays
in view while you write.

## System integration

In Settings → General → System, turn on **Keep running in the background**
to keep syncing mail and getting notifications after you close the window.
Open Flectar Mail again to bring the window back. To stop the app, choose
**Quit Flectar Mail** in the same settings.

**Show tray icon** (**Show menu bar icon** on macOS) gives you a menu to
show the window or quit the app. On Windows and Linux, clicking the icon
hides the focused window or brings the window back. You can turn the icon
on or off without changing what happens when you close the window or sign
in. On Linux the icon needs a desktop with a tray, which GNOME has only
with an extension such as AppIndicator.

On macOS, **Hide Dock icon in the background** removes Flectar Mail from
the Dock and app switcher while all of its windows are closed, leaving it
in the menu bar. The unread count on the icon goes with it. Opening a
window restores the Dock icon with its count, the app switcher entry, and
the main menu bar. The option requires **Show menu bar icon** so the app
always remains reachable from the menu bar.

**Start automatically** adds Flectar Mail to your system's startup apps.
Turn on **Start in the background** too to sync mail without opening a
window when you sign in. Opening Flectar Mail yourself shows the window.
If the launcher can't bring the window back, the app opens at sign-in
and minimizes when you close it with background sync on.

The Flatpak has no tray icon. It asks for permission to run in the
background and start at sign-in through the desktop's Background portal.

**Make default** under **Default email app** has Flectar Mail open the email
links in browsers and other apps, as a new message for you to review. Windows
opens Default apps in Windows Settings for you to choose Flectar Mail there, and
macOS asks you to confirm the change. On Android, choose Flectar Mail when you
tap an email link, or share text, photos and files to it from another app. Each
opens as a new message too, and nothing is sent until you send it.

## Calendar, contacts, and files

Mail, calendars, and contacts sit side by side, synced over Google, Microsoft,
CalDAV, CardDAV, and JMAP. Mailbox and calendar data are stored locally, so
synced data stays useful without a connection. Saving an event on a Google,
Microsoft, CalDAV or JMAP calendar changes only what you edited, so its time
zone, its guests' details, its alarms and what other calendar apps keep in it
stay as they were.
Besides the events you make here, you can edit the appointments in CalDAV,
JMAP and Google calendars you may write to, and the meetings you organize in
your own CalDAV and JMAP calendars. You can also **Delete** these events,
even when you created them on another device, if the calendar allows it.
The deletion reaches your other devices when they sync. Invitations from
others, events in a calendar you can only read, cancelled events, and meetings
in a CalDAV calendar someone shares with you open without **Edit** or **Delete**.
So do events in Outlook and Exchange calendars that you made in another app.
In other people's JMAP calendars, such as those of a
[shared mailbox](#jmap-shared-mailboxes), you can edit or delete meetings the
owner organizes if you have permission to change every event. When you change a
meeting, your calendar server tells its guests if it sends invitations for you,
and Flectar Mail mails an updated invitation to the guests it doesn't tell. In a
calendar shared with you without its owner's mail, only their server tells the
guests, and a change it can't tell them of isn't saved. When you delete a
meeting that isn't over, its guests hear of it from a calendar server that sends
invitations for you. The question before it says if they will.
A CalDAV server can let you change events and not remove them. **Delete** isn't
offered there.
The event editor includes a title, location, categories, an all-day switch,
start and end date/time pickers, reminders and a formatted description.
Separate categories with semicolons, or choose a suggestion from the selected
calendar. Moving the start keeps the event's duration; setting the end sets a
new duration. All-day end dates include the last day shown.
An event is in this device's time zone until you choose another one under
**Time zone**. You find a zone by typing a part of its name, such as `york`. The
hours you typed stay and are on the clock there, and a line below says when that
is on this device. **The end is in another time zone** is for a flight or a
train that arrives on another clock. The calendar keeps showing every event in
this device's time, and the details of an event from another zone give its own
time as well. A series repeats on the clock of the zone its events start in, so
another zone applies to the whole series. One with dates changed or deleted on
their own keeps its zone, and for Outlook calendars only the zones that Outlook
knows are offered.
Choose a repeating pattern and interval, weekdays for a weekly event or a day
of the month, with no end, a last date or a number of events. Custom rules
support daily, weekly, monthly and yearly patterns.
Changing a repeating pattern applies to the whole series. A series with
separately changed events keeps its existing pattern rather than losing them.
New repeating events keep their local time zone across daylight-saving changes.
The description supports fonts, sizes, bold, italic, underline, strikethrough,
colors, lists and links, with undo and redo. These fields, including reminders,
stay in the dialog until **Save** or **Create**; **Cancel** discards them.
Flectar Mail asks before it closes with changes that aren't saved.
Changing only reminders is private: it does not reschedule the meeting or
send guests an updated invitation. Outlook calendars support one reminder
and up to 999 counted occurrences; unsupported values show an error instead
of being silently shortened.
Saving or deleting one event of a repeating series asks whether the change is
for **This event** or **All events**. **All events** moves every event of the
series as far as that one moved and gives them what you changed, and events
changed on their own keep those changes. Moving one event to another day
changes only that event. A repeating event keeps to the clock of its own time
zone, so a meeting at 10:00 in Madrid stays at 10:00 there when the clocks
change, wherever you are.
Weeks start on the day your region starts them on, in the calendar, the date
pickers and the message list's **This week** and **Last week** sections. To
start them on Monday, Sunday or Saturday instead, choose it under **First day
of week** in Settings → General → System.

On a computer, or a tablet held sideways, the calendar shows a day, a week, a
month or an agenda. **Day** has the hours of one day, and the arrows move by a
day. In the day and week views, a line across today shows the current time.

The filter button beside **Today**, or below it on a phone held upright, chooses
which calendars every view shows. The button stays marked while any are hidden.
The choice is kept for the next start and holds on this device alone. Hidden
calendars still sync and remind you, unlike those you switch off in the
calendar's sidebar. An event you save in a hidden calendar says so, and **Show**
brings that calendar back. Importing events into one shows it again.

**Import events…** in the calendar's **⋯** menu takes in the events of a
calendar file (`.ics`), as other calendars export them, up to 32 MB. Before
anything is added, it says how many events the file has and how many can't be
read. Choose the calendar they go to, or keep them on this device. Events the
calendar already has stay as they are, and guests are left out, so no server
invites anyone. Outlook can't take a series with moved or deleted dates as a
new event, so such a series stays on this device. **Undo** takes the whole
import back.

**Export a calendar…** saves the events of one calendar, or those only on this
device, to such a file, without cancelled events and invitations that wait for
an answer. This device has an Outlook calendar's events from about 3 months
before you added it to about a year ahead.

**Create event…** in a message's **More** menu opens the event editor with the
message's subject as the title, the sender and the other people it went to as
attendees, and what the sender wrote, without the messages it quotes, as the
description. A day or time the message gives, such as "Friday at 3 pm" or
"March 3–5", becomes the event's, read in English and in the language Flectar
Mail is shown in, counting from the day the message was sent. Days alone make
an all-day event, a time without an end lasts an hour, and with no day in the
message the event starts at the next full hour. Automated mail, such as a
newsletter, adds no attendees. The editor picks a calendar of the message's
account, or your default one when you can add events to none there, and **Send**
saves the event and emails each attendee an invitation. The attendees field
suggests your contacts as you type. An event only on this device has no
attendees, and neither has one in someone else's JMAP calendar where you can
change only your own events. The event keeps a link to the message, so its
details have **Open email**, which shows the message in whatever folder it's
in, or says it's no longer on this device.

A JMAP account whose server offers calendars syncs them with nothing to set
up. Its row under Calendars on the account's card in Settings → Accounts shows
the server, and its switch turns the sync off on this device. **Calendars** on
that row lists the account's calendars on the server. Choose which ones sync,
which one new events go to and the color each shows in, or create, rename and
delete them. A calendar's color and the default chosen on another device
follow here. An account that already syncs its calendars over CalDAV from the
same server, signed in as the same user (by the account's login name or
address, or with a user name of its own on a server that schedules for that
address and has the same events), keeps doing so until you choose **Switch to
JMAP** on that server's row. That moves its events over as the
same events, so their reminders don't come again, and keeps the colors, hidden
calendars and default you chose. A CalDAV server signed in as someone else,
such as a team's account, keeps syncing beside them. [Calendars over
JMAP](jmap-calendars.md) describes how they sync.

Calendars that other people share with a JMAP account are in **Calendars** too,
under the name of whoever shares them. You don't need access to their mail for
it. Someone whose calendars come with their own mailbox or account in Flectar
Mail has them there instead. Some servers, such as Cyrus, turn on what someone
shares with you, and others, such as Stalwart, keep another person's calendars
turned off until you turn them on there. The ones you sync show beside your own
in the calendar, under their owner's name. The server decides what you can
change in them, and meetings there belong to the calendar's owner, as in the
calendars of a [shared mailbox](#jmap-shared-mailboxes). The server invites
guests in their name, and when you answer an invitation there, you answer for
them. New events go to a calendar of your own unless you choose another, and an
invitation to you isn't checked against other people's events.

What another person changes comes when Flectar Mail checks your calendars, and
what a team changes comes at once from a server that tells of it, such as
Stalwart. Calendars no longer shared with you go from this device, but for new
events and changes that never reached the server.

When you connect a CalDAV server rather than the address of one calendar, its
list of calendars is followed. One you add there, or that someone shares with
you, shows up here by itself. One that is deleted there goes here too once it
has been missing for at least ten minutes, in case the server lost it only for a
moment, unless it was the last one. Events you added or edited in it before the
server heard of it stay as events on this device.

Each calendar shows in the color it has on its server, and follows when that
changes. For Google and Outlook that can take six hours, or until you ask for a
check. A calendar whose server names no color gets one of 24 that no other
calendar has yet, while there are any left. To choose another, click the
calendar in the calendar's sidebar, or on a phone the button beside it under
**Filter calendars**, and pick one under **Color**. Google, CalDAV and JMAP
servers get the color too, so your other devices show it, and on some servers a
color chosen for a shared calendar changes for everybody who has it. Outlook and
Exchange calendars, and those whose server refuses the color, keep it on this
device, whatever the server says later, until **Reset** there goes back to the
server's color.

In the calendar's sidebar, an account with calendars of your own and of others
shows them in two lists: **My calendars** has those you own or manage,
and **Other calendars** the rest, such as holidays and those others share with
you, even if you can edit them. Calendars that someone shares with you on a JMAP
server are under that person's name instead, and Outlook and Exchange calendars
stay in one list. Click a list's name to close or open it. A closed list hides
no events, and stays closed the next time you start Flectar Mail.

You can also subscribe to a calendar that is published on the web as a file,
such as a team's games. Choose **Subscribe to a calendar…** in the calendar's
**More calendar actions** menu, or in Settings → General → Reading → Calendar,
and paste its `webcal://` or `https://` address, with a name of your own if you
like. A `webcal://` link in a message opens the same dialog, and nothing is
asked of its server before you choose **Subscribe**. When the server asks for a
username and password, the dialog has room for them. When it no longer accepts
them, choose **Sign in again** beside the calendar in Settings.

Instead of an address you can choose a country to get its public holidays, which
come from Google, in the language of the app where Google has them. HarmonyOS
doesn't offer them, as Google can't be reached where its devices are sold.

The calendar shows under **Subscriptions** in the calendar's sidebar, and its
events can't be changed. Flectar Mail asks for the file as often as the calendar
suggests, every 6 hours when it doesn't, and at once when you choose **Check
now** in Settings or pull the calendar down on a phone. When the server can
tell, it downloads the file only if it has changed. While the server can't be
reached or refuses, the events stay, and Flectar Mail asks after 15 minutes at
first and then less and less often, up to once a day.

A subscription belongs to this device, so it isn't part of an account or of
Flectar Mail Sync, and another device or a restored backup needs a subscription
of its own. Anyone who has the address of a private calendar can read it, so the
address is kept in your system's keyring, with the username and password, and
never shows up in the log or in an error. Flectar Mail reads such a file over
HTTPS only, also at a `webcal://` or `http://` address, and up to 8 MB in size.
Only a server on this device itself is asked over HTTP. The server may be one at
home, but a link in a message leads only to one on the public internet.

The Files view browses JMAP and WebDAV storage, searches mail attachments, keeps
files offline, and previews PDFs, images and text. Under the name of each file
and folder in your storage it says what that is, such as **PDF document** or
**PNG image**, and the day it last changed. A file that comes without its type,
here or in a message, previews by the ending of its name.

An Outlook.com or Microsoft 365 account can add its OneDrive. Choose
**OneDrive** under the account in Files, then **Connect OneDrive**, and allow
access when Microsoft asks in the browser. Nothing is asked of OneDrive before
that, and an organization can require its administrator's approval. You can then
browse, search, upload, download, rename, move, copy and share its files. A file
that changed in OneDrive since it was listed isn't overwritten or deleted, an
upload never replaces a file that has the same name, and what you delete in your
own OneDrive goes to its recycle bin. An upload that loses its connection goes
on where it stopped while the app stays open. Files go up and come down to 512
MB. A link opens the file for anyone who has it, without signing in, unless your
organization doesn't allow such links. **Connect storage** also disconnects
OneDrive again, which removes what the app kept of it on this device and changes
nothing in OneDrive. The permission itself stays at Microsoft until you remove
it in your Microsoft account, or at work in My Apps. What an administrator
allowed, only an administrator can remove.

A shortcut to a folder someone shared with you opens like your own folders with
an Outlook.com account. With a work or school account Microsoft may refuse it,
since the permission the app asks for covers your own files there.

A file you download from a message or from the Files view gets a name that works
on every system. The characters `< > : " / \ | ? *` become `_`, so
`FT 2026/00123.pdf` is offered as `FT 2026_00123.pdf`. A long gap becomes one
space, characters that change the direction of text are taken out, and so are
invisible ones that no word or emoji needs, and dots at the start and the end.
Names that Windows keeps for devices, such as `NUL.txt`, start with `_`. A name
over 200 bytes gets shorter and keeps its extension. An attachment of a common
type, such as a PDF or a PNG image, gets its usual extension if it has none. On
Windows, a shell file such as a `.lnk` or a `.url` gets `.download` added.

Outlook sometimes sends a message's files packed in one `winmail.dat`
attachment. Opening the message unpacks it, up to 16 MB in all, and lists the
files inside in its place with their own names and types, so they open,
preview, forward and show in the Files view like any other. A larger one says
**Open to see the files inside** until you open it, and one with no files
inside, such as one that only carries formatting, stays a file.

An Outlook message saved as a `.msg` file and attached to mail opens as the
message it is. Opening the mail reads it, within the same 16 MB, and shows the
message below the text, under the sender, date, subject and recipients it had,
with its formatting and pictures. It's listed as an `.eml` file, followed by
the files it carries. The `.eml` file opens and downloads as any message file
does, and a forward sends it with those files inside it. A reply quotes only
the mail's own text. Search finds the message's text. One that isn't an
Outlook message stays a file.

[Contact storage and sync](carddav-contacts.md) describes how contacts are
stored and synced. To sync an account's contacts with a CardDAV server, open its
card in Settings → Accounts and choose **Connect** under Contacts. A Gmail
account that signs in with Google can sync its Google Contacts instead. Choose
**Connect Google Contacts** there and allow contacts access when Google asks in
the browser.

For Outlook.com and Microsoft 365, choose **Connect Outlook Contacts** under
**Settings → Accounts → Contacts** and allow access when Microsoft asks. Changes
sync both ways with your personal contact folders, even if you connected the
account using Microsoft sign-in for IMAP. New contacts go to the default
Outlook folder. Pause sync with the switch or choose **Disconnect** to keep
local copies. Each account can use one contacts provider at a time.

With a Microsoft 365 work or school account, open the menu next to the search
box in Contacts and choose **Company directory…**. Select the account and
choose **Enable directory search**. You can also set it up or turn it off
under **Settings → Accounts → Company directory**. Each device has its own
setting. You can use this feature independently of Outlook Contacts.

Enter at least two characters of a name or email address. After a short pause,
Flectar Mail sends the search to Microsoft for the selected account. **Write
email** starts a message from that account. **Add to contacts** opens a local
contact for review. Choose **Save** to keep it. In To, Cc and Bcc, results
from the From account's [directory](carddav-contacts.md#microsoft-365-company-directory)
appear after local matches with a **Directory** label. Local suggestions
still work offline.

A JMAP account whose server offers contacts syncs them with nothing to set up,
and the **Contacts** switch on its card turns that off on this device.
**Address books** next to it lists the account's address books on the server.
Choose which ones sync, make one the default for new contacts, or create,
rename and delete them. An account that already syncs its contacts over CardDAV
keeps doing so until you choose **Switch to JMAP** there, which moves them
without making copies.

A contact's first and last name have a field each. **More name fields** adds a
prefix such as "Dr.", a middle name, a suffix such as "Jr." and the full name,
which follows the others until you type it yourself. Only what you change is
changed, so everything else in the name stays as your other devices have it.
When you add someone from your mail or the company directory, the form suggests
a first and last name where it can tell them, for you to check before saving.

To save the sender of a message in one step, click their name or picture above
it and choose **Add to contacts**, or **Add sender to contacts** in the message's
**More** menu. The line under the name opens the message's details, where a
click on anyone in From, To or Cc has the same choice. The contact goes to the
address book of the account the message came to, and stays on this device when
the account has none or is a shared mailbox. Someone who is saved already, in
any account's address book, has **Open in contacts** there instead. The same
menus copy their address, with or without the name.

Flectar Mail asks before unsaved changes are lost, when you open another
contact, choose another list, go back on a phone, or close or quit the app. The
event editor, email templates, signatures, profiles and rules ask in the same
way. A search or another view leaves the contact as you left it. When a sync
changes the contact meanwhile, saving adds your changes to the new version. If
both changed the same field, you choose which version to keep. A contact that
was deleted meanwhile can be saved as a new one.

To bring contacts from another address book, a phone or Google Contacts,
export them there as a vCard file and choose **Import contacts…** in the menu
next to the contacts search. Flectar Mail reads vCard 2.1, 3.0 and 4.0 files,
tells how many contacts are new and how many you already have, and lets you
leave the ones you have as they are, add what's new to them, or import them
again as copies. With an account's contacts open, new contacts go to its
address book. **Export contacts…** saves every contact to one vCard file.

To check for changes now on a phone, pull the calendar, your contacts or your
files down from the top of the list. The calendar checks your calendars with
their servers, the contacts check your address books, and the Files view lists
its folder again. On the desktop, the refresh button beside the search field
does this for contacts and files. On a phone it gives way to **Reload
contacts** or **Refresh** at the end of the search field's menu.

## Signatures and OpenPGP

The **Signatures** tab of an account's card in Settings → Accounts provides
named signatures, separate new-message and reply defaults, and a composer
signature selector, and its **OpenPGP** tab sets up message protection. Desktop
OpenPGP/MIME signing and encryption use installed GnuPG 2.x with pinentry for
private-key passphrases. Required encryption blocks delivery when recipient keys
are missing or invalid; protected drafts remain local until Send.

Signatures are written in the composer, with the formatting, links and
pictures a message can have. **Edit signature** and **New signature** open it
in a window of its own on the desktop, and in place of Settings on phones,
with the signature's name where a message has its subject. A signature goes
into a message under a `-- ` line, its pictures as parts of the message, and
its plain text takes the message's own font and size. It holds pictures of
its own, never ones from the web, and up to 256 KB in all. A signature with a
`-- ` line of its own gets no second one, and above the original in a reply or
forward a signature goes in without the line, as mail apps take everything
below the line for the signature. Turning off **Separator line above
signature** on the account's **Signatures** tab leaves the line out of its
messages, though mail apps then quote the signature in replies.

A signature pasted with a layout of its own, such as a table with the logo
beside the name and details, keeps that layout, as does one imported from
another mail app. The composer shows the layout as it goes out and keeps it
in one piece, and the plain-text part of a message gets its text. Selecting
it offers **Edit HTML**, which changes what it says and keeps the layout, and
**Edit as text**, which turns it into text to edit and leaves the layout
behind. Its tables are marked for screen readers as tables that only lay the
signature out.

Pictures that a pasted or imported signature links from the web, as signature
generators link logos, are downloaded once and kept in it, at most twice as
wide as they show. Nothing is loaded from the web when the signature is shown
or sent, and CSS that would load something from the web, such as a background
picture, is left out.

S/MIME and mobile OpenPGP are not currently supported.

## Automatic replies

The **Automatic replies** tab of an account's card in Settings → Accounts sets
the replies a Gmail or Microsoft account's server sends while you're away: a
message, an optional first and last day, and whether only your contacts or, in a
work account, only your organization get one. Gmail replies have a subject of
their own, and Gmail answers each sender once, and again after four days, never
answering mailing lists or spam. Outlook answers each sender once while replies
are on, and replies that start on a first day need a last day too. The first
save asks Google or Microsoft to let Flectar Mail change those settings, and
signing in again keeps that.

The replies are kept on the server, so they go out while Flectar Mail is
closed. Syncing reads them back, so replies set on the web show too, and a
strip over the mail list says when they're on, with Turn off.

JMAP accounts whose server offers automatic replies, such as Fastmail, set
them the same way, with a subject and days, for every sender.

IMAP accounts whose server runs mail filters through ManageSieve, as Dovecot,
Cyrus and Stalwart servers can, set them the same way, with a subject and
days, for every sender, and so do JMAP accounts on servers that run mail
filters, such as Stalwart and Cyrus. The server answers each sender once, and
again after four days, and skips mailing lists, newsletters and spam. Flectar
Mail keeps the replies in a filter script of its own, named flectar-mail,
which other devices read back, and never edits your own filter scripts. When
the server already runs one, Flectar Mail asks first, then sends the replies
and runs your script after them, unchanged, and turning replies off leaves
your script running alone again. It won't combine them with a script that
sends replies of its own. Other IMAP accounts and POP3 accounts get automatic
replies from their provider's webmail.

## Text formatting

The composer's toolbar sets the font, size and color of text, a highlight
behind it, and how each paragraph lines up, next to bold, italic, underline,
strikethrough, lists, quotes, inline code and links. Tools that don't fit are
under **More tools** at the end of the toolbar, or on phones the toolbar scrolls
sideways. The font is **Default**,
which names none so that each reader sees their own, as with plain text, or
serif or fixed width. On a desktop it can also be any font installed there,
which **Installed fonts…** finds by its name. A message names an installed font
together with a sans-serif, serif or monospace family, so readers who don't
have it see a similar font of their own. Sizes are small, normal, large or
huge. Text color and highlight each offer 64 colors, and **Automatic** or **No
highlight** takes a color off. New messages, replies and forwards start in the
font and size set in Settings → General → Composing. **Remove formatting**
returns the selection to that style and keeps its links and alignment. From
the keyboard, Ctrl+Shift+L, Ctrl+Shift+E and Ctrl+Shift+R align paragraphs
left, center and right, and Ctrl+\\ removes formatting. Ctrl+Shift+7 makes a
numbered list, Ctrl+Shift+8 a bulleted one and Ctrl+Shift+9 a quote, and the same
keys take them off again. Ctrl+K links the selected text (Command instead of
Ctrl on a Mac). The description of an event has these four keys too.

Typing `- ` or `* ` at the start of a line makes a bulleted list, and `1. ` or
`1) ` a numbered one, also in front of text that is there already. Backspace
right after that, or one undo, brings back what you typed for `-`, `*` and `1)`.
Pasted text and plain-text messages stay as they are.

**Format Markdown as you type** in Settings → General → Composing does the same
for more marks. It starts off. These turn into formatting as soon as you type
the last character:

| You type | You get |
| --- | --- |
| `**bold**`, `*italic*`, `***both***`, `~~struck~~` | The text formatted, without the marks |
| `` `code` `` | Inline code |
| `__bold__`, `_italic_` | The same, at the next space or sign |
| `[text](https://example.com)` | A link, for web and mail addresses |
| `# `, `## `, `### ` at the start of a line | A heading in one of the three sizes |
| `> ` at the start of a line | A quote |
| `---` and Enter | A horizontal line |
| ` ``` ` and Enter | Inline code for the lines you type next, until ` ``` ` and Enter again |

A mark counts only where you typed it yourself, so pasted text stays as it is.
On Android, a single mark or a word with one mark behind it counts as typed when
it comes from the system's own Paste.
Marks with a space right inside them, as in `** this **`, in names such as
`snake_case`, in sums such as `2*3*4`, in addresses and in code stay too, and so
do marks behind a backslash.
Backspace right after a change, or one undo, brings back what you typed, and it
isn't changed again. The description of an event takes the marks for bold, italic,
struck text, links and quotes.

**Find and replace…** in the composer's **⋯** menu, or Ctrl+F while writing
(Command-F on a Mac), finds text in the message, whatever its case, and
replaces the match it shows or all of them. The new text looks like the text it
replaces, and one undo brings all of it back. It starts with the words that are
selected. Return goes to the next match and Shift+Return to the one before.
**Replace all** leaves quoted lines, a forwarded message and the signature as they
are. **Replace** changes a match there as well. An original that shows folded below
the message isn't searched, also while it is open, until **Edit as text** makes it
part of the message. Words in a table or another layout that is kept as it came
aren't searched.

**Paragraph style** in the toolbar makes a paragraph a heading in one of three
sizes, or body text again, and so do Ctrl+Alt+1, 2, 3 and 0. Enter at the end
of a heading goes on in body text. **Increase indent** and **Decrease indent**
in the same menu, or Ctrl+] and Ctrl+[, move a paragraph in or out one step,
up to eight steps. In a list, Tab and Shift+Tab do the same: an item moved in
becomes a list of its own under the one above, numbered from 1, and Enter on
an empty item moves it back out one step, as the next item of the list around
it. Where Tab or Shift+Tab would change nothing, they move the focus as
elsewhere, and Esc followed by Tab or Shift+Tab always moves the focus out of
the text. **Horizontal line** under **Insert** in the toolbar puts a line
across the message on a line of its own.

Tab goes from the subject to the text, and Shift+Tab from the text to the
toolbar. There the left and right arrow keys move between the buttons, Tab goes
back to the text, and another Shift+Tab goes to the subject.

Tab in the text goes on to the original of a reply or a forward below it. Enter
or Space opens and closes the original there, the up and down arrow keys, Page
Up and Page Down scroll through it. The next two stops are the buttons that turn
it into text to edit and that remove it.

**Alignment and direction** lets you set the reading direction and alignment
of each paragraph separately. **Automatic direction** follows the first
strong letter. If an Arabic paragraph starts with an English name, choose
**Right to left** to keep it reading from the right. **Automatic alignment**
follows the reading direction. You can also align the paragraph left, center
or right. Plain-text messages use automatic direction and alignment.

Text pasted from web pages, documents and other messages keeps the formatting
the composer has: bold and the other marks, links, lists, quotes, headings,
colors and highlights. Its usual font, size and color give way to the message's,
as do backgrounds that only belonged to the page. Copying and pasting within a
message keeps its formatting exactly. Ctrl+Shift+V (Command-Shift-V on a Mac),
or **Paste as plain text** in the editor menu, pastes the text alone, in the
style of the text around it. On phones, text pastes as plain text.

**Image…** under **Insert** puts pictures in the text at the cursor, and
pasting a screenshot or a picture copied from another app does the same on the
desktop. Files dropped on a message go in too, pictures in the text and other
files as attachments. Dropped on the window with no message open, they start a
new one. The Flatpak gets dropped files through the desktop's file portal,
which GNOME Files and Dolphin use under Wayland. Files from other apps, or
under X11, go in with **Attach files** instead. PNG, JPEG, GIF
and WebP images show at their own size, or smaller to fit the window, and a
click selects one. They go out as parts of the message that mail apps show in
place, and mail read as plain text names each one. A forward keeps the
original's images, and a message edited as new keeps its images and
formatting, also when another app wrote it. Images and attachments can take up
to 25 MB in all, the size most mail servers accept.

A reply or forward can start before all of the original has loaded. Its text
goes in once it's here, and a message sent sooner waits a few seconds for it.
When that takes longer, or the original can't be downloaded, Flectar Mail asks
before it sends the message without it. A draft saved without it gets it the
next time you open it.

A selected image gets a bar of its own. **Size** makes it small, medium or large,
or its own size again, and only changes how wide it shows, so the file goes
out as it is. **Alt text** gives the words screen readers read in its place,
and left empty it marks the image as decoration. Right-clicking an image
offers both in the editor menu. On the desktop, dragging a corner of a
selected image sizes it too, up to its own width.

When a message holds JPEG photos larger than 1600 pixels across or down, in
the text or attached, a **Shrink photos** switch shows above the message's
buttons with their number and size. Turned on, each goes out at 1600 pixels
on its longest side, and the row shows the size they come to. Photos stay
upright and keep their colors, and leave out the other details cameras save
in them, such as where they were taken. Photos added while it's on go in
shrunk, so more fit in a message's 25 MB. The message shows the same as
before, and turning the switch off brings back the photos at full size while
the message is open. It starts off for each message, and other images, such
as screenshots and animations, go out as they are.

Messages carry the formatting in HTML that mail apps widely support. Sizes
scale with the reader's own text size, and each font names common
alternatives in case the reader lacks it. In a dark theme, the composer shows
dark text colors lighter so they stay readable, and the message keeps the
colors you chose. Mail apps that read only plain text get each link's address
after its text, and each picture's name in its place.

**Plain text** in the toolbar sends a message as plain text only, with no
formatting or HTML. Switching takes the message's formatting and pictures out
and writes each link's address after its text, and Undo brings them back. A
plain-text message shows the original it answers as the quoted text that goes
out, its signature goes in as text, and pictures dropped on it are attached.
**Formatted text** switches back. Each account chooses how its messages start
on the **Composing** tab of its card in Settings → Accounts, and replies and
forwards to plain-text messages start as plain text unless that's turned off
there. In plain text, quotes are written with
`>` as they go out, and with **Plain text in a fixed-width font** the message
is written in the font it's read in. A draft opens again as it was saved,
once its text and files are on this device. One that wasn't downloaded yet
doesn't open offline.

A conversation with a reply you haven't sent opens on its newest message that
isn't a draft, so Archive, Star and Reply act on that one. From **Drafts** it
opens on the draft, from **Trash** on its last message, and a scheduled reply
opens like one you sent, as does one that may already have gone out. Deleting
the conversation moves the draft to Trash with it, and Undo brings both back.
The card of a draft in a conversation says **Draft**, also while the app tries
again to send it. **Continue editing** beside Reply in the toolbar, in the
message's menu and in the Message menu on a Mac goes on with the reply to the
message you're reading, or else with the newest draft of the conversation, but
not with one that the app still tries to send. On a phone it has the place of
the star where both don't fit, and the star is in the menu then.

**Continue editing** puts a draft from Trash or Spam back in **Drafts** before it
opens. A draft you keep in another folder stays there until you save it. **Move
to…** lists Drafts when everything you chose is a draft, and drafts can be dragged
there.

A message is kept on this device while you write it, a second or two after you
pause and every ten seconds while you type on. If the app or the computer stops
without warning, the message waits in **Drafts** at the next start, with its
attachments and the recipients you hadn't finished, and a notice says so. Gmail
and JMAP accounts without mail security also get it as a draft on the server
every few minutes. Leaving the app on a phone does that too. If the server got
the message only a moment ago, the newer version waits a few minutes, and then
goes at the next check for mail in the background or when you open the app
again. A message with more than 2 MB of files goes there only when you save it,
or when you leave the app on a phone whose connection isn't metered. A new
message or reply you haven't written in isn't kept, and one you discard is gone
from both places. A forward saved before its files have arrived fetches them
when you open it again, and can't be sent without them unless you remove them.

With **Reply under the open message** on in Settings → General → Composing,
**Your reply** under the message takes a short answer without opening the
composer first, in a window with room for it. It is a reply like any other: it
quotes the original, gets the signature, and makes the usual checks when you
press **Send** or Ctrl+Return (Cmd+Return on a Mac), or [**Send and
archive**](#undo-send). The composer opens when
something keeps the reply from going out, and for **Schedule send**. Choose
**Reply all** above the field to answer everyone, or the button beside it to go
on in the composer with what you wrote. Above the field you see who the reply
goes to, and the address it comes from when the message didn't reach that one.
Escape leaves the field and keeps the text.

What you write there is kept like a message in the composer. When you open
another message, close the conversation's window or quit, it goes to Drafts,
and **Continue editing** under the message opens it again, on another computer
too once your drafts have synced. While the app keeps running with its main
window closed, your reply stays under its message until the window is back.
Windows that show the same message show the same reply.

A reply quotes the original without its signature, the lines after `-- `, and
each quote level takes one more `>`. **Start replies below the quote**, in the
same tab, puts the original into the reply as text to answer between its
lines, with the reply written below it and the signature after that. In other
replies, the original is folded away below the text. With **Show the quoted
message in replies** on in Settings → General → Composing, a new reply starts
with it open. A draft opens with it folded.

In formatted replies and forwards, the original keeps its reading direction.
Each header line and each paragraph you write follows its own text. The bar
beside a right-to-left quote appears on the right, even inside a left-to-right
conversation. **Edit as text** takes the original's words into the editor,
where each line follows its first strong character.

When you use the arrow keys inside an English address in an Arabic
paragraph, Left and Right move along the address. Hold Shift to select
it in the same order you would type it.

The plain text of every message, on its own or beside the formatted one, goes
out as format=flowed (RFC 3676). Lines wrap at 72 characters, quotes are
marked `>` once per level, and mail apps that read the format join each
paragraph back together to fit their window. Text beyond ASCII goes as 8-bit
text, or as base64 to a server that takes only 7-bit mail.

**Forward as attachment**, in a message's **More** menu or in the **More** menu
for messages chosen in the list, attaches them to a new message, each as it
arrived, which mail apps open as a message. A conversation chosen in the list
sends each of its messages. They join the new message once they're fetched,
from this device or from the server, and a copy of mail sent from here leaves
out who it was blind copied to. A forward waits for its files, these and the
original's attachments, before it can be sent.

**Save as .eml…**, in a message's **More** menu, saves the message you're
reading as a file, as it arrived: an encrypted message stays encrypted, and a
copy of mail sent from here keeps who it was blind copied to. On the desktop
the list's **More** menu and right-click menu have it too. For more than one
message it asks for a folder and saves a file for each, all the messages of a
conversation included, while you go on. A notice says that it's saving, and
**Cancel** there stops it and keeps the files saved so far. The files are named
by their subjects, and one that would have the name of another gets a number. At
the end a notice says how many were saved, how many it couldn't get from their
server, and the names of the first three of those. Drafts and messages that wait
to be sent don't save as files. On a Mac, **Save as .eml…** is in the menu bar's
**File** menu.

A message that carries another message inside it, forwarded inline or as an
attachment, or returned by a bounce, shows that message below its own text,
under the sender, date, subject and recipients it had. It's listed with the
files as an `.eml` file named after its subject, and so are the files it
carries. A reply quotes only the text written in the message. A forward, a
message edited as new and a draft take that text too, with the `.eml` file
carrying its files inside it.

**Email templates** keep a subject and message to start from, which the
composer's template list inserts at the cursor. **New template** starts with
the text of the message you're writing, without its signature. **Insert
placeholder** in a template's editor adds placeholders, such as
`{{recipient.first_name}}`, `{{sender.name}}` or `{{date}}`, that the template
fills in as it's inserted, from the first person in To, by the name the
message shows or their contact's, from the address the message is sent from,
and with today's date. `{{recipient.first_name | 'there'}}` names what to put
when the name isn't known. A placeholder the message can't fill, or one of
your own such as `{{company}}`, stays for you to fill in, and sending a
message that still has one asks once to send it as it is.

**Save as template…** in a message's **More** menu opens the template editor
with the message's subject and what its sender wrote, without the messages it
quotes and the signature, for you to change before you save it. A forwarded
message keeps the text it forwards. A template keeps only text, so the editor
says when the message had formatting, pictures or files. An encrypted message
can't become a template, as templates are stored unencrypted.

**Large files** go by link. In Settings → General → Composing, turn on a Gmail
account's Google Drive or a Microsoft account's OneDrive, which asks the account
to let the app reach the files it makes there, or connect a Nextcloud or
ownCloud server, signed in to in the browser or with an app password. A Google
app of your own needs the Google Drive API turned on in its Cloud project first.
A message uses its account's Google Drive or OneDrive when that's on, and the
server otherwise. Files too large for a message go up as they're added, as do
files shared with **Share files by link** beside **Attach files**, into a Mail
attachments folder, and the message carries a block listing them above the
signature, with their sizes and until when their links work, 30 days unless
that's changed, or less where the server limits links. Google Drive links, and OneDrive ones without
Microsoft 365, last until the file is deleted. A Nextcloud or ownCloud link can
ask for a password, which the message leaves out for you to pass on another
way. Sending waits for the uploads, removing a file before sending takes its
upload back, and a draft keeps its links.

## Spell check

Flectar Mail underlines misspelled words as you write. On Windows, macOS, iOS
and Android it uses the system's own spell checker, and on Linux the Hunspell
dictionaries installed on your system, the ones other apps there use too.
OpenHarmony has no system spell checker for apps, so there Flectar Mail checks
with an American English (`en_US`) Hunspell dictionary it bundles.
Right-click an underlined word for corrections, **Add to dictionary**, or
**Ignore**, which accepts it in that message. With the keyboard, the menu key
or Shift+F10 opens the same menu for the word at the cursor. The menu also
cuts, copies and pastes, and its **Spelling** submenu turns checking on and
off. On a phone, or any touch screen, tap an underlined word for the same
corrections, without the editing commands. A word you're still typing is
underlined once you move past it, and quoted text, code and the signature the
composer added aren't checked. Turn spell checking off with **Check spelling**
in Settings → General → Composing, which also says when there's nothing to
check with.

On Windows, Linux and OpenHarmony, the **Spelling** submenu also chooses your
languages. Flectar Mail starts with the display language you chose in Settings,
if any, and the languages your system is set to, and a word passes when any of
the chosen languages has it, so mail in two languages needs no switching. On
iOS it checks in the same display language and your preferred languages, from
Settings under General, Language & Region, the same way. On macOS, the system
picks the language of what you write from the ones set in System Settings,
under Keyboard, Text Input. On Android, the spell checker chosen in Android's
settings checks, usually the keyboard's, in the language set there.

Words you add go where the system keeps them, so other apps share them. On
Windows that's the list in Windows Settings, and on macOS the dictionary
**Learn Spelling** adds to. On Linux it's the lists GNOME apps use, in
`~/.config/enchant/<language>.dic`, and the Flatpak keeps its own. On
OpenHarmony, Flectar Mail keeps its own too, in
`/data/storage/el2/base/files/spelling/<language>.dic`. On iOS the system
learns the word. On Android, **Add to dictionary** opens Android's own dialog
for the personal dictionary, as its text fields do. Windows checks the
languages added in Windows Settings, under Time & language. On Linux, most
distributions package dictionaries as `hunspell-` and the language. In the
Flatpak, English comes with the runtime, and other languages come with the
translations Flatpak installs for the languages your system uses.

Checking keeps no dictionary in memory, and nothing is set up until you write.
Windows and macOS check in a system process, and Android in the spell checker's
own process, usually the keyboard's. On Linux, the first time a dictionary is
used, a short-lived Flectar Mail process indexes its words into the app's
cache, and each check reads them from that file and lets go when it's done. On
OpenHarmony, the first check after an install, an update or a cleared cache
copies the bundled dictionary into the app's cache and indexes it in the app
itself. That check takes a moment longer, and the memory the indexing used may
stay with the app until it quits. Later checks read the index as on Linux.
Closing the last message lets go of the rest, except where the system keeps its
spell checker in each app that has used it: on macOS about 0.4 MiB, and on iOS,
which checks in the app, about 3 MiB for English and 4 MiB with Spanish too in
the iOS Simulator, until the app quits.

## Undo

After you archive, delete, move or mark mail as spam, mark it as read or unread,
star it, or put a label on it or take one off, a notice at the bottom of the
window says what changed, with **Undo**. Undo, or Ctrl+Z (Command-Z on a Mac)
while the notice shows, puts the mail back as it was, also when the change
already reached the server. Each message gets back just the labels it had. On
Gmail, older mail of a conversation that isn't on this device can end up with a
label too many, but never loses one. Permanent deletion, and moving or copying
mail to another account can't be undone.

## Before sending

**Send** asks first when a message has no subject, with **Send without
subject** and **Add a subject**. It also asks when a message mentions a file,
with a word such as attached or enclosed or a file name such as report.pdf, but
has none attached. **Attach files…** then opens the file picker, and **Send
anyway** sends the message as it is. Only what you wrote counts, so quoted
text, your signature and links don't. Each language has its own words, and the
English ones always count.

Ctrl+Return (Cmd+Return on a Mac) does the same as **Send**, wherever the
cursor is in the message. An address you are still typing is added first.

## Undo send

When you send a message, its composer closes and the message waits ten seconds
before it leaves, while a notice at the bottom of the window says **Sending
message…** with **Undo**. Undo, or Ctrl+Z (Command-Z on a Mac) while the notice
shows, takes the message back and opens it again as the draft it was,
attachments included. Choose 5, 10, 20 or 30 seconds, or turn the delay off,
with **Undo send** in Settings → General → Composing. With it off, the composer
stays open until the message is sent, and keeps it to fix if sending fails.

A reply or a forward can take its conversation out of the way as well. Turn on
**Send and archive** in Settings → General → Composing, and a button of that
name stands next to **Send**, under **More options** where there is no room for
it. It archives the conversation as **Archive** would where you began to
answer, and Undo brings back both. The conversation stays, or comes back, when
the message can't be sent. One that is snoozed, or back because nobody replied,
leaves once the message is out. So does a Gmail conversation with older mail
that isn't on this device. A conversation also stays when somebody else wrote in
it after you began, so that you see the new message. A message you schedule
archives nothing. In Settings → Keyboard shortcuts you can give **Send and archive** a
key, which works without the button too.

If a message can't be sent, the notice says why, the message stays in Drafts,
and **Open draft** brings it back to fix and send again. A server can also take
a message and refuse some of its recipients. The notice then names them with the
server's reason and stays until you close it, and the message in Sent names them
as well on that device. **Edit as new** in the notice opens the message again
for them alone.

Quitting Flectar Mail during the delay sends the waiting messages right away
rather than at the next start. So does logging out or shutting down, for as long
as the system waits, and what hasn't left by then goes at the next start.

## Snooze

Snooze takes a conversation out of the Inbox until a time you choose, then
brings it back to the top. Choose **Snooze…** in a message's menu or the mail
list's, also for several checked conversations at once, and pick **Later
today** (in the evening, offered until 5 PM), **Tomorrow** or **Next week**
(in the morning), **This weekend** (Saturday morning), or a date and time of
your own. A notice says when they come back. Snoozed conversations wait in
**Snoozed** in the sidebar, each with the time it comes back, and **Unsnooze**
there brings one back at once. Snoozed shows while it holds a conversation,
unless you [choose otherwise](#mailboxes-in-the-sidebar).

## Send later

The clock beside **Send** in the composer schedules the message for
**Tomorrow morning**, **Tomorrow afternoon**, **Monday morning**, or a date and
time of your own. Scheduled messages wait in **Scheduled** in the sidebar, which
shows while it holds one unless you
[choose otherwise](#mailboxes-in-the-sidebar).
Open one to send it now, pick another time, or **Cancel send**, which makes it
a draft again. Moving a scheduled message, or a conversation with one, to
Trash cancels the send, so Flectar Mail asks first. In Scheduled, only the
scheduled message goes there, and the rest of its conversation stays where it
is. **Undo** brings the mail back, but not the schedule. Other moves of a
conversation leave its scheduled message where it is, and a scheduled message
on its own moves only to Trash.
Deleting a scheduled message for good, also by emptying Trash, cancels its
send. A message that is being sent can't be deleted until it has gone out.

The device you scheduled a message on sends it at its time, as long as
Flectar Mail runs there. Turn on **Keep running in the background** in
Settings → General → System to let it send with the window closed.
If Flectar Mail isn't running at the time, the
message goes out as soon as it starts again. A JMAP server that holds
scheduled mail itself, in a Scheduled mailbox, sends the message even with
all your devices off. **Scheduled** shows what waits in that mailbox, also
messages scheduled in another app, so the mailbox has no folder row of its
own.

With [Flectar Mail Sync](#flectar-mail-sync), scheduled messages show on all
your devices, and any of them that is running sends a message when the device
that scheduled it is off, whatever kind of account it is from. Removing an
account from a device cancels only the messages you scheduled on that device. A
message goes out once however many devices you have: a device sends only in its turn, and
one that takes over a send another device may have started first makes sure
it didn't go out already. When a mail server never confirms that it took a
message, Flectar Mail doesn't send it again by itself, and the message shows
**May already have been sent**. If you send it again, it may arrive twice. On
accounts whose server keeps a copy of what goes out, such as Gmail and
Outlook, the message is in Sent if it went out. On other accounts, a message
that isn't in Sent may still have gone out.

## Reply reminders

**Remind me if no reply**, the bell beside **Schedule send** in the composer,
or under **More options** on phones and in narrow windows, picks a time:
**Tomorrow**, **In 3 days**, **In a week**, or your own. If nobody has replied
by then, the conversation comes back to the top of the Inbox, marked **No
reply yet**.

## Unsubscribing

Mail from a mailing list shows **This message is from a mailing list.** with
**Unsubscribe** above the message, and its menu has **Unsubscribe…**. Flectar
Mail asks first and says how the list takes the request.

- If the sender signed a one-click request (RFC 8058), Flectar Mail sends it to
  the list's website itself. It does so only when your mail server reports a
  passing DKIM signature that covers the request, as the standard requires.
  Flectar Mail accepts such a report only in
  [Gmail and Microsoft accounts](#remote-images).
- Otherwise, if the list takes requests by email, Flectar Mail sends one from
  the address the list writes to, and it appears in Sent. **Review email**
  opens it as a new message to look over before sending.
- Otherwise the list's unsubscribe page opens in your browser.

Once the request is made, if more of the list's mail is in the inbox, Flectar
Mail offers to archive it or move it to the trash, with Undo. A list is known by
its List-Id, or by its sender when it has none. Mail in Spam never offers to
unsubscribe, since answering spam tells its sender that the address is read.

## Blocking senders

**Block sender…** in a message's menu asks first, then sends that address's
mail to Spam in every account but the [shared mailboxes](#shared-mailboxes).
What is in an inbox now moves there, with Undo, and Flectar Mail moves their
new mail there as it receives it, without a notification. The list is kept in
Flectar Mail, not by your mail provider, so other apps can show their new mail
in the inbox until Flectar Mail checks for mail. Flectar Mail Sync keeps the
list the same on all your devices.

**Unblock sender** in the same menu, or **Unblock** in Settings → Contacts →
Blocked senders, stops it. Mail already in Spam stays there.

## Rules

Rules sort new mail as it arrives in an Inbox. Make them in Settings → Rules,
where Flectar Mail tries them from the top. A rule looks at the sender, the
recipients, the subject, the mailing list, the size, any header such as
X-Spam-Flag, the body or the attachments, and needs all or any of its
conditions. Text is compared without regard to case, and a condition can also
match a regular expression. The rule then moves, labels, stars, archives,
trashes or junks the mail, marks it read, or shows it under Important, Other or
another category, where the conversation stays. Accounts that keep a message in
several folders, such as JMAP accounts, can copy it too. Moving mail out of the
Inbox ends the rules for it, and **Stop here** ends them after any rule. A rule
is for one account or for all of them but the
[shared mailboxes](#shared-mailboxes).

**Run on Inbox…** in the editor runs a rule on the mail already in an Inbox. It
first says how many messages the rule matches there, and Undo takes it back.
Mail whose body isn't downloaded yet can't be checked by a rule on the body.
**Create rule…** in a message's menu starts a rule for the mailing list the
message came from, or for its sender.

Flectar Mail runs rules on this device as it receives mail and before it
notifies, so mail a rule moves away or marks read stays silent. A rule on the
body, or on attachments where the server tells of them only with the body,
fetches the message whole first and holds its notification until the rules are
done. Mail that came while the app was closed is sorted when it next checks for
mail. What it finds when it first downloads an account stays where it is.

Where an account's server runs Sieve filters, as many IMAP servers do and JMAP
servers such as Stalwart and Cyrus, Flectar Mail puts its rules there too, so
they sort mail while the app is closed. They go into a script of its own beside
the automatic replies, and filters you made elsewhere keep running after them
once you allow it. The server takes the rules from the top for as long as it
can do what each one asks just as Flectar Mail does. A rule that looks for a
pattern or for attachments stays in the app, and so do the rules after it,
since the server sorts mail first.

Gmail and Outlook keep filters and inbox rules of their own. Once you allow it
in Settings → Rules, Flectar Mail adds one there for each rule the server runs
just as the app does, and never changes or deletes yours. Google and Microsoft
document only some of their conditions precisely, so Gmail runs rules on the
size of a message, and Outlook runs rules on a whole sender address, or a whole
address in To or Cc, with one such condition or several of which any will do.
Outlook runs them after your own rules, in Flectar Mail's order, each named
"Flectar Mail:" and the rule's name. Microsoft also asks to let Flectar Mail
read your mail's basic details, which it uses only to find the folders rules
move mail into. Gmail runs every filter that matches, so a rule after one that
moves mail away or stops the rules stays in the app. A Gmail filter of yours
that does just what a rule does stands in for it, and stays yours. When your
own filters or inbox rules move some mail out of the Inbox and let these run on
it too, Gmail or Outlook would sort mail Flectar Mail never sees, so it asks
before it puts its rules there.

Each rule says where it runs, and its editor says why. Each device keeps its
own rules. When the server already runs rules another device put there, or the
ones Flectar Mail put there were changed elsewhere, Flectar Mail leaves them
until you choose to replace them. Gmail filters have no names, so there
Flectar Mail knows only the filters this device made, and those another device
made keep running beside them.

Below the rules, **Clean up** empties Trash and Junk of mail that has been
there for a week up to three months, as you choose. The time counts from when a
message went into the folder, not from when it arrived. If you make another
folder Trash or Junk, it counts from then for the mail already in it. Starred
mail, scheduled messages and the mail of [shared mailboxes](#shared-mailboxes)
stay. Flectar Mail deletes such mail for good while it's open. Gmail and
Outlook.com already empty both folders after 30 days on their own.

## Importance

**High importance** and **Low importance** under **More options** in the
composer mark how important a message is, and a draft keeps the choice. The
message carries it in the Importance and X-Priority headers, which Outlook,
Thunderbird and webmail read. Mail that arrives marked high importance shows a
red mark in the mail list, also for a conversation with such a message in it.

## Read receipts

Some senders ask to be notified when you read their message. Flectar Mail sends
no such read receipt unless you choose otherwise with **Read receipts** in
Settings → General → Reading. **Never send**, the default, leaves the requests
unanswered. **Ask each time** shows the request above the message, with **Send
receipt** and **Ignore**. **Always send** sends one when you open the message,
but still asks first when a request looks unusual: the receipt would go
somewhere other than where the message came from, or to several addresses, or
the receiving server couldn't confirm who sent the message, which only
[Gmail and Microsoft accounts](#remote-images) can. Mail in Spam,
mailing lists and other automated mail, and your drafts and sent mail never
get one.

A receipt says only that the message was shown on your screen, as the
standard puts it (RFC 8098). Sending one or ignoring the request answers it for
good, and IMAP and JMAP servers usually keep that answer, so your other devices
don't ask again.

On a personal Microsoft account connected through Microsoft Graph, a message
whose sender asked for a receipt stays unread on the server and your other
devices, even once you read it here. Microsoft doesn't let Flectar Mail take
back such a request there, so marking the message read could send the receipt
without asking you.

To ask for a receipt yourself, choose **Request a read receipt** under **More
options** next to **Discard** in the composer. The message then asks to send
the receipt to the address it's from. **Request read receipts** in the
account's mail settings, under the message format, makes new messages from
that account ask by default. Recipients and their mail programs are free to
ignore the request, and many do. The copy in Sent is marked as answered where
the server keeps that, so no mail program answers your own copy.

When a receipt comes back for a message you sent, the message lists it under
**Read receipts** at its end, after any files shown there, with when it was sent:
**Read by** when your message was shown, **Deleted by** when it was deleted,
read or not, and **Received by** when the recipient's mail program handled it
without showing it, such as with a rule. A long list shows the first two
receipts and a button for the rest. Deleting a receipt keeps what it said on
your message.

## Remote images

Loading an image from the web can tell a sender when you read their mail.
Flectar Mail blocks these images by default. Choose **Load images** to see
them just while that message stays open.

Images that a message shows through its styles follow the same rules, such as
a sharper logo for a high-resolution screen. Until one loads, or if it can't,
you see what the message has in its place.

**Always load…** adds the sender to your allowed senders across all your
accounts, as the one address or as everyone at its exact domain. Allowing
`shop.example` leaves `news.shop.example` blocked. At shared domains that
Flectar Mail recognizes, such as `gmail.com`, you can allow only individual
addresses. The same limit applies to imports and Sync. Upper and lower
case in an address make no difference.

Images from an allowed sender load only in incoming mail outside Spam, from
a sender you haven't blocked, when the receiving server reports that the
message passed DMARC with a DKIM signature from the sender's own domain.
Other mail offers just **Load images**, including mail that passed only
Microsoft's own check, which still shows as verified. This check can't tell
which person at that domain sent the message. A mail that carries other
messages, such as a forward sent as an attachment or a digest, keeps its
images blocked too, since others wrote those messages.

Flectar Mail can verify senders only in Gmail and Microsoft accounts, so
**Always load…** appears only there. It relies on the result their servers add
at the top of each message they receive. On other servers, that result could
come from the sender instead. A Microsoft mailbox added through Exchange can't
verify senders either. In your other accounts, mail from an allowed sender keeps
its images blocked until you choose **Load images**.

Open **Allowed senders** under Settings → General → Reading → Remote images
to search or remove them. You can have up to 512 addresses and domains in
all. [Flectar Mail Sync](#flectar-mail-sync) carries additions and removals
to your other devices.

**Load images from all senders** lets mail load images, including tracking
pixels, and turns on sender icons too. Mail in Spam and mail from senders you
blocked keep their images blocked. There, **Load images** still shows them for
the message you have open.

**Export…** saves the list as a plain text JSON file. Keep it private since
it contains email addresses. **Import…** shows the new addresses and domains
for you to review before adding them. Restoring a backup can remove allowed
senders but never adds new ones.

A message can hold more or larger images than the reader shows. It then says
that some images can't be shown because of their size or number, and marks the
place of each. Right-click such a place, or press and hold it on a phone, and
choose **Open image**. An image from the web opens in your browser, and only
if images may load in that message. One that came with the message opens like
any other attachment, and **Save image** keeps a copy.

## Links

Links in mail open and copy without the codes senders add to track your
clicks, such as `utm_source`, `fbclid` or `gclid`, and the address shown when
you point at a link leaves them out too. Only codes that browsers and privacy
tools also remove go. Links to unsubscribe or to view a message in a browser
keep theirs, since those pages need them to know who you are, as do links a
security service has wrapped and a few sites known to need them. **Remove
tracking from links** in Settings → General → Reading keeps every link as it
came.

Pointing at a link, or moving to it with Tab, shows its address at the bottom
of the message. On a phone a long press on a link shows it above the link's
menu. The address leaves out any user name and password, which can make its
start look like another site, and a site name longer than 64 characters loses
its start rather than its end, which says whose site it is.

Before a link opens, Flectar Mail checks where it goes. When the link's text
is an address on another site than the one it opens, such as
`https://www.paypal.com` on a link to another site, it asks whether to go to
the site the text names, go to the link's own site anyway, or cancel. Senders
sometimes do this to see who clicks, and scams do it to pass for a site you
trust. A link to a numeric address on the internet gets a stronger warning.
Links that a mail service's link checker wraps, such as Microsoft Safe Links
or Proofpoint URL Defense, are compared by where they lead.

A site whose name has letters that could pass for others, such as Cyrillic
letters that look Latin in `аррӏе.com`, shows in ASCII instead, as
`xn--80ak6aa92e.com`, and Flectar Mail asks before opening it. Other names,
such as `bücher.de` or `пример.рф`, show as written.

## Hiding from screen sharing

On Windows and Android, turn on **Hide from screen sharing** in Settings →
General → System to keep Flectar Mail's windows out of screen sharing,
recordings and screenshots. You still see them yourself. Neither system
guarantees that every app respects it.

Notifications, the tray icon with its menu, and the system's own file dialogs
stay visible. Messages and drafts in windows of their own are named "Flectar
Mail" in the taskbar, and not by their subject. On Android the picture in the
app switcher is empty too, and the app usually doesn't show on a screen you
cast to.

Remote control and remote desktop don't show the window either, so if you turn
this on from afar, you can turn it off only at the device itself.

## Links to a message

**Copy link** in a message's **More** menu copies a link to the message, for
your notes, a task list or an event. The list's right-click menu has it too, and
for a conversation it takes the newest message, and for a message opened in the
list that one. The link is a `mid:` address
([RFC 2392](https://www.rfc-editor.org/rfc/rfc2392)) made from the message's
Message-ID, so it holds nothing else of the message, and it works on each of
your devices that has the message. Drafts have no link, and neither has a
message that came without a Message-ID.

On Linux, Windows and macOS, opening such a link in another app shows the
message in Flectar Mail, whatever folder it's in, once Flectar Mail is the app
for `mid:` links. So does `flectar-mail` followed by the link in a terminal. On
any device, a phone too, paste the link into the search field, and the message
opens. In a conversation, only the message the link names and those you go on to
are marked read. When several messages have the same Message-ID, the list shows
them all and one that isn't in Trash or Spam opens. When the message isn't on
this device, Flectar Mail says so, and **Search on server** at the end of the
list looks for it there. `mid:` links inside a message don't open.

## Calendar invitations

A message with an invitation shows a card above it with the event's day and
time, where it takes place, who organizes it, who else is invited, and how many
guests have accepted.
It also says when the event clashes with others in your calendar. **Accept**,
**Maybe** and **Decline** answer it, and your answer stays selected, so another
click changes it. **Join** opens an online meeting, and the calendar button
opens the event in the calendar.

Your answer reaches the organizer once, from wherever the event is kept.
Microsoft and Google calendars answer through their own service, a CalDAV or
JMAP server that schedules for your address tells the organizer itself, and
otherwise Flectar Mail emails a reply from the address the invitation was sent
to.

**Add invitations to my calendar** in Settings → General → Reading decides which
invitations join your calendar as they arrive: **From everyone**, **Only from
people I know** (the default), or **Only when I answer**. People you know are
those you've emailed or have in your contacts, also in an address book someone
shares with you, when your mail server confirms the message really comes from
them, since a sender's address alone is easy to forge. Only
[Gmail and Microsoft accounts](#remote-images) can confirm that. Any other
invitation waits in its message, and answering it adds it. An event only shared
with you, rather than an invitation, has **Add to calendar**, and invitations in
imported mail wait for an answer too.

Calendar files attached to a message, such as tickets and bookings, get the
same card. Besides text/calendar, the type invitations use, that's
application/ics files and `.ics` files sent as application/octet-stream, up to
1 MiB each. When a file holds several events, the card shows the first and says
how many more there are, and its button adds them all. An invitation also
attached as a file shows one card, and calendars inside a forwarded message
stay that message's files.

The card also shows updates, cancellations, and answers to your own
invitations. A cancelled event in a calendar you can change offers **Remove
from calendar**, which takes it out without telling anyone. An invitation that a
newer version has replaced says so and is answered from the newer one.
Invitations in Spam or Trash, or in a folder inside them, and from blocked
senders, stay out of your calendar, so their card has no answers.

An invitation to one occurrence of a repeating event, such as one meeting of a
weekly series moved to another day, is answered for that occurrence alone.
Invitations can also be answered from **My response** in an event's details in
the calendar, called **Response** where the answer is someone else's, and for an
occurrence of a repeating event Flectar Mail asks whether the answer is for
**This event** or **All events**.

In the calendar, an invitation waiting for your answer is outlined, and
declined or cancelled events are faded with their title struck through. An
invitation reminds you of itself only once you accept it or answer **Maybe**,
so one you haven't answered, such as calendar spam, stays quiet.

An event's details show its location and description as they were written,
with web and email addresses as links. Click one, or reach it with Tab and
press Enter. **Join meeting** opens the event's online meeting, which comes
from the conference link its calendar gives or from a link to a meeting
service such as Zoom, Google Meet, Microsoft Teams, Webex or Yandex Telemost.
An event's own web page shows under **Link**. One meeting of a repeating series
changed on its own, such as one moved to another room or given another meeting
link, shows its own title, place and link in its details and its reminder, and
**Join** opens that link.

## Translation

Flectar Mail translates messages in other languages through a service you
choose in Settings → Translation. DeepL works with your own API key, Microsoft
Translator with the key of your own Azure Translator resource,
[Google Translate](https://translate.google.com) with your own key for the
[Cloud Translation API](https://cloud.google.com/translate), LibreTranslate with
your own server or libretranslate.com, and a model with the AI server you set up
in Settings → AI. None of your mail is sent anywhere until you translate a
message, or ask for a language to be translated always.

For Microsoft Translator, create a Translator resource in the Azure portal and
copy one of its keys. Azure has a free tier. Enter the resource's region too,
such as `eastus`, unless the resource is global. **Save** checks both with the
word "hello", which Microsoft doesn't count toward your characters. Azure in
China, Azure for the US government and resources with network rules aren't
supported, as they need an address of their own.

For Google Translate, turn on the Cloud Translation API in a Google Cloud
project that has billing, and create an API key there. Restrict the key to the
Cloud Translation API, but not to websites or apps, as Google would then refuse
it. **Save** checks the key by asking Google for its languages, which sends none
of your text.

When a message is in a language you don't read, a bar above it offers to
translate it. Flectar Mail finds the language on your device, and counts the
app's language and your system's languages as the ones you read. The bar's menu
translates a language always, or never offers it again. **Translate message**
in a message's menu works on any message. The translation shows in place of
the message, links and formatting included, and **Show original** brings the
message back. A reply or a forward takes what the sender wrote along, not the
translation. Translations stay on your device for 15 days, so a message opened
again isn't sent again, and search never sees them.

When the service leaves out parts of a message, those stay as they were and
the bar says so. **Try again** asks only for the missing parts. A translation
with parts missing isn't kept on your device.

In the composer, **Translate** in the toolbar translates the selected text, or
the whole message when nothing is selected, into the language you pick. A
reply starts with the language of the message it answers, and after that the
language you used last. The translation takes the place of the text as one
step that Undo takes back. With an AI server set up, Translate is in the
composer's writing tools menu instead.

With a free DeepL key, DeepL's terms let it keep the text it translates, and
don't allow personal data, which mail usually holds. With a paid key, DeepL
keeps the text only as long as it needs to translate it, and doesn't use it to
improve its services.

Microsoft Translator receives the text you translate, but not the message's
subject, at the closest Azure data center that is available. Microsoft doesn't
store the text or use it for training.

Google Translate receives the text you translate too, but not the message's
subject. Google [holds it in memory](https://docs.cloud.google.com/translate/data-usage)
only while it translates, and doesn't share it or use it for training.

A LibreTranslate server or the AI server receives the text of what you
translate.

With Google Translate chosen, Flectar Mail translates with
[Google Translate](https://translate.google.com) through the
[Cloud Translation API](https://cloud.google.com/translate). Google's badge
stands beside each translation it made. In the composer it goes once you change
the translated text.

> THIS SERVICE MAY CONTAIN TRANSLATIONS POWERED BY GOOGLE. GOOGLE DISCLAIMS ALL WARRANTIES RELATED TO THE TRANSLATIONS, EXPRESS OR IMPLIED, INCLUDING ANY WARRANTIES OF ACCURACY, RELIABILITY, AND ANY IMPLIED WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT.

## AI

Flectar Mail can summarize conversations, suggest replies and help with what
you write, with an AI server you set up in Settings → AI. Any server with the
OpenAI chat API works, such as Ollama or LM Studio on your computer, or a hosted
one with your API key. Nothing is preset, and nothing is sent until you use one
of these features.

**Summarize conversation** in a message's menu shows a summary above the
conversation, with what to do next and a proposed reply. **Reply with this**
opens a reply with that text to edit, and **Suggest replies** offers short
replies to pick from. Select text in a message and choose **Ask AI** in its
menu to have it explained, or to run one of your own prompts on it. The answer
shows in the same place.

In the composer, the writing tools first in the toolbar proofread the selected
text, or the whole message above your signature when nothing is selected, or
run one of your prompts on it. Only the words that change are replaced, so
formatting, links and pictures stay, and Undo takes the change back in one
step. You write your prompts in Settings → AI, each a name and what it asks
for, such as Shorter with "Make it shorter, keeping what matters."

The server gets only what you use a feature on, the conversation you summarize
or the text you work on. It gets the text a message shows, not text a sender
hid in it, and messages reach it as data, marked as not being instructions.
Answers are plain text, without links or pictures, and marked as written by AI.
A summary also says when a message tries to instruct the AI, and lists links,
addresses and phone numbers it has that the messages don't, which shouldn't be
trusted. A long conversation is summarized from its newest messages, and the
summary says how many older ones it leaves out. A server on your computer or
local network gets less at a time, as local models read less at once.

## AI agents

Settings → AI agents lets an AI app on your computer, such as a desktop
assistant or a local model, read your mail through the Model Context Protocol
(MCP). This is separate from the AI features in Settings → AI, and access
stays off until you turn it on. The agent's app starts `flectar-mail mcp`, which hands each request to
Flectar Mail while it runs, so mail still syncs in one place.

Agents can list your accounts, folders and labels, list and search messages,
read messages and conversations as plain text, list your rules, search contacts
and list calendar events, and nothing more unless you allow it. You choose which
accounts they can read, mail imported to this device among them, and for each
account which folders. Spam and Trash stay out until you add them, since junk
mail is where hostile instructions are most likely to hide. A message stays
out when any folder or label it's in is hidden from agents, even if it's also
in one they can read, such as Gmail's All Mail. Encrypted messages are
withheld, and passwords, sign-in tokens and keys never reach an agent.

Agents read only the mail that Flectar Mail stored, so each list of accounts,
list of messages and search also tells them how far sync got for each account
it covers: up to date, catching up, not synced on this device, needs sign-in,
offline, or waiting because the server asked Flectar Mail to wait. An account
is up to date only after a complete sync of its Inbox. That sync must have
started after Flectar Mail started, after you last changed the account's mail
history setting, edited its server or turned on sync for one of its folders,
and after the account was last offline, waiting or in need of a sign-in. It
must also have started in the last 15 minutes, or in the last two of the
account's intervals between checks if that is longer. When your computer wakes
from sleep or its network comes back, each account that checks by itself is
catching up until its next complete sync. An account that checks only when you
ask keeps its state, and the answer always says when it last synced. Each
other folder in the list must also have the mail of the mail history setting.
New mail in these folders can come a little later than in the Inbox. Folders
that this device leaves out, or that the server refuses to sync, don't hold
the account back, and the answer names them. Each answer also gives the date
from which the account downloads mail, as older mail can be only on the
server. A list of a folder gives the number of its unread messages that are
only on the server, when a sync could tell. When mail can be missing, the
answer says so in a sentence too. An agent's request never starts a sync, and
the words of a server's error never reach an agent.

With Save attachments on, an agent can save an attachment of a message it can
read as a new file on your computer, for example to file invoices. It gives the
path, and Flectar Mail never replaces a file there, also when another program
adds one at the same time. It doesn't save in hidden folders, in the folders
where apps keep their settings, in the folders where the system finds programs
(the folders on PATH and the autostart folders), or in its own. The new file
never gets permission to run as a program. Windows has no such permission, so
there a program such as an `.exe` or a `.bat` gets `.download` added, and so
does a shell file such as a `.lnk` or a `.url`. Characters that change the
direction of text are taken out of the name. The agent chose the rest of it, so
it stays as it is, and a name that no file can have is refused. The attachments
of drafts and encrypted messages are withheld. A saved file comes from the
sender, so examine it before you open it. The Flatpak can save only in folders
that you share with it, and its error tells the agent how you share a folder.

With Write drafts on, agents can also save plain-text drafts, new messages or
replies, in Drafts for you to check and send yourself. An agent can change its
own draft until you edit it or move it to Trash or Spam, and never anyone
else's. When you open an agent's draft, it gets your default signature, and a
reply shows the message it answers below. If it also goes to someone who wasn't
part of that message, or quotes something itself, **Add the quoted text back**
adds the message instead. The agent sees neither.

With Attach files on too, an agent can attach files from your computer to its
own draft. It's off until you turn it on, and an agent can remove its files
from its draft without it. A draft can hold 32 files, and 25 MB in all. The
agent gives the absolute path of a file, on Windows a path on a drive such as
C:\, and Flectar Mail copies the file into the draft at once. Later changes
to the file don't change the draft. When you open the draft, you see its
attachments. Examine them before you send the draft. Gmail and JMAP accounts
keep drafts on the mail server too. Thus an agent's draft goes to the server
with its attachments when the agent saves it, unless the account signs or
encrypts its mail with OpenPGP.

Agents can't attach a link, a folder or a device, hidden files and the files
in hidden folders, files in the folders where apps keep their settings, the
files of /proc, /sys and /dev, or the files of Flectar Mail itself. A link to a
folder doesn't open these places to them. The Flatpak sees only the folders
that you share with it, and when an agent names a file it can't see, the error
tells how to share the folder.

Three more switches let agents mark messages read or flagged, move them to the
archive, to Trash or to another folder, and add or take off your labels. They
can change messages only in folders they can read, move them only between an
account's own folders, never into or out of one other people may share, and
never delete anything for good. A shared mailbox's folders keep from agents
what they keep from you. Together agents can change 100 messages a minute.

An agent gets the [link](#links-to-a-message) of each message it reads or lists,
to put in a note or a task for you, and it can name a message by its link
instead of its number. A link to a message it can't read gets the same answer
as one to a message that isn't here. To change or answer a message whose link
several messages have, it has to give the number.

With Ask to send on, an agent can ask to send a draft. It opens in a window of
its own, with a note naming the agent, and it's sent only if you send it. One
draft opens at a time, and a message you're writing stays as it is.

Agents can also list the [rules](#rules) that sort your new mail, in their
order, with where each one runs and why, and count the Inbox messages that a
rule matches. A rule for one account shows only when agents can read
that account, and a rule for every account only when they can read them all. A
rule that moves or copies mail to a folder they can't read stays out of the
list.

With Write rules on, an agent can write a new rule or a change to one of your
rules. It opens in the rule editor in Settings, filled in, with a note naming
the agent, and nothing is stored until you save it. A text that is longer than
its field shows whole under it. Closing the rule without saving asks first, as
does closing or quitting the app. If Settings is already open, the page you're
on stays under the editor. While you have another rule or a dialog open, or are
writing a message, an event or a contact, the rule doesn't open, and the agent
is told to ask again. A rule you save works like any other, so it goes to the
mail server only where you already let Flectar Mail put rules. Turning a rule on
or off, deleting it, changing the order and running it on the Inbox stay with
you, and agents don't see your own filters on the server.

The page shows how to add Flectar Mail to Claude Desktop, Claude Code, VS Code,
Cursor, Zed, LM Studio and Codex, with links that add it to VS Code and LM
Studio, and the command any other app needs. Its activity log lists what each
agent did, without message content, and undoes what an agent changed for a
week after.

On OpenHarmony, AI agents are offered on 2-in-1 devices, where an agent's app
can work in a window beside Flectar Mail. Apps there can't start the
`flectar-mail mcp` command, so Flectar Mail serves the same tools itself, over
MCP's Streamable HTTP transport, at the address Settings → AI agents shows
while access is on. Only apps on the device can reach it, web pages can't use
it, and the address changes each time Flectar Mail starts or access is turned
on. Keep Flectar Mail open while an agent works, since the system pauses apps
in the background. And since apps can't open each other's files there, agents
can't save attachments or attach files, and they can't ask to send a draft or
write rules either.

What a message says comes from its sender. Agents are told to treat mail as
data, and message text reaches them between markers that say so, but no agent
is immune to instructions hidden in mail, so give agents only what they need.

## Flectar Mail Sync

Flectar Mail Sync keeps your accounts, preferences, signatures, profiles,
templates, blocked senders, snoozes, reply reminders and scheduled messages
the same on all your devices. Everything is end-to-end
encrypted before it leaves a device, so not even Flectar Mail can read it, and
there is no account to create: a 24-word recovery code brings sync back on a
new device. Your mail, contacts and calendars keep syncing with your mail
provider as before.

Turn it on in Settings → Sync. To add a device, choose **Add a device** on one
that already syncs. On the new device, choose **Sync with another device** on
the welcome screen or go to Settings → Sync. Choose **Scan QR code** on a phone
to scan the other device's screen. You can also choose **Use a code** on the
other device and type it into **Enter code**. The other way around, a computer shows
its own QR code with **Show QR code**, and a phone that syncs scans it from
**Add a device**. Android phones scan with Google Play services and HarmonyOS
phones with the system's scanner, neither of which needs the app to have camera
access. An iPhone asks for camera access the first time it scans. A device can
also join with your recovery code. Each device keeps its own mail checking, how
much mail history it downloads and what it downloads ahead of time, which
folders of an IMAP account it syncs, its proxy and server timeout, its
notifications and event reminders, and settings that belong to the device
itself, such as reduced motion, text size and the look.

Keyboard shortcuts you change go only to devices with the same operating
system, as their keyboards differ.

Accounts arrive with their passwords, so they work on a new device at once.
Google and Microsoft sign-ins go only to devices of the same kind. A
computer's sign-in reaches your other computers, and an Outlook sign-in made
on a phone reaches your other phones, so a new phone signs in to Gmail and
Outlook once. Every Android phone signs in to Gmail itself. App keys entered in
Sign-in settings go to your devices of the same kind too, so you type them once
for each kind of device. **Passwords and sign-ins** in Settings → Sync turns
all of this on or off for every device.

Removing an account from one device leaves it on the others, along with its
signatures, snoozes and reply reminders. It no longer syncs there until you add
it again on another device.

Flectar Mail Sync is a paid service, with a free trial, that pays for the
servers it runs on. Each contribution to Flectar Mail earns a free year of it,
see [CONTRIBUTING.md](../CONTRIBUTING.md).

## Mail on this device

Mail can also be kept on this device alone, outside every account, as an
archive of your own or to free up space on a mail server. On a computer,
**Move to** and **Copy to** list **On this device** with **New folder…**, which
creates a folder there and puts the mail in it, and **New folder** in the
sidebar can put a folder **On this device** instead of in the account. Its
folders then show under **On this device** in the sidebar, where you can add,
rename and delete them like any others.

Mail moved there is stored on this device before the original goes. It exists
nowhere else, so deleting one of its folders can't be undone. Settings →
Storage shows how much there is, exports it as mbox files, one per folder, or
deletes it, and database snapshots include it. Phones don't offer it until mail
has been imported there, since mail kept only on a phone is easily lost.

## Storage and backups

Settings → Storage shows how much space mail, attachments, offline files, and
databases use on the device. From the same page, you can export verified database
snapshots or transfer connected accounts, preferences, profiles, signatures,
manual sender addresses and email templates through a backup. Keep the
unencrypted JSON file private.
Passwords and OAuth tokens stay in the system keyring, so a restored device asks
you to sign in again.

A restored account's signatures and automatic copies are shown before they
are used. Choose which signatures to add to new messages and replies and
whether to restore the listed Cc and Bcc recipients for each new account.
Unchecked signatures are saved for manual use. Unchecked copies are omitted.
You can review long signatures in full in Settings and choose them there.
Existing accounts keep their choices. Choose the default sender address
again after you restore an account.

Backups can hold up to 16 MB, including signature pictures, and up to
1,000 email templates with names of up to 256 characters.
Restoring the same backup again adds no duplicate signatures or templates.
If a local template already uses a shortcut, the imported template is
available without that shortcut.

To use a restored sender address, open **Settings → Accounts**, choose the
account and go to **Signatures**. Choose **Edit**, check the name and where
replies go, then save the address. You can then choose it as the default.
Addresses your provider manages come from the provider when you sign in.

POP3 accounts download mail to this device and leave it on the server unless
you choose otherwise: each account can remove mail from the server after 7, 14,
or 30 days, once you delete it here, or as soon as it's downloaded, but never
before it's stored on this device. A server that doesn't allow leaving mail
there gets all of it downloaded, whatever the account's mail history, as mail
left there could keep newer mail from arriving. Their folders exist only on
this device, so snapshots include that mail, and removing a POP3 account or
deleting all data offers to export it first as mbox files, one per folder,
which other mail apps can import.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="../resources/screenshots/desktop-storage-dark.png">
  <source media="(prefers-color-scheme: light)" srcset="../resources/screenshots/desktop-storage-light.png">
  <img src="../resources/screenshots/desktop-storage-light.png" alt="Flectar Mail Storage settings with local usage, mail on this device, and a database snapshot">
</picture>

## Log and diagnostics

On a computer, Flectar Mail keeps a log of what it does and what goes wrong, so
that a report can say why an account doesn't connect. Settings → About → **Copy
diagnostics** copies the app's version, your system and the end of the log.
Nothing is sent anywhere, you paste it where you want it.

The log is made to be shown to others. It leaves out passwords, addresses,
subjects, the text of messages, file names, search words and what servers
answer. Of an error it says the kind, such as a refused sign-in or a connection
that timed out, and "other" for what it doesn't know.

It is in `flectar-mail.log`, with the part before that in
`flectar-mail.old.log`:

- **Linux**: `~/.local/state/flectar-mail`, or in `$XDG_STATE_HOME` if that is
  set, and `~/.var/app/com.flectar.mail/.local/state/flectar-mail` for the
  Flatpak
- **macOS**: `~/Library/Logs/Flectar Mail`
- **Windows**: `%LOCALAPPDATA%\flectar-mail\logs`, or
  `%LOCALAPPDATA%\Packages\<package family name>\LocalCache\Local\flectar-mail\logs`
  for a new install from the Microsoft Store or a managed package

Each file holds up to 512 KB and about a week. Deleting all data in Settings →
Storage deletes them as well. On Linux and macOS, the app shows warnings and
errors in the terminal it is started from, too. Only the file and **Copy
diagnostics** leave private things out, the terminal can show more. The
`RUST_LOG` environment variable sets another level for both, such as
`RUST_LOG=debug`.

On Android and HarmonyOS, the app writes to the system's log instead, which
leaves the same things out.

## Network and proxies

Settings → Network chooses how Flectar Mail reaches its servers. By default it
follows the system's proxy settings. Mail servers then go through the system's
SOCKS proxy, if one is set, and everything else through the system's web
proxy. Web proxies often refuse connections to mail servers, so mail goes
through one only when you enter it yourself.

The system's settings are Internet Options on Windows, the network settings on
macOS and iOS, the desktop's own settings on Linux (GNOME's, KDE's and others,
read through the desktop portal) and the Wi-Fi settings on Android, with
automatic proxy configuration scripts too. Proxy environment variables such as
`https_proxy` and `ALL_PROXY` come first when they're set, so a program started
with a proxy of its own keeps it.

You can also turn proxies off, or enter one by hand. A SOCKS5 proxy also looks
up the servers' names, so the network you're on doesn't see them. An HTTP
proxy carries every connection through CONNECT tunnels. A proxy's password
stays in the system keyring. Names and addresses you list skip the proxy, and
servers on this computer, such as a mail bridge, never use it.

Each account can follow the app's choice, connect without a proxy, or use a
proxy of its own, which its calendars, contacts and files follow too. A shared
mailbox you add starts with the choice of the Outlook account it opens with.

With a proxy in use, every connection goes through it, from mail, calendars,
contacts, files and signing in to pictures in messages, sender icons,
translation and the update check. When the proxy can't be reached, or turns a
connection down, Flectar Mail says so and doesn't connect without it. Proxy
settings belong to the network a device is on, so backups leave them out.

## Importing accounts and mail

The same import also brings accounts over from Thunderbird (a profile folder,
its Tools › Export archive, or `prefs.js`) and from Thunderbird for Android or
K-9 Mail (`.k9s` settings exports). You review each account before anything is
added: settings Flectar Mail can't reproduce, such as an Exchange server, are
explained instead of changed silently, and POP3 accounts keep their rule for
removing mail from the server. Thunderbird identities set to leave out the
`-- ` line above signatures keep doing so. Existing accounts are never
modified, and passwords are never imported.

For each new account, review the sender addresses and where replies go.
Extra addresses start checked unless they would become the default sender
or send replies somewhere other than that address or the account address.
You can add others later in Settings → Accounts.
Signatures are saved for manual use. Only the ones you select appear
automatically on new messages and replies.

Saved mail comes over the same way: Thunderbird's Local Folders and the mail
its POP3 accounts downloaded, mbox files such as a Google Takeout export or
Flectar Mail's own, `.eml` messages, messages Outlook saved as `.msg` files,
maildir folders, Apple Mail mailboxes, and ZIP archives of them. You pick the
files, several at once if you like, then the folders, with Trash and Junk left
out unless you check them, and the folder structure and read and starred states
come along. Mail that's already there is skipped, so a stopped import can
simply run again, and a long one can carry on in the background. Mail that
belongs to no account goes to **On this device**: folders kept only here, which
Settings → Storage can export or delete. It can also go into a POP3 account's
folders, or up to the server of an IMAP, JMAP or Gmail account, into a folder
of its own there.

## News about Flectar Mail

Settings → About offers news about Flectar Mail by email. **Subscribe** sends
the address in the field to flectar.com, and nothing else about you or your
device. A link arrives at that address, and the news starts once you've opened
it. Every email has a link to unsubscribe.

This device remembers the address, to show where the news goes. **Use another
address** offers the field again and leaves the first address on the list. The
HarmonyOS app doesn't offer the news.

## HTML rendering

To keep the client fully native and its memory use low, Flectar Mail renders
email HTML with [Blitz](https://github.com/DioxusLabs/blitz), a Rust HTML/CSS
renderer from the Dioxus team, instead of embedding a browser or WebView.

As far as we know, Flectar Mail is one of the first projects using Blitz for
arbitrary, real-world email HTML. Email markup contains plenty of unusual HTML
and CSS, so this pushes the renderer into demanding territory. We currently
carry several patches on top of Blitz and hope to upstream as much of that work
as possible over time.

If you find an email that renders incorrectly, please
[report it](https://github.com/flectar/mail/issues). This approach is still
experimental, but it is also a major reason Flectar Mail can remain so
lightweight compared with WebView-based clients built with frameworks such as
Tauri or Wails.

A message's menu has **Show HTML source**, the message's HTML to copy into such
a report, and **Show message source** (Ctrl+U, or Cmd+U on a Mac), the whole
message as it arrived with every header field, as the server delivered it, to
copy or save as a file. A conversation shows its newest message, and a long
message shows its first 512 KB, with all of it in the saved file.

Desktop builds offer two renderers in Settings → General → System:

| Renderer | Details |
| --- | --- |
| **CPU — Low Memory** | Selected initially. Doesn't initialize WGPU. |
| **GPU — WGPU** | Slint and Vello on a shared WGPU 30 device. A failed GPU startup falls back to CPU automatically. |

Changing the renderer takes effect after restarting the app.

When the graphics stack reports that it can't start, the app uses CPU for that
run and tries the GPU again at the next launch. It does the same when the
graphics device is lost while the window is open, as a driver update can cause.
A graphics driver can also end the app or never show its window. The app then
goes back to **CPU — Low Memory** at the next launch, or by itself after 30
seconds without an answer from the driver, and Settings says that GPU mode
could not start. Choose GPU again to retry, for example after a driver update.

## Smaller screens

The compact interface keeps the important actions within reach while giving
messages, events, and contacts the full screen when they need it.

Swipe a message in the list to the left to archive it, or to the right to mark
it as read or unread. The row uncovers what the swipe does, in color once it
has moved far enough, which an iPhone or an Android phone also lets you feel.
Let go then to do it, or move the row back first to leave the message as it is.
[Undo](#undo) works as it does for the same action chosen from a menu.

**Swipe left** and **Swipe right** in Settings → General → Reading choose what
each does: archive, move to trash, mark as read or unread, star, move to a
folder, snooze, move to spam, or nothing. A swipe does nothing where its action
has no use, such as archiving in Archive or in Sent, or where a
shared folder doesn't allow it. In Trash a swipe that moves mail there deletes
it permanently instead, after asking.
