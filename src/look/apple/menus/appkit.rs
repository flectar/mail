//! A menu of AppKit's.
//!
//! AppKit runs a loop of its own while a menu is open. winit hands on nothing
//! that happens inside one of its own events until that event is over, so a
//! menu that opened there would hold up the window's drawing. A menu opens
//! from the run loop instead, once the event that asked for it is over, and in
//! the loop's default mode alone: one that opens inside another menu's loop
//! doesn't show. Firefox does the same
//! (widget/cocoa/MOZMenuOpeningCoordinator.mm).
//!
//! A menu at a point opens as a right click's does. One of a button or a
//! field opens from a pop-up button's cell, on a view in the place of what the
//! app draws, as in Firefox and Chromium. The call that NSMenu itself has for
//! that gives menus a wrong width (<https://crbug.com/401443090>).

use super::content::{self, Does, Item, Page};
use crate::{MenuPlace, MenuRequest};
use block2::RcBlock;
use i_slint_core::mirroring::is_right_to_left;
use objc2::rc::Retained;
use objc2::runtime::{Bool, NSObject, NSObjectProtocol};
use objc2::{AnyThread, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSApplication, NSBezelStyle, NSBezierPath, NSColor, NSControlStateValueOn, NSEvent,
    NSEventModifierFlags, NSEventType, NSFont, NSImage, NSMenu, NSMenuItem, NSMenuItemBadge,
    NSPopUpButtonCell, NSUserInterfaceLayoutDirection, NSView,
};
use objc2_foundation::{
    NSInteger, NSPoint, NSProcessInfo, NSRect, NSRectEdge, NSSize, NSString, ns_string,
};
use slint::Color;
use std::cell::{Cell, OnceCell};

/// The size of the text in AppKit's menus.
const TEXT_SIZE: f64 = 13.0;
/// How high AppKit's own pop-up button is.
const BUTTON_HEIGHT: f64 = 24.0;
/// The longest title or header in letters. A menu is as wide as its longest.
const LONGEST: usize = 64;

thread_local! {
    /// The tag of the item that was chosen.
    static CHOSEN: Cell<Option<NSInteger>> = const { Cell::new(None) };
    static TARGET: OnceCell<Retained<Target>> = const { OnceCell::new() };
}

define_class!(
    /// What the items tell that they were chosen.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "FlectarMailLookMenuTarget"]
    struct Target;

    impl Target {
        #[unsafe(method(choose:))]
        fn choose(&self, item: &NSMenuItem) {
            CHOSEN.set(Some(item.tag()));
        }
    }

    unsafe impl NSObjectProtocol for Target {}
);

/// Items don't keep their target, so there is one for all of them.
fn target(main_thread: MainThreadMarker) -> Retained<Target> {
    TARGET.with(|target| {
        target
            // SAFETY: `init` is NSObject's designated initializer.
            .get_or_init(|| unsafe { msg_send![Target::alloc(main_thread), init] })
            .clone()
    })
}

pub(super) fn available() -> bool {
    true
}

/// Where a menu opens, in points of its view.
#[derive(Clone, Copy)]
struct Place {
    kind: MenuPlace,
    frame: NSRect,
    align_end: bool,
}

#[derive(Clone)]
pub(super) struct Menu {
    menu: Retained<NSMenu>,
    view: Retained<NSView>,
    place: Place,
    /// The event that asked for it.
    press: Option<Retained<NSEvent>>,
}

impl Menu {
    pub(super) fn new(
        window: &slint::Window,
        request: &MenuRequest,
        page: &Page,
        _number: i32,
    ) -> Option<Self> {
        let main_thread = MainThreadMarker::new()?;
        let view = crate::window_chrome::view(window)?;
        // Slint's pixels are AppKit's, unless a scale of its own is set.
        let scale = f64::from(window.scale_factor()) / view.window()?.backingScaleFactor();
        let points = |length: f32| f64::from(length) * scale;
        let place = Place {
            kind: request.place,
            frame: NSRect::new(
                NSPoint::new(points(request.x), points(request.y)),
                NSSize::new(points(request.width), points(request.height)),
            ),
            align_end: request.align_end,
        };
        let menu = menu(page, main_thread);
        if !request.header.is_empty() {
            let header = NSMenuItem::sectionHeaderWithTitle(ns_string!(""), main_thread);
            name(&header, &request.header);
            menu.insertItem_atIndex(&header, 0);
        }
        menu.setTitle(&NSString::from_str(&request.label));
        Some(Self {
            menu,
            view,
            place,
            press: NSApplication::sharedApplication(main_thread).currentEvent(),
        })
    }

    /// Open the menu, and come back when it is closed.
    pub(super) fn open(&self, number: i32) {
        CHOSEN.set(None);
        if let Some(main_thread) = MainThreadMarker::new() {
            if let Some(press) = &self.press {
                release(press, &self.view);
            }
            show(&self.menu, self.place, &self.view, main_thread);
        }
        super::closed(
            number,
            CHOSEN.take().and_then(|tag| usize::try_from(tag).ok()),
        );
    }

    pub(super) fn close(&self) {
        self.menu.cancelTracking();
    }
}

/// Let the window hear the release of the button whose press opens a menu. The
/// menu's own loop gets the real one.
fn release(press: &NSEvent, view: &NSView) {
    let kind = match press.r#type() {
        NSEventType::LeftMouseDown => NSEventType::LeftMouseUp,
        NSEventType::RightMouseDown => NSEventType::RightMouseUp,
        _ => return,
    };
    let release = mouse_event(
        kind,
        press.locationInWindow(),
        press.modifierFlags(),
        press.windowNumber(),
    );
    match release {
        Some(release) if kind == NSEventType::LeftMouseUp => view.mouseUp(&release),
        Some(release) => view.rightMouseUp(&release),
        None => {}
    }
}

/// An event of the mouse that is happening now.
fn mouse_event(
    kind: NSEventType,
    location: NSPoint,
    modifiers: NSEventModifierFlags,
    window: NSInteger,
) -> Option<Retained<NSEvent>> {
    NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
        kind,
        location,
        modifiers,
        NSProcessInfo::processInfo().systemUptime(),
        window,
        None,
        0,
        1,
        0.0,
    )
}

/// Open the menu in its place, and come back when it is closed.
fn show(menu: &NSMenu, place: Place, view: &NSView, main_thread: MainThreadMarker) {
    let mut frame = place.frame;
    if place.kind == MenuPlace::At {
        at_point(menu, view, frame.origin);
        return;
    }
    let over = place.kind == MenuPlace::Over;
    let cell = NSPopUpButtonCell::initTextCell_pullsDown(
        NSPopUpButtonCell::alloc(main_thread),
        ns_string!(""),
        !over,
    );
    cell.setAutoenablesItems(false);
    cell.setAltersStateOfSelectedItem(false);
    cell.setUserInterfaceLayoutDirection(direction());
    cell.setFont(Some(&NSFont::menuFontOfSize(TEXT_SIZE)));
    if over {
        // The chosen title lies right on the field's, where the look has it as
        // the cell does. In a field higher than the cell's own button it would
        // lie above it.
        frame.origin.y += (frame.size.height - BUTTON_HEIGHT) / 2.0;
        frame.size.height = BUTTON_HEIGHT;
        menu.setMinimumWidth(frame.size.width);
        cell.setMenu(Some(menu));
        cell.selectItemAtIndex(chosen(menu));
    } else {
        // With this one a menu opens right under its button.
        cell.setBezelStyle(NSBezelStyle::SmallSquare);
        let right_to_left = is_right_to_left();
        if place.align_end || right_to_left {
            let width = menu.size().width;
            if place.align_end != right_to_left {
                frame.origin.x += frame.size.width - width;
            }
            frame.size.width = width;
        }
        // The first item of such a menu is its button's title, and never
        // shows.
        let title = NSMenuItem::new(main_thread);
        title.setEnabled(false);
        menu.insertItem_atIndex(&title, 0);
        cell.setMenu(Some(menu));
        if place.kind == MenuPlace::Above {
            cell.setPreferredEdge(NSRectEdge::MaxY);
        }
    }
    let button = NSView::initWithFrame(NSView::alloc(main_thread), frame);
    view.addSubview(&button);
    cell.attachPopUpWithFrame_inView(button.bounds(), &button);
    cell.performClickWithFrame_inView(button.bounds(), &button);
    button.removeFromSuperview();
}

/// The place of the title that a field shows, the last one with a mark, or -1.
fn chosen(menu: &NSMenu) -> NSInteger {
    let marked = |at: &NSInteger| {
        let item = menu.itemAtIndex(*at);
        item.is_some_and(|item| item.state() == NSControlStateValueOn)
    };
    (0..menu.numberOfItems()).rev().find(marked).unwrap_or(-1)
}

/// Open the menu as a right click's at that point, which keeps it on the
/// screen as AppKit does.
fn at_point(menu: &NSMenu, view: &NSView, point: NSPoint) {
    let Some(window) = view.window() else {
        return;
    };
    let click = mouse_event(
        NSEventType::RightMouseDown,
        view.convertPoint_toView(point, None),
        NSEventModifierFlags::empty(),
        window.windowNumber(),
    );
    if let Some(click) = click {
        NSMenu::popUpContextMenu_withEvent_forView(menu, &click, view);
    }
}

/// The app's own direction. AppKit goes by the Mac's language otherwise.
fn direction() -> NSUserInterfaceLayoutDirection {
    if is_right_to_left() {
        NSUserInterfaceLayoutDirection::RightToLeft
    } else {
        NSUserInterfaceLayoutDirection::LeftToRight
    }
}

/// The menu of a page, with a line between two groups.
fn menu(page: &Page, main_thread: MainThreadMarker) -> Retained<NSMenu> {
    let menu = NSMenu::new(main_thread);
    menu.setUserInterfaceLayoutDirection(direction());
    menu.setAutoenablesItems(false);
    // Services and Writing Tools are for what AppKit itself shows.
    menu.setAllowsContextMenuPlugIns(false);
    if menu.respondsToSelector(sel!(setAutomaticallyInsertsWritingToolsItems:)) {
        menu.setAutomaticallyInsertsWritingToolsItems(false);
    }
    for (number, group) in page.iter().enumerate() {
        if number > 0 {
            menu.addItem(&NSMenuItem::separatorItem(main_thread));
        }
        for item in group {
            menu.addItem(&native(item, main_thread));
        }
    }
    menu
}

fn native(item: &Item, main_thread: MainThreadMarker) -> Retained<NSMenuItem> {
    let entry = &item.entry;
    let native = NSMenuItem::new(main_thread);
    name(&native, &content::title(entry));
    native.setEnabled(!entry.disabled);
    if entry.checkable && entry.checked {
        native.setState(NSControlStateValueOn);
    }
    if content::has_dot(entry) {
        native.setImage(Some(&dot(entry.dot)));
    }
    if !entry.detail.is_empty() {
        let detail = NSString::from_str(&entry.detail);
        native.setBadge(Some(&NSMenuItemBadge::initWithString(
            NSMenuItemBadge::alloc(),
            &detail,
        )));
    }
    match &item.does {
        // SAFETY: `target` has that method, and stays as long as the app.
        Does::Choose(choice) => unsafe {
            native.setTarget(Some(&target(main_thread)));
            native.setAction(Some(sel!(choose:)));
            native.setTag(*choice as NSInteger);
        },
        Does::Open(page) => native.setSubmenu(Some(&menu(page, main_thread))),
    }
    native
}

/// A dot of that color where an item has its image.
fn dot(color: Color) -> Retained<NSImage> {
    let draw = RcBlock::new(move |area: NSRect| {
        let part = |value: u8| f64::from(value) / 255.0;
        NSColor::colorWithSRGBRed_green_blue_alpha(
            part(color.red()),
            part(color.green()),
            part(color.blue()),
            part(color.alpha()),
        )
        .setFill();
        let shape = NSRect::new(
            NSPoint::new(area.origin.x + 1.0, area.origin.y + 1.0),
            NSSize::new(area.size.width - 2.0, area.size.height - 2.0),
        );
        NSBezierPath::bezierPathWithOvalInRect(shape).fill();
        Bool::YES
    });
    NSImage::imageWithSize_flipped_drawingHandler(NSSize::new(12.0, 12.0), false, &draw)
}

/// Give an item its title, on one line. A long one leaves out its middle, and
/// is there in full while the pointer rests on it.
fn name(item: &NSMenuItem, title: &str) {
    let letters: Vec<char> = title
        .chars()
        .map(|letter| if letter.is_control() { ' ' } else { letter })
        .collect();
    let shown: String = if letters.len() <= LONGEST {
        letters.iter().collect()
    } else {
        item.setToolTip(Some(&NSString::from_str(title)));
        let start = &letters[..LONGEST * 2 / 3];
        let end = &letters[letters.len() - LONGEST / 3..];
        start.iter().chain(&['…']).chain(end).collect()
    };
    item.setTitle(&NSString::from_str(&shown));
}
