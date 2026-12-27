//! Where the keyboard goes in a message: from the subject to the text with Tab
//! (#1807), and through the toolbar, which is one stop with arrow keys inside.
use i_slint_core::accessibility::AccessibleStringProperty;
use i_slint_core::item_tree::{ItemRc, ParentItemTraversalMode};
use i_slint_core::items::AccessibleRole;
use i_slint_core::window::WindowInner;
use slint::platform::{
    Key, Platform, PointerEventButton, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, LogicalPosition, Rgb8Pixel, SharedString};
use std::{cell::RefCell, ops::ControlFlow, rc::Rc};

#[path = "../src/form_focus.rs"]
mod form_focus;
#[path = "../src/input_method.rs"]
#[allow(dead_code)]
mod input_method;

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    import { BoundComposer, ComposerUi } from "../ui/components/composer-ui.slint";
    export { FindInText } from "../ui/components/composer-find.slint";
    export { MotionSettings } from "../ui/design-system.slint";
    export { FormFocus } from "../ui/form-focus.slint";
    export { ComposerUi }

    export component Message inherits Window {
        in property <bool> compact;
        preferred-width: 820px;
        preferred-height: 700px;

        BoundComposer {
            width: parent.width;
            height: parent.height;
            compact: root.compact;
            windowed: true;
        }
    }
}

struct Headless(Rc<MinimalSoftwareWindow>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

struct Writing {
    ui: Message,
    window: Rc<MinimalSoftwareWindow>,
}

impl Writing {
    /// A message with a recipient, whose text has the cursor.
    fn new(mode: &str) -> Self {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
        let ui = Message::new().unwrap();
        form_focus::connect(&ui);
        ui.global::<MotionSettings>().set_enabled(false);
        ui.window().set_size(slint::PhysicalSize::new(1000, 700));
        ui.show().unwrap();
        let composer = ui.global::<ComposerUi>();
        composer.set_mode(mode.into());
        composer.set_to("Ann <ann@example.com>".into());
        composer.set_openings(1);
        composer.set_open(true);
        let writing = Self { ui, window };
        writing.settle();
        writing
    }

    fn settle(&self) {
        for _ in 0..3 {
            slint::platform::update_timers_and_animations();
            self.window.request_redraw();
            let size = self.window.size();
            self.window.draw_if_needed(|renderer| {
                let width = size.width as usize;
                let mut pixels = vec![Rgb8Pixel::default(); width * size.height as usize];
                renderer.render(&mut pixels, width);
            });
        }
    }

    fn key(&self, key: impl Into<SharedString>) {
        let text = key.into();
        let window = self.ui.window();
        window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        window.dispatch_event(WindowEvent::KeyReleased { text });
        self.settle();
    }

    /// What screen readers call the control with the focus. The part of a
    /// button that has it says nothing itself.
    fn focused(&self) -> String {
        let inner = WindowInner::from_pub(self.ui.window());
        let mut item = inner.focus_item.borrow().upgrade();
        while let Some(current) = item {
            if current.accessible_role() != AccessibleRole::None {
                return label(&current);
            }
            item = current.parent_item(ParentItemTraversalMode::StopAtPopups);
        }
        String::new()
    }

    /// The last of the controls that show with this name, in a menu first.
    fn find(&self, name: &str) -> ItemRc {
        let inner = WindowInner::from_pub(self.ui.window());
        let mut roots: Vec<_> = inner
            .active_popups()
            .iter()
            .map(|popup| popup.component.clone())
            .collect();
        roots.push(inner.component());
        for root in roots {
            let last = RefCell::new(None);
            let _ = ItemRc::new_root(root).visit_descendants(|item| -> ControlFlow<()> {
                if item.is_visible() && label(item) == name {
                    last.replace(Some(item.clone()));
                }
                ControlFlow::Continue(())
            });
            if let Some(item) = last.into_inner() {
                return item;
            }
        }
        panic!("nothing is called {name:?}");
    }

    fn click(&self, name: &str) {
        let item = self.find(name);
        let place = item.map_to_window(item.geometry().center());
        let position = LogicalPosition::new(place.x, place.y);
        let button = PointerEventButton::Left;
        for event in [
            WindowEvent::PointerMoved { position },
            WindowEvent::PointerPressed { position, button },
            WindowEvent::PointerReleased { position, button },
        ] {
            self.ui.window().dispatch_event(event);
        }
        self.settle();
    }
}

fn label(item: &ItemRc) -> String {
    item.accessible_string_property(AccessibleStringProperty::Label)
        .unwrap_or_default()
        .into()
}

const TEXT: &str = "Write your message…";

#[test]
fn tab_goes_from_the_subject_to_the_text() {
    for (mode, field, plain, compact) in [
        ("new", "Subject", false, false),
        ("new", "Subject", true, false),
        ("new", "Subject", false, true),
        ("signature", "Name", false, false),
    ] {
        // A window for each, as a thread has one platform.
        std::thread::spawn(move || {
            let writing = Writing::new(mode);
            writing.ui.set_compact(compact);
            let composer = writing.ui.global::<ComposerUi>();
            composer.set_plain_text(plain);
            writing.settle();
            let at = format!("{mode}, plain text {plain}, phone {compact}");
            writing.click(field);
            assert_eq!(writing.focused(), field, "{at}");
            writing.key(Key::Tab);
            assert_eq!(writing.focused(), TEXT, "{at}");
            writing.key("H");
            assert_eq!(composer.get_body(), "H", "{at}");
            // Back past the toolbar.
            writing.key(Key::Backtab);
            assert_ne!(writing.focused(), field, "{at} leaves the toolbar out");
            writing.key(Key::Backtab);
            assert_eq!(writing.focused(), field, "{at}");
        })
        .join()
        .unwrap();
    }
}

#[test]
fn the_toolbar_is_one_stop_with_arrow_keys_inside() {
    let writing = Writing::new("new");
    assert_eq!(writing.focused(), TEXT);
    writing.key(Key::Backtab);
    assert_eq!(writing.focused(), "Font");
    // Tab leaves it from any tool, both ways.
    for steps in [0, 5] {
        for _ in 0..steps {
            writing.key(Key::RightArrow);
        }
        writing.key(Key::Tab);
        assert_eq!(writing.focused(), TEXT, "after {steps}");
        writing.key(Key::Backtab);
    }
    // Round to the right and back, over every tool.
    let mut tools = vec![writing.focused()];
    loop {
        writing.key(Key::RightArrow);
        let tool = writing.focused();
        if tool == "Font" {
            break;
        }
        assert!(
            !tools.contains(&tool) && tool != TEXT,
            "{tool} after {tools:?}"
        );
        tools.push(tool);
    }
    assert!(tools.len() > 15, "{tools:?}");
    assert!(tools.last().unwrap().starts_with("Redo"), "{tools:?}");
    for tool in tools.iter().rev() {
        writing.key(Key::LeftArrow);
        assert_eq!(writing.focused(), *tool);
    }
    writing.key(Key::Backtab);
    assert_eq!(writing.focused(), "Subject");
    assert_eq!(writing.ui.global::<ComposerUi>().get_body(), "");
}

/// The bar that finds words stands between the toolbar and the text.
#[test]
fn the_find_bar_is_not_passed_over() {
    let writing = Writing::new("new");
    writing.ui.global::<FindInText>().set_open(true);
    writing.settle();
    writing.click("Subject");
    writing.key(Key::Tab);
    assert_eq!(writing.focused(), TEXT);
    let mut back = Vec::new();
    while back.last().is_none_or(|name| name != "Font") {
        assert!(back.len() < 20, "{back:?}");
        writing.key(Key::Backtab);
        back.push(writing.focused());
    }
    assert!(back.len() > 1, "the bar is on the way back");
    writing.key(Key::Tab);
    assert_eq!(writing.focused(), back[back.len() - 2]);
}
