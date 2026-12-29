//! ArkUI accessibility provider bridge for the Slint-drawn XComponent.
//!
//! Since API 13 an XComponent can expose its custom-drawn UI through
//! `OH_NativeXComponent_GetNativeAccessibilityProvider`. The provider's
//! callbacks run on IPC threads and are synchronous, while Slint's item tree
//! must only be touched on the Slint thread. Every query or action therefore
//! travels through the backend's event channel as a `WindowTask`, builds a
//! plain snapshot (or performs the action) on the Slint thread, and returns the
//! result to the waiting provider callback.
//!
//! Slint's accessible tree is mapped to ArkUI element IDs that stay stable for
//! the lifetime of each item (root 0, special parent -2100000). Element queries
//! follow ArkUI's search modes, focus actions update a provider-local
//! accessibility focus, and click/text actions invoke the same Slint
//! accessibility callbacks used by desktop screen readers.

use core::cell::RefCell;
use core::ffi::{CStr, c_char};
use core::pin::Pin;
use core::ptr;
use std::collections::{HashMap, HashSet};
use std::ffi::CString;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use i_slint_core::accessibility::{
    AccessibilityAction, AccessibleStringProperty, SupportedAccessibilityAction,
    accessible_descendents, find_exposed_text_input, find_text_input, nearest_accessible_item,
};
use i_slint_core::api::Window;
use i_slint_core::input::FocusReason;
use i_slint_core::item_tree::{ItemRc, ItemTreeRc, ItemTreeRef, ItemWeak};
use i_slint_core::items::{AccessibleRole, InputType};
use i_slint_core::platform::WindowEvent;
use i_slint_core::properties::PropertyTracker;
use i_slint_core::window::{PopupWindowLocation, WindowInner};

use crate::event::BackendEvent;
use crate::ffi::OH_NativeXComponent;

const ROOT_ID: i32 = 0;
const ROOT_PARENT_ID: i32 = -2_100_000;
const WAIT_LIMIT: Duration = Duration::from_millis(1500);
const ACTION_WAIT_LIMIT: Duration = Duration::from_millis(5000);

// `ArkUI_AccessibilitySearchMode`
const SEARCH_PREDECESSORS: i32 = 1;
const SEARCH_SIBLINGS: i32 = 2;
const SEARCH_CHILDREN: i32 = 4;
const SEARCH_RECURSIVE_CHILDREN: i32 = 8;

// `ArkUI_Accessibility_ActionType`
const ACTION_CLICK: i32 = 0x0000_0010;
const ACTION_GAIN_ACCESSIBILITY_FOCUS: i32 = 0x0000_0040;
const ACTION_CLEAR_ACCESSIBILITY_FOCUS: i32 = 0x0000_0080;
const ACTION_SCROLL_FORWARD: i32 = 0x0000_0100;
const ACTION_SCROLL_BACKWARD: i32 = 0x0000_0200;
const ACTION_COPY: i32 = 0x0000_0400;
const ACTION_PASTE: i32 = 0x0000_0800;
const ACTION_CUT: i32 = 0x0000_1000;
const ACTION_SELECT_TEXT: i32 = 0x0000_2000;
const ACTION_SET_TEXT: i32 = 0x0000_4000;
const ACTION_SET_CURSOR_POSITION: i32 = 0x0010_0000;

// `ArkUI_AccessibilityEventType`
const EVENT_CLICKED: i32 = 0x0000_0001;
const EVENT_TEXT_UPDATE: i32 = 0x0000_0010;
const EVENT_PAGE_STATE_UPDATE: i32 = 0x0000_0020;
const EVENT_ACCESSIBILITY_FOCUSED: i32 = 0x0000_8000;
const EVENT_ACCESSIBILITY_FOCUS_CLEARED: i32 = 0x0001_0000;
const EVENT_ANNOUNCE_FOR_ACCESSIBILITY: i32 = 0x1000_0000;

// `ArkUI_AccessibilityFocusType`
const FOCUS_TYPE_INPUT: i32 = 1;
const FOCUS_TYPE_ACCESSIBILITY: i32 = 2;

// `ArkUI_AccessibilityFocusMoveDirection`
const DIRECTION_UP: i32 = 1;
const DIRECTION_DOWN: i32 = 2;
const DIRECTION_LEFT: i32 = 4;
const DIRECTION_RIGHT: i32 = 8;
const DIRECTION_FORWARD: i32 = 16;
const DIRECTION_BACKWARD: i32 = 32;

const RESULT_SUCCESSFUL: i32 = 0;
const RESULT_FAILED: i32 = -1;
const RESULT_BAD_PARAMETER: i32 = -2;

#[repr(C)]
struct ArkUI_AccessibilityProvider {
    _private: [u8; 0],
}

#[repr(C)]
struct ArkUI_AccessibilityElementInfo {
    _private: [u8; 0],
}

#[repr(C)]
struct ArkUI_AccessibilityElementInfoList {
    _private: [u8; 0],
}

#[repr(C)]
struct ArkUI_AccessibilityEventInfo {
    _private: [u8; 0],
}

#[repr(C)]
struct ArkUI_AccessibilityActionArguments {
    _private: [u8; 0],
}

#[repr(C)]
struct ArkUI_AccessibleAction {
    action_type: i32,
    description: *const c_char,
}

#[repr(C)]
struct ArkUI_AccessibleRect {
    left_top_x: i32,
    left_top_y: i32,
    right_bottom_x: i32,
    right_bottom_y: i32,
}

#[repr(C)]
struct ArkUI_AccessibleRangeInfo {
    min: f64,
    max: f64,
    current: f64,
}

#[repr(C)]
struct AccessibilityProviderCallbacks {
    find_accessibility_node_infos_by_id:
        Option<unsafe extern "C" fn(i64, i32, i32, *mut ArkUI_AccessibilityElementInfoList) -> i32>,
    find_accessibility_node_infos_by_text: Option<
        unsafe extern "C" fn(
            i64,
            *const c_char,
            i32,
            *mut ArkUI_AccessibilityElementInfoList,
        ) -> i32,
    >,
    find_focused_accessibility_node:
        Option<unsafe extern "C" fn(i64, i32, i32, *mut ArkUI_AccessibilityElementInfo) -> i32>,
    find_next_focus_accessibility_node:
        Option<unsafe extern "C" fn(i64, i32, i32, *mut ArkUI_AccessibilityElementInfo) -> i32>,
    execute_accessibility_action:
        Option<unsafe extern "C" fn(i64, i32, *mut ArkUI_AccessibilityActionArguments, i32) -> i32>,
    clear_focused_focus_accessibility_node: Option<unsafe extern "C" fn() -> i32>,
    get_accessibility_node_cursor_position: Option<unsafe extern "C" fn(i64, i32, *mut i32) -> i32>,
}

// The accessibility APIs live in the same NDK library as the XComponent API.
#[link(name = "ace_ndk.z", kind = "dylib")]
unsafe extern "C" {
    fn OH_NativeXComponent_GetNativeAccessibilityProvider(
        component: *mut OH_NativeXComponent,
        handle: *mut *mut ArkUI_AccessibilityProvider,
    ) -> i32;
    fn OH_ArkUI_AccessibilityProviderRegisterCallback(
        provider: *mut ArkUI_AccessibilityProvider,
        callbacks: *mut AccessibilityProviderCallbacks,
    ) -> i32;
    fn OH_ArkUI_SendAccessibilityAsyncEvent(
        provider: *mut ArkUI_AccessibilityProvider,
        event_info: *mut ArkUI_AccessibilityEventInfo,
        callback: Option<unsafe extern "C" fn(i32)>,
    );
    fn OH_ArkUI_CreateAccessibilityElementInfo() -> *mut ArkUI_AccessibilityElementInfo;
    fn OH_ArkUI_DestoryAccessibilityElementInfo(info: *mut ArkUI_AccessibilityElementInfo);
    fn OH_ArkUI_CreateAccessibilityEventInfo() -> *mut ArkUI_AccessibilityEventInfo;
    fn OH_ArkUI_DestoryAccessibilityEventInfo(info: *mut ArkUI_AccessibilityEventInfo);
    fn OH_ArkUI_AccessibilityEventSetEventType(
        event_info: *mut ArkUI_AccessibilityEventInfo,
        event_type: i32,
    ) -> i32;
    fn OH_ArkUI_AccessibilityEventSetElementInfo(
        event_info: *mut ArkUI_AccessibilityEventInfo,
        element_info: *mut ArkUI_AccessibilityElementInfo,
    ) -> i32;
    fn OH_ArkUI_AccessibilityEventSetTextAnnouncedForAccessibility(
        event_info: *mut ArkUI_AccessibilityEventInfo,
        text: *const c_char,
    ) -> i32;
    fn OH_ArkUI_FindAccessibilityActionArgumentByKey(
        arguments: *mut ArkUI_AccessibilityActionArguments,
        key: *const c_char,
        value: *mut *mut c_char,
    ) -> i32;
    fn OH_ArkUI_AddAndGetAccessibilityElementInfo(
        list: *mut ArkUI_AccessibilityElementInfoList,
    ) -> *mut ArkUI_AccessibilityElementInfo;
    fn OH_ArkUI_AccessibilityElementInfoSetElementId(
        info: *mut ArkUI_AccessibilityElementInfo,
        element_id: i32,
    ) -> i32;
    fn OH_ArkUI_AccessibilityElementInfoSetParentId(
        info: *mut ArkUI_AccessibilityElementInfo,
        parent_id: i32,
    ) -> i32;
    fn OH_ArkUI_AccessibilityElementInfoSetComponentType(
        info: *mut ArkUI_AccessibilityElementInfo,
        component_type: *const c_char,
    ) -> i32;
    fn OH_ArkUI_AccessibilityElementInfoSetContents(
        info: *mut ArkUI_AccessibilityElementInfo,
        contents: *const c_char,
    ) -> i32;
    fn OH_ArkUI_AccessibilityElementInfoSetHintText(
        info: *mut ArkUI_AccessibilityElementInfo,
        hint_text: *const c_char,
    ) -> i32;
    fn OH_ArkUI_AccessibilityElementInfoSetAccessibilityText(
        info: *mut ArkUI_AccessibilityElementInfo,
        text: *const c_char,
    ) -> i32;
    fn OH_ArkUI_AccessibilityElementInfoSetAccessibilityDescription(
        info: *mut ArkUI_AccessibilityElementInfo,
        description: *const c_char,
    ) -> i32;
    fn OH_ArkUI_AccessibilityElementInfoSetChildNodeIds(
        info: *mut ArkUI_AccessibilityElementInfo,
        child_count: i32,
        child_node_ids: *mut i64,
    ) -> i32;
    fn OH_ArkUI_AccessibilityElementInfoSetOperationActions(
        info: *mut ArkUI_AccessibilityElementInfo,
        operation_count: i32,
        operation_actions: *mut ArkUI_AccessibleAction,
    ) -> i32;
    fn OH_ArkUI_AccessibilityElementInfoSetScreenRect(
        info: *mut ArkUI_AccessibilityElementInfo,
        screen_rect: *mut ArkUI_AccessibleRect,
    ) -> i32;
    fn OH_ArkUI_AccessibilityElementInfoSetCheckable(
        info: *mut ArkUI_AccessibilityElementInfo,
        checkable: bool,
    ) -> i32;
    fn OH_ArkUI_AccessibilityElementInfoSetChecked(
        info: *mut ArkUI_AccessibilityElementInfo,
        checked: bool,
    ) -> i32;
    fn OH_ArkUI_AccessibilityElementInfoSetFocusable(
        info: *mut ArkUI_AccessibilityElementInfo,
        focusable: bool,
    ) -> i32;
    fn OH_ArkUI_AccessibilityElementInfoSetFocused(
        info: *mut ArkUI_AccessibilityElementInfo,
        focused: bool,
    ) -> i32;
    fn OH_ArkUI_AccessibilityElementInfoSetVisible(
        info: *mut ArkUI_AccessibilityElementInfo,
        visible: bool,
    ) -> i32;
    fn OH_ArkUI_AccessibilityElementInfoSetAccessibilityFocused(
        info: *mut ArkUI_AccessibilityElementInfo,
        focused: bool,
    ) -> i32;
    fn OH_ArkUI_AccessibilityElementInfoSetSelected(
        info: *mut ArkUI_AccessibilityElementInfo,
        selected: bool,
    ) -> i32;
    fn OH_ArkUI_AccessibilityElementInfoSetClickable(
        info: *mut ArkUI_AccessibilityElementInfo,
        clickable: bool,
    ) -> i32;
    fn OH_ArkUI_AccessibilityElementInfoSetLongClickable(
        info: *mut ArkUI_AccessibilityElementInfo,
        long_clickable: bool,
    ) -> i32;
    fn OH_ArkUI_AccessibilityElementInfoSetEnabled(
        info: *mut ArkUI_AccessibilityElementInfo,
        enabled: bool,
    ) -> i32;
    fn OH_ArkUI_AccessibilityElementInfoSetIsPassword(
        info: *mut ArkUI_AccessibilityElementInfo,
        password: bool,
    ) -> i32;
    fn OH_ArkUI_AccessibilityElementInfoSetScrollable(
        info: *mut ArkUI_AccessibilityElementInfo,
        scrollable: bool,
    ) -> i32;
    fn OH_ArkUI_AccessibilityElementInfoSetEditable(
        info: *mut ArkUI_AccessibilityElementInfo,
        editable: bool,
    ) -> i32;
    fn OH_ArkUI_AccessibilityElementInfoSetIsHint(
        info: *mut ArkUI_AccessibilityElementInfo,
        is_hint: bool,
    ) -> i32;
    fn OH_ArkUI_AccessibilityElementInfoSetRangeInfo(
        info: *mut ArkUI_AccessibilityElementInfo,
        range_info: *mut ArkUI_AccessibleRangeInfo,
    ) -> i32;
    fn OH_ArkUI_AccessibilityElementInfoSetSelectedTextStart(
        info: *mut ArkUI_AccessibilityElementInfo,
        start: i32,
    ) -> i32;
    fn OH_ArkUI_AccessibilityElementInfoSetSelectedTextEnd(
        info: *mut ArkUI_AccessibilityElementInfo,
        end: i32,
    ) -> i32;
    fn OH_ArkUI_AccessibilityElementInfoSetCurrentItemIndex(
        info: *mut ArkUI_AccessibilityElementInfo,
        index: i32,
    ) -> i32;
    fn OH_ArkUI_AccessibilityElementInfoSetItemCount(
        info: *mut ArkUI_AccessibilityElementInfo,
        count: i32,
    ) -> i32;
    fn OH_ArkUI_AccessibilityElementInfoSetAccessibilityLevel(
        info: *mut ArkUI_AccessibilityElementInfo,
        level: *const c_char,
    ) -> i32;
}

static PROVIDER: AtomicPtr<ArkUI_AccessibilityProvider> = AtomicPtr::new(ptr::null_mut());
static QUERY_LOGGED: AtomicU32 = AtomicU32::new(0);
static ACTION_LOGGED: AtomicU32 = AtomicU32::new(0);
static EVENT_LOGGED: AtomicBool = AtomicBool::new(false);

/// Registers the accessibility provider on the XComponent. Must run on the UI
/// thread, once, when the native XComponent is created.
///
/// # Safety
///
/// `component` must be the live XComponent pointer supplied by the loader.
pub(crate) unsafe fn install(component: *mut OH_NativeXComponent) {
    if component.is_null() || !PROVIDER.load(Ordering::SeqCst).is_null() {
        return;
    }
    let mut provider = ptr::null_mut();
    // SAFETY: `component` is the live XComponent and `provider` is writable.
    let rc =
        unsafe { OH_NativeXComponent_GetNativeAccessibilityProvider(component, &mut provider) };
    if rc != 0 || provider.is_null() {
        crate::log::error(&format!(
            "accessibility: GetNativeAccessibilityProvider failed: rc={rc}"
        ));
        return;
    }
    let callbacks: &'static mut AccessibilityProviderCallbacks =
        Box::leak(Box::new(AccessibilityProviderCallbacks {
            find_accessibility_node_infos_by_id: Some(find_accessibility_node_infos_by_id),
            find_accessibility_node_infos_by_text: Some(find_accessibility_node_infos_by_text),
            find_focused_accessibility_node: Some(find_focused_accessibility_node),
            find_next_focus_accessibility_node: Some(find_next_focus_accessibility_node),
            execute_accessibility_action: Some(execute_accessibility_action),
            clear_focused_focus_accessibility_node: Some(clear_focused_focus_accessibility_node),
            get_accessibility_node_cursor_position: Some(get_accessibility_node_cursor_position),
        }));
    // SAFETY: the callback table is leaked for the process lifetime, as the
    // system keeps using it after registration.
    let rc = unsafe { OH_ArkUI_AccessibilityProviderRegisterCallback(provider, callbacks) };
    if rc != 0 {
        crate::log::error(&format!("accessibility: RegisterCallback failed: rc={rc}"));
        return;
    }
    PROVIDER.store(provider, Ordering::SeqCst);
    crate::log::info("accessibility: ArkUI provider registered");
}

fn provider() -> *mut ArkUI_AccessibilityProvider {
    PROVIDER.load(Ordering::SeqCst)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ElementAction {
    Click,
    ScrollForward,
    ScrollBackward,
    Copy,
    Paste,
    Cut,
    SelectText,
    SetCursorPosition,
    SetText,
}

#[derive(Clone)]
struct Element {
    id: i32,
    parent_id: i32,
    children: Vec<i32>,
    component_type: &'static str,
    contents: String,
    label: String,
    description: String,
    hint_text: String,
    rect: (i32, i32, i32, i32),
    enabled: bool,
    visible: bool,
    checkable: bool,
    checked: bool,
    focusable: bool,
    focused: bool,
    accessibility_focused: bool,
    selected: bool,
    clickable: bool,
    scrollable: bool,
    editable: bool,
    password: bool,
    range: Option<(f64, f64, f64)>,
    selected_text: Option<(i32, i32)>,
    cursor_position: Option<i32>,
    item_count: Option<i32>,
    item_index: Option<i32>,
    live_region: u8,
    actions: Vec<ElementAction>,
    is_root: bool,
}

impl Element {
    fn root(width: u32, height: u32) -> Self {
        Self {
            id: ROOT_ID,
            parent_id: ROOT_PARENT_ID,
            children: Vec::new(),
            component_type: "root",
            contents: String::new(),
            label: String::new(),
            description: String::new(),
            hint_text: String::new(),
            rect: (0, 0, width as i32, height as i32),
            enabled: true,
            visible: true,
            checkable: false,
            checked: false,
            focusable: false,
            focused: false,
            accessibility_focused: false,
            selected: false,
            clickable: false,
            scrollable: false,
            editable: false,
            password: false,
            range: None,
            selected_text: None,
            cursor_position: None,
            item_count: None,
            item_index: None,
            live_region: 0,
            actions: Vec::new(),
            is_root: true,
        }
    }
}

struct Snapshot {
    nodes: Vec<Element>,
    index_by_id: HashMap<i32, usize>,
}

impl Snapshot {
    fn new(nodes: Vec<Element>) -> Self {
        let index_by_id = nodes
            .iter()
            .enumerate()
            .map(|(index, node)| (node.id, index))
            .collect();
        Self { nodes, index_by_id }
    }

    fn node(&self, id: i32) -> Option<&Element> {
        self.index_by_id.get(&id).map(|&index| &self.nodes[index])
    }
}

#[derive(Clone)]
struct Entry {
    key: (usize, u32),
    weak: ItemWeak,
}

#[derive(Default)]
struct AdapterState {
    next_id: i32,
    by_key: HashMap<(usize, u32), i32>,
    entries: HashMap<i32, Entry>,
    accessibility_focus: Option<i32>,
}

impl AdapterState {
    fn cleanup(&mut self) {
        let dead = self
            .entries
            .iter()
            .filter(|(_, entry)| entry.weak.upgrade().is_none())
            .map(|(id, _)| *id)
            .collect::<Vec<_>>();
        for id in dead {
            if let Some(entry) = self.entries.remove(&id) {
                self.by_key.remove(&entry.key);
            }
        }
        if self.next_id <= 0 {
            self.next_id = 1;
        }
    }

    fn item_key(item: &ItemRc) -> (usize, u32) {
        let component = item.item_tree();
        // SAFETY: borrow only reads the RC pointer for the duration of this
        // expression.
        let ptr = ItemTreeRef::as_ptr(ItemTreeRc::borrow(component)).as_ptr() as usize;
        (ptr, item.index())
    }

    fn id_for(&mut self, item: &ItemRc) -> i32 {
        let key = Self::item_key(item);
        if let Some(&id) = self.by_key.get(&key)
            && self.entries.get(&id).is_some_and(|entry| {
                entry.key.0.eq(&key.0) && entry.weak.upgrade().as_ref() == Some(item)
            })
        {
            return id;
        }
        if let Some(old) = self.by_key.remove(&key) {
            self.entries.remove(&old);
        }
        let id = self.next_id.max(1);
        self.next_id = id.saturating_add(1);
        self.by_key.insert(key, id);
        self.entries.insert(
            id,
            Entry {
                key: (key.0, key.1),
                weak: item.downgrade(),
            },
        );
        id
    }

    fn item_for(&self, id: i32) -> Option<ItemRc> {
        self.entries.get(&id).and_then(|entry| entry.weak.upgrade())
    }

    fn id_for_existing(&self, item: &ItemRc) -> Option<i32> {
        let key = Self::item_key(item);
        self.by_key.get(&key).copied()
    }
}

thread_local! {
    static STATE: RefCell<AdapterState> = RefCell::new(AdapterState::default());
}

/// Builds a complete accessibility snapshot on the Slint thread.
fn build_snapshot(window: &Window) -> Snapshot {
    let window_inner = WindowInner::from_pub(window);
    window_inner.ensure_tree_instantiated();
    let size = window.size();
    let scale = {
        let factor = window.scale_factor();
        if factor > 0.0 { factor } else { 1.0 }
    };
    let focus_accessible = window_inner
        .focus_item
        .borrow()
        .upgrade()
        .map(nearest_accessible_item);
    let component = window_inner.try_component();
    let popups = window_inner
        .active_popups()
        .iter()
        .filter_map(|popup| match popup.location {
            PopupWindowLocation::ChildWindow(_) => {
                Some((popup.component.clone(), popup.parent_item.clone()))
            }
            PopupWindowLocation::TopLevel(_) => None,
        })
        .collect::<Vec<_>>();

    STATE.with(|cell| {
        let mut state = cell.borrow_mut();
        state.cleanup();
        let mut nodes = Vec::new();
        nodes.push(Element::root(size.width, size.height));
        let mut root_children = Vec::new();
        if let Some(component) = component {
            let root_item = ItemRc::new_root(component);
            for child in accessible_descendents(&root_item) {
                if !child.is_visible() {
                    continue;
                }
                let id = build_element(
                    &mut state,
                    &child,
                    0,
                    focus_accessible.as_ref(),
                    scale,
                    &mut nodes,
                );
                root_children.push(id);
            }
            for (component, parent_item) in popups {
                let popup_root = ItemRc::new_root(component);
                let parent_id = parent_item
                    .upgrade()
                    .map(nearest_accessible_item)
                    .filter(|item| item != &root_item)
                    .and_then(|item| state.id_for_existing(&item))
                    .unwrap_or(ROOT_ID);
                let mut popup_children = Vec::new();
                for child in accessible_descendents(&popup_root) {
                    if !child.is_visible() {
                        continue;
                    }
                    let id = build_element(
                        &mut state,
                        &child,
                        parent_id,
                        focus_accessible.as_ref(),
                        scale,
                        &mut nodes,
                    );
                    popup_children.push(id);
                }
                if let Some(parent) = nodes.iter_mut().find(|node| node.id == parent_id) {
                    parent.children.extend(popup_children);
                } else {
                    root_children.extend(popup_children);
                }
            }
        }
        nodes[0].children = root_children;
        let snapshot = Snapshot::new(nodes);
        if state
            .accessibility_focus
            .is_some_and(|id| !snapshot.index_by_id.contains_key(&id))
        {
            state.accessibility_focus = None;
        }
        snapshot
    })
}

fn build_element(
    state: &mut AdapterState,
    item: &ItemRc,
    parent_id: i32,
    focus_accessible: Option<&ItemRc>,
    scale: f32,
    nodes: &mut Vec<Element>,
) -> i32 {
    let id = state.id_for(item);
    let element = element_for_item(state, item, id, parent_id, focus_accessible, scale);
    let index = nodes.len();
    nodes.push(element);
    let mut child_ids = Vec::new();
    for child in accessible_descendents(item) {
        if !child.is_visible() {
            continue;
        }
        let child_id = build_element(state, &child, id, focus_accessible, scale, nodes);
        child_ids.push(child_id);
    }
    nodes[index].children = child_ids;
    id
}

fn element_for_item(
    state: &AdapterState,
    item: &ItemRc,
    id: i32,
    parent_id: i32,
    focus_accessible: Option<&ItemRc>,
    scale: f32,
) -> Element {
    let role = item.accessible_role();
    let text_input = find_text_input(item);
    let input_type = text_input
        .as_ref()
        .map(|input| input.as_pin_ref().input_type.get_internal());
    let is_text_input = role == AccessibleRole::TextInput;
    let password = input_type == Some(InputType::Password);

    let label = string_property(item, AccessibleStringProperty::Label);
    let value = string_property(item, AccessibleStringProperty::Value);
    let description = string_property(item, AccessibleStringProperty::Description);
    let hint_text = string_property(item, AccessibleStringProperty::PlaceholderText);
    let is_checkable = string_property(item, AccessibleStringProperty::Checkable)
        .is_some_and(|value| value == "true");
    let checked = is_checkable
        && string_property(item, AccessibleStringProperty::Checked)
            .is_some_and(|value| value == "true");
    let enabled = string_property(item, AccessibleStringProperty::Enabled)
        .is_none_or(|value| value == "true");
    let editable = is_text_input
        && string_property(item, AccessibleStringProperty::ReadOnly)
            .is_none_or(|value| value != "true");
    let selected = string_property(item, AccessibleStringProperty::ItemSelectable)
        .is_some_and(|value| value == "true")
        && string_property(item, AccessibleStringProperty::ItemSelected)
            .is_some_and(|value| value == "true");
    let item_count = string_property(item, AccessibleStringProperty::ItemCount)
        .and_then(|value| value.parse::<i32>().ok());
    let item_index = string_property(item, AccessibleStringProperty::ItemIndex)
        .and_then(|value| value.parse::<i32>().ok());
    let live_region = match string_property(item, AccessibleStringProperty::LiveRegion).as_deref() {
        Some("polite") => 1,
        Some("assertive") => 2,
        _ => 0,
    };

    let text = text_input
        .as_ref()
        .map(|input| input.as_pin_ref().text.get_internal());
    let (selected_text, cursor_position) = if let Some(text) = text.as_ref() {
        let input = text_input.as_ref().unwrap().as_pin_ref();
        let cursor_byte = input.cursor_position_byte_offset.get_internal();
        let anchor_byte = input.anchor_position_byte_offset.get_internal();
        let cursor = byte_to_utf16(text.as_str(), cursor_byte);
        let anchor = byte_to_utf16(text.as_str(), anchor_byte);
        (Some((anchor.min(cursor), anchor.max(cursor))), Some(cursor))
    } else {
        (None, None)
    };
    let exposed_input = find_exposed_text_input(item);
    let has_selection = selected_text.is_some_and(|(start, end)| end > start);

    let supported = item.supported_accessibility_actions();
    let focused = focus_accessible.is_some_and(|focus| focus == item);
    let interactive = matches!(
        role,
        AccessibleRole::Button
            | AccessibleRole::Checkbox
            | AccessibleRole::Combobox
            | AccessibleRole::List
            | AccessibleRole::Slider
            | AccessibleRole::Spinbox
            | AccessibleRole::Tab
            | AccessibleRole::TextInput
            | AccessibleRole::Switch
            | AccessibleRole::ListItem
            | AccessibleRole::RadioButton
            | AccessibleRole::RadioGroup
    ) || supported.intersects(
        SupportedAccessibilityAction::Default
            | SupportedAccessibilityAction::SetValue
            | SupportedAccessibilityAction::SetSelectionOffsets
            | SupportedAccessibilityAction::Increment
            | SupportedAccessibilityAction::Decrement
            | SupportedAccessibilityAction::Expand,
    );
    let clickable =
        supported.contains(SupportedAccessibilityAction::Default) || (interactive && !focused);

    let mut actions = Vec::new();
    if clickable {
        actions.push(ElementAction::Click);
    }
    if supported.contains(SupportedAccessibilityAction::Increment) {
        actions.push(ElementAction::ScrollForward);
    }
    if supported.contains(SupportedAccessibilityAction::Decrement) {
        actions.push(ElementAction::ScrollBackward);
    }
    if supported.contains(SupportedAccessibilityAction::SetSelectionOffsets) {
        actions.push(ElementAction::SelectText);
        actions.push(ElementAction::SetCursorPosition);
    }
    if supported.contains(SupportedAccessibilityAction::SetValue) {
        actions.push(ElementAction::SetText);
    }
    let copy_allowed = exposed_input.is_some() && !password && has_selection;
    if copy_allowed {
        actions.push(ElementAction::Copy);
    }
    if copy_allowed && editable {
        actions.push(ElementAction::Cut);
    }
    if exposed_input.is_some() && editable {
        actions.push(ElementAction::Paste);
    }
    let scrollable = !actions.iter().all(|action| {
        !matches!(
            action,
            ElementAction::ScrollForward | ElementAction::ScrollBackward
        )
    }) || matches!(
        role,
        AccessibleRole::List | AccessibleRole::Table | AccessibleRole::Tree
    );
    if scrollable && !actions.contains(&ElementAction::ScrollForward) {
        actions.push(ElementAction::ScrollForward);
    }
    if scrollable && !actions.contains(&ElementAction::ScrollBackward) {
        actions.push(ElementAction::ScrollBackward);
    }

    let range = match (
        string_property(item, AccessibleStringProperty::ValueMinimum).and_then(|v| v.parse().ok()),
        string_property(item, AccessibleStringProperty::ValueMaximum).and_then(|v| v.parse().ok()),
    ) {
        (Some(min), Some(max)) => {
            let current = value
                .as_deref()
                .and_then(|v| v.parse::<f64>().ok())
                .unwrap_or(min);
            Some((min, max, current))
        }
        _ => None,
    };

    let geometry = item.geometry();
    let origin = item.map_to_native_window(geometry.origin);
    let left = to_pixels(origin.x, scale);
    let top = to_pixels(origin.y, scale);
    let right = to_pixels(origin.x + geometry.size.width, scale);
    let bottom = to_pixels(origin.y + geometry.size.height, scale);

    Element {
        id,
        parent_id,
        children: Vec::new(),
        component_type: component_type(role, text_input.is_some()),
        contents: value.unwrap_or_default(),
        label: label.unwrap_or_default(),
        description: description.unwrap_or_default(),
        hint_text: hint_text.unwrap_or_default(),
        rect: (left, top, right.max(left), bottom.max(top)),
        enabled,
        visible: true,
        checkable: is_checkable,
        checked,
        focusable: true,
        focused,
        accessibility_focused: state.accessibility_focus == Some(id),
        selected,
        clickable,
        scrollable,
        editable,
        password,
        range,
        selected_text,
        cursor_position,
        item_count,
        item_index,
        live_region,
        actions,
        is_root: false,
    }
}

fn string_property(item: &ItemRc, property: AccessibleStringProperty) -> Option<String> {
    item.accessible_string_property(property)
        .map(|value| value.to_string())
}

fn component_type(role: AccessibleRole, has_text_input: bool) -> &'static str {
    if has_text_input && role == AccessibleRole::TextInput {
        return "textInput";
    }
    match role {
        AccessibleRole::Button => "button",
        AccessibleRole::Checkbox => "checkbox",
        AccessibleRole::Combobox => "select",
        AccessibleRole::Groupbox => "container",
        AccessibleRole::List => "list",
        AccessibleRole::Slider => "slider",
        AccessibleRole::Spinbox => "textInput",
        AccessibleRole::Tab => "tab",
        AccessibleRole::TabList => "tabs",
        AccessibleRole::TabPanel => "container",
        AccessibleRole::Text => "text",
        AccessibleRole::Table => "grid",
        AccessibleRole::Tree => "tree",
        AccessibleRole::TextInput => "textInput",
        AccessibleRole::ProgressIndicator => "progress",
        AccessibleRole::Switch => "switch",
        AccessibleRole::ListItem => "listItem",
        AccessibleRole::Image => "image",
        AccessibleRole::RadioButton => "radio",
        AccessibleRole::RadioGroup => "container",
        AccessibleRole::WindowTitleBar => "container",
        AccessibleRole::Banner
        | AccessibleRole::Complementary
        | AccessibleRole::ContentInfo
        | AccessibleRole::Form
        | AccessibleRole::Main
        | AccessibleRole::Navigation
        | AccessibleRole::Region
        | AccessibleRole::Search
        | AccessibleRole::None => "container",
        _ => "container",
    }
}

fn to_pixels(value: f32, scale: f32) -> i32 {
    if !value.is_finite() {
        return 0;
    }
    (value * scale)
        .round()
        .clamp(i32::MIN as f32, i32::MAX as f32) as i32
}

fn byte_to_utf16(text: &str, byte: i32) -> i32 {
    let limit = usize::try_from(byte).unwrap_or(0).min(text.len());
    let mut units = 0usize;
    for (index, ch) in text.char_indices() {
        if index >= limit {
            break;
        }
        units += ch.len_utf16();
    }
    i32::try_from(units).unwrap_or(i32::MAX)
}

fn utf16_to_byte(text: &str, utf16: i32) -> usize {
    let target = usize::try_from(utf16).unwrap_or(0);
    let mut units = 0usize;
    let mut bytes = 0usize;
    for ch in text.chars() {
        if units >= target {
            break;
        }
        let width = ch.len_utf16();
        if units + width > target {
            break;
        }
        units += width;
        bytes += ch.len_utf8();
    }
    bytes
}

fn item_text(item: &ItemRc) -> Option<String> {
    if let Some(input) = find_text_input(item) {
        Some(input.as_pin_ref().text.get_internal().to_string())
    } else {
        string_property(item, AccessibleStringProperty::Value)
    }
}

fn with_snapshot() -> Option<Snapshot> {
    let (sender, receiver) = mpsc::sync_channel(1);
    crate::xcomponent::send(BackendEvent::WindowTask(Box::new(move |window| {
        let snapshot = window.map(build_snapshot);
        let _ = sender.send(snapshot);
    })));
    receiver.recv_timeout(WAIT_LIMIT).ok().flatten()
}

enum ActionRequest {
    Click,
    GainFocus,
    ClearFocus,
    ScrollForward,
    ScrollBackward,
    Copy,
    Paste,
    Cut,
    SetText(String),
    SelectText { start: i32, end: i32 },
    SetCursor(i32),
}

#[derive(Clone, Copy)]
enum ClipboardOperation {
    Copy,
    Paste,
    Cut,
}

struct ActionOutcome {
    code: i32,
    event: Option<(i32, Option<Element>)>,
}

fn run_action(element_id: i64, request: ActionRequest) -> ActionOutcome {
    let id = element_id_to_id(element_id);
    let (sender, receiver) = mpsc::sync_channel(1);
    crate::xcomponent::send(BackendEvent::WindowTask(Box::new(move |window| {
        let outcome = execute_action_on_ui(window, id, request);
        let _ = sender.send(outcome);
    })));
    receiver
        .recv_timeout(ACTION_WAIT_LIMIT)
        .ok()
        .unwrap_or(ActionOutcome {
            code: RESULT_FAILED,
            event: None,
        })
}

fn execute_action_on_ui(window: Option<&Window>, id: i32, request: ActionRequest) -> ActionOutcome {
    let Some(window) = window else {
        return failed_outcome();
    };
    let window_inner = WindowInner::from_pub(window);
    let snapshot = build_snapshot(window);
    let Some(node) = snapshot.node(id) else {
        return ActionOutcome {
            code: RESULT_BAD_PARAMETER,
            event: None,
        };
    };
    let item = STATE.with(|cell| cell.borrow().item_for(id));
    let Some(item) = item else {
        return failed_outcome();
    };

    match request {
        ActionRequest::GainFocus => {
            STATE.with(|cell| cell.borrow_mut().accessibility_focus = Some(id));
            let snapshot = build_snapshot(window);
            ActionOutcome {
                code: RESULT_SUCCESSFUL,
                event: Some((EVENT_ACCESSIBILITY_FOCUSED, snapshot.node(id).cloned())),
            }
        }
        ActionRequest::ClearFocus => {
            STATE.with(|cell| {
                let mut state = cell.borrow_mut();
                if state.accessibility_focus == Some(id) {
                    state.accessibility_focus = None;
                }
            });
            let snapshot = build_snapshot(window);
            ActionOutcome {
                code: RESULT_SUCCESSFUL,
                event: Some((
                    EVENT_ACCESSIBILITY_FOCUS_CLEARED,
                    snapshot.node(id).cloned(),
                )),
            }
        }
        ActionRequest::Click => {
            let supported = item.supported_accessibility_actions();
            if supported.contains(SupportedAccessibilityAction::Default) {
                item.accessible_action(&AccessibilityAction::Default);
            } else if node.focusable && !node.focused {
                window_inner.set_focus_item(&item, true, FocusReason::PointerClick);
            } else {
                return failed_outcome();
            }
            let snapshot = build_snapshot(window);
            ActionOutcome {
                code: RESULT_SUCCESSFUL,
                event: Some((EVENT_CLICKED, snapshot.node(id).cloned())),
            }
        }
        ActionRequest::Copy => apply_clipboard_action(window, &item, id, ClipboardOperation::Copy),
        ActionRequest::Paste => {
            apply_clipboard_action(window, &item, id, ClipboardOperation::Paste)
        }
        ActionRequest::Cut => apply_clipboard_action(window, &item, id, ClipboardOperation::Cut),
        ActionRequest::SetText(text) => {
            if !item
                .supported_accessibility_actions()
                .contains(SupportedAccessibilityAction::SetValue)
            {
                return failed_outcome();
            }
            item.accessible_action(&AccessibilityAction::SetValue(text.into()));
            let snapshot = build_snapshot(window);
            ActionOutcome {
                code: RESULT_SUCCESSFUL,
                event: Some((EVENT_TEXT_UPDATE, snapshot.node(id).cloned())),
            }
        }
        ActionRequest::SelectText { start, end } => {
            if !item
                .supported_accessibility_actions()
                .contains(SupportedAccessibilityAction::SetSelectionOffsets)
            {
                return failed_outcome();
            }
            let text = item_text(&item).unwrap_or_default();
            let anchor = utf16_to_byte(&text, start) as i32;
            let focus = utf16_to_byte(&text, end) as i32;
            item.accessible_action(&AccessibilityAction::SetSelectionOffsets(anchor, focus));
            ActionOutcome {
                code: RESULT_SUCCESSFUL,
                event: None,
            }
        }
        ActionRequest::SetCursor(offset) => {
            if !item
                .supported_accessibility_actions()
                .contains(SupportedAccessibilityAction::SetSelectionOffsets)
            {
                return failed_outcome();
            }
            let text = item_text(&item).unwrap_or_default();
            let position = utf16_to_byte(&text, offset) as i32;
            item.accessible_action(&AccessibilityAction::SetSelectionOffsets(
                position, position,
            ));
            ActionOutcome {
                code: RESULT_SUCCESSFUL,
                event: None,
            }
        }
        ActionRequest::ScrollForward | ActionRequest::ScrollBackward => {
            let forward = matches!(request, ActionRequest::ScrollForward);
            let supported = item.supported_accessibility_actions();
            if forward && supported.contains(SupportedAccessibilityAction::Increment) {
                item.accessible_action(&AccessibilityAction::Increment);
            } else if !forward && supported.contains(SupportedAccessibilityAction::Decrement) {
                item.accessible_action(&AccessibilityAction::Decrement);
            } else if node.scrollable {
                scroll_node(window, node, forward);
            } else {
                return failed_outcome();
            }
            ActionOutcome {
                code: RESULT_SUCCESSFUL,
                event: Some((EVENT_PAGE_STATE_UPDATE, Some(node.clone()))),
            }
        }
    }
}

fn apply_clipboard_action(
    window: &Window,
    item: &ItemRc,
    id: i32,
    operation: ClipboardOperation,
) -> ActionOutcome {
    let Some((inner_item, input)) = find_exposed_text_input(item) else {
        return failed_outcome();
    };
    let adapter = WindowInner::from_pub(window).window_adapter();
    match operation {
        ClipboardOperation::Copy => input.as_pin_ref().copy(&adapter),
        ClipboardOperation::Paste => input.as_pin_ref().paste(&adapter, &inner_item),
        ClipboardOperation::Cut => input.as_pin_ref().cut(&adapter, &inner_item),
    }
    let event = if matches!(operation, ClipboardOperation::Copy) {
        None
    } else {
        let snapshot = build_snapshot(window);
        Some((EVENT_TEXT_UPDATE, snapshot.node(id).cloned()))
    };
    ActionOutcome {
        code: RESULT_SUCCESSFUL,
        event,
    }
}

fn scroll_node(window: &Window, node: &Element, forward: bool) {
    let scale = {
        let factor = window.scale_factor();
        if factor > 0.0 { factor } else { 1.0 }
    };
    let center_x = (node.rect.0 + node.rect.2) as f32 / 2.0 / scale;
    let center_y = (node.rect.1 + node.rect.3) as f32 / 2.0 / scale;
    let page = ((node.rect.3 - node.rect.1) as f32 / scale * 0.8).max(80.0);
    let delta_y = if forward { -page } else { page };
    let _ = window.dispatch_event_with_result(WindowEvent::PointerScrolled {
        position: slint::LogicalPosition::new(center_x, center_y),
        delta_x: 0.0,
        delta_y,
    });
}

fn failed_outcome() -> ActionOutcome {
    ActionOutcome {
        code: RESULT_FAILED,
        event: None,
    }
}

fn element_id_to_id(element_id: i64) -> i32 {
    if element_id == -1 {
        ROOT_ID
    } else {
        i32::try_from(element_id).unwrap_or(-1)
    }
}

fn c_string(value: &str) -> CString {
    CString::new(value.replace('\0', "\u{FFFD}")).unwrap_or_default()
}

unsafe fn fill_element(info: *mut ArkUI_AccessibilityElementInfo, node: &Element) {
    if info.is_null() {
        return;
    }
    let component_type = c_string(node.component_type);
    let contents = c_string(&node.contents);
    let label = c_string(&node.label);
    let description = c_string(&node.description);
    let hint = c_string(&node.hint_text);
    let level = c_string(if node.is_root { "no" } else { "yes" });

    // SAFETY: `info` is a non-null element owned by the caller; all strings
    // stay alive for the duration of each call.
    unsafe {
        let _ = OH_ArkUI_AccessibilityElementInfoSetElementId(info, node.id);
        let _ = OH_ArkUI_AccessibilityElementInfoSetParentId(info, node.parent_id);
        let _ = OH_ArkUI_AccessibilityElementInfoSetComponentType(info, component_type.as_ptr());
        let _ = OH_ArkUI_AccessibilityElementInfoSetContents(info, contents.as_ptr());
        let _ = OH_ArkUI_AccessibilityElementInfoSetAccessibilityText(info, label.as_ptr());
        let _ = OH_ArkUI_AccessibilityElementInfoSetAccessibilityDescription(
            info,
            description.as_ptr(),
        );
        if !node.hint_text.is_empty() {
            let _ = OH_ArkUI_AccessibilityElementInfoSetHintText(info, hint.as_ptr());
            let _ = OH_ArkUI_AccessibilityElementInfoSetIsHint(
                info,
                node.contents.is_empty() && node.label.is_empty(),
            );
        }
        let _ = OH_ArkUI_AccessibilityElementInfoSetAccessibilityLevel(info, level.as_ptr());
        let _ = OH_ArkUI_AccessibilityElementInfoSetEnabled(info, node.enabled);
        let _ = OH_ArkUI_AccessibilityElementInfoSetVisible(info, node.visible);
        let _ = OH_ArkUI_AccessibilityElementInfoSetFocusable(info, node.focusable);
        let _ = OH_ArkUI_AccessibilityElementInfoSetFocused(info, node.focused);
        let _ = OH_ArkUI_AccessibilityElementInfoSetAccessibilityFocused(
            info,
            node.accessibility_focused,
        );
        let _ = OH_ArkUI_AccessibilityElementInfoSetCheckable(info, node.checkable);
        let _ = OH_ArkUI_AccessibilityElementInfoSetChecked(info, node.checked);
        let _ = OH_ArkUI_AccessibilityElementInfoSetSelected(info, node.selected);
        let _ = OH_ArkUI_AccessibilityElementInfoSetClickable(info, node.clickable);
        let _ = OH_ArkUI_AccessibilityElementInfoSetLongClickable(info, false);
        let _ = OH_ArkUI_AccessibilityElementInfoSetScrollable(info, node.scrollable);
        let _ = OH_ArkUI_AccessibilityElementInfoSetEditable(info, node.editable);
        let _ = OH_ArkUI_AccessibilityElementInfoSetIsPassword(info, node.password);
    }

    if !node.children.is_empty() {
        let mut children = node
            .children
            .iter()
            .map(|id| i64::from(*id))
            .collect::<Vec<_>>();
        // SAFETY: `children` is non-empty and writable for the call.
        let _ = unsafe {
            OH_ArkUI_AccessibilityElementInfoSetChildNodeIds(
                info,
                children.len() as i32,
                children.as_mut_ptr(),
            )
        };
    }

    if !node.is_root {
        let mut actions = Vec::new();
        if node.accessibility_focused {
            actions.push((
                ACTION_CLEAR_ACCESSIBILITY_FOCUS,
                c"clear accessibility focus".as_ptr(),
            ));
        } else {
            actions.push((
                ACTION_GAIN_ACCESSIBILITY_FOCUS,
                c"gain accessibility focus".as_ptr(),
            ));
        }
        if node.clickable {
            actions.push((ACTION_CLICK, c"click".as_ptr()));
        }
        for action in &node.actions {
            match action {
                ElementAction::Click => {}
                ElementAction::ScrollForward => {
                    actions.push((ACTION_SCROLL_FORWARD, c"scroll forward".as_ptr()));
                }
                ElementAction::ScrollBackward => {
                    actions.push((ACTION_SCROLL_BACKWARD, c"scroll backward".as_ptr()));
                }
                ElementAction::Copy => {
                    actions.push((ACTION_COPY, c"copy".as_ptr()));
                }
                ElementAction::Paste => {
                    actions.push((ACTION_PASTE, c"paste".as_ptr()));
                }
                ElementAction::Cut => {
                    actions.push((ACTION_CUT, c"cut".as_ptr()));
                }
                ElementAction::SelectText => {
                    actions.push((ACTION_SELECT_TEXT, c"select text".as_ptr()));
                }
                ElementAction::SetCursorPosition => {
                    actions.push((ACTION_SET_CURSOR_POSITION, c"set cursor position".as_ptr()));
                }
                ElementAction::SetText => {
                    actions.push((ACTION_SET_TEXT, c"set text".as_ptr()));
                }
            }
        }
        let mut operations = actions
            .into_iter()
            .map(|(action_type, description)| ArkUI_AccessibleAction {
                action_type,
                description,
            })
            .collect::<Vec<_>>();
        if !operations.is_empty() {
            // SAFETY: `operations` is non-empty and alive during the call.
            let _ = unsafe {
                OH_ArkUI_AccessibilityElementInfoSetOperationActions(
                    info,
                    operations.len() as i32,
                    operations.as_mut_ptr(),
                )
            };
        }
    }

    let mut rect = ArkUI_AccessibleRect {
        left_top_x: node.rect.0,
        left_top_y: node.rect.1,
        right_bottom_x: node.rect.2,
        right_bottom_y: node.rect.3,
    };
    // SAFETY: `rect` is a live struct for the call.
    let _ = unsafe { OH_ArkUI_AccessibilityElementInfoSetScreenRect(info, &mut rect) };

    if let Some((min, max, current)) = node.range {
        let mut range = ArkUI_AccessibleRangeInfo { min, max, current };
        // SAFETY: `range` is a live struct for the call.
        let _ = unsafe { OH_ArkUI_AccessibilityElementInfoSetRangeInfo(info, &mut range) };
    }
    if let Some((start, end)) = node.selected_text {
        // SAFETY: setters update the owned element info.
        let _ = unsafe { OH_ArkUI_AccessibilityElementInfoSetSelectedTextStart(info, start) };
        let _ = unsafe { OH_ArkUI_AccessibilityElementInfoSetSelectedTextEnd(info, end) };
    }
    if let Some(index) = node.item_index {
        // SAFETY: setter updates the owned element info.
        let _ = unsafe { OH_ArkUI_AccessibilityElementInfoSetCurrentItemIndex(info, index) };
    }
    if let Some(count) = node.item_count {
        // SAFETY: setter updates the owned element info.
        let _ = unsafe { OH_ArkUI_AccessibilityElementInfoSetItemCount(info, count) };
    }
}

unsafe fn append_element(list: *mut ArkUI_AccessibilityElementInfoList, node: &Element) -> bool {
    // SAFETY: `list` is supplied by the framework and non-null checked here.
    let info = unsafe { OH_ArkUI_AddAndGetAccessibilityElementInfo(list) };
    if info.is_null() {
        return false;
    }
    // SAFETY: `info` belongs to the caller's list.
    unsafe { fill_element(info, node) };
    true
}

struct LiveAnnouncer {
    tracker: Pin<Box<PropertyTracker>>,
    live: HashMap<i32, (u8, String)>,
}

thread_local! {
    static LIVE_ANNOUNCER: RefCell<Option<LiveAnnouncer>> = const { RefCell::new(None) };
}

fn watch_accessible_tree(item: &ItemRc) {
    let live = item.accessible_string_property(AccessibleStringProperty::LiveRegion);
    if live.as_deref().is_some_and(|value| value != "off") {
        let _ = item.accessible_string_property(AccessibleStringProperty::Label);
        let _ = item.accessible_string_property(AccessibleStringProperty::Value);
        let _ = item.accessible_string_property(AccessibleStringProperty::Description);
    }
    for child in accessible_descendents(item) {
        watch_accessible_tree(&child);
    }
}

fn collect_live_dependencies(window: &Window) {
    let window_inner = WindowInner::from_pub(window);
    window_inner.ensure_tree_instantiated();
    if let Some(component) = window_inner.try_component() {
        watch_accessible_tree(&ItemRc::new_root(component));
    }
    let popups = window_inner
        .active_popups()
        .iter()
        .map(|popup| popup.component.clone())
        .collect::<Vec<_>>();
    for component in popups {
        watch_accessible_tree(&ItemRc::new_root(component));
    }
}

fn live_text(node: &Element) -> Option<String> {
    if node.is_root || node.live_region == 0 {
        return None;
    }
    let text = if !node.label.is_empty() {
        node.label.as_str()
    } else if !node.contents.is_empty() {
        node.contents.as_str()
    } else {
        node.description.as_str()
    };
    (!text.trim().is_empty()).then(|| text.to_string())
}

fn snapshot_live_texts(snapshot: &Snapshot) -> HashMap<i32, (u8, String)> {
    snapshot
        .nodes
        .iter()
        .filter_map(|node| live_text(node).map(|text| (node.id, (node.live_region, text))))
        .collect()
}

/// Checks for changed accessible live regions on the Slint thread and sends
/// ArkUI announcement events for them. Called from the platform event loop.
pub(crate) fn poll_live_regions(window: &Window) {
    if provider().is_null() {
        return;
    }
    if WindowInner::from_pub(window).try_component().is_none() {
        return;
    }
    let mut announcements = Vec::new();
    LIVE_ANNOUNCER.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.is_none() {
            let tracker = Box::pin(PropertyTracker::default());
            tracker
                .as_ref()
                .evaluate(|| collect_live_dependencies(window));
            let snapshot = build_snapshot(window);
            *slot = Some(LiveAnnouncer {
                tracker,
                live: snapshot_live_texts(&snapshot),
            });
            return;
        }
        let announcer = slot.as_mut().unwrap();
        let dirty = announcer
            .tracker
            .as_ref()
            .evaluate_if_dirty(|| collect_live_dependencies(window))
            .is_some();
        if !dirty {
            return;
        }
        let snapshot = build_snapshot(window);
        let next = snapshot_live_texts(&snapshot);
        for (id, (liveness, text)) in &next {
            let changed = announcer
                .live
                .get(id)
                .is_none_or(|(old_live, old_text)| old_live != liveness || old_text != text);
            if changed && let Some(node) = snapshot.node(*id) {
                announcements.push((node.clone(), text.clone()));
            }
        }
        announcer.live = next;
    });
    for (node, text) in announcements {
        // SAFETY: plain snapshot data; provider is registered by now.
        unsafe { send_event_with_text(EVENT_ANNOUNCE_FOR_ACCESSIBILITY, Some(&node), Some(&text)) };
    }
}

fn search_node_ids(snapshot: &Snapshot, target_id: i32, mode: i32) -> Vec<i32> {
    let Some(target) = snapshot.node(target_id) else {
        return Vec::new();
    };
    let mut result = Vec::new();
    let mut seen = HashSet::new();
    let push = |id: i32, result: &mut Vec<i32>, seen: &mut HashSet<i32>| {
        if seen.insert(id) {
            result.push(id);
        }
    };
    push(target.id, &mut result, &mut seen);
    if mode & SEARCH_PREDECESSORS != 0 {
        let mut parent = target.parent_id;
        while let Some(node) = snapshot.node(parent) {
            push(node.id, &mut result, &mut seen);
            if node.is_root {
                break;
            }
            parent = node.parent_id;
        }
    }
    if mode & SEARCH_SIBLINGS != 0
        && let Some(parent) = snapshot.node(target.parent_id)
    {
        for child in &parent.children {
            push(*child, &mut result, &mut seen);
        }
    }
    if mode & SEARCH_CHILDREN != 0 {
        for child in &target.children {
            push(*child, &mut result, &mut seen);
        }
    }
    if mode & SEARCH_RECURSIVE_CHILDREN != 0 {
        let mut stack = target.children.iter().rev().copied().collect::<Vec<_>>();
        while let Some(id) = stack.pop() {
            push(id, &mut result, &mut seen);
            if let Some(node) = snapshot.node(id) {
                stack.extend(node.children.iter().rev().copied());
            }
        }
    }
    result
}

fn subtree_ids(snapshot: &Snapshot, root_id: i32) -> Vec<i32> {
    let mut result = Vec::new();
    let mut stack = vec![root_id];
    while let Some(id) = stack.pop() {
        if let Some(node) = snapshot.node(id) {
            result.push(id);
            stack.extend(node.children.iter().rev().copied());
        }
    }
    result
}

unsafe fn send_event_with_text(event_type: i32, node: Option<&Element>, announced: Option<&str>) {
    let provider = provider();
    if provider.is_null() {
        return;
    }
    // SAFETY: creating an owned event and element for the provider call.
    let event = unsafe { OH_ArkUI_CreateAccessibilityEventInfo() };
    if event.is_null() {
        return;
    }
    let mut element = ptr::null_mut();
    if let Some(node) = node {
        // SAFETY: creates an owned element info.
        element = unsafe { OH_ArkUI_CreateAccessibilityElementInfo() };
        if !element.is_null() {
            // SAFETY: `element` is valid and owned by this function.
            unsafe { fill_element(element, node) };
            // SAFETY: event and element are live during the call.
            let _ = unsafe { OH_ArkUI_AccessibilityEventSetElementInfo(event, element) };
        }
    }
    // SAFETY: `event` is a live event info object.
    let _ = unsafe { OH_ArkUI_AccessibilityEventSetEventType(event, event_type) };
    if let Some(text) = announced {
        let text = c_string(text);
        // SAFETY: event and text are live during the call; the API copies it.
        let _ = unsafe {
            OH_ArkUI_AccessibilityEventSetTextAnnouncedForAccessibility(event, text.as_ptr())
        };
    }
    extern "C" fn event_callback(code: i32) {
        if code != 0 && !EVENT_LOGGED.swap(true, Ordering::Relaxed) {
            crate::log::error(&format!("accessibility: send event failed: {code}"));
        }
    }
    // SAFETY: provider/event are live; the callback only logs.
    unsafe {
        OH_ArkUI_SendAccessibilityAsyncEvent(provider, event, Some(event_callback));
    }
    // SAFETY: the provider copies the event payload before returning; the
    // sample code in the NDK guide releases both objects here.
    unsafe {
        if !element.is_null() {
            OH_ArkUI_DestoryAccessibilityElementInfo(element);
        }
        OH_ArkUI_DestoryAccessibilityEventInfo(event);
    }
}

unsafe fn send_event(event_type: i32, node: Option<&Element>) {
    // SAFETY: same as `send_event_with_text`, without an announcement.
    unsafe { send_event_with_text(event_type, node, None) };
}

unsafe fn read_action_argument(
    arguments: *mut ArkUI_AccessibilityActionArguments,
    keys: &[&str],
) -> Option<String> {
    if arguments.is_null() {
        return None;
    }
    for key in keys {
        let c_key = CString::new(*key).ok()?;
        let mut value: *mut c_char = ptr::null_mut();
        // SAFETY: `arguments` came from the provider; `value` is writable.
        let rc = unsafe {
            OH_ArkUI_FindAccessibilityActionArgumentByKey(arguments, c_key.as_ptr(), &mut value)
        };
        if rc == RESULT_SUCCESSFUL && !value.is_null() {
            // SAFETY: the provider returns a NUL-terminated string valid for
            // the duration of this callback.
            let text = unsafe { CStr::from_ptr(value) }.to_string_lossy();
            return Some(text.into_owned());
        }
    }
    None
}

unsafe extern "C" fn find_accessibility_node_infos_by_id(
    element_id: i64,
    mode: i32,
    request_id: i32,
    element_list: *mut ArkUI_AccessibilityElementInfoList,
) -> i32 {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if element_list.is_null() {
            return RESULT_BAD_PARAMETER;
        }
        let Some(snapshot) = with_snapshot() else {
            return RESULT_FAILED;
        };
        let target_id = element_id_to_id(element_id);
        if snapshot.node(target_id).is_none() {
            return RESULT_BAD_PARAMETER;
        }
        let ids = search_node_ids(&snapshot, target_id, mode);
        for id in &ids {
            if let Some(node) = snapshot.node(*id)
                && !unsafe { append_element(element_list, node) }
            {
                return RESULT_FAILED;
            }
        }
        if QUERY_LOGGED.fetch_add(1, Ordering::Relaxed) < 6 {
            crate::log::info(&format!(
                "accessibility: findById id={target_id} mode={mode} request={request_id} results={}",
                ids.len()
            ));
        }
        RESULT_SUCCESSFUL
    })) {
        Ok(result) => result,
        Err(_) => RESULT_FAILED,
    }
}

unsafe extern "C" fn find_accessibility_node_infos_by_text(
    element_id: i64,
    text: *const c_char,
    request_id: i32,
    element_list: *mut ArkUI_AccessibilityElementInfoList,
) -> i32 {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if element_list.is_null() || text.is_null() {
            return RESULT_BAD_PARAMETER;
        }
        // SAFETY: `text` is a live C string from the provider.
        let needle = unsafe { CStr::from_ptr(text) }
            .to_string_lossy()
            .to_lowercase();
        let Some(snapshot) = with_snapshot() else {
            return RESULT_FAILED;
        };
        let target_id = element_id_to_id(element_id);
        if snapshot.node(target_id).is_none() {
            return RESULT_BAD_PARAMETER;
        }
        let ids = subtree_ids(&snapshot, target_id);
        let mut found = 0usize;
        for id in ids {
            let Some(node) = snapshot.node(id) else {
                continue;
            };
            let haystack =
                format!("{} {} {}", node.label, node.contents, node.description).to_lowercase();
            if !haystack.contains(&needle) {
                continue;
            }
            if !unsafe { append_element(element_list, node) } {
                return RESULT_FAILED;
            }
            found += 1;
        }
        if QUERY_LOGGED.fetch_add(1, Ordering::Relaxed) < 8 {
            crate::log::info(&format!(
                "accessibility: findByText id={target_id} request={request_id} results={found}"
            ));
        }
        RESULT_SUCCESSFUL
    })) {
        Ok(result) => result,
        Err(_) => RESULT_FAILED,
    }
}

unsafe extern "C" fn find_focused_accessibility_node(
    _element_id: i64,
    focus_type: i32,
    _request_id: i32,
    element_info: *mut ArkUI_AccessibilityElementInfo,
) -> i32 {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if element_info.is_null() {
            return RESULT_BAD_PARAMETER;
        }
        let Some(snapshot) = with_snapshot() else {
            return RESULT_FAILED;
        };
        let node = match focus_type {
            FOCUS_TYPE_INPUT => snapshot.nodes.iter().find(|node| node.focused),
            FOCUS_TYPE_ACCESSIBILITY => snapshot
                .nodes
                .iter()
                .find(|node| node.accessibility_focused),
            _ => return RESULT_BAD_PARAMETER,
        };
        let Some(node) = node else {
            return RESULT_FAILED;
        };
        // SAFETY: element_info is writable and supplied by the provider.
        unsafe { fill_element(element_info, node) };
        RESULT_SUCCESSFUL
    })) {
        Ok(result) => result,
        Err(_) => RESULT_FAILED,
    }
}

unsafe extern "C" fn find_next_focus_accessibility_node(
    element_id: i64,
    direction: i32,
    _request_id: i32,
    element_info: *mut ArkUI_AccessibilityElementInfo,
) -> i32 {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if element_info.is_null() {
            return RESULT_BAD_PARAMETER;
        }
        let Some(snapshot) = with_snapshot() else {
            return RESULT_FAILED;
        };
        let current_id = element_id_to_id(element_id);
        if snapshot.node(current_id).is_none() {
            return RESULT_BAD_PARAMETER;
        }
        let focusable = snapshot
            .nodes
            .iter()
            .filter(|node| !node.is_root)
            .map(|node| node.id)
            .collect::<Vec<_>>();
        if focusable.is_empty() {
            return RESULT_FAILED;
        }
        let current_index = focusable.iter().position(|id| *id == current_id);
        let forward = matches!(
            direction,
            DIRECTION_FORWARD | DIRECTION_RIGHT | DIRECTION_DOWN
        );
        let backward = matches!(
            direction,
            DIRECTION_BACKWARD | DIRECTION_LEFT | DIRECTION_UP
        );
        if !forward && !backward {
            return RESULT_BAD_PARAMETER;
        }
        let next = if forward {
            current_index.map_or_else(|| focusable.first(), |index| focusable.get(index + 1))
        } else {
            current_index.map_or_else(
                || focusable.last(),
                |index| index.checked_sub(1).and_then(|index| focusable.get(index)),
            )
        };
        let Some(next_id) = next.copied() else {
            return RESULT_FAILED;
        };
        let Some(node) = snapshot.node(next_id) else {
            return RESULT_FAILED;
        };
        // SAFETY: element_info is writable and supplied by the provider.
        unsafe { fill_element(element_info, node) };
        RESULT_SUCCESSFUL
    })) {
        Ok(result) => result,
        Err(_) => RESULT_FAILED,
    }
}

unsafe extern "C" fn execute_accessibility_action(
    element_id: i64,
    action: i32,
    action_arguments: *mut ArkUI_AccessibilityActionArguments,
    request_id: i32,
) -> i32 {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let request = match action {
            ACTION_CLICK => ActionRequest::Click,
            ACTION_GAIN_ACCESSIBILITY_FOCUS => ActionRequest::GainFocus,
            ACTION_CLEAR_ACCESSIBILITY_FOCUS => ActionRequest::ClearFocus,
            ACTION_SCROLL_FORWARD => ActionRequest::ScrollForward,
            ACTION_SCROLL_BACKWARD => ActionRequest::ScrollBackward,
            ACTION_COPY => ActionRequest::Copy,
            ACTION_PASTE => ActionRequest::Paste,
            ACTION_CUT => ActionRequest::Cut,
            ACTION_SET_TEXT => {
                // SAFETY: action_arguments is only read during this callback.
                let Some(text) = (unsafe {
                    read_action_argument(
                        action_arguments,
                        &["setText", "ACTION_ARGUMENT_SET_TEXT_CHARSEQUENCE", "text"],
                    )
                }) else {
                    return RESULT_BAD_PARAMETER;
                };
                ActionRequest::SetText(text)
            }
            ACTION_SELECT_TEXT => {
                // SAFETY: action_arguments is only read during this callback.
                let start = unsafe {
                    read_action_argument(
                        action_arguments,
                        &["selectTextBegin", "ACTION_ARGUMENT_SELECTION_START_INT"],
                    )
                }
                .and_then(|value| value.parse::<i32>().ok());
                // SAFETY: same arguments pointer.
                let end = unsafe {
                    read_action_argument(
                        action_arguments,
                        &[
                            "selectTextEnd",
                            "ACTION_ARGUMENT_SELECTION_END_INT",
                            "TextEnd",
                        ],
                    )
                }
                .and_then(|value| value.parse::<i32>().ok());
                match (start, end) {
                    (Some(start), Some(end)) => ActionRequest::SelectText { start, end },
                    _ => return RESULT_BAD_PARAMETER,
                }
            }
            ACTION_SET_CURSOR_POSITION => {
                // SAFETY: action_arguments is only read during this callback.
                let offset = unsafe {
                    read_action_argument(
                        action_arguments,
                        &[
                            "offset",
                            "selectTextBegin",
                            "ACTION_ARGUMENT_SELECTION_START_INT",
                        ],
                    )
                }
                .and_then(|value| value.parse::<i32>().ok());
                let Some(offset) = offset else {
                    return RESULT_BAD_PARAMETER;
                };
                ActionRequest::SetCursor(offset)
            }
            _ => return RESULT_FAILED,
        };
        let outcome = run_action(element_id, request);
        if ACTION_LOGGED.fetch_add(1, Ordering::Relaxed) < 8 {
            crate::log::info(&format!(
                "accessibility: action id={element_id} action={action} request={request_id} result={}",
                outcome.code
            ));
        }
        if let Some((event_type, node)) = outcome.event {
            // SAFETY: node data is plain owned data; provider is registered.
            unsafe { send_event(event_type, node.as_ref()) };
        }
        outcome.code
    })) {
        Ok(result) => result,
        Err(_) => RESULT_FAILED,
    }
}

unsafe extern "C" fn clear_focused_focus_accessibility_node() -> i32 {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let (sender, receiver) = mpsc::sync_channel(1);
        crate::xcomponent::send(BackendEvent::WindowTask(Box::new(move |window| {
            let previous = STATE.with(|cell| cell.borrow_mut().accessibility_focus.take());
            let element = previous.and_then(|id| {
                window
                    .map(build_snapshot)
                    .and_then(|snapshot| snapshot.node(id).cloned())
            });
            let _ = sender.send(element);
        })));
        if let Ok(element) = receiver.recv_timeout(WAIT_LIMIT) {
            // SAFETY: provider is registered; only an event is sent.
            unsafe { send_event(EVENT_ACCESSIBILITY_FOCUS_CLEARED, element.as_ref()) };
        }
        RESULT_SUCCESSFUL
    })) {
        Ok(result) => result,
        Err(_) => RESULT_FAILED,
    }
}

unsafe extern "C" fn get_accessibility_node_cursor_position(
    element_id: i64,
    _request_id: i32,
    index: *mut i32,
) -> i32 {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if index.is_null() {
            return RESULT_BAD_PARAMETER;
        }
        let Some(snapshot) = with_snapshot() else {
            return RESULT_FAILED;
        };
        let id = element_id_to_id(element_id);
        let Some(node) = snapshot.node(id) else {
            return RESULT_BAD_PARAMETER;
        };
        let Some(position) = node.cursor_position else {
            return RESULT_FAILED;
        };
        // SAFETY: `index` is writable and non-null.
        unsafe { *index = position };
        RESULT_SUCCESSFUL
    })) {
        Ok(result) => result,
        Err(_) => RESULT_FAILED,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_node(id: i32, parent_id: i32, children: Vec<i32>) -> Element {
        let mut node = Element::root(100, 100);
        node.id = id;
        node.parent_id = parent_id;
        node.children = children;
        node.is_root = id == ROOT_ID;
        node
    }

    #[test]
    fn utf16_offsets_round_trip_across_multibyte_text() {
        for text in ["plain ascii", "网络连接", "a😀b\né"] {
            for (byte, _) in text
                .char_indices()
                .chain(core::iter::once((text.len(), ' ')))
            {
                let utf16 = byte_to_utf16(text, byte as i32);
                assert_eq!(utf16_to_byte(text, utf16), byte, "text={text:?}");
            }
        }
    }

    #[test]
    fn search_modes_follow_arkui_tree_queries() {
        let snapshot = Snapshot::new(vec![
            test_node(0, ROOT_PARENT_ID, vec![1, 2]),
            test_node(1, 0, vec![3]),
            test_node(2, 0, vec![]),
            test_node(3, 1, vec![]),
        ]);
        assert_eq!(
            search_node_ids(&snapshot, 0, SEARCH_RECURSIVE_CHILDREN),
            vec![0, 1, 3, 2]
        );
        assert_eq!(search_node_ids(&snapshot, 1, 0), vec![1]);
        assert_eq!(
            search_node_ids(&snapshot, 3, SEARCH_PREDECESSORS),
            vec![3, 1, 0]
        );
        assert_eq!(search_node_ids(&snapshot, 1, SEARCH_SIBLINGS), vec![1, 2]);
        assert_eq!(search_node_ids(&snapshot, 1, SEARCH_CHILDREN), vec![1, 3]);
    }
}
