//! The browser's notifications without the DOM (Astryx patch R48), tested natively: what the
//! Notification API's permission strings mean, and which notification each tag shows.

use gpui::{NotificationPermission, SharedString};

/// The answer of `Notification.permission` or `Notification.requestPermission()`: `"default"`
/// (the question dismissed, or never asked) is no permission yet.
pub(crate) fn permission_from_answer(answer: &str) -> NotificationPermission {
    match answer {
        "granted" => NotificationPermission::Granted,
        _ => NotificationPermission::Denied,
    }
}

/// The notifications the page shows, one a tag: a notification with a tag already shown replaces
/// it (as the browser does with the `tag` option). Each gets a key, so a late `close` event of
/// a replaced one leaves its successor alone.
pub(crate) struct ShownNotifications<H> {
    entries: Vec<(SharedString, u64, H)>,
    next_key: u64,
}

impl<H> Default for ShownNotifications<H> {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            next_key: 0,
        }
    }
}

impl<H> ShownNotifications<H> {
    /// Records a notification; returns its key and the one it replaced.
    pub(crate) fn insert(&mut self, tag: SharedString, handle: H) -> (u64, Option<H>) {
        let replaced = self.remove_tag(&tag);
        let key = self.next_key;
        self.next_key += 1;
        self.entries.push((tag, key, handle));
        (key, replaced)
    }

    /// Forgets the tag's notification, for a dismissal.
    pub(crate) fn remove_tag(&mut self, tag: &str) -> Option<H> {
        let index = self
            .entries
            .iter()
            .position(|(entry_tag, _, _)| entry_tag.as_ref() == tag)?;
        Some(self.entries.remove(index).2)
    }

    /// Forgets the notification with this key, if it is still shown.
    pub(crate) fn remove_key(&mut self, key: u64) -> Option<H> {
        let index = self
            .entries
            .iter()
            .position(|(_, entry_key, _)| *entry_key == key)?;
        Some(self.entries.remove(index).2)
    }

    /// The tag of the notification with this key, if it is still shown.
    pub(crate) fn tag(&self, key: u64) -> Option<SharedString> {
        self.entries
            .iter()
            .find(|(_, entry_key, _)| *entry_key == key)
            .map(|(tag, _, _)| tag.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_granted_is_permission() {
        assert_eq!(
            permission_from_answer("granted"),
            NotificationPermission::Granted
        );
        assert_eq!(
            permission_from_answer("denied"),
            NotificationPermission::Denied
        );
        assert_eq!(
            permission_from_answer("default"),
            NotificationPermission::Denied
        );
    }

    #[test]
    fn a_tag_shows_one_notification() {
        let mut shown = ShownNotifications::default();
        let (first, replaced) = shown.insert("alert".into(), "first");
        assert_eq!(replaced, None);
        let (second, replaced) = shown.insert("alert".into(), "second");
        assert_eq!(replaced, Some("first"));
        assert_eq!(
            shown.remove_key(first),
            None,
            "a replaced notification's close is late"
        );
        assert_eq!(shown.tag(second).as_deref(), Some("alert"));
        let (_, _) = shown.insert("other".into(), "third");
        assert_eq!(shown.remove_tag("alert"), Some("second"));
        assert_eq!(shown.tag(second), None);
        assert_eq!(shown.remove_tag("alert"), None);
    }
}
