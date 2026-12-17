//! Accessibility support, provided by [AccessKit][accesskit].
//!
//! There are user-facing guide-level docs [here](crate::_accessibility).
//!
//! ## Architecture
//!
//! ```text
//!                              ┌────────────────────────────────┐   ┌─────────────────────┐
//!                           ┌─▶│ AccessKit Adapter (MacOS)      │◀─▶│ MacOS System APIs   │
//!                           │  └────────────────────────────────┘   └─────────────────────┘
//!                           │
//! ┌──────┐   ┌───────────┐  │  ┌────────────────────────────────┐   ┌─────────────────────┐
//! │ GPUI │◀─▶│ AccessKit │◀─┼─▶│ AccessKit Adapter (Windows)    │◀─▶│ Windows System APIs │
//! └──────┘   └───────────┘  │  └────────────────────────────────┘   └─────────────────────┘
//!                           │
//!                           │  ┌────────────────────────────────┐   ┌─────────────────────┐
//!                           └─▶│ AccessKit Adapter (Linux)      │◀─▶│ dbus                │
//!                              └────────────────────────────────┘   └─────────────────────┘
//! ```
//!
//! In order for GPUI apps to be usable for people using assistive technology,
//! we must do a few things:
//! - Inform the system when the UI changes meaningfully. This includes:
//!   - Reporting new/removed/changed UI elements
//!   - *Not* reporting irrelevant UI changes, e.g. an invisible `div()` being
//!     added.
//!   - Reporting the appearance and capabilities of each UI element. For example:
//!     - What does this piece of text say?
//!     - How far along is this progress bar?
//!     - Can this node be focused?
//!     - Can this node have a value directly assigned? (e.g. a slider)
//! - Allowing the system to interact with the UI by dispatching actions to
//!   nodes. Note that AccessKit has its own [`Action`] type, which is not the
//!   [`crate::Action`] trait.
//! - Activate and deactivate accessibility features when requested by the
//!   system.
//!
//! Activating and deactivating at the right time is trivial, so I won't go into
//! detail here. The other two are almost orthogonal in implementation.
//!
//! The state for both lives in the [`A11y`] struct in this module.
//!
//! ### Reporting UI changes
//!
//! Every frame, we build a [`TreeUpdate`] and send it to the platform-specific
//! adapter. A [`TreeUpdate`] is a representation of a subset of the UI tree.
//! When the adapter receives the update, it diffs it against the previous
//! update, and calls platform-specific APIs to inform screen readers about the
//! changes. Nodes may have been created, destroyed, or updated.
//!
//! Each node has an ID, and this ID *should* be stable across frames. If a
//! node's ID changes, then, from AccessKit's point of view, it is a different
//! node.
//!
//! We derive the node ID from the [`GlobalElementId`] in
//! [`GlobalElementId::accesskit_node_id`]. Nodes without [`GlobalElementId`]s
//! cannot produce an AccessKit [`NodeId`], and so are not included in the
//! accessibility tree. We try to warn when using accessibility APIs on
//! [`div()`] without setting an ID.
//!
//! This all happens in [`Drawable::prepaint`]. The [`A11y`] struct maintains a
//! stack of nodes during prepainting, which we can use to calculate the
//! [`NodeId`]s, and record parent-child relationships. Once all [`Element`]s in
//! a frame have been prepainted, we send the resulting [`TreeUpdate`] object to
//! the adapter and the screen reader can announce the changes.
//!
//! #### Cached views
//!
//! A cached view ([`AnyView::cached`]) whose prepaint and paint a frame reuses
//! runs neither, so prepaint also records, in order, what it does to the tree
//! ([`A11yRecord`]): each node as it was finished, its bounds and focus handle,
//! names, relations and active descendant claims. A frame that reuses a view's
//! prepaint replays that range of the last frame's records under the node that
//! is current, as if the view had prepainted again, and records it anew for the
//! next frame (Astryx patch R15's addition). Focus and active descendants are
//! worked out again from the window's focus; relations, names from contents and
//! text nodes are resolved when the frame's tree is finished, as for any node.
//!
//! #### Synthetic children
//!
//! Additionally, some nodes can register "synthetic children" using
//! [`Element::a11y_synthetic_children`]. Normally, one accesskit node is pushed
//! for every [`Element`] with a role and id. However, sometimes a single
//! element may want to produce many accesskit nodes. These extra nodes are
//! referred to as "synthetic children" of the element providing a non-default
//! [`Element::a11y_synthetic_children`] implementation.
//!
//! The user is provided a builder-style API using [`A11ySubtreeBuilder`], which
//! allows them to create push nodes that are children of the current node, as
//! well as modify the current node itself.
//!
//! GPUI calls this callback *after* prepainting (and just before popping the
//! corresponding element), since this step may need prepaint information to be
//! available. In the future, we may want to add prepaint information more
//! generally to [`Element::write_a11y_info`], but for now that's not necessary.
//!
//! ### Responding to actions
//!
//! On adapter creation, we provide a callback to the adapter, which can be used
//! to dispatch actions. This callback forwards to [`A11y::action_listeners`], a
//! mapping from [`NodeId`]s to action handlers (basically just `Box<dyn
//! Fn()>`).
//!
//! This is populated in:
//! - [`Window::on_a11y_action`], which is called by:
//! - [`Interactivity::paint`], which is called by:
//! - [`StatefulInteractiveElement::on_a11y_action`], which is a public-facing API
//!
//! These are cleared at the start of a frame, and re-populated during painting;
//! a cached view whose paint a frame reuses moves its listeners over from the
//! frame before.
//!
//! [`NodeId`]: accesskit::NodeId

use crate::*;

pub(crate) mod debug;
mod text;

use crate::{App, Bounds, FocusId, Pixels, SharedString, Window};
use accesskit::{Action, NodeId, TreeUpdate};
use gpui_util::collections::{FxHashMap, FxHashSet};
use smallvec::SmallVec;
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

/// The fixed AccessKit node ID used for the root of every window's a11y tree.
pub(crate) const ROOT_NODE_ID: NodeId = NodeId(0);

/// A listener for an accessibility action on a specific node.
pub(crate) type A11yActionListener =
    Box<dyn FnMut(Option<&accesskit::ActionData>, &mut Window, &mut App) + 'static>;

/// A frame's action listeners in paint order: the node, the action, and the listener, which
/// is out while it runs and once a later frame that reuses its paint has taken it.
pub(crate) type A11yActionListeners = Vec<(NodeId, Action, Option<A11yActionListener>)>;

/// What prepaint did to the accessibility tree, recorded in order so that a frame that
/// reuses a cached view's prepaint rebuilds the view's part of the tree (Astryx patch R15's
/// addition). Each records a call of the builder; replaying a range makes those calls again.
pub(crate) enum A11yRecord {
    /// A node was pushed and became the current node.
    Open(NodeId),
    /// The current node was finished, as it is here, children and all.
    Close(NodeId, accesskit::Node),
    /// A leaf (a synthetic child) was added to the current node.
    Leaf(NodeId, accesskit::Node),
    /// Where a node's element is, for the `Click` action.
    Bounds(NodeId, Bounds<Pixels>),
    /// A node's element tracks this focus handle; the node is focused while it is.
    Focusable(NodeId, FocusId),
    /// A node claims to be the active descendant of a focused ancestor.
    ActiveDescendant(NodeId),
    /// A node is the active descendant of the element tracking this handle while it is
    /// focused (Astryx patch R13).
    ActiveDescendantOf(NodeId, FocusId),
    /// A name relations refer to (Astryx patch R15).
    Name(SharedString, NodeId),
    /// A relation by name (Astryx patches R15, R31).
    Relation(NodeId, A11yRelation, SmallVec<[SharedString; 2]>),
    /// Where a node came from, for the debug dump.
    #[cfg(debug_assertions)]
    Info(NodeId, debug::NodeDebugInfo),
}

/// Per-window accessibility state.
///
/// Manages the AccessKit tree that is built each frame and the mappings
/// needed to dispatch incoming action requests back to the right elements.
/// A relation between accessibility nodes that names its targets (Astryx patches R15,
/// R31).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum A11yRelation {
    /// `aria-controls`.
    Controls,
    /// `aria-labelledby`: the targets' text names the owner.
    LabelledBy,
    /// `aria-describedby`: the targets' text describes the owner.
    DescribedBy,
}

pub(crate) struct A11y {
    /// How far a kept view's replay moved by a scroll moves the nodes it replays, and the
    /// window's scale (Astryx patch R75; `Window::reuse_prepaint_moved`).
    pub(crate) replay_shift: Option<(crate::Point<Pixels>, f32)>,
    /// Whether accessibility has been [forcibly disabled] for this window.
    ///
    /// [forcibly disabled]: crate::Application::new_inaccessible
    force_disabled: bool,
    /// Whether a11y features have been requested by the system.
    ///
    /// Updated by AccessKit using callbacks provided to the adapter. Can change
    /// halfway through a frame.
    active_flag: Arc<AtomicBool>,
    /// Whether a11y features are active for *this specific frame*.
    ///
    /// At the start of each frame, we load [`Self::active_flag`] (using
    /// [`Self::sync_active_flag`]) and use this to determine whether we
    /// should construct a [`TreeUpdate`] for this frame. It's important that
    /// this value is stable within a frame, because the builder API exposed by
    /// this type maintains a stack of nodes and each must be pushed and popped
    /// exactly once.
    ///
    /// At the end of the frame, we re-call [`Self::sync_active_flag`] to
    /// determine whether we should actually send the finished [`TreeUpdate`].
    active_this_frame: bool,
    pub(crate) nodes: A11yNodeBuilder,
    pub(crate) focus_ids: FxHashMap<NodeId, FocusId>,
    pub(crate) node_bounds: FxHashMap<NodeId, Bounds<Pixels>>,
    /// The action listeners the last frame painted (this frame's, while it paints).
    pub(crate) action_listeners: A11yActionListeners,
    /// The frame before's, while a frame is drawn, for the cached views whose paint it
    /// reuses.
    previous_action_listeners: A11yActionListeners,
    /// The window's title, used to label the root node so assistive
    /// technology can tell windows apart.
    window_title: Option<SharedString>,
    /// The focus id we most recently reported as having no accessibility node,
    /// used to log at most once per focus change rather than every frame.
    last_focus_without_node: Option<FocusId>,
    /// Retains the last tree update (and, in debug builds, per-node provenance)
    /// so it can be dumped via [`crate::Window::debug_a11y_tree_json`].
    debug: debug::A11yDebug,
    /// Maps a view's [`EntityId`] to its `Render` type name
    #[cfg(debug_assertions)]
    pub(crate) view_type_names: FxHashMap<EntityId, &'static str>,
}

impl A11y {
    pub(crate) fn new(
        active_flag: Arc<AtomicBool>,
        force_disabled: bool,
        window_title: Option<SharedString>,
    ) -> Self {
        Self {
            force_disabled,
            active_flag,
            active_this_frame: false,
            nodes: A11yNodeBuilder::new(),
            focus_ids: FxHashMap::default(),
            node_bounds: FxHashMap::default(),
            replay_shift: None,
            action_listeners: Vec::new(),
            previous_action_listeners: Vec::new(),
            window_title,
            last_focus_without_node: None,
            debug: debug::A11yDebug::default(),
            #[cfg(debug_assertions)]
            view_type_names: FxHashMap::default(),
        }
    }

    /// Logs (once per focus change) that the focused element is not exposed to
    /// assistive technology because it has no accessibility node. When this
    /// happens, screen readers fall back to announcing the whole window instead
    /// of the focused element. The fix is to give the element both an
    /// `.id(...)` and a `.role(...)`.
    pub(crate) fn note_focus_without_node(&mut self, focus_id: FocusId, reason: &str) {
        if self.last_focus_without_node != Some(focus_id) {
            self.last_focus_without_node = Some(focus_id);
            log::info!(
                "a11y: focused element ({focus_id:?}) has no accessibility node \
                 ({reason}); assistive technology will announce the whole window \
                 instead. Give it both an `.id(...)` and a `.role(...)` to expose it."
            );
        }
    }

    pub(crate) fn set_window_title(&mut self, title: impl Into<SharedString>) {
        self.window_title = Some(title.into());
    }

    /// Ensures that [`Self::is_active`] returns up to date information.
    ///
    /// See the docs for [`Self::active_flag`] and [`Self::active_this_frame`]
    /// for more commentary.
    pub(crate) fn sync_active_flag(&mut self) {
        self.active_this_frame = self.is_enabled() && self.active_flag.load(Ordering::SeqCst);
    }

    pub(crate) fn is_enabled(&self) -> bool {
        !self.force_disabled
    }

    pub(crate) fn is_active(&self) -> bool {
        self.active_this_frame
    }

    pub(crate) fn set_focusable(&mut self, node_id: NodeId, focus_id: FocusId) {
        self.focus_ids.insert(node_id, focus_id);
        self.nodes
            .records
            .push(A11yRecord::Focusable(node_id, focus_id));
    }

    /// Where a node's element is, for the `Click` action.
    pub(crate) fn set_node_bounds(&mut self, node_id: NodeId, bounds: Bounds<Pixels>) {
        self.node_bounds.insert(node_id, bounds);
        self.nodes.records.push(A11yRecord::Bounds(node_id, bounds));
    }

    /// Report `node_id` as the currently-focused node, if it is present in the
    /// tree.
    ///
    /// Must only be called once per frame.
    pub(crate) fn set_focus(&mut self, node_id: NodeId) {
        // A focused node must have been registered as focusable this frame.
        if !self.focus_ids.contains_key(&node_id) {
            if cfg!(debug_assertions) {
                panic!("set_focus called for a node that was not registered with set_focusable");
            } else {
                log::warn!(
                    "a11y: set_focus called for a node that was not registered with \
                     set_focusable ({node_id:?})"
                );
            }
        }
        if self.nodes.has_node(node_id) {
            // The focused element is properly exposed; reset the dedup so a
            // later focus on a node-less element logs again.
            self.last_focus_without_node = None;
            self.nodes.set_focus(node_id);
        } else {
            // The element registered a focus handle and an id, but never got a
            // node because it has no role.
            if let Some(focus_id) = self.focus_ids.get(&node_id).copied() {
                self.note_focus_without_node(focus_id, "it has an id but no role");
            }
        }
    }

    pub(crate) fn set_active_descendant(&mut self, node_id: NodeId) {
        self.nodes
            .records
            .push(A11yRecord::ActiveDescendant(node_id));
        // The active descendant must be a descendant of the focused container,
        // not the focused node itself.
        if self.nodes.node_is_focused(node_id) {
            if cfg!(debug_assertions) {
                panic!("set_active_descendant called on the focused node");
            } else {
                log::warn!("a11y: set_active_descendant called on the focused node ({node_id:?})");
            }
            return;
        }
        if self.nodes.has_node(node_id) && self.nodes.focus_is_ancestor_of_current() {
            self.nodes.set_active_descendant(node_id);
        }
    }

    /// Astryx patch R13: `node_id` is the active descendant of the element tracking
    /// `owner` while it is focused; `focus` is the window's focus.
    pub(crate) fn set_active_descendant_of(
        &mut self,
        node_id: NodeId,
        owner: FocusId,
        focus: Option<FocusId>,
    ) {
        self.nodes
            .records
            .push(A11yRecord::ActiveDescendantOf(node_id, owner));
        if focus == Some(owner) {
            self.set_active_descendant_of_focused(node_id);
        }
    }

    /// Astryx patch R13: an active descendant named by the focused element's
    /// handle rather than found under it, such as an option in a popup layer
    /// that its combobox keeps focus outside of. It needs a focused node.
    pub(crate) fn set_active_descendant_of_focused(&mut self, node_id: NodeId) {
        if self.nodes.node_is_focused(node_id) || self.nodes.focus.is_none() {
            return;
        }
        if self.nodes.has_node(node_id) {
            self.nodes.set_active_descendant(node_id);
        }
    }

    /// Clear per-frame state and push the root node to start a new frame.
    pub(crate) fn begin_frame(&mut self) {
        self.focus_ids.clear();
        self.node_bounds.clear();
        std::mem::swap(
            &mut self.action_listeners,
            &mut self.previous_action_listeners,
        );
        self.action_listeners.clear();
        self.nodes.begin_frame(self.window_title.as_ref());
    }

    /// Where this frame's prepaint records stand, for a cached view's prepaint range.
    pub(crate) fn record_index(&self) -> usize {
        self.nodes.records.len()
    }

    /// Where this frame's action listeners stand, for a cached view's paint range.
    pub(crate) fn action_index(&self) -> usize {
        self.action_listeners.len()
    }

    /// Registers a listener for an action on a node, while a screen reader is attached.
    pub(crate) fn add_action_listener(
        &mut self,
        node_id: NodeId,
        action: Action,
        listener: A11yActionListener,
    ) {
        if self.active_this_frame {
            self.action_listeners
                .push((node_id, action, Some(listener)));
        }
    }

    /// Rebuilds what `range` of the last frame's prepaint records built, for a cached view
    /// whose prepaint this frame reuses: its nodes under the current node, with their
    /// bounds, focus handles, names and relations, and focus and active descendants worked
    /// out from `focus`, the window's focus now (Astryx patch R15's addition).
    pub(crate) fn reuse_prepaint(&mut self, range: Range<usize>, focus: Option<FocusId>) {
        if !self.active_this_frame {
            return;
        }
        let previous = std::mem::take(&mut self.nodes.previous_records);
        if let Some(records) = previous.get(range) {
            self.replay(records, focus);
        }
        self.nodes.previous_records = previous;
    }

    fn replay(&mut self, records: &[A11yRecord], focus: Option<FocusId>) {
        // The nodes this replay opened that are still open.
        let mut open = 0usize;
        // How deep inside a node that could not be pushed again (its id was taken this
        // frame), which is skipped with everything in it, as a fresh prepaint skips it.
        let mut skipping = 0usize;
        let mut skipped: SmallVec<[NodeId; 2]> = SmallVec::new();
        for record in records {
            if skipping > 0 {
                match record {
                    A11yRecord::Open(_) => skipping += 1,
                    A11yRecord::Close(..) => skipping -= 1,
                    _ => {}
                }
                continue;
            }
            match record {
                A11yRecord::Open(id) => {
                    // A stand-in until the node closes, finished as it was.
                    if self.nodes.push(*id, accesskit::Node::default()) {
                        open += 1;
                    } else {
                        skipped.push(*id);
                        skipping = 1;
                    }
                }
                A11yRecord::Close(id, node) => {
                    if open == 0 {
                        continue;
                    }
                    debug_assert_eq!(
                        self.nodes.ids_stack.last(),
                        Some(id),
                        "a replayed node closes where it opened"
                    );
                    let mut node = self.shifted(node);
                    if node.children().iter().any(|child| skipped.contains(child)) {
                        let children: Vec<NodeId> = node
                            .children()
                            .iter()
                            .copied()
                            .filter(|child| !skipped.contains(child))
                            .collect();
                        node.set_children(children);
                    }
                    if let Some(current) = self.nodes.nodes_stack.last_mut() {
                        *current = node;
                    }
                    self.nodes.pop();
                    open -= 1;
                }
                A11yRecord::Leaf(id, node) => {
                    let node = self.shifted(node);
                    if !self.nodes.push_leaf(*id, node) {
                        skipped.push(*id);
                    }
                }
                A11yRecord::Bounds(id, bounds) => {
                    let bounds = match self.replay_shift {
                        Some((delta, _)) => Bounds {
                            origin: bounds.origin + delta,
                            size: bounds.size,
                        },
                        None => *bounds,
                    };
                    self.set_node_bounds(*id, bounds)
                }
                A11yRecord::Focusable(id, focus_id) => {
                    self.set_focusable(*id, *focus_id);
                    if focus == Some(*focus_id) {
                        self.set_focus(*id);
                    }
                }
                A11yRecord::ActiveDescendant(id) => self.set_active_descendant(*id),
                A11yRecord::ActiveDescendantOf(id, owner) => {
                    self.set_active_descendant_of(*id, *owner, focus)
                }
                A11yRecord::Name(name, id) => self.nodes.name_node(name.clone(), *id),
                A11yRecord::Relation(owner, relation, names) => {
                    self.nodes.relate(*owner, *relation, names.clone())
                }
                #[cfg(debug_assertions)]
                A11yRecord::Info(id, info) => self.nodes.record_node_info(*id, info.clone()),
            }
        }
        // A range that ends inside a node it opened closes it, keeping the stack balanced.
        for _ in 0..open {
            self.nodes.pop();
        }
    }

    /// A replayed node, moved where a replay moved by a scroll shows it (Astryx patch R75).
    fn shifted(&self, node: &accesskit::Node) -> accesskit::Node {
        let mut node = node.clone();
        if let Some((delta, scale)) = self.replay_shift
            && let Some(rect) = node.bounds()
        {
            let (dx, dy) = ((delta.x.0 * scale) as f64, (delta.y.0 * scale) as f64);
            node.set_bounds(accesskit::Rect {
                x0: rect.x0 + dx,
                y0: rect.y0 + dy,
                x1: rect.x1 + dx,
                y1: rect.y1 + dy,
            });
        }
        node
    }

    /// Moves the action listeners that `range` of the last frame's paint registered to this
    /// frame, for a cached view whose paint this frame reuses (Astryx patch R15's addition).
    pub(crate) fn reuse_paint(&mut self, range: Range<usize>) {
        if !self.active_this_frame {
            return;
        }
        if let Some(listeners) = self.previous_action_listeners.get_mut(range) {
            self.action_listeners.extend(
                listeners
                    .iter_mut()
                    .map(|(node_id, action, listener)| (*node_id, *action, listener.take())),
            );
        }
    }

    /// Finalize the tree and produce a [`TreeUpdate`] for the platform adapter.
    pub(crate) fn end_frame(
        &mut self,
        frame: debug::FrameDebugInfo,
        text: &crate::text_content::FrameText,
        scale_factor: f32,
    ) -> TreeUpdate {
        let mut update = self.nodes.finalize();
        // Astryx patch R41: names from contents and relations, and text nodes.
        text::apply(&mut update, text, scale_factor);
        // The frame before's records have served the cached views this frame reused.
        self.nodes.previous_records.clear();
        self.previous_action_listeners.clear();
        self.debug.capture(
            &update,
            self.nodes.focus,
            self.nodes.active_descendant,
            self.window_title.as_ref(),
            frame,
        );
        #[cfg(debug_assertions)]
        self.debug.capture_node_info(&self.nodes.node_info);
        update
    }

    pub(crate) fn debug_tree_json(&self) -> Option<String> {
        self.debug.to_json()
    }
}

/// Builder API for synthetic children. See the docs for
/// [`Element::a11y_synthetic_children`].
pub struct A11ySubtreeBuilder<'a> {
    parent_id: NodeId,
    nodes: &'a mut A11yNodeBuilder,
    /// Provenance of the real element whose `a11y_synthetic_children` is
    /// running.
    #[cfg(debug_assertions)]
    creator: debug::NodeCreator,
}

impl<'a> A11ySubtreeBuilder<'a> {
    pub(crate) fn new(parent_id: NodeId, nodes: &'a mut A11yNodeBuilder) -> Self {
        Self {
            parent_id,
            nodes,
            #[cfg(debug_assertions)]
            creator: debug::NodeCreator::default(),
        }
    }

    #[cfg(debug_assertions)]
    pub(crate) fn with_creator(mut self, creator: debug::NodeCreator) -> Self {
        self.creator = creator;
        self
    }

    /// Derive a [`NodeId`] for a synthetic child.
    ///
    /// The generated ID is based on the hash of `key`, as well as the parent's
    /// ID. This means that `key`s must be unique within the same
    /// [`Element::a11y_synthetic_children`] call, but may be duplicated across
    /// different calls.
    pub fn synthetic_node_id(&self, key: impl Hash) -> NodeId {
        let mut hasher = std::hash::DefaultHasher::default();
        self.parent_id.0.hash(&mut hasher);
        key.hash(&mut hasher);
        NodeId(hasher.finish())
    }

    /// Append a synthetic leaf node as a child of this element's node.
    ///
    /// Returns `false` if a node with this id is already present in the tree,
    /// in which case the node is discarded.
    pub fn push_child(&mut self, id: NodeId, node: accesskit::Node) -> bool {
        let pushed = self.nodes.push_leaf(id, node);
        #[cfg(debug_assertions)]
        if pushed {
            self.nodes.record_node_info(
                id,
                debug::NodeDebugInfo {
                    synthetic: true,
                    view: self.creator.view,
                    element_id: self.creator.element_id.clone(),
                    source_location: self.creator.source_location,
                },
            );
        }
        pushed
    }

    /// A mutable reference to the parent node.
    pub fn parent_node(&mut self) -> &mut accesskit::Node {
        self.nodes
            .current_node_mut()
            .expect("A11ySubtreeBuilder exists only while its element's node is on the stack")
    }
}

pub(crate) struct A11yNodeBuilder {
    ids_stack: SmallVec<[NodeId; 16]>,
    nodes_stack: SmallVec<[accesskit::Node; 16]>,
    /// This is the exact type required by accesskit, so we can't just make it a
    /// `FxHashMap<NodeId, Node>` to remove the need for `seen_ids`
    all_nodes: Vec<(NodeId, accesskit::Node)>,
    seen_ids: FxHashSet<NodeId>,
    /// The node that GPUI considers focused. Note that this may be different to
    /// what is reported to accesskit - see [`Self::active_descendant`]
    focus: Option<NodeId>,
    /// If a node calls `.aria_active_descendant()`, AND an ancestor is focused,
    /// override it as the focused node. This supports the "active descendant"
    /// pattern, which allows a focused container to act as if a descendant is
    /// focused.
    active_descendant: Option<NodeId>,
    /// Astryx patch R15: nodes by the name `aria_id` gives them, and the
    /// Relations by name (`aria-controls`, `aria-labelledby`, `aria-describedby`) to
    /// resolve at the end of the frame (Astryx patches R15, R31).
    named: FxHashMap<SharedString, NodeId>,
    controls: Vec<(NodeId, A11yRelation, SmallVec<[SharedString; 2]>)>,
    /// What this frame's prepaint did, in order, for a cached view whose prepaint a later
    /// frame reuses (Astryx patch R15's addition).
    records: Vec<A11yRecord>,
    /// The last frame's, while a frame is drawn: what a reused prepaint range indexes.
    previous_records: Vec<A11yRecord>,
    #[cfg(debug_assertions)]
    node_info: FxHashMap<NodeId, debug::NodeDebugInfo>,
}

impl A11yNodeBuilder {
    fn new() -> Self {
        Self {
            ids_stack: SmallVec::new(),
            nodes_stack: SmallVec::new(),
            all_nodes: Vec::new(),
            seen_ids: FxHashSet::default(),
            focus: None,
            active_descendant: None,
            named: FxHashMap::default(),
            controls: Vec::new(),
            records: Vec::new(),
            previous_records: Vec::new(),
            #[cfg(debug_assertions)]
            node_info: FxHashMap::default(),
        }
    }

    /// Records provenance for a node already pushed this frame. Debug builds only.
    #[cfg(debug_assertions)]
    pub(crate) fn record_node_info(&mut self, id: NodeId, info: debug::NodeDebugInfo) {
        self.records.push(A11yRecord::Info(id, info.clone()));
        self.node_info.insert(id, info);
    }

    #[must_use]
    fn can_push(&mut self, id: NodeId) -> bool {
        debug_assert!(!self.ids_stack.is_empty(), "node pushed before push_root");

        if !self.seen_ids.insert(id) {
            debug_assert!(
                false,
                "Duplicate a11y node id: {id:?}. In a release build, this node would be silently discarded from the a11y tree."
            );
            return false;
        }

        true
    }

    /// Push a new node onto the stack. It becomes a child of the current
    /// top-of-stack node.
    ///
    /// Returns `true` if the node was successfully pushed.
    pub(crate) fn push(&mut self, id: NodeId, node: accesskit::Node) -> bool {
        if !self.can_push(id) {
            return false;
        }

        if let Some(parent) = self.nodes_stack.last_mut() {
            parent.push_child(id);
        }
        self.ids_stack.push(id);
        self.nodes_stack.push(node);
        self.records.push(A11yRecord::Open(id));
        true
    }

    /// Add a leaf node as a child of the current top-of-stack node, without
    /// pushing it onto the stack. Semantically equivalent to a [`Self::push`]
    /// followed by a [`Self::pop`].
    ///
    /// Returns `true` if the node was successfully pushed.
    pub(crate) fn push_leaf(&mut self, id: NodeId, node: accesskit::Node) -> bool {
        if !self.can_push(id) {
            return false;
        }

        if let Some(parent) = self.nodes_stack.last_mut() {
            parent.push_child(id);
        }
        self.records.push(A11yRecord::Leaf(id, node.clone()));
        self.all_nodes.push((id, node));
        true
    }

    pub(crate) fn current_node_mut(&mut self) -> Option<&mut accesskit::Node> {
        self.nodes_stack.last_mut()
    }

    /// Pop the current node off the stack and finalize it into the all_nodes
    /// list.
    pub(crate) fn pop(&mut self) {
        debug_assert!(self.ids_stack.len() > 1, "pop would remove the root node");

        if let (Some(id), Some(node)) = (self.ids_stack.pop(), self.nodes_stack.pop()) {
            self.records.push(A11yRecord::Close(id, node.clone()));
            self.all_nodes.push((id, node));
        }
    }

    /// Push the root node to start a new frame.
    fn begin_frame(&mut self, window_title: Option<&SharedString>) {
        std::mem::swap(&mut self.records, &mut self.previous_records);
        self.records.clear();
        self.all_nodes.clear();
        self.ids_stack.clear();
        self.nodes_stack.clear();
        self.seen_ids.clear();
        self.named.clear();
        self.controls.clear();
        #[cfg(debug_assertions)]
        self.node_info.clear();
        let mut root_node = accesskit::Node::new(accesskit::Role::Window);
        if let Some(title) = window_title {
            root_node.set_label(title.to_string());
        }

        self.ids_stack.push(ROOT_NODE_ID);
        self.nodes_stack.push(root_node);
        self.focus = None;
        self.active_descendant = None;
    }

    /// Astryx patch R15: gives `id` a name relations can refer to.
    pub(crate) fn name_node(&mut self, name: SharedString, id: NodeId) {
        self.records.push(A11yRecord::Name(name.clone(), id));
        self.named.insert(name, id);
    }

    /// Astryx patches R15 and R31: `owner` relates to the nodes named `names`.
    pub(crate) fn relate(
        &mut self,
        owner: NodeId,
        relation: A11yRelation,
        names: SmallVec<[SharedString; 2]>,
    ) {
        self.records
            .push(A11yRecord::Relation(owner, relation, names.clone()));
        self.controls.push((owner, relation, names));
    }

    /// Astryx patch R15: sets each pending relation on its owner, with the
    /// named nodes this frame built.
    fn resolve_relations(&mut self) {
        let controls = std::mem::take(&mut self.controls);
        for (owner, relation, names) in controls {
            let ids: Vec<NodeId> = names
                .iter()
                .filter_map(|name| self.named.get(name).copied())
                .filter(|id| self.has_node(*id))
                .collect();
            if ids.is_empty() {
                continue;
            }
            if let Some((_, node)) = self.all_nodes.iter_mut().find(|(id, _)| *id == owner) {
                match relation {
                    A11yRelation::Controls => node.set_controls(ids),
                    A11yRelation::LabelledBy => node.set_labelled_by(ids),
                    A11yRelation::DescribedBy => node.set_described_by(ids),
                }
            }
        }
        self.named.clear();
    }

    /// Returns whether a node with the given ID has been pushed in this frame.
    pub(crate) fn has_node(&self, id: NodeId) -> bool {
        id == ROOT_NODE_ID || self.seen_ids.contains(&id)
    }

    /// Returns whether `id` is the node currently reported as focused.
    pub(crate) fn node_is_focused(&self, id: NodeId) -> bool {
        self.focus == Some(id)
    }

    pub(crate) fn focus_is_ancestor_of_current(&self) -> bool {
        let Some(focus) = self.focus else {
            return false;
        };

        // The current node is on top of the stack; everything below it is an
        // ancestor.
        let ancestor_count = self.ids_stack.len().saturating_sub(1);
        self.ids_stack[..ancestor_count].contains(&focus)
    }

    pub(crate) fn set_active_descendant(&mut self, id: NodeId) {
        if self
            .active_descendant
            .is_some_and(|existing| existing != id)
        {
            if cfg!(debug_assertions) {
                panic!("active descendant claimed by multiple nodes in one frame");
            } else {
                log::warn!(
                    "a11y: multiple nodes claimed the active descendant this frame; \
                     using last-wins ({id:?})"
                );
            }
        }
        self.active_descendant = Some(id);
    }

    pub(crate) fn set_focus(&mut self, id: NodeId) {
        if self.focus.is_some() {
            if cfg!(debug_assertions) {
                panic!("set_focus called more than once in a single frame");
            } else {
                log::warn!(
                    "a11y: set_focus called more than once in a single frame; \
                     using last-wins ({id:?})"
                );
            }
        }
        self.focus = Some(id);
    }

    fn finalize(&mut self) -> TreeUpdate {
        // Stack should contain only the root node
        debug_assert_eq!(self.ids_stack.len(), 1);
        debug_assert_eq!(self.ids_stack[0], ROOT_NODE_ID);

        if self.ids_stack.len() != 1 {
            log::error!(
                "a11y: Stack imbalance at end of frame: expected 1 (root), got {}. \
                 Some elements may have pushed without popping.",
                self.ids_stack.len()
            );
        }

        // Pop remaining nodes (should just be the root).
        while !self.ids_stack.is_empty() {
            if let (Some(id), Some(node)) = (self.ids_stack.pop(), self.nodes_stack.pop()) {
                self.all_nodes.push((id, node));
            }
        }
        self.resolve_relations();

        // Astryx patch R44: the focused node names its active descendant, as
        // `aria-activedescendant` does, so an adapter that keeps the platform's focus on the
        // focused element (the web's, whose DOM focus stays on the element that takes the
        // keys) finds the element and its descendant; AccessKit's consumers read it the same.
        if let (Some(container), Some(descendant)) = (self.focus, self.active_descendant)
            && container != descendant
            && self.has_node(descendant)
            && let Some((_, node)) = self.all_nodes.iter_mut().find(|(id, _)| *id == container)
        {
            node.set_active_descendant(descendant);
        }

        let focus = match self.active_descendant {
            Some(id) if self.has_node(id) => id,
            Some(id) => {
                if cfg!(debug_assertions) {
                    panic!("active_descendant set to {id:?}, which is not in the tree");
                } else {
                    log::warn!("active_descendant set to {id:?}, which is not in the tree");
                    self.focus.unwrap_or(ROOT_NODE_ID)
                }
            }

            _ => self.focus.unwrap_or(ROOT_NODE_ID),
        };

        let nodes = std::mem::take(&mut self.all_nodes);
        let update = TreeUpdate {
            nodes,
            tree: Some(accesskit::Tree::new(ROOT_NODE_ID)),
            tree_id: accesskit::TreeId::ROOT,
            focus,
        };

        Self::repair_tree_update(update)
    }

    /// Accesskit panics on invalid [`TreeUpdate`]s. This function defensively
    /// checks invariants that accesskit panics on, and tries to fix them.
    fn repair_tree_update(mut update: TreeUpdate) -> TreeUpdate {
        let node_ids: FxHashSet<NodeId> = update.nodes.iter().map(|(id, _)| *id).collect();

        // Focus must point to a node in the tree.
        if !node_ids.contains(&update.focus) {
            log::error!(
                "a11y: Focused node {:?} is not in the tree ({} nodes). \
                 Falling back to root. This is a bug in the a11y tree builder.",
                update.focus,
                update.nodes.len()
            );
            update.focus = ROOT_NODE_ID;
        }

        // Every child reference must point to a node in the update.
        for (id, node) in &mut update.nodes {
            let has_invalid_child = node
                .children()
                .iter()
                .any(|child_id| !node_ids.contains(child_id));
            if has_invalid_child {
                let children = node.children();
                let invalid_count = children
                    .iter()
                    .filter(|child_id| !node_ids.contains(child_id))
                    .count();
                log::error!(
                    "a11y: Node {:?} references {} children not present in the tree. \
                     Stripping invalid child references.",
                    id,
                    invalid_count
                );
                let valid: Vec<NodeId> = children
                    .iter()
                    .copied()
                    .filter(|child_id| node_ids.contains(child_id))
                    .collect();
                node.set_children(valid);
            }
        }

        update
    }
}

#[cfg(test)]
mod tests {
    // Import specific items rather than glob-importing `super`, which would pull
    // in gpui's own `test` attribute macro and shadow the standard one.
    use super::{A11y, A11yNodeBuilder, ROOT_NODE_ID};
    use crate::FocusId;
    use accesskit::{NodeId, Role};
    use std::sync::{Arc, atomic::AtomicBool};

    fn test_node() -> accesskit::Node {
        accesskit::Node::new(Role::GenericContainer)
    }

    fn new_builder() -> A11yNodeBuilder {
        let mut builder = A11yNodeBuilder::new();
        builder.begin_frame(None);
        builder
    }

    fn new_a11y() -> A11y {
        let mut a11y = A11y::new(Arc::new(AtomicBool::new(true)), false, None);
        a11y.begin_frame();
        a11y
    }

    #[test]
    fn accessibility_enabled_is_independent_of_activation() {
        for force_disabled in [false, true] {
            for active in [false, true] {
                let mut a11y = A11y::new(Arc::new(AtomicBool::new(active)), force_disabled, None);
                a11y.sync_active_flag();

                assert_eq!(a11y.is_enabled(), !force_disabled);
                assert_eq!(a11y.is_active(), !force_disabled && active);
            }
        }
    }

    /// Astryx patch R15: `aria-controls` names nodes by their `aria_id`,
    /// wherever they come in the frame; unknown names are skipped.
    #[test]
    fn controls_resolve_names_at_the_end_of_the_frame() {
        let mut builder = new_builder();
        let button = NodeId(1);
        let (first, second) = (NodeId(2), NodeId(3));
        assert!(builder.push(button, test_node()));
        builder.relate(
            button,
            super::A11yRelation::Controls,
            ["a".into(), "missing".into(), "b".into()]
                .into_iter()
                .collect(),
        );
        builder.pop();
        for (id, name) in [(first, "a"), (second, "b")] {
            assert!(builder.push(id, test_node()));
            builder.name_node(name.into(), id);
            builder.pop();
        }
        let update = builder.finalize();
        let node = |id| {
            update
                .nodes
                .iter()
                .find(|(n, _)| *n == id)
                .map(|(_, node)| node)
                .unwrap()
        };
        assert_eq!(node(button).controls(), [first, second]);
        assert!(node(first).controls().is_empty());

        // A new frame forgets the names.
        let mut builder = new_builder();
        assert!(builder.push(button, test_node()));
        builder.relate(
            button,
            super::A11yRelation::Controls,
            ["a".into()].into_iter().collect(),
        );
        builder.pop();
        let update = builder.finalize();
        assert!(
            update
                .nodes
                .iter()
                .all(|(_, node)| node.controls().is_empty())
        );
    }

    #[test]
    fn active_descendant_honored_when_container_focused() {
        let mut builder = new_builder();
        let container = NodeId(1);
        let item = NodeId(2);

        assert!(builder.push(container, test_node()));
        builder.set_focus(container);
        assert!(builder.push(item, test_node()));

        // The item is on top of the stack; the focused container is its
        // ancestor, so the claim is honored.
        assert!(builder.focus_is_ancestor_of_current());
        builder.set_active_descendant(item);

        builder.pop(); // item
        builder.pop(); // container
        let update = builder.finalize();
        assert_eq!(update.focus, item);
    }

    // Astryx patch R44: the focused node names its active descendant, as
    // `aria-activedescendant` does, for an adapter that keeps the focus on it.
    #[test]
    fn the_focused_node_names_its_active_descendant() {
        let mut builder = new_builder();
        let (container, item) = (NodeId(1), NodeId(2));
        assert!(builder.push(container, test_node()));
        builder.set_focus(container);
        assert!(builder.push(item, test_node()));
        builder.set_active_descendant(item);
        builder.pop();
        builder.pop();
        let update = builder.finalize();
        assert_eq!(update.focus, item);
        let node = |id| {
            update
                .nodes
                .iter()
                .find(|(own, _)| *own == id)
                .map(|(_, node)| node)
                .unwrap()
        };
        assert_eq!(node(container).active_descendant(), Some(item));
        assert_eq!(node(item).active_descendant(), None);

        // Without one, nothing names it.
        let mut builder = new_builder();
        assert!(builder.push(container, test_node()));
        builder.set_focus(container);
        builder.pop();
        let update = builder.finalize();
        assert!(
            update
                .nodes
                .iter()
                .all(|(_, node)| node.active_descendant().is_none())
        );
    }

    #[test]
    fn active_descendant_honored_for_deep_descendant() {
        let mut builder = new_builder();
        let container = NodeId(1);
        let group = NodeId(2);
        let item = NodeId(3);

        assert!(builder.push(container, test_node()));
        builder.set_focus(container);
        assert!(builder.push(group, test_node()));
        assert!(builder.push(item, test_node()));

        // The item is a grandchild of the focused container; depth doesn't
        // matter, the focused ancestor is still on the stack.
        assert!(builder.focus_is_ancestor_of_current());
        builder.set_active_descendant(item);

        builder.pop(); // item
        builder.pop(); // group
        builder.pop(); // container
        let update = builder.finalize();
        assert_eq!(update.focus, item);
    }

    #[test]
    fn active_descendant_ignored_when_focus_in_other_subtree() {
        let mut builder = new_builder();
        let focused_container = NodeId(1);
        let focused_leaf = NodeId(2);
        let other_container = NodeId(3);
        let other_item = NodeId(4);

        // First subtree holds real focus.
        assert!(builder.push(focused_container, test_node()));
        assert!(builder.push(focused_leaf, test_node()));
        builder.set_focus(focused_leaf);
        builder.pop(); // focused_leaf
        builder.pop(); // focused_container

        // Second subtree: its item would claim the active descendant, but the
        // focus is not on any of its ancestors, so the gate rejects it.
        assert!(builder.push(other_container, test_node()));
        assert!(builder.push(other_item, test_node()));
        assert!(!builder.focus_is_ancestor_of_current());
        builder.pop(); // other_item
        builder.pop(); // other_container

        let update = builder.finalize();
        assert_eq!(update.focus, focused_leaf);
    }

    #[test]
    fn active_descendant_ignored_when_nothing_focused() {
        let mut builder = new_builder();
        let container = NodeId(1);
        let item = NodeId(2);

        assert!(builder.push(container, test_node()));
        assert!(builder.push(item, test_node()));

        // Nothing is focused (focus defaults to the root window node), so the
        // gate rejects the claim.
        assert!(!builder.focus_is_ancestor_of_current());
        builder.pop();
        builder.pop();

        let update = builder.finalize();
        assert_eq!(update.focus, ROOT_NODE_ID);
    }

    #[test]
    fn regular_focus_used_when_no_active_descendant() {
        let mut builder = new_builder();
        let focused = NodeId(1);

        assert!(builder.push(focused, test_node()));
        builder.set_focus(focused);
        builder.pop();

        let update = builder.finalize();
        assert_eq!(update.focus, focused);
    }

    #[test]
    fn focus_is_ancestor_excludes_self_and_non_ancestors() {
        let mut builder = new_builder();
        let container = NodeId(1);
        let item = NodeId(2);

        assert!(builder.push(container, test_node()));
        builder.set_focus(container);

        // With the focused container itself on top, it is not its own (strict)
        // ancestor, so the gate is false.
        assert!(!builder.focus_is_ancestor_of_current());

        assert!(builder.push(item, test_node()));
        // Now the focused container is a strict ancestor of the item on top.
        assert!(builder.focus_is_ancestor_of_current());

        builder.pop();
        builder.pop();
    }

    // The double-claim guard panics only in debug builds; in release it falls
    // back to last-wins with a warning.
    #[test]
    #[cfg_attr(
        debug_assertions,
        should_panic(expected = "active descendant claimed by multiple nodes")
    )]
    fn multiple_active_descendant_claims_panic_in_debug() {
        let mut builder = new_builder();
        builder.set_active_descendant(NodeId(1));
        builder.set_active_descendant(NodeId(2));
    }

    // Setting focus twice in one frame means two elements both claimed window
    // focus; that panics in debug and falls back to last-wins in release.
    #[test]
    #[cfg_attr(
        debug_assertions,
        should_panic(expected = "set_focus called more than once")
    )]
    fn setting_focus_twice_panics_in_debug() {
        let mut builder = new_builder();
        builder.set_focus(NodeId(1));
        builder.set_focus(NodeId(2));
    }

    // Focusing a node that was never registered as focusable is a bug: panic in
    // debug, warn in release.
    #[test]
    #[cfg_attr(
        debug_assertions,
        should_panic(expected = "was not registered with set_focusable")
    )]
    fn set_focus_without_set_focusable() {
        let mut a11y = new_a11y();
        let node = NodeId(1);
        assert!(a11y.nodes.push(node, test_node()));
        // set_focusable was never called for `node`.
        a11y.set_focus(node);
    }

    // Astryx patch R13: a node outside the focused one (a popup's option)
    // becomes the reported focus while the focused node exists.
    #[test]
    fn active_descendant_of_focused_outside_it() {
        let mut a11y = new_a11y();
        let combobox = NodeId(1);
        let option = NodeId(2);
        assert!(a11y.nodes.push(combobox, test_node()));
        a11y.set_focusable(combobox, FocusId::default());
        a11y.set_focus(combobox);
        a11y.nodes.pop();
        assert!(a11y.nodes.push(option, test_node()));
        a11y.set_active_descendant_of_focused(option);
        a11y.nodes.pop();
        assert_eq!(a11y.nodes.active_descendant, Some(option));

        // Without a focused node the claim is ignored.
        let mut a11y = new_a11y();
        assert!(a11y.nodes.push(option, test_node()));
        a11y.set_active_descendant_of_focused(option);
        assert_eq!(a11y.nodes.active_descendant, None);
    }

    // The focused node cannot also be its own active descendant: panic in
    // debug, warn in release.
    #[test]
    #[cfg_attr(debug_assertions, should_panic(expected = "on the focused node"))]
    fn set_active_descendant_on_focused_node() {
        let mut a11y = new_a11y();
        let node = NodeId(1);
        assert!(a11y.nodes.push(node, test_node()));
        a11y.set_focusable(node, FocusId::default());
        a11y.set_focus(node);
        a11y.set_active_descendant(node);
    }

    // Two sibling children of a focused container both claim the active
    // descendant (both pass the focus gate). The second claim is a bug: panic
    // in debug, last-wins + warn in release.
    #[test]
    #[cfg_attr(
        debug_assertions,
        should_panic(expected = "active descendant claimed by multiple nodes")
    )]
    fn two_siblings_claiming_active_descendant() {
        let mut a11y = new_a11y();
        let container = NodeId(1);
        let first = NodeId(2);
        let second = NodeId(3);

        assert!(a11y.nodes.push(container, test_node()));
        a11y.set_focusable(container, FocusId::default());
        a11y.set_focus(container);

        assert!(a11y.nodes.push(first, test_node()));
        a11y.set_active_descendant(first);
        a11y.nodes.pop(); // first

        assert!(a11y.nodes.push(second, test_node()));
        a11y.set_active_descendant(second);
        a11y.nodes.pop(); // second

        a11y.nodes.pop(); // container
    }

    // Astryx patch R15 addition: a frame that reuses a cached view's prepaint replays the
    // range of records the view's prepaint left in the last frame, under the node current
    // now, with focus worked out again; the replay is recorded for the next frame in turn.
    #[test]
    fn a_replayed_range_rebuilds_its_nodes_under_the_current_node() {
        let (outer, panel, button, leaf, hint, other) = (
            NodeId(1),
            NodeId(2),
            NodeId(3),
            NodeId(4),
            NodeId(5),
            NodeId(6),
        );
        let focus_id = FocusId::default();
        let bounds = crate::Bounds::new(
            crate::point(crate::px(1.), crate::px(2.)),
            crate::size(crate::px(3.), crate::px(4.)),
        );
        let mut a11y = A11y::new(Arc::new(AtomicBool::new(true)), false, None);
        a11y.sync_active_flag();
        let hint_named = |a11y: &mut A11y| {
            assert!(a11y.nodes.push(hint, test_node()));
            a11y.nodes.name_node("hint".into(), hint);
            a11y.nodes.pop();
        };

        // The frame that builds the view inside `outer`.
        a11y.begin_frame();
        assert!(a11y.nodes.push(outer, test_node()));
        let start = a11y.record_index();
        a11y.set_node_bounds(panel, bounds);
        assert!(a11y.nodes.push(panel, test_node()));
        a11y.set_focusable(panel, focus_id);
        a11y.nodes.relate(
            panel,
            super::A11yRelation::DescribedBy,
            ["hint".into()].into_iter().collect(),
        );
        assert!(a11y.nodes.push(button, accesskit::Node::new(Role::Button)));
        assert!(
            a11y.nodes
                .push_leaf(leaf, accesskit::Node::new(Role::Label))
        );
        a11y.nodes.pop();
        a11y.nodes.pop();
        let mut range = start..a11y.record_index();
        a11y.nodes.pop();
        hint_named(&mut a11y);
        let built = a11y.end_frame(Default::default(), &Default::default(), 1.0);
        let node = |update: &accesskit::TreeUpdate, id| {
            update
                .nodes
                .iter()
                .find(|(own, _)| *own == id)
                .map(|(_, node)| node.clone())
                .unwrap_or_else(|| panic!("no node {id:?}"))
        };
        assert_eq!(node(&built, panel).described_by(), [hint]);

        // Two frames that reuse it, the view now inside `other` and focused.
        for _ in 0..2 {
            a11y.begin_frame();
            assert!(a11y.nodes.push(other, test_node()));
            let start = a11y.record_index();
            a11y.reuse_prepaint(range.clone(), Some(focus_id));
            range = start..a11y.record_index();
            a11y.nodes.pop();
            hint_named(&mut a11y);
            let reused = a11y.end_frame(Default::default(), &Default::default(), 1.0);
            assert_eq!(node(&reused, other).children(), [panel]);
            for id in [panel, button, leaf] {
                assert_eq!(
                    node(&reused, id),
                    node(&built, id),
                    "{id:?} as it was built"
                );
            }
            assert_eq!(reused.focus, panel, "focused by its handle");
            assert_eq!(a11y.node_bounds.get(&panel), Some(&bounds));
            assert_eq!(a11y.focus_ids.get(&panel), Some(&focus_id));
        }
    }

    // Node A is focused; node C (a child of the unfocused node B) claims the
    // active descendant. The final tree must still report A as focused.
    #[test]
    fn active_descendant_in_unfocused_subtree_keeps_real_focus() {
        let mut a11y = new_a11y();
        let a = NodeId(1);
        let b = NodeId(2);
        let c = NodeId(3);

        assert!(a11y.nodes.push(a, test_node()));
        a11y.set_focusable(a, FocusId::default());
        a11y.set_focus(a);
        a11y.nodes.pop(); // a

        assert!(a11y.nodes.push(b, test_node()));
        assert!(a11y.nodes.push(c, test_node()));
        a11y.set_active_descendant(c);
        a11y.nodes.pop(); // c
        a11y.nodes.pop(); // b

        let update = a11y.end_frame(Default::default(), &Default::default(), 1.0);
        assert_eq!(update.focus, a);
    }
}
