//! The tray icon on macOS (Astryx patch R47): an `NSStatusItem` in the menu bar. Its button
//! reports clicks and double clicks; a right click or a Control-click opens its menu, which is
//! built from the description whenever it changes.

use std::{cell::RefCell, rc::Rc};

use anyhow::{Context as _, Result};
use futures::{StreamExt as _, channel::mpsc};
use gpui::{ForegroundExecutor, SharedString, Task, TrayEvent, TrayIcon, TrayMenuItem};
use objc2::{
    AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send,
    rc::Retained,
    runtime::{AnyObject, NSObject, NSObjectProtocol},
    sel,
};
use objc2_app_kit::{
    NSApplication, NSControlStateValueOn, NSEventMask, NSEventModifierFlags, NSEventType, NSImage,
    NSMenu, NSMenuItem, NSStatusBar, NSStatusItem, NSVariableStatusItemLength,
};
use objc2_foundation::{NSData, NSInteger, NSSize, NSString};

/// The menu bar's icons are 18 points high.
const ICON_HEIGHT: f64 = 18.0;

/// The platform's tray: the status item while an icon is shown, and the app's event callback.
pub(crate) struct MacTray {
    target: Option<Retained<TrayTarget>>,
    shown: Option<TrayIcon>,
    sender: mpsc::UnboundedSender<TrayEvent>,
    receiver: Option<mpsc::UnboundedReceiver<TrayEvent>>,
    callback: Rc<RefCell<Option<Box<dyn FnMut(TrayEvent)>>>>,
    _events: Option<Task<()>>,
}

impl MacTray {
    pub(crate) fn new() -> Self {
        let (sender, receiver) = mpsc::unbounded();
        Self {
            target: None,
            shown: None,
            sender,
            receiver: Some(receiver),
            callback: Rc::new(RefCell::new(None)),
            _events: None,
        }
    }

    /// Shows the icon, changes what changed, or with `None` removes it.
    pub(crate) fn set(&mut self, mtm: MainThreadMarker, icon: Option<&TrayIcon>) -> Result<()> {
        let Some(icon) = icon else {
            if let Some(target) = self.target.take() {
                target.remove();
            }
            self.shown = None;
            return Ok(());
        };
        let target = self
            .target
            .get_or_insert_with(|| TrayTarget::new(mtm, self.sender.clone()));
        target.show(icon, self.shown.as_ref())?;
        self.shown = Some(icon.clone());
        Ok(())
    }

    /// Clicks and menu choices reach `callback` on the main thread, from a task.
    pub(crate) fn on_event(
        &mut self,
        executor: &ForegroundExecutor,
        callback: Box<dyn FnMut(TrayEvent)>,
    ) {
        *self.callback.borrow_mut() = Some(callback);
        if let Some(mut receiver) = self.receiver.take() {
            let callback = self.callback.clone();
            self._events = Some(executor.spawn(async move {
                while let Some(event) = receiver.next().await {
                    // Taken out for the call: it may replace itself or change the icon.
                    let taken = callback.borrow_mut().take();
                    if let Some(mut taken) = taken {
                        taken(event);
                        callback.borrow_mut().get_or_insert(taken);
                    }
                }
            }));
        }
    }
}

pub(crate) struct TrayTargetIvars {
    sender: mpsc::UnboundedSender<TrayEvent>,
    item: RefCell<Option<Retained<NSStatusItem>>>,
    menu: RefCell<Option<Retained<NSMenu>>>,
    /// The id of each action item, by its menu item's tag.
    ids: RefCell<Vec<SharedString>>,
}

define_class!(
    // SAFETY: `NSObject` has no subclassing requirements and `TrayTarget` does not implement
    // `Drop`.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = TrayTargetIvars]
    pub(crate) struct TrayTarget;

    unsafe impl NSObjectProtocol for TrayTarget {}

    impl TrayTarget {
        /// The status item's button, sent on left and right mouse up.
        #[unsafe(method(statusItemClicked:))]
        fn status_item_clicked(&self, _sender: Option<&AnyObject>) {
            let event = NSApplication::sharedApplication(self.mtm()).currentEvent();
            let (kind, clicks, control) = event.map_or((NSEventType::LeftMouseUp, 1, false), |event| {
                (
                    event.r#type(),
                    event.clickCount(),
                    event.modifierFlags().contains(NSEventModifierFlags::Control),
                )
            });
            match status_click(kind, clicks, control) {
                StatusClick::Event(event) => {
                    self.ivars().sender.unbounded_send(event).ok();
                }
                StatusClick::Menu => self.open_menu(),
            }
        }

        #[unsafe(method(trayMenuItemChosen:))]
        fn menu_item_chosen(&self, item: &NSMenuItem) {
            let id = usize::try_from(item.tag())
                .ok()
                .and_then(|index| self.ivars().ids.borrow().get(index).cloned());
            if let Some(id) = id {
                self.ivars().sender.unbounded_send(TrayEvent::MenuItem(id)).ok();
            }
        }
    }
);

impl TrayTarget {
    fn new(mtm: MainThreadMarker, sender: mpsc::UnboundedSender<TrayEvent>) -> Retained<Self> {
        let this = mtm.alloc::<Self>().set_ivars(TrayTargetIvars {
            sender,
            item: RefCell::new(None),
            menu: RefCell::new(None),
            ids: RefCell::new(Vec::new()),
        });
        // SAFETY: `NSObject`'s `init` is its designated initializer.
        unsafe { msg_send![super(this), init] }
    }

    fn status_item(&self) -> Retained<NSStatusItem> {
        let mtm = self.mtm();
        let mut item = self.ivars().item.borrow_mut();
        item.get_or_insert_with(|| {
            let item =
                NSStatusBar::systemStatusBar().statusItemWithLength(NSVariableStatusItemLength);
            if let Some(button) = item.button(mtm) {
                // SAFETY: the target outlives the item, which it removes before it goes; the
                // action takes one object argument.
                unsafe {
                    button.setTarget(Some(AsRef::<AnyObject>::as_ref(self)));
                    button.setAction(Some(sel!(statusItemClicked:)));
                }
                button.sendActionOn(NSEventMask::LeftMouseUp | NSEventMask::RightMouseUp);
            }
            item
        })
        .clone()
    }

    fn show(&self, icon: &TrayIcon, previous: Option<&TrayIcon>) -> Result<()> {
        let mtm = self.mtm();
        let item = self.status_item();
        let button = item.button(mtm).context("the status item has no button")?;
        if previous.is_none_or(|previous| previous.image != icon.image) {
            let png = icon.image.to_png()?;
            let image = NSImage::initWithData(NSImage::alloc(), &NSData::with_bytes(&png))
                .context("AppKit couldn't read the tray icon")?;
            let aspect = f64::from(icon.image.width()) / f64::from(icon.image.height());
            image.setSize(NSSize::new(ICON_HEIGHT * aspect, ICON_HEIGHT));
            button.setImage(Some(&image));
        }
        if previous.is_none_or(|previous| previous.tooltip != icon.tooltip) {
            let tooltip = (!icon.tooltip.is_empty()).then(|| NSString::from_str(&icon.tooltip));
            button.setToolTip(tooltip.as_deref());
        }
        if previous.is_none_or(|previous| previous.menu != icon.menu) {
            let mut ids = Vec::new();
            let menu = (!icon.menu.is_empty()).then(|| self.build_menu(&icon.menu, &mut ids));
            *self.ivars().menu.borrow_mut() = menu;
            *self.ivars().ids.borrow_mut() = ids;
        }
        Ok(())
    }

    /// Opens the menu under the status item: attached for the button's click, as AppKit draws a
    /// status item's own menu, and detached again so that later clicks reach the button.
    fn open_menu(&self) {
        let item = self.ivars().item.borrow().clone();
        let menu = self.ivars().menu.borrow().clone();
        let (Some(item), Some(menu)) = (item, menu) else {
            return;
        };
        item.setMenu(Some(&menu));
        if let Some(button) = item.button(self.mtm()) {
            // SAFETY: `performClick:` takes any sender, or none.
            unsafe { button.performClick(None) };
        }
        item.setMenu(None);
    }

    fn remove(&self) {
        if let Some(item) = self.ivars().item.borrow_mut().take() {
            NSStatusBar::systemStatusBar().removeStatusItem(&item);
        }
        self.ivars().menu.borrow_mut().take();
    }

    /// A menu for `items`, each action item tagged with its place in `ids`, in the order of a
    /// depth-first walk.
    fn build_menu(&self, items: &[TrayMenuItem], ids: &mut Vec<SharedString>) -> Retained<NSMenu> {
        let mtm = self.mtm();
        let menu = NSMenu::new(mtm);
        // Items keep the enabled state they are given instead of asking their target.
        menu.setAutoenablesItems(false);
        for item in items {
            match item {
                TrayMenuItem::Action {
                    id,
                    label,
                    enabled,
                    checked,
                } => {
                    // SAFETY: the action takes the menu item, and the target outlives the menu.
                    let menu_item = unsafe {
                        let menu_item = NSMenuItem::initWithTitle_action_keyEquivalent(
                            NSMenuItem::alloc(mtm),
                            &NSString::from_str(label),
                            Some(sel!(trayMenuItemChosen:)),
                            &NSString::from_str(""),
                        );
                        menu_item.setTarget(Some(AsRef::<AnyObject>::as_ref(self)));
                        menu_item
                    };
                    menu_item.setTag(ids.len() as NSInteger);
                    ids.push(id.clone());
                    menu_item.setEnabled(*enabled);
                    if *checked == Some(true) {
                        menu_item.setState(NSControlStateValueOn);
                    }
                    menu.addItem(&menu_item);
                }
                TrayMenuItem::Separator => menu.addItem(&NSMenuItem::separatorItem(mtm)),
                TrayMenuItem::Submenu {
                    label,
                    enabled,
                    items,
                } => {
                    let menu_item = NSMenuItem::new(mtm);
                    menu_item.setTitle(&NSString::from_str(label));
                    let submenu = self.build_menu(items, ids);
                    submenu.setTitle(&NSString::from_str(label));
                    menu_item.setSubmenu(Some(&submenu));
                    menu_item.setEnabled(*enabled);
                    menu.addItem(&menu_item);
                }
            }
        }
        menu
    }
}

#[derive(Debug, PartialEq)]
enum StatusClick {
    Event(TrayEvent),
    Menu,
}

/// What a click on the status item means: a right click or a Control-click opens the menu, as
/// in any macOS context; a left click is a click, and its second click a double click.
fn status_click(kind: NSEventType, clicks: NSInteger, control: bool) -> StatusClick {
    if kind == NSEventType::RightMouseUp || control {
        StatusClick::Menu
    } else if clicks == 2 {
        StatusClick::Event(TrayEvent::DoubleClick)
    } else {
        StatusClick::Event(TrayEvent::Click)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Astryx patch R47: a left click, its second click, a right click and a Control-click.
    #[test]
    fn status_item_clicks_mean_what_they_mean_on_macos() {
        assert_eq!(
            status_click(NSEventType::LeftMouseUp, 1, false),
            StatusClick::Event(TrayEvent::Click)
        );
        assert_eq!(
            status_click(NSEventType::LeftMouseUp, 2, false),
            StatusClick::Event(TrayEvent::DoubleClick)
        );
        assert_eq!(
            status_click(NSEventType::LeftMouseUp, 3, false),
            StatusClick::Event(TrayEvent::Click)
        );
        assert_eq!(
            status_click(NSEventType::RightMouseUp, 1, false),
            StatusClick::Menu
        );
        assert_eq!(
            status_click(NSEventType::LeftMouseUp, 1, true),
            StatusClick::Menu
        );
    }

    // The menu holds the described items, tagged in a depth-first order, with their states. Runs
    // on the main thread only (AppKit's menus are main-thread objects).
    #[test]
    fn the_menu_holds_the_items_described() {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let (sender, _receiver) = mpsc::unbounded();
        let target = TrayTarget::new(mtm, sender);
        let mut ids = Vec::new();
        let menu = target.build_menu(
            &[
                TrayMenuItem::action("open", "Open LAM ASM"),
                TrayMenuItem::action("alerts", "Alerts").checked(true),
                TrayMenuItem::separator(),
                TrayMenuItem::submenu(
                    "Accounts",
                    [TrayMenuItem::action("demo", "Demo").enabled(false)],
                ),
            ],
            &mut ids,
        );
        assert_eq!(ids, ["open", "alerts", "demo"].map(SharedString::from));
        assert_eq!(menu.numberOfItems(), 4);
        let alerts = menu.itemAtIndex(1).unwrap();
        assert_eq!(alerts.tag(), 1);
        assert_eq!(alerts.state(), NSControlStateValueOn);
        assert!(menu.itemAtIndex(2).unwrap().isSeparatorItem());
        let demo = menu
            .itemAtIndex(3)
            .unwrap()
            .submenu()
            .unwrap()
            .itemAtIndex(0)
            .unwrap();
        assert_eq!(demo.tag(), 2);
        assert!(!demo.isEnabled());
    }
}
