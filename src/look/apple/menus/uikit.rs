//! A menu of UIKit's.
//!
//! UIKit shows a menu for a finger, a pointer or a button, and lets a program
//! press a button since iOS 17.4. So a clear button stands in the place of what
//! the app draws while its menu is open, and is pressed once the event that
//! asks for the menu is over. UIKit decides where the menu goes around it.
//!
//! UIKit says that the menu opens before the press is over, and that it closes
//! right after it told an entry that it was chosen.

use super::content::{self, Does, Item, Page};
use crate::{MenuPlace, MenuRequest};
use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{NSObject, ProtocolObject};
use objc2::{
    AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, Message, define_class, msg_send,
};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::{NSArray, NSString};
use objc2_ui_kit::{
    UIAction, UIBezierPath, UIButton, UIColor, UIContextMenuConfiguration,
    UIContextMenuConfigurationElementOrder, UIContextMenuInteraction,
    UIContextMenuInteractionAnimating, UIControl, UIGraphicsImageRenderer,
    UIGraphicsImageRendererContext, UIImage, UIImageRenderingMode, UIMenu, UIMenuElement,
    UIMenuElementAttributes, UIMenuElementState, UIMenuOptions, UIResponder, UIView,
};
use slint::Color;
use std::cell::Cell;
use std::ptr::NonNull;

/// An entry's dot, with the room UIKit gives an image.
const DOT: f64 = 12.0;

struct Ivars {
    number: i32,
    opened: Cell<bool>,
}

define_class!(
    /// The button whose menu it is. The app draws what people see and press.
    #[unsafe(super(UIButton, UIControl, UIView, UIResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "FlectarMailLookMenuButton"]
    #[ivars = Ivars]
    struct MenuButton;

    impl MenuButton {
        #[unsafe(method(contextMenuInteraction:willDisplayMenuForConfiguration:animator:))]
        fn will_display(
            &self,
            interaction: &UIContextMenuInteraction,
            configuration: &UIContextMenuConfiguration,
            animator: Option<&ProtocolObject<dyn UIContextMenuInteractionAnimating>>,
        ) {
            // SAFETY: UIControl has this method, and wants to be told.
            let () = unsafe {
                msg_send![
                    super(self),
                    contextMenuInteraction: interaction,
                    willDisplayMenuForConfiguration: configuration,
                    animator: animator
                ]
            };
            self.ivars().opened.set(true);
        }

        /// The menu closes, whatever for.
        #[unsafe(method(contextMenuInteraction:willEndForConfiguration:animator:))]
        fn will_end(
            &self,
            interaction: &UIContextMenuInteraction,
            configuration: &UIContextMenuConfiguration,
            animator: Option<&ProtocolObject<dyn UIContextMenuInteractionAnimating>>,
        ) {
            // SAFETY: UIControl has this method, and wants to be told.
            let () = unsafe {
                msg_send![
                    super(self),
                    contextMenuInteraction: interaction,
                    willEndForConfiguration: configuration,
                    animator: animator
                ]
            };
            crate::platform::system_menu_closes();
            let number = self.ivars().number;
            super::super::once_over(move || super::closed(number, None));
            // The menu shrinks back into its button, which a quick tap would
            // press again.
            self.setUserInteractionEnabled(false);
            let button = self.retain();
            let gone = RcBlock::new(move || button.removeFromSuperview());
            match animator {
                Some(animator) => animator.addCompletion(&gone),
                None => gone.call(()),
            }
        }
    }
);

impl MenuButton {
    fn new(number: i32, frame: CGRect, main_thread: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(main_thread).set_ivars(Ivars {
            number,
            opened: Cell::new(false),
        });
        // SAFETY: the signature of UIView's designated initializer.
        unsafe { msg_send![super(this), initWithFrame: frame] }
    }
}

pub(super) fn available() -> bool {
    objc2::available!(ios = 17.4)
}

#[derive(Clone)]
pub(super) struct Menu {
    button: Retained<MenuButton>,
    view: Retained<UIView>,
}

impl Menu {
    pub(super) fn new(
        window: &slint::Window,
        request: &MenuRequest,
        page: &Page,
        number: i32,
    ) -> Option<Self> {
        let main_thread = MainThreadMarker::new()?;
        let view = crate::platform::ui_view(window)?;
        view.window()?;
        // Slint's pixels are UIKit's points, unless a scale of its own is set.
        let scale = f64::from(window.scale_factor()) / view.contentScaleFactor();
        let points = |length: f32| f64::from(length) * scale;
        let size = if request.place == MenuPlace::At {
            CGSize::new(1.0, 1.0)
        } else {
            CGSize::new(points(request.width), points(request.height))
        };
        let place = CGPoint::new(points(request.x), points(request.y));
        let button = MenuButton::new(number, CGRect::new(place, size), main_thread);
        button.setShowsMenuAsPrimaryAction(true);
        // A list stays in its order where a menu that opens upwards would turn
        // round, and opens where its chosen title is, as SwiftUI's picker does.
        let list = request.place == MenuPlace::Over;
        if list {
            button.setPreferredMenuElementOrder(UIContextMenuConfigurationElementOrder::Fixed);
        }
        // Two groups have a chosen one each.
        let options = if list && page.len() == 1 {
            UIMenuOptions::SingleSelection
        } else {
            UIMenuOptions::empty()
        };
        button.setMenu(Some(
            &UIMenu::menuWithTitle_image_identifier_options_children(
                &NSString::from_str(&request.header),
                None,
                None,
                options,
                &children(page, number, main_thread),
                main_thread,
            ),
        ));
        Some(Self { button, view })
    }

    /// Open the menu, which stays open while the app goes on.
    pub(super) fn open(&self, number: i32) {
        self.view.addSubview(&self.button);
        self.button.performPrimaryAction();
        // UIKit can have a reason not to, and nothing would ever close it then.
        if !self.button.ivars().opened.get() {
            self.button.removeFromSuperview();
            super::closed(number, None);
        }
    }

    pub(super) fn close(&self) {
        match self.button.contextMenuInteraction() {
            Some(open) => open.dismissMenu(),
            None => self.button.removeFromSuperview(),
        }
    }
}

/// The entries of a page, with a line between two groups.
fn children(
    page: &Page,
    number: i32,
    main_thread: MainThreadMarker,
) -> Retained<NSArray<UIMenuElement>> {
    let entries = |group: &Vec<Item>| {
        let entries = group.iter().map(|item| native(item, number, main_thread));
        NSArray::from_retained_slice(&entries.collect::<Vec<_>>())
    };
    if let [group] = page.as_slice() {
        return entries(group);
    }
    let groups = page.iter().map(|group| {
        let group = UIMenu::menuWithTitle_image_identifier_options_children(
            &NSString::new(),
            None,
            None,
            UIMenuOptions::DisplayInline,
            &entries(group),
            main_thread,
        );
        Retained::into_super(group)
    });
    NSArray::from_retained_slice(&groups.collect::<Vec<_>>())
}

fn native(item: &Item, number: i32, main_thread: MainThreadMarker) -> Retained<UIMenuElement> {
    let entry = &item.entry;
    let title = NSString::from_str(&content::title(entry));
    let image = if content::has_dot(entry) {
        Some(dot(entry.dot))
    } else {
        super::super::symbol_name(&entry.icon)
            .and_then(|name| UIImage::systemImageNamed(&NSString::from_str(name)))
    };
    let native = match &item.does {
        Does::Open(page) if !entry.disabled => {
            let menu = UIMenu::menuWithTitle_image_identifier_options_children(
                &title,
                image.as_deref(),
                None,
                UIMenuOptions::empty(),
                &children(page, number, main_thread),
                main_thread,
            );
            Retained::into_super(menu)
        }
        does => {
            let choice = match does {
                Does::Choose(choice) => Some(*choice),
                Does::Open(_) => None,
            };
            let chosen = RcBlock::new(move |_: NonNull<UIAction>| super::closed(number, choice));
            // SAFETY: the block is a valid one, which UIKit copies.
            let action = unsafe {
                UIAction::actionWithTitle_image_identifier_handler(
                    &title,
                    image.as_deref(),
                    None,
                    RcBlock::as_ptr(&chosen),
                    main_thread,
                )
            };
            let mut attributes = UIMenuElementAttributes::empty();
            attributes.set(UIMenuElementAttributes::Disabled, entry.disabled);
            attributes.set(UIMenuElementAttributes::Destructive, entry.destructive);
            action.setAttributes(attributes);
            if entry.checkable && entry.checked {
                action.setState(UIMenuElementState::On);
            }
            Retained::into_super(action)
        }
    };
    if !entry.detail.is_empty() {
        native.setSubtitle(Some(&NSString::from_str(&entry.detail)));
    }
    native
}

/// A dot of that color where an entry has its image.
fn dot(color: Color) -> Retained<UIImage> {
    let size = CGSize::new(DOT, DOT);
    let draw = RcBlock::new(move |_: NonNull<UIGraphicsImageRendererContext>| {
        let part = |value: u8| f64::from(value) / 255.0;
        UIColor::colorWithRed_green_blue_alpha(
            part(color.red()),
            part(color.green()),
            part(color.blue()),
            part(color.alpha()),
        )
        .setFill();
        UIBezierPath::bezierPathWithOvalInRect(CGRect::new(CGPoint::ZERO, size)).fill();
    });
    let renderer = UIGraphicsImageRenderer::initWithSize(UIGraphicsImageRenderer::alloc(), size);
    // SAFETY: the block is a valid one, which UIKit calls before it returns.
    let image = unsafe { renderer.imageWithActions(RcBlock::as_ptr(&draw)) };
    // UIKit would give it the color of the text.
    image.imageWithRenderingMode(UIImageRenderingMode::AlwaysOriginal)
}
