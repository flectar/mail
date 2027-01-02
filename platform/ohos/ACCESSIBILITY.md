# Accessibility on OpenHarmony

## Native accessibility-provider bridge

The Slint-drawn mail UI is hosted in an ArkUI `XComponent`. Since API 13 an
`XComponent` exposes its custom-drawn controls through
`OH_NativeXComponent_GetNativeAccessibilityProvider`; the backend registers
`ArkUI_AccessibilityProviderCallbacks` on that provider during XComponent
registration (`platform/ohos/backend/src/accessibility.rs`). This works on the
API 22 test floor, with no `ARKUI_NODE_CUSTOM` overlay.

Provider callbacks run on IPC threads while Slint's item tree may only be read
on the Slint thread. Each callback is synchronous, so the backend sends a
`WindowTask` through its event channel, builds a plain snapshot (or runs the
action) on the Slint thread, and returns the result within a bounded wait. A
panic in a callback is caught and reported as a failure.

### What is exposed

- One root node (ID `0`, parent `-2100000`) with the XComponent's physical
  surface bounds; its children are the visible accessible Slint items.
- Stable element IDs for each Slint item, including items in embedded popup
  components; element bounds are in physical pixels relative to the XComponent
  origin (ArkUI offsets provider coordinates by the component origin).
- Slint accessible roles mapped to ArkUI component types (`button`, `text`,
  `textInput`, `checkbox`, `radio`, `switch`, `slider`, `progress`, `list`,
  `listItem`, `select`, `tab`, `tabs`, `image`, `container`, etc.).
- Label/accessibility text, value/contents, description, placeholder/hint,
  enabled/visible state, focused and accessibility-focused state, checked and
  checkable state, selected state, editable/password state, range information,
  item index/count, selected text start/end and cursor position (converted from
  Slint's UTF-8 byte offsets to UTF-16 indices).
- Supported actions: click (Slint's default action, or focusing an interactive
  item), scroll forward/backward (Slint increment/decrement, with a wheel event
  fallback for scrollable containers), copy/paste/cut on exposed text inputs,
  set text, select text, set cursor position, and gain/clear accessibility
  focus.
- Accessibility events for clicked, text update, page state update,
  accessibility focus gained/cleared, and live-region announcements. A
  dependency tracker watches Slint live-region properties and text on the
  Slint thread; when one changes, `ANNOUNCE_FOR_ACCESSIBILITY` is sent for the
  affected element.

### Provider callbacks

- `findAccessibilityNodeInfosById` handles current, predecessors, siblings,
  children and recursive-children search modes.
- `findAccessibilityNodeInfosByText` searches the subtree case-insensitively
  over label, contents and description.
- `findFocusedAccessibilityNode` reports input focus (`WindowInner::focus_item`)
  or the provider-local accessibility focus.
- `findNextFocusAccessibilityNode` moves through visible accessible nodes in
  traversal order (forward/right/down next, backward/left/up previous).
- `getAccessibilityNodeCursorPosition` reads the first `TextInput`'s cursor.
- `executeAccessibilityAction` invokes the same Slint accessibility callbacks
  used by desktop screen readers; action arguments accept the ArkUI names
  (`setText`, `selectTextBegin`, `selectTextEnd`, `offset`) and the legacy
  `ACTION_ARGUMENT_*` aliases.
- `clearFocusedFocusAccessibilityNode` clears the tracked accessibility focus.

### Limits

- Scrolling a list without Slint increment/decrement support uses a synthetic
  wheel event at the container centre.
- Clipboard paste reads the pasteboard through the normal Slint/OHOS paste
  path, so a cross-app paste needs the pasteboard ACL or a fresh physical
  paste gesture; in-app copy then paste works without reading the system
  clipboard.
- Reduced motion follows the system accessibility setting on API 23+ and the
  app's own Reduce motion setting on older APIs.

## Verification

- `uitest dumpLayout` queries the provider (`findAccessibilityNodeInfosById`
  mode 8) and the resulting layout contains the Slint text, select and button
  nodes with their bounds.
- With the system screen reader enabled on the API 22 phone, opening the app
  queried the provider and applied accessibility focus to the first Slint node;
  ArkUI drew its green focus rectangle around that element's exact bounds.
- The provider registration and leaf focus action return `0`; no window or
  process crash occurs when the system changes focus.
- `cargo test -p slint-ohos-backend --lib` covers the UTF-16/byte cursor
  conversion (including multibyte text) and ArkUI search-mode tree selection
  (33 tests passed).
