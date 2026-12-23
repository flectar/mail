# Arabic and right-to-left support

Implementation plan for [#1248](https://github.com/flectar/mail/issues/1248).
An English UI should let someone read and reply in Arabic. In an Arabic UI,
the folder list should start on the right, and an English message should still
read from the left. Test both cases throughout the work.

## Recommended sequence

| Start independently | First result to review | What it unlocks |
| --- | --- | --- |
| Mail direction (M1–M2) | An Arabic paragraph, English quote and address in one plain-text message render and copy correctly | Reader and reply fixes that can ship in any UI language |
| Composer (C1) | Two adjacent paragraphs with the same leading name and opposite forced directions | A decision on whether cosmic-text needs a change |
| Interface (U1–U2) | A test switches the inbox between directions, resizes the list and opens the phone drawer | A reusable pattern for the remaining screens |
| Translation (L1) | Weblate can deliver an Arabic catalog without enabling it in Settings | Translation and review while layout work proceeds |

Start with **M1–M2** in one pull request. Read a message containing
`مرحباً يا سارة`, a blank line and `> See you at 12:30`. Verify right and
left edges respectively in the rendered reader, then select and copy both
lines. This can ship before the first Arabic translation. Run C1 and U2
with the font checks in V1 before estimating the rest. Start L1 in parallel.
Open the activation change (L3) after V2 and run V3 before merging it.

## Direction rules

| What the user sees | What determines direction |
| --- | --- |
| App navigation, labels and controls | The selected bundled UI language, including the resolved System language choice |
| Plain mail, subjects, snippets and names | Each paragraph or standalone field resolves independently |
| HTML mail | Preserve the sender's markup, inheritance and supported CSS. Apply the translation target to translated content |
| A draft | Automatic per paragraph by default. An explicit writing direction takes precedence. Alignment is a separate choice |
| Addresses, URLs, paths and numbers within a label | Isolate each value from surrounding text for display. Keep the underlying value in logical order for editing, copying, opening and sending |

For plain paragraphs, [Unicode UAX #9, P2–P3](https://www.unicode.org/reports/tr9/#P2)
uses the first strong character outside isolates and defaults to LTR if
none qualifies. A leading Latin URL therefore counts. An empty editor can
temporarily place the caret on the chosen writing side under
[HL1](https://www.unicode.org/reports/tr9/#HL1).

For [HTML](https://html.spec.whatwg.org/multipage/dom.html#the-dir-attribute),
ordinary blocks with no `dir` inherit. `dir="auto"` scans eligible text in
tree order, skipping `bdi`, descendants with a valid `dir`, scripts, styles
and textareas. If nothing qualifies, even `123!` in an automatic block
inside an RTL container resolves to LTR. Keep direction, alignment and
container placement separate. Never reverse strings or flip a rendered
window. Changing UI language must preserve drafts, selection and message data.

## Reader comparison

The [Blitz probe](../crates/renderer-probe/tests/blitz_upgrade.rs)
matches Chromium 158 on **16 of 16** first-line edges after M3. At
`9dd131ef0` it matched 11. All five differences involved `dir="auto"`.
To repeat, use a 400 px viewport with zero body margin. Compare the
first Parley line offset and advance with
the browser text range relative to the block. This measures placement
only. Test the sanitizer, selection and interaction separately.

| Block content and markup | Chromium and M3 | Blitz at `9dd131ef0` |
| --- | --- | --- |
| `١٢ — مرحباً يا سارة` with no direction | Left | Left |
| Same with `dir="rtl"` or `unicode-bidi: plaintext` | Right | Right |
| Same with `dir="auto"` | Right | Left |
| `See you at 12:30` inheriting RTL | Right | Right |
| Same with explicit LTR inside RTL | Left | Left |
| `See you at 12:30` or `123!` with `dir="auto"` under RTL | Left | Right |
| `<bdi>Ada</bdi> مرحباً` or `<span dir="ltr">Ada</span> مرحباً` with `dir="auto"` | Right | Left |
| `https://team.example/a?b=1 مرحباً` with `dir="auto"` | Left | Left |
| `Ada 123` with RTL start or LTR right alignment | Right | Right |
| `Ada 123` with RTL left or RTL end alignment | Left | Left |
| `مرحباً` in an RTL block inside an RTL quote with a 2 px inline-start border | Right | Right |

For HTML, [Blitz CSS](../crates/blitz-dom/assets/default.css)
sets isolation and [DOM hints](../crates/blitz-dom/src/presentational_hints.rs)
resolve automatic direction before inheritance. For plain mail, the
[Parley adapter](../crates/blitz-dom/src/stylo_to_parley.rs) selects
automatic paragraph direction for `plaintext`.

## Reading and replying

- [x] **M1. Reproduce the failure in the reader.** The [reader tests](../src/renderer/regression.rs)
  cover the opening example, a nested Hebrew quote, an email address,
  isolated names and wrapped lines. The MIME fixture exercises
  [RFC 3676 flowed mail](https://www.rfc-editor.org/rfc/rfc3676.html#section-4.1)
  with both `DelSp` values and space stuffing. The first strong character
  comes after a soft break to check that [decoding and joining](../crates/flectar-mail-core/src/mime/flowed.rs)
  precede direction detection.
- [x] **M2. Fix ordinary plain mail.** Both `shown_html` and
  [text_to_html](../src/mail.rs) use [plain_text_view::document](../src/plain_text_view.rs).
  Generated line blocks use [`unicode-bidi: plaintext`](https://www.w3.org/TR/css-writing-modes-3/#valdef-unicode-bidi-plaintext).
  [Translated text](../src/translation.rs) keeps its explicit target direction.
  Each quote bar follows the first strong text at its own depth, using
  [`get_base_direction`](https://docs.rs/unicode-bidi/0.3.18/src/unicode_bidi/lib.rs.html#1274-1295)
  before linkification. Neutral quotes default to LTR. [Blitz patch 0048](../patches/blitz/0048-copy-trailing-breaks-once.patch)
  prevents an extra newline when copying across a blank line.

  **Verification remaining for M1–M2.** The flowed-mail and Blitz suites
  passed. The application test build reached the local memory limit before
  the tests ran. Verify the `plain_text` and `text_links` tests in CI,
  including fixed width, signatures and switching views. On branches with
  [reader prefetch](https://github.com/flectar/mail/pull/1110), compare a
  cached message with a fresh load.
- [x] **M3. Preserve HTML semantics.** The [sanitizer](../crates/flectar-mail-core/src/mime/mod.rs)
  keeps `dir` and `bdi`. [Blitz patches 0049–0051](../patches/blitz/README.md)
  resolve automatic direction in static mail, backport [outside marker
  placement](https://github.com/DioxusLabs/blitz/pull/1939), and isolate
  inline content during layout. [Probe tests](../crates/renderer-probe/tests/blitz_upgrade.rs)
  cover the browser comparison, [nested direction](https://github.com/web-platform-tests/wpt/blob/master/html/dom/elements/global-attributes/dir-assorted.window.js),
  table cells, punctuation around [isolated links](https://www.w3.org/International/articles/inline-bidi-markup/),
  and copied text. The [reader](../src/renderer/regression.rs) keeps unmarked
  Arabic aligned with the surrounding LTR newsletter. Follow [Blitz #1883](https://github.com/DioxusLabs/blitz/issues/1883)
  for dynamic direction changes and `:dir()` selectors.

  [Translation tests](../crates/flectar-mail-core/src/translate/document_tests.rs)
  cover tagged and separate text, code, address labels, automatic direction,
  skipped phrases and rejected translations. The [reader test](../src/reader_validation.rs)
  exercises **Show original** with a blocked remote image and checks that
  the original source and rendered message return.

  **Verification for M3.** All 124 Blitz probe tests and 69 focused translation
  and sanitizer tests passed. The application test code passed
  `cargo check --locked -p flectar-mail --lib --profile test`. Run the two reader tests
  in CI because of the local memory limit. They cover the sanitized newsletter
  and switching back to the original with remote images blocked.
- [x] **M4. Test reader actions.** [Keyboard and pointer navigation](../src/renderer/text.rs)
  keeps the side of a text boundary and skips generated controls. [Selection
  and Find](../src/renderer/interaction.rs) use logical offsets. Bookmarks
  record a paragraph and character position at each end. [Blitz patch 0052](../patches/blitz/0052-reader-hit-testing-and-selection.patch)
  shares selection rectangles with the CPU overlay and excludes blank space
  above and below inline links from hit testing. [Rich copy](../src/renderer/semantics.rs)
  emits resolved `ltr` and `rtl` directions, including on partial copies,
  without importing sender CSS, event handlers or image references.

  [Reader mode](../ui/views/mail-reading-pane.slint) aligns each row and has
  separate link buttons. Find returns to the selectable message. [Window
  tests](../src/reader_window_tests.rs) cover both readers, while [renderer
  tests](../src/renderer/regression.rs) exercise zoom, handle drags, keyboard
  selection and clipboard fragments. [Export tests](../src/email_document.rs)
  parse the browser and print documents and check the direction attributes.

  **Browser comparison for M4.** In Chromium 158, selecting `ום Ada` from
  `שלום Ada42! היום` with an isolated LTR link gave two separate rectangles.
  At 125% zoom the link in a vertically centered Arabic paragraph responded
  at its center and missed on all four sides. The [Blitz tests](../crates/renderer-probe/tests/blitz_upgrade.rs)
  check the gap between the painted ranges and the link boundaries.

  **Verification for M4.** All 130 Blitz probe tests passed, including six
  new tests for keyboard movement, touch positions, link hits, selection
  and Find. Slint previews at 125% showed the compact and detached readers
  with Arabic, English and Hebrew rows. The application tests passed
  `cargo check --locked -p flectar-mail --lib --profile test`. The local
  memory limit still leaves execution of the application tests to CI,
  including the window callbacks, selection restore, rich copy and exports.
- [x] **M5. Keep the original direction in replies and forwards.**
  [The quote builder](../src/email_document.rs) carries direction from
  `html` and `body` onto the wrapper, including CSS overrides. It keeps
  `dir="auto"` and resolves the side of the border, margin and padding
  separately. [Replies and forwards](../src/compose_quote.rs) give the
  attribution and each header line their own direction. Plain-text originals
  use the reader's rule for each quote level and keep `>` in the plain part.
  [Formatted paragraphs and list items](../src/rich_compose.rs) infer
  direction from their own text, including after **Edit as text**. Explicit
  direction controls are covered in C4.

  **Verification for M5.** All 146 [Blitz probe tests](../crates/renderer-probe/tests/blitz_upgrade.rs)
  passed. Blitz and Chromium placed a Hebrew reply and Arabic original on
  the right, with an English attribution and nested quote on the left.
  `cargo check --locked -p flectar-mail --lib --profile test` passed.
  The local memory limit leaves the application tests for editing, undo,
  draft sanitization, reopening and forwarding to CI.

## Composing and sending

- [x] **C1. Prove paragraph editing first.** The [minimal case](../crates/renderer-probe/tests/compose_direction.rs)
  on unmodified cosmic-text 0.19.0 confirmed that changing alignment leaves
  both copies of `Ada (موعد) 12:30` with the same levels and glyph order.
  The [upstream override](https://github.com/pop-os/cosmic-text/pull/514)
  covers the entire buffer. [Our patch](../patches/cosmic-text/README.md)
  supplies the base level to the bidi algorithm per `BufferLine`. In one
  editor with both lines left-aligned, the first visible text on the left
  is `Ada` for LTR and `12:30` for RTL, matching Chromium.

  [The composer](../src/compose_editor.rs) uses a [shared paragraph map](../src/compose_editor/paragraphs.rs)
  for styles, byte offsets and IME preedit. A CRLF is one break. U+2029
  starts a new paragraph. A trailing break leaves a real empty line.
  Cursor affinity distinguishes the two visual positions of one byte.
  Left and Right follow an English address embedded in Arabic text.
  [List and heading work](https://github.com/flectar/mail/pull/1104)
  leaves this boundary intact. Enter still inserts one newline.

  **Verification for C1.** All eight composer direction tests and 146
  Blitz tests passed. The tests cover pointer hits, extended and collapsed
  selections, arrow movement, wrapping, empty lines, IME offsets and
  invalidation after changing one paragraph's direction. The application
  tests passed `cargo check --locked -p flectar-mail --lib --profile test`.
  The local memory limit leaves execution of the full surface tests to CI,
  including the 150% scale preedit case.
- [x] **C2. Model paragraph direction.** [RichComposeDocument](../src/rich_compose.rs)
  stores direction (Auto, LTR or RTL) independently of alignment (Auto,
  left, center or right). Auto direction follows the first strong character
  as the text changes. Auto alignment follows the writing direction.
  The editor reads both choices directly from the document.

  [Paragraph boundaries](../src/rich_compose/paragraph.rs) are shared by
  editing and layout. Enter carries both choices into the new paragraph.
  Deleting a break keeps the first paragraph's choices. An empty final line
  inherits the preceding style until formatted, then keeps its own choices
  across caret moves, typing, undo and redo. The tests cover lists, quotes,
  repeated breaks and selections ending at the next paragraph's start.
  The [200-line typing test](../src/compose_editor/paragraphs.rs) runs
  in the renderer probe as well as in the application suite.

  **Verification for C2.** All 14 composer probe tests and 146 Blitz tests
  passed. The probe checked the first strong character changing, caret
  placement under each alignment in an empty RTL paragraph, and how many
  paragraphs typing, splitting and joining reshape. The application tests passed
  `cargo check --locked -p flectar-mail --lib --profile test`. The full
  document and editor tests still need execution in CI.
- [x] **C3. Preserve direction through every format.** [Paste](../src/compose_paste.rs)
  and [draft import](../src/rich_compose.rs) inherit block `dir` and CSS
  `direction`. They resolve [logical alignment](https://www.w3.org/TR/css-text-3/#text-align-property)
  after reading each paragraph. An RTL block starting with `Ada` aligns
  `start` to the right and `end` to the left. A `dir` on an inline name
  or address leaves the surrounding block's settings intact.

  [The composer](../src/composer.rs) keeps explicit `ltr` and `rtl` in both
  formats. For automatic RTL it writes `dir="auto"` in drafts, signatures
  and clipboard HTML, and `dir="rtl"` when sending. A paragraph without
  direction, including one in a legacy draft, reopens in Auto. The mail
  and signature sanitizers keep all three values, so no additional draft
  metadata is needed. Copying a final blank paragraph keeps its direction
  when pasted at the end of a message. A text template follows the
  insertion paragraph. Plain-only mail has no HTML and reopens in Auto.

  The [queue test](../crates/flectar-mail-core/src/queue/mod.rs) saves,
  reopens and builds MIME locally. The [document tests](../crates/renderer-probe/tests/compose_document.rs)
  cover the document, clipboard, signatures, lists, quotes and mail codecs
  without a Slint window. To include linked pictures, run
  `cargo test --locked -p flectar-renderer-probe --features compose-document,remote-content --test compose_document`.

  **Verification for C3.** All 171 document tests, 17 composer tests,
  147 Blitz tests and six targeted core tests passed. The decoded text
  kept Persian and emoji joiners. Neither message part contained editor
  placeholders or direction controls added by the interface. The Slint
  tests for `saved_parts`, template insertion and editing a quote passed
  `cargo check --locked -p flectar-mail --lib --profile test`. The local
  memory limit leaves execution of those tests to CI.
- [x] **C4. Connect editing and controls.** The [formatting menu](../ui/components/composer-actions.slint)
  sets [paragraph direction](https://support.apple.com/en-gb/guide/mac-help/mh21243/mac)
  and alignment independently. The [controller](../src/compose_controller.rs)
  keeps both choices and both ends of a selection when a message moves
  into a separate window. The calendar description uses the same toolbar.
  [Plain text](../src/composer/plain_text.rs) uses automatic direction and
  alignment and hides the menu.

  [The paragraph map](../src/compose_editor/paragraphs.rs) keeps the caret
  on the same visual column through short or empty lines. Word movement
  follows the local text direction. Home and End stay on the wrapped row.
  [Hit testing](../patches/cosmic-text/README.md), drag selection and
  spelling underlines agree on which half of a lam-alef ligature belongs
  to each letter. The [native input](../ui/components/email-composer.slint)
  keeps UTF-8 offsets and handles IME composition. Delete removes a whole
  [grapheme](https://www.unicode.org/reports/tr29/#Grapheme_Cluster_Boundaries),
  and Backspace takes back what was typed last, such as a vowel mark. One
  undo restores either with its formatting.

  **Verification for C4.** All 25 direction tests and 175 document tests
  passed. Clippy passed for both suites and the [toolbar test](../tests/composer_formatting.rs).
  Slint Viewer checked all four looks. In the 760 px window, the 444 px
  keyboard submenu and the 390 px compact layout, formatting callbacks
  kept a reversed selection from byte 19 to byte 0. The viewer also
  confirmed focus returned to the message and plain text hid the controls.

  `cargo check --locked -p flectar-mail --lib --profile test` passed.
  The local memory limit leaves execution of the full Slint tests to CI,
  including [moving a selection into a separate window](../src/composer.rs).
  The compact preview used pointer input. Physical touch and a system IME
  still need device checks.

## Interface

Slint 1.19.1 supports [layout-order](https://docs.slint.dev/latest/docs/slint/reference/layouts/horizontallayout/)
and [row-reverse](https://docs.slint.dev/latest/docs/slint/reference/layouts/flexboxlayout/).
[Automatic mirroring is still open upstream](https://github.com/slint-ui/slint/issues/2294).
In the [text layout code we ship](../crates/i-slint-core/textlayout/sharedparley/layout.rs),
`start` maps to left and `end` to right. Use explicit alignment for UI labels.
Follow [Apple](https://developer.apple.com/design/human-interface-guidelines/right-to-left)
and [Android](https://developer.android.com/training/basics/supporting-devices/languages)
guidance on logical edges and directional icons. Keep caret and pointer
coordinates physical.

- [x] **U1. Propagate direction to each window.** [apply_language](../src/main.rs)
  sets [UiDirection.rtl](design-system.md#interface-direction) from the
  selected UI catalog. [Appearance](../ui/app.slint) and [copy_look](../src/theme.rs)
  propagate changes to existing and new [readers](../src/reader_window_tests.rs)
  and [composers](../src/composer.rs), including changes made in
  [Settings](../src/settings_controller.rs) and by sync.

  [Slint](../crates/i-slint-core/translations.rs) can initially choose any
  bundled catalog. [Startup](../src/startup.rs) selects an offered language
  before the first frame even when saved settings are unavailable. While
  Arabic is in progress, an Arabic system locale falls through to the next
  supported language, then to English. The Linux test gives Slint an Arabic
  translation in memory and checks that startup selects the English source.

  **Verification for U1.** All 12 core language detection tests passed.
  Slint Viewer checked all four looks and rendered the main, reader and
  composer windows. Setting only `UiDirection.rtl` fired the main window's
  appearance callback once. The control run fired it zero times. Both
  startup previews were identical.

  `cargo clippy --locked -p flectar-mail --lib --profile test --no-deps -- -D warnings`
  passed. The local memory limit leaves execution of the Slint application
  tests for startup, sync, Settings and detached windows to CI.
- [x] **U2. Mirror one working inbox.** [MailView](../ui/views/mail-view.slint)
  positions the sidebar, list and divider from the leading edge and the
  reader from the trailing edge. The list and reader keep their state
  when the layout switches between one pane and two. Declaration order
  stays the same for keyboard navigation. The
  [product rail](../ui/app.slint) and its tooltip switch sides together.
  [WorkspaceFrame](../ui/components/workspace-layout.slint) reserves the
  same width on either side. The [Apple switcher](../ui/looks/apple/switcher.slint)
  owns its column when the sidebar is hidden.

  In RTL, dragging left or pressing Left grows the list. The saved value
  and accessible increment still measure its width. Contacts and Files
  now resize the same way. Minimal keeps the
  desktop sidebar on the leading edge. On phones the drawer opens from that
  edge and the reader enters from the opposite edge.

  **Verification for U2.** Slint Viewer checked and rendered all four looks.
  Using Slint's Python bindings on Linux, the real `AppWindow` switched
  direction with the divider focused and kept its width without committing
  it again. In all four looks the same message ID reached the Inbox drop
  handler on both sides. The Settings button worked in its new position.
  At 390×844, clicking Inbox or the backdrop dismissed the drawer. The
  default look also passed the same checks with FemtoVG on software OpenGL.

  At 1320×800 in the default look, an 80 px drag and one arrow press gave
  390 → 470 → 486 px in both directions. Linux accessibility reported a
  9 px target, a 16 px step and limits of 390 and 733 px. Setting a width
  beyond either limit clamped it. Tab moved focus to Profile and Shift+Tab
  returned it to the divider. With full, reduced and disabled motion,
  narrowing the window to 980 px temporarily limited the list to 393 px.
  Widening it restored the saved 486 px.

  Clippy passed for [`settings_screen`](../tests/settings_screen.rs) and
  [`text_fit`](../tests/text_fit.rs) with warnings denied. The shared
  runner reached its memory limit while compiling the app, so execution
  of these Rust tests remains for CI.
- [x] **U3. Extract the proven patterns.** Document start/end placement,
  asymmetric padding, fixed versus content alignment and directional icon
  roles in the [design system](design-system.md). Reuse them in controls,
  fields, selects, sidebar rows, tabs, menus, tooltips and focus rings under
  [ui/components](../ui/components). Reverse flex rows where helpful.
  Keep model indices stable. Test popups at both window edges. Mirror Back
  and horizontal disclosure arrows once. Preserve brand marks and the
  physical insets for [window controls](../ui/window-chrome.slint).
  Check all four [looks](../ui/looks).

  **Implementation for U3.** [UiDirection](../ui/design-system.slint)
  supplies start and end coordinates, padding, alignment, visual order
  and horizontal arrow keys. [DirectionalIcons](../ui/look.slint) chooses
  each look's Back, disclosure, navigation and sidebar drawings. The
  [software renderer](../crates/i-slint-renderer-software/lib.rs) skips
  scale and rotation, so both directions have their own artwork.
  [PopupMenuSpace](../ui/components/popup-menu.slint) keeps menu and
  select anchors in window coordinates until placement. Tab drags convert
  pointer movement to model order. The recipient row wraps from the
  leading edge and reports the selected chip to accessibility clients.

  **Verification for U3.** Slint Viewer checked and rendered the four
  looks. Linux pointer, keyboard and accessibility checks covered 72
  popup placements across both directions, both edges and a middle
  trigger. The default look repeated those checks with FemtoVG on software
  OpenGL. Submenus, horizontal tabs, folder disclosures, focus rings and
  field actions followed the same direction. Slint's Python bindings drove
  the strip in all four looks with the macOS and Windows clearances simulated
  on Linux. Dragging between the first and last slots reported the same
  IDs and target indices. The compact overview and recipient row kept
  their model order.

  Clippy passed with warnings denied for `popup_back`, `tab_overview`,
  `recipient_row`, `sidebar_row_input`, `icon_button_tooltip` and
  `filter_sort_menu`. The Rust tests, including the desktop strip test in
  [tabs.rs](../src/tabs.rs), still need execution in CI. The previous
  full app test build reached the shared runner's memory limit.

- [x] **U4. Handle mixed labels and inputs.** Check sender and recipient
  chips, subject, snippets, folder names, search, URLs, attachments, badges,
  shortcuts and notifications. Use separate text elements or display-only
  isolation for interpolated values. Test [identity display](https://unicode.org/reports/tr58/)
  with internationalized domains, mixed names and `invoice_\u{202E}fdp.exe`
  (use an escape in the fixture). Verify [name filtering](../crates/flectar-mail-core/src/mime/mod.rs),
  [link warnings](../src/link_warning.rs), visible extensions and exact copied
  destinations. Keep formatting controls out of addresses generated by the UI.
  Test selection, elision, caret motion and copy in Slint fields separately
  from C1. Check [Slint #7841](https://github.com/slint-ui/slint/issues/7841)
  before changing [Slint core](../patches/slint-core/README.md).

  **Implementation for U4.** [Display formatting](../crates/flectar-mail-core/src/display.rs)
  isolates names, orders the parts of addresses and protects interpolated
  values from untrusted direction controls and paragraph breaks.
  [Recipient chips](../src/recipient_chips.rs) keep their original entries
  for editing. A directional control inside an email address makes the
  entry invalid so the user can correct it. [Reader details](../src/mail_render_projection.rs)
  and [link warnings](../ui/dialogs/link-warning-dialog.slint) keep display
  labels separate from the values used for selection, copy and opening.
  [Notifications](../src/notifications.rs) isolate individual senders.
  [FileName](../ui/components/file-name.slint) keeps the extension visible
  on list chips, reader cards, composer files and previews. The attachments
  menu gives it a separate column.

  **Checks for U4.** Reviewed mixed Arabic, Hebrew and Latin labels in
  the four looks at desktop or compact widths. In Slint under X11, copied
  a wrapped selection, an elided subject, a mixed mailbox and a URL with
  an internationalized domain, escapes, query and fragment in both UI
  directions. Editing a chip restored the original mailbox. The checks
  used Slint components with sample data. Native notifications, touch
  selection and system IMEs still need device checks.

  All 12 targeted core tests passed for display labels, filename filtering
  and link warnings. Clippy passed with warnings denied for `recipient_row`,
  `reader_attachments`, `selectable_text`, `search_fields` and
  `mail_list_interactions`. The Rust UI tests still need execution in CI
  because the full app test build previously exceeded the runner's memory limit.

  [Slint #7841](https://github.com/slint-ui/slint/issues/7841) remains
  relevant to native text inputs. Arrow keys step through graphemes in
  logical order. In the mixed search field, End reached the visual line
  edge and Ctrl+End reached the logical end. An address being edited can
  still display in a different order from its formatted label. Keep
  selection offsets in the original text and leave Slint core unchanged.

After U2–U3, split the remaining interface work by surface. Include U4 cases
in each review.

- [x] **U5. Mail and navigation.** Cover the [app shell](../ui/app.slint),
  [mail list](../ui/views/mail-list-pane.slint), sidebar, tabs, reader and
  composer toolbars. Verify F6 and Tab order, folder drop targets, Reply,
  attachment actions and overflow menus in both window modes.

  **Implementation for U5.** The list, banners, hover and bulk actions,
  [reader](../ui/views/mail-reading-pane.slint) and
  [composer](../ui/components/composer-actions.slint) follow the same
  direction as the sidebar and tabs. Model order, message IDs, attachment
  IDs and text selections stay intact. The reader wraps the subject to
  its pane and keeps the editor above the attachments in short windows.
  Panned composer tools and attachments return to the leading edge when
  the direction changes. [Directional icons](../ui/look.slint) preserve
  each action's drawing across the four looks.

  **Checks for U5.** Slint Viewer checked and rendered all four looks.
  Linux keyboard, pointer and accessibility checks with sample mail covered
  F6, Tab and Shift+Tab, switching tabs, folder drops, Reply, attachment
  previews and downloads, and overflow actions in the main and detached
  windows. Compact layouts also covered scrolling and live direction
  changes. Clippy passed with warnings denied for ten UI test targets.
  The Rust UI tests still need execution in CI because the full app test
  build exceeded the shared runner's memory limit. Native Apple symbol
  rendering and touch gestures still need device checks.

- [x] **U6. Setup and settings.** Cover [onboarding](../ui/views/onboarding-view.slint),
  [settings](../ui/dialogs/settings-dialog.slint), remaining dialogs and
  banners. Add an account, correct an invalid field, change language and
  return. Server names, codes and ports must stay readable and copyable.

  **Implementation for U6.** Setup, settings, dialogs and notices follow the
  interface direction. The compact settings drawer opens from the leading
  edge. [Grid columns](design-system.md#interface-direction) mirror within
  each row, keeping stacked buttons and keyboard traversal in source order.
  Server fields keep their original text. Labels in notices format addresses
  separately. [Sync](../ui/device-sync.slint) copies a pairing code through
  the same clipboard handler as the recovery words.

  **Checks for U6.** Slint Viewer checked and rendered all four looks.
  Linux keyboard, pointer and accessibility checks used mock accounts to
  correct a missing SMTP server, submit IMAP and JMAP forms and decline a
  changed certificate. Clipboard checks preserved hostnames, ports and a
  pairing code with a leading zero and a space. Switching between test
  language choices on wide and compact layouts returned to the same mail
  list. Clippy checked 14 UI test targets. The full app test build exceeded
  the shared runner's memory limit, so the Rust UI tests still need execution
  in CI. Translated RTL strings and native touch input need device checks.

- [x] **U7. Calendar.** Mirror [day columns](../ui/components/calendar.slint)
  and [event spans](../src/calendar_layout.rs) together. A press must choose
  the date under the pointer. Check date and time fields, invitations
  and event dialogs. Preserve the configured first weekday and event times.

  **Implementation for U7.** Rust keeps days in chronological order from
  the configured first weekday. Slint positions each day, multi-day bar and
  overlapping event from the same leading edge. Event times stay unchanged.
  The [date picker](../ui/components/date-field.slint)
  follows the horizontal arrow keys through days and months. Agenda filters,
  repeat weekdays, invitations and event dialogs follow the interface direction.

  **Checks for U7.** Slint Viewer checked and rendered all four looks.
  Linux pointer, keyboard and accessibility checks with sample events
  covered both directions, Sunday and Monday starts, overlapping events,
  week boundaries, overflow lists, pull to refresh, agenda filters,
  invitation replies and the date and time fields. Clippy passed with
  warnings denied for five UI test targets, including the [grid](../tests/calendar_edit_interactions.rs)
  and [editor](../tests/calendar_editor_interactions.rs) tests. The full
  app test build previously exceeded the shared runner's memory limit,
  so these Rust UI tests still need execution in CI. Native touch input
  and a translated RTL catalog need device checks.

- [x] **U8. Contacts and files.** Check [contacts](../ui/views/contacts-view.slint),
  [files](../ui/views/files-view.slint), pickers and previews. Search, select,
  resize, open and go back on narrow and wide layouts. Names, file extensions
  and paths must remain unambiguous.

  **Implementation for U8.** Both lists, resize handles, sidebars and
  detail controls follow the interface direction. The [contact picker](../ui/components/composer-contact-menu.slint)
  keeps the same selection order. The delete question replaces the contact
  title so Back and both actions fit at 320 pixels. In Files, Back sits
  beside the folder path below search. [File labels](../src/files_controller.rs)
  keep the extension visible when the stem is shortened. Rename, Move and
  Copy receive the original name. Escape dismisses the dialog above a
  preview before closing the preview itself.

  **Checks for U8.** Slint Viewer checked and rendered all four looks.
  Linux pointer, keyboard and accessibility checks with sample contacts
  and files covered both directions, search, selection, resizing, folder
  navigation, storage and contact pickers, PDF paging and Back. The
  [workspace test](../tests/workspace_direction.rs) covers both resize
  directions, compact selection, the delete prompt and Escape over a
  preview. Clippy passed with warnings denied for the app library and six
  UI test targets. The full app test build previously exceeded the shared
  runner's memory limit, so the Rust tests still need execution in CI.
  Native file pickers, touch input and a translated RTL catalog need
  device checks.

### Open points

In every language:

- A notification about several messages puts direction marks around each
  sender ([`summary_body`](../src/notifications.rs)). Some Windows text
  draws them as boxes. Add them only when a name has right-to-left letters.
- The path in [Files](../ui/views/files-view.slint) cuts off the current
  folder first when it's too long.

From right to left:

- [Text fields](../ui/components/controls.slint) show their hint on the
  right, but the caret and the typed text start on the left.
- The headings and notes of the [composer's dialogs](../ui/components/composer-actions.slint)
  stay on the left. In Edit link, Apply and Cancel cover Remove link.
- The scroll bar of the phone's [mail list](../ui/views/mail-list-pane.slint)
  moves to the left while its gutter stays on the right, so it covers the
  rows. The [calendar's](../ui/components/calendar.slint) covers the hours.
- The older encryption, remote image, company directory and AI summary
  texts stay on the left. The icons for lists and indents still point the
  left-to-right way.

## Arabic localization

- [x] **L1. Prepare Weblate.** The [Arabic catalog](https://translate.flectar.com/projects/flectar-mail/mail/ar/)
  is open for translation. We [invited the author of #1248](https://github.com/flectar/mail/issues/1248#issuecomment-7963507563)
  to review message counts and test mixed Arabic and English drafts and replies.

  **Implementation for L1.** Before merging Weblate's first Arabic catalog,
  land U1's `ar` entry in [CATALOGS_IN_PROGRESS](../src/ui_language.rs)
  and the [startup fallback](../src/startup.rs) on `main`. The catalog
  test checks every language on disk, and Slint can select an unfinished
  language on the first frame. Keep Arabic out of the picker until L3.
  Weblate owns the PO files. [Translator guidance](../CONTRIBUTING.md#translations) and
  extracted notes explain the placeholders, counts and differences between
  alignment and writing direction. Regenerating the template added 14 notes
  and left all translation keys unchanged.

  **Checks for L1.** A temporary catalog with [Weblate's Arabic rule](https://hosted.weblate.org/api/languages/ar/)
  exercised [all six forms](https://www.unicode.org/cldr/charts/49/supplemental/language_plural_rules.html)
  in Slint. All four notification phrases passed for 0, 1, 2, 3, 10, 11,
  99, 100, 101, 102, 103, 110 and 111, and again in English. The
  [Rust regression test](../src/notifications/words.rs) checks the sender
  summary against the expected categories in both Slint and background
  notifications. It uses the catalog's own rule once Arabic lands. Clippy
  passed for the app's test target. Running the Rust tests still needs CI
  because the app test build previously exceeded local memory.

- [x] **L2. Integrate the locale.** The `ar` catalog shares its vocabulary
  across regions. [Number formatting](../src/number_format.rs) keeps the
  regional preference and honors [CLDR numbering systems](https://www.unicode.org/reports/tr35/tr35-numbers.html).
  For example, `ar-MA` writes `1.234,56` and `ar-EG` writes `١٬٢٣٤٫٥٦`.
  The calendar, date picker and reminders use the regional digits for dates
  and times. [Date and time entry](../src/date_format.rs) and
  [event detection](../src/date_format/finder.rs) also accept Arabic-Indic
  and extended Arabic-Indic digits. A date in them puts the day first in any
  interface language, unless it starts with the year. The stored dates stay
  in ISO format.
  [AI responses](../crates/flectar-mail-core/src/ai/mod.rs) recognize Arabic.

  **Catalog for L2.** The [language names](../src/translation/names_data.rs)
  were generated with the Arabic catalog from [Weblate #1439](https://github.com/flectar/mail/pull/1439)
  at `2507add82`. To reproduce them, run
  [the generator](../scripts/generate-translation-names.py) with that
  catalog present under `lang/ar/LC_MESSAGES/`. The picker still follows L1.

  **Checks for L2.** Checked all 28 Arabic locales against CLDR 48 and
  relative dates and day periods against CLDR 49. The three core AI and
  translation tests passed. Slint bundled the Weblate catalog. Light and
  dark previews of all four looks used sample Arabic labels. The Apple
  picker now gives longer month names room inside the same popup.
  Clippy passed for the app's test target. CI still needs to run the app
  tests for numbers, dates, event detection, spelling and translation
  defaults because the app test build exceeded local memory.

- [ ] **L3. Offer Arabic.** Prepare the activation pull request when the
  catalog is nearly complete and the interface work is ready for review.
  Move `ar` from `CATALOGS_IN_PROGRESS` into `UI_LANGUAGES` and update
  the locale and startup tests to expect Arabic and RTL. Update the
  [iOS project](../platform/ios/project.yml), [Info.plist](../platform/ios/Info.plist)
  and [Windows manifest](../platform/windows/msix/AppxManifest.xml.in) in
  the same change. Update the exact picker list in the language tests.
  Test العربية in the picker, regional variants such as
  `ar-EG` and `ar-SA`, explicit English on an Arabic system, fallback and
  restart. Check the tray and [native language handoff](../src/app_language.rs).
  Update [features](features.md) and [accessibility notes](../ACCESSIBILITY.md)
  with verified behavior and remaining limitations. Run V3 on this branch
  before merging.

  **Activation is pending.** On 22 December 2026, [Weblate](https://translate.flectar.com/projects/flectar-mail/mail/ar/)
  and [the Arabic catalog in #1439](https://github.com/flectar/mail/pull/1439)
  at `2507add82` had 0 of 3,756 strings translated. Against this branch's
  template, all 3,557 strings still needed translation. Keep Arabic in
  progress until the catalog is nearly complete and V2 is done.

  **Preparation for L3.** The window and background notifications share
  [language selection](../src/ui_language.rs). Tests can offer Arabic
  without adding it to Settings. They cover regional preferences, a
  missing bundle, restoring English on an Arabic system and forwarding the
  first language choice to the native host. The [tray test](../src/notifications/words.rs)
  compares unread counts with the window and notifications in every catalog.

  **Checks for L3.** Slint bundled the Weblate catalog for the app and
  tray. Both generated the same unread message and conversation forms in
  all 17 language slots, including the English fallback for Arabic. Linux
  previews used sample Arabic labels and the untranslated fallback in light
  and dark themes. Across all four looks at desktop and phone widths,
  AT-SPI followed the [highlighted option](../tests/popup_back.rs) as the
  keyboard moved to العربية. Escape kept the previous choice and Return
  selected the new one. Clippy passed with warnings denied for the app's
  unit tests and `popup_back`. The full app test build previously exceeded
  local memory, so CI still needs to run the Rust tests. Check the translated
  interface with an Arabic speaker, screen readers and native device builds
  during V2 and V3.

## Verification before enabling Arabic

Use synthetic mail in both UI directions. Once the catalog lands, have a
test select the bundled Arabic translation and set the direction together,
even while the public picker omits it. Keep an English run as the control.

| Fixture or action | Expected result |
| --- | --- |
| `١٢ — السَّلَامُ عليكم`, then an English line and a blank line | The first line starts on the right, with joined letters and visible marks. The second starts on the left. The blank line keeps its height |
| `مرحباً (Ada) 42`, `ada@team.example` and `https://team.example/a?b=1` | Select across a wrap and copy in logical order. Clicking the link uses the exact URL. A display name cannot reorder the address or a file extension |
| `<div dir="rtl">موعد <span dir="ltr">12:30 UTC</span></div>` | Time and punctuation stay in order after paste, reply, save, reopen and MIME generation |
| A rich draft starting with `Ada` and forced RTL, then Auto | Forced direction survives a draft round trip. Auto responds to replacing the first word with Arabic. Undo restores the previous state |
| English → Arabic → English with a draft, detached reader and active search | All windows follow the UI. The selected message, draft text, caret, search results and pane width survive |

- [ ] **V1. Check fonts early, during C1 and U2.** Use the
  [W3C Arabic layout guidance](https://www.w3.org/TR/alreq/) for joining,
  ligatures and marks. The default
  [Google Sans Flex](../ui/looks/flectar/font.slint) needs fallback for
  Arabic. Test Slint, Blitz/Parley and cosmic-text separately, including
  fixed-width text and Flatpak. Use a known Arabic-capable font for
  repeatable shaping tests. Check actual system fallback on devices.
  If coverage fails, record the missing platform and font before deciding
  whether to bundle a licensed fallback. Avoid pixel comparisons across
  systems with different fonts.

  **U2 font check.** Slint's Linux software preview showed Arabic names,
  joined letters, vowel marks and mixed subjects in the message list at
  1320×800 and with enlarged text at 768×1024. Fontconfig matched DejaVu
  Sans for Arabic on this host.

  **Repeatable checks for V1.** A [test-only Noto Sans Arabic subset](../resources/test-fonts/README.md#arabic-shaping-fixture)
  supplies Arabic while the UI and fixed-width faces supply Latin.
  The [reader and composer tests](../crates/renderer-probe/tests/arabic_fonts.rs)
  check the four forms of meem, joining across vowel marks, explicit
  disjoining, lam–alef with and without a vowel, and shadda and fatha at
  distinct heights. The [Slint test](../tests/arabic_ui_fonts.rs) compares
  the label and text field with the same face selected directly in that
  run. The app still uses system fallback.

  **Local checks.** Both test targets passed Clippy with warnings denied.
  The three renderer tests passed. With an empty Fontconfig directory,
  the two fixture tests still passed and the installed-font check detected
  missing glyphs. Slint Viewer 1.19.0 rendered the label and field samples.
  CI still needs to run the Rust UI test with the app's Slint 1.19.1 build.

  **Linux and Flatpak.** On x86-64 Linux and in the Freedesktop 26.08
  runtime, Slint's software preview matched DejaVu Sans for the seven
  Arabic samples. Blitz/Parley and cosmic-text found glyphs for the
  greeting and Arabic-Indic digits in both proportional and fixed-width
  text. The installed-font diagnostic reported the same faces in all
  20 runs per environment. These are the engines' choices for `سَّ`
  on this host. The app can supply additional platform preferences.

  | Engine and request | Debian 13 | Freedesktop 26.08 |
  | --- | --- | --- |
  | Blitz/Parley with Google Sans Flex | DejaVu Sans | FreeSerif |
  | Blitz/Parley with `monospace` | DejaVu Sans Mono | DejaVu Sans Mono |
  | cosmic-text with Google Sans Flex | DejaVu Sans | DejaVu Sans |
  | cosmic-text with `Monospace` | DejaVu Sans Mono | FreeMono |

  The [Flatpak job](../.github/workflows/native-platforms.yml)
  checks font coverage inside the installed bundle. The local sandbox
  run used the runtime alone. Its font check passed for the Arabic sample
  and rejected a control containing an unavailable character.

  **Open issue.** Compare `سَ`, `سّ` and `سَّ` at large size. The
  [fatha should appear above the shadda](https://www.unicode.org/reports/tr53/).
  In both Linux previews, DejaVu Sans 2.37 separates them, but DejaVu
  Sans Mono 2.37 draws them together. Both engines gave the two marks
  identical offsets in DejaVu Sans Mono. FreeMono gave them different
  heights. A fallback for missing characters alone would leave DejaVu
  Sans Mono in use. Check the impact on fixed-width mail with an Arabic
  reader before changing font selection.

  **Device checks still needed.** Test the installed app on Windows,
  macOS, Android, iOS and OpenHarmony, and the packaged Linux build.
  In both UI directions, open a message containing the greeting in a
  paragraph and a `<pre>` block. Copy it into a rich draft and a fixed-width
  plain reply. Compare the three mark samples above at normal and enlarged
  sizes. Record the OS, font and version, renderer and any clipping, broken
  joins or colliding marks. On a desktop with Arabic fonts, include the
  installed-font diagnostic when running the tests.

  ```sh
  cargo test --locked -p flectar-renderer-probe --test arabic_fonts -- --include-ignored --nocapture
  cargo test --locked -p flectar-mail --test arabic_ui_fonts
  ```

- [ ] **V2. Exercise each migrated surface.** Extend [text fit](../tests/text_fit.rs)
  with direction-aware bounds and focus checks. Use 1320×800, 768×1024
  and 390×844, light and dark themes and enlarged text. Check the four
  looks, keyboard and touch, reduced motion and desktop screen-reader order.
  Verify Tab, Shift+Tab, spatial arrows and the accessibility tree separately
  from visual order using [WCAG2ICT](https://www.w3.org/TR/wcag2ict-22/).
  Start with [mail navigation](../tests/mail_keyboard_navigation.rs),
  [sidebar input](../tests/sidebar_row_input.rs), [composer formatting](../tests/composer_formatting.rs)
  and [calendar interactions](../tests/calendar_edit_interactions.rs).
  Cover desktop software and GPU rendering, Android and iOS, and record
  untested hosts against the [platform support tiers](../platform/README.md).

  **Layout and interaction tests.** Text fit now uses all three window
  sizes. At 12 and 16 px it holds the English strings constant across
  both directions and both themes, comparing clipping, spills and overlaps
  against the same light LTR baseline. Set `FLECTAR_TEXT_FIT_SNAPSHOTS` to
  an existing directory to keep the renders. Use a separate directory for
  each look. The test checks the bounds of the compact navigation buttons
  in accessibility order. On the welcome screen the settings button moves
  to the trailing edge and the providers keep their tab order.

  The interaction tests exercise the mail group's disclosure keys, sidebar
  taps, holds and scrolling, color selection in a draft and calendar tabs.
  The calendar check reads tab names, selection and delegated focus from
  the accessibility tree separately from their positions. The
  [workspace test](../tests/workspace_direction.rs) covers Contacts and Files.
  All 20 tests in these five targets passed on Linux using the shared
  runner's standalone UI test helper. Clippy passed with warnings denied
  for those targets and `text_fit`. The full app test build previously
  exceeded the runner's memory limit. CI still needs to run `text_fit`.

  **Linux previews.** Slint Viewer 1.19.0 rendered 672 combinations of
  Mail, Compose, onboarding, Settings, Calendar, Contacts and Files with
  the four looks, three window sizes, two themes, two sizes of text and
  two directions. The fixtures used English controls and sample data,
  including mixed Arabic and Latin text. We checked image dimensions,
  theme and distinct frames automatically and inspected a sample visually.

  In the default look at 1320×800 and 16 px with Reduce motion on, the
  named controls in the Linux AT-SPI tree kept their order on all seven
  screens after accounting for bidi isolates. Five Tab stops and four steps
  back matched across directions in each window.
  Keep the pointer outside the window when comparing trees so hover
  actions stay closed. From Subject, Tab reached Font, Text size, Bold,
  Italic and Underline. In the calendar harness, Left in RTL and Right
  in LTR selected Month and then Agenda. Home returned focus to Week.
  At both smaller sizes we checked provider focus in the default look
  and navigation button order and bounds in all four looks. The inbox
  passed the same desktop checks under FemtoVG with Mesa llvmpipe, which
  runs OpenGL on the CPU.

  **Still to verify before enabling Arabic.**

  | Tier | Remaining checks |
  | --- | --- |
  | 1 | Run the installed app on Linux, Windows and macOS with a hardware GPU. With Orca, NVDA and VoiceOver, follow the focus and reading order through setup, mail, composer, calendar, contacts, files and settings. Check the announced names, selection and return focus when closing a popup. |
  | 2 | On Android and iOS, repeat on a phone and tablet with enlarged text and reduced motion. Check the drawer, tap, hold, scroll and Back, then use TalkBack and VoiceOver to follow the same controls. |
  | 3 | Repeat on OpenHarmony with the host maintainer and record the renderer, input method and accessibility results. |

  Repeat with the translated Arabic catalog when L3 is ready for review.
- [ ] **V3. Review the release candidate.** Run the relevant app, core and
  renderer tests and [repository checks](../CONTRIBUTING.md#local-validation),
  including `scripts/check-looks.py` and `scripts/check-translations.sh`.
  Use `scripts/check-translation-completeness.sh ar` to identify remaining
  strings for review. Open synthetic outgoing `.eml` files in an independent
  client such as Thunderbird. Compare paragraphs, lists, quote rules and
  punctuation there and in a webmail or Outlook test account with permission.
  Record any HTML changes made by the client. Ask an Arabic speaker to
  test setup, reading, replies, draft recovery and language changes.
  Record the platform, renderer and any failures on the tracking issue.
  If rollout needs to pause, keep Arabic in progress while retaining
  independent mail fixes.

  **Reproduce the outgoing mail check.** The [outgoing message tests](../src/rich_compose/outgoing_tests.rs)
  run in the app suite and in the standalone composer probe. The latter
  needs no account. Set `FLECTAR_RTL_EML_DIR` to an empty directory to
  keep the MIME bytes built by the tests. The default run writes no files.

  ```sh
  samples=$(mktemp -d)
  FLECTAR_RTL_EML_DIR="$samples" cargo test --locked -p flectar-renderer-probe \
      --features compose-document,remote-content --test compose_document outgoing_tests
  ls "$samples"
  ```

  | File | What to check in the receiving client |
  | --- | --- |
  | `paragraph-direction.eml` | Persian and the emoji keep their joiners through paste and draft recovery. The Hebrew line is forced LTR. The next line starts with Ada on the right. Read `12:30 UTC` from left to right inside the Arabic appointment. |
  | `mixed-reply.eml` | Check the blank line and parentheses. The first number and bullet are visible on the right. The next items start on the left with `2.` and a bullet. Check the URL target, address, right-hand Arabic quote rule and left-hand nested English rule. |
  | `plain-reply.eml` | Compare the decoded text to the plain alternative of the mixed reply. Check the list prefixes and the two quote levels in logical order. Plain text carries no HTML direction settings. |

  Use **Save As** to compare the original file and the saved message.
  Inspect rich clipboard HTML separately. A client can change what it
  copies while preserving the original message.

  **Findings on Linux.** Thunderbird clipped the first marker of each
  mixed list. [HTML list layout](https://html.spec.whatwg.org/multipage/rendering.html#lists)
  reserves space at the list's start edge. The [composer](../src/rich_compose.rs)
  now sets the outgoing list direction from the first item and gives
  opposite-direction items room for their markers. Numbering continues
  across a direction change. Drafts retain automatic direction.

  The pasted appointment also lost the `dir="ltr"` around the time.
  [Paste](../src/compose_paste.rs), draft import and outgoing HTML now
  preserve the inline span. The [editor](../patches/cosmic-text/README.md#inline-direction-in-pasted-text)
  uses the same grouping across changes of emphasis. The original bytes
  still determine text selection, pointer hits and the plain MIME part.

  **Thunderbird 140.12.0esr on Debian 13.** Opened local files offline
  under Xvfb with software rendering. At 1320×900 and 620×830 the mixed
  reply showed both markers on each side, `12:30 UTC` in order, intact
  parentheses, the blank line and the two quote rules on opposite sides.
  The paragraph sample showed the forced directions and copied back with
  its Persian and emoji joiners intact.

  Save As preserved the bytes of all three messages. When copying the
  rendered body, Thunderbird wrapped the unchanged HTML in a
  `div.moz-text-html` with `lang="x-unicode"` and added a UTF-8 meta tag.
  Its clipboard text omitted the generated list markers. The plain MIME
  alternative kept them. Flectar's receiving sanitizer separately adds
  `rel="noopener noreferrer"` to the link and removes `type="cite"`
  while retaining the quote directions and borders.

  **Plain-text limitation.** Thunderbird's English profile aligned the
  plain reply and both quote bars to the left. It displayed the Arabic
  word between `12:30` and `UTC`. Copying the text restored the exact
  logical order, list markers and quote prefixes. Its rich clipboard
  version added link markup and quote blocks. The actual `text/plain`
  message matched the plain alternative of the HTML reply. Neither part
  acquired direction controls. Use the HTML version to convey the span's
  direction to another client.

  **Local checks for V3.** All 441 targeted tests passed on Linux.
  The run covered 41 standalone Slint tests for fonts, search, popups,
  tabs and mail rows, 42 core tests, 180 document tests, 28 editor
  direction tests, 147 reader tests and three font checks including
  installed fonts. Clippy passed for the app library and both composer
  probe targets. Formatting, platform gates, looks, design corners,
  Slint Viewer, message catalogs, the cosmic-text verifier and translation
  validation passed. The Traditional Chinese PO still has the default
  revision date.

  **Release status on 23 December 2026.** [Weblate](https://translate.flectar.com/projects/flectar-mail/mail/ar/)
  showed 0 of 3,756 strings translated. Running the completeness check
  against the PO from [#1439](https://github.com/flectar/mail/pull/1439)
  at `2507add82` and this branch's template found 3,557 untranslated
  strings. Leave Arabic in progress. Repeat these checks on the activation
  branch with a translated catalog. Full workspace CI, the device and
  accessibility checks in V1 and V2, an authorized webmail or Outlook
  comparison, Arabic-speaker review and reporting results on
  [#1248](https://github.com/flectar/mail/issues/1248) remain open.
