use crate::{
    AnyElement, AnyEntity, AnyWeakEntity, App, AvailableSpace, Bounds, ContentMask, Context,
    Element, ElementId, Entity, EntityId, GlobalElementId, InspectorElementId, IntoElement,
    LayoutId, LineLayoutIndex, PaintIndex, Pixels, Point, PrepaintStateIndex, Render, RenderOnce,
    Size, Style, StyleRefinement, TextStyle, WeakEntity, point, px, size,
};
use crate::{Empty, Window};
use anyhow::Result;
use gpui_util::collections::FxHashSet;
use refineable::Refineable;
use scheduler::Instant;
use std::cell::Cell;
use std::mem;
use std::rc::Rc;
use std::time::Duration;
use std::{
    any::{TypeId, type_name},
    fmt,
    ops::Range,
};

/// A dynamically-typed view handle that can be downcast to a specific `Entity<V>`.
///
/// This is the type-erased counterpart to [`ViewElement`]: it holds an entity plus
/// a function pointer to its render, and is itself a [`View`], so embedding it as an
/// element goes through the same [`ViewElement`] machinery as any other view.
#[derive(Clone, Debug)]
pub struct AnyView {
    entity: AnyEntity,
    render: fn(&AnyView, &mut Window, &mut App) -> AnyElement,
    view_type_name: &'static str,
}

impl<V: Render> From<Entity<V>> for AnyView {
    fn from(value: Entity<V>) -> Self {
        AnyView {
            entity: value.into_any(),
            render: any_view::render::<V>,
            view_type_name: type_name::<V>(),
        }
    }
}

impl AnyView {
    /// Embed this view as a cached [`ViewElement`] laid out at `style`.
    ///
    /// The rendered subtree is recycled from the previous frame unless
    /// [Context::notify] was called on the backing entity since it was rendered
    /// (or [Window::refresh] is called, which ignores caching).
    pub fn cached(self, style: StyleRefinement) -> ViewElement<AnyView> {
        self.into_element().cached(style)
    }

    /// Embed this view as a kept [`ViewElement`]: cached like [`Self::cached`], but laid
    /// out by its content (Astryx patch R68). See [`Entity::kept`].
    pub fn kept(self) -> ViewElement<AnyView> {
        self.into_element().kept()
    }

    /// Convert this to a weak handle.
    pub fn downgrade(&self) -> AnyWeakView {
        AnyWeakView {
            entity: self.entity.downgrade(),
            render: self.render,
            view_type_name: self.view_type_name,
        }
    }

    /// Convert this to a [Entity] of a specific type.
    /// If this handle does not contain a view of the specified type, returns itself in an `Err` variant.
    pub fn downcast<T: 'static>(self) -> Result<Entity<T>, Self> {
        match self.entity.downcast() {
            Ok(entity) => Ok(entity),
            Err(entity) => Err(Self {
                entity,
                render: self.render,
                view_type_name: self.view_type_name,
            }),
        }
    }

    /// Gets the [TypeId] of the underlying view.
    pub fn entity_type(&self) -> TypeId {
        self.entity.entity_type
    }

    /// The [`EntityId`] of this view.
    pub fn entity_id(&self) -> EntityId {
        self.entity.entity_id()
    }
}

impl PartialEq for AnyView {
    fn eq(&self, other: &Self) -> bool {
        self.entity == other.entity
    }
}

impl Eq for AnyView {}

/// `AnyView` is the type-erased [`View`]: its `render` is a function pointer rather
/// than a concrete type, but it participates in the reactive graph exactly like any
/// other view via [`ViewElement`].
impl View for AnyView {
    fn entity_id(&self) -> Option<EntityId> {
        Some(self.entity.entity_id())
    }

    #[cfg(not(gpui_hot_reload))]
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        (self.render)(&self, window, cx)
    }

    // The stored function pointer was captured from the original binary, so it must be looked up
    // in the jump table to reach the patched render.
    #[cfg(gpui_hot_reload)]
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        subsecond::HotFn::current(self.render).call((&self, window, cx))
    }
}

impl<V: 'static + Render> IntoElement for Entity<V> {
    type Element = ViewElement<Entity<V>>;

    fn into_element(self) -> Self::Element {
        ViewElement::with_type_name(self, type_name::<V>())
    }

    #[inline(never)]
    fn into_any_element(self) -> AnyElement {
        self.into_element().into_any()
    }
}

impl IntoElement for AnyView {
    type Element = ViewElement<AnyView>;

    fn into_element(self) -> Self::Element {
        let view_type_name = self.view_type_name;
        ViewElement::with_type_name(self, view_type_name)
    }
}

/// A weak, dynamically-typed view handle.
pub struct AnyWeakView {
    entity: AnyWeakEntity,
    render: fn(&AnyView, &mut Window, &mut App) -> AnyElement,
    view_type_name: &'static str,
}

impl AnyWeakView {
    /// Upgrade to a strong `AnyView` handle, if the view is still alive.
    pub fn upgrade(&self) -> Option<AnyView> {
        let entity = self.entity.upgrade()?;
        Some(AnyView {
            entity,
            render: self.render,
            view_type_name: self.view_type_name,
        })
    }
}

impl<V: 'static + Render> From<WeakEntity<V>> for AnyWeakView {
    fn from(view: WeakEntity<V>) -> Self {
        AnyWeakView {
            entity: view.into(),
            render: any_view::render::<V>,
            view_type_name: type_name::<V>(),
        }
    }
}

impl PartialEq for AnyWeakView {
    fn eq(&self, other: &Self) -> bool {
        self.entity == other.entity
    }
}

impl std::fmt::Debug for AnyWeakView {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AnyWeakView")
            .field("entity_id", &self.entity.entity_id)
            .finish_non_exhaustive()
    }
}

mod any_view {
    use crate::{AnyElement, AnyView, App, IntoElement, Render, Window};

    pub(crate) fn render<V: 'static + Render>(
        view: &AnyView,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        let view = view.clone().downcast::<V>().unwrap();
        // Record the view's Render type name so the accessibility debug dump can
        // attribute nodes to the view that produced them.
        #[cfg(debug_assertions)]
        window
            .a11y
            .view_type_names
            .insert(view.entity_id(), std::any::type_name::<V>());
        view.update(cx, |view, cx| view.render(window, cx).into_any_element())
    }
}

/// A renderable that participates in GPUI's reactive graph — the unifying model
/// behind [`Render`] and [`RenderOnce`].
///
/// When `entity_id()` returns `Some`, that id becomes the view's identity: it gets
/// a unique element-id space (so internal `use_state` / `.id(..)` never collide
/// across siblings) and `cx.notify()` on that entity re-renders only this view's
/// subtree. `None` behaves like a stateless component.
///
/// You rarely implement `View` directly. `Entity<T: Render>` and any `T: RenderOnce`
/// get a blanket impl below; implement it by hand only when a component needs both
/// parent-supplied props *and* a backing entity for identity.
pub trait View: 'static + Sized {
    /// This view's identity, if it has one. A view typically holds the backing
    /// entity as a field and returns its [`EntityId`] here.
    ///
    /// The id becomes this view's [`ElementId`], so two views keyed on the same
    /// entity must not be rendered at the same position in the element tree
    /// (e.g. as siblings under the same parent): their internal element state
    /// (`use_state`, scroll offsets, etc.) would silently collide. Nesting is
    /// fine — the id is scoped by the parent path.
    fn entity_id(&self) -> Option<EntityId>;

    /// Render this view into an element tree, consuming `self`.
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement;
}

/// A stateless component (`RenderOnce`) is a `View` with no identity.
impl<T: RenderOnce> View for T {
    fn entity_id(&self) -> Option<EntityId> {
        None
    }

    #[inline]
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        RenderOnce::render(self, window, cx)
    }
}

/// An entity that renders itself (`Render`) is a `View` keyed on its own id.
impl<T: Render> View for Entity<T> {
    fn entity_id(&self) -> Option<EntityId> {
        Some(Entity::entity_id(self))
    }

    #[inline]
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        self.update(cx, |this, cx| {
            Render::render(this, window, cx).into_any_element()
        })
    }
}

impl<T: Render> Entity<T> {
    /// Embed this entity as a cached [`ViewElement`] laid out at `style`.
    ///
    /// The rendered subtree is reused until the entity is notified (or the
    /// cached bounds / text style change). Caching requires a definite size:
    /// a cached view is laid out from `style` and is *not* measured from its
    /// contents. Use [`ViewElement::new`] (or `.child(entity)`) for the
    /// uncached case.
    #[track_caller]
    pub fn cached(self, style: StyleRefinement) -> ViewElement<Entity<T>> {
        ViewElement::with_type_name(self, type_name::<T>()).cached(style)
    }

    /// Embed this entity as a kept [`ViewElement`]: cached like [`Self::cached`], its
    /// rendered subtree reused until the entity is notified, but laid out by its content
    /// rather than by a style given for it (Astryx patch R68). A frame that draws it again
    /// puts its content in its parent's layout as an uncached view's; a frame that reuses it
    /// hands its parent the layout subtree of its last draw, unchanged and not requested
    /// again, so the parent sizes and places it as before and Taffy's cached sizes for it
    /// still hold. A view whose size comes from its content (a side bar, a top bar) can so
    /// be kept while the view around it draws again.
    ///
    /// When the frame gives it other bounds than its last (a sibling before it grew, its
    /// parent narrowed) it is drawn again on the layout its parent just computed for it. What
    /// it reads from its ancestors while rendering (a context, a theme) is its parent's to
    /// report: call [`ViewElement::stale`] when that changes.
    ///
    /// Inside a kept view that is drawn again it is kept too when nothing it reads changed
    /// (Astryx patch R84): not notified, not called stale, under the same text style, and
    /// given the same bounds; a page can so be split into kept sections that draw again on
    /// their own. Under a [`Self::cached`] view drawn again, or in a frame after
    /// [`Window::refresh`], it is drawn again, as before.
    #[track_caller]
    pub fn kept(self) -> ViewElement<Entity<T>> {
        ViewElement::with_type_name(self, type_name::<T>()).kept()
    }
}

/// The element type for [`View`] implementations. Wraps a `View` and hooks it
/// into layout, prepaint, and paint. Constructed via [`ViewElement::new`].
#[doc(hidden)]
pub struct ViewElement<V: View> {
    view: Option<V>,
    entity_id: Option<EntityId>,
    cached_style: Option<StyleRefinement>,
    /// Cached and laid out by its content (Astryx patch R68).
    kept: bool,
    /// What this frame's layout request did, for a kept view.
    kept_request: Option<KeptRequest>,
    /// Its parent says what it draws from has changed (Astryx patch R52).
    stale: bool,
    #[cfg(feature = "profiler")]
    view_type_name: &'static str,
    #[cfg(debug_assertions)]
    source: &'static core::panic::Location<'static>,
}

impl<V: View> ViewElement<V> {
    /// Wrap a [`View`] as an element.
    #[track_caller]
    pub fn new(view: V) -> Self {
        Self::with_type_name(view, type_name::<V>())
    }

    /// Wraps a view whose draw time profiling attributes to `view_type_name`,
    /// such as an entity's type rather than [`Entity`]'s.
    #[track_caller]
    #[cfg_attr(not(feature = "profiler"), expect(unused_variables))]
    pub(crate) fn with_type_name(view: V, view_type_name: &'static str) -> Self {
        let entity_id = view.entity_id();
        ViewElement {
            entity_id,
            cached_style: None,
            kept: false,
            kept_request: None,
            stale: false,
            #[cfg(feature = "profiler")]
            view_type_name,
            view: Some(view),
            #[cfg(debug_assertions)]
            source: core::panic::Location::caller(),
        }
    }

    /// The view inside, for a parent that lays some children out its own way,
    /// such as an inline text flow that folds a styled span into its lines
    /// (Astryx patch R10).
    pub fn view_mut(&mut self) -> Option<&mut V> {
        self.view.as_mut()
    }

    /// Takes the view out of the element, which must not be laid out after
    /// (Astryx patch R10).
    pub fn take_view(&mut self) -> Option<V> {
        self.view.take()
    }

    /// Enable caching of this view's rendered subtree, laid out at `style`.
    /// The composer supplies the layout style because caching skips rendering
    /// the contents to measure them.
    ///
    /// Crate-private on purpose: caching is only sound for entity-backed views,
    /// where [`Context::notify`] is the contract that busts the cache. A stateless
    /// view has no such contract, so a frozen subtree could never be invalidated.
    /// Reach this through [`Entity::cached`] or [`AnyView::cached`], which are
    /// entity-backed by construction.
    pub(crate) fn cached(mut self, style: StyleRefinement) -> Self {
        self.cached_style = Some(style);
        self
    }

    /// Enable caching of this view's rendered subtree, laid out by its content (Astryx
    /// patch R68). Crate-private for the reason [`Self::cached`] is; reach it through
    /// [`Entity::kept`] or [`AnyView::kept`].
    pub(crate) fn kept(mut self) -> Self {
        self.kept = true;
        self
    }

    /// Draws a cached view again in this frame although nothing notified it (Astryx patch
    /// R52). For a parent that learns, as it renders, that what it hands the view has
    /// changed: a list that keeps its rows as views and gives one a new record. A
    /// [`Context::notify`] from inside a draw comes too late for that frame, whose dirty
    /// views are settled when it starts, and asks for no other. The frame is cached as
    /// usual, so the next one reuses it. Without [`Entity::cached`] it changes nothing.
    pub fn stale(mut self, stale: bool) -> Self {
        self.stale = stale;
        self
    }
}

struct ViewElementState {
    prepaint_range: Range<PrepaintStateIndex>,
    paint_range: Range<PaintIndex>,
    cache_key: ViewElementCacheKey,
    /// The entities the view accessed while it was last drawn, in any phase,
    /// restored when its prepaint is reused so the window stays subscribed.
    accessed_entities: FxHashSet<EntityId>,
    /// A kept view drawn for a replay at another place (Astryx patch R75).
    moved: Option<MovedDraw>,
    /// When a scroll last moved it (Astryx patch R75).
    scrolled_at: Option<Instant>,
}

/// How long after a scroll last moved it a kept view is still drawn for moved replays (Astryx
/// patch R75): a change during a scroll, or between two scrolls that follow each other, is
/// drawn once, and the next step replays it.
const MOVED_REPLAY_HOLD: Duration = Duration::from_secs(2);

/// A kept view drawn where its scroll container clips it, for a replay moved by a scroll
/// (Astryx patch R75, [`Window::set_moved_view_reuse`]).
struct MovedDraw {
    /// Where it was drawn.
    drawn_origin: Point<Pixels>,
    /// What it painted there: wider than what showed, which a replay may show.
    painted: Bounds<Pixels>,
    /// What shows of it in this frame.
    clip: ContentMask<Pixels>,
    /// Its move since the last frame, which its paint replays; `None` when it did not move.
    delta: Option<Point<Pixels>>,
    /// The way from where it was drawn to where it shows: its mouse listeners see events
    /// moved back by it.
    offset: Rc<Cell<Point<Pixels>>>,
    /// Whether its last draw holds only what a replay can move.
    movable: bool,
    /// Whether its last draw holds a sticky element, which a move leaves where it is.
    sticky: bool,
}

/// How far a kept view drawn for moved replays has moved since the last frame, when a replay
/// moved by that shows it as a draw would (Astryx patch R75): drawn under the same style and
/// at the same size, with what shows of it now inside what it painted.
fn moved_by(state: &ViewElementState, key: &ViewElementCacheKey) -> Option<Point<Pixels>> {
    let moved = state.moved.as_ref().filter(|moved| moved.movable)?;
    let last = &state.cache_key;
    let same = last.bounds.size == key.bounds.size
        && last.text_style == key.text_style
        && last.inherited_paint == key.inherited_paint
        && last.opacity.to_bits() == key.opacity.to_bits()
        && last.transform == key.transform
        && last.in_offscreen_layer == key.in_offscreen_layer
        && last.layer_hit_steps == key.layer_hit_steps
        && last.a11y_active == key.a11y_active;
    if !same {
        return None;
    }
    // What shows of it now, where it was drawn.
    let since_drawn = key.bounds.origin - moved.drawn_origin;
    let shown = Bounds {
        origin: key.content_mask.bounds.origin - since_drawn,
        size: key.content_mask.bounds.size,
    }
    .intersect(&Bounds {
        origin: moved.drawn_origin,
        size: key.bounds.size,
    });
    let painted = moved.painted;
    let inside = shown.size.width <= px(0.)
        || shown.size.height <= px(0.)
        || (shown.left() >= painted.left()
            && shown.top() >= painted.top()
            && shown.right() <= painted.right()
            && shown.bottom() <= painted.bottom());
    inside.then(|| key.bounds.origin - last.bounds.origin)
}

struct ViewElementCacheKey {
    bounds: Bounds<Pixels>,
    content_mask: ContentMask<Pixels>,
    text_style: TextStyle,
    /// The forced colors and direction the view inherits (Astryx patch R25).
    inherited_paint: crate::InheritedPaint,
    opacity: f32,
    transform: crate::ElementTransform,
    /// The offscreen layers around the view (Astryx patch R3): whether there
    /// are any, which changes how text is drawn, and the rotated or scaled
    /// ones, which its hitboxes map through.
    in_offscreen_layer: bool,
    layer_hit_steps: Option<std::rc::Rc<[crate::LayerHitStep]>>,
    /// Whether a screen reader was attached, so the view's prepaint recorded the
    /// accessibility nodes a reuse replays (Astryx patch R15's addition).
    a11y_active: bool,
}

impl ViewElementCacheKey {
    /// What a view drawn at `bounds` now would be drawn under.
    fn current(bounds: Bounds<Pixels>, window: &Window) -> Self {
        Self {
            bounds,
            content_mask: window.content_mask(),
            text_style: window.text_style(),
            inherited_paint: window.inherited_paint(),
            opacity: window.element_opacity(),
            transform: window.element_transform(),
            in_offscreen_layer: window.in_offscreen_layer(),
            layer_hit_steps: window.layer_hit_steps.clone(),
            a11y_active: window.a11y.is_active(),
        }
    }

    /// Whether a view drawn under `self` can be reused under `other`. Opacity is compared
    /// by bits so that a NaN opacity still matches itself and the view keeps using its
    /// cache.
    fn matches(&self, other: &Self) -> bool {
        self.bounds == other.bounds
            && self.content_mask == other.content_mask
            && self.text_style == other.text_style
            && self.inherited_paint == other.inherited_paint
            && self.opacity.to_bits() == other.opacity.to_bits()
            && self.transform == other.transform
            && self.in_offscreen_layer == other.in_offscreen_layer
            && self.layer_hit_steps == other.layer_hit_steps
            && self.a11y_active == other.a11y_active
    }
}

/// Whether `outer` holds all of `inner`.
fn contains(outer: &Bounds<Pixels>, inner: &Bounds<Pixels>) -> bool {
    inner.left() >= outer.left()
        && inner.top() >= outer.top()
        && inner.right() <= outer.right()
        && inner.bottom() <= outer.bottom()
}

#[cfg(not(gpui_hot_reload))]
#[inline]
fn render_view<V: View>(view: V, window: &mut Window, cx: &mut App) -> AnyElement {
    view.render(window, cx).into_any_element()
}

/// Every view and component render passes through this hot-patchable boundary, so the
/// patched code for that render and everything it calls runs on the next frame.
#[cfg(gpui_hot_reload)]
fn render_view<V: View>(view: V, window: &mut Window, cx: &mut App) -> AnyElement {
    #[inline(never)]
    fn render_view_impl<V: View>(view: V, window: &mut Window, cx: &mut App) -> AnyElement {
        view.render(window, cx).into_any_element()
    }

    subsecond::HotFn::current(render_view_impl::<V>).call((view, window, cx))
}

impl<V: View> Element for ViewElement<V> {
    type RequestLayoutState = Option<AnyElement>;
    type PrepaintState = Option<AnyElement>;

    fn id(&self) -> Option<ElementId> {
        self.entity_id.map(ElementId::View)
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        #[cfg(debug_assertions)]
        return Some(self.source);

        #[cfg(not(debug_assertions))]
        return None;
    }

    fn request_layout(
        &mut self,
        id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        if let Some(entity_id) = self.entity_id {
            // Stateful path: create a reactive boundary.
            #[cfg(feature = "profiler")]
            let start = window.window_profiler.begin_view();
            let view = &mut self.view;
            let layout = if self.kept
                && let Some(global_id) = id
            {
                let (layout_id, element, request) = request_layout_kept(
                    entity_id,
                    global_id,
                    self.stale,
                    window,
                    cx,
                    &mut |window, cx| render_view(view.take().unwrap(), window, cx),
                );
                self.kept_request = Some(request);
                (layout_id, element)
            } else {
                request_layout_view(
                    entity_id,
                    self.cached_style.as_ref(),
                    window,
                    cx,
                    &mut |window, cx| render_view(view.take().unwrap(), window, cx),
                )
            };
            #[cfg(feature = "profiler")]
            window.window_profiler.end_view(
                start,
                self.view_type_name,
                crate::profiler::ViewPhase::RequestLayout,
            );
            layout
        } else {
            // Stateless path: isolate subtree via type name (no entity identity).
            request_layout_component(type_name::<V>(), window, cx, &mut |window, cx| {
                render_view(self.view.take().unwrap(), window, cx)
            })
        }
    }

    fn prepaint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        element: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<AnyElement> {
        if let Some(entity_id) = self.entity_id {
            // Stateful path.
            #[cfg(feature = "profiler")]
            let start = window.window_profiler.begin_view();
            let prepainted = if let Some(request) = self.kept_request.take()
                && let Some(global_id) = global_id
            {
                prepaint_kept(
                    entity_id,
                    global_id,
                    bounds,
                    request,
                    element,
                    window,
                    cx,
                    &mut |window, cx| render_view(self.view.take().unwrap(), window, cx),
                )
            } else {
                prepaint_view(
                    entity_id,
                    global_id,
                    bounds,
                    self.stale,
                    element,
                    window,
                    cx,
                    &mut |window, cx| render_view(self.view.take().unwrap(), window, cx),
                )
            };
            #[cfg(feature = "profiler")]
            window.window_profiler.end_view(
                start,
                self.view_type_name,
                crate::profiler::ViewPhase::Prepaint,
            );
            prepainted
        } else {
            // Stateless path: just prepaint the element.
            prepaint_component(type_name::<V>(), element, window, cx)
        }
    }

    fn paint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        element: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        if let Some(entity_id) = self.entity_id {
            // Stateful path.
            #[cfg(feature = "profiler")]
            let start = window.window_profiler.begin_view();
            paint_view(
                entity_id,
                self.cached_style.is_some() || self.kept,
                global_id,
                element,
                window,
                cx,
            );
            #[cfg(feature = "profiler")]
            window.window_profiler.end_view(
                start,
                self.view_type_name,
                crate::profiler::ViewPhase::Paint,
            );
        } else {
            // Stateless path: just paint the element.
            paint_component(std::any::type_name::<V>(), element, window, cx);
        }
    }
}

/// A view that renders nothing
pub struct EmptyView;

impl Render for EmptyView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

#[inline(never)]
fn request_layout_view(
    entity_id: EntityId,
    cached_style: Option<&StyleRefinement>,
    window: &mut Window,
    cx: &mut App,
    render: &mut dyn FnMut(&mut Window, &mut App) -> AnyElement,
) -> (LayoutId, Option<AnyElement>) {
    window.with_rendered_view(entity_id, |window| {
        let caching_disabled = window.is_inspector_picking(cx);
        match cached_style {
            Some(style) if !caching_disabled => {
                let mut root_style = Style::default();
                root_style.refine(style);
                let layout_id = window.request_layout(root_style, None, cx);
                (layout_id, None)
            }
            _ => {
                let mut element = render(window, cx);
                let layout_id = element.request_layout(window, cx);
                (layout_id, Some(element))
            }
        }
    })
}

#[inline(never)]
fn request_layout_component(
    name: &'static str,
    window: &mut Window,
    cx: &mut App,
    render: &mut dyn FnMut(&mut Window, &mut App) -> AnyElement,
) -> (LayoutId, Option<AnyElement>) {
    window.with_id(ElementId::from(name), |window| {
        let mut element = render(window, cx);
        let layout_id = element.request_layout(window, cx);
        (layout_id, Some(element))
    })
}

#[inline(never)]
fn prepaint_view(
    entity_id: EntityId,
    global_id: Option<&GlobalElementId>,
    bounds: Bounds<Pixels>,
    stale: bool,
    element: &mut Option<AnyElement>,
    window: &mut Window,
    cx: &mut App,
    render: &mut dyn FnMut(&mut Window, &mut App) -> AnyElement,
) -> Option<AnyElement> {
    window.set_view_id(entity_id);
    window.with_rendered_view(entity_id, |window| {
        if let Some(mut element) = element.take() {
            element.prepaint(window, cx);
            return Some(element);
        }

        window.with_element_state::<ViewElementState, _>(
            global_id.unwrap(),
            |element_state, window| {
                let cache_key = ViewElementCacheKey::current(bounds, window);
                if let Some(mut element_state) = element_state
                    && element_state.cache_key.matches(&cache_key)
                    && !window.dirty_views.contains(&entity_id)
                    && !window.refreshing
                    && !stale
                {
                    let prepaint_start = window.prepaint_index();
                    window.reuse_prepaint(element_state.prepaint_range.clone());
                    cx.entities
                        .extend_accessed(element_state.accessed_entities.iter().copied());
                    let prepaint_end = window.prepaint_index();
                    element_state.prepaint_range = prepaint_start..prepaint_end;

                    return (None, element_state);
                }

                let refreshing = mem::replace(&mut window.refreshing, true);
                // Astryx patch R84: everything under a cached view drawn again is drawn again,
                // kept views too.
                let kept_only = mem::replace(&mut window.refreshing_kept_only, false);
                let prepaint_start = window.prepaint_index();
                let (element, accessed_entities) = cx.detect_accessed_entities(|cx| {
                    let mut element = render(window, cx);
                    element.layout_as_root(Size::<AvailableSpace>::from(bounds.size), window, cx);
                    element.prepaint_at(bounds.origin, window, cx);
                    element
                });

                let prepaint_end = window.prepaint_index();
                window.refreshing = refreshing;
                window.refreshing_kept_only = kept_only;

                (
                    Some(element),
                    ViewElementState {
                        accessed_entities,
                        prepaint_range: prepaint_start..prepaint_end,
                        paint_range: PaintIndex::default()..PaintIndex::default(),
                        cache_key,
                        moved: None,
                        scrolled_at: None,
                    },
                )
            },
        )
    })
}

/// What a kept view's last draw requested of the layout (Astryx patch R68), kept beside
/// its [`ViewElementState`] from one frame to the next.
struct KeptLayout {
    /// The root of its content's layout subtree, which its parent took as a child.
    root: LayoutId,
    /// The element states its render accessed and the line layouts it used while its
    /// layout was requested: a frame that keeps it keeps them, as a reused prepaint keeps
    /// what was used after.
    states: Range<usize>,
    lines: Range<LineLayoutIndex>,
    /// What its content's layout was requested under.
    text_style: TextStyle,
    direction: crate::TextDirection,
    rem_size: Pixels,
    /// The frame it was last drawn or replayed in by itself ([`Window::drawn_frames`]): its
    /// ranges here and in its [`ViewElementState`] are that frame's. A kept view above it
    /// replayed whole carries it without moving them, so under a kept view drawn again it is
    /// replayed only from the frame before (Astryx patch R84).
    drawn_in: u64,
}

/// What a kept view's layout request did in this frame (Astryx patch R68).
struct KeptRequest {
    root: LayoutId,
    /// Drawn while its layout was requested; otherwise its last layout subtree is kept.
    rendered: bool,
    states: Range<usize>,
    lines: Range<LineLayoutIndex>,
    text_style: TextStyle,
    direction: crate::TextDirection,
    rem_size: Pixels,
    /// The entities its render read.
    accessed: FxHashSet<EntityId>,
}

/// A kept view's layout request (Astryx patch R68): the layout subtree of its last draw
/// when nothing it depends on changed, else its content drawn now and requested as an
/// uncached view's is.
#[inline(never)]
fn request_layout_kept(
    entity_id: EntityId,
    global_id: &GlobalElementId,
    stale: bool,
    window: &mut Window,
    cx: &mut App,
    render: &mut dyn FnMut(&mut Window, &mut App) -> AnyElement,
) -> (LayoutId, Option<AnyElement>, KeptRequest) {
    window.with_rendered_view(entity_id, |window| {
        // Astryx patch R84: drawn again under a kept view drawn again only when something it
        // reads changed (its notify, its parent's stale, its text style; its bounds at its
        // prepaint), not because that view is drawn.
        let nested = window.refreshing;
        let reusable = !stale
            && (!window.refreshing || window.refreshing_kept_only)
            && !window.dirty_views.contains(&entity_id)
            && !window.is_inspector_picking(cx);
        let drawn_frames = window.drawn_frames;
        let text_style = window.text_style();
        let direction = window.layout_direction();
        let rem_size = window.rem_size();
        let kept = window.with_element_state::<Option<KeptLayout>, _>(global_id, |last, window| {
            let last = last.flatten();
            let kept = last
                .as_ref()
                .filter(|last| {
                    reusable
                        && last.text_style == text_style
                        && last.direction == direction
                        && last.rem_size == rem_size
                        && (!nested || last.drawn_in.wrapping_add(1) == drawn_frames)
                        && window.keep_layout_subtree(last.root)
                })
                .map(|last| {
                    let (states, lines) =
                        window.reuse_layout_records(last.states.clone(), last.lines.clone());
                    (last.root, states, lines)
                });
            (kept, last)
        });
        if let Some((root, states, lines)) = kept {
            return (
                root,
                None,
                KeptRequest {
                    root,
                    rendered: false,
                    states,
                    lines,
                    text_style,
                    direction,
                    rem_size,
                    accessed: FxHashSet::default(),
                },
            );
        }
        // Drawn again: a cached view under it is drawn again too, and a kept view under it
        // only when something it reads changed (Astryx patch R84).
        let (refreshing, kept_only) = window.refresh_under_kept();
        let (states_start, lines_start) = window.layout_record_index();
        let ((element, root), accessed) = cx.detect_accessed_entities(|cx| {
            let mut element = render(window, cx);
            let root = element.request_layout(window, cx);
            (element, root)
        });
        let (states_end, lines_end) = window.layout_record_index();
        window.refreshing = refreshing;
        window.refreshing_kept_only = kept_only;
        (
            root,
            Some(element),
            KeptRequest {
                root,
                rendered: true,
                states: states_start..states_end,
                lines: lines_start..lines_end,
                text_style,
                direction,
                rem_size,
                accessed,
            },
        )
    })
}

/// A kept view's prepaint (Astryx patch R68): its last frame's when it was kept and
/// nothing its prepaint depends on changed; else its content prepainted, drawn again first
/// if it was kept.
#[inline(never)]
fn prepaint_kept(
    entity_id: EntityId,
    global_id: &GlobalElementId,
    bounds: Bounds<Pixels>,
    request: KeptRequest,
    element: &mut Option<AnyElement>,
    window: &mut Window,
    cx: &mut App,
    render: &mut dyn FnMut(&mut Window, &mut App) -> AnyElement,
) -> Option<AnyElement> {
    window.set_view_id(entity_id);
    window.with_rendered_view(entity_id, |window| {
        let KeptRequest {
            root,
            rendered,
            states,
            lines,
            text_style,
            direction,
            rem_size,
            accessed,
        } = request;
        let (element, kept) =
            window.with_element_state::<ViewElementState, _>(global_id, |element_state, window| {
                let cache_key = ViewElementCacheKey::current(bounds, window);
                // Astryx patch R75: when a scroll last moved it: it showed elsewhere than in the
                // frame before with nothing in it changed. One drawn again because it changed
                // is not scrolled, wherever it shows now (a banner above it came or went).
                let now = cx.background_executor().now();
                let scrolled_at = element_state.as_ref().and_then(|last| {
                    if !rendered && last.cache_key.bounds.origin != bounds.origin {
                        Some(now)
                    } else {
                        last.scrolled_at
                    }
                });
                if !rendered && let Some(mut element_state) = element_state {
                    if element_state.cache_key.matches(&cache_key) {
                        let prepaint_start = window.prepaint_index();
                        window.reuse_prepaint(element_state.prepaint_range.clone());
                        cx.entities
                            .extend_accessed(element_state.accessed_entities.iter().copied());
                        let prepaint_end = window.prepaint_index();
                        element_state.prepaint_range = prepaint_start..prepaint_end;
                        if let Some(moved) = element_state.moved.as_mut() {
                            moved.delta = None;
                        }
                        return ((None, (root, states, lines)), element_state);
                    }
                    // Astryx patch R75: moved by a scroll, its last frame replayed moved.
                    if window.moved_view_reuse
                        && let Some(delta) = moved_by(&element_state, &cache_key)
                    {
                        let prepaint_start = window.prepaint_index();
                        window.reuse_prepaint_moved(
                            element_state.prepaint_range.clone(),
                            delta,
                            cache_key.content_mask,
                        );
                        cx.entities
                            .extend_accessed(element_state.accessed_entities.iter().copied());
                        let prepaint_end = window.prepaint_index();
                        element_state.prepaint_range = prepaint_start..prepaint_end;
                        if let Some(moved) = element_state.moved.as_mut() {
                            moved.delta = Some(delta);
                            moved.clip = cache_key.content_mask;
                            moved.offset.set(bounds.origin - moved.drawn_origin);
                        }
                        let mut counts = window.moved_view_counts.get();
                        counts.replayed += 1;
                        window.moved_view_counts.set(counts);
                        element_state.cache_key = cache_key;
                        element_state.scrolled_at = scrolled_at;
                        return ((None, (root, states, lines)), element_state);
                    }
                }

                // Astryx patch R75: one its scroll container clips is drawn over a wider area
                // than shows, its container's size again on every side, clipped where it shows.
                // Only while it is scrolled ([`MOVED_REPLAY_HOLD`]): one that stands still is
                // drawn as it shows, so a page that only changes never pays for (or holds) what
                // is out of view.
                let record = window.moved_view_reuse
                    && scrolled_at
                        .is_some_and(|at| now.saturating_duration_since(at) < MOVED_REPLAY_HOLD)
                    && cache_key.transform == crate::ElementTransform::default()
                    && !cache_key.in_offscreen_layer
                    && !contains(&cache_key.content_mask.bounds, &bounds);
                let moved = record.then(|| {
                    let shows = cache_key.content_mask.bounds;
                    MovedDraw {
                        drawn_origin: bounds.origin,
                        painted: Bounds {
                            origin: shows.origin - point(shows.size.width, shows.size.height),
                            size: size(shows.size.width * 3., shows.size.height * 3.),
                        }
                        .union(&bounds),
                        clip: cache_key.content_mask,
                        delta: None,
                        offset: Rc::new(Cell::new(Point::default())),
                        movable: false,
                        sticky: false,
                    }
                });
                let sticky_before = window.sticky_prepaints;
                let outer_clip = moved.as_ref().map(|moved| {
                    window.content_mask_stack.push(ContentMask {
                        bounds: moved.painted,
                    });
                    window.reuse_clip.replace(moved.clip)
                });

                let (refreshing, kept_only) = window.refresh_under_kept();
                let prepaint_start = window.prepaint_index();
                let ((element, kept), mut accessed_entities) =
                    cx.detect_accessed_entities(|cx| match element.take() {
                        Some(mut element) => {
                            element.prepaint(window, cx);
                            (element, (root, states, lines))
                        }
                        None => {
                            // Kept, but drawn where its last frame was not (other bounds,
                            // another clip or opacity): drawn again on the layout nodes it
                            // kept, which its parent's layout has just placed. What it
                            // records now is in its prepaint's range.
                            let (states_start, lines_start) = window.layout_record_index();
                            let mut element = render(window, cx);
                            let new_root = element.request_layout(window, cx);
                            if new_root == root && !window.is_layout_dirty(new_root) {
                                element.prepaint(window, cx);
                            } else {
                                // Its content changed with nothing notifying it: laid out in
                                // the box its parent gave it for this frame, and drawn again
                                // in the next, where its parent lays it out.
                                window.compute_layout_detached(new_root, bounds.size.into(), cx);
                                element.prepaint_at(bounds.origin, window, cx);
                                window.request_animation_frame();
                            }
                            (
                                element,
                                (
                                    new_root,
                                    states_start..states_start,
                                    lines_start.clone()..lines_start,
                                ),
                            )
                        }
                    });
                accessed_entities.extend(accessed);
                let prepaint_end = window.prepaint_index();
                window.refreshing = refreshing;
                window.refreshing_kept_only = kept_only;
                if let Some(outer) = outer_clip {
                    window.reuse_clip = outer;
                    window.content_mask_stack.pop();
                }
                let mut moved = moved;
                if let Some(moved) = moved.as_mut() {
                    moved.sticky = window.sticky_prepaints != sticky_before;
                }
                (
                    (Some(element), kept),
                    ViewElementState {
                        accessed_entities,
                        prepaint_range: prepaint_start..prepaint_end,
                        paint_range: PaintIndex::default()..PaintIndex::default(),
                        cache_key,
                        moved,
                        scrolled_at,
                    },
                )
            });
        let (root, states, lines) = kept;
        let drawn_in = window.drawn_frames;
        window.with_element_state::<Option<KeptLayout>, _>(global_id, |_, _| {
            (
                (),
                Some(KeptLayout {
                    root,
                    states,
                    lines,
                    text_style,
                    direction,
                    rem_size,
                    drawn_in,
                }),
            )
        });
        element
    })
}

#[inline(never)]
fn prepaint_component(
    name: &'static str,
    element: &mut Option<AnyElement>,
    window: &mut Window,
    cx: &mut App,
) -> Option<AnyElement> {
    window.with_id(ElementId::from(name), |window| {
        element.as_mut().unwrap().prepaint(window, cx);
    });
    Some(element.take().unwrap())
}

#[inline(never)]
fn paint_view(
    entity_id: EntityId,
    cached: bool,
    global_id: Option<&GlobalElementId>,
    element: &mut Option<AnyElement>,
    window: &mut Window,
    cx: &mut App,
) {
    window.with_rendered_view(entity_id, |window| {
        let caching_disabled = window.is_inspector_picking(cx);
        if cached && !caching_disabled {
            window.with_element_state::<ViewElementState, _>(
                global_id.unwrap(),
                |element_state, window| {
                    let mut element_state = element_state.unwrap();

                    let paint_start = window.paint_index();
                    let opacity = window.element_opacity();
                    let transform = window.element_transform();

                    // Prepaint can only predict the opacity paint applies: an ancestor's
                    // hover or drag-over style depends on this frame's hit test, which
                    // isn't known until prepaint finishes. The key records what was
                    // actually painted, and output replayed under a different opacity is
                    // redrawn on the next frame.
                    let fresh = element.is_some();
                    if let Some(element) = element {
                        // Astryx patch R75: drawn for a moved replay, under its wider mask
                        // and clipped where it shows.
                        let recording = element_state
                            .moved
                            .as_ref()
                            .map(|moved| (moved.painted, moved.clip));
                        let outer_reuse = recording.map(|(painted, clip)| {
                            window
                                .content_mask_stack
                                .push(ContentMask { bounds: painted });
                            let scale = window.scale_factor();
                            window.next_frame.scene.push_reuse_clip(clip.scale(scale));
                            window.reuse_clip.replace(clip)
                        });
                        let refreshing = mem::replace(&mut window.refreshing, true);
                        let ((), accessed_entities) =
                            cx.detect_accessed_entities(|cx| element.paint(window, cx));
                        element_state.accessed_entities.extend(accessed_entities);
                        window.refreshing = refreshing;
                        element_state.cache_key.opacity = opacity;
                        element_state.cache_key.transform = transform;
                        if let Some(outer) = outer_reuse {
                            window.reuse_clip = outer;
                            let mut counts = window.moved_view_counts.get();
                            counts.drawn += 1;
                            window.moved_view_counts.set(counts);
                            window.next_frame.scene.pop_reuse_clip();
                            window.content_mask_stack.pop();
                            if let Some(moved) = element_state.moved.as_mut() {
                                moved.offset.set(Point::default());
                                moved.delta = None;
                                window.shift_mouse_listeners(&paint_start, moved.offset.clone());
                            }
                        }
                    } else {
                        let moved = element_state
                            .moved
                            .as_mut()
                            .and_then(|moved| moved.delta.take().map(|delta| (delta, moved.clip)));
                        match moved {
                            Some((delta, clip)) => window.reuse_paint_moved(
                                element_state.paint_range.clone(),
                                delta,
                                clip,
                            ),
                            None => window.reuse_paint(element_state.paint_range.clone()),
                        }
                        if element_state.cache_key.opacity.to_bits() != opacity.to_bits()
                            || element_state.cache_key.transform != transform
                        {
                            window.request_animation_frame();
                        }
                    }

                    let paint_end = window.paint_index();
                    element_state.paint_range = paint_start..paint_end;
                    if fresh && let Some(moved) = element_state.moved.as_mut() {
                        moved.movable = window.movable_in_next_frame(
                            &element_state.prepaint_range,
                            &element_state.paint_range,
                        ) && !moved.sticky;
                        if moved.sticky {
                            let mut counts = window.moved_view_counts.get();
                            counts.refused = Some("a sticky element");
                            window.moved_view_counts.set(counts);
                        }
                    }

                    ((), element_state)
                },
            )
        } else {
            element.as_mut().unwrap().paint(window, cx);
        }
    });
}

#[inline(never)]
fn paint_component(
    name: &'static str,
    element: &mut Option<AnyElement>,
    window: &mut Window,
    cx: &mut App,
) {
    window.with_id(ElementId::Name(name.into()), |window| {
        element.as_mut().unwrap().paint(window, cx);
    });
}

#[cfg(test)]
mod astryx_tests {
    use super::ViewElement;
    use crate::{
        App, AppContext as _, Bounds, Context, Entity, InteractiveElement as _, IntoElement,
        ParentElement, Pixels, Render, RenderOnce, StatefulInteractiveElement as _, Styled,
        TestAppContext, Window, WindowHandle, canvas, div, px,
    };
    use std::{cell::Cell, rc::Rc};

    /// A kept view (Astryx patch R68) whose content is as tall as it says, counting its
    /// draws and the element states it had to make.
    struct Bar {
        height: f32,
        renders: usize,
        made: Rc<Cell<usize>>,
        /// Where its last draw put it.
        drawn_at: Rc<Cell<Bounds<Pixels>>>,
    }

    impl Render for Bar {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            self.renders += 1;
            let made = self.made.clone();
            window.use_keyed_state("bar-state", cx, move |_, _| made.set(made.get() + 1));
            let drawn_at = self.drawn_at.clone();
            div().w(px(50.)).h(px(self.height)).child(
                canvas(move |bounds, _, _| drawn_at.set(bounds), |_, _, _, _| {}).size_full(),
            )
        }
    }

    /// A column: a spacer, the kept bar, and a box after it that records where it lands.
    struct Column {
        spacer: f32,
        stale: bool,
        bar: Entity<Bar>,
        after: Rc<Cell<Bounds<Pixels>>>,
    }

    impl Render for Column {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let after = self.after.clone();
            div()
                .flex()
                .flex_col()
                .child(div().h(px(self.spacer)).w(px(10.)))
                .child(self.bar.clone().kept().stale(self.stale))
                .child(canvas(move |bounds, _, _| after.set(bounds), |_, _, _, _| {}).size(px(10.)))
        }
    }

    struct Kept {
        window: WindowHandle<Column>,
        bar: Entity<Bar>,
        made: Rc<Cell<usize>>,
        after: Rc<Cell<Bounds<Pixels>>>,
        drawn_at: Rc<Cell<Bounds<Pixels>>>,
    }

    impl Kept {
        fn open(cx: &mut TestAppContext) -> Self {
            let made = Rc::new(Cell::new(0));
            let drawn_at = Rc::new(Cell::new(Bounds::default()));
            let bar = cx.new({
                let (made, drawn_at) = (made.clone(), drawn_at.clone());
                move |_| Bar {
                    height: 30.,
                    renders: 0,
                    made,
                    drawn_at,
                }
            });
            let after = Rc::new(Cell::new(Bounds::default()));
            let window = cx.add_window({
                let (bar, after) = (bar.clone(), after.clone());
                move |_, _| Column {
                    spacer: 0.,
                    stale: false,
                    bar,
                    after,
                }
            });
            cx.run_until_parked();
            Self {
                window,
                bar,
                made,
                after,
                drawn_at,
            }
        }

        /// Changes the column and draws it, as a notify does.
        fn column(&self, cx: &mut TestAppContext, f: impl FnOnce(&mut Column)) {
            self.window
                .update(cx, |column, _, cx| {
                    f(column);
                    cx.notify();
                })
                .unwrap();
            cx.run_until_parked();
        }

        fn bar(&self, cx: &mut TestAppContext, f: impl FnOnce(&mut Bar)) {
            self.bar.update(cx, |bar, cx| {
                f(bar);
                cx.notify();
            });
            cx.run_until_parked();
        }

        fn renders(&self, cx: &mut TestAppContext) -> usize {
            self.bar.read_with(cx, |bar, _| bar.renders)
        }

        fn after_top(&self) -> f32 {
            f32::from(self.after.get().origin.y)
        }

        fn layout_nodes(&self, cx: &mut TestAppContext) -> usize {
            self.window
                .update(cx, |_, window, _| window.layout_node_count())
                .unwrap()
        }
    }

    /// Astryx patch R68: a kept view is laid out by its content, kept while its parent
    /// draws again, and drawn again when notified, its parent laid out around its new size.
    #[crate::test]
    fn a_kept_view_sized_by_its_content_relays_out_its_parent(cx: &mut TestAppContext) {
        let kept = Kept::open(cx);
        let first = kept.renders(cx);
        assert_eq!(first, 1);
        assert_eq!(kept.after_top(), 30., "sized by its content");

        kept.column(cx, |_| {});
        assert_eq!(kept.renders(cx), first, "kept while its parent draws again");
        assert_eq!(
            kept.after_top(),
            30.,
            "and its parent lays out around the same size"
        );

        kept.bar(cx, |bar| bar.height = 60.);
        assert_eq!(kept.renders(cx), first + 1, "drawn again when notified");
        assert_eq!(kept.after_top(), 60., "its parent follows its new size");

        kept.column(cx, |_| {});
        assert_eq!(kept.renders(cx), first + 1, "and kept from that frame on");
        assert_eq!(kept.after_top(), 60.);

        kept.bar(cx, |bar| bar.height = 20.);
        assert_eq!(kept.after_top(), 20., "a smaller content too");
        kept.column(cx, |_| {});
        assert_eq!(kept.after_top(), 20.);
        assert_eq!(
            kept.made.get(),
            1,
            "its element state lives through the kept frames"
        );
    }

    /// Astryx patch R68: a kept view its parent moves is drawn again where it lands, on the
    /// layout its parent computed, with no frame after; one called stale is drawn again too.
    #[crate::test]
    fn a_kept_view_moved_or_called_stale_draws_again(cx: &mut TestAppContext) {
        let kept = Kept::open(cx);
        let first = kept.renders(cx);
        kept.column(cx, |column| column.spacer = 25.);
        assert_eq!(
            kept.renders(cx),
            first + 1,
            "drawn again where it was moved"
        );
        let drawn_at = kept.drawn_at.get();
        assert_eq!(f32::from(drawn_at.origin.y), 25.);
        assert_eq!(f32::from(drawn_at.size.height), 30.);
        assert_eq!(kept.after_top(), 55.);
        let requested = kept
            .window
            .update(cx, |_, window, cx| window.simulate_next_frame(cx))
            .unwrap();
        assert_eq!(requested, 0, "its layout held: no frame to correct it");

        kept.column(cx, |_| {});
        assert_eq!(kept.renders(cx), first + 1, "kept at its new place");
        kept.column(cx, |column| column.stale = true);
        assert_eq!(kept.renders(cx), first + 2, "drawn again when called stale");
        kept.column(cx, |column| column.stale = false);
        assert_eq!(kept.renders(cx), first + 2);
        assert_eq!(kept.after_top(), 55.);
        assert_eq!(kept.made.get(), 1);
    }

    /// A kept view whose content changes with nothing notifying it, which breaks the
    /// contract: drawn again where its parent moves it, it is laid out in the box its parent
    /// kept for it, and its parent follows in the next frame.
    #[crate::test]
    fn a_kept_view_changed_without_a_notify_is_corrected_in_the_next_frame(
        cx: &mut TestAppContext,
    ) {
        let kept = Kept::open(cx);
        kept.bar.update(cx, |bar, _| bar.height = 40.);
        kept.column(cx, |column| column.spacer = 10.);
        let corrected = kept
            .window
            .update(cx, |_, window, cx| window.simulate_next_frame(cx))
            .unwrap();
        assert_eq!(corrected, 1, "a frame to correct its parent");
        cx.run_until_parked();
        assert_eq!(kept.after_top(), 50.);
        assert_eq!(f32::from(kept.drawn_at.get().size.height), 40.);
    }

    /// Astryx patch R68: a kept subtree's layout nodes are not requested again, and are not
    /// lost or duplicated either.
    #[crate::test]
    fn kept_views_keep_their_layout_nodes(cx: &mut TestAppContext) {
        let kept = Kept::open(cx);
        kept.column(cx, |_| {});
        let nodes = kept.layout_nodes(cx);
        for _ in 0..5 {
            kept.column(cx, |_| {});
        }
        assert_eq!(
            kept.layout_nodes(cx),
            nodes,
            "kept frames keep the same nodes"
        );
        kept.bar(cx, |bar| bar.height = 45.);
        kept.column(cx, |column| column.spacer = 5.);
        kept.column(cx, |_| {});
        assert_eq!(
            kept.layout_nodes(cx),
            nodes,
            "and frames that draw it again reuse them"
        );
        assert_eq!(kept.after_top(), 50.);
    }

    /// Rows of a kept list (Astryx patch R75): each a quad of its own color, which a press
    /// names, through its own listener and through one its canvas painted with the bounds it
    /// had then.
    struct Rows {
        renders: usize,
        pressed: Rc<Cell<Option<usize>>>,
        pressed_by_bounds: Rc<Cell<Option<usize>>>,
        extra: Extra,
    }

    /// What else the kept rows hold (Astryx patch R75's tests).
    #[derive(Clone, Copy, PartialEq)]
    enum Extra {
        Nothing,
        /// A filled path over row 2.
        Path,
        /// A sticky band at the scrollport's top.
        Sticky,
        /// A scroll container of its own after the rows.
        Nested,
        /// Rows with an accessibility role each.
        Roles,
    }

    impl Render for Rows {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            self.renders += 1;
            let by_bounds = self.pressed_by_bounds.clone();
            let extra = self.extra;
            let mut rows = div().relative().flex().flex_col();
            if extra == Extra::Sticky {
                rows = rows.child(
                    div()
                        .sticky_top(px(0.))
                        .h(px(10.))
                        .w(px(100.))
                        .bg(crate::rgb(0xabcdef)),
                );
            }
            rows.children((0..10usize).map(|i| {
                let pressed = self.pressed.clone();
                let row = div()
                    .id(("row", i))
                    .h(px(30.))
                    .w(px(100.))
                    .bg(crate::rgb(0x100000 * (i as u32 + 1)))
                    .on_mouse_down(crate::MouseButton::Left, move |_, _, _| {
                        pressed.set(Some(i))
                    });
                if extra == Extra::Roles {
                    row.role(accesskit::Role::Button)
                } else {
                    row
                }
            }))
            .children((extra == Extra::Nested).then(|| {
                div()
                    .id("inner")
                    .h(px(30.))
                    .w(px(100.))
                    .overflow_y_scroll()
                    .child(div().h(px(90.)).w(px(100.)).bg(crate::rgb(0x123456)))
            }))
            .children((extra == Extra::Path).then(|| {
                canvas(
                    |_, _, _| {},
                    |bounds, _, window, _| {
                        let mut path = crate::PathBuilder::fill();
                        path.move_to(bounds.origin);
                        path.line_to(crate::point(bounds.right(), bounds.top()));
                        path.line_to(crate::point(bounds.left(), bounds.bottom()));
                        path.close();
                        if let Ok(path) = path.build() {
                            window.paint_path(path, crate::rgb(0x00ff00));
                        }
                    },
                )
                .absolute()
                .top(px(60.))
                .left_0()
                .w(px(100.))
                .h(px(30.))
            }))
            .child(
                canvas(
                    |bounds, _, _| bounds,
                    move |_, bounds, window, _| {
                        window.on_mouse_event(move |event: &crate::MouseDownEvent, phase, _, _| {
                            if phase == crate::DispatchPhase::Bubble
                                && bounds.contains(&event.position)
                            {
                                let row = (event.position.y - bounds.top()) / px(30.);
                                by_bounds.set(Some(row as usize));
                            }
                        });
                    },
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full(),
            )
        }
    }

    /// A 100 px scroll container, 20 px down the window, around the kept rows.
    struct Scroller {
        rows: Entity<Rows>,
        handle: crate::ScrollHandle,
    }

    impl Render for Scroller {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().pt(px(20.)).child(
                div()
                    .id("scroller")
                    .h(px(100.))
                    .w(px(100.))
                    .overflow_y_scroll()
                    .track_scroll(&self.handle)
                    .child(self.rows.clone().kept()),
            )
        }
    }

    struct Scrolled<'a> {
        cx: &'a mut crate::VisualTestContext,
        root: Entity<Scroller>,
        rows: Entity<Rows>,
        pressed: Rc<Cell<Option<usize>>>,
        pressed_by_bounds: Rc<Cell<Option<usize>>>,
    }

    impl Scrolled<'_> {
        fn open(cx: &mut TestAppContext, moved_reuse: bool) -> Scrolled<'_> {
            Self::open_with(cx, moved_reuse, Extra::Nothing)
        }

        fn open_with(cx: &mut TestAppContext, moved_reuse: bool, extra: Extra) -> Scrolled<'_> {
            let pressed = Rc::new(Cell::new(None));
            let pressed_by_bounds = Rc::new(Cell::new(None));
            let rows = cx.new({
                let (pressed, pressed_by_bounds) = (pressed.clone(), pressed_by_bounds.clone());
                move |_| Rows {
                    renders: 0,
                    pressed,
                    pressed_by_bounds,
                    extra,
                }
            });
            let (root, cx) = cx.add_window_view({
                let rows = rows.clone();
                move |_, _| Scroller {
                    rows,
                    handle: crate::ScrollHandle::new(),
                }
            });
            cx.update(|window, _| window.set_moved_view_reuse(moved_reuse));
            if extra == Extra::Roles {
                assert!(cx.activate_accessibility(), "a screen reader connected");
            }
            // Drawn again with the switch set.
            rows.update(cx, |_, cx| cx.notify());
            cx.run_until_parked();
            Scrolled {
                cx,
                root,
                rows,
                pressed,
                pressed_by_bounds,
            }
        }

        /// Scrolls to `y` (down is positive) and draws, as a scroll's notify does.
        fn scroll_to(&mut self, y: f32) {
            self.root.update(self.cx, |root, cx| {
                root.handle.set_offset(crate::point(px(0.), px(-y)));
                cx.notify();
            });
            self.cx.run_until_parked();
        }

        /// Scrolls to `y` in two steps, as a scroll goes: the first (a pixel) draws the rows
        /// for moved replays, the second replays that draw moved.
        fn scroll_on_to(&mut self, y: f32) {
            let now = self
                .root
                .read_with(self.cx, |root, _| -f32::from(root.handle.offset().y));
            self.scroll_to(if y > now { now + 1. } else { now - 1. });
            let renders = self.renders();
            self.scroll_to(y);
            assert_eq!(self.renders(), renders, "replayed at {y}, not drawn again");
        }

        fn renders(&mut self) -> usize {
            self.rows.read_with(self.cx, |rows, _| rows.renders)
        }

        /// What the last frame drew: each quad's bounds, clip and color.
        fn quads(&mut self) -> Vec<String> {
            let mut quads = self.cx.update(|window, _| {
                window
                    .rendered_frame
                    .scene
                    .quads
                    .iter()
                    .map(|quad| {
                        format!(
                            "{:?} {:?} {:?}",
                            quad.bounds, quad.content_mask, quad.background
                        )
                    })
                    .collect::<Vec<_>>()
            });
            quads.sort();
            quads
        }

        /// The same frame drawn from scratch.
        fn drawn_quads(&mut self) -> Vec<String> {
            self.redraw();
            self.quads()
        }

        fn redraw(&mut self) {
            self.rows.update(self.cx, |_, cx| cx.notify());
            self.cx.run_until_parked();
        }

        /// What the last frame drew besides quads: its paths as the renderer gets them, its
        /// scroll containers' viewports (R70), and its accessibility nodes' bounds.
        fn rest(&mut self) -> (Vec<String>, Vec<String>, Vec<String>) {
            self.cx.update(|window, _| {
                let paths = window
                    .rendered_frame
                    .scene
                    .paths
                    .iter()
                    .map(|path| path.drawn())
                    .collect();
                let regions = window
                    .rendered_frame
                    .scroll_regions
                    .iter()
                    .map(|region| format!("{:?}", region.viewport))
                    .collect();
                let mut nodes: Vec<String> = window
                    .a11y
                    .node_bounds
                    .iter()
                    .map(|(id, bounds)| format!("{id:?} {bounds:?}"))
                    .collect();
                nodes.sort();
                (paths, regions, nodes)
            })
        }

        fn counts(&mut self) -> crate::MovedViewCounts {
            self.cx.update(|window, _| window.moved_view_counts())
        }

        fn press(&mut self, y: f32) -> (Option<usize>, Option<usize>) {
            self.pressed.set(None);
            self.pressed_by_bounds.set(None);
            self.cx
                .simulate_click(crate::point(px(50.), px(y)), crate::Modifiers::none());
            (self.pressed.get(), self.pressed_by_bounds.get())
        }
    }

    /// Astryx patch R75: a kept view its scroll container moves replays its last frame moved,
    /// drawing what a draw at its new place draws, quad by quad (the strip that scrolled into
    /// view included), and a press lands on the row that shows there, for its own listener and
    /// for one that kept the bounds it painted with.
    #[crate::test]
    fn a_kept_view_moved_by_a_scroll_replays_its_last_frame_moved(cx: &mut TestAppContext) {
        let mut s = Scrolled::open(cx, true);
        // Rows 0-3 show (20-120 px); the press at 75 px is on row 1. (A press draws the
        // rows again: their pressed state.)
        assert_eq!(s.press(75.), (Some(1), Some(1)));
        let first = s.renders();

        s.scroll_on_to(40.);
        assert_eq!(
            s.renders(),
            first + 1,
            "drawn once, by the scroll's first step"
        );
        let replayed = s.quads();
        let drawn = s.drawn_quads();
        assert_eq!(s.renders(), first + 2);
        assert_eq!(replayed, drawn, "a moved replay draws what a draw draws");

        // On from the frame drawn there, down and back up, then presses on the replayed
        // frame.
        s.scroll_on_to(70.);
        assert_eq!(
            s.press(75.),
            (Some(4), Some(4)),
            "the press lands on what shows there now"
        );
        s.scroll_on_to(10.);
        assert_eq!(s.press(25.), (Some(0), Some(0)), "row 0 scrolled into view");
        s.scroll_on_to(50.);
        assert_eq!(s.press(115.), (Some(4), Some(4)));
        s.scroll_on_to(60.);
        let replayed = s.quads();
        assert_eq!(replayed, s.drawn_quads());
    }

    /// Astryx patch R75: one drawn for moved replays paints all of itself (and its
    /// container's size again around what shows), so a scroll to its end replays it too; with
    /// the switch off, every move draws it again (R68).
    #[crate::test]
    fn a_kept_view_scrolled_to_its_end_is_replayed(cx: &mut TestAppContext) {
        let mut s = Scrolled::open(cx, true);
        s.scroll_on_to(90.);
        let first = s.renders();
        s.scroll_to(200.);
        assert_eq!(s.renders(), first, "replayed");
        let replayed = s.quads();
        assert_eq!(replayed, s.drawn_quads());
        // 5 px into the container, 205 px into the rows: row 6.
        assert_eq!(s.press(25.), (Some(6), Some(6)));
    }

    /// Astryx patch R75: what a moved replay of a kept view with a path, a scroll container of
    /// its own or accessibility nodes draws is what a draw at its new place draws: the path's
    /// tiles and curves moved, the inner container's viewport, the nodes' bounds.
    #[crate::test]
    fn a_kept_view_with_a_path_replays_it_moved(cx: &mut TestAppContext) {
        let mut s = Scrolled::open_with(cx, true, Extra::Path);
        for y in [40., 64., 7.5] {
            s.scroll_on_to(y);
            let (quads, rest) = (s.quads(), s.rest());
            assert_eq!(rest.0.len(), 1, "the path drawn");
            s.redraw();
            assert_eq!((quads, rest), (s.quads(), s.rest()), "at {y}");
            s.scroll_to(0.);
            s.redraw();
        }
    }

    #[crate::test]
    fn a_kept_view_with_a_scroll_container_replays_it_moved(cx: &mut TestAppContext) {
        let mut s = Scrolled::open_with(cx, true, Extra::Nested);
        // To its end (330 - 100 px): the inner container shows at 90-120 px.
        s.scroll_on_to(230.);
        let (quads, rest) = (rounded(s.quads()), s.rest());
        assert_eq!(rest.1.len(), 2, "both scroll containers");
        s.redraw();
        // (Its scrollbar's slices, clipped where they were drawn and moved, differ from a
        // draw's in the fifth decimal of a pixel.)
        assert_eq!((quads, rest), (rounded(s.quads()), s.rest()));
        // A press on the inner container, past the rows: only the canvas's listener hears it.
        assert_eq!(s.press(100.), (None, Some(10)));
    }

    #[crate::test]
    fn a_kept_view_with_accessibility_nodes_replays_them_moved(cx: &mut TestAppContext) {
        let mut s = Scrolled::open_with(cx, true, Extra::Roles);
        // Replayed with a screen reader connected.
        s.scroll_on_to(40.);
        let (quads, rest) = (s.quads(), s.rest());
        assert_eq!(rest.2.len(), 10, "a node for each row");
        s.redraw();
        assert_eq!((quads, rest), (s.quads(), s.rest()));
        assert_eq!(s.press(75.), (Some(3), Some(3)));
    }

    /// Astryx patch R75: a sticky element sticks where the kept view shows, and a view with one
    /// is drawn again when moved, as the element stays where it is.
    #[crate::test]
    fn a_kept_view_with_a_sticky_element_draws_again_when_moved(cx: &mut TestAppContext) {
        let mut s = Scrolled::open_with(cx, true, Extra::Sticky);
        let first = s.renders();
        s.scroll_to(20.);
        s.scroll_to(40.);
        assert_eq!(s.renders(), first + 2, "drawn again at each step");
        assert_eq!(s.counts().refused, Some("a sticky element"));
        let quads = s.quads();
        let band = format!("{:?}", crate::Background::from(crate::rgb(0xabcdef)));
        let band = quads.iter().find(|q| q.ends_with(&band)).expect("the band");
        assert!(
            band.starts_with("Bounds { origin: Point { x: 0px (scaled), y: 40px (scaled) }"),
            "stuck at the scrollport's top: {band}"
        );
        assert_eq!(quads, s.drawn_quads());
    }

    /// Each number in `lines` to a hundredth.
    fn rounded(lines: Vec<String>) -> Vec<String> {
        lines
            .into_iter()
            .map(|line| {
                let (mut out, mut number) = (String::new(), String::new());
                for ch in line.chars().chain(std::iter::once(' ')) {
                    if ch.is_ascii_digit() || ch == '.' || (ch == '-' && number.is_empty()) {
                        number.push(ch);
                        continue;
                    }
                    if !number.is_empty() {
                        match number.parse::<f64>() {
                            Ok(value) => out += &format!("{value:.2}"),
                            Err(_) => out += &number,
                        }
                        number.clear();
                    }
                    out.push(ch);
                }
                out.pop();
                out
            })
            .collect()
    }

    /// Astryx patch R75: an element a kept view drawn for moved replays paints is recorded as
    /// showing only where the view shows (its reuse clip), as without the switch.
    #[crate::test]
    fn painted_elements_show_where_the_kept_view_shows(cx: &mut TestAppContext) {
        let visible = |cx: &mut TestAppContext, moved_reuse: bool| {
            let mut s = Scrolled::open(cx, moved_reuse);
            s.cx.update(|window, _| window.set_record_painted_elements(true));
            // Drawn by the scroll's first step, for moved replays with the switch on.
            s.scroll_to(40.);
            assert_eq!(s.counts().drawn, u64::from(moved_reuse));
            let mut rows: Vec<String> = s.cx.update(|window, _| {
                window
                    .painted_elements()
                    .iter()
                    .filter(|e| e.path.iter().any(|id| id.contains("row")))
                    .map(|e| format!("{:?} {:?}", e.bounds, e.visible_bounds))
                    .collect()
            });
            rows.sort();
            rows
        };
        let moved = visible(cx, true);
        assert_eq!(moved.len(), 10, "every row painted");
        assert_eq!(moved, visible(cx, false));
    }

    /// Astryx patch R75: one that stands still is drawn as it shows, whatever changes in it:
    /// nothing out of view is painted or recorded for a replay. The first step of a scroll
    /// draws it for moved replays, the steps after it replay that draw, and the first change
    /// once it has stood still drops it. Replays and moved draws are counted, for an app's
    /// tests.
    #[crate::test]
    fn a_kept_view_is_drawn_for_moved_replays_only_once_a_scroll_moves_it(cx: &mut TestAppContext) {
        let mut s = Scrolled::open(cx, true);
        let recorded = |s: &mut Scrolled| {
            s.cx.update(|window, _| {
                let operations = &window.rendered_frame.scene.paint_operations;
                operations
                    .iter()
                    .filter(|op| matches!(op, crate::scene::PaintOperation::Reuse(..)))
                    .count()
            })
        };
        s.redraw();
        assert_eq!((s.counts().drawn, s.counts().replayed), (0, 0));
        assert_eq!(recorded(&mut s), 0, "standing still, nothing is recorded");
        s.scroll_to(40.);
        assert_eq!((s.counts().drawn, s.counts().replayed), (1, 0));
        assert!(recorded(&mut s) >= 10, "every row, in view or not");
        s.scroll_to(80.);
        s.scroll_to(120.);
        assert_eq!((s.counts().drawn, s.counts().replayed), (1, 2));
        // A change during the scroll is drawn for moved replays too: the next step replays it.
        s.redraw();
        s.scroll_to(100.);
        assert_eq!((s.counts().drawn, s.counts().replayed), (2, 3));
        // Once it has stood still, a change is drawn as it shows again.
        s.cx.background_executor
            .advance_clock(super::MOVED_REPLAY_HOLD);
        s.redraw();
        assert_eq!((s.counts().drawn, s.counts().replayed), (2, 3));
        assert_eq!(recorded(&mut s), 0, "standing still again");
        // Changed in the frame that moves it: not a scroll (a banner above it came); the next
        // step is, and draws it for moved replays.
        s.root.update(s.cx, |root, cx| {
            root.handle.set_offset(crate::point(px(0.), px(-60.)));
            root.rows.update(cx, |_, cx| cx.notify());
            cx.notify();
        });
        s.cx.run_until_parked();
        assert_eq!((s.counts().drawn, s.counts().replayed), (2, 3));
        assert_eq!(recorded(&mut s), 0, "a change is not a scroll");
        s.scroll_to(50.);
        s.scroll_to(40.);
        assert_eq!((s.counts().drawn, s.counts().replayed), (3, 4));
    }

    #[crate::test]
    fn without_the_switch_a_kept_view_moved_by_a_scroll_draws_again(cx: &mut TestAppContext) {
        let mut s = Scrolled::open(cx, false);
        let first = s.renders();
        s.scroll_to(40.);
        assert_eq!(s.renders(), first + 1);
        assert_eq!(s.press(75.), (Some(3), Some(3)));
    }

    /// A section of a kept page (Astryx patch R84): a bar whose width and color show its value
    /// (and a value from 32 on makes it taller), beside a bar the color of the text style it
    /// inherits, counting its draws.
    struct Section {
        value: u32,
        renders: usize,
    }

    impl Render for Section {
        fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            self.renders += 1;
            let inherited = window.text_style().color;
            let value = self.value as f32;
            div()
                .id("section")
                .on_click(|_, _, _| {})
                .flex()
                .w_full()
                .h(px(if self.value >= 32 { 30. } else { 12. }))
                .child(
                    div()
                        .w(px(20. + value))
                        .h_full()
                        .bg(shade(self.value))
                        .child(format!("{}", self.value)),
                )
                .child(div().w(px(10.)).h_full().bg(inherited))
        }
    }

    fn shade(value: u32) -> crate::Hsla {
        crate::hsla(value as f32 / 16., 0.5, 0.5, 1.)
    }

    /// A page of sections, each kept (R84) or a plain child drawn with the page: the
    /// reference a page of kept sections must draw the same as.
    struct Page {
        sections: Vec<Entity<Section>>,
        stale: Vec<bool>,
        kept: bool,
        gap: f32,
        width: f32,
        text: crate::Hsla,
        renders: usize,
    }

    impl Render for Page {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            self.renders += 1;
            let kept = self.kept;
            div()
                .flex()
                .flex_col()
                .w(px(self.width))
                .text_color(self.text)
                .child(div().h(px(self.gap)).w(px(5.)))
                .children(
                    self.sections
                        .iter()
                        .zip(&self.stale)
                        .map(|(section, &stale)| {
                            if kept {
                                section.clone().kept().stale(stale).into_any_element()
                            } else {
                                section.clone().into_any_element()
                            }
                        }),
                )
        }
    }

    #[derive(Clone, Copy, PartialEq)]
    enum Embed {
        Plain,
        Kept,
        Cached,
    }

    /// A window's root: the page as a plain child, kept, or cached, after `extra` labelled
    /// boxes placed beside it, which move where the page's records start in a frame.
    struct PageRoot {
        page: Entity<Page>,
        embed: Embed,
        extra: usize,
    }

    impl Render for PageRoot {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let page = self.page.clone();
            let extra = (0..self.extra).map(|i| {
                div()
                    .id(("extra", i))
                    .on_click(|_, _, _| {})
                    .absolute()
                    .left(px(500. + 12. * i as f32))
                    .top(px(0.))
                    .size(px(10.))
                    .bg(shade(i as u32))
                    .child("x")
            });
            div().size_full().children(extra).child(match self.embed {
                Embed::Plain => page.into_any_element(),
                Embed::Kept => page.kept().into_any_element(),
                Embed::Cached => page
                    .cached(crate::StyleRefinement::default().w(px(400.)).h(px(300.)))
                    .into_any_element(),
            })
        }
    }

    /// One page in a window, its sections and its root.
    struct OnePage {
        window: WindowHandle<PageRoot>,
        page: Entity<Page>,
        sections: Vec<Entity<Section>>,
    }

    impl OnePage {
        fn open(cx: &mut TestAppContext, embed: Embed, kept: bool) -> Self {
            let sections: Vec<_> = (0..3)
                .map(|i| {
                    cx.new(|_| Section {
                        value: i,
                        renders: 0,
                    })
                })
                .collect();
            let page = cx.new({
                let sections = sections.clone();
                move |_| Page {
                    stale: vec![false; sections.len()],
                    sections,
                    kept,
                    gap: 0.,
                    width: 300.,
                    text: shade(3),
                    renders: 0,
                }
            });
            let window = cx.add_window({
                let page = page.clone();
                move |_, _| PageRoot {
                    page,
                    embed,
                    extra: 0,
                }
            });
            cx.run_until_parked();
            Self {
                window,
                page,
                sections,
            }
        }

        /// What its last frame drew: each quad's and glyph's bounds, clip and color, and the
        /// hitboxes.
        fn quads(&self, cx: &mut TestAppContext) -> Vec<String> {
            let mut quads = self
                .window
                .update(cx, |_, window, _| {
                    let frame = &window.rendered_frame;
                    let quads = frame.scene.quads.iter().map(|quad| {
                        format!(
                            "quad {:?} {:?} {:?}",
                            quad.bounds, quad.content_mask, quad.background
                        )
                    });
                    let glyphs = frame.scene.monochrome_sprites.iter().map(|glyph| {
                        format!(
                            "glyph {:?} {:?} {:?}",
                            glyph.bounds, glyph.content_mask, glyph.color
                        )
                    });
                    let hitboxes = frame
                        .hitboxes
                        .iter()
                        .map(|hitbox| format!("hitbox {:?}", hitbox.bounds));
                    quads.chain(glyphs).chain(hitboxes).collect::<Vec<_>>()
                })
                .unwrap();
            quads.sort();
            quads
        }
    }

    /// A page of kept sections in a kept page, and the same page drawn whole in another
    /// window, changed alike, step by step (Astryx patch R84).
    struct Pages {
        kept: OnePage,
        plain: OnePage,
    }

    impl Pages {
        fn open(cx: &mut TestAppContext) -> Self {
            Self::open_with(cx, Embed::Kept)
        }

        fn open_with(cx: &mut TestAppContext, embed: Embed) -> Self {
            Self {
                kept: OnePage::open(cx, embed, true),
                plain: OnePage::open(cx, Embed::Plain, false),
            }
        }

        /// Changes both pages and draws them, as a push that notifies the page does.
        fn page(&self, cx: &mut TestAppContext, f: impl Fn(&mut Page)) {
            for one in [&self.kept, &self.plain] {
                one.page.update(cx, |page, cx| {
                    f(page);
                    cx.notify();
                });
            }
            cx.run_until_parked();
        }

        /// Gives a section a new value, notifying it, or (`notify` false) through its page,
        /// which calls it stale for the frame that draws it (`ViewElement::stale`).
        fn section(&self, cx: &mut TestAppContext, index: usize, value: u32, notify: bool) {
            for one in [&self.kept, &self.plain] {
                one.sections[index].update(cx, |section, cx| {
                    section.value = value;
                    if notify {
                        cx.notify();
                    }
                });
                if !notify {
                    one.page.update(cx, |page, cx| {
                        page.stale[index] = true;
                        cx.notify();
                    });
                }
            }
            cx.run_until_parked();
            for one in [&self.kept, &self.plain] {
                one.page.update(cx, |page, _| page.stale[index] = false);
            }
        }

        /// Draws both windows' roots alone with one more box before the page, as a notify of
        /// the root does: the kept page is replayed whole, its sections with it, its records
        /// further on in the frame than in the last.
        fn root(&self, cx: &mut TestAppContext) {
            for one in [&self.kept, &self.plain] {
                one.window
                    .update(cx, |root, _, cx| {
                        root.extra += 1;
                        cx.notify();
                    })
                    .unwrap();
            }
            cx.run_until_parked();
        }

        /// Draws both windows from scratch (`Window::refresh`).
        fn refresh(&self, cx: &mut TestAppContext) {
            for one in [&self.kept, &self.plain] {
                one.window
                    .update(cx, |_, window, _| window.refresh())
                    .unwrap();
            }
            cx.run_until_parked();
        }

        /// The kept page's draws and each of its sections'.
        fn renders(&self, cx: &mut TestAppContext) -> (usize, Vec<usize>) {
            let page = self.kept.page.read_with(cx, |page, _| page.renders);
            let sections = self
                .kept
                .sections
                .iter()
                .map(|section| section.read_with(cx, |section, _| section.renders))
                .collect();
            (page, sections)
        }

        /// The kept page drew what the page drawn whole drew.
        fn assert_same(&self, cx: &mut TestAppContext, step: &str) {
            let kept = self.kept.quads(cx);
            assert!(!kept.is_empty(), "{step}: nothing drawn");
            assert_eq!(
                kept,
                self.plain.quads(cx),
                "{step}: the kept page drew otherwise"
            );
        }
    }

    /// Astryx patch R84: kept sections of a kept page that is drawn again replay their last
    /// frame when nothing they read changed, and draw what the page drawn whole draws.
    #[crate::test]
    fn kept_sections_of_a_page_drawn_again_replay_when_nothing_they_read_changed(
        cx: &mut TestAppContext,
    ) {
        let pages = Pages::open(cx);
        pages.assert_same(cx, "opened");
        let (page, sections) = pages.renders(cx);
        let nodes = pages
            .kept
            .window
            .update(cx, |_, window, _| window.layout_node_count())
            .unwrap();
        for push in 1..=3 {
            pages.page(cx, |_| {});
            pages.assert_same(cx, "a push");
            assert_eq!(
                pages.renders(cx),
                (page + push, sections.clone()),
                "push {push}"
            );
        }
        assert_eq!(
            pages
                .kept
                .window
                .update(cx, |_, window, _| window.layout_node_count())
                .unwrap(),
            nodes,
            "the kept sections' layout nodes are kept, not lost or duplicated"
        );
    }

    /// Astryx patch R84: a kept section inside a kept page drawn again is drawn again when
    /// something it reads changed: notified, called stale by its page, moved or resized, or
    /// under another text style; and all of them after a refresh. The equivalence test: each
    /// step's frame is the frame of the same page drawn whole, checked before the draws are
    /// counted, so a section that should draw again and replays its stale frame fails it
    /// (planted: the stale call, the notify or the bounds ignored under a kept view drawn
    /// again; the text style ignored at the layout is caught at the prepaint, by its key).
    #[crate::test]
    fn a_kept_section_draws_again_when_what_it_reads_changed(cx: &mut TestAppContext) {
        let pages = Pages::open(cx);
        let (_, first) = pages.renders(cx);
        let drawn = |more: [usize; 3]| -> Vec<usize> {
            first.iter().zip(more).map(|(a, b)| a + b).collect()
        };

        pages.section(cx, 1, 7, true);
        pages.assert_same(cx, "a section notified");
        assert_eq!(pages.renders(cx).1, drawn([0, 1, 0]), "notified");

        pages.section(cx, 2, 9, false);
        pages.assert_same(cx, "a section called stale");
        assert_eq!(pages.renders(cx).1, drawn([0, 1, 1]), "called stale");

        pages.page(cx, |_| {});
        pages.assert_same(cx, "a push after");
        assert_eq!(pages.renders(cx).1, drawn([0, 1, 1]), "then kept again");

        pages.section(cx, 0, 40, true);
        pages.assert_same(cx, "a section grew");
        assert_eq!(
            pages.renders(cx).1,
            drawn([1, 2, 2]),
            "a taller section moves those after it"
        );

        pages.page(cx, |page| page.gap = 13.);
        pages.assert_same(cx, "the sections moved");
        assert_eq!(pages.renders(cx).1, drawn([2, 3, 3]), "moved");

        pages.page(cx, |page| page.width = 240.);
        pages.assert_same(cx, "the sections resized");
        assert_eq!(pages.renders(cx).1, drawn([3, 4, 4]), "resized");

        pages.page(cx, |page| page.text = shade(11));
        pages.assert_same(cx, "another text style");
        assert_eq!(pages.renders(cx).1, drawn([4, 5, 5]), "another text style");

        pages.refresh(cx);
        pages.assert_same(cx, "refreshed");
        assert_eq!(pages.renders(cx).1, drawn([5, 6, 6]), "refreshed");

        pages.page(cx, |_| {});
        pages.assert_same(cx, "a push after a refresh");
        assert_eq!(pages.renders(cx).1, drawn([5, 6, 6]), "and kept again");
    }

    /// Astryx patch R84: a kept page replayed whole carries its sections without drawing
    /// them, so what they recorded is of an older frame than the last: the page's next draw
    /// draws them again (a frame later, replayed again) rather than replay what is no longer
    /// in the last frame.
    #[crate::test]
    fn a_kept_section_draws_again_after_its_page_was_replayed_whole(cx: &mut TestAppContext) {
        let pages = Pages::open(cx);
        pages.page(cx, |_| {});
        let (page, first) = pages.renders(cx);
        let drawn = |more: usize| -> Vec<usize> { first.iter().map(|n| n + more).collect() };

        pages.root(cx);
        pages.assert_same(cx, "the page replayed");
        assert_eq!(
            pages.renders(cx),
            (page, drawn(0)),
            "the page replayed whole"
        );

        pages.page(cx, |_| {});
        pages.assert_same(cx, "a push after the page was replayed");
        assert_eq!(
            pages.renders(cx),
            (page + 1, drawn(1)),
            "its sections drawn again"
        );

        pages.page(cx, |_| {});
        pages.assert_same(cx, "the next push");
        assert_eq!(
            pages.renders(cx),
            (page + 2, drawn(1)),
            "and replayed again"
        );

        pages.section(cx, 1, 5, false);
        pages.root(cx);
        pages.root(cx);
        pages.section(cx, 2, 6, true);
        pages.assert_same(cx, "a section changed after replays");
        pages.page(cx, |_| {});
        pages.assert_same(cx, "a push after that");
    }

    /// Astryx patch R84 leaves a cached view as it was: a kept view under a cached view
    /// that is drawn again is drawn again.
    #[crate::test]
    fn kept_sections_of_a_cached_page_drawn_again_draw_again(cx: &mut TestAppContext) {
        let pages = Pages::open_with(cx, Embed::Cached);
        let (page, sections) = pages.renders(cx);
        pages.page(cx, |_| {});
        assert_eq!(
            pages.renders(cx),
            (page + 1, sections.iter().map(|n| n + 1).collect())
        );
        pages.assert_same(cx, "a cached page drawn again");
    }

    struct Label(&'static str);

    impl RenderOnce for Label {
        fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
            div()
        }
    }

    /// Astryx patch R10: a parent reaches the view inside, or takes it out.
    #[test]
    fn a_parent_reaches_the_view_inside() {
        let mut element = ViewElement::new(Label("docs"));
        assert_eq!(element.view_mut().map(|label| label.0), Some("docs"));
        assert_eq!(element.take_view().map(|label| label.0), Some("docs"));
        assert!(element.view_mut().is_none());
    }
}
