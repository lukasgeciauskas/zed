//! System notifications in the browser (Astryx patch R48): the Notification API, which asks the
//! person's permission once (`Notification.requestPermission`, which some browsers allow only
//! in a click's handler). A page's notifications have no action buttons (only a service worker's
//! do), so they show without them; a click on one focuses the page, closes it and reports a click
//! on its body.

use std::cell::RefCell;

use gpui::{
    ForegroundExecutor, NotificationPermission, SystemNotification, SystemNotificationResponse,
    Task,
};
use wasm_bindgen::{JsCast as _, JsValue, closure::Closure};

use crate::notification_map::{ShownNotifications, permission_from_answer};

struct Shown {
    notification: web_sys::Notification,
    _on_click: Closure<dyn FnMut(web_sys::Event)>,
    _on_close: Closure<dyn FnMut(web_sys::Event)>,
}

impl Shown {
    /// Closes the notification once its handlers are off, so the browser never calls the
    /// closures this drops.
    fn close(self) {
        self.notification.set_onclick(None);
        self.notification.set_onclose(None);
        self.notification.close();
    }
}

#[derive(Default)]
struct State {
    shown: ShownNotifications<Shown>,
    callback: Option<Box<dyn FnMut(SystemNotificationResponse)>>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
}

/// Whether the page has the Notification API (not in every browser, nor outside a secure
/// context).
fn supported() -> bool {
    web_sys::window().is_some_and(|window| {
        js_sys::Reflect::has(window.as_ref(), &JsValue::from_str("Notification")).unwrap_or(false)
    })
}

async fn ask() -> NotificationPermission {
    let Ok(promise) = web_sys::Notification::request_permission() else {
        return NotificationPermission::Denied;
    };
    wasm_bindgen_futures::JsFuture::from(promise)
        .await
        .ok()
        .and_then(|answer| answer.as_string())
        .map_or(NotificationPermission::Denied, |answer| {
            permission_from_answer(&answer)
        })
}

pub(crate) fn request_permission(executor: &ForegroundExecutor) -> Task<NotificationPermission> {
    if !supported() {
        return Task::ready(NotificationPermission::Unsupported);
    }
    match web_sys::Notification::permission() {
        web_sys::NotificationPermission::Granted => Task::ready(NotificationPermission::Granted),
        web_sys::NotificationPermission::Denied => Task::ready(NotificationPermission::Denied),
        // Asked now, inside the caller's event handler, where browsers allow the question.
        _ => executor.spawn(ask()),
    }
}

pub(crate) fn show(executor: &ForegroundExecutor, notification: SystemNotification) {
    if !supported() {
        log::info!("this browser has no notifications");
        return;
    }
    match web_sys::Notification::permission() {
        web_sys::NotificationPermission::Granted => post(executor, notification),
        web_sys::NotificationPermission::Denied => {
            log::info!("notifications are blocked for this page");
        }
        _ => {
            let executor = executor.clone();
            executor
                .clone()
                .spawn(async move {
                    if ask().await == NotificationPermission::Granted {
                        post(&executor, notification);
                    }
                })
                .detach();
        }
    }
}

fn post(executor: &ForegroundExecutor, notification: SystemNotification) {
    let options = web_sys::NotificationOptions::new();
    options.set_body(&notification.body);
    options.set_tag(&notification.tag);
    let handle = match web_sys::Notification::new_with_options(&notification.title, &options) {
        Ok(handle) => handle,
        Err(error) => {
            log::warn!("failed to show a notification: {error:?}");
            return;
        }
    };
    // The key comes from the registry; the handlers learn it through a cell set below.
    let key = std::rc::Rc::new(std::cell::Cell::new(None::<u64>));
    let on_click = {
        let executor = executor.clone();
        let key = key.clone();
        Closure::<dyn FnMut(web_sys::Event)>::new(move |event: web_sys::Event| {
            event.prevent_default();
            if let Some(window) = web_sys::window() {
                window.focus().ok();
            }
            let Some(key) = key.get() else {
                return;
            };
            // Handled after the event, never while its closure runs.
            executor.spawn(async move { respond(key) }).detach();
        })
    };
    let on_close = {
        let executor = executor.clone();
        let key = key.clone();
        Closure::<dyn FnMut(web_sys::Event)>::new(move |_event: web_sys::Event| {
            let Some(key) = key.get() else {
                return;
            };
            executor
                .spawn(async move {
                    if let Some(closed) =
                        STATE.with(|state| state.borrow_mut().shown.remove_key(key))
                    {
                        closed.close();
                    }
                })
                .detach();
        })
    };
    handle.set_onclick(Some(on_click.as_ref().unchecked_ref()));
    handle.set_onclose(Some(on_close.as_ref().unchecked_ref()));
    let shown = Shown {
        notification: handle,
        _on_click: on_click,
        _on_close: on_close,
    };
    let (new_key, replaced) =
        STATE.with(|state| state.borrow_mut().shown.insert(notification.tag, shown));
    key.set(Some(new_key));
    if let Some(replaced) = replaced {
        replaced.close();
    }
}

/// Reports a click on the notification with this key and closes it.
fn respond(key: u64) {
    let Some(tag) = STATE.with(|state| state.borrow().shown.tag(key)) else {
        return;
    };
    if let Some(shown) = STATE.with(|state| state.borrow_mut().shown.remove_key(key)) {
        shown.close();
    }
    // Taken out for the call: it may show or dismiss notifications, or replace itself.
    let callback = STATE.with(|state| state.borrow_mut().callback.take());
    if let Some(mut callback) = callback {
        callback(SystemNotificationResponse {
            tag,
            action_id: None,
        });
        STATE.with(|state| {
            state.borrow_mut().callback.get_or_insert(callback);
        });
    }
}

pub(crate) fn dismiss(tag: &str) {
    if let Some(shown) = STATE.with(|state| state.borrow_mut().shown.remove_tag(tag)) {
        shown.close();
    }
}

pub(crate) fn on_response(callback: Box<dyn FnMut(SystemNotificationResponse)>) {
    STATE.with(|state| state.borrow_mut().callback = Some(callback));
}
