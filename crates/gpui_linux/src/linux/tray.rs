//! The tray icon on Linux (Astryx patch R47): a StatusNotifierItem on the session bus
//! (`org.kde.StatusNotifierItem` at `/StatusNotifierItem`, its menu as `com.canonical.dbusmenu` at
//! `/MenuBar`), registered with the desktop's `org.kde.StatusNotifierWatcher`, as KDE Plasma,
//! GNOME's AppIndicator extension, Xfce, Cinnamon, waybar and most panels show them. Without a
//! session bus nothing shows; without a watcher the item waits for one to start.
//!
//! The specification: freedesktop.org's StatusNotifierItem and libdbusmenu's
//! `com.canonical.dbusmenu` interface (version 3).

use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
    },
};

use futures::{StreamExt as _, channel::mpsc};
use gpui::{
    BackgroundExecutor, ForegroundExecutor, SharedString, Task, TrayEvent, TrayIcon, TrayMenuItem,
};
use parking_lot::Mutex;
use std::{cell::RefCell, rc::Rc};
use zbus::{
    fdo, interface,
    object_server::SignalEmitter,
    zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value},
};

const ITEM_PATH: &str = "/StatusNotifierItem";
const ITEM_INTERFACE: &str = "org.kde.StatusNotifierItem";
const MENU_PATH: &str = "/MenuBar";
const MENU_INTERFACE: &str = "com.canonical.dbusmenu";
const WATCHER_NAME: &str = "org.kde.StatusNotifierWatcher";
const WATCHER_PATH: &str = "/StatusNotifierWatcher";

/// A picture as StatusNotifierItem sends it: width, height and ARGB32 pixels in network byte
/// order.
type Pixmap = (i32, i32, Vec<u8>);
/// A dbusmenu layout: an item's id, its properties and its children's layouts (as variants).
type Layout = (i32, HashMap<String, OwnedValue>, Vec<OwnedValue>);

/// What the bus objects serve: the icon as last described, and its menu flattened.
#[derive(Default)]
struct TrayModel {
    title: String,
    icon: Option<TrayIcon>,
    menu: Vec<MenuNode>,
    revision: u32,
}

/// A dbusmenu item: its id is its place in the flattened menu, the root's 0.
#[derive(Clone, Debug, Default, PartialEq)]
struct MenuNode {
    label: Option<String>,
    enabled: bool,
    separator: bool,
    /// `Some` for a check item.
    toggle: Option<bool>,
    children: Vec<i32>,
    action: Option<SharedString>,
}

/// The menu as dbusmenu items, in a depth-first order after the root.
fn flatten_menu(items: &[TrayMenuItem]) -> Vec<MenuNode> {
    let mut nodes = vec![MenuNode {
        enabled: true,
        ..MenuNode::default()
    }];
    let children = append_nodes(items, &mut nodes);
    nodes[0].children = children;
    nodes
}

fn append_nodes(items: &[TrayMenuItem], nodes: &mut Vec<MenuNode>) -> Vec<i32> {
    let mut ids = Vec::new();
    for item in items {
        let id = nodes.len();
        ids.push(id as i32);
        match item {
            TrayMenuItem::Action {
                id: action,
                label,
                enabled,
                checked,
            } => nodes.push(MenuNode {
                label: Some(menu_label(label)),
                enabled: *enabled,
                toggle: *checked,
                action: Some(action.clone()),
                ..MenuNode::default()
            }),
            TrayMenuItem::Separator => nodes.push(MenuNode {
                enabled: true,
                separator: true,
                ..MenuNode::default()
            }),
            TrayMenuItem::Submenu {
                label,
                enabled,
                items,
            } => {
                nodes.push(MenuNode {
                    label: Some(menu_label(label)),
                    enabled: *enabled,
                    ..MenuNode::default()
                });
                let children = append_nodes(items, nodes);
                nodes[id].children = children;
            }
        }
    }
    ids
}

/// dbusmenu reads an underscore as a mnemonic; two are one.
fn menu_label(label: &str) -> String {
    label.replace('_', "__")
}

fn owned<'a>(value: impl Into<Value<'a>>) -> OwnedValue {
    value
        .into()
        .try_to_owned()
        .expect("menu properties hold no file descriptors")
}

impl MenuNode {
    /// The item's properties, all of them or the ones named; defaults are left out, as
    /// dbusmenu allows.
    fn properties(&self, names: &[String]) -> HashMap<String, OwnedValue> {
        let mut properties = HashMap::new();
        let mut put = |name: &str, value: OwnedValue| {
            if names.is_empty() || names.iter().any(|wanted| wanted == name) {
                properties.insert(name.to_string(), value);
            }
        };
        if self.separator {
            put("type", owned("separator"));
        }
        if let Some(label) = &self.label {
            put("label", owned(label.as_str()));
        }
        if !self.enabled {
            put("enabled", owned(false));
        }
        if let Some(checked) = self.toggle {
            put("toggle-type", owned("checkmark"));
            put("toggle-state", owned(i32::from(checked)));
        }
        if !self.children.is_empty() {
            put("children-display", owned("submenu"));
        }
        properties
    }
}

fn layout(nodes: &[MenuNode], id: i32, depth: i32, names: &[String]) -> Option<Layout> {
    let node = nodes.get(usize::try_from(id).ok()?)?;
    let children = if depth == 0 {
        Vec::new()
    } else {
        node.children
            .iter()
            .filter_map(|child| layout(nodes, *child, depth - 1, names))
            .map(owned)
            .collect()
    };
    Some((id, node.properties(names), children))
}

/// The picture as ARGB32 in network byte order.
fn pixmap(icon: &TrayIcon) -> Pixmap {
    let image = &icon.image;
    let mut argb = Vec::with_capacity(image.rgba().len());
    for pixel in image.rgba().chunks_exact(4) {
        argb.extend_from_slice(&[pixel[3], pixel[0], pixel[1], pixel[2]]);
    }
    (image.width() as i32, image.height() as i32, argb)
}

/// `org.kde.StatusNotifierItem`.
struct StatusNotifierItem {
    model: Arc<Mutex<TrayModel>>,
    events: mpsc::UnboundedSender<TrayEvent>,
}

#[interface(name = "org.kde.StatusNotifierItem")]
impl StatusNotifierItem {
    /// A primary click (or the host's activation).
    fn activate(&self, _x: i32, _y: i32) {
        self.events.unbounded_send(TrayEvent::Click).ok();
    }

    /// A middle click; nothing.
    fn secondary_activate(&self, _x: i32, _y: i32) {}

    /// Hosts open the `Menu` themselves; nothing else to show.
    fn context_menu(&self, _x: i32, _y: i32) {}

    fn scroll(&self, _delta: i32, _orientation: String) {}

    #[zbus(property)]
    fn category(&self) -> &str {
        "ApplicationStatus"
    }

    #[zbus(property)]
    fn id(&self) -> String {
        self.model.lock().title.clone()
    }

    #[zbus(property)]
    fn title(&self) -> String {
        self.model.lock().title.clone()
    }

    #[zbus(property)]
    fn status(&self) -> &str {
        "Active"
    }

    #[zbus(property)]
    fn window_id(&self) -> i32 {
        0
    }

    #[zbus(property)]
    fn icon_name(&self) -> &str {
        ""
    }

    #[zbus(property)]
    fn icon_pixmap(&self) -> Vec<Pixmap> {
        self.model
            .lock()
            .icon
            .as_ref()
            .map(pixmap)
            .into_iter()
            .collect()
    }

    #[zbus(property)]
    fn overlay_icon_name(&self) -> &str {
        ""
    }

    #[zbus(property)]
    fn overlay_icon_pixmap(&self) -> Vec<Pixmap> {
        Vec::new()
    }

    #[zbus(property)]
    fn attention_icon_name(&self) -> &str {
        ""
    }

    #[zbus(property)]
    fn attention_icon_pixmap(&self) -> Vec<Pixmap> {
        Vec::new()
    }

    #[zbus(property)]
    fn attention_movie_name(&self) -> &str {
        ""
    }

    /// An icon name, its pixmaps, a title and a description: the title is the app's name and
    /// the description the tooltip.
    #[zbus(property)]
    fn tool_tip(&self) -> (String, Vec<Pixmap>, String, String) {
        let model = self.model.lock();
        let tooltip = model
            .icon
            .as_ref()
            .map(|icon| icon.tooltip.to_string())
            .unwrap_or_default();
        (String::new(), Vec::new(), model.title.clone(), tooltip)
    }

    #[zbus(property)]
    fn item_is_menu(&self) -> bool {
        false
    }

    #[zbus(property)]
    fn menu(&self) -> OwnedObjectPath {
        ObjectPath::from_str_unchecked(MENU_PATH).into()
    }

    #[zbus(property)]
    fn icon_theme_path(&self) -> &str {
        ""
    }

    #[zbus(signal)]
    async fn new_title(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn new_icon(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn new_tool_tip(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn new_status(emitter: &SignalEmitter<'_>, status: &str) -> zbus::Result<()>;
}

/// `com.canonical.dbusmenu`.
struct DbusMenu {
    model: Arc<Mutex<TrayModel>>,
    events: mpsc::UnboundedSender<TrayEvent>,
}

impl DbusMenu {
    fn activate_item(&self, id: i32, event_id: &str) -> bool {
        let model = self.model.lock();
        let Some(node) = usize::try_from(id).ok().and_then(|id| model.menu.get(id)) else {
            return false;
        };
        if event_id == "clicked"
            && node.enabled
            && let Some(action) = &node.action
        {
            self.events
                .unbounded_send(TrayEvent::MenuItem(action.clone()))
                .ok();
        }
        true
    }
}

#[interface(name = "com.canonical.dbusmenu")]
impl DbusMenu {
    fn get_layout(
        &self,
        parent_id: i32,
        recursion_depth: i32,
        property_names: Vec<String>,
    ) -> fdo::Result<(u32, Layout)> {
        let model = self.model.lock();
        let layout = layout(&model.menu, parent_id, recursion_depth, &property_names)
            .ok_or_else(|| fdo::Error::InvalidArgs(format!("no menu item {parent_id}")))?;
        Ok((model.revision, layout))
    }

    fn get_group_properties(
        &self,
        ids: Vec<i32>,
        property_names: Vec<String>,
    ) -> Vec<(i32, HashMap<String, OwnedValue>)> {
        let model = self.model.lock();
        ids.into_iter()
            .filter_map(|id| {
                let node = model.menu.get(usize::try_from(id).ok()?)?;
                Some((id, node.properties(&property_names)))
            })
            .collect()
    }

    fn get_property(&self, id: i32, name: String) -> fdo::Result<OwnedValue> {
        let model = self.model.lock();
        usize::try_from(id)
            .ok()
            .and_then(|index| model.menu.get(index))
            .and_then(|node| node.properties(std::slice::from_ref(&name)).remove(&name))
            .ok_or_else(|| fdo::Error::InvalidArgs(format!("no property {name} on item {id}")))
    }

    fn event(&self, id: i32, event_id: String, _data: OwnedValue, _timestamp: u32) {
        self.activate_item(id, &event_id);
    }

    /// Returns the ids not found.
    fn event_group(&self, events: Vec<(i32, String, OwnedValue, u32)>) -> Vec<i32> {
        events
            .into_iter()
            .filter(|(id, event_id, _, _)| !self.activate_item(*id, event_id))
            .map(|(id, ..)| id)
            .collect()
    }

    /// The menu is always current: nothing to update.
    fn about_to_show(&self, _id: i32) -> bool {
        false
    }

    fn about_to_show_group(&self, _ids: Vec<i32>) -> (Vec<i32>, Vec<i32>) {
        (Vec::new(), Vec::new())
    }

    #[zbus(property)]
    fn version(&self) -> u32 {
        3
    }

    #[zbus(property)]
    fn text_direction(&self) -> &str {
        "ltr"
    }

    #[zbus(property)]
    fn status(&self) -> &str {
        "normal"
    }

    #[zbus(property)]
    fn icon_theme_path(&self) -> Vec<String> {
        Vec::new()
    }

    #[zbus(signal)]
    async fn layout_updated(
        emitter: &SignalEmitter<'_>,
        revision: u32,
        parent: i32,
    ) -> zbus::Result<()>;
}

/// What changed, for the service to announce.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Changes {
    title: bool,
    icon: bool,
    tooltip: bool,
    menu: bool,
}

/// The platform's tray: the model the bus objects serve, the service while an icon is shown,
/// and the app's event callback.
pub(crate) struct LinuxTray {
    model: Arc<Mutex<TrayModel>>,
    changes: Option<mpsc::UnboundedSender<Changes>>,
    service: Option<Task<()>>,
    sender: mpsc::UnboundedSender<TrayEvent>,
    receiver: Option<mpsc::UnboundedReceiver<TrayEvent>>,
    callback: Rc<RefCell<Option<Box<dyn FnMut(TrayEvent)>>>>,
    _events: Option<Task<()>>,
}

impl LinuxTray {
    pub(crate) fn new() -> Self {
        let (sender, receiver) = mpsc::unbounded();
        Self {
            model: Arc::new(Mutex::new(TrayModel::default())),
            changes: None,
            service: None,
            sender,
            receiver: Some(receiver),
            callback: Rc::new(RefCell::new(None)),
            _events: None,
        }
    }

    /// Shows the icon, changes it, or with `None` removes it: the service stops and its bus
    /// name goes, which tells the watcher the item went.
    pub(crate) fn set(
        &mut self,
        executor: &BackgroundExecutor,
        title: &str,
        icon: Option<&TrayIcon>,
    ) {
        let Some(icon) = icon else {
            self.changes = None;
            self.service = None;
            *self.model.lock() = TrayModel::default();
            return;
        };
        let changes = {
            let mut model = self.model.lock();
            let previous = model.icon.take();
            let changes = Changes {
                title: model.title != title,
                icon: previous
                    .as_ref()
                    .is_none_or(|previous| previous.image != icon.image),
                tooltip: previous
                    .as_ref()
                    .is_none_or(|previous| previous.tooltip != icon.tooltip),
                menu: previous
                    .as_ref()
                    .is_none_or(|previous| previous.menu != icon.menu),
            };
            model.title = title.to_string();
            if changes.menu {
                model.menu = flatten_menu(&icon.menu);
                model.revision += 1;
            }
            model.icon = Some(icon.clone());
            changes
        };
        match &self.changes {
            Some(sender) => {
                sender.unbounded_send(changes).ok();
            }
            None => {
                let (sender, receiver) = mpsc::unbounded();
                self.changes = Some(sender);
                let model = self.model.clone();
                let events = self.sender.clone();
                self.service = Some(executor.spawn(async move {
                    if let Err(error) = run_service(model, events, receiver).await {
                        log::warn!("the tray icon isn't shown: {error}");
                    }
                }));
            }
        }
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

/// The well-known name of this process's item: `org.kde.StatusNotifierItem-<pid>-<n>`.
fn item_name() -> String {
    static NEXT: AtomicU32 = AtomicU32::new(1);
    format!(
        "org.kde.StatusNotifierItem-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

async fn connect(
    model: Arc<Mutex<TrayModel>>,
    events: mpsc::UnboundedSender<TrayEvent>,
    builder: zbus::connection::Builder<'_>,
) -> zbus::Result<zbus::Connection> {
    builder
        .serve_at(
            ITEM_PATH,
            StatusNotifierItem {
                model: model.clone(),
                events: events.clone(),
            },
        )?
        .serve_at(MENU_PATH, DbusMenu { model, events })?
        .build()
        .await
}

async fn register(connection: &zbus::Connection, name: &str) -> zbus::Result<()> {
    connection
        .call_method(
            Some(WATCHER_NAME),
            WATCHER_PATH,
            Some(WATCHER_NAME),
            "RegisterStatusNotifierItem",
            &(name,),
        )
        .await
        .map(drop)
}

async fn run_service(
    model: Arc<Mutex<TrayModel>>,
    events: mpsc::UnboundedSender<TrayEvent>,
    changes: mpsc::UnboundedReceiver<Changes>,
) -> zbus::Result<()> {
    let name = item_name();
    let builder = zbus::connection::Builder::session()?.name(name.as_str())?;
    let connection = connect(model.clone(), events, builder).await?;
    if let Err(error) = register(&connection, &name).await {
        log::info!("no StatusNotifierWatcher yet ({error}); the tray icon waits for one");
    }
    // A watcher that starts (or restarts) later learns of the item again.
    let watcher_changes = fdo::DBusProxy::new(&connection)
        .await?
        .receive_name_owner_changed_with_args(&[(0, WATCHER_NAME)])
        .await?
        .filter_map(|signal| async move {
            let args = signal.args().ok()?;
            args.new_owner().is_some().then_some(None)
        });
    let mut updates = std::pin::pin!(futures::stream::select(changes.map(Some), watcher_changes));
    while let Some(update) = updates.next().await {
        match update {
            Some(changes) => {
                let revision = model.lock().revision;
                announce(&connection, changes, revision).await;
            }
            None => {
                if let Err(error) = register(&connection, &name).await {
                    log::warn!("the StatusNotifierWatcher refused the tray icon: {error}");
                }
            }
        }
    }
    Ok(())
}

async fn announce(connection: &zbus::Connection, changes: Changes, revision: u32) {
    let mut signals = Vec::new();
    if changes.title {
        signals.push("NewTitle");
    }
    if changes.icon {
        signals.push("NewIcon");
    }
    if changes.tooltip {
        signals.push("NewToolTip");
    }
    for signal in signals {
        if let Err(error) = connection
            .emit_signal(None::<&str>, ITEM_PATH, ITEM_INTERFACE, signal, &())
            .await
        {
            log::warn!("failed to announce the tray icon's change: {error}");
        }
    }
    if changes.menu {
        if let Err(error) = connection
            .emit_signal(
                None::<&str>,
                MENU_PATH,
                MENU_INTERFACE,
                "LayoutUpdated",
                &(revision, 0i32),
            )
            .await
        {
            log::warn!("failed to announce the tray menu's change: {error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TrayIconImage;

    fn icon() -> TrayIcon {
        TrayIcon::new(
            TrayIconImage::from_rgba(2, 1, vec![0x3f, 0xb9, 0x50, 0xff, 1, 2, 3, 0]).unwrap(),
        )
        .tooltip("LAM ASM: 2 of 2 accounts connected")
        .menu([
            TrayMenuItem::action("open", "Open LAM ASM"),
            TrayMenuItem::action("alerts", "Alerts_on").checked(true),
            TrayMenuItem::separator(),
            TrayMenuItem::submenu(
                "Accounts",
                [TrayMenuItem::action("demo", "Demo").enabled(false)],
            ),
        ])
    }

    fn model() -> Arc<Mutex<TrayModel>> {
        let icon = icon();
        Arc::new(Mutex::new(TrayModel {
            title: "LAM ASM".into(),
            menu: flatten_menu(&icon.menu),
            icon: Some(icon),
            revision: 1,
        }))
    }

    fn string(value: &OwnedValue) -> String {
        String::try_from(value.try_clone().unwrap()).unwrap()
    }

    fn as_layout(value: &OwnedValue) -> Layout {
        let value = Value::from(value.try_clone().unwrap());
        Layout::try_from(&value).unwrap()
    }

    // Astryx patch R47: StatusNotifierItem's pixmaps are ARGB32 in network byte order.
    #[test]
    fn the_picture_is_sent_as_argb_in_network_order() {
        assert_eq!(
            pixmap(&icon()),
            (2, 1, vec![0xff, 0x3f, 0xb9, 0x50, 0, 1, 2, 3])
        );
    }

    // The dbusmenu layout follows the description: ids in a depth-first order, labels with
    // underscores doubled, check marks, a separator, a disabled item in a submenu.
    #[test]
    fn the_menu_layout_follows_the_description() {
        let (events, _receiver) = mpsc::unbounded();
        let menu = DbusMenu {
            model: model(),
            events,
        };
        let (revision, (id, properties, children)) = menu.get_layout(0, -1, Vec::new()).unwrap();
        assert_eq!((revision, id), (1, 0));
        assert_eq!(string(&properties["children-display"]), "submenu");
        assert_eq!(children.len(), 4);
        let child = |index: usize| as_layout(&children[index]);
        let open = child(0);
        assert_eq!(open.0, 1);
        assert_eq!(string(&open.1["label"]), "Open LAM ASM");
        assert!(!open.1.contains_key("enabled"), "enabled is the default");
        let alerts = child(1);
        assert_eq!(string(&alerts.1["label"]), "Alerts__on");
        assert_eq!(string(&alerts.1["toggle-type"]), "checkmark");
        assert_eq!(i32::try_from(&alerts.1["toggle-state"]).unwrap(), 1);
        assert_eq!(string(&child(2).1["type"]), "separator");
        let accounts = child(3);
        assert_eq!(accounts.0, 4);
        let demo = as_layout(&accounts.2[0]);
        assert_eq!(demo.0, 5);
        assert!(!bool::try_from(&demo.1["enabled"]).unwrap());

        let (_, (_, _, shallow)) = menu.get_layout(0, 0, Vec::new()).unwrap();
        assert!(shallow.is_empty(), "depth 0 leaves the children out");
        let (_, (_, only_labels, _)) = menu.get_layout(2, 0, vec!["label".into()]).unwrap();
        assert_eq!(only_labels.keys().collect::<Vec<_>>(), ["label"]);
        assert!(menu.get_layout(99, -1, Vec::new()).is_err());
        let group = menu.get_group_properties(vec![1, 5, 99], vec!["label".into()]);
        assert_eq!(group.len(), 2);
        assert_eq!(
            string(&menu.get_property(1, "label".into()).unwrap()),
            "Open LAM ASM"
        );
    }

    // A click on an enabled item reports its id; a disabled one reports nothing; the host's
    // activation is a click.
    #[test]
    fn clicks_reach_the_app() {
        let (events, mut receiver) = mpsc::unbounded();
        let model = model();
        let menu = DbusMenu {
            model: model.clone(),
            events: events.clone(),
        };
        let item = StatusNotifierItem { model, events };
        menu.event(2, "clicked".into(), owned(0), 0);
        menu.event(5, "clicked".into(), owned(0), 0);
        menu.event(1, "hovered".into(), owned(0), 0);
        assert_eq!(
            menu.event_group(vec![
                (1, "clicked".into(), owned(0), 0),
                (42, "clicked".into(), owned(0), 0)
            ]),
            [42]
        );
        item.activate(10, 10);
        let received: Vec<_> = std::iter::from_fn(|| receiver.try_recv().ok()).collect();
        assert_eq!(
            received,
            [
                TrayEvent::MenuItem("alerts".into()),
                TrayEvent::MenuItem("open".into()),
                TrayEvent::Click,
            ]
        );
        let (_, _, title, tooltip) = item.tool_tip();
        assert_eq!(title, "LAM ASM");
        assert_eq!(tooltip, "LAM ASM: 2 of 2 accounts connected");
        assert_eq!(item.icon_pixmap().len(), 1);
    }

    // Over a real D-Bus connection (peer to peer over loopback TCP, so neither a session bus nor
    // the Unix socket credentials WSL 1 lacks are needed), the objects answer with the signatures
    // the specifications give.
    #[test]
    fn the_objects_answer_over_dbus() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let client_stream = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (server_stream, _) = listener.accept().unwrap();
        smol::block_on(async {
            let (events, mut receiver) = mpsc::unbounded();
            let guid = zbus::Guid::generate();
            let server = zbus::connection::Builder::tcp_stream(server_stream)
                .server(guid)
                .unwrap()
                .p2p()
                .auth_mechanism(zbus::AuthMechanism::Anonymous);
            let client = zbus::connection::Builder::tcp_stream(client_stream)
                .p2p()
                .auth_mechanism(zbus::AuthMechanism::Anonymous)
                .build();
            let (server, client) = futures::join!(connect(model(), events, server), client);
            let (_server, client) = (server.unwrap(), client.unwrap());

            let reply = client
                .call_method(
                    None::<&str>,
                    MENU_PATH,
                    Some(MENU_INTERFACE),
                    "GetLayout",
                    &(0i32, -1i32, Vec::<String>::new()),
                )
                .await
                .unwrap();
            // Two arguments on the wire: the revision and the layout.
            assert_eq!(
                reply.body().signature().to_string_no_parens(),
                "u(ia{sv}av)"
            );
            let (revision, (root, _, children)): (u32, Layout) =
                reply.body().deserialize().unwrap();
            assert_eq!((revision, root, children.len()), (1, 0, 4));

            let pixmaps = client
                .call_method(
                    None::<&str>,
                    ITEM_PATH,
                    Some("org.freedesktop.DBus.Properties"),
                    "Get",
                    &(ITEM_INTERFACE, "IconPixmap"),
                )
                .await
                .unwrap();
            let value: OwnedValue = pixmaps.body().deserialize().unwrap();
            assert_eq!(value.value_signature().to_string(), "a(iiay)");

            client
                .call_method(
                    None::<&str>,
                    MENU_PATH,
                    Some(MENU_INTERFACE),
                    "Event",
                    &(1i32, "clicked", Value::from(0i32), 0u32),
                )
                .await
                .unwrap();
            client
                .call_method(
                    None::<&str>,
                    ITEM_PATH,
                    Some(ITEM_INTERFACE),
                    "Activate",
                    &(0i32, 0i32),
                )
                .await
                .unwrap();
            assert_eq!(
                receiver.next().await,
                Some(TrayEvent::MenuItem("open".into()))
            );
            assert_eq!(receiver.next().await, Some(TrayEvent::Click));
        });
    }
}
