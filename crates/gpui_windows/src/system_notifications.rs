//! System notifications as Windows toast notifications.
//!
//! Toast calls are cross-process COM calls, and COM dispatches window
//! messages while the UI thread waits on them. They therefore run on a
//! foreground task of their own rather than inline: made from inside an app
//! update, they would run GPUI's window procedure while the app is borrowed,
//! and those messages' handling would fail.
//!
//! Astryx patch R48: each toast carries its tag in its `launch` and action arguments, so a click
//! names the notification it answers wherever it arrives from: the toast's `Activated` event
//! while the app runs, or, for an app registered with [`register_notification_activation`], the
//! COM activator Windows calls (and starts the app for) when a toast is clicked in the
//! notification center or after the app quit.

use gpui_util::collections::FxHashMap;
use std::cell::{Cell, RefCell};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash as _, Hasher as _};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use anyhow::{Context as _, Result};
use futures::StreamExt as _;
use futures::channel::{mpsc, oneshot};
use gpui::{
    ForegroundExecutor, NotificationPermission, SharedString, SystemNotification,
    SystemNotificationResponse, Task,
};
use gpui_util::ResultExt as _;
use windows::Data::Xml::Dom::XmlDocument;
use windows::Foundation::TypedEventHandler;
use windows::UI::Notifications::{
    NotificationSetting, ToastActivatedEventArgs, ToastNotification, ToastNotificationManager,
    ToastNotifier,
};
use windows::Win32::Foundation::CLASS_E_NOAGGREGATION;
use windows::Win32::System::Com::{
    CLSCTX_LOCAL_SERVER, CoRegisterClassObject, CoRevokeClassObject, IClassFactory,
    IClassFactory_Impl, REGCLS_MULTIPLEUSE,
};
use windows::Win32::UI::Notifications::{
    INotificationActivationCallback, INotificationActivationCallback_Impl,
    NOTIFICATION_USER_INPUT_DATA,
};
use windows::core::{BOOL, GUID, IInspectable, IUnknown, Interface as _, PCWSTR, Ref, h};

/// The argument Windows starts an app with when a notification click activates it while it isn't
/// running (with COM's own `-Embedding`), for an app registered with
/// [`register_notification_activation`] (Astryx patch R48).
pub const NOTIFICATION_ACTIVATED_ARGUMENT: &str = "--gpui-notification-activated";

/// The namespace of the CLSIDs of notification activators: an app's is the UUID (version 5) of its
/// identifier in this namespace, so the registration and the running app agree on it.
const ACTIVATOR_NAMESPACE: uuid::Uuid =
    uuid::Uuid::from_u128(0x6f1c_4a1e_9b0d_4c33_a5e2_7d1f_0b8e_52a7);

type ResponseCallback = Rc<RefCell<Option<Box<dyn FnMut(SystemNotificationResponse)>>>>;

pub(crate) struct SystemNotificationState {
    toast_commands: mpsc::UnboundedSender<ToastCommand>,
    _toast_task: Task<()>,
    response_receiver: Option<mpsc::UnboundedReceiver<SystemNotificationResponse>>,
    callback: ResponseCallback,
    _response_task: Option<Task<()>>,
    /// The cookie of the COM activator's class object while it is registered (Astryx patch R48);
    /// clicks then come through it instead of the toasts' `Activated` events.
    activator_cookie: Option<u32>,
    /// Where the activator sends the clicks it hears (Astryx patch R48).
    response_sender: mpsc::UnboundedSender<SystemNotificationResponse>,
    /// Whether the activator is registered, shared with the toasts' task, which then leaves
    /// the clicks to it (Astryx patch R48).
    activator_registered: Rc<Cell<bool>>,
}

enum ToastCommand {
    Show {
        has_package_identity: bool,
        app_identity: Option<(String, String)>,
        notification: SystemNotification,
    },
    Dismiss {
        tag: SharedString,
        dismissed: oneshot::Sender<()>,
    },
}

struct Toasts {
    notifier: Option<ToastNotifier>,
    active_toasts: FxHashMap<SharedString, ToastNotification>,
    response_sender: mpsc::UnboundedSender<SystemNotificationResponse>,
    activator_registered: Rc<Cell<bool>>,
}

impl SystemNotificationState {
    pub(crate) fn new(executor: &ForegroundExecutor) -> Self {
        let (response_sender, response_receiver) = mpsc::unbounded();
        let (toast_commands, commands) = mpsc::unbounded();
        let activator_registered = Rc::new(Cell::new(false));
        let toasts = Toasts {
            notifier: None,
            active_toasts: FxHashMap::default(),
            response_sender: response_sender.clone(),
            activator_registered: activator_registered.clone(),
        };
        Self {
            toast_commands,
            _toast_task: executor.spawn(toasts.run(commands)),
            response_receiver: Some(response_receiver),
            callback: Rc::new(RefCell::new(None)),
            _response_task: None,
            activator_cookie: None,
            response_sender,
            activator_registered,
        }
    }

    /// Registers the app's COM activator with COM when the app's identity is registered to use
    /// it ([`register_notification_activation`]), so Windows hands it the clicks on this app's
    /// toasts, including the one that started the app (Astryx patch R48).
    pub(crate) fn register_activator(&mut self, app_identifier: &str) {
        if self.activator_cookie.is_some()
            || !activation_is_registered(&windows_registry::CURRENT_USER, app_identifier)
        {
            return;
        }
        let factory: IClassFactory = NotificationActivatorFactory {
            sender: self.response_sender.clone(),
        }
        .into();
        let clsid = notification_activator_clsid(app_identifier);
        match unsafe {
            CoRegisterClassObject(&clsid, &factory, CLSCTX_LOCAL_SERVER, REGCLS_MULTIPLEUSE)
        } {
            Ok(cookie) => {
                self.activator_cookie = Some(cookie);
                self.activator_registered.set(true);
            }
            Err(error) => log::warn!("failed to register the notification activator: {error}"),
        }
    }

    /// Whether toasts are on for the app (Astryx patch R48).
    pub(crate) fn permission(
        &mut self,
        has_package_identity: bool,
        app_identity: Option<(&str, &str)>,
    ) -> NotificationPermission {
        toast_permission(has_package_identity, app_identity)
    }

    pub(crate) fn show(
        &self,
        has_package_identity: bool,
        app_identity: Option<(String, String)>,
        notification: SystemNotification,
    ) {
        self.toast_commands
            .unbounded_send(ToastCommand::Show {
                has_package_identity,
                app_identity,
                notification,
            })
            .log_err();
    }

    pub(crate) fn dismiss(&self, executor: &ForegroundExecutor, tag: &str) -> Task<()> {
        let (dismissed_sender, dismissed) = oneshot::channel();
        self.toast_commands
            .unbounded_send(ToastCommand::Dismiss {
                tag: SharedString::from(tag.to_owned()),
                dismissed: dismissed_sender,
            })
            .log_err();
        executor.spawn(async move {
            dismissed.await.ok();
        })
    }

    pub(crate) fn on_response(
        &mut self,
        executor: &ForegroundExecutor,
        callback: Box<dyn FnMut(SystemNotificationResponse)>,
    ) {
        *self.callback.borrow_mut() = Some(callback);

        if let Some(mut receiver) = self.response_receiver.take() {
            let callback = self.callback.clone();
            self._response_task = Some(executor.spawn(async move {
                while let Some(response) = receiver.next().await {
                    // Take the callback out for the call: it may re-enter the
                    // platform (e.g. to dismiss the notification it was told
                    // about) or replace itself.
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

impl Toasts {
    async fn run(mut self, mut commands: mpsc::UnboundedReceiver<ToastCommand>) {
        while let Some(command) = commands.next().await {
            match command {
                ToastCommand::Show {
                    has_package_identity,
                    app_identity,
                    notification,
                } => {
                    let app_identity = app_identity
                        .as_ref()
                        .map(|(identifier, name)| (identifier.as_str(), name.as_str()));
                    self.show(has_package_identity, app_identity, notification)
                        .log_err();
                }
                ToastCommand::Dismiss { tag, dismissed } => {
                    self.dismiss(&tag);
                    dismissed.send(()).ok();
                }
            }
        }
    }

    fn show(
        &mut self,
        has_package_identity: bool,
        app_identity: Option<(&str, &str)>,
        notification: SystemNotification,
    ) -> windows::core::Result<()> {
        let Some(notifier) = self.notifier(has_package_identity, app_identity)? else {
            return Ok(());
        };

        let document = toast_document(&notification)?;
        let toast = ToastNotification::CreateToastNotification(&document)?;
        // Windows caps toast tags at 64 characters (post-Creators Update),
        // so hash the arbitrary GPUI tag down to a fixed-width value.
        let tag = {
            let mut hasher = DefaultHasher::new();
            notification.tag.hash(&mut hasher);
            format!("{:016x}", hasher.finish())
        };
        toast.SetTag(&tag.into())?;

        // With a COM activator registered, Windows reports every click through it; the event
        // would report popup clicks a second time.
        if !self.activator_registered.get() {
            let sender = self.response_sender.clone();
            let response_tag = notification.tag.clone();
            toast.Activated(&TypedEventHandler::<ToastNotification, IInspectable>::new(
                move |_sender, arguments| {
                    let arguments = arguments
                        .as_ref()
                        .and_then(|arguments| arguments.cast::<ToastActivatedEventArgs>().ok())
                        .and_then(|arguments| arguments.Arguments().ok())
                        .map(|arguments| arguments.to_string())
                        .unwrap_or_default();
                    let action_id = parse_activation_arguments(&arguments)
                        .and_then(|response| response.action_id);
                    sender
                        .unbounded_send(SystemNotificationResponse {
                            tag: response_tag.clone(),
                            action_id,
                        })
                        .ok();
                    Ok(())
                },
            ))?;
        }

        if let Some(previous) = self.active_toasts.remove(&notification.tag) {
            notifier.Hide(&previous)?;
        }
        notifier.Show(&toast)?;
        self.active_toasts.insert(notification.tag, toast);
        Ok(())
    }

    fn dismiss(&mut self, tag: &str) {
        let Some(toast) = self.active_toasts.remove(tag) else {
            return;
        };
        let Some(notifier) = &self.notifier else {
            return;
        };
        if let Err(error) = notifier.Hide(&toast) {
            log::warn!("failed to dismiss system notification: {error}");
        }
    }

    fn notifier(
        &mut self,
        has_package_identity: bool,
        app_identity: Option<(&str, &str)>,
    ) -> windows::core::Result<Option<ToastNotifier>> {
        if let Some(notifier) = &self.notifier {
            return Ok(Some(notifier.clone()));
        }
        let notifier = create_toast_notifier(has_package_identity, app_identity)?;
        self.notifier = notifier.clone();
        Ok(notifier)
    }
}

/// A toast notifier for the app: its package's, or one for its registered AppUserModelID.
fn create_toast_notifier(
    has_package_identity: bool,
    app_identity: Option<(&str, &str)>,
) -> windows::core::Result<Option<ToastNotifier>> {
    {
        let notifier = if has_package_identity {
            ToastNotificationManager::CreateToastNotifier()?
        } else {
            let Some((app_identifier, app_name)) = app_identity else {
                log::warn!(
                    "cannot show a system notification without an app identity; \
                     call `App::set_app_identity` during startup"
                );
                return Ok(None);
            };
            register_app_user_model_id(app_identifier, app_name);
            ToastNotificationManager::CreateToastNotifierWithId(&app_identifier.into())?
        };
        Ok(Some(notifier))
    }
}

/// Whether toasts are on for the app: its notifier's setting, or before its first toast the
/// notification settings' switches (Astryx patch R48).
fn toast_permission(
    has_package_identity: bool,
    app_identity: Option<(&str, &str)>,
) -> NotificationPermission {
    match create_toast_notifier(has_package_identity, app_identity) {
        Ok(Some(notifier)) => match notifier.Setting() {
            Ok(setting) => permission_for(setting),
            Err(error) => {
                // An unpackaged app has no setting of its own until its first toast
                // ("Element not found"); the notification settings' switches still say
                // whether toasts are off.
                log::debug!("couldn't read the app's notification setting: {error}");
                let identifier = app_identity.map_or("", |(identifier, _)| identifier);
                switches_permission(&windows_registry::CURRENT_USER, identifier)
            }
        },
        Ok(None) => NotificationPermission::Unsupported,
        Err(error) => {
            log::warn!("failed to create the toast notifier: {error}");
            NotificationPermission::Unsupported
        }
    }
}

fn toast_document(notification: &SystemNotification) -> windows::core::Result<XmlDocument> {
    let document = XmlDocument::new()?;
    let toast = document.CreateElement(h!("toast"))?;
    toast.SetAttribute(
        h!("launch"),
        &activation_arguments(&notification.tag, None).into(),
    )?;
    document.AppendChild(&toast)?;

    let visual = document.CreateElement(h!("visual"))?;
    toast.AppendChild(&visual)?;
    let binding = document.CreateElement(h!("binding"))?;
    binding.SetAttribute(h!("template"), h!("ToastGeneric"))?;
    visual.AppendChild(&binding)?;
    for text in [&notification.title, &notification.body] {
        let element = document.CreateElement(h!("text"))?;
        element.SetInnerText(&text.as_ref().into())?;
        binding.AppendChild(&element)?;
    }

    if !notification.actions.is_empty() {
        let actions = document.CreateElement(h!("actions"))?;
        toast.AppendChild(&actions)?;
        for action in &notification.actions {
            let action_element = document.CreateElement(h!("action"))?;
            action_element.SetAttribute(h!("content"), &action.label.as_ref().into())?;
            action_element.SetAttribute(
                h!("arguments"),
                &activation_arguments(&notification.tag, Some(&action.id)).into(),
            )?;
            actions.AppendChild(&action_element)?;
        }
    }

    let audio = document.CreateElement(h!("audio"))?;
    audio.SetAttribute(h!("silent"), h!("true"))?;
    toast.AppendChild(&audio)?;
    Ok(document)
}

/// Registers the app's AUMID so toasts display correctly for an unpackaged app without a Start Menu shortcut.
fn register_app_user_model_id(app_identifier: &str, app_name: &str) {
    let result = windows_registry::CURRENT_USER
        .create(format!(r"Software\Classes\AppUserModelId\{app_identifier}"))
        .and_then(|key| key.set_string("DisplayName", app_name));
    if let Err(error) = result {
        log::warn!("failed to register AppUserModelID; notifications may not display: {error}");
    }
}

impl Drop for SystemNotificationState {
    fn drop(&mut self) {
        if let Some(cookie) = self.activator_cookie.take() {
            unsafe { CoRevokeClassObject(cookie) }.ok();
        }
    }
}

/// The switches of Settings > System > Notifications: all notifications (`ToastEnabled`) and
/// the app's own (`Notifications\Settings\<AppUserModelID>`'s `Enabled`), each off only when 0.
fn switches_permission(
    root: &windows_registry::Key,
    app_identifier: &str,
) -> NotificationPermission {
    let off = |path: String, name: &str| {
        root.open(path)
            .and_then(|key| key.get_u32(name))
            .is_ok_and(|value| value == 0)
    };
    let all_off = off(
        r"Software\Microsoft\Windows\CurrentVersion\PushNotifications".into(),
        "ToastEnabled",
    );
    let app_off = !app_identifier.is_empty()
        && off(
            format!(
                r"Software\Microsoft\Windows\CurrentVersion\Notifications\Settings\{app_identifier}"
            ),
            "Enabled",
        );
    if all_off || app_off {
        NotificationPermission::Denied
    } else {
        NotificationPermission::Granted
    }
}

fn permission_for(setting: NotificationSetting) -> NotificationPermission {
    if setting == NotificationSetting::Enabled {
        NotificationPermission::Granted
    } else {
        // Off for the app, for the user, by group policy or by the package's manifest.
        NotificationPermission::Denied
    }
}

/// A toast's `launch` or an action's `arguments`: the notification's tag, and the action's id,
/// percent-encoded as a query string.
fn activation_arguments(tag: &str, action_id: Option<&str>) -> String {
    let mut arguments = format!("gpui-tag={}", percent_encode(tag));
    if let Some(action_id) = action_id {
        arguments.push_str("&gpui-action=");
        arguments.push_str(&percent_encode(action_id));
    }
    arguments
}

/// The response a toast's arguments describe; `None` for arguments without a tag (a toast of
/// another app or an older build).
fn parse_activation_arguments(arguments: &str) -> Option<SystemNotificationResponse> {
    let mut tag = None;
    let mut action_id = None;
    for pair in arguments.split('&') {
        let (key, value) = pair.split_once('=')?;
        let value = percent_decode(value)?;
        match key {
            "gpui-tag" => tag = Some(SharedString::from(value)),
            "gpui-action" => action_id = Some(SharedString::from(value)),
            _ => {}
        }
    }
    Some(SystemNotificationResponse {
        tag: tag?,
        action_id,
    })
}

fn percent_encode(text: &str) -> String {
    let mut encoded = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

fn percent_decode(text: &str) -> Option<String> {
    let mut bytes = Vec::with_capacity(text.len());
    let mut rest = text.as_bytes();
    while let Some((&byte, tail)) = rest.split_first() {
        if byte == b'%' {
            let hex = std::str::from_utf8(tail.get(..2)?).ok()?;
            bytes.push(u8::from_str_radix(hex, 16).ok()?);
            rest = &tail[2..];
        } else {
            bytes.push(byte);
            rest = tail;
        }
    }
    String::from_utf8(bytes).ok()
}

/// The CLSID of the notification activator of the app with this identifier (Astryx patch R48):
/// the same in the registration and in the running app.
pub fn notification_activator_clsid(app_identifier: &str) -> GUID {
    GUID::from_u128(uuid::Uuid::new_v5(&ACTIVATOR_NAMESPACE, app_identifier.as_bytes()).as_u128())
}

fn clsid_string(clsid: GUID) -> String {
    format!(
        "{{{}}}",
        uuid::Uuid::from_u128(clsid.to_u128())
            .hyphenated()
            .to_string()
            .to_uppercase()
    )
}

/// What [`register_notification_activation`] registers for an unpackaged app (Astryx patch R48).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotificationActivation {
    /// The identifier the app gives `App::set_app_identity` (its AppUserModelID).
    pub app_identifier: String,
    /// The app's name on its notifications.
    pub display_name: String,
    /// An absolute path to a `.png` or `.ico` shown on its notifications, if any.
    pub icon: Option<PathBuf>,
    /// The program Windows starts when a click finds the app not running (with
    /// [`NOTIFICATION_ACTIVATED_ARGUMENT`]); the running program when `None`.
    pub executable: Option<PathBuf>,
}

/// Registers an unpackaged app with Windows' notification platform for the current user (Astryx
/// patch R48), as the Windows App SDK registers unpackaged apps: the app's AppUserModelID with
/// its name, icon and COM activator (`HKCU\Software\Classes\AppUserModelId\<identifier>`), and
/// the activator's class with the command that starts the app
/// (`HKCU\Software\Classes\CLSID\{clsid}\LocalServer32`).
///
/// Without it, an unpackaged app's toasts show (`App::set_app_identity` registers the name) and
/// report clicks only while the toast's popup is up and the app runs. With it, a click in the
/// notification center, or after the app quit, reaches `App::on_system_notification_response`:
/// Windows starts the app if needed, and the app hears the click once it has called
/// `App::set_app_identity` (call it early) and registered its handler. An installer can call
/// this; calling it at each start is cheap. A packaged app (MSIX) declares its activator in its
/// manifest instead and needs none of this.
pub fn register_notification_activation(activation: &NotificationActivation) -> Result<()> {
    let executable = match &activation.executable {
        Some(executable) => executable.clone(),
        None => std::env::current_exe().context("couldn't find the running program")?,
    };
    write_activation(&windows_registry::CURRENT_USER, activation, &executable)
}

/// Removes what [`register_notification_activation`] registered, for an uninstaller (Astryx
/// patch R48).
pub fn unregister_notification_activation(app_identifier: &str) -> Result<()> {
    remove_activation(&windows_registry::CURRENT_USER, app_identifier)
}

fn write_activation(
    root: &windows_registry::Key,
    activation: &NotificationActivation,
    executable: &Path,
) -> Result<()> {
    let clsid = clsid_string(notification_activator_clsid(&activation.app_identifier));
    let app = root
        .create(format!(
            r"Software\Classes\AppUserModelId\{}",
            activation.app_identifier
        ))
        .context("failed to register the app's AppUserModelID")?;
    app.set_string("DisplayName", &activation.display_name)?;
    match &activation.icon {
        Some(icon) => app.set_string("IconUri", icon.to_string_lossy())?,
        None => {
            app.remove_value("IconUri").ok();
        }
    }
    app.set_string("CustomActivator", &clsid)?;

    let class = root
        .create(format!(r"Software\Classes\CLSID\{clsid}"))
        .context("failed to register the notification activator")?;
    class.set_string("", &activation.display_name)?;
    let server = class.create("LocalServer32")?;
    server.set_string(
        "",
        format!(
            "\"{}\" {NOTIFICATION_ACTIVATED_ARGUMENT}",
            executable.to_string_lossy()
        ),
    )?;
    Ok(())
}

fn remove_activation(root: &windows_registry::Key, app_identifier: &str) -> Result<()> {
    let clsid = clsid_string(notification_activator_clsid(app_identifier));
    root.remove_tree(format!(r"Software\Classes\CLSID\{clsid}"))
        .ok();
    root.remove_tree(format!(r"Software\Classes\AppUserModelId\{app_identifier}"))
        .ok();
    Ok(())
}

/// Whether the app's AppUserModelID names this app's activator.
fn activation_is_registered(root: &windows_registry::Key, app_identifier: &str) -> bool {
    root.open(format!(r"Software\Classes\AppUserModelId\{app_identifier}"))
        .and_then(|key| key.get_string("CustomActivator"))
        .is_ok_and(|activator| {
            activator
                .eq_ignore_ascii_case(&clsid_string(notification_activator_clsid(app_identifier)))
        })
}

/// The class factory COM asks for the activator.
#[windows::core::implement(IClassFactory)]
struct NotificationActivatorFactory {
    sender: mpsc::UnboundedSender<SystemNotificationResponse>,
}

impl IClassFactory_Impl for NotificationActivatorFactory_Impl {
    fn CreateInstance(
        &self,
        outer: Ref<IUnknown>,
        interface: *const GUID,
        object: *mut *mut core::ffi::c_void,
    ) -> windows::core::Result<()> {
        if !outer.is_null() {
            return Err(CLASS_E_NOAGGREGATION.into());
        }
        let activator: INotificationActivationCallback = NotificationActivator {
            sender: self.sender.clone(),
        }
        .into();
        unsafe { activator.query(interface, object).ok() }
    }

    fn LockServer(&self, _lock: BOOL) -> windows::core::Result<()> {
        Ok(())
    }
}

/// Windows calls `Activate` with the toast's `launch` or the action's `arguments` when one of
/// the app's toasts is clicked.
#[windows::core::implement(INotificationActivationCallback)]
struct NotificationActivator {
    sender: mpsc::UnboundedSender<SystemNotificationResponse>,
}

impl INotificationActivationCallback_Impl for NotificationActivator_Impl {
    fn Activate(
        &self,
        _app_user_model_id: &PCWSTR,
        invoked_arguments: &PCWSTR,
        _data: *const NOTIFICATION_USER_INPUT_DATA,
        _count: u32,
    ) -> windows::core::Result<()> {
        let arguments = if invoked_arguments.is_null() {
            String::new()
        } else {
            unsafe { invoked_arguments.to_string() }.unwrap_or_default()
        };
        if let Some(response) = parse_activation_arguments(&arguments) {
            self.sender.unbounded_send(response).ok();
        } else {
            log::warn!("a notification click carried no GPUI tag: {arguments:?}");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::SystemNotificationAction;
    use windows::core::HSTRING;

    // Astryx patch R48: a toast's tag and an action's id survive the trip through its arguments,
    // whatever characters they hold.
    #[test]
    fn activation_arguments_round_trip() {
        let tag = "gpui-notification-1 & more = 100%";
        let arguments = activation_arguments(tag, Some("open?x=1"));
        assert!(!arguments.contains(' '));
        assert_eq!(
            parse_activation_arguments(&arguments),
            Some(SystemNotificationResponse {
                tag: tag.into(),
                action_id: Some("open?x=1".into()),
            })
        );
        assert_eq!(
            parse_activation_arguments(&activation_arguments("é", None)),
            Some(SystemNotificationResponse {
                tag: "é".into(),
                action_id: None,
            })
        );
        assert_eq!(parse_activation_arguments("snooze"), None);
        assert_eq!(parse_activation_arguments("gpui-tag=%4"), None);
    }

    // The toast's XML carries the tag in its launch arguments and each action's.
    #[test]
    fn a_toast_carries_its_tag_in_its_arguments() {
        let document = toast_document(&SystemNotification {
            tag: "alert-1".into(),
            title: "Demo stopped reporting".into(),
            body: "Check that its terminal is open.".into(),
            actions: vec![SystemNotificationAction {
                id: "open".into(),
                label: "Open LAM ASM".into(),
            }],
        })
        .unwrap();
        let xml = document.GetXml().unwrap().to_string();
        assert!(xml.contains(r#"launch="gpui-tag=alert-1""#), "{xml}");
        assert!(
            xml.contains(r#"arguments="gpui-tag=alert-1&amp;gpui-action=open""#),
            "{xml}"
        );
        assert!(xml.contains("Demo stopped reporting"), "{xml}");
    }

    // The activator COM creates reports the click it is given.
    #[test]
    fn the_activator_reports_a_click() {
        let (sender, mut receiver) = mpsc::unbounded();
        let factory: IClassFactory = NotificationActivatorFactory { sender }.into();
        let activator: INotificationActivationCallback =
            unsafe { factory.CreateInstance(None) }.unwrap();
        let arguments = HSTRING::from(activation_arguments("alert-2", Some("snooze")));
        let app = HSTRING::from("com.lamasm.desktop");
        unsafe {
            activator
                .Activate(
                    windows::core::PCWSTR(app.as_ptr()),
                    windows::core::PCWSTR(arguments.as_ptr()),
                    &[],
                )
                .unwrap();
        }
        assert_eq!(
            receiver.try_recv().ok(),
            Some(SystemNotificationResponse {
                tag: "alert-2".into(),
                action_id: Some("snooze".into()),
            })
        );
        assert!(
            unsafe { factory.CreateInstance::<_, INotificationActivationCallback>(&factory) }
                .is_err(),
            "no aggregation"
        );
    }

    // The registration writes what Windows reads: the AppUserModelID's name, icon and activator,
    // and the activator's command; the running app recognises it; removing it removes both.
    #[test]
    fn the_registration_names_the_activator_and_its_command() {
        let scratch = format!(r"Software\gpui-tests\{}", uuid::Uuid::new_v4().simple());
        let root = windows_registry::CURRENT_USER.create(&scratch).unwrap();
        let activation = NotificationActivation {
            app_identifier: "com.lamasm.desktop".into(),
            display_name: "LAM ASM".into(),
            icon: Some(PathBuf::from(r"C:\Program Files\LAM ASM\icon.png")),
            executable: None,
        };
        let executable = Path::new(r"C:\Program Files\LAM ASM\LAM ASM.exe");
        assert!(!activation_is_registered(&root, "com.lamasm.desktop"));
        write_activation(&root, &activation, executable).unwrap();

        let clsid = clsid_string(notification_activator_clsid("com.lamasm.desktop"));
        assert_eq!(clsid.len(), 38);
        assert_eq!(
            clsid,
            clsid_string(notification_activator_clsid("com.lamasm.desktop")),
            "stable"
        );
        assert_ne!(
            clsid,
            clsid_string(notification_activator_clsid("com.other.app"))
        );
        let app = root
            .open(r"Software\Classes\AppUserModelId\com.lamasm.desktop")
            .unwrap();
        assert_eq!(app.get_string("DisplayName").unwrap(), "LAM ASM");
        assert_eq!(
            app.get_string("IconUri").unwrap(),
            r"C:\Program Files\LAM ASM\icon.png"
        );
        assert_eq!(app.get_string("CustomActivator").unwrap(), clsid);
        let server = root
            .open(format!(r"Software\Classes\CLSID\{clsid}\LocalServer32"))
            .unwrap();
        assert_eq!(
            server.get_string("").unwrap(),
            r#""C:\Program Files\LAM ASM\LAM ASM.exe" --gpui-notification-activated"#
        );
        assert!(activation_is_registered(&root, "com.lamasm.desktop"));

        remove_activation(&root, "com.lamasm.desktop").unwrap();
        assert!(!activation_is_registered(&root, "com.lamasm.desktop"));
        assert!(
            root.open(format!(r"Software\Classes\CLSID\{clsid}"))
                .is_err()
        );
        drop(root);
        windows_registry::CURRENT_USER
            .remove_tree(&scratch)
            .unwrap();
    }

    // An unpackaged app whose AppUserModelID is registered (as `App::set_app_identity` does)
    // learns whether its toasts are on; nothing is shown. (Before its first toast Windows has no
    // setting for it, "Element not found", and the notification settings' switches answer.)
    #[test]
    fn an_unpackaged_apps_setting_can_be_read() {
        let identifier = format!("gpui.tests.{}", uuid::Uuid::new_v4().simple());
        register_app_user_model_id(&identifier, "GPUI tests");
        let permission = toast_permission(false, Some((identifier.as_str(), "GPUI tests")));
        windows_registry::CURRENT_USER
            .remove_tree(format!(r"Software\Classes\AppUserModelId\{identifier}"))
            .unwrap();
        assert_ne!(permission, NotificationPermission::Unsupported);
        assert_eq!(
            toast_permission(false, None),
            NotificationPermission::Unsupported,
            "without an identity an unpackaged app has no toasts"
        );
    }

    // The notification settings' switches: either one off denies.
    #[test]
    fn the_notification_switches_decide_before_the_first_toast() {
        let scratch = format!(r"Software\gpui-tests\{}", uuid::Uuid::new_v4().simple());
        let root = windows_registry::CURRENT_USER.create(&scratch).unwrap();
        assert_eq!(
            switches_permission(&root, "com.lamasm.desktop"),
            NotificationPermission::Granted
        );
        let app = root
            .create(r"Software\Microsoft\Windows\CurrentVersion\Notifications\Settings\com.lamasm.desktop")
            .unwrap();
        app.set_u32("Enabled", 0).unwrap();
        assert_eq!(
            switches_permission(&root, "com.lamasm.desktop"),
            NotificationPermission::Denied
        );
        assert_eq!(
            switches_permission(&root, "com.other.app"),
            NotificationPermission::Granted
        );
        app.set_u32("Enabled", 1).unwrap();
        root.create(r"Software\Microsoft\Windows\CurrentVersion\PushNotifications")
            .unwrap()
            .set_u32("ToastEnabled", 0)
            .unwrap();
        assert_eq!(
            switches_permission(&root, "com.lamasm.desktop"),
            NotificationPermission::Denied
        );
        drop((app, root));
        windows_registry::CURRENT_USER
            .remove_tree(&scratch)
            .unwrap();
    }

    #[test]
    fn only_an_enabled_setting_grants_permission() {
        assert_eq!(
            permission_for(NotificationSetting::Enabled),
            NotificationPermission::Granted
        );
        for setting in [
            NotificationSetting::DisabledForApplication,
            NotificationSetting::DisabledForUser,
            NotificationSetting::DisabledByGroupPolicy,
            NotificationSetting::DisabledByManifest,
        ] {
            assert_eq!(permission_for(setting), NotificationPermission::Denied);
        }
    }
}
