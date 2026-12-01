//! Platform elements over the canvas (Astryx patches R45 and R46).
//!
//! GPUI reports, each frame they change, the elements it painted that the web shows as
//! real DOM (`gpui::DomOverlay`): credential fields and app-provided DOM elements. They live
//! in a layer over the canvas (`#gpui-overlays`), each at its element's bounds, clipped by
//! a CSS `clip-path` to what remains once its scrolling ancestors' clip and whatever GPUI
//! painted over it (a popover, a dialog's backdrop) are taken away (`overlay_map`).
//!
//! A credential field (R45) is an `<input>` with `type`, `autocomplete` and `name` in a
//! `<form>` per GPUI form, transparent over the GPUI field: the browser and password
//! managers find a real sign-in form, fill it, offer to save it when it leaves the page (as
//! a single-page app's sign-in does) and generate new passwords. GPUI's field stays the
//! editor: keys typed in the input go to it through the window's text input as they do from
//! the IME textarea (`events.rs`), and its text and selection are written back here. What
//! the input changes on its own (autofill, a paste, a soft keyboard, an IME) goes to GPUI as
//! `DomOverlayEvent::Input`, and its focus as `DomOverlayEvent::Focus`.
//!
//! A DOM host (R46) is the element an app registered with [`dom_host::register`], in a
//! wrapper at a `gpui::dom_host` element's bounds, hidden (never removed: an iframe keeps its
//! state) while the element isn't painted. Its focus goes both ways too; Tab and Shift-Tab
//! pressed in it go to GPUI, which moves the focus on, and the wheel over it scrolls what is
//! under it.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::{Rc, Weak};

use accesskit::NodeId;
use gpui::{
    CredentialInput, CredentialPurpose, DomOverlay, DomOverlayEvent, DomOverlayId, DomOverlayKind,
    SharedString,
};
use wasm_bindgen::{JsCast, JsValue};

use crate::events::EventListenerHandle;
use crate::overlay_map::{self, Clip};
use crate::window::WebWindowInner;

/// The `id` of the layer's root element.
pub(crate) const ROOT_ID: &str = "gpui-overlays";
const ID_PREFIX: &str = "gpui-overlay-";

/// The `id` of an overlay's element: the input, or the host's wrapper.
pub(crate) fn element_id(id: DomOverlayId) -> String {
    format!("{ID_PREFIX}{}", id.0)
}

thread_local! {
    static HOST_ELEMENTS: RefCell<HashMap<String, web_sys::Element>> = RefCell::new(HashMap::new());
    static LIVE: RefCell<Weak<WebDomOverlays>> = const { RefCell::new(Weak::new()) };
}

/// The DOM elements an app shows at `gpui::dom_host` elements (Astryx patch R46).
///
/// Register an element under the name of a `dom_host` element, and it shows over the
/// canvas wherever that element is painted, moved, clipped and covered with it, until it is
/// unregistered. Register it before it loads anything (a Turnstile widget rendered into it,
/// an iframe given its `src`): moving an iframe into place reloads it.
pub mod dom_host {
    use super::{HOST_ELEMENTS, LIVE};

    /// Shows `element` at the `dom_host` element named `name` from now on.
    pub fn register(name: &str, element: &web_sys::Element) {
        HOST_ELEMENTS.with(|hosts| {
            hosts.borrow_mut().insert(name.to_string(), element.clone());
        });
        if let Some(overlays) = LIVE.with(|live| live.borrow().upgrade()) {
            overlays.attach_hosts();
        }
    }

    /// Stops showing the element registered under `name`, takes it out of the page and
    /// returns it.
    pub fn unregister(name: &str) -> Option<web_sys::Element> {
        let element = HOST_ELEMENTS.with(|hosts| hosts.borrow_mut().remove(name))?;
        element.remove();
        Some(element)
    }

    /// The element registered under `name`.
    pub fn registered(name: &str) -> Option<web_sys::Element> {
        HOST_ELEMENTS.with(|hosts| hosts.borrow().get(name).cloned())
    }
}

pub(crate) struct WebDomOverlays {
    document: web_sys::Document,
    root: web_sys::HtmlElement,
    state: RefCell<OverlayState>,
    callback: RefCell<Option<Box<dyn FnMut(DomOverlayEvent)>>>,
    /// Set while this layer moves the browser's focus itself, so that its listener doesn't
    /// report the move back to GPUI.
    pub(crate) moving_focus: Cell<bool>,
}

#[derive(Default)]
struct OverlayState {
    overlays: Vec<DomOverlay>,
    credentials: HashMap<DomOverlayId, Credential>,
    forms: HashMap<SharedString, web_sys::HtmlFormElement>,
    hosts: HashMap<SharedString, Host>,
}

struct Credential {
    input: web_sys::HtmlInputElement,
    form: SharedString,
    purpose: Option<CredentialPurpose>,
    /// What the input was last given or last reported, so that neither side echoes the
    /// other.
    value: String,
    selection: Option<(u32, u32)>,
    label: Option<SharedString>,
    /// The ARIA it takes from its accessibility node (R44).
    aria: Vec<(&'static str, String)>,
    placement: Option<Placement>,
}

struct Host {
    wrapper: web_sys::HtmlElement,
    id: DomOverlayId,
    placement: Option<Placement>,
}

#[derive(Clone, PartialEq)]
struct Placement {
    bounds: gpui::Bounds<gpui::Pixels>,
    clip: Clip,
    opacity: f32,
}

impl WebDomOverlays {
    pub(crate) fn new(
        document: &web_sys::Document,
        body: &web_sys::HtmlElement,
    ) -> anyhow::Result<Rc<Self>> {
        let root: web_sys::HtmlElement = document
            .create_element("div")
            .map_err(|error| anyhow::anyhow!("Failed to create the overlay layer: {error:?}"))?
            .unchecked_into();
        root.set_id(ROOT_ID);
        root.set_class_name("gpui-overlays");
        body.append_child(&root)
            .map_err(|error| anyhow::anyhow!("Failed to append the overlay layer: {error:?}"))?;
        let this = Rc::new(Self {
            document: document.clone(),
            root,
            state: RefCell::new(OverlayState::default()),
            callback: RefCell::new(None),
            moving_focus: Cell::new(false),
        });
        LIVE.with(|live| *live.borrow_mut() = Rc::downgrade(&this));
        Ok(this)
    }

    pub(crate) fn root(&self) -> &web_sys::HtmlElement {
        &self.root
    }

    pub(crate) fn remove(&self) {
        self.root.remove();
    }

    pub(crate) fn set_callback(&self, callback: Box<dyn FnMut(DomOverlayEvent)>) {
        *self.callback.borrow_mut() = Some(callback);
    }

    /// Tells GPUI what happened. The callback is out while it runs, so a nested event finds
    /// nothing to call rather than a borrowed cell.
    pub(crate) fn emit(&self, event: DomOverlayEvent) {
        let callback = self.callback.borrow_mut().take();
        if let Some(mut callback) = callback {
            callback(event);
            let mut slot = self.callback.borrow_mut();
            if slot.is_none() {
                *slot = Some(callback);
            }
        }
    }

    /// Applies the overlays a frame painted.
    pub(crate) fn update(&self, overlays: Vec<DomOverlay>) {
        let mut state = self.state.borrow_mut();
        let OverlayState {
            credentials,
            forms,
            hosts,
            ..
        } = &mut *state;
        let mut seen_credentials = HashSet::new();
        let mut seen_hosts = HashSet::new();
        for overlay in &overlays {
            let visible = overlay_map::visible_rects(overlay.clip, &overlay.covered);
            let placement = Placement {
                bounds: overlay.bounds,
                clip: overlay_map::clip(overlay.bounds, &visible),
                opacity: overlay.opacity,
            };
            match &overlay.kind {
                DomOverlayKind::Host { name } => {
                    if !seen_hosts.insert(name.clone()) {
                        continue;
                    }
                    let host = match hosts.entry(name.clone()) {
                        std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                        std::collections::hash_map::Entry::Vacant(entry) => {
                            let Ok(wrapper) = self.document.create_element("div") else {
                                continue;
                            };
                            let wrapper: web_sys::HtmlElement = wrapper.unchecked_into();
                            wrapper.set_attribute("data-gpui-host", name).ok();
                            self.root.append_child(&wrapper).ok();
                            entry.insert(Host {
                                wrapper,
                                id: overlay.id,
                                placement: None,
                            })
                        }
                    };
                    if host.id != overlay.id {
                        host.id = overlay.id;
                    }
                    host.wrapper.set_id(&element_id(overlay.id));
                    attach(name, &host.wrapper);
                    if host.placement.as_ref() != Some(&placement) {
                        place(&host.wrapper, &placement);
                        host.placement = Some(placement);
                    }
                }
                DomOverlayKind::Credential {
                    purpose,
                    form,
                    value,
                    selection,
                    label,
                    disabled,
                } => {
                    seen_credentials.insert(overlay.id);
                    let form_element = match forms.get(form) {
                        Some(form_element) => form_element.clone(),
                        None => {
                            let Some(form_element) = self.create_form(form) else {
                                continue;
                            };
                            forms.insert(form.clone(), form_element.clone());
                            form_element
                        }
                    };
                    if let std::collections::hash_map::Entry::Vacant(entry) =
                        credentials.entry(overlay.id)
                    {
                        let Some(input) = self.create_input(overlay.id) else {
                            continue;
                        };
                        form_element.append_child(&input).ok();
                        entry.insert(Credential {
                            input,
                            form: form.clone(),
                            purpose: None,
                            value: String::new(),
                            selection: None,
                            label: None,
                            aria: Vec::new(),
                            placement: None,
                        });
                    }
                    let Some(credential) = credentials.get_mut(&overlay.id) else {
                        continue;
                    };
                    let input = credential.input.clone();
                    if credential.form != *form {
                        form_element.append_child(&input).ok();
                        credential.form = form.clone();
                    }
                    if credential.purpose != Some(*purpose) {
                        if let Some(old) = credential.purpose
                            && old.input_mode().is_some()
                        {
                            input.remove_attribute("inputmode").ok();
                        }
                        for (name, value) in overlay_map::credential_attributes(*purpose) {
                            input.set_attribute(name, value).ok();
                        }
                        credential.purpose = Some(*purpose);
                    }
                    if input.value() != value.as_ref() {
                        input.set_value(value);
                    }
                    credential.value = value.to_string();
                    input.set_disabled(*disabled);
                    // A label of its own when no accessibility node names it (R44 writes
                    // the node's name otherwise).
                    let own_label = label.clone().filter(|_| overlay.a11y_node.is_none());
                    if credential.label != own_label {
                        match &own_label {
                            Some(label) => input.set_attribute("aria-label", label).ok(),
                            None if credential.aria.iter().all(|(n, _)| *n != "aria-label") => {
                                input.remove_attribute("aria-label").ok()
                            }
                            None => None,
                        };
                        credential.label = own_label;
                    }
                    if credential.placement.as_ref() != Some(&placement) {
                        place(&input, &placement);
                        credential.placement = Some(placement);
                    }
                    // The selection only where the input is the focus, as a field's caret
                    // shows only there; email inputs have no selection to set.
                    let selection = (selection.start as u32, selection.end as u32);
                    if overlay.focused
                        && has_selection(*purpose)
                        && current_selection(&input) != Some(selection)
                    {
                        input.set_selection_range(selection.0, selection.1).ok();
                    }
                    credential.selection = Some(selection);
                }
            }
        }
        credentials.retain(|id, credential| {
            let keep = seen_credentials.contains(id);
            if !keep {
                credential.input.remove();
            }
            keep
        });
        // A form leaves the page with its last field, as a single-page app's sign-in does
        // once it has signed in, which password managers take as its submission.
        forms.retain(|_, form| {
            let keep = form.child_element_count() > 0;
            if !keep {
                form.remove();
            }
            keep
        });
        for (name, host) in hosts.iter_mut() {
            if !seen_hosts.contains(name) && host.placement.is_some() {
                host.wrapper
                    .style()
                    .set_property("visibility", "hidden")
                    .ok();
                host.placement = None;
            }
        }
        state.overlays = overlays;
    }

    fn create_form(&self, name: &str) -> Option<web_sys::HtmlFormElement> {
        let form: web_sys::HtmlFormElement =
            self.document.create_element("form").ok()?.unchecked_into();
        form.set_attribute("data-gpui-form", name).ok();
        form.set_attribute("autocomplete", "on").ok();
        form.set_attribute("method", "post").ok();
        form.set_attribute("novalidate", "").ok();
        self.root.append_child(&form).ok()?;
        Some(form)
    }

    fn create_input(&self, id: DomOverlayId) -> Option<web_sys::HtmlInputElement> {
        let input: web_sys::HtmlInputElement =
            self.document.create_element("input").ok()?.unchecked_into();
        input.set_id(&element_id(id));
        input.set_attribute("data-gpui-credential", "").ok();
        // GPUI's focus order moves between fields; the page's tab order has no say.
        input.set_attribute("tabindex", "-1").ok();
        Some(input)
    }

    /// Puts each registered element in its host's wrapper (a registration between frames).
    pub(crate) fn attach_hosts(&self) {
        let state = self.state.borrow();
        for (name, host) in &state.hosts {
            attach(name, &host.wrapper);
        }
    }

    /// The overlay an event's target is in, with its kind: an input or a host.
    pub(crate) fn overlay_of(&self, target: &web_sys::EventTarget) -> Option<(DomOverlayId, bool)> {
        let element: &web_sys::Element = target.dyn_ref()?;
        if !self.root.contains(Some(element)) {
            return None;
        }
        let state = self.state.borrow();
        if let Some((id, _)) = state
            .credentials
            .iter()
            .find(|(_, credential)| credential.input.is_same_node(Some(element)))
        {
            return Some((*id, true));
        }
        state
            .hosts
            .values()
            .find(|host| host.wrapper.contains(Some(element)))
            .map(|host| (host.id, false))
    }

    /// The input of the credential field GPUI has focused, if any.
    pub(crate) fn focused_input(&self) -> Option<web_sys::HtmlInputElement> {
        let state = self.state.borrow();
        let overlay = state.overlays.iter().find(|overlay| {
            overlay.focused && matches!(overlay.kind, DomOverlayKind::Credential { .. })
        })?;
        state
            .credentials
            .get(&overlay.id)
            .map(|credential| credential.input.clone())
    }

    /// The wrapper of the host GPUI has focused, with the element registered in it.
    pub(crate) fn focused_host(&self) -> Option<(web_sys::HtmlElement, Option<web_sys::Element>)> {
        let state = self.state.borrow();
        let overlay = state.overlays.iter().find(|overlay| {
            overlay.focused && matches!(overlay.kind, DomOverlayKind::Host { .. })
        })?;
        let DomOverlayKind::Host { name } = &overlay.kind else {
            return None;
        };
        let host = state.hosts.get(name)?;
        Some((host.wrapper.clone(), dom_host::registered(name)))
    }

    /// Whether GPUI has the credential field `id` focused.
    pub(crate) fn is_focused(&self, id: DomOverlayId) -> bool {
        self.state
            .borrow()
            .overlays
            .iter()
            .any(|overlay| overlay.id == id && overlay.focused)
    }

    /// Records what a credential field's input now holds, as reported to GPUI.
    pub(crate) fn reported(&self, id: DomOverlayId) -> Option<CredentialInput> {
        let mut state = self.state.borrow_mut();
        let purpose = state
            .overlays
            .iter()
            .find_map(|overlay| match &overlay.kind {
                DomOverlayKind::Credential { purpose, .. } if overlay.id == id => Some(*purpose),
                _ => None,
            })?;
        let credential = state.credentials.get_mut(&id)?;
        let value = credential.input.value();
        let end = value.encode_utf16().count() as u32;
        let selection = if has_selection(purpose) {
            current_selection(&credential.input).unwrap_or((end, end))
        } else {
            (end, end)
        };
        if credential.value == value && credential.selection == Some(selection) {
            return None;
        }
        credential.value = value.clone();
        credential.selection = Some(selection);
        Some(CredentialInput {
            value,
            selection: selection.0 as usize..selection.1 as usize,
        })
    }

    /// The elements under accessibility nodes (`aria-owns`) and the nodes a credential
    /// field's input stands in for (R44).
    pub(crate) fn a11y_owners(&self) -> (HashMap<NodeId, Vec<String>>, HashSet<NodeId>) {
        let state = self.state.borrow();
        let mut owners: HashMap<NodeId, Vec<String>> = HashMap::new();
        let mut stand_ins = HashSet::new();
        for overlay in &state.overlays {
            let Some(node) = overlay.a11y_node.map(NodeId) else {
                continue;
            };
            let present = match &overlay.kind {
                DomOverlayKind::Credential { .. } => {
                    stand_ins.insert(node);
                    state.credentials.contains_key(&overlay.id)
                }
                DomOverlayKind::Host { name } => state.hosts.contains_key(name),
            };
            if present {
                owners.entry(node).or_default().push(element_id(overlay.id));
            }
        }
        (owners, stand_ins)
    }

    /// Gives each credential field's input the ARIA of the node it stands in for (R44).
    pub(crate) fn describe_inputs(&self, node: impl Fn(NodeId) -> Option<accesskit::Node>) {
        let mut state = self.state.borrow_mut();
        let OverlayState {
            overlays,
            credentials,
            ..
        } = &mut *state;
        for overlay in overlays.iter() {
            let Some(credential) = credentials.get_mut(&overlay.id) else {
                continue;
            };
            let aria = overlay
                .a11y_node
                .and_then(|id| node(NodeId(id)))
                .map(|node| crate::a11y_map::field_attributes(&node, true))
                .unwrap_or_default()
                .into_iter()
                // The input says itself whether it is required or disabled.
                .filter(|(name, _)| *name != "aria-multiline")
                .collect::<Vec<_>>();
            if aria == credential.aria {
                continue;
            }
            let (set, remove) = crate::a11y_map::attribute_changes(&credential.aria, &aria);
            for name in remove {
                if name == "aria-label" && credential.label.is_some() {
                    continue;
                }
                credential.input.remove_attribute(name).ok();
            }
            for (name, value) in set {
                credential.input.set_attribute(name, value).ok();
            }
            credential.aria = aria;
        }
    }
}

fn attach(name: &str, wrapper: &web_sys::HtmlElement) {
    if let Some(element) = dom_host::registered(name)
        && element.parent_element().as_ref() != Some(wrapper.as_ref())
    {
        wrapper.append_child(&element).ok();
    }
}

fn place(element: &web_sys::HtmlElement, placement: &Placement) {
    let style = element.style();
    let bounds = placement.bounds;
    for (property, value) in [
        ("left", bounds.origin.x),
        ("top", bounds.origin.y),
        ("width", bounds.size.width),
        ("height", bounds.size.height),
    ] {
        style
            .set_property(property, &format!("{}px", f32::from(value)))
            .ok();
    }
    match &placement.clip {
        Clip::None => {
            style.remove_property("clip-path").ok();
            style.set_property("visibility", "visible").ok();
        }
        Clip::Hidden => {
            style.remove_property("clip-path").ok();
            style.set_property("visibility", "hidden").ok();
        }
        Clip::Path(path) => {
            style.set_property("clip-path", path).ok();
            style.set_property("visibility", "visible").ok();
        }
    }
    if placement.opacity < 1. {
        style
            .set_property("opacity", &placement.opacity.to_string())
            .ok();
    } else {
        style.remove_property("opacity").ok();
    }
}

/// Whether an input of `purpose` has a selection scripts can read and set: an email
/// input has none.
fn has_selection(purpose: CredentialPurpose) -> bool {
    purpose.input_type() != "email"
}

fn current_selection(input: &web_sys::HtmlInputElement) -> Option<(u32, u32)> {
    let start = input.selection_start().ok().flatten()?;
    let end = input.selection_end().ok().flatten().unwrap_or(start);
    Some((start, end))
}

impl WebWindowInner {
    /// The layer's listeners: focus and changes in credential fields' inputs, their
    /// pastes, forms' submissions (a single-page app's form goes nowhere), the wheel over
    /// DOM hosts, and the selection in an input.
    pub(crate) fn register_overlay_listeners(self: &Rc<Self>) -> Vec<EventListenerHandle> {
        let root: web_sys::EventTarget = self.overlays.root().clone().into();
        let mut handles = Vec::new();

        let this = Rc::clone(self);
        handles.push(EventListenerHandle::add(
            &root,
            "focusin",
            move |event: JsValue| {
                let event: web_sys::Event = event.unchecked_into();
                if this.overlays.moving_focus.get() {
                    return;
                }
                if let Some((id, _)) = event
                    .target()
                    .and_then(|target| this.overlays.overlay_of(&target))
                {
                    this.overlays.emit(DomOverlayEvent::Focus(id));
                }
            },
        ));

        let this = Rc::clone(self);
        handles.push(EventListenerHandle::add(
            &root,
            "input",
            move |event: JsValue| {
                let event: web_sys::Event = event.unchecked_into();
                let Some((id, true)) = event
                    .target()
                    .and_then(|target| this.overlays.overlay_of(&target))
                else {
                    return;
                };
                if let Some(input) = this.overlays.reported(id) {
                    this.overlays.emit(DomOverlayEvent::Input { id, input });
                }
            },
        ));

        // A paste into the field GPUI has focused goes to its text input, as from the
        // textarea; into another, the input takes it and reports it.
        let this = Rc::clone(self);
        handles.push(EventListenerHandle::add(
            &root,
            "paste",
            move |event: JsValue| {
                let event: web_sys::ClipboardEvent = event.unchecked_into();
                let Some((id, true)) = event
                    .target()
                    .and_then(|target| this.overlays.overlay_of(&target))
                else {
                    return;
                };
                if !this.overlays.is_focused(id) {
                    return;
                }
                let Some(text) = event
                    .clipboard_data()
                    .and_then(|data| data.get_data("text/plain").ok())
                    .filter(|text| !text.is_empty())
                else {
                    return;
                };
                let pasted = this.with_input_handler(|handler| {
                    handler.paste(gpui::ClipboardItem::new_string(text));
                });
                if pasted.is_some() {
                    event.prevent_default();
                }
            },
        ));

        handles.push(EventListenerHandle::add(
            &root,
            "submit",
            move |event: JsValue| {
                let event: web_sys::Event = event.unchecked_into();
                event.prevent_default();
            },
        ));

        let this = Rc::clone(self);
        handles.push(EventListenerHandle::add(
            &root,
            "wheel",
            move |event: JsValue| {
                let event: web_sys::WheelEvent = event.unchecked_into();
                let mouse_event: &web_sys::MouseEvent = event.as_ref();
                let event_ref: &web_sys::Event = event.as_ref();
                if event_ref.default_prevented()
                    || event
                        .target()
                        .and_then(|target| this.overlays.overlay_of(&target))
                        .is_none()
                {
                    return;
                }
                let canvas = this.canvas.get_bounding_client_rect();
                let position = gpui::point(
                    gpui::px((f64::from(mouse_event.client_x()) - canvas.left()) as f32),
                    gpui::px((f64::from(mouse_event.client_y()) - canvas.top()) as f32),
                );
                let _ = this.dispatch_wheel(&event, position);
            },
        ));

        // The caret or selection moved in an input (a click, a drag, the input's own
        // keys): GPUI's field follows.
        if let Some(document) = self.browser_window.document() {
            let this = Rc::clone(self);
            handles.push(EventListenerHandle::add(
                document.as_ref(),
                "selectionchange",
                move |_event: JsValue| {
                    let Some(active) = this
                        .browser_window
                        .document()
                        .and_then(|document| document.active_element())
                    else {
                        return;
                    };
                    let Some((id, true)) = this.overlays.overlay_of(active.as_ref()) else {
                        return;
                    };
                    if let Some(input) = this.overlays.reported(id) {
                        this.overlays.emit(DomOverlayEvent::Input { id, input });
                    }
                },
            ));
        }
        handles
    }
}
