//! System notifications over the XDG notifications D-Bus interface, via
//! `notify-rust`.

use gpui_util::collections::FxHashMap;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use futures::StreamExt as _;
use futures::channel::mpsc;
use gpui::{
    BackgroundExecutor, ForegroundExecutor, NotificationPermission, SharedString,
    SystemNotification, SystemNotificationResponse, Task,
};
use parking_lot::Mutex;

/// The XDG action key invoked when the user activates the notification body
/// rather than a specific action button.
const DEFAULT_ACTION: &str = "default";

type ResponseCallback = Rc<RefCell<Option<Box<dyn FnMut(SystemNotificationResponse)>>>>;

pub(crate) struct SystemNotificationState {
    response_sender: mpsc::UnboundedSender<SystemNotificationResponse>,
    response_receiver: Option<mpsc::UnboundedReceiver<SystemNotificationResponse>>,
    callback: ResponseCallback,
    _response_task: Option<Task<()>>,
    /// The server's id of each tag's notification while it is shown (Astryx patch R48): a
    /// notification with the same tag replaces it, and dismissing closes it.
    ids: NotificationIds,
}

/// The server's notification ids by tag.
#[derive(Clone, Default)]
struct NotificationIds(Arc<Mutex<FxHashMap<SharedString, u32>>>);

impl NotificationIds {
    fn get(&self, tag: &str) -> Option<u32> {
        self.0.lock().get(tag).copied()
    }

    fn record(&self, tag: SharedString, id: u32) {
        self.0.lock().insert(tag, id);
    }

    /// Forgets a closed notification, unless a newer one took its tag.
    fn closed(&self, tag: &str, id: u32) {
        let mut ids = self.0.lock();
        if ids.get(tag) == Some(&id) {
            ids.remove(tag);
        }
    }

    fn take(&self, tag: &str) -> Option<u32> {
        self.0.lock().remove(tag)
    }
}

impl SystemNotificationState {
    pub(crate) fn new() -> Self {
        let (response_sender, response_receiver) = mpsc::unbounded();
        Self {
            response_sender,
            response_receiver: Some(response_receiver),
            callback: Rc::new(RefCell::new(None)),
            _response_task: None,
            ids: NotificationIds::default(),
        }
    }

    pub(crate) fn show(&self, app_name: Option<&str>, notification: SystemNotification) {
        let mut builder = notify_rust::Notification::new();
        if let Some(app_name) = app_name {
            builder.appname(app_name);
        }
        builder
            .summary(&notification.title)
            .body(&notification.body)
            .action(DEFAULT_ACTION, DEFAULT_ACTION);
        // The server replaces the notification it showed for this tag.
        if let Some(id) = self.ids.get(&notification.tag) {
            builder.id(id);
        }
        let mut action_ids = FxHashMap::default();
        for (index, action) in notification.actions.iter().enumerate() {
            let transport_id = format!("gpui-action-{index}");
            builder.action(&transport_id, &action.label);
            action_ids.insert(transport_id, action.id.clone());
        }
        let built = builder.finalize();

        let sender = self.response_sender.clone();
        let tag = notification.tag.clone();
        let ids = self.ids.clone();
        // `show` connects to the session bus and `wait_for_action` blocks
        // until the notification closes, so both run off the UI thread.
        let spawn_result = std::thread::Builder::new()
            .name("system-notification".to_string())
            .spawn(move || match built.show() {
                Ok(handle) => {
                    let id = handle.id();
                    ids.record(tag.clone(), id);
                    handle.wait_for_action(|action| {
                    let action_id = match action {
                        // Sent by `notify-rust` when the notification closes
                        // without being activated.
                        "__closed" => return,
                        transport_id => {
                            let Some(action_id) = response_action_id(transport_id, &action_ids)
                            else {
                                log::warn!(
                                    "system notification returned unknown action {transport_id:?}"
                                );
                                return;
                            };
                            action_id
                        }
                    };
                    sender
                        .unbounded_send(SystemNotificationResponse {
                            tag: tag.clone(),
                            action_id,
                        })
                        .ok();
                    });
                    ids.closed(&tag, id);
                }
                Err(error) => log::warn!("failed to show system notification: {error}"),
            });
        if let Err(error) = spawn_result {
            log::warn!("failed to spawn system notification thread: {error}");
        }
    }

    /// Closes the tag's notification through the server's `CloseNotification` (Astryx patch
    /// R48); one already closed is left alone.
    pub(crate) fn dismiss(&self, executor: &BackgroundExecutor, tag: &str) -> Task<()> {
        let Some(id) = self.ids.take(tag) else {
            return Task::ready(());
        };
        executor.spawn(async move {
            if let Err(error) = close_notification(id).await {
                log::warn!("failed to dismiss system notification: {error}");
            }
        })
    }

    pub(crate) fn on_response(
        &mut self,
        executor: &ForegroundExecutor,
        callback: Box<dyn FnMut(SystemNotificationResponse)>,
    ) {
        *self.callback.borrow_mut() = Some(callback);

        // Responses arrive from per-notification threads; this task hands
        // them to the registered callback on the main thread.
        if let Some(mut receiver) = self.response_receiver.take() {
            let callback = self.callback.clone();
            self._response_task = Some(executor.spawn(async move {
                while let Some(response) = receiver.next().await {
                    // Take the callback out for the call: it may re-enter the
                    // platform or replace itself.
                    let taken = callback.borrow_mut().take();
                    if let Some(mut taken) = taken {
                        taken(response);
                        callback.borrow_mut().get_or_insert(taken);
                    }
                }
            }));
        }
    }
}

async fn close_notification(id: u32) -> zbus::Result<()> {
    let connection = zbus::Connection::session().await?;
    connection
        .call_method(
            Some("org.freedesktop.Notifications"),
            "/org/freedesktop/Notifications",
            Some("org.freedesktop.Notifications"),
            "CloseNotification",
            &(id,),
        )
        .await
        .map(drop)
}

/// Whether a notification server runs on the session bus (Astryx patch R48); the XDG protocol
/// asks no permission.
pub(crate) fn permission(executor: &BackgroundExecutor) -> Task<NotificationPermission> {
    executor.spawn(async {
        match notify_rust::get_server_information() {
            Ok(_) => NotificationPermission::Granted,
            Err(error) => {
                log::info!("no notification server: {error}");
                NotificationPermission::Unsupported
            }
        }
    })
}

fn response_action_id(
    transport_id: &str,
    action_ids: &FxHashMap<String, SharedString>,
) -> Option<Option<SharedString>> {
    if transport_id == DEFAULT_ACTION {
        Some(None)
    } else {
        action_ids.get(transport_id).cloned().map(Some)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Astryx patch R48: a tag's notification id is kept while it shows, for a replacement or a
    // dismissal; an older notification's closing doesn't forget a newer one's id.
    #[test]
    fn notification_ids_follow_their_tags() {
        let ids = NotificationIds::default();
        ids.record("alert".into(), 7);
        assert_eq!(ids.get("alert"), Some(7));
        ids.record("alert".into(), 8);
        ids.closed("alert", 7);
        assert_eq!(ids.get("alert"), Some(8), "the replacement keeps its id");
        assert_eq!(ids.take("alert"), Some(8));
        assert_eq!(ids.take("alert"), None, "dismissed once");
        ids.record("other".into(), 9);
        ids.closed("other", 9);
        assert_eq!(ids.get("other"), None);
    }

    #[test]
    fn caller_action_ids_do_not_collide_with_transport_action_ids() {
        let action_ids = FxHashMap::from_iter([
            ("gpui-action-0".to_string(), SharedString::from("default")),
            ("gpui-action-1".to_string(), SharedString::from("__closed")),
        ]);

        assert_eq!(response_action_id(DEFAULT_ACTION, &action_ids), Some(None));
        assert_eq!(
            response_action_id("gpui-action-0", &action_ids),
            Some(Some("default".into()))
        );
        assert_eq!(
            response_action_id("gpui-action-1", &action_ids),
            Some(Some("__closed".into()))
        );
        assert_eq!(response_action_id("unknown", &action_ids), None);
    }
}
