//! Screen readers on the web (Astryx patch R44).
//!
//! GPUI draws into a canvas, which a screen reader sees as one blank image. This module
//! mirrors the AccessKit tree GPUI builds each frame (`window/a11y.rs`) into a hidden DOM
//! subtree laid over the canvas: an element per node with its ARIA role, name, description,
//! states, value, relations and live region, its text, at the node's bounds, so the browser
//! gives assistive technology a real accessibility tree with highlights and touch
//! exploration in the right places. Each update writes only what changed: a node equal to
//! the one written, at the same place, is left alone.
//!
//! Focus goes both ways. The element of GPUI's focused node takes the browser's focus (the
//! container of an active descendant keeps it, pointing at the descendant with
//! `aria-activedescendant`), except in a text field, whose keys the hidden textarea IMEs
//! edit takes (`ime_mirror`), described as that field. A screen reader's focus on an
//! element, or its click (a double tap, Enter in browse mode), comes back to GPUI as
//! AccessKit's `Focus` and `Click` actions. Keys pressed on a mirrored element reach GPUI
//! as they do from the textarea (`events.rs`).
//!
//! The mapping itself is `a11y_map`, which has no DOM and is tested natively.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use accesskit::{Action, ActionRequest, Node, NodeId, TreeId, TreeUpdate};
use gpui::A11yCallbacks;
use gpui_util::collections::{FxHashMap, FxHashSet};
use wasm_bindgen::{JsCast, JsValue};

use crate::a11y_map::{self, CssRect, Mirrored};
use crate::events::EventListenerHandle;
use crate::window::WebWindowInner;

/// The `id` of the mirror's root element.
pub(crate) const ROOT_ID: &str = "gpui-a11y";

pub(crate) struct A11yMirror {
    document: web_sys::Document,
    root: web_sys::HtmlElement,
    callbacks: RefCell<Option<A11yCallbacks>>,
    state: RefCell<MirrorState>,
    /// Set while the mirror moves the browser's focus itself, so that its focus listener
    /// doesn't report the move back to GPUI.
    pub(crate) moving_focus: Cell<bool>,
}

#[derive(Default)]
struct MirrorState {
    nodes: FxHashMap<NodeId, Node>,
    root: Option<NodeId>,
    focus: Option<NodeId>,
    scale_factor: f64,
    elements: FxHashMap<NodeId, Mirror>,
    /// The tree's shape may have changed since the last rewrite (a node is new, a node's
    /// children or the root changed), so what the root reaches is worked out again. While
    /// it has not (a scroll's frames: the same nodes, moved), the root reaches what it
    /// reached and nothing goes, and the pass over every node is spared.
    reshaped: bool,
    /// The nodes that name an active descendant, so that the focus's owner is found among
    /// them rather than among every node (`focus_target`, after every update).
    claims: FxHashSet<NodeId>,
    /// The elements outside the mirror that belong under a node (`aria-owns`): platform
    /// elements shown at its bounds (Astryx patches R45 and R46).
    owners: HashMap<NodeId, Vec<String>>,
    /// The nodes a credential field's real `<input>` stands in for (R45).
    stand_ins: HashSet<NodeId>,
}

/// A node as written.
struct Mirror {
    element: web_sys::HtmlElement,
    text: Option<web_sys::Text>,
    mirrored: Mirrored,
    rect: Option<CssRect>,
    /// Where it is in the canvas, in CSS pixels: its children are placed from here.
    origin: (f64, f64),
    parent_origin: (f64, f64),
    node: Node,
    owns: Vec<String>,
    stand_in: bool,
    /// The children last written into it, in order (Astryx patch R75: when they are the same
    /// elements in the same order, they are not checked against the DOM again).
    children: Vec<NodeId>,
}

impl A11yMirror {
    pub(crate) fn new(
        document: &web_sys::Document,
        body: &web_sys::HtmlElement,
    ) -> anyhow::Result<Self> {
        let root: web_sys::HtmlElement = document
            .create_element("div")
            .map_err(|error| anyhow::anyhow!("Failed to create the accessibility root: {error:?}"))?
            .unchecked_into();
        root.set_id(ROOT_ID);
        root.set_class_name("gpui-a11y");
        body.append_child(&root).map_err(|error| {
            anyhow::anyhow!("Failed to append the accessibility root: {error:?}")
        })?;
        Ok(Self {
            document: document.clone(),
            root,
            callbacks: RefCell::new(None),
            state: RefCell::new(MirrorState {
                scale_factor: 1.,
                ..Default::default()
            }),
            moving_focus: Cell::new(false),
        })
    }

    pub(crate) fn root(&self) -> &web_sys::HtmlElement {
        &self.root
    }

    pub(crate) fn remove(&self) {
        self.root.remove();
    }

    /// Takes GPUI's callbacks and activates at once: a browser doesn't say whether a screen
    /// reader is running, so the mirror is always there (`Application::new_inaccessible`
    /// leaves it out). The first tree comes with the next frame.
    pub(crate) fn init(&self, callbacks: A11yCallbacks, scale_factor: f64) {
        let initial = (callbacks.activation)();
        *self.callbacks.borrow_mut() = Some(callbacks);
        if let Some(update) = initial {
            self.update(update, scale_factor);
        }
    }

    /// Asks GPUI for `action` on `target`, as a screen reader does.
    pub(crate) fn request(&self, action: Action, target: NodeId) {
        if let Some(callbacks) = self.callbacks.borrow().as_ref() {
            (callbacks.action)(ActionRequest {
                action,
                target_tree: TreeId::ROOT,
                target_node: target,
                data: None,
            });
        }
    }

    /// The node an element of the mirror (or inside one) stands for.
    pub(crate) fn node_of(&self, target: &web_sys::EventTarget) -> Option<NodeId> {
        let element: &web_sys::Element = target.dyn_ref()?;
        let element = element
            .closest(&format!("[id^=\"{}\"]", a11y_map::ID_PREFIX))
            .ok()??;
        if !self.root.contains(Some(&element)) {
            return None;
        }
        a11y_map::node_id_of(&element.id())
    }

    pub(crate) fn node(&self, id: NodeId) -> Option<Node> {
        self.state.borrow().nodes.get(&id).cloned()
    }

    pub(crate) fn supports(&self, id: NodeId, action: Action) -> bool {
        self.state
            .borrow()
            .nodes
            .get(&id)
            .is_some_and(|node| node.supports_action(action))
    }

    /// The node whose element takes the browser's focus, with its element: the owner of
    /// the tree's focus (`a11y_map::focus_owner`), or none when the window itself has it.
    pub(crate) fn focus_target(&self) -> Option<(NodeId, web_sys::HtmlElement, Node)> {
        let state = self.state.borrow();
        let focus = state.focus?;
        if Some(focus) == state.root {
            return None;
        }
        let owner = a11y_map::focus_owner(
            focus,
            state
                .claims
                .iter()
                .filter_map(|id| state.nodes.get_key_value(id)),
        );
        let element = state.elements.get(&owner)?.element.clone();
        let node = state.nodes.get(&owner)?.clone();
        Some((owner, element, node))
    }

    /// Sets the elements outside the mirror that belong under nodes, and the nodes a
    /// credential field stands in for (Astryx patches R45 and R46), rewriting the nodes
    /// whose owned elements changed.
    pub(crate) fn set_overlays(
        &self,
        owners: HashMap<NodeId, Vec<String>>,
        stand_ins: HashSet<NodeId>,
    ) {
        {
            let mut state = self.state.borrow_mut();
            if state.owners == owners && state.stand_ins == stand_ins {
                return;
            }
            state.owners = owners;
            state.stand_ins = stand_ins;
        }
        self.rewrite();
    }

    /// Applies a tree update: AccessKit's semantics (a node in the update replaces the one
    /// with its id; the rest stay), with what is no longer under the root removed.
    pub(crate) fn update(&self, update: TreeUpdate, scale_factor: f64) {
        {
            let mut state = self.state.borrow_mut();
            let state = &mut *state;
            if let Some(tree) = &update.tree {
                state.reshaped |= state.root != Some(tree.root);
                state.root = Some(tree.root);
            }
            state.scale_factor = scale_factor;
            state.reshaped |= a11y_map::merge(&mut state.nodes, &mut state.claims, update.nodes);
            state.focus = Some(update.focus);
        }
        self.rewrite();
    }

    fn rewrite(&self) {
        let mut state = self.state.borrow_mut();
        let Some(root) = state.root else {
            return;
        };
        let MirrorState {
            nodes,
            elements,
            owners,
            stand_ins,
            scale_factor,
            reshaped,
            claims,
            ..
        } = &mut *state;

        // What the root reaches; the rest goes. Unless the shape changed, that is what it
        // was after the last rewrite: every node kept, and every element.
        if std::mem::take(reshaped) {
            let reachable = a11y_map::reachable(root, nodes);
            nodes.retain(|id, _| reachable.contains(id));
            claims.retain(|id| reachable.contains(id));
            elements.retain(|id, mirror| {
                let keep = reachable.contains(id) && *id != root;
                if !keep {
                    mirror.element.remove();
                }
                keep
            });
        }

        let nodes: &FxHashMap<NodeId, Node> = nodes;
        let mut writer = Writer {
            document: &self.document,
            root: self.root.as_ref(),
            nodes,
            elements,
            owners,
            stand_ins,
            scale_factor: *scale_factor,
        };
        let children = nodes.get(&root).map_or(&[][..], |node| node.children());
        writer.write_children(children, None, (0., 0.), false);
    }
}

struct Writer<'a> {
    document: &'a web_sys::Document,
    /// The mirror's root element, where the tree root's children go.
    root: &'a web_sys::Element,
    nodes: &'a FxHashMap<NodeId, Node>,
    elements: &'a mut FxHashMap<NodeId, Mirror>,
    owners: &'a HashMap<NodeId, Vec<String>>,
    stand_ins: &'a HashSet<NodeId>,
    scale_factor: f64,
}

impl<'a> Writer<'a> {
    /// Writes `children` in order into `parent`'s element (the mirror's root for none),
    /// after its text. `in_order`: they are the children last written there, after the same
    /// text, so a child whose element was kept is in its place already (Astryx patch R75),
    /// and no element is read: the DOM is asked only where a child may have to move.
    fn write_children(
        &mut self,
        children: &'a [NodeId],
        parent: Option<NodeId>,
        origin: (f64, f64),
        mut in_order: bool,
    ) {
        // The child written last (none: the parent's text, if any, comes first).
        let mut previous: Option<NodeId> = None;
        for &child in children {
            let Some(fresh) = self.write(child, origin) else {
                in_order = false;
                continue;
            };
            in_order &= !fresh;
            if !in_order && let Some(element) = self.element_of(child) {
                let element: web_sys::Node = element.into();
                let expected = match previous.and_then(|previous| self.element_of(previous)) {
                    Some(previous) => previous.next_sibling(),
                    None => match parent {
                        None => self.root.first_child(),
                        Some(parent) => match self.elements.get(&parent) {
                            Some(Mirror {
                                text: Some(text), ..
                            }) => text.next_sibling(),
                            Some(mirror) => mirror.element.first_child(),
                            None => None,
                        },
                    },
                };
                if expected.as_ref() != Some(&element) {
                    match parent {
                        None => self.root.insert_before(&element, expected.as_ref()).ok(),
                        Some(parent) => self.elements.get(&parent).and_then(|mirror| {
                            mirror
                                .element
                                .insert_before(&element, expected.as_ref())
                                .ok()
                        }),
                    };
                }
            }
            previous = Some(child);
        }
    }

    /// Node `id`'s element, as written.
    fn element_of(&self, id: NodeId) -> Option<web_sys::HtmlElement> {
        self.elements.get(&id).map(|mirror| mirror.element.clone())
    }

    /// Whether node `id`'s element shows `node` already but for where it is: the same node
    /// but for its bounds, at the same place in its parent (to a millionth of a pixel), so a
    /// move of its parent moved it (Astryx patch R75: a kept view's replay moved by a
    /// scroll). Its record then takes the new place, and its element stays as it is.
    fn moved_with_parent(
        &mut self,
        id: NodeId,
        node: &Node,
        owns: &[String],
        stand_in: bool,
        absolute: Option<CssRect>,
        parent_origin: (f64, f64),
    ) -> bool {
        let Some(mirror) = self.elements.get_mut(&id) else {
            return false;
        };
        let (Some(was), Some(now), Some(absolute), Some(rect)) =
            (mirror.node.bounds(), node.bounds(), absolute, mirror.rect)
        else {
            return false;
        };
        let relative = absolute.relative_to(parent_origin);
        let close = |a: f64, b: f64| (a - b).abs() < 1e-6;
        if mirror.owns != owns
            || mirror.stand_in != stand_in
            || !close(relative.left, rect.left)
            || !close(relative.top, rect.top)
            || !close(relative.width, rect.width)
            || !close(relative.height, rect.height)
        {
            return false;
        }
        mirror.node.set_bounds(now);
        if mirror.node != *node {
            mirror.node.set_bounds(was);
            return false;
        }
        mirror.origin = (absolute.left, absolute.top);
        mirror.parent_origin = parent_origin;
        true
    }

    /// Writes node `id` where its parent is at `parent_origin`, and returns whether its
    /// element is a new one.
    fn write(&mut self, id: NodeId, parent_origin: (f64, f64)) -> Option<bool> {
        let nodes = self.nodes;
        let node = nodes.get(&id)?;
        let owners = self.owners;
        let owns = owners.get(&id).map_or(&[][..], Vec::as_slice);
        let stand_in = self.stand_ins.contains(&id);
        let absolute = node
            .bounds()
            .map(|bounds| CssRect::from_bounds(bounds, self.scale_factor));
        let origin = absolute.map_or(parent_origin, |rect| (rect.left, rect.top));
        let unchanged = self.elements.get(&id).is_some_and(|mirror| {
            mirror.node == *node
                && mirror.parent_origin == parent_origin
                && mirror.owns == owns
                && mirror.stand_in == stand_in
        });
        let unchanged =
            unchanged || self.moved_with_parent(id, node, owns, stand_in, absolute, parent_origin);
        let mut fresh = false;
        if !unchanged {
            let mirrored = a11y_map::mirror(node, owns, stand_in);
            let rect = absolute.map(|rect| rect.relative_to(parent_origin));
            if self
                .elements
                .get(&id)
                .is_some_and(|mirror| mirror.mirrored.tag != mirrored.tag)
                && let Some(old) = self.elements.remove(&id)
            {
                // A new tag is a new element; the children move over below.
                old.element.remove();
            }
            if !self.elements.contains_key(&id) {
                fresh = true;
                let element: web_sys::HtmlElement = self
                    .document
                    .create_element(mirrored.tag)
                    .ok()?
                    .unchecked_into();
                element.set_id(&a11y_map::dom_id(id));
                self.elements.insert(
                    id,
                    Mirror {
                        element,
                        text: None,
                        mirrored: Mirrored {
                            tag: mirrored.tag,
                            ..Default::default()
                        },
                        rect: None,
                        origin,
                        parent_origin,
                        node: Node::default(),
                        owns: Vec::new(),
                        stand_in: false,
                        children: Vec::new(),
                    },
                );
            }
            let mirror = self.elements.get_mut(&id)?;
            let element = mirror.element.clone();
            let (set, remove) =
                a11y_map::attribute_changes(&mirror.mirrored.attributes, &mirrored.attributes);
            for name in remove {
                element.remove_attribute(name).ok();
            }
            for (name, value) in set {
                element.set_attribute(name, value).ok();
            }
            if mirrored.focusable != mirror.mirrored.focusable
                || element.get_attribute("tabindex").is_some() != mirrored.focusable
            {
                if mirrored.focusable {
                    element.set_attribute("tabindex", "-1").ok();
                } else {
                    element.remove_attribute("tabindex").ok();
                }
            }
            match (&mirrored.text, &mirror.text) {
                (Some(text), Some(text_node)) => {
                    if text_node.data() != *text {
                        text_node.set_data(text);
                    }
                }
                (Some(text), None) => {
                    let text_node = self.document.create_text_node(text);
                    element
                        .insert_before(&text_node, element.first_child().as_ref())
                        .ok();
                    mirror.text = Some(text_node);
                }
                (None, Some(text_node)) => {
                    element.remove_child(text_node).ok();
                    mirror.text = None;
                }
                (None, None) => {}
            }
            // A node without bounds sits at its parent's origin, its children placed from
            // there.
            let rect = rect.unwrap_or_default();
            if mirror.rect != Some(rect) {
                let style = element.style();
                for (property, value) in [
                    ("left", rect.left),
                    ("top", rect.top),
                    ("width", rect.width),
                    ("height", rect.height),
                ] {
                    style.set_property(property, &format!("{value}px")).ok();
                }
                mirror.rect = Some(rect);
            }
            mirror.mirrored = mirrored;
            mirror.node = node.clone();
            mirror.origin = origin;
            mirror.parent_origin = parent_origin;
            if mirror.owns != owns {
                mirror.owns = owns.to_vec();
            }
            mirror.stand_in = stand_in;
        }
        let children = node.children();
        // Its text and children as written last (a changed node may have rewritten its text).
        let same_children = self.elements.get(&id)?.children == children;
        let in_order = unchanged && same_children;
        self.write_children(children, Some(id), origin, in_order);
        if !same_children && let Some(mirror) = self.elements.get_mut(&id) {
            mirror.children = children.to_vec();
        }
        Some(fresh)
    }
}

impl WebWindowInner {
    /// The mirror's listeners: a screen reader's focus on its elements, and its clicks (a
    /// double tap, Enter in browse mode, `element.click()`), become AccessKit's `Focus` and
    /// `Click` actions. The mirror takes no pointer events, so a mouse never clicks it.
    pub(crate) fn register_a11y_listeners(self: &Rc<Self>) -> Vec<EventListenerHandle> {
        let root: web_sys::EventTarget = self.a11y.root().clone().into();
        let focus = {
            let this = Rc::clone(self);
            EventListenerHandle::add(&root, "focusin", move |event: JsValue| {
                let event: web_sys::Event = event.unchecked_into();
                if this.a11y.moving_focus.get() {
                    return;
                }
                let Some(node) = event.target().and_then(|target| this.a11y.node_of(&target))
                else {
                    return;
                };
                if this.a11y.supports(node, Action::Focus) {
                    this.a11y.request(Action::Focus, node);
                }
            })
        };
        let click = {
            let this = Rc::clone(self);
            EventListenerHandle::add(&root, "click", move |event: JsValue| {
                let event: web_sys::Event = event.unchecked_into();
                let Some(node) = event.target().and_then(|target| this.a11y.node_of(&target))
                else {
                    return;
                };
                event.prevent_default();
                this.a11y.request(Action::Click, node);
            })
        };
        vec![focus, click]
    }

    /// Moves the browser's focus to where GPUI's is, once the current task is done (after
    /// the frame that changed it).
    pub(crate) fn schedule_focus_sync(self: &Rc<Self>) {
        if self.focus_sync_scheduled.replace(true) {
            return;
        }
        let this = Rc::downgrade(self);
        wasm_bindgen_futures::spawn_local(async move {
            if let Some(this) = this.upgrade() {
                this.focus_sync_scheduled.set(false);
                this.sync_focus();
            }
        });
    }

    /// The browser's focus follows GPUI's (Astryx patches R44 to R46): a DOM host GPUI
    /// focused takes it; else a credential field's input; else, for a text field, the
    /// textarea IMEs edit, described as that field; else the mirrored element of GPUI's
    /// focused node; else the textarea, so keys still reach GPUI. Focus elsewhere in the
    /// page is left alone, except in a DOM host GPUI's focus has left.
    fn sync_focus(&self) {
        let Some(document) = self.browser_window.document() else {
            return;
        };
        let active = document.active_element();
        let in_host = active
            .as_ref()
            .and_then(|active| self.overlays.overlay_of(active.as_ref()))
            .is_some_and(|(_, credential)| !credential);
        if !in_host && !self.focus_is_ours(active.as_ref()) {
            return;
        }
        let is_active = |element: &web_sys::Element| {
            active
                .as_ref()
                .is_some_and(|active| element.is_same_node(Some(active.as_ref())))
        };
        let focus = |element: &web_sys::HtmlElement, flag: &Cell<bool>| {
            let options = web_sys::FocusOptions::new();
            options.set_prevent_scroll(true);
            flag.set(true);
            element.focus_with_options(&options).ok();
            flag.set(false);
        };

        if let Some((wrapper, element)) = self.overlays.focused_host() {
            let wrapper_node: &web_sys::Node = wrapper.as_ref();
            if !active
                .as_ref()
                .is_some_and(|active| wrapper_node.contains(Some(active.as_ref())))
            {
                let target = element
                    .and_then(|element| element.dyn_into::<web_sys::HtmlElement>().ok())
                    .unwrap_or(wrapper);
                focus(&target, &self.overlays.moving_focus);
            }
            self.ime_mirror.describe(Vec::new(), None);
            return;
        }
        if let Some(input) = self.overlays.focused_input() {
            if !is_active(input.as_ref()) {
                focus(input.as_ref(), &self.overlays.moving_focus);
            }
            self.ime_mirror.describe(Vec::new(), None);
            return;
        }

        let target = self.a11y.focus_target();
        let text_field = self.text_input_focused.get()
            || target
                .as_ref()
                .is_some_and(|(_, _, node)| a11y_map::is_text_field(node.role()));
        if text_field {
            // The textarea takes the field's keys and is described as the field, over it
            // where no software keyboard can push the page about.
            let attributes = target
                .as_ref()
                .map(|(_, _, node)| a11y_map::field_attributes(node, true))
                .unwrap_or_default();
            let place = if self.touch_input {
                None
            } else {
                target.as_ref().and_then(|(_, _, node)| {
                    let bounds = node.bounds()?;
                    let scale = f64::from(self.state.borrow().scale_factor);
                    let rect = CssRect::from_bounds(bounds, scale);
                    let canvas = self.canvas.get_bounding_client_rect();
                    Some([
                        canvas.left() + rect.left,
                        canvas.top() + rect.top,
                        rect.width,
                        rect.height,
                    ])
                })
            };
            self.ime_mirror.describe(attributes, place);
            // On a touchscreen the textarea is focused within the tap that summons its
            // keyboard, except when a credential field's input GPUI has left still has the
            // focus: its keys must not go on to that field.
            let left_input = active
                .as_ref()
                .and_then(|active| self.overlays.overlay_of(active.as_ref()))
                .is_some_and(|(_, credential)| credential);
            if (!self.touch_input || left_input) && !self.ime_mirror.is_focused() {
                self.suppress_focus_status_events.set(true);
                self.ime_mirror.focus();
                self.suppress_focus_status_events.set(false);
            }
            return;
        }
        self.ime_mirror.describe(Vec::new(), None);
        match target {
            Some((_, element, node)) if node.supports_action(Action::Focus) => {
                if !is_active(element.as_ref()) {
                    focus(&element, &self.a11y.moving_focus);
                }
            }
            _ => {
                if !self.ime_mirror.is_focused() && (active.is_some() || !self.touch_input) {
                    self.suppress_focus_status_events.set(true);
                    self.ime_mirror.focus();
                    self.suppress_focus_status_events.set(false);
                }
            }
        }
    }

    /// Whether the browser's focus is GPUI's to move: on nothing, the page's body, the
    /// canvas, the textarea, a mirrored element or a credential field's input.
    fn focus_is_ours(&self, active: Option<&web_sys::Element>) -> bool {
        let Some(active) = active else {
            return true;
        };
        let body = self
            .browser_window
            .document()
            .and_then(|document| document.body());
        if body.is_some_and(|body| active.is_same_node(Some(body.as_ref()))) {
            return true;
        }
        let canvas: &web_sys::Element = self.canvas.as_ref();
        let ime: &web_sys::Element = self.ime_mirror.event_target().unchecked_ref();
        let root: &web_sys::Node = self.a11y.root().as_ref();
        active.is_same_node(Some(canvas.as_ref()))
            || active.is_same_node(Some(ime.as_ref()))
            || root.contains(Some(active.as_ref()))
            || self
                .overlays
                .overlay_of(active.as_ref())
                .is_some_and(|(_, credential)| credential)
    }
}
