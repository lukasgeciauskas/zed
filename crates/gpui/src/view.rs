use crate::{
    AnyElement, AnyEntity, AnyWeakEntity, App, AvailableSpace, Bounds, ContentMask, Context,
    Element, ElementId, Entity, EntityId, GlobalElementId, InspectorElementId, IntoElement,
    LayoutId, LineLayoutIndex, PaintIndex, Pixels, PrepaintStateIndex, Render, RenderOnce, Size,
    Style, StyleRefinement, TextStyle, WeakEntity,
};
use crate::{Empty, Window};
use anyhow::Result;
use gpui_util::collections::FxHashSet;
use refineable::Refineable;
use std::mem;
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
    /// The window's draw in which the ranges were recorded (Astryx patch R71).
    recorded_in: u64,
    /// The entities the view accessed while it was last drawn, in any phase,
    /// restored when its prepaint is reused so the window stays subscribed.
    accessed_entities: FxHashSet<EntityId>,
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
                // Astryx patch R71: inside a cached view that draws again, a view may still
                // reuse its last frame when the frame just drawn recorded it (its ranges point
                // into that frame). Upstream drew it again whenever a view around it did: when
                // an ancestor was reused whole, the ranges it recorded are an older frame's.
                let recorded_just_before = element_state
                    .as_ref()
                    .is_some_and(|state| state.recorded_in.wrapping_add(1) == window.draw_count);
                if let Some(mut element_state) = element_state
                    && element_state.cache_key.matches(&cache_key)
                    && !window.dirty_views.contains(&entity_id)
                    && !window.refreshing
                    && (!window.nested_refresh || recorded_just_before)
                    && !stale
                {
                    let prepaint_start = window.prepaint_index();
                    window.reuse_prepaint(element_state.prepaint_range.clone());
                    cx.entities
                        .extend_accessed(element_state.accessed_entities.iter().copied());
                    let prepaint_end = window.prepaint_index();
                    element_state.prepaint_range = prepaint_start..prepaint_end;
                    element_state.recorded_in = window.draw_count;

                    return (None, element_state);
                }

                let refreshing = mem::replace(&mut window.nested_refresh, true);
                let prepaint_start = window.prepaint_index();
                let (element, accessed_entities) = cx.detect_accessed_entities(|cx| {
                    let mut element = render(window, cx);
                    element.layout_as_root(Size::<AvailableSpace>::from(bounds.size), window, cx);
                    element.prepaint_at(bounds.origin, window, cx);
                    element
                });

                let prepaint_end = window.prepaint_index();
                window.nested_refresh = refreshing;

                (
                    Some(element),
                    ViewElementState {
                        accessed_entities,
                        prepaint_range: prepaint_start..prepaint_end,
                        paint_range: PaintIndex::default()..PaintIndex::default(),
                        cache_key,
                        recorded_in: window.draw_count,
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
        let reusable = !stale
            && !window.refreshing
            && !window.dirty_views.contains(&entity_id)
            && !window.is_inspector_picking(cx);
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
        // Drawn again: everything kept under it is drawn again too, as under a cached view
        // drawn again.
        let refreshing = mem::replace(&mut window.refreshing, true);
        let (states_start, lines_start) = window.layout_record_index();
        let ((element, root), accessed) = cx.detect_accessed_entities(|cx| {
            let mut element = render(window, cx);
            let root = element.request_layout(window, cx);
            (element, root)
        });
        let (states_end, lines_end) = window.layout_record_index();
        window.refreshing = refreshing;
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
                if !rendered
                    && let Some(mut element_state) = element_state
                    && element_state.cache_key.matches(&cache_key)
                {
                    let prepaint_start = window.prepaint_index();
                    window.reuse_prepaint(element_state.prepaint_range.clone());
                    cx.entities
                        .extend_accessed(element_state.accessed_entities.iter().copied());
                    let prepaint_end = window.prepaint_index();
                    element_state.prepaint_range = prepaint_start..prepaint_end;
                    element_state.recorded_in = window.draw_count;
                    return ((None, (root, states, lines)), element_state);
                }

                let refreshing = mem::replace(&mut window.refreshing, true);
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
                (
                    (Some(element), kept),
                    ViewElementState {
                        accessed_entities,
                        prepaint_range: prepaint_start..prepaint_end,
                        paint_range: PaintIndex::default()..PaintIndex::default(),
                        cache_key,
                        recorded_in: window.draw_count,
                    },
                )
            });
        let (root, states, lines) = kept;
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
                    if let Some(element) = element {
                        // Astryx patch R71: a view drawing again marks a nested refresh, not
                        // a window-wide one.
                        let refreshing = mem::replace(&mut window.nested_refresh, true);
                        let ((), accessed_entities) =
                            cx.detect_accessed_entities(|cx| element.paint(window, cx));
                        element_state.accessed_entities.extend(accessed_entities);
                        window.nested_refresh = refreshing;
                        element_state.cache_key.opacity = opacity;
                        element_state.cache_key.transform = transform;
                    } else {
                        window.reuse_paint(element_state.paint_range.clone());
                        if element_state.cache_key.opacity.to_bits() != opacity.to_bits()
                            || element_state.cache_key.transform != transform
                        {
                            window.request_animation_frame();
                        }
                    }

                    let paint_end = window.paint_index();
                    element_state.paint_range = paint_start..paint_end;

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
        App, AppContext as _, Bounds, Context, Entity, IntoElement, ParentElement, Pixels, Render,
        RenderOnce, Styled, TestAppContext, Window, WindowHandle, canvas, div, px,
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

/// Astryx patch R71: a cached view inside a cached view that draws again.
#[cfg(test)]
mod nested_cache_tests {
    use crate::{
        AppContext as _, Bounds, Context, Entity, InteractiveElement as _, IntoElement,
        ParentElement, Pixels, Render, StyleRefinement, Styled, TestAppContext, Window,
        WindowHandle, div, px, relative,
    };

    /// The inner view: counts its draws.
    struct Leaf {
        renders: usize,
    }

    impl Render for Leaf {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            self.renders += 1;
            div().size_full().debug_selector(|| "leaf".into())
        }
    }

    /// A cached row: the leaf as a cached view, then a label of its own after it (a label
    /// that changes moves nothing before it).
    struct Row {
        label: usize,
        renders: usize,
        leaf: Entity<Leaf>,
    }

    impl Render for Row {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            self.renders += 1;
            let mut style = StyleRefinement::default();
            style.size.width = Some(relative(1.).into());
            style.size.height = Some(px(20.).into());
            div()
                .flex()
                .w(px(200.))
                .h(px(20.))
                .child(
                    div()
                        .w(px(50.))
                        .h(px(20.))
                        .child(crate::AnyView::from(self.leaf.clone()).cached(style)),
                )
                .child(div().w(px(10. + self.label as f32)).h(px(20.)))
        }
    }

    /// The window's root, uncached: a box of its own above the row, a cached view.
    struct Page {
        counter: usize,
        row: Entity<Row>,
    }

    impl Render for Page {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let mut style = StyleRefinement::default();
            style.size.width = Some(px(200.).into());
            style.size.height = Some(px(20.).into());
            div()
                .flex()
                .flex_col()
                .child(div().w(px(self.counter as f32 + 1.)).h(px(5.)))
                .child(crate::AnyView::from(self.row.clone()).cached(style))
        }
    }

    struct Fixture {
        window: WindowHandle<Page>,
        row: Entity<Row>,
        leaf: Entity<Leaf>,
    }

    impl Fixture {
        fn open(cx: &mut TestAppContext) -> Self {
            let leaf = cx.new(|_| Leaf { renders: 0 });
            let row = cx.new({
                let leaf = leaf.clone();
                move |_| Row {
                    label: 0,
                    renders: 0,
                    leaf,
                }
            });
            let window = cx.add_window({
                let row = row.clone();
                move |_, _| Page { counter: 0, row }
            });
            cx.run_until_parked();
            Self { window, row, leaf }
        }

        fn renders(&self, cx: &mut TestAppContext) -> (usize, usize) {
            (
                self.row.read_with(cx, |row, _| row.renders),
                self.leaf.read_with(cx, |leaf, _| leaf.renders),
            )
        }

        /// Where the last frame has the leaf, drawn or replayed.
        fn leaf_bounds(&self, cx: &mut TestAppContext) -> Option<Bounds<Pixels>> {
            self.window
                .update(cx, |_, window, _| {
                    window.rendered_frame.debug_bounds.get("leaf").copied()
                })
                .unwrap()
        }

        fn change_row(&self, cx: &mut TestAppContext) {
            self.row.update(cx, |row, cx| {
                row.label += 1;
                cx.notify();
            });
            cx.run_until_parked();
        }

        fn change_page(&self, cx: &mut TestAppContext) {
            self.window
                .update(cx, |page, _, cx| {
                    page.counter += 1;
                    cx.notify();
                })
                .unwrap();
            cx.run_until_parked();
        }
    }

    #[crate::test]
    fn a_cached_view_is_kept_while_the_cached_view_around_it_draws_again(cx: &mut TestAppContext) {
        let f = Fixture::open(cx);
        assert_eq!(f.renders(cx), (1, 1));
        let first = f.leaf_bounds(cx).expect("the leaf is in the frame");

        // The row draws again; the leaf, unchanged and in the same place, is replayed.
        f.change_row(cx);
        assert_eq!(f.renders(cx), (2, 1), "the leaf is kept");
        assert_eq!(
            f.leaf_bounds(cx),
            Some(first),
            "and still in the frame, where it was"
        );
        f.change_row(cx);
        assert_eq!(f.renders(cx), (3, 1), "frame after frame");
        assert_eq!(f.leaf_bounds(cx), Some(first));
    }

    #[crate::test]
    fn a_nested_view_whose_ranges_are_older_than_the_last_frame_draws_again(
        cx: &mut TestAppContext,
    ) {
        let f = Fixture::open(cx);
        // The page draws again and the row, reused whole, is moved down by nothing; the
        // leaf's prepaint does not run, so what it recorded is the first frame's.
        f.change_page(cx);
        assert_eq!(f.renders(cx), (1, 1));
        // Now the row draws again: the leaf's ranges point into a frame two draws old, so it
        // is drawn again rather than replayed from the wrong frame.
        f.change_row(cx);
        assert_eq!(f.renders(cx), (2, 2));
        assert!(f.leaf_bounds(cx).is_some());
        // From then on it is kept while the row draws again.
        f.change_row(cx);
        assert_eq!(f.renders(cx), (3, 2), "kept");
    }

    #[crate::test]
    fn a_window_wide_refresh_and_a_notified_leaf_still_draw(cx: &mut TestAppContext) {
        let f = Fixture::open(cx);
        f.window
            .update(cx, |_, window, _| window.refresh())
            .unwrap();
        cx.run_until_parked();
        assert_eq!(f.renders(cx), (2, 2), "a refresh draws every view");
        f.leaf.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
        assert_eq!(f.renders(cx).1, 3, "a notified leaf draws inside its row");
    }
}
