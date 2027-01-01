# Design system

Flectar Mail's controls are one system. A button, a text field, a select and a
row of tabs share their sizes, corners, edges, type and focus ring, so they look
like they belong together wherever they meet. The values follow
[shadcn/ui](https://ui.shadcn.com) (its `new-york-v4` components), drawn with
the app's own theme colors, so every preset and custom theme keeps working.

The values live in `ui/design-system.slint`, the controls in `ui/components/`,
and how each control is drawn in `ui/looks/` (see Looks). Views pick a control
and a variant, never their own colors, corners or heights.
[`design-system/gallery.slint`](design-system/gallery.slint) shows every control
from the real components. Open it with
`slint-viewer --project-root . docs/design-system/gallery.slint`, and set its
`dark` property to see the dark theme.

## Values

| | Value | In `ui/design-system.slint` |
| --- | --- | --- |
| Small control | 32 px tall | `LayoutMetrics.small-control-height` |
| Control | 36 px tall | `LayoutMetrics.medium-control-height` |
| Large control | 40 px tall | `LayoutMetrics.control-height` |
| Phone control | 44 px tall | `LayoutMetrics.touch-target` |
| Corner base | 10 px, or 0, 5, 15 or 20 px from Settings' Corners | `LayoutMetrics.corner-base`, `LayoutMetrics.corners` |
| Control corners | 8 px, four fifths of the base | `LayoutMetrics.corner-radius` |
| Card and tab track corners | 10 px, the base | `LayoutMetrics.container-radius` |
| Small corners, such as a menu row | 6 px, three fifths of the base | `LayoutMetrics.small-radius` |
| Checkbox corners | 4 px, two fifths of the base, from 2 to 4.5 px | `LayoutMetrics.check-radius` |
| Button label room | 12 px each side | `LayoutMetrics.button-padding` |
| Field and select text room | 12 px each side | `LayoutMetrics.field-padding` |
| Edge of a button | 1 px of the text color at 13%, white at 12% in dark mode | `AppTheme.control-edge` |
| Edge of a field or select | 1 px `input-border` | `AppTheme.input-border` |
| Face of a button | lit from above, a step darker under the pointer | `AppTheme.control-face-top`, `control-face-bottom`, `control-hover-top`, `control-hover-bottom` |
| Neutral fills, faint to strong | the text color over the surface at 4.5%, 7.5% and 10.5% (5%, 8% and 11% in dark mode) | `AppTheme.fill-subtle`, `fill-hover`, `fill-pressed` |
| Under the pointer: a row, a ghost button, the strip's buttons, and a tab track | `fill-hover` | `AppTheme.muted-control-bg` |
| Toggle that is on, a selected list row | `fill-pressed` | `AppTheme.control-on`, `selected-row` |
| Shadow under an outlined control | 1 px down, 2 px blur, 6% black, light theme only | `AppTheme.control-shadow` |
| Shadow under a raised control, such as the chosen tab | 1 px down, 3 px blur, 12% black, light theme only | `AppTheme.raised-shadow` |
| Shadow under a primary or destructive button | its own color at 28%, light theme only | `AppTheme.primary-shadow`, `destructive-shadow` |
| A menu, and a select's list | the surface, a step lighter in dark mode, with a shadow of 16 px blur, 6 px down, in both themes | `AppTheme.popover-bg`, `popover-shadow` |
| A menu's highlighted row | `fill-hover` over the menu's own color | `AppTheme.popover-hover` |
| Destructive text, such as a menu's Move to trash | `destructive`, lighter in dark mode for 4.5:1 | `AppTheme.destructive-text` |
| Keyboard focus ring | the edge turns `accent`, with a 3 px halo of it outside | `FocusRing`, `LayoutMetrics.focus-ring-width`, `AppTheme.focus-ring`, `focus-halo` |
| Labels of buttons and tabs | 14 px at the default text size, medium weight | `TypeScale.body`, weight 500 |
| Values in fields and selects | 14 px, regular weight | `TypeScale.body` |

In the dark theme shadows don't read, so a control's border marks its edge on
its own. A disabled control keeps its look at half opacity, unless the look has
colors of its own for one (`ControlMetrics.inks-disabled`).

The neutral fills come from one scale, so a hovered row, a hovered toolbar
button and a tab track are the same gray everywhere. Being the text color over
the surface, they follow every palette and both themes. Use them, or the names
built on them, rather than a gray of a control's own.

Every corner follows the corner base, so one value makes the whole app squarer
or rounder, as shadcn derives its corners from one `--radius`. Settings'
Corners picks it: Square, Small, Default, Large or Larger set the base to 0, 5,
10, 15 or 20 px, and `src/corners.rs` applies the choice to every window. A
corner that isn't one of the named values is the base times its share, such as
`LayoutMetrics.corner-base * 1.2` for a 12 px corner at the default. Things
round by nature stay round, such as avatars, a switch's track, a radio button,
dots and progress bars, with `self.height / 2`. A checkbox never turns round.
Its corner stays between 2 and 4.5 px (`LayoutMetrics.check-radius`), so it
can't pass for a radio button. `scripts/check-design-corners.py` fails the
build when any file has a corner written in fixed pixels.

## Controls

**Button** (`button.slint`) is outlined by default, for most actions, with a
face lit from above. `primary` fills it with the brand color for the main action
of a view or a form, such as New email, New event or Save. Each view or form has
one primary button at most. `destructive` is for removing something, and
`selected` marks a toggle that is on, such as Bold, or the chosen one of a few
options, which looks pushed in. In a dialog that takes the keys itself, `chosen`
marks the button Return presses, and `shows-focus` puts the focus ring on it
once Tab has moved. An answer to a question is an `AnswerButton`, which a look
may draw in a form of its own. A button is 36 px tall, 32 px in a dense row and
44 px on a phone. Give it room for its whole label with
`min-width: max(64px, self.content-width)`. One that stands in a toolbar beside
its icon buttons says so with `toolbar`, and a look whose toolbars group their
buttons draws it as such a group.

**Icon button** (`controls.slint`) is ghost by default, with no fill until the
pointer is on it, for toolbar actions such as Previous and Next. `primary` fills
it, as for the floating New email button. Every icon button has a tooltip, on
hover and on keyboard focus. The look says how long the pointer rests before it
shows, where it stands and how it looks (`TooltipMetrics` and `TooltipFace`),
since Windows waits 0.8 s, a Mac 1.5 s and Material not at all. It is a 36 px
square, as tall as a control (`LayoutMetrics.desktop-icon-button-size`, shadcn's
`icon` size), so a toolbar's buttons and fields share one height, and 44 px on a
phone. In a dense row, such as a mail row's quick actions, it is a 32 px square
with a 16 px icon (`LayoutMetrics.small-icon-size`).

**Tabs** (`tabs.slint`) switch between views or sections, such as Day, Week,
Month and Agenda, or the sections of an account's settings. The chosen tab is
raised on a muted track. When the labels don't fit side by side, the tabs stack,
unless `stack-when-narrow` is off for a short set that always fits. In a
toolbar whose title they would cut, a menu button takes their place, as in the
calendar. Actions stay outside the tabs. Today moves whichever view is shown to
today, so it's a button beside them. The arrow keys move to the next or previous
tab and choose it, and Home and End go to the first and last, as the
[WAI-ARIA tabs pattern](https://www.w3.org/WAI/ARIA/apg/patterns/tabs/) has it.

**Select** (`select.slint`) chooses one value from a list. It looks like a text
field with a chevron, and its list looks like the app's menus. The list opens
under the field, or over it with the chosen value right on it where the look
says so (`MenuMetrics.list-over`). The keys follow the
[WAI-ARIA select-only combobox](https://www.w3.org/WAI/ARIA/apg/patterns/combobox/examples/combobox-select-only/).
Down, Alt+Down, Return and Space open the list on the chosen value, Up and Home
on the first value, and End on the last. In the list the arrows, Home, End,
Page Up and Page Down move, Return, Space and Alt+Up choose, Tab chooses and
moves on, and Escape closes the list and keeps the value. The value changes only
when one is chosen, so moving through the list or scrolling over it never saves
anything. Finding a value by typing its first letters isn't there yet.

**Menu button** (`menu-button.slint`) shows what its menu chose and opens that
menu: the choice's name, its dot where it has one, and a chevron. The menu is
the app's own and takes its entries as that one does. `on-bar` is for a button
on a bar, such as the one at the window's top, where a look draws it as that
bar's own buttons, `toolbar` is for one beside a toolbar's icon buttons, as a
button's is, and `selected` is for a choice that narrows what the view shows,
which a look may mark. The keys follow the
[WAI-ARIA menu button](https://www.w3.org/WAI/ARIA/apg/patterns/menu-button/).
Return, Space and Down open the menu on its first entry, and a press on the
button of an open menu closes it. The profile switcher is one
(`profile-switcher.slint`). Its profiles come from the Rust code as entries
(`ProfileMenu`), because Slint can't make one list out of another.

**Text field** (`LineEdit` in `controls.slint`) and **text area** (`TextEdit`
in `controls.slint`) take typed text. A text area is at least 80 px tall.
Screen readers call them by their `input-label`, or else by their placeholder,
so each one has at least one of the two. Longer text scrolls with the caret,
sideways in a text field (`line-input.slint`), which shows the start of its
text while another part of the window has the keyboard.

**Address field** (`AddressField` in `controls.slint`) takes email addresses
separated by commas, such as an event's attendees. It looks like a text field
and wraps the addresses onto more lines as they grow, up to five, then scrolls
to the caret. Return doesn't start a new line.

**Text menu** (`TextMenu` in `text-menu.slint`) is the menu of these fields, of
the recipient row, the composer's subject and an event's description, with Cut,
Copy, Paste and Select all. A right click opens it, and the Menu key and
Shift+F10 open it under the cursor. A password can be pasted but not copied.
The menu has the focus while it is open. A field's `has-focus` stays true
meanwhile, so it keeps its focus ring and doesn't save or make a chip yet.

**Recipient row** (`RecipientRow` in `composer-controls.slint`) is the
composer's To, Cc and Bcc. Each address is a chip that shows the person's name
when it has one, and a chip that isn't an email address takes the destructive
color. What's typed after the chips becomes one at a comma, a semicolon, a line
break or Return, or when the row loses the focus, so a list pasted one address
per line makes a chip of each. Clicking a chip opens a menu with its whole
address, Edit address and Remove, and its × removes it in one click. With
nothing typed, Left and Right move through the chips, Backspace chooses the
last one and removes a chosen one, as Delete does, Return edits it and Escape
lets it go. The lines grow with the text size, and the row shows five of them
before it scrolls. A long address scrolls sideways to keep the caret in view.

**Date field** (`DateField` in `date-field.slint`) takes a date. It shows the
date with its weekday in the UI language's words, and reads it back typed the
way that language writes dates, year first as ISO 8601 has it, or with a
month's name. A date typed without its year is the one nearest the field's.
Its calendar button opens a picker under the field, or in the middle of the
screen on a phone, with 44 px days. On a phone held sideways its heading goes
beside the days, as in Android's own picker. The picker always shows six weeks,
so it keeps its height, from the first day of the week in
`DateTimeFields.first-weekday`. It rings today and fills the date chosen, and
its heading opens the months of the year. The keys follow the
[WAI-ARIA date picker](https://www.w3.org/WAI/ARIA/apg/patterns/dialog-modal/examples/datepicker-dialog/).
Down and Alt+Down open it on the field's date, or on today when the text isn't
a date. In it the arrows move by a day and a week, Home and End go to the
week's ends, Page Up and Page Down move by a month and with Shift by a year,
Return and Space choose, and Escape closes it. `earliest` and `latest` limit
the dates it takes.

**Time field** (`TimeField` in `time-field.slint`) takes a time on the user's
clock, 12 or 24 hours as Settings has it. It can be typed in, as in the
[WAI-ARIA editable combobox](https://www.w3.org/WAI/ARIA/apg/patterns/combobox/examples/combobox-autocomplete-none/),
and Down, Alt+Down or its chevron open a list of times 15 minutes apart
(`step`), in the style of the app's menus, on the time nearest the field's.
The list keeps the select's keys.

Both read typed text when they lose the focus, on Return and before their
picker or list opens. Text they can't read stays for correction, the field is
marked, and `error` says what to type, such as "Enter a date such as Tue, Dec
8, 2026", for the form to show under the field. A form calls `commit()` before
it saves and moves to a field that returns false. `form-error` marks a field
with what the form finds wrong, such as an end before the start. The app gives
them the UI language's formats, today and the picker's days through the
`DateTimeFields` global, in `src/date_fields_ui.rs`.

**Search fields** are text fields with `filled`: a soft `fill-subtle` with no
edge at rest, which becomes an outlined field while it has the focus, as the
search fields of macOS, Android and GNOME do. The list's search is 36 px, as
tall as the icon buttons beside it, with the filter button inside it; a
sidebar's is 32 px. A toolbar's 40 px row centers them. They are `clearable`:
while there is text, a clear button as tall as the field sits at its end,
before the filter, and Escape clears too. Clearing puts the caret in the field,
and the button is not a Tab stop, as in the search fields of Windows, macOS
and GNOME. An empty field passes Escape on to the page, such as to close
Settings.

**Menu** (`PopupMenu` in `popup-menu.slint`) is the app's one menu, for a
button's menu and a right-click menu alike. In the default look it follows
shadcn's DropdownMenu and is the same on every platform: 4 px inside a 1 px edge
with the control corners, 32 px rows with small corners (44 px on a phone or a
tablet, however wide the window, `PopupMenuSpace.touch`), 14 px titles, checks
and icons in a 16 px column before the titles, a line between groups, and
destructive entries in red. Another look has its system's measures
(`MenuMetrics`, `MenuRowFace`) and may have the system show the menu (see Menus
and questions the system shows).

- Its entries are data, `PopupMenuEntry`. An entry that only applies
  sometimes is `hidden`, so one list covers every case. A line separates two
  shown entries whose `group` differs. `model` and `model-titles` add entries
  from a model after the fixed ones, and `trailing` comes after them.
- An entry can have a `dot` of its own color where an icon would be, such as
  a profile's, and a `detail`, a few words at its end. With `check-column` the
  checks keep the first column and the icons and dots have the next one, so an
  entry shows its check beside its dot, as WinUI's and AppKit's menus do.
- A submenu is a page. An entry with a `submenu` opens the entries whose
  `parent` names it, in place of the menu and under a Back row, as phone menus
  show them. The Windows look opens a second menu beside the entry instead, as
  WinUI does (`MenuMetrics.second-beside`). It opens after Windows' own wait
  when the pointer rests on the entry, and at once on a click, Return, Space or
  Right. A submenu has none of its own.
- Put the menu outside a layout. A button opens it with `open-below`, a button
  at the bottom of the window, such as a phone's floating button, with
  `open-above`, and a right click with `open-at`. It opens above its button
  when there's no room below, from the size each window keeps in
  `PopupMenuSpace`. A look may ask for room to the window's edges
  (`MenuMetrics.edge-room-x` and `edge-room-y`), as Material does. A menu that
  has none at its button's start then goes to the button's end.
- A phone's own bars cover the window's edges and take the presses there. Slint
  places a `PopupWindow` under them too, so give each one its place and height
  with `clear-x`, `clear-y` and `clear-height` of `PopupMenuSpace`.
- The keys follow the
  [WAI-ARIA menu pattern](https://www.w3.org/WAI/ARIA/apg/patterns/menubar/).
  The arrows move and wrap around, Home and End go to the ends, Return and
  Space choose, Right opens a page and Left goes back, and Escape and Tab
  close it. Opened from the keyboard, it highlights its first entry. A
  disabled entry can be highlighted but not chosen.

**A small panel** over the window, such as the composer's palette or a label
picker, stands on `PopoverSurface`, as menus do. A row in it that is lit takes
the surface's `row-fill`, and in a contrast theme its text takes
`ControlMetrics.contrast-ink`. `modal` is for one in the middle of a dimmed
window and `lit` for one that is a single button under the pointer. The colors,
the corner and the shadow a panel gives are the default look's alone. The others
give all that floats the same. A `PopupWindow` covers the window's help, so one
with help on its controls ends with `ActionTooltipLayer { popup: true; }`.

**The Mac's menu bar** (`ui/menu-bar.slint` and `src/menu_bar.rs`) is AppKit's
own and names every command, also those a toolbar or a right-click menu has,
under the headings a Mac's apps share. An item does what the app's button or key
does, in the window in front. One that can't act now is gray and never missing.
It shows its key from `ui/shortcuts.slint` unless that is a letter alone, which
types text elsewhere. Give a new command an item there.

**Badge** (`badge.slint`) shows a short status or count beside what it
describes, such as a folder's unread count, This device or Paid. As
shadcn's Badge, it has the control corners and 12 px medium text, and it's
20 px tall. `neutral` is a count or a plain fact, `word` a fact that has to be
read, such as Draft, in the color of the text, `accent` what's current or new,
`solid` a strong label such as a calendar's provider, and `destructive` a
problem. The accent tint is see-through, so a selected row's count still
shows.

**Switch** turns a setting on or off at once. **Checkbox** (`CheckBox`, with its
label) is for a form saved with a button, `SelectionCheckBox` chooses items in a
list, and **radio buttons** choose one of a few options shown together.
Checkboxes and radio buttons draw their edge in `AppTheme.secondary`, which is
darker than `input-border`, so they keep the 3:1 contrast WCAG asks of a
control's edge. Each of them sets `accessible-checkable: true` beside
`accessible-checked`, because Slint tells a screen reader nothing about the
state without it.

**Settings rows** (`settings-components.slint`) put a select or a switch on
their title's line, with a description under it.

**The pointer** over a control is `ControlMetrics.press-cursor`: the hand in the
default look, and the arrow in the looks of Windows, macOS and Android, whose
own controls keep the arrow and leave the hand to links. A link has the hand in
every look, so `TextLink` and what else opens an address name
`MouseCursor.pointer` themselves.

**Text on the accent** is `AppTheme.on-accent`, not white: the accent may be one
the user chose, and a light one takes dark text. Text on another color that
isn't fixed takes `ThemeUtilities.contrasting-foreground`, which is white where
that reads at 4.5:1 and black where it doesn't. Text in the accent's color is
`AppTheme.accent-text`, which some systems make darker or lighter than the
accent a button is filled with. A link in a message is `AppTheme.light-link` on
light paper and `dark-link` on dark. An error is in
`AppTheme.destructive-text`.

## Dialogs

A dialog is a card in the middle of the dimmed window, a `DialogSurface`. It is
as tall as its contents and scrolls them where the window is lower. What is
shared by several has a card of its own in `ui/components/`:

| | Card |
| --- | --- |
| A form | `FormCard`, a `FormSurface` (below) that scrolls with its title and its buttons on a page too low for its fields |
| Finding one of many, such as a folder, a label or a font | `PickerCard`, a search field over a list that arrows move through |
| What one account has, such as its folders or its calendars | `AccountListCard`, rows with a column for each switch |

A list that scrolls by itself never stands in a card that scrolls, where a finger
on it would move only the list. Where the card scrolls, the list shows all of its
rows.

A row in a picker (`ui/components/picker-card.slint`) is a `PressSurface` with a
`PickerRowArea` in it. While it is marked or pressed it has the `row-fill` of the
look's dialog, and in a contrast theme its text has `ControlMetrics.contrast-ink`
then.

Under the card an `InputShield` (`input-shield.slint`) covers all that is dimmed,
so that neither a click nor the wheel reaches it. A plain `TouchArea` takes only
the clicks. A phone's drawer has one over the page beside it as well.

Escape, Android's back and a mouse's back button close the one on top, and so
does a window's close button on a computer. For the last three `ui/app.slint`
counts up `DialogBack.presses`, or `DialogBack.view-presses` for a dialog that
Mail or the calendar opens over itself, and the dialog closes when its count
changes.

**What's new** (`ui/dialogs/whats-new-dialog.slint`) tells once after an update
what the release brought, and About shows it at any time. Its version and its
points are in `ui/whats-new.slint`. A release with a page of its own changes the
version there and puts its points in place of the last ones, so that their texts
leave the catalog too. A release without one leaves the file as it is. Until the
app has the page's version, the page stays hidden. A point is a short title and
one sentence that is true on every system it shows on. Run
`scripts/check-whats-new.py` before the tag, which names the languages that miss
a text. `src/whats_new.rs` says when the page opens.

**A question** (`ConfirmationDialog` in `confirmation-dialog.slint`) asks before
something is done that can't be taken back, or that covers more than the user
may think. Say in `title` what is about to happen and name the act on the button
that does it, Delete and not OK. It has Cancel, and one `alternative-label`
between the two at most. Return presses Cancel at the start in the default look.
`destructive` is off for a question that destroys nothing. Where Return would
confirm in another look, `safe-default` keeps it from that: set it on a question
that is there to make the user think, such as one about sending a password to
another site or sending without a subject. A key held down since before the
question, or pressed with Ctrl, Alt or Cmd, answers nothing. Give a reason that
arrives after the answer to `error`, and the question asks again with it, and
turn `can-confirm` off while the answer is carried out.
`DeleteQuestion` (`ui/dialogs/delete-question.slint`) is the one that asks
before a folder, a label, an address book, a calendar, a saved search or a
signature is deleted. `DiscardQuestion` (`ui/dialogs/discard-question.slint`) is
the one that asks before a form with unsaved changes closes. A form that has
nothing to lose closes without it. A new form gets a value in `UnsavedForm`
(`ui/unsaved-changes.slint`), tells `UnsavedChanges.answered` what was answered,
and joins the forms the app asks about before it ends
(`ask_about_unsaved_changes` in `src/window_controller.rs`).

**A form**, and any other dialog that is more than a question, is a
`FormSurface` (`ui/components/form-surface.slint`), a `DialogSurface` that has
the keyboard. So are the three cards above. Its `name` is what screen readers
call it. It has the focus as it
opens, keeps Tab and Shift+Tab inside, and calls `leave` for Escape. Escape
first closes what is open inside, such as a select's list or a date picker, and
ends a word that an input method hasn't finished. Say in `enter` which control
starts with the focus, `self.enter-first()` for the first one. A phone would
bring its keyboard up over the form for that, so there the form itself has the
focus, unless `typing` says that typing is what it is for, as in a new folder's
name. Call `start` when a step replaces the controls, and `hold-focus` when the
control that had the focus goes away. A question over a form gives the focus
back to the control that had it when it is called off. This follows the
[WAI-ARIA dialog pattern](https://www.w3.org/WAI/ARIA/apg/patterns/dialog-modal/).
Each window connects `FormFocus` (`src/form_focus.rs`) for it. A form of Settings
gives the focus back to the control that opened it, and so do the import and the
company directory, which the app's window has (`shared-form-open` in
`ui/app.slint`).

Add a new form to `FORMS` in `tests/form_keyboard.rs`, which opens each and goes
round it with Tab. `scripts/check-looks.py` asks for a `FormSurface` where it sees
a `DialogSurface`, and for the form's title in that test. It can't see a form
drawn on a plain `Rectangle` or another card, or whether the test has one whose
title comes from what uses it, such as a picker's, so look for those yourself.
Nor does it notice a new step with a title of its own in a form whose other
title is in the test.
Before a form that asks about its changes compares them, it calls
`FormFocus.finish-word`, since a word that an input method hasn't finished isn't
in its field yet.

It starts with a `FormTitle` and ends with `FormAnswers`, which puts
Cancel and the button that confirms where the look has them. A title beside the
form's close button is a `FittingTitle`, which on a phone wraps where every word
has room and otherwise ends in "…". Give `FormAnswers` other buttons as
children, with `has-others`, and they start the row. A form with a third way on,
such as a wizard's Back, ends with `ThreeAnswers`. Leave the room under the last
field to `above` and `below`, since a look may stand the buttons on a strip of
their own (`DialogSurface.foot`). The strip is as tall as the part's `foot`
says, or `DialogMetrics.form-foot` where the buttons are inside an `if`.

The buttons of both, and a question's answers, stand in a row while their labels
fit and stack where one doesn't (`StackedAnswers`), as in German on a phone.
`DialogMetrics.button-height` and `stacked-button-height` are their heights.

How a dialog looks, where its buttons stand and which one Return presses at the
start are the look's. Tab moves that choice to the next button in every look.

| | Default | Windows-style | Apple-style | Material-style |
| --- | --- | --- | --- | --- |
| A question's title | Beside its icon in a tinted circle | Large, without an icon | In bold at the text's size, at the start. Centered on macOS while it and the text take a line each | Large, centered under its icon |
| Its answers | At the end, the one that confirms last | Equal columns on a strip of their own, the one that confirms first | Side by side while two fit, else stacked with Cancel last | Text buttons at the end, the one that confirms last |
| Return | Cancels | Confirms | Confirms | Does nothing |
| Return where something is destroyed, or with `safe-default` | Cancels | Cancels | Does nothing | Does nothing |

## Sidebars

Mail, Calendar, Files, Contacts and Settings build their sidebars from the
same parts, in `sidebar-row.slint` and `sidebar-controls.slint`, with the
measures in `SidebarStyle`. Every sidebar has the same background.

On a computer the sidebar of Mail, Calendar, Files and Contacts is as wide as
somebody drags its edge (`SidebarResizeHandle`), between the look's
`sidebar-pane-min-width` and what the list and the message leave. Until then it
has the look's `sidebar-width`. `SidebarPane.width` is the width it has now, so
what stands beside the sidebar reads that.

- The top holds the workspace's primary button, such as New email, and
  `SidebarSearch` when the sidebar can be searched. Settings has no primary
  button, so its search is at the top.
- `SidebarGroupLabel` names a group in 11 px small capitals in the secondary
  text color: ALL ACCOUNTS for the rows that span every account, ACCOUNTS above
  the accounts, MY CALENDARS and SETTINGS. It keeps 12 px above it after
  another group and 12 px between its text and the first row, so it reads as
  part of the rows below. An action that adds to the group, such as the + that
  adds an account, sits at the end of its label.
- A row (`SidebarItem`, or `SidebarRowSurface` for rows without a folder's menu)
  is 32 px tall, with 2 px between rows, and 44 px in a phone's drawer. Its
  18 px icon sits after a 22 px gutter, which holds a folder's disclosure arrow,
  and its label starts 30 px after that. A count sits in a badge at the end.
  Hover is a neutral fill, and the one selected row takes the soft accent and a
  semibold label. Rows inside another row, such as subfolders or a storage's
  spaces, indent by 16 px.
- An account heads its rows with its picture or initials, its name and its
  address (`SidebarSectionHeader`, or `SidebarAccountHeading` where the rows
  don't fold).
- Icons take their own color, such as yellow for Starred, unless Settings'
  "Monochrome sidebar icons" is on. Then they are muted, and the selected row's
  icon takes the accent. `SidebarStyle.icon-color` applies that rule. A
  calendar's color shows in its checkbox in both modes, since it's the key to
  the calendar's events.
- Rows end where the primary button ends. A list reaches into the sidebar's
  12 px margin, so its scroll bar, which lies over a list's edge, sits there
  instead of over the rows' counts.
- Actions that aren't places, such as Files' Sharing activity and Transfers,
  sit in a foot under a divider. A storage shows how full it is there, with a
  bar and its sizes.

## On phones

- Controls are 44 px tall, and so are the rows of every menu and every select's
  list, which take that by themselves. A row of buttons stacks into full-width
  buttons whose labels wrap rather than get cut. Two buttons that may stay
  beside each other while both labels fit are a `ButtonPair`.
- The size of text follows the system's, which is larger than a desktop's: 14 px
  on Android and 17 px on an iPhone where a desktop has 12 px. The default look
  scales all of its text with it. The looks of those two systems have the
  system's own sizes instead, so that a title there is as large as in the
  system's own apps (`TypeScale` in their `tokens.slint`).
- Stacked buttons put the main action on top and Cancel at the bottom, as
  [Apple's alerts](https://developer.apple.com/design/human-interface-guidelines/alerts)
  do. Other actions go between them. A destructive action, such as Delete, goes
  last of these, just above Cancel, as far from the main action as it can be
  while Cancel stays at the bottom. When the main action is itself the
  destructive one that the person asked for, as in a dialog that asks before
  deleting, it goes on top. A warning whose risky choice overrides it, such as
  opening a link anyway, keeps the safe choice on top and the risky one just
  above Cancel. A narrow window or a long translation stacks the buttons in the
  same order, and Tab and screen readers reach them from top to bottom.
- Tabs stack when their labels don't fit.
- Each workspace's create action, such as New email, is the floating button in
  the bottom corner.
- The app draws behind the system's own bars, as
  [Android](https://developer.android.com/develop/ui/views/layout/edge-to-edge)
  and [Apple](https://developer.apple.com/design/human-interface-guidelines/layout)
  ask. The strip behind the status bar has the color at the head of the page
  that shows (`page-head` in `ui/app.slint`), and a page that opens inside a view
  names its color in the view's `DialogArea.ground`. A page runs on to the
  screen's end, and what ends it, its last row or a foot, keeps
  `WindowChrome.end-inset` clear of the system's bar there. A drawer and a dimmed
  ground reach both ends of the screen.
- A page scrolls from the screen's very side. Its scroll view takes the page's
  whole width and the rows or the fields stand in from it, since a finger that
  comes down beside them means to scroll as well. A drawer's list does the same,
  and a swipe across a message can start beside its row too (`SwipeRow.row-x`).
- The on-screen keyboard covers the end of the window. A dialog ends above it, and
  so does a page with a foot under its fields, such as the composer's bar with
  Send. Take `WindowChrome.keyboard-inset` for those, which is `end-inset` while
  no keyboard shows. A scroll view needs only `end-inset`, since Slint takes the
  keyboard off a scroll view's room by itself.
- A phone held sideways leaves little more than a row, a line of text and a bar
  above its keyboard. The rows above a text scroll there, and the text and the bar
  stay in view, as in the composer. On a small phone the composer's bar goes while
  the cursor is in a row, so that 24 px of the text are left to tap. A field
  without any room to show loses the cursor. One of several lines that is taller
  than the room shows the line with the cursor, which our copy of Slint sees to.
- A list below something else scrolls with it on a phone held sideways, such as
  the chosen day's events below the calendar's month. The bars above slide away
  as they do over a list alone.
- A list that a computer opens beside its button is a page of its own on a phone,
  such as an open message's labels. Its search field waits for a tap, since the
  keyboard would cover the choices (`PickerCard`). No row is marked for Return
  until something is typed or a key moves to one, as in Android's
  [touch mode](https://developer.android.com/develop/ui/views/touch-and-input/input-events#TouchMode).
- A tap into a field shows the keyboard again after it was put away, and
  Android's long press selects the word at the cursor. A `TextInput` sees to both
  by itself. Where the app draws the text and lays a `TouchArea` over the input,
  as for a message's text, Rust calls `input_method::text_pressed` once the press
  has moved the cursor and `input_method::show_keyboard_again` when the finger
  lifts.
- What a finger holds answers after the phone's own time, which people can choose
  on Android. Ask `TouchFeedback.left-to-hold` for the rest of it as a press comes
  and call `TouchFeedback.held` as the thing answers, so that the finger feels it.
  A swipe or a pull that acts once it has gone far enough calls `begun` and
  `armed`. Nothing else is felt, since
  [too much of it](https://developer.apple.com/design/human-interface-guidelines/playing-haptics)
  tells people nothing.

## Right to left

In a language that reads from right to left, such as Arabic, the whole interface
is the other way around. The sidebar is on the right, a row starts there with its
avatar, the arrow back points to the right, and a swipe that archives a message
goes to the right as well. A `.slint` file needs nothing for it. It is written
from left to right, and our copy of Slint changes the sides over in one place,
from which it draws, finds what is under the pointer and tells screen readers
where things are (`crates/i-slint-core/mirroring.rs`).
[WPF](https://learn.microsoft.com/en-us/dotnet/desktop/wpf/advanced/bidirectional-features-in-wpf-overview)
and [Windows' own mirrored windows](https://learn.microsoft.com/en-us/windows/win32/winmsg/window-features#window-layout-and-mirroring)
work the same way. So in a `.slint` file `x: 0px`, `left` and `padding-left` are
the side where the interface starts, and `right` is where it ends. The pointer's
place, `absolute-position`, where a popup opens and how far something is scrolled
count from the start too. In a `FocusScope` the arrow key to the right is the one
that leads on. A `TextInput` hands its `key-pressed` the key that was pressed,
since the arrows move its cursor by the side they point to, and a `@keys` shortcut
is the key it names.

The interface goes the way its language does (`src/direction.rs`). The app offers
no language yet that reads from right to left. Until it does,
`FLECTAR_RIGHT_TO_LEFT=1` turns the app around in any language. A test calls
`i_slint_core::mirroring::set_right_to_left` and sets `UiDirection.right-to-left`
(`turn` in `tests/right_to_left.rs`). The labels it then looks for can have the
marks that `@tr` puts around a value, so it drops those before it compares (`find`
there). `tests/text_fit.rs` lays every screen out in both directions and fails when
an element isn't where a mirror would show it. It compares places alone, so look
at a picture for the side of a text in its place and for what a `Path`, a shadow
or an image draws.

What still takes a thought:

- An email's page, code and any text that the Rust code lays out count from the
  left in every language. Put them in a part of
  `ui/components/left-to-right.slint`, whose inside keeps its sides, with the
  pointer's place and the arrow keys. A menu is always the interface's, so
  declare it outside such a part.
- Leave a text's `horizontal-alignment` as it is, or take `start`. A label and a
  field of one line then stand where the interface starts. In a field of several
  lines each paragraph stands on the side its letters start from, and an empty
  line on the side of the one above. A text that someone wrote, such as an event's
  description, does the same inside a `LeftToRight` if it wraps.
- An icon with a direction, such as an arrow or a reply, is drawn the other way
  around, and an icon of a thing, such as a clock, isn't. Views name both as
  `Icons.reply`. Add such an icon to `DIRECTIONAL` in `scripts/check-looks.py`,
  or to `DIRECTIONAL_IN` when only one set draws it so. Microsoft and Google say
  which of theirs to turn. `--fix` writes the reflection into the set's `rtl`
  folder. Apple's symbols turn by themselves where their names say so (see
  Looks).
- A name can be written the other way around than the line it is in. `@tr` keeps
  each value apart from the words around it, with marks that nobody sees. For a
  line without words, such as a sender and a subject with a dot between them,
  take `UiDirection.join`. `UiDirection.person-label` shows a name with its
  address, and `UiDirection.address-label` an address, a link or a host, whose
  parts would change places otherwise. Rust hands these to the interface as they
  are. It puts a line of several parts together with `direction::join`, a
  folder's place with `direction::path`, a list of people with
  `direction::people`, one of addresses with `direction::addresses` and any
  other with `direction::list`. Only what is shown has the marks. What is
  compared, copied, edited, printed or sent has none, and takes
  `translated_unmarked` or `UiDirection.unmarked` for a translated text.
- A subject reads the way of its own words. The "Re:" in front of them, a list's
  tag and the like don't count, as in
  [KMail](https://github.com/KDE/messagelib/blob/master/messageviewer/src/header/headerstyle_util.cpp).
  Slint asks the app about every text of one paragraph (`subject_right_to_left`
  in `crates/flectar-mail-core/src/display.rs`), so a view needs nothing for it.
  For a notification, take `display::subject`.
- Most Arabic countries have digits of their own. `Numbers.count` writes a number
  with those of the language, `Numbers.digits` one that is a text already, and
  `Numbers.more` one like "+3", whose plus is on the right of Arabic digits. The
  `{n}` of `@tr` needs none of them. A port, a version or a code to type stays as
  it is.
- A shortcut in a line with other text is `KeyboardKeys.text-in-line`, since the
  signs on an Apple keyboard would change places with it.
- `FileName` shows a file's name. Its type stays in view and comes after the name
  in every language.
- What the system draws goes the way the app does where that is possible, as for
  menus, alerts on an iPhone, the sidebar on a Mac and the title bar on Windows.
  A question on a Mac, the buttons of its windows and a file dialog go the way of
  the system's own language. A place that Rust gives the system, such as where a
  menu opens, goes through `direction::from_the_left`.
- A `Path`, the pixels of a picture and a shadow's offset stay as they are.
- `UiDirection.right-to-left` tells a view which way the interface goes. Few need
  it, such as a `Path` that points to a side, a text without letters, a label that
  names a side and a place that counts from the left in Rust.

## Looks

A control is in two parts. The control, in `ui/components/`, is what views use:
its properties, its size, its keys and pointer, its focus and its place in the
accessibility tree. Its face, in the look's folder, is how it looks in each
state: the fill, the edge, the shadow, the text and the icon. The control hands
the face its content and its state and leaves the drawing to it, so how a
control behaves is written once, whatever it looks like.

A look is a folder in `ui/looks`, and `ui/looks/flectar` is Flectar Mail's
own. It holds what differs from one look to the next:

| In the look's folder | What it gives | The app takes it from |
| --- | --- | --- |
| `tokens.slint` | `LayoutMetrics`, `AppTheme` and `TypeScale`: the sizes, the colors and the sizes of text. Then the measures of each area of the app, such as `SidebarMetrics` and `MailListMetrics`, and `ControlMetrics` for what holds for every control | `ui/design-system.slint` and `ui/typography.slint` |
| `font.slint` | `Typeface`, the font every window is set in | `ui/typeface.slint`, which only a window imports |
| A file for each face | The faces below | `ui/look.slint` |
| A file for each part | The parts below | `ui/look-parts.slint` |
| `icons.slint` | `Icons`, the icons by role | `ui/look.slint` |
| `scroll-view.slint` | `ScrollView` and `ListView` | `ui/scroll-view.slint` |
| `host.slint` | What the Rust code sets in this look while the app runs: the colors its system chose, how the scroll bars show, the material of the window's ground or its sidebar, and the Apple-style look's icons | `ui/look-host.slint`, which `ui/app.slint` exports |

Those seven files of `ui/` hand the look on. Controls and views import from
them, never from a look's folder.

### One look in a build

The app reaches its look as the Slint library `look`, and a build has exactly
one. `slint-project.json`, beside `Cargo.toml`, names Flectar Mail's own, and
`crates/flectar-mail-ui/build.rs` compiles that project. Building with the Cargo
feature of another look, such as `look-windows`, names that look's folder
instead, and asking for two looks fails the build.

A build with two looks to switch between was measured and turned down. A
second face that waits behind a condition costs every button about 650 bytes
and 14 allocations in the default look, and more once sizes depend on the look
too. With one look in a build, the code Slint generates for the default look
is the same, byte for byte, as if no other look existed.
`scripts/compare-generated-ui.py` shows that for a change.

The tools need to be told the look as well:

- `slint-viewer .` and `slint-compiler .` read the project file. Given a
  single file, they read it with `--project-root .`. An editor's Slint
  extension finds it by itself, for any file of the repository.
- `-L look=ui/looks/windows` shows another look, and wins over the project
  file.
- A `slint!` test reads no project file, so one that draws the app's UI names
  the look under its edition: `#[library_path(look) = "ui/looks/flectar"]`.

What differs between looks in a view is said in one of five ways, each free
for the default look:

- A value in the look's `tokens.slint`. The measures of one area of the app
  are a global of their own there, `SidebarMetrics` or `MailListMetrics`, and
  a view reads `SidebarMetrics.row-height` where it had a number. Slint folds
  such a global away, so the build holds the number as before.
- A choice between two values by such a value,
  `SidebarMetrics.group-labels-in-capitals ? @tr("ACCOUNTS") : @tr("Accounts")`,
  or such a value joined to the condition an element already has. Slint keeps
  the side this look takes, and the other look's text never reaches the build
  or its translations. Both sides have one type: a color beside
  `color.with-alpha()`, which is a brush, leaves a conversion in the default
  look's code. A value joined to a condition comes first in it,
  `ControlMetrics.contrast && root.selected`, or the whole condition stays in
  the build. Slint also settles which bindings are constant before it folds
  a choice. So where the other look's side reads a property of the view, the
  choice stands in each binding that uses it and not in a property of its
  own, and a binding that others read stays as it was.
- A face or a surface that stands where an element stood.
- A part, which stands where a control stood (see below).
- A slot, which stands around what a view already has (see below).

A value for a view goes in its area's global, never in `LayoutMetrics` or
`AppTheme`. The Rust code reads those two, so Slint keeps each of their
members in every build.

A view never gains an element behind a look's condition, since Slint keeps
part of it in every build. Nor does it place a component of the look that has
nothing in it and only draws: Slint keeps that one too, as a component of its
own. Where one look leaves out an element that has no condition of its own, it
gives it no height and no text. Where one look adds something of its own, a
title over a list or a button beside it, the view puts a slot around what it
has and the look draws the rest.

| | From `ui/look.slint` |
| --- | --- |
| `Button` | `ButtonFace` |
| `IconButton` and the buttons built on it | `IconButtonFace` |
| `LineEdit`, `TextEdit`, `AddressField`, and through them the date and time fields | `FieldFace` |
| `Select` | `SelectFace`, and `SelectOptionFace` for a value in its list |
| `MenuButton` | `MenuButtonFace` |
| `Tabs` | `TabTrackFace` for the track and `TabFace` for each tab |
| `Switch`, `CheckBox`, `SelectionCheckBox`, `RadioButton` | `SwitchFace`, `CheckBoxFace`, `SelectionCheckBoxFace`, `RadioButtonFace` |
| `TextLink`, `Badge` | `TextLinkFace`, `BadgeFace` |
| A sidebar row | `SidebarRowFace` |
| Keyboard focus | `FocusRing` |
| A scroll view's bar, in the looks that draw their own | `ScrollBarFace` |
| A tooltip | `TooltipFace` |
| A menu, a select's list, the date and time pickers, a small panel | `PopoverSurface` |
| A menu's row, and the line between two groups | `MenuRowFace`, `MenuLine` |
| The card of a dialog | `DialogSurface` |
| A form's title | `FormTitle` |
| What a question says | `QuestionWords`, or `QuestionHeading` for one that asks for more than an answer |
| A menu, a select's list or a question that the system shows | `SystemMenu`, `SystemAlert` |
| A notice over the window, such as Message sent | `NoticeSurface` |
| A card of settings | `CardSurface` |
| A row of the message list | `ListRowSurface` |
| A row that shows where it is pressed | `PressSurface` |
| A workspace's sidebar | `SidebarSurface` |
| What a workspace stands on | `PageSurface` |
| The bar at the window's top, with the tabs or without | `TabStripSurface` |
| The bars at the top of a phone's list | `CompactBarSurface`, and `CompactBarStrip` behind the system's status bar |
| The navigation at the bottom of a phone | `CompactNavSurface` for the bar and `CompactNavItemFace` for each destination |
| Icons | `Icons` |

A face takes its control's content, such as `text` and `icon`, and its state:
`enabled`, `hovered`, `pressed`, `focus-visible`, and `checked`, `selected`,
`chosen`, `current` or `open` where the control has them. It takes every state
its control has, even one it draws nothing for, since Slint drops an input that
nothing reads. It tells the control how much room its content needs, as
`content-width` and `content-height`, and the control sizes itself from that.
A size or an inset that is the look's to choose, such as a switch's
`natural-width` or a field's `text-inset`, is an `out` property of the face
with a plain value, which Slint folds into the control.
A face only draws: it has no touch area, no focus and nothing for the
accessibility tree.

A control places `FocusRing` around itself for keyboard focus. A look whose
faces draw the focus in their own shape, a pill or a circle, says so with
`ControlMetrics.faces-draw-focus`, and `Button`, `IconButton` and `Select`
then leave the ring out.

Where each use of a control can bring its own colors, such as an icon button's
hover fill or a sidebar's selected row, the control works out the color for the
state it's in and hands the face that one `fill`.

A part is what a look puts together in its own way out of the app's controls.
A view names the part where it would name the control, and the look says what
stands there. In the default look each part is the control itself under the
part's name, `export { IconButton as RailButton }`, which Slint builds exactly
as it builds the control. Another look may wrap the control or draw something
else that takes the same properties.

| | From `ui/look-parts.slint` | In the default look |
| --- | --- | --- |
| A destination in the desktop rail | `RailButton` | `IconButton` |
| A sidebar row's unread count | `SidebarCount` | `Badge` |
| The switch at the end of a Settings row | `SettingsSwitch` | `Switch` |
| The mail sidebar's main action | `SidebarAction` | `Button` |
| The active tab of the tab strip | `ActiveTab` | `ActiveTabShape`, the strip's own shape in `ui/components/tab-shape.slint` |
| The answers to a question | `QuestionAnswers` | `AnswerButton`s in a row, or a stack where they don't fit |
| The buttons a form ends with | `FormAnswers`, or `ThreeAnswers` where there is a third way on | `Button`s in a row |

A surface is a face that takes contents. Use `CardSurface` for a card,
`FormSurface` for a dialog and `PopoverSurface` for what floats over the
window, in place of a `Rectangle` with an edge and corners of its own. A row of
the message list stands on `ListRowSurface`, where a look that rules its lists
draws the line between two rows. A row that draws its own fill, in a list of
files or contacts, is a `PressSurface`. It tells the look where the pointer went
down, and the Material-style look has its ripple start there. On an iPhone the
Apple-style look fills the row under a finger with a chosen row's gray.

A notice stands on `NoticeSurface`, which also gives the colors of what is on it
(`ink`, `action-ink`, `error-ink` and `hover`), since Material's stands on the
inverse of the theme.

A scroll view and a list come from `ui/scroll-view.slint`. In the default look
they are Slint's own. A look whose system has scroll bars of its own hands on
the ones of `ui/components/scroll-view.slint`, whose bars take their drawing and
their ways from `ScrollBarFace`: how short the thumb gets, how long the bar
stays, whether a press beside the thumb pages or jumps, whether it has arrow
buttons and whether it shows as soon as the pointer moves. What the user set for
scroll bars in the system comes in through `ScrollBars`, one of the globals the
Rust code sets. Never take `ScrollView` or `ListView` from Slint's
`std-widgets`, or that one place keeps Slint's bar in every look.

Three surfaces carry the window's panes: a workspace's sidebar stands on
`SidebarSurface`, the workspace on `PageSurface` and the bar at the window's top
on `TabStripSurface`. Each is the base of a shared component's root, as in
`WorkspaceFrame inherits PageSurface`, which Slint builds as it built the
`Rectangle` that was there. A look draws on them how its panes meet: the
Windows-style look the edge and the corner of the layer its content is on, the
Apple-style look the sidebar that reaches from the window's top to its bottom.

The navigation at the bottom of a phone is built the same way.
`CompactNavSurface` is the base of the bar's root and places the destinations,
which are its children. `CompactNavItemFace` is the base of each destination's
root, which adds the touch area and what the accessibility tree hears. A bar
may run across the window or float over the open view, and
`RailMetrics.compact-bar-floats` says which a look has. Where it is false, a
view's list, the fade at its end and its floating button end above the bar and
follow it as it slides away. Where it is true, the list runs on under the bar
to the window's edge and the button stays in the corner, at the bar's end. The
window tells the surface what such a bar has to know of the open view: whether
its floating button stands there (`action-beside`), and whether it keeps
something of its own above the bar, so that nothing scrolls under it
(`grounded`). `ControlMetrics.floating-button-size` is that button's size. The
bar is as much taller as the system's own bar under it, and its ground goes on
there. One that floats goes down into that room by
`RailMetrics.compact-bar-sinks`.

The bars at the top of a phone's list slide away and come back as the list
scrolls (`ui/components/hide-on-scroll.slint`). They stand on
`CompactBarSurface`, which hears whether the list has gone up under them
(`over-content`), as the search field on them does. `CompactBarStrip` is the
strip above them, behind the system's status bar, and has the color of whichever
page shows. In the Material-style look all three turn a tone deeper then, as an
app bar does. The other looks keep them as they are, and the Apple-style look has
a tablet's sidebar go up through the strip. `ControlMetrics.header-line` says
whether a phone page's title has a line under it.

A slot is where a look may add to a view. The view puts the slot around what
it already shows there, and hands it what the look might show and do: a
title, a count, a callback for a button. In the default look a slot is an
empty `Rectangle` with `@children`, which Slint removes from the build with
everything handed to it, so the view is built as if the slot weren't there.
Another look's slot is a real element: it gives the view's content a box of
its own and draws around it, above it or over it. These keep a slot free:

- It inherits `Rectangle` and sets none of its properties in the default
  look.
- It is never placed straight into a layout, and the view gives it no `x`,
  `y` or `z`. It goes around the layout as a whole, or around a child of a
  plain element. Slint keeps a `Rectangle` it would otherwise remove when a
  layout places it.
- A `PopupWindow` stays beside it, not inside.
- A text it shows comes from the view, so every look shares the translations.

Adding a slot changes the default look's generated code in one way only: the
running numbers in the names of that view's elements move up by one, and
`scripts/compare-generated-ui.py` finds nothing that a component keeps to
differ.

| | From `ui/look-parts.slint` | Goes around | The Apple-style look draws |
| --- | --- | --- | --- |
| The head of a list | `ListHeadSlot` | The message list's toolbar | The list's name and what its filter leaves out, with the sidebar's button and the new email's as round buttons beside them |
| The destinations | `SwitcherSlot` | The workspaces, in `ui/app.slint` | The rail's destinations as one capsule in the sidebar's head, and as a column of round buttons at the window's edge while no sidebar shows |
| The tabs' track | `TabsSlot` | The tabs of the tab strip | The gray capsule a Mac's tabs stand in, behind them. The active tab is a pill inside it, which `ActiveTab` draws |
| The new-tab button's ground | `NewTabSlot` | The icon of the tab strip's new-tab button | The round button of glass the icon stands on, with the wash that follows the pointer |

The Windows-style look draws something in the second one too: the layer the
workspaces are on, under them, and the layer's edge, which lies in the rail's
last pixels.

A dialog of the open workspace dims the window around it, and the view tells
`SwitcherSlot` so (`dimmed`). What a look draws there over the workspaces dims
with them then and takes no presses, as the capsule in the Mac's sidebar does.

A button in a slot is one of the app's own. A look's file sets nothing for the
accessibility tree, so the view hands the slot each button's name and state,
and the slot gives them to `SlotToolbarButton` or `SlotDestinationButton`
(`ui/components/controls.slint`), which say them as every button does.

Views name an icon by its role, `Icons.archive` or `Icons.archive-filled`, and
the look says which drawing that is. The default look's list,
`ui/looks/flectar/icons.slint`, comes from the files in `ui/icons/lucide`.

Another look's list comes from its own set of drawings under the same file
names, `ui/icons/fluent` for the Windows-style look and `ui/icons/material`
for the Material-style look. Where that set has no filled drawing for a role,
the role shows its outline. The Apple-style look draws the default set in one
weight: a filled role shows its outline where the set has one. `ONE_WEIGHT` in
`scripts/check-looks.py` names such a look and the roles that stay filled in
it, the star, the bell and the full screen, where being filled is how the icon
says that something is on.

Four roles are the destinations as the navigation at the bottom of a phone
shows them, `Icons.nav-mail` and its like. Each is the filled drawing of its
destination in every look, also in one that keeps one weight: iOS fills the
glyphs of a tab bar, the open tab's and the others' alike, and the Apple-style
look shows them so. The other looks show a destination's outline until it is
the open one. `NAV_GLYPHS` in `scripts/check-looks.py` names these roles.

On macOS and iOS the Apple-style look's icons are the system's own SF Symbols.
Apple licenses those to an app for the system it runs on, so the build holds
none of them, and the system draws each one while the app runs.
`ui/looks/apple/symbols.tsv` names the symbol of each role and the SF Symbols
release that added it. A symbol newer than the oldest systems the app runs on
names an older one after it, which those systems show. An icon with a direction
takes the symbol named by it, `chevron.backward` and not `chevron.left`. The
system [turns the first around](https://developer.apple.com/design/human-interface-guidelines/right-to-left)
from right to left and leaves the second as it is. The look's `Icons` are
inputs, which its `host.slint` hands the Rust code, and `src/look/apple.rs`
sets each one, in every window that opens, to an image the system draws at
exactly the pixels the icon takes (`src/platform/system_symbols`). Slint asks
such an image for its pixels as it asks an SVG, at the size it shows, so a
symbol is as sharp as the system's own at every scale, and takes the color of
its text as a drawing does. What shows is always the system's drawing at its
own size, from a whole pixel: a symbol drawn into a rectangle of another size
has softer lines, and on iOS it does not land where it was sent. A symbol's
point size is four fifths of its icon's box, so the icons of a row share one
weight of line. A symbol's own box holds room around its ink and may be wider
than the icon's: only where its ink would leave the icon's box is it the
system's symbol at a smaller point size. UIKit makes an image for a screen of
some number of pixels to the point, so the app names one, which is what its
bitmap has, and gets pixel for pixel what UIKit shows on a screen. Nothing is
asked of the system as a window opens: an image finds its symbol the first time
it is drawn, and keeps what it drew. The system has a second drawing of a few
symbols for its dark appearance, the printer and the half-filled circle among
them. A Mac chooses between the two as it draws and iOS as it makes the image.
Since an image keeps what it drew, the app has every symbol drawn as under the
light appearance, whichever is current, and those few show their light drawing
in the dark theme too. Every symbol is drawn in the direction of the app's
language, which can be another than the system's. The look's own drawings are its
icons on other systems. `scripts/check-looks.py` checks the table against the
roles and the releases, and its `--fix` writes `src/look/apple/roles.rs` from it.
Whether a name is a symbol only an Apple system can say, and an icon whose name
the system doesn't know shows nothing, so CI's macOS job asks the system for
every name in the table with `scripts/check-system-symbols.swift`.

`scripts/check-looks.py` fails the build when a file names an icon's file or
imports from a look instead of from the seven files that hand it on, when one
takes a scroll view from Slint's own widgets, when a text takes the red of a
fill, when a dialog lets the wheel through to what it dims, when a form on a
`DialogSurface` isn't a `FormSurface`, when `tests/form_keyboard.rs` doesn't open
a form by its title, when a face handles input, when another look lacks a file, a
face, a value, an input or an icon that the default one has, and when a `slint!`
test draws the app's UI without naming the look. Its `--fix` writes each look's
list of icons and turns each icon named by file into its role.

### Menus and questions the system shows

On a Mac the Apple-style look leaves a menu, a select's list and a question to
AppKit, and on an iPhone and an iPad to UIKit. `PopupMenu`, `Select` and the
composer's From and Signature fields are built on `SystemMenu`, and
`ConfirmationDialog` on `SystemAlert`. In the other looks these two are empty,
and Slint leaves them out of the build. In this one
they hand what a menu or a question holds to the Rust code (`SystemMenus`,
`SystemAlerts`) and give its answer to the view as the app's own menu and
buttons would, so a view never knows which of the two showed. What `show` gives
back belongs to the part that asked, and the menu or the question closes with
it, so one can't stay open for a view that is gone.

`src/look/apple/menus.rs` makes the system's menu of what the app's own would
show. Titles get the capital letters Apple's menus have in the app's language,
and the names from a `model-titles` list or beside a `dot` stay as they are. On a
Mac it is an `NSMenu`, where the app's menu would open or, for a select, over its
field. A select, a menu's button and every button with `opens-menu: true` open on
the press there (`ControlMetrics.menus-on-press`), so one press can open a menu,
move to an entry and choose it. A finger that rests on one in a page that scrolls
may still want to scroll, so that menu opens as the finger lifts
(`TouchFeedback.opens-at-press`). These controls leave the cursor in the text it
is in, since an iPhone's keyboard goes away with it. On iOS it is the `UIMenu` of
a clear button in that place, which the app presses. iOS lets it do so since
17.4, and before that the look draws its menus.

`src/look/apple/alerts.rs` asks a question with an `NSAlert`, a sheet of the
window, or with a `UIAlertController`. A question that has a step before its
answers (`action-label`) is drawn by the look on both. Quitting takes a sheet
away before AppKit asks the app whether it can end, so a question that nobody
has answered comes back if the app stays open. Both systems dim the window
themselves while they ask. `SystemQuestion.open` says so, and the app's own
backdrop stays away then but for the one around a form that is open under the
question (`DialogArea.form`).

In the looks of Windows, macOS and iOS a right click's menu leaves out what
can't be chosen now and doesn't dim it (`MenuMetrics.context-leaves-out`), as
[Apple](https://developer.apple.com/design/human-interface-guidelines/context-menus)
and [Microsoft](https://learn.microsoft.com/windows/win32/uxguide/cmd-menus)
ask. The commands for text stay, and on Windows Rename and Delete. An entry
without an `id` or a `submenu` only says something and stays too.

### Choosing a look

A look with faces of its own is built in, one to a build (see One look in a
build). A look that keeps the build's faces and changes only values they
already read while the app runs, the theme, the corners and the sidebar icons,
costs nothing to switch to, so it can be chosen in the app.

**Look** in Settings picks such a look where the system offers one, and each
device keeps its choice. `LookSettings.name` in `ui/design-system.slint` is the
one that shows.

Omarchy's is the first. `src/look.rs` reads the colors of the theme Omarchy
shows and sets them as the custom palette of the theme's mode, with square
corners and sidebar icons of one color, and sets them again when Omarchy
changes its theme. The saved theme, corners and icon style stay as they are,
so they show again with the default look and on the user's other devices.
While such a look shows, `LookSettings.follows-system-theme` is true and
Settings leaves those three out.

The Windows-style look, `ui/looks/windows`, is built in with the Cargo feature
`look-windows`. Its measures, colors and states are WinUI's, each named in a
comment by the WinUI resource it is. Its accent is the one chosen in Windows, in
the shades Windows gives its own apps, a darker one on the light theme and a
lighter one on the dark (`WindowsAccent`). Slint knows one of them, so
`src/look/windows/settings.rs` reads them all and follows them while the app
runs. Its corners are WinUI's and its sidebar icons are of one color, so its
`SettingsMetrics.offers-palette` is false and Settings leaves the palette, the
corners and the icon style out here too, and keeps the choice of light or dark.
Its font is Windows' own, which the app can't carry with it: `font.slint` names
Segoe UI Variable, and a system without it shows its own interface font. The
size of all text follows Text size in Windows' Settings, in every look and while
the app is open (`src/text_size.rs`).

The window's own ground, under the rail and the tab strip, is the material
Windows draws behind a window that stays open: Mica, and Mica Alt under a tab
strip, the base Microsoft gives an app with tabs in its title bar. The look's
`WindowMaterial`, which its `host.slint` hands the Rust code, names the one.
`src/look/windows.rs` asks Windows for it as the main window is created
(`src/platform/system_material.rs`) and says while the window shows it, and the
ground is clear then (`RailMetrics.ground`). Windows draws the material where a
window's pixels are clear, with the desktop's picture in it while the window is
the active one. It shows a plain color in its place in the other windows, on a
device that saves energy and where the user turned transparency off, so the app
has no setting for any of that. Windows draws the material and a window's title
bar light or dark by the window's dark mode, which is the system's, so every
window gets the app's own, in the default look too (`follow_theme` in
`src/window_chrome/windows.rs`).

The material takes Windows 11 from its 2022 update on, outside a contrast theme,
in which Windows draws one dark color in its place whatever the app's theme is.
It also takes a window that presents its frames with their alpha, which a patch
gives the software renderer for a window whose ground is clear as the window is
made (`patches/slint-winit`). So the ground is clear before the main window is
made wherever Windows will draw the material, and the window says afterwards
whether it shows it. Where it doesn't, on another system too, the ground is the
material's own color, Windows is asked for nothing behind the window, and the
window is presented as in any other build. The composer's and a conversation's
windows keep that color. Their title bar is Windows' own, which shows Mica by
itself.

In a contrast theme the look draws with the eight colors Windows gives for it
and no others (`WindowsContrast`), each where WinUI has it: `WindowText` on
`Window`, `ButtonText` on `ButtonFace`, `HighlightText` on `Highlight` for what
is chosen or lit, `GrayText` for what is off, and `Hotlight` for links alone.
`AppTheme` and `Win` hand them to the faces. A view that draws a state of its
own takes `ControlMetrics.contrast-fill`, `contrast-ink` and
`contrast-disabled`, by a choice that starts with `ControlMetrics.contrast`. A
row under the pointer in a sidebar or a list keeps its colors and gets an
outline. A dialog's outline is 2 px wide there (`dialog-line-width`), and the
window behind it shows through its own color at a fifth, as WinUI has both. A
message, a label and a calendar keep the colors that are theirs.

Its scroll bars are WinUI's (`ScrollBarFace`). They show as a thin line while
the pointer moves over the window, widen to a bar with arrow buttons once it
rests on them, and go two seconds after it stopped, unless the user has Windows
always show them. The mark beside the chosen folder slides from the last one to
the next (`SidebarMetrics.mark-slides`, `selection-pill.slint`).

The content stands on a layer over the ground, as in a WinUI navigation view.
The layer is the window's: `SwitcherSlot` draws it under the workspaces, so
the page is there before a workspace is and while one arrives. Its edge lies
around it, on the window: the line along its top in the tab strip's last
pixels (`TabStripSurface`), and the line down its side with the corner between
them in the rail's (`SwitcherSlot`). `PageSurface` keeps a workspace to the
layer's own corner inside that edge, so the ground shows around it. The rail
and the strip then have no line of their own (`RailMetrics.divider`,
`TabStripMetrics.border-width`). A message is read on a card of the paper's
color (`ReaderMetrics.paper-card`), the list of Settings' pages stands on the
page (`SettingsMetrics.sidebar-on-page`) and a chip's name is of regular
weight (`MailListMetrics.chip-weight`).

Under the bar at the window's top the layer is the commanding layer Microsoft
lays on Mica Alt (`LayerOnMicaBaseAltFillColorDefault`), which lets the ground
show, and what a pane lists is on the content layer on that
(`LayerFillColorDefault`), which lets it show as well, so the window is one
material from the tabs down. `TabStripMetrics.layered` says so,
`TabStripMetrics.layer` is the commanding layer's fill, which `SwitcherSlot`
draws once, and `TabStripMetrics.content` is the content layer's. A view
leaves the commanding layer to be seen by a choice in a ground it has,
`TabStripMetrics.layered ? transparent : root.surface`: in a sidebar, in a
pane's bars and in the canvas around a message, a contact or a page of
Settings. The ground of a list or a grid takes the content layer once,
`TabStripMetrics.layered ? TabStripMetrics.content : root.surface`, and what
stands on that ground in the same color, a row at rest, a header or a cell,
is clear there, since a second coat of a color that lets the ground show
would darken it. A card of Settings is on the content layer too, which
`CardSurface` sees to for the cards it draws. What stands in a card on the
raised color takes a control's fill there. A document, a message's paper or a
file's preview, and whatever opens over the window, a dialog or a menu, keep
their colors, as does any ground that makes no such choice. The active tab has
the commanding layer's fill and opens into it, so the line along the layer's
top stops at the tab. The tab draws the line on each side of it (`ActiveTab`),
and the strip's surface draws it while the strip has no tabs, which the bar
tells it (`tabbed`). What covers a workspace with a color of its own, as the
files' transfers do, has the tab in that color while it shows. The other looks
have no such layers: `layered` is false in them, and each choice folds to what
the view had.

Where a list goes on past its pane's edge, the default look fades it to the
pane's color (`ScrollFade`). `ControlMetrics.list-fades` is false in the other
looks, since Windows, Android and a Mac end a list at the edge as it is. The
Apple-style look keeps the fade where controls float over the list, as the
navigation of a phone does (`ScrollFade.under-controls`), and draws a line under
a head with a title once rows are scrolled under it
(`ControlMetrics.list-head-line`).

The Material-style look, `ui/looks/material`, is built in with the Cargo feature
`look-material`. Its measures, colors and states are Material 3's, each named in
a comment by the token it is. On Android 12 and later its colors are the light
and the dark scheme Android makes from the user's wallpaper, which the Java host
reads and `src/look/material.rs` hands the look (`MaterialSchemes`), and
elsewhere Material 3's baseline schemes. Slint can't give them, since it takes
the accent of the app's own theme. A view draws with the page's colors on what
is chosen. Where those can't be read on the scheme's own color for it, as with
the stronger contrast that Android's settings offer, it stands on the highest
surface instead (`M3.ground`). What can be pressed has Material's ripple, which
starts where the finger went down (`ripple.slint`). Its shapes and its icons of
one color are Material's too, so Settings leaves the palette, the corners and
the icon style out here as well. Its font is the app's own. A destination in its
rail shows its name under the icon and the floating button its name beside it,
each from the `label` an `IconButton` hands its face. An icon that only
decorates is the plain symbol, and the filled one marks what is chosen or
switched on (`ui/icons/material/README.md`).

The Apple-style look, `ui/looks/apple`, is built in with the Cargo feature
`look-apple`. It follows macOS 27, and its measures were taken from the system's
own controls there. Its colors are AppKit's: on a Mac the app reads them for the
light and the dark appearance, with the accent and the contrast chosen in System
Settings, and follows them while it runs (`SystemColors`,
`src/look/apple/settings.rs`). On an iPhone and an iPad they are UIKit's, read
the same way with the contrast (`src/look/apple/uikit_colors.rs`), and
elsewhere macOS 27's own with its blue. What is written on the accent is white,
and black on the light blue that Increase Contrast gives a dark iPhone
(`Apple.on-accent`), as on UIKit's prominent glass button. Its corners and
its icons of one color are its own, so Settings leaves the palette, the corners
and the icon style out here as well. `font.slint` names no
font, and the app is set in the system's own. On a phone its text follows the
system's size as in every look. The chosen row of Settings, and of the message
list where a pointer is used, is filled with the accent under white text
(`accent-selection` in `SettingsMetrics` and `MailListMetrics`, and `on-accent`
on `SidebarRowFace`), and so is the row under the pointer in a menu
(`MenuMetrics.accent-highlight`). The mail sidebar's chosen row stays
gray, as a Mac's source list is. In a window that isn't in front all of that is
gray, and so are the switches and the main button, as AppKit has them
(`SystemColors.in-front`). A control 28 px tall or more is a capsule and an
icon's button round, as both systems have them, and a smaller one has small
corners (`Apple.grown`). A hairline parts the rows of the message list, chips
are capsules without an edge, the cards of Settings are boxes on a white page
(`SettingsMetrics.boxed-cards`), the active tab is a capsule in a gray track
(`TabsSlot`, `ActiveTab`), and a menu's entries have no icons, as on macOS 27
(`MenuMetrics.icons`). Its scroll bars are a Mac's and follow Show
scroll bars and Click in the scroll bar to in System Settings.

Where a pointer is used, a workspace's sidebar takes the window's edge from its
top to its bottom (`SidebarSurface`), and the destinations are a capsule in its
head in place of the rail (`RailMetrics.in-switcher`, `SwitcherSlot`). On a Mac
the sidebar's ground is the system's. The app puts an empty sidebar of AppKit's
own, a split view item's, under what it draws
(`src/platform/system_sidebar.rs`), and the look leaves the window clear there
while it shows (`SidebarMaterial`). macOS then draws its material, with the
desktop in it, in the shape a sidebar has on that system: the window's edge on
macOS 27 and a panel that floats on macOS 26 (`SidebarMaterial.margin`). It
turns plain by itself in a window that isn't in front and where the user asked
for less transparency. In a window's first frame, and on another system, the
look paints the sidebar's color. Everything beside the sidebar is opaque, since
Apple keeps the material for the sidebar and the controls and
[out of the content](https://developer.apple.com/design/human-interface-guidelines/materials).

With tabs off the window has no bar across its top
(`TabStripMetrics.bar-for-controls`): the window's buttons stand in the
sidebar's head, and the capsule comes after them. Under them the profile
switcher is a pop-up button with a quiet fill. With tabs on, the strip starts
beside the sidebar (`TabStripMetrics.beside-sidebar`), whose head then holds the
window's buttons and the profile switcher, a capsule of glass as tall as the
tabs' track (`MenuButtonFace`, `TabStripMetrics.profile-height`). The switcher
starts where the sidebar's rows do, or after the window's buttons. In a language
whose "All accounts" is too long for that room it stands beside the sidebar
instead, before the tabs. While no sidebar shows, the column of destinations
starts under that row. In every look
AppKit places a Mac's window buttons itself: the window has an empty toolbar,
which puts them in the middle of a row 52 px tall (`WindowChrome.band-height`,
`src/window_chrome/macos.rs`). The message list has its name over it, with the
sidebar's button and the new email's beside it (`MailListMetrics.titled-head`,
`ListHeadSlot`), so the sidebar's own button for a new email folds away
(`SidebarAction`). The buttons over a pane stand in capsules of glass on the
pane's own ground (`ToolbarMetrics.capsules`, `ReaderMetrics.plain-canvas`), and
a list's search field is a capsule beside them. The glass is drawn by the look,
in `glass.slint`: a fill, a hairline, a rim and a shadow. It isn't the system's
material, and nothing behind it is blurred or bent.

On a phone the destinations are a capsule of that glass, which floats over the
open view at the bottom of the window (`CompactNavSurface`). Each shows its
filled glyph, as a tab bar's are. The open one has the accent and lies on a
capsule of its own inside it, and the others are the color of the text. The
view's floating button is a round one of the same glass at the capsule's end,
as tall as the capsule (`IconButtonFace`). The capsule stops short of it, and
takes the window's width where a view has no such button. A list runs on under
both. The files view keeps the line about its list above the capsule and its
button over that line, so the capsule stands on the content's color there. A
phone's layout keeps its toolbars and the raised ground under a message. A
Mac's controls are 24 px tall, too low for a finger, so on an iPhone they are as
tall as in the default look. Its switch, and the questions and menus it draws
itself, have UIKit's measures there, taken from iOS 27 (`SwitchFace`,
`DialogMetrics`, `MenuMetrics`): a green switch with a wide knob, gray answers
48 px tall with a red label where one destroys, and a gray capsule on the row
under the finger. The row of a contact or a file that was opened isn't marked any
more once the list comes back (`MailListMetrics.opened-row-stays`), as
[UIKit's lists](https://developer.apple.com/documentation/uikit/uitableviewcontroller/clearsselectiononviewwillappear)
have it and as the list of messages does in every look. The Material-style look
does the same on Android.

### The system's look in the downloads

A download carries the look of its system beside Flectar Mail's own, and
**Look** in Settings chooses between the two. A build has one look, so the
second is the same app built again with that look's Cargo feature, as a
library beside the program:

| System | Look | The library |
| --- | --- | --- |
| Windows | Windows-style, `look-windows` | `flectar-mail-look.dll`, beside `flectar-mail.exe` |
| macOS | Apple-style, `look-apple` | `libflectar-mail-look.dylib`, in the app's `Contents/Frameworks` |
| iOS | Apple-style, `look-apple` | `FlectarMailLook.framework`, in the app's `Frameworks` |
| Android | Material-style, `look-material` | `libflectar_mail_android_look.so`, with the package's other libraries |

`src/system_look.rs` keeps the choice in `look.json` in the data folder. It is
this device's and must be known before the window and the databases exist, as
the renderer's is. The program reads it once its own start is set up. When it
names the system's look, the program loads the library and calls its entry,
`flectar_mail_look_main`, which starts the app in the program's place.
Otherwise the library is never opened. The program hands the entry its
version, and a library of another version answers that it won't start. The
program then starts in its own look, and **Look** says that the other
couldn't start. A choice takes effect at the next start. For one start,
`FLECTAR_LOOK` stands in for the saved choice, as `flectar` or the system's
look, which the tests use.

The program keeps what the system reads from a program, such as the icons and
the manifest on Windows. The processes the app starts itself as, the PDF worker
and the agents' bridge, run from the program and never load the library. On a
Mac the library is signed with the rest of the app, and the hardened runtime
loads it as it loads PDFium (`scripts/package-macos.sh`).
`scripts/test-macos-look.py` starts the signed app in each look and checks which
code ran. macOS draws a window's own parts in the style of the SDK the program
was linked with, not the library's, so both are built with the macOS 26 SDK or a
later one, and the script fails on a program built with an older one.

An iOS app carries code beside its program only as a framework, so there the
library is `FlectarMailLook.framework`. `scripts/build-ios-look.sh` builds it
with its dSYM, and `scripts/package-ios.sh` puts it into the app and checks
it against the app (`scripts/ios-look-framework.py`). Sideloading tools and
the App Store sign it with the app, as they sign PDFium. One process holds
the program and the library, and the Objective-C runtime keeps one class
under a name. The classes the app registers as it runs are registered by the
one copy that runs. Those compiled from `platform/ios` exist as soon as
their code is loaded, so `build.rs` gives each of them a name of its own in
the look's build, and the check fails when either binary defines a class
from anywhere else. iOS gives an app no way to end itself, so a choice takes
effect once the app was closed from the app switcher and opened again.

Android has no program. It starts an app from a library of its package, so
the package holds the app as two libraries, `libflectar_mail_android.so` and
`libflectar_mail_android_look.so`, and its Java host stands in for the
program. `FlectarApplication` reads `look.json` as a process starts and loads
the one to start in, before any activity, job or receiver exists. A process
so holds the app once, and a check for new mail in the background runs from
the same library as the window. `NativeActivity` takes the name of the
library it starts from the manifest, where every launcher entry names
`libflectar_mail_entry.so`. That one passes the start on to whichever of the
two is loaded (`platform/android/entry.c`). When the last window has closed
and the saved look is not the one the process runs, the process ends, since
only a new one loads the other library. The two come from one package, so no
version is handed over. When the Material library doesn't load, the app
starts in its own look and **Look** says that the other couldn't start.
Android runs no `FlectarApplication` in a process it starts for a backup or
a transfer to another device
([restricted backup mode](https://developer.android.com/identity/data/autobackup)).
So every class that Android starts asks for the app as the class loads
(`loadIfNone`), and such a process gets Flectar Mail's own look.

A look that ended the app as it starts would do so at every launch, and
**Look**, where another is chosen, could not be reached. So a start in the
system's look is guarded (`src/system_look/guard.rs`). From before its window
exists until the window has been in front of the user for 10 seconds, the app
keeps a file, `look.guard`, beside the choice. It holds a lock on the file,
which the system releases when the process ends, however it ends. A launch
that finds the file with nothing holding it knows that the last such start
didn't get that far. It saves Flectar Mail's own look as the choice, with the
look that stopped, and starts in its own look. The program does that on
Windows, macOS and iOS, and `FlectarApplication` on Android. **Look** then
says that Flectar Mail didn't finish starting in that look, and choosing the
look again tries it again. One such start is enough, where browsers count
several before their safe mode, since going back takes nothing from the user.

The guard stays behind whenever the app ends within that time other than in
order: its process is ended or dies, it panics, or it gives up with an error
(`Start` in `src/system_look.rs`). One such error is no fault of the look. A
GPU that doesn't start ends the app, which starts again without it, and that
start takes the old guard along and keeps one of its own (`starting_again`).
The same goes for a graphics driver that never returns, where the app ends
its own process after 30 seconds and starts again (`src/gpu_start.rs`). A
driver that ends the process outright leaves both its own guard and the
look's, and the next launch goes back to CPU and to Flectar Mail's own look.
An app that is ended from outside within those 10 seconds, as by signing out
of Windows, can't be told from one that failed, and the next launch goes back
as well. So does a second launch within them where the data folder's file
system has no locks, since the file alone tells of the start there.

An app that ends in order takes its guard along, and so does one that the
user leaves for another app on a phone, which the system may end at any time
from then on. Android says so on a thread of its own, and the guard goes from
the window's thread, so a window that is stuck keeps it. A start without the
window, in the background at sign-in or for a check for mail on iOS, guards
the first time the window shows instead. iOS may also start the app ahead of
its use and keep the process waiting where it hands its start to the event
loop, or end it there, which Apple calls prewarming. No guard is kept across
that wait (`entering_event_loop`), and the guard is back on the loop's first
turn. A look that `FLECTAR_LOOK` names for one start isn't guarded, and
starts whatever became of the last one.

On Android an error or a panic closes the window and keeps the process,
which would start the same library the next time. `FlectarApplication`
therefore ends a process in the Material look once its last window has
closed with the guard still there, as it ends one whose saved look is no
longer the one it runs, and the next start finds the guard as on the other
systems.

The guard can't tell of a look that runs and shows a window nobody can use,
which only the person in front of it knows. On a desktop, starting the app
with `FLECTAR_LOOK=flectar` opens it in its own look, where **Look** is
within reach. A phone has no such way short of clearing the app's data.

`scripts/test-look-start-guard.py` takes the packaged app through the guard
on Windows and macOS: ended as it starts, the next launch in its own look,
the look chosen again with a second launch beside it, and closed in order.

Only the release jobs build the library, with `cargo rustc --lib
--crate-type cdylib` and the look's feature. A crate of its own for it would
have the workspace's checks and tests build the app in that look. On Android
it is the Android crate built again with its `look-material` feature
(`scripts/build-android-libraries.sh`). The iOS app takes hours to build
once, so its two builds are two jobs that run at once, and a third packages
what they made. The Mac app is built the same way for each of its two
architectures.

It was measured on Windows on x64 on 2026-12-20, with 12 starts of each side
by turns, each on a fresh profile. Flectar Mail's own look with the check
showed its window 0.0 ms apart from the same commit without it (8.8 ms sooner
to 7.4 ms later) and took 6 KiB more private memory (188 KiB less to 236 KiB
more). It never loaded the library, and its first screen was the same pixel
for pixel. The Windows-style look from the library showed its window 2.7 ms
later than the same look built as a program (4.2 ms sooner to 66.4 ms later)
and took 712 KiB more private memory (580 to 1,032 KiB).

What the second build costs is size. Most of the code of the two files is the
same byte for byte, 70% of it in the Linux builds that were compared, and
only an archive that packs its files as one stream stores that once:

| Windows, x64 | One look | Both |
| --- | --- | --- |
| Installer | 54,982,355 bytes | 70,748,589 bytes |
| Portable ZIP | 82,076,585 bytes | 150,042,164 bytes |
| Store package | 81,447,395 bytes | 148,665,140 bytes |
| Installed | 218.7 MB | 406.7 MB |

The installer stores the shared code once because its dictionary is larger
than either file (`LZMADictionarySize` in `platform/windows/installer.iss`,
which the Windows job checks). With the default dictionary it is 98,763,702
bytes. Setup then takes 9.0 s and 289 MiB of memory to install, where it took
5.8 s and 41 MiB.

A ZIP, a disk image, an Android package and an iOS package pack each file by
itself, so there the second build is stored in full:

| Package | One look | Both |
| --- | --- | --- |
| macOS ZIP, Apple silicon | 57,785,066 bytes | 112,190,133 bytes |
| macOS disk image, Apple silicon | 64,068,826 bytes | 122,341,413 bytes |
| macOS app, Apple silicon | 138,883,305 bytes | 270,778,513 bytes |
| macOS ZIP, Intel | 63,123,333 bytes | 122,845,007 bytes |
| macOS disk image, Intel | 70,199,625 bytes | 135,346,335 bytes |
| macOS app, Intel | 151,231,143 bytes | 295,588,287 bytes |
| Android package, arm64 | 60,388,311 bytes | 115,217,502 bytes |
| Android libraries as installed, arm64 | 141,551,680 bytes | 277,587,760 bytes |
| iOS package | 54,303,718 bytes | 107,163,660 bytes |
| iOS app | 132,493,624 bytes | 263,335,816 bytes |

The packages with both looks are the first such builds, of 2026-12-20. Those
with one look are the builds of `main` before them, of 2026-12-18 for iOS, of
2026-12-19 for macOS and of 2026-12-20 for Android.

Google Play allows an app's base module 500 MB as it is downloaded
([Play Console Help](https://support.google.com/googleplay/android-developer/answer/9859372)).
The App Store allows an iOS app 4 GB uncompressed, and each of its binaries
500 MB of `__TEXT` sections
([App Store Connect Help](https://developer.apple.com/help/app-store-connect/reference/maximum-build-file-sizes/)).
The program has 121,896,960 bytes of them and the look's library 121,782,272.

### The pictures of the app

The README, the feature pages and the website show the released app as people see
it. Every picture is a photograph, which the system takes from its own screen, and
all of them are made in the same way:

- On a computer the picture is the window alone, cut at its edge without its shadow.
  A window with round corners keeps them, clear outside, and one with square corners
  stays square. How clear the corners are comes from the system's own
  photograph of the window or, on Windows, from two photographs, on black and on
  white. On Windows the thin border
  around the window is cut away too.
- Every such picture is 1320 x 800 points at two pixels each, which is 2640 x 1600
  pixels. Omarchy draws a colored line around the window, which counts as a part
  of it.
- On a phone and on a tablet the picture is the whole screen with the system's own
  bar, clear outside its round corners. Android's emulator has a square display. Its
  round corners are cut after the shapes Google publishes for a Pixel 9 Pro and a Pixel
  Tablet, and its battery and signal are full.
- No color is changed, nothing is scaled and nothing is painted.

Each look is shown on the system it is made for, since its font, its icons and
the ground of its window may be that system's own:

| Pictures | System |
|---|---|
| `looks/windows`, `frameless/windows` | Windows 11 |
| `desktop*`, `frameless/macos`, `looks/apple` | macOS 27, whose design the Apple-style look follows |
| `frameless/linux-gnome*` | GNOME on Fedora |
| `frameless/linux-kde` | KDE Plasma on Fedora |
| `looks/omarchy` | Omarchy's newest release, with two of its themes |
| `looks/material` | An Android tablet |
| `mobile`, `looks/material-mobile` | An Android phone |
| `iphone*`, `looks/apple-mobile` | An iPhone |
| `ipad*` | A 13-inch iPad |

The Linux app stores show the ones of GNOME (`resources/com.flectar.mail.metainfo.xml`).
AltStore and SideStore show those of the iPhone and the iPad (`scripts/ios-release.py`),
in the app's own look first, since the app starts in it. `iphone*` and `ipad*` are from
an iPhone 17 and an iPad Air 13-inch (M4), both with iOS 26.5. This sentence goes with
the pictures, so change it when new ones are put in.

`looks/apple-light.png` and `looks/apple-dark.png` show the app as built after
0.1.0-beta.2, until the next release's photographs take their place.

A desktop is set up as on a new computer: its own wallpaper, its own window buttons
and, for Omarchy, exactly the fonts Omarchy installs. GNOME has the fonts that stand in
for Arial, Times and Courier, which Fedora Workstation installs with its office programs.
Remote images are switched on
for the pictures, which the app leaves off at first.

GitHub's machines have no screen of high resolution, so the script adds one. On a
Mac it also shows macOS's own wallpaper file in a window under all others where
macOS leaves it off, and sets transparency, motion and scroll bars as on a new
Mac. On Windows it has Mica drawn without a graphics card. The clock stands at the
demo mail's day.

The Android phone and tablet are Google's emulator, which runs the released
package. The iPhone and the iPad are Apple's simulator. The released iPhone package
runs on a real iPhone only, so the simulator gets the same version built for it from
the release's tag, with nothing changed in it. It is built without the app's Google
and Microsoft registrations, which only a release gets. It is optimized less,
which no picture shows. The app has the permission for notifications beforehand,
since iOS would otherwise ask for it in front of the list.

`scripts/photographs/photograph.py` takes them. It starts a small server with the
demo mailbox, its calendars, contacts and files on the same machine, and the app
fetches them from there. It deletes the app's data on the machine first, so it runs
only on GitHub's. The Photographs workflow starts it for a release when asked to,
with the release's tag:

1. Run it once the release is out:
   `gh workflow run photographs.yml -f tag=v0.1.0-beta.2`. The iPhone's app is
   compiled first, which takes about two hours. The others take less than one.
2. Put its pictures in: `scripts/photographs/put-in.py RUN`, with the run's number.
   It needs `gh`, `oxipng` and Pillow, says which system and which version of the app
   each part of the run photographed, and stops when a photograph that a page or a
   store shows is missing or has another size. It makes the files smaller without loss
   and copies them to `resources/screenshots`.
3. Look at the sheet it draws, `target/photographs.png`. It has every picture, with
   its corners enlarged on white and on GitHub's dark ground. Then open each picture in
   full size before you commit it, since the sheet is too small for a wrong letter or a
   cut label. The run's artifacts also have the uncut photographs, in `screens`, and
   `image.txt` names the image a Linux desktop came from.

What a system needs for this is in a module of its own beside the script, such
as `windows.py`, `mac.py` and `android.py`. The script's first lines say what
each of its functions does.

`scripts/generate-look-screenshots.sh` draws a look offscreen, from the app's real
window and the fixture of the other screenshots (`src/screenshot_looks.rs`). That
shows a change before it is released. Its pictures don't go in the README.

### Keeping a face free

Slint builds a face into its control, so the code it generates for a control
and its face is the same as for a control that draws itself. These rules keep
it so. Each came from comparing the generated code, which
`scripts/compare-generated-ui.py` does for a change.

- A face's root carries the shadow, the opacity and the animated colors that a
  control's root can't (see Don't). One of those on its root is also what makes
  Slint build a face into its control. A face without any fills its control by
  percentage, `width: 100%` and `height: 100%`, which does the same, as
  `BadgeFace` and `RadioButtonFace` do.
- The control binds each input plainly, `enabled: root.enabled`. A two-way
  binding keeps a property in every control that would otherwise fold away.
  The exception is a text that the accessibility tree also reads,
  `text <=> root.text` in `Button`.
- A face writes a color as conditions on one input at a time,
  `root.flat ? … : root.outlined ? … : …`, which fold away in a control whose
  variant is fixed.
- A control that is only its drawn surface and a touch area inherits the face
  instead of holding it, as a tab does. A surface replaces the `Rectangle` it
  stands for and takes that one's children.
- Whether a size is best told as a property or as a function differs by
  control. Compare the generated code after adding one.
- Slint copies a component into the one that uses it when that one gives it
  children, a `clip`, an animation, or a `spacing`, `padding` or `alignment` the
  component's own layout doesn't set. A part that many views use keeps what is
  large in a component of its own that is given none of these, as
  `StackedAnswers` does with its `gap` and `FormAnswers` with `FormButtons`.

## Don't

- Don't use the `ComboBox`, `TextEdit`, `CheckBox`, `DatePickerPopup` or
  `TimePickerPopup` of Slint's `std-widgets` for a control people see. They
  draw themselves in Slint's style, not the app's, and the pickers are partly
  in English and start the week on Sunday. Use the date and time fields, and
  take `ScrollView` and `ListView` from `ui/scroll-view.slint`. Layouts such as
  `VerticalBox` are fine.
- Don't use Slint's `ContextMenuArea` or `Menu`. Windows and macOS draw
  them natively, so they don't look like the app, and they don't scroll. The
  system tray's menu and a Mac's menu bar are the ones the system draws.
- Don't give a view its own colors, corners or control heights. Add a value to
  `ui/design-system.slint` when a control needs one.
- Don't put a shadow, an opacity, `visible` or an animated color on the root
  of a control. Slint then copies the whole control into each place it's used,
  which grew the generated UI by a quarter and ran the release build out of
  memory. The control's face carries them instead (see Looks), as for `Button`,
  `LineEdit` and the others, so Slint builds the control once.
- Don't ask for the language's direction to place something. Slint turns the
  place around by itself (see Right to left), and it would end up where it was.
- Don't draw a control in its own file, name an icon by its file, or draw a
  card or a menu's box by hand. The look has a face, a role or a surface for
  each (see Looks).
