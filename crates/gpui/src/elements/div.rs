//! Div is the central, reusable element that most GPUI trees will be built from.
//! It functions as a container for other elements, and provides a number of
//! useful features for laying out and styling its children as well as binding
//! mouse events and action handlers. It is meant to be similar to the HTML `<div>`
//! element, but for GPUI.
//!
//! # Build your own div
//!
//! GPUI does not directly provide APIs for stateful, multi step events like `click`
//! and `drag`. We want GPUI users to be able to build their own abstractions for
//! their own needs. However, as a UI framework, we're also obliged to provide some
//! building blocks to make the process of building your own elements easier.
//! For this we have the [`Interactivity`] and the [`StyleRefinement`] structs, as well
//! as several associated traits. Together, these provide the full suite of Dom-like events
//! and Tailwind-like styling that you can use to build your own custom elements. Div is
//! constructed by combining these two systems into an all-in-one element.

use super::scroll_snap::SnapStrategy;
use super::smooth_scroll::{InputOutcome, ScrollMotion, offset_of, position_of};
use crate::{
    Action, AnyDrag, AnyElement, AnyTooltip, AnyView, App, BackGestureEvent, Bounds, ClickEvent,
    DispatchPhase, Display, Element, ElementId, Entity, EntityId, ExternalDragPayload,
    ExternalDragPayloadSource, FileDropEvent, FocusHandle, Global, GlobalElementId, Hitbox,
    HitboxBehavior, HitboxId, InspectorElementId, IsZero, KeyContext, KeyDownEvent, KeyUpEvent,
    KeyboardButton, KeyboardClickEvent, LayoutId, LongPressEvent, ModifiersChangedEvent,
    MouseButton, MouseClickEvent, MouseDownEvent, MouseExitEvent, MouseMoveEvent,
    MousePressureEvent, MouseUpEvent, OngoingScroll, Overflow, ParentElement, PinchEvent, Pixels,
    Point, Render, ScrollEvent, ScrollSource, SharedString, Size, Style, StyleRefinement, Styled,
    Task, TooltipId, TouchPhase, Visibility, Window, WindowControlArea, point, px, size,
};
use gpui_util::{ResultExt, collections::FxHashMap};
use refineable::Refineable;
use smallvec::SmallVec;
use std::{
    any::{Any, TypeId},
    cell::{Cell, RefCell},
    cmp::Ordering,
    fmt::Debug,
    marker::PhantomData,
    mem,
    rc::Rc,
    sync::Arc,
    time::Duration,
};

use super::ImageCacheProvider;

#[cfg(feature = "stacker")]
type StackSafe<T> = stacksafe::StackSafe<T>;
#[cfg(not(feature = "stacker"))]
type StackSafe<T> = T;

const DRAG_THRESHOLD: f64 = 2.;
const DEFAULT_TOOLTIP_SHOW_DELAY: Duration = Duration::from_millis(500);
const HOVERABLE_TOOLTIP_HIDE_DELAY: Duration = Duration::from_millis(500);

/// The styling information for a given group.
pub struct GroupStyle {
    /// The identifier for this group.
    pub group: SharedString,

    /// The specific style refinement that this group would apply
    /// to its children.
    pub style: Box<StyleRefinement>,
}

/// An event for when a drag is moving over this element, with the given state type.
pub struct DragMoveEvent<T> {
    /// The mouse move event that triggered this drag move event.
    pub event: MouseMoveEvent,

    /// The bounds of this element.
    pub bounds: Bounds<Pixels>,
    drag: PhantomData<T>,
    dragged_item: Arc<dyn Any>,
}

impl<T: 'static> DragMoveEvent<T> {
    /// Returns the drag state for this event.
    pub fn drag<'b>(&self, cx: &'b App) -> &'b T {
        cx.active_drag
            .as_ref()
            .and_then(|drag| drag.value.downcast_ref::<T>())
            .expect("DragMoveEvent is only valid when the stored active drag is of the same type.")
    }

    /// An item that is about to be dropped.
    pub fn dragged_item(&self) -> &dyn Any {
        self.dragged_item.as_ref()
    }
}

impl Interactivity {
    /// Create an `Interactivity`, capturing the caller location in debug mode.
    #[cfg(any(feature = "inspector", debug_assertions))]
    #[track_caller]
    pub fn new() -> Interactivity {
        Interactivity {
            source_location: Some(core::panic::Location::caller()),
            ..Default::default()
        }
    }

    /// Create an `Interactivity`, capturing the caller location in debug mode.
    #[cfg(not(any(feature = "inspector", debug_assertions)))]
    pub fn new() -> Interactivity {
        Interactivity::default()
    }

    /// Gets the source location of construction. Returns `None` when not in debug mode.
    pub fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        #[cfg(any(feature = "inspector", debug_assertions))]
        {
            self.source_location
        }

        #[cfg(not(any(feature = "inspector", debug_assertions)))]
        {
            None
        }
    }

    /// Bind the given callback to the mouse down event for the given mouse button, during the bubble phase.
    /// The imperative API equivalent of [`InteractiveElement::on_mouse_down`].
    ///
    /// See [`Context::listener`](crate::Context::listener) to get access to the view state from this callback.
    pub fn on_mouse_down(
        &mut self,
        button: MouseButton,
        listener: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
    ) {
        self.mouse_down_listeners
            .push(Box::new(move |event, phase, hitbox, window, cx| {
                if phase == DispatchPhase::Bubble
                    && event.button == button
                    && hitbox.is_hovered(window)
                {
                    (listener)(event, window, cx)
                }
            }));
    }

    /// Bind the given callback to the mouse down event for any button, during the capture phase.
    /// The imperative API equivalent of [`InteractiveElement::capture_any_mouse_down`].
    ///
    /// See [`Context::listener`](crate::Context::listener) to get access to a view's state from this callback.
    pub fn capture_any_mouse_down(
        &mut self,
        listener: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
    ) {
        self.mouse_down_listeners
            .push(Box::new(move |event, phase, hitbox, window, cx| {
                if phase == DispatchPhase::Capture && hitbox.is_hovered(window) {
                    (listener)(event, window, cx)
                }
            }));
    }

    /// Bind the given callback to the mouse down event for any button, during the bubble phase.
    /// The imperative API equivalent to [`InteractiveElement::on_any_mouse_down`].
    ///
    /// See [`Context::listener`](crate::Context::listener) to get access to a view's state from this callback.
    pub fn on_any_mouse_down(
        &mut self,
        listener: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
    ) {
        self.mouse_down_listeners
            .push(Box::new(move |event, phase, hitbox, window, cx| {
                if phase == DispatchPhase::Bubble && hitbox.is_hovered(window) {
                    (listener)(event, window, cx)
                }
            }));
    }

    /// Bind the given callback to the mouse pressure event, during the bubble phase
    /// the imperative API equivalent to [`InteractiveElement::on_mouse_pressure`].
    ///
    /// See [`Context::listener`](crate::Context::listener) to get access to a view's state from this callback.
    pub fn on_mouse_pressure(
        &mut self,
        listener: impl Fn(&MousePressureEvent, &mut Window, &mut App) + 'static,
    ) {
        self.mouse_pressure_listeners
            .push(Box::new(move |event, phase, hitbox, window, cx| {
                if phase == DispatchPhase::Bubble && hitbox.is_hovered(window) {
                    (listener)(event, window, cx)
                }
            }));
    }

    /// Bind the given callback to the mouse pressure event, during the capture phase
    /// the imperative API equivalent to [`InteractiveElement::on_mouse_pressure`].
    ///
    /// See [`Context::listener`](crate::Context::listener) to get access to a view's state from this callback.
    pub fn capture_mouse_pressure(
        &mut self,
        listener: impl Fn(&MousePressureEvent, &mut Window, &mut App) + 'static,
    ) {
        self.mouse_pressure_listeners
            .push(Box::new(move |event, phase, hitbox, window, cx| {
                if phase == DispatchPhase::Capture && hitbox.is_hovered(window) {
                    (listener)(event, window, cx)
                }
            }));
    }

    /// Bind the given callback to the mouse up event for the given button, during the bubble phase.
    /// The imperative API equivalent to [`InteractiveElement::on_mouse_up`].
    ///
    /// See [`Context::listener`](crate::Context::listener) to get access to a view's state from this callback.
    pub fn on_mouse_up(
        &mut self,
        button: MouseButton,
        listener: impl Fn(&MouseUpEvent, &mut Window, &mut App) + 'static,
    ) {
        self.mouse_up_listeners
            .push(Box::new(move |event, phase, hitbox, window, cx| {
                if phase == DispatchPhase::Bubble
                    && event.button == button
                    && hitbox.is_hovered(window)
                {
                    (listener)(event, window, cx)
                }
            }));
    }

    /// Bind the given callback to the mouse up event for any button, during the capture phase.
    /// The imperative API equivalent to [`InteractiveElement::capture_any_mouse_up`].
    ///
    /// See [`Context::listener`](crate::Context::listener) to get access to a view's state from this callback.
    pub fn capture_any_mouse_up(
        &mut self,
        listener: impl Fn(&MouseUpEvent, &mut Window, &mut App) + 'static,
    ) {
        self.mouse_up_listeners
            .push(Box::new(move |event, phase, hitbox, window, cx| {
                if phase == DispatchPhase::Capture && hitbox.is_hovered(window) {
                    (listener)(event, window, cx)
                }
            }));
    }

    /// Bind the given callback to the mouse up event for any button, during the bubble phase.
    /// The imperative API equivalent to [`Interactivity::on_any_mouse_up`].
    ///
    /// See [`Context::listener`](crate::Context::listener) to get access to a view's state from this callback.
    pub fn on_any_mouse_up(
        &mut self,
        listener: impl Fn(&MouseUpEvent, &mut Window, &mut App) + 'static,
    ) {
        self.mouse_up_listeners
            .push(Box::new(move |event, phase, hitbox, window, cx| {
                if phase == DispatchPhase::Bubble && hitbox.is_hovered(window) {
                    (listener)(event, window, cx)
                }
            }));
    }

    /// Bind the given callback to the mouse down event, on any button, during the capture phase,
    /// when the mouse is outside of the bounds of this element.
    /// The imperative API equivalent to [`InteractiveElement::on_mouse_down_out`].
    ///
    /// See [`Context::listener`](crate::Context::listener) to get access to a view's state from this callback.
    pub fn on_mouse_down_out(
        &mut self,
        listener: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
    ) {
        self.mouse_down_listeners
            .push(Box::new(move |event, phase, hitbox, window, cx| {
                if phase == DispatchPhase::Capture
                    && !window.has_active_prompt()
                    && !hitbox.contains(&window.mouse_position())
                {
                    (listener)(event, window, cx)
                }
            }));
    }

    /// Bind the given callback to the mouse up event, for the given button, during the capture phase,
    /// when the mouse is outside of the bounds of this element.
    /// The imperative API equivalent to [`InteractiveElement::on_mouse_up_out`].
    ///
    /// See [`Context::listener`](crate::Context::listener) to get access to a view's state from this callback.
    pub fn on_mouse_up_out(
        &mut self,
        button: MouseButton,
        listener: impl Fn(&MouseUpEvent, &mut Window, &mut App) + 'static,
    ) {
        self.mouse_up_listeners
            .push(Box::new(move |event, phase, hitbox, window, cx| {
                if phase == DispatchPhase::Capture
                    && event.button == button
                    && !hitbox.is_hovered(window)
                {
                    (listener)(event, window, cx);
                }
            }));
    }

    /// Bind the given callback to the mouse move event, during the bubble phase.
    /// The imperative API equivalent to [`InteractiveElement::on_mouse_move`].
    ///
    /// See [`Context::listener`](crate::Context::listener) to get access to a view's state from this callback.
    pub fn on_mouse_move(
        &mut self,
        listener: impl Fn(&MouseMoveEvent, &mut Window, &mut App) + 'static,
    ) {
        self.mouse_move_listeners
            .push(Box::new(move |event, phase, hitbox, window, cx| {
                if phase == DispatchPhase::Bubble && hitbox.is_hovered(window) {
                    (listener)(event, window, cx);
                }
            }));
    }

    /// Bind the given callback to the mouse exit event, during the bubble phase.
    /// The imperative API equivalent to [`InteractiveElement::on_mouse_exit`].
    ///
    /// See [`Context::listener`](crate::Context::listener) to get access to a view's state from this callback.
    pub fn on_mouse_exit(
        &mut self,
        listener: impl Fn(&MouseExitEvent, &mut Window, &mut App) + 'static,
    ) {
        self.mouse_exit_listeners
            .push(Box::new(move |event, phase, hitbox, window, cx| {
                if phase == DispatchPhase::Bubble && hitbox.is_hovered(window) {
                    (listener)(event, window, cx);
                }
            }));
    }

    /// Bind the given callback to [`FileDropEvent::Exited`] when a platform file drag
    /// leaves this element's window while the element is hovered.
    ///
    /// This is a window-local exit event, not notification that the platform drag session ended.
    /// The imperative API equivalent to [`InteractiveElement::on_file_drop_exit`].
    ///
    /// See [`Context::listener`](crate::Context::listener) to get access to a view's state from this callback.
    pub fn on_file_drop_exit(
        &mut self,
        listener: impl Fn(&FileDropEvent, &mut Window, &mut App) + 'static,
    ) {
        self.file_drop_exit_listeners
            .push(Box::new(move |event, phase, hitbox, window, cx| {
                if phase == DispatchPhase::Bubble
                    && matches!(event, FileDropEvent::Exited)
                    && hitbox.id.is_hovered_ignoring_last_input(window)
                {
                    (listener)(event, window, cx);
                }
            }));
    }

    /// Bind the given callback to the mouse drag event of the given type. Note that this
    /// will be called for all move events, inside or outside of this element, as long as the
    /// drag was started with this element under the mouse. Useful for implementing draggable
    /// UIs that don't conform to a drag and drop style interaction, like resizing.
    /// The imperative API equivalent to [`InteractiveElement::on_drag_move`].
    ///
    /// See [`Context::listener`](crate::Context::listener) to get access to a view's state from this callback.
    pub fn on_drag_move<T>(
        &mut self,
        listener: impl Fn(&DragMoveEvent<T>, &mut Window, &mut App) + 'static,
    ) where
        T: 'static,
    {
        self.mouse_move_listeners
            .push(Box::new(move |event, phase, hitbox, window, cx| {
                if phase == DispatchPhase::Capture
                    && let Some(drag) = &cx.active_drag
                    && drag.value.as_ref().type_id() == TypeId::of::<T>()
                {
                    (listener)(
                        &DragMoveEvent {
                            event: event.clone(),
                            bounds: hitbox.bounds,
                            drag: PhantomData,
                            dragged_item: Arc::clone(&drag.value),
                        },
                        window,
                        cx,
                    );
                }
            }));
    }

    /// Bind the given callback to scroll events during the bubble phase.
    /// The imperative API equivalent to [`InteractiveElement::on_scroll`].
    ///
    /// See [`Context::listener`](crate::Context::listener) to get access to a view's state from this callback.
    pub fn on_scroll(&mut self, listener: impl Fn(&ScrollEvent, &mut Window, &mut App) + 'static) {
        self.scroll_listeners
            .push(Box::new(move |event, phase, hitbox, window, cx| {
                if phase == DispatchPhase::Bubble && hitbox.should_handle_scroll(window) {
                    (listener)(event, window, cx);
                }
            }));
    }

    /// The former name of [`Interactivity::on_scroll`].
    #[deprecated(note = "renamed to `on_scroll`")]
    pub fn on_scroll_wheel(
        &mut self,
        listener: impl Fn(&ScrollEvent, &mut Window, &mut App) + 'static,
    ) {
        self.on_scroll(listener);
    }

    /// Bind the given callback to pinch gesture events during the bubble phase.
    ///
    /// See [`Context::listener`](crate::Context::listener) to get access to a view's state from this callback.
    pub fn on_pinch(&mut self, listener: impl Fn(&PinchEvent, &mut Window, &mut App) + 'static) {
        self.pinch_listeners
            .push(Box::new(move |event, phase, hitbox, window, cx| {
                if phase == DispatchPhase::Bubble && hitbox.is_hovered(window) {
                    (listener)(event, window, cx);
                }
            }));
    }

    /// Bind the given callback to back-navigation gestures that start over this element.
    /// The imperative API equivalent to [`InteractiveElement::on_back_gesture`].
    ///
    /// See [`Context::listener`](crate::Context::listener) to get access to a view's state from this callback.
    pub fn on_back_gesture(
        &mut self,
        listener: impl Fn(&BackGestureEvent, &mut Window, &mut App) + 'static,
    ) {
        self.back_gesture_listeners
            .push(Box::new(move |event, phase, hitbox, window, cx| {
                if phase == DispatchPhase::Bubble && hitbox.is_hovered(window) {
                    (listener)(event, window, cx);
                    window.prevent_default();
                    cx.stop_propagation();
                }
            }));
    }

    /// Bind the given callback to pinch gesture events during the capture phase.
    ///
    /// See [`Context::listener`](crate::Context::listener) to get access to a view's state from this callback.
    pub fn capture_pinch(
        &mut self,
        listener: impl Fn(&PinchEvent, &mut Window, &mut App) + 'static,
    ) {
        self.pinch_listeners
            .push(Box::new(move |event, phase, _hitbox, window, cx| {
                if phase == DispatchPhase::Capture {
                    (listener)(event, window, cx);
                } else {
                    cx.propagate();
                }
            }));
    }

    /// Bind the given callback to an action dispatch during the capture phase.
    /// The imperative API equivalent to [`InteractiveElement::capture_action`].
    ///
    /// See [`Context::listener`](crate::Context::listener) to get access to a view's state from this callback.
    pub fn capture_action<A: Action>(
        &mut self,
        listener: impl Fn(&A, &mut Window, &mut App) + 'static,
    ) {
        self.action_listeners.push((
            TypeId::of::<A>(),
            Box::new(move |action, phase, window, cx| {
                let action = action.downcast_ref().unwrap();
                if phase == DispatchPhase::Capture {
                    (listener)(action, window, cx)
                } else {
                    cx.propagate();
                }
            }),
        ));
    }

    /// Bind the given callback to an action dispatch during the bubble phase.
    /// The imperative API equivalent to [`InteractiveElement::on_action`].
    ///
    /// See [`Context::listener`](crate::Context::listener) to get access to a view's state from this callback.
    #[track_caller]
    #[inline(always)]
    pub fn on_action<A: Action>(&mut self, listener: impl Fn(&A, &mut Window, &mut App) + 'static) {
        self.action_listeners.push((
            TypeId::of::<A>(),
            Box::new(move |action, phase, window, cx| {
                let action = action.downcast_ref().unwrap();
                if phase == DispatchPhase::Bubble {
                    (listener)(action, window, cx)
                }
            }),
        ));
    }

    /// Bind the given callback to an action dispatch, based on a dynamic action parameter
    /// instead of a type parameter. Useful for component libraries that want to expose
    /// action bindings to their users.
    /// The imperative API equivalent to [`InteractiveElement::on_boxed_action`].
    ///
    /// See [`Context::listener`](crate::Context::listener) to get access to a view's state from this callback.
    pub fn on_boxed_action(
        &mut self,
        action: &dyn Action,
        listener: impl Fn(&dyn Action, &mut Window, &mut App) + 'static,
    ) {
        let action = action.boxed_clone();
        self.action_listeners.push((
            (*action).type_id(),
            Box::new(move |_, phase, window, cx| {
                if phase == DispatchPhase::Bubble {
                    (listener)(&*action, window, cx)
                }
            }),
        ));
    }

    /// Bind the given callback to key down events during the bubble phase.
    /// The imperative API equivalent to [`InteractiveElement::on_key_down`].
    ///
    /// See [`Context::listener`](crate::Context::listener) to get access to a view's state from this callback.
    pub fn on_key_down(
        &mut self,
        listener: impl Fn(&KeyDownEvent, &mut Window, &mut App) + 'static,
    ) {
        self.key_down_listeners
            .push(Box::new(move |event, phase, window, cx| {
                if phase == DispatchPhase::Bubble {
                    (listener)(event, window, cx)
                }
            }));
    }

    /// Bind the given callback to key down events during the capture phase.
    /// The imperative API equivalent to [`InteractiveElement::capture_key_down`].
    ///
    /// See [`Context::listener`](crate::Context::listener) to get access to a view's state from this callback.
    pub fn capture_key_down(
        &mut self,
        listener: impl Fn(&KeyDownEvent, &mut Window, &mut App) + 'static,
    ) {
        self.key_down_listeners
            .push(Box::new(move |event, phase, window, cx| {
                if phase == DispatchPhase::Capture {
                    listener(event, window, cx)
                }
            }));
    }

    /// Bind the given callback to key up events during the bubble phase.
    /// The imperative API equivalent to [`InteractiveElement::on_key_up`].
    ///
    /// See [`Context::listener`](crate::Context::listener) to get access to a view's state from this callback.
    pub fn on_key_up(&mut self, listener: impl Fn(&KeyUpEvent, &mut Window, &mut App) + 'static) {
        self.key_up_listeners
            .push(Box::new(move |event, phase, window, cx| {
                if phase == DispatchPhase::Bubble {
                    listener(event, window, cx)
                }
            }));
    }

    /// Bind the given callback to key up events during the capture phase.
    /// The imperative API equivalent to [`InteractiveElement::on_key_up`].
    ///
    /// See [`Context::listener`](crate::Context::listener) to get access to a view's state from this callback.
    pub fn capture_key_up(
        &mut self,
        listener: impl Fn(&KeyUpEvent, &mut Window, &mut App) + 'static,
    ) {
        self.key_up_listeners
            .push(Box::new(move |event, phase, window, cx| {
                if phase == DispatchPhase::Capture {
                    listener(event, window, cx)
                }
            }));
    }

    /// Bind the given callback to modifiers changing events.
    /// The imperative API equivalent to [`InteractiveElement::on_modifiers_changed`].
    ///
    /// See [`Context::listener`](crate::Context::listener) to get access to a view's state from this callback.
    pub fn on_modifiers_changed(
        &mut self,
        listener: impl Fn(&ModifiersChangedEvent, &mut Window, &mut App) + 'static,
    ) {
        self.modifiers_changed_listeners.push(Box::new(listener));
    }

    /// Bind the given callback to drop events of the given type, whether or not the drag started on this element.
    /// The imperative API equivalent to [`InteractiveElement::on_drop`].
    ///
    /// See [`Context::listener`](crate::Context::listener) to get access to a view's state from this callback.
    pub fn on_drop<T: 'static>(&mut self, listener: impl Fn(&T, &mut Window, &mut App) + 'static) {
        self.drop_listeners.push((
            TypeId::of::<T>(),
            Box::new(move |dragged_value, window, cx| {
                listener(dragged_value.downcast_ref().unwrap(), window, cx);
            }),
        ));
    }

    /// Use the given predicate to determine whether or not a drop event should be dispatched to this element.
    /// The imperative API equivalent to [`InteractiveElement::can_drop`].
    pub fn can_drop(
        &mut self,
        predicate: impl Fn(&dyn Any, &mut Window, &mut App) -> bool + 'static,
    ) {
        self.can_drop_predicate = Some(Box::new(predicate));
    }

    /// Bind the given callback to click events of this element.
    /// The imperative API equivalent to [`StatefulInteractiveElement::on_click`].
    ///
    /// See [`Context::listener`](crate::Context::listener) to get access to a view's state from this callback.
    #[inline(always)]
    pub fn on_click(&mut self, listener: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static)
    where
        Self: Sized,
    {
        self.click_listeners.push(Rc::new(listener));
    }

    /// Bind the given callback to non-primary click events of this element.
    /// The imperative API equivalent to [`StatefulInteractiveElement::on_aux_click`].
    ///
    /// See [`Context::listener`](crate::Context::listener) to get access to a view's state from this callback.
    pub fn on_aux_click(&mut self, listener: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static)
    where
        Self: Sized,
    {
        self.aux_click_listeners.push(Rc::new(listener));
    }

    /// On drag initiation, this callback will be used to create a new view to render the dragged value for a
    /// drag and drop operation. This API should also be used as the equivalent of 'on drag start' with
    /// the [`Self::on_drag_move`] API.
    /// The imperative API equivalent to [`StatefulInteractiveElement::on_drag`].
    ///
    /// See [`Context::listener`](crate::Context::listener) to get access to a view's state from this callback.
    pub fn on_drag<T, W>(
        &mut self,
        value: T,
        constructor: impl Fn(&T, Point<Pixels>, &mut Window, &mut App) -> Entity<W> + 'static,
    ) where
        Self: Sized,
        T: 'static,
        W: 'static + Render,
    {
        debug_assert!(
            self.drag_listener.is_none(),
            "calling on_drag more than once on the same element is not supported"
        );
        self.drag_listener = Some(DragListener {
            value: Arc::new(value),
            render: Box::new(move |value, offset, window, cx| {
                constructor(value.downcast_ref().unwrap(), offset, window, cx).into()
            }),
            external_payload: None,
        });
    }

    /// Registers a callback resolving a payload to offer the platform if a drag started by this
    /// element leaves the window. It is invoked at most once per drag gesture, when the pointer
    /// exits the viewport. Must be called after [`Self::on_drag`], with the same dragged value
    /// type `T`.
    pub fn external_drag_payload<T>(
        &mut self,
        resolver: impl Fn(&T, &mut Window, &mut App) -> Option<ExternalDragPayload> + 'static,
    ) where
        Self: Sized,
        T: 'static,
    {
        let Some(drag_listener) = self.drag_listener.as_mut() else {
            debug_assert!(false, "external_drag_payload must be called after on_drag");
            return;
        };
        debug_assert!(
            drag_listener.value.as_ref().type_id() == TypeId::of::<T>(),
            "external_drag_payload must use the same dragged value type as on_drag"
        );
        debug_assert!(
            drag_listener.external_payload.is_none(),
            "calling external_drag_payload more than once on the same element is not supported"
        );
        drag_listener.external_payload = Some(Box::new(move |value, window, cx| {
            resolver(value.downcast_ref::<T>()?, window, cx)
        }));
    }

    /// Bind the given callback on the hover start and end events of this element. Note that the boolean
    /// passed to the callback is true when the hover starts and false when it ends.
    /// Transitions caused by layout changes under a stationary mouse also invoke the callback.
    ///
    /// By default, keyboard input suppresses hover until the next mouse move, mouse down, or touch. Set
    /// [`HoverListenerMode::InputModalityIndependent`] with [`Self::hover_listener_mode`] to
    /// continue hit-testing hover after keyboard input.
    /// The imperative API equivalent to [`StatefulInteractiveElement::on_hover`].
    ///
    /// See [`Context::listener`](crate::Context::listener) to get access to a view's state from this callback.
    pub fn on_hover(&mut self, listener: impl Fn(&bool, &mut Window, &mut App) + 'static)
    where
        Self: Sized,
    {
        debug_assert!(
            self.hover_listener.is_none(),
            "calling on_hover more than once on the same element is not supported"
        );
        self.hover_listener = Some(Box::new(listener));
    }

    /// Sets how [`Self::on_hover`] responds to key presses while the mouse is stationary.
    /// This affects only the hover listener, not hover styles or tooltips. The imperative API
    /// equivalent to [`StatefulInteractiveElement::hover_listener_mode`].
    pub fn hover_listener_mode(&mut self, mode: HoverListenerMode)
    where
        Self: Sized,
    {
        self.hover_listener_mode = mode;
    }

    /// Constructs a tooltip when the element is hovered or long-pressed.
    /// The imperative API equivalent to [`StatefulInteractiveElement::tooltip`].
    pub fn tooltip(&mut self, build_tooltip: impl Fn(&mut Window, &mut App) -> AnyView + 'static)
    where
        Self: Sized,
    {
        debug_assert!(
            self.tooltip_builder.is_none(),
            "calling tooltip more than once on the same element is not supported"
        );
        self.tooltip_builder = Some(TooltipBuilder {
            build: Rc::new(build_tooltip),
            hoverable: false,
        });
    }

    /// Constructs a tooltip when the element is hovered or long-pressed.
    /// The tooltip itself is also hoverable and won't disappear when the user moves the mouse into
    /// the tooltip. The imperative API equivalent to [`StatefulInteractiveElement::hoverable_tooltip`].
    pub fn hoverable_tooltip(
        &mut self,
        build_tooltip: impl Fn(&mut Window, &mut App) -> AnyView + 'static,
    ) where
        Self: Sized,
    {
        debug_assert!(
            self.tooltip_builder.is_none(),
            "calling tooltip more than once on the same element is not supported"
        );
        self.tooltip_builder = Some(TooltipBuilder {
            build: Rc::new(build_tooltip),
            hoverable: true,
        });
    }

    /// Sets the delay before this element's tooltip is shown on hover.
    ///
    /// Touch long presses show the tooltip immediately once the gesture is recognized.
    /// The imperative API equivalent to [`StatefulInteractiveElement::tooltip_show_delay`].
    pub fn tooltip_show_delay(&mut self, delay: Duration) {
        self.tooltip_show_delay = Some(delay);
    }

    /// Block the mouse from all interactions with elements behind this element's hitbox. Typically
    /// `block_mouse_except_scroll` should be preferred.
    ///
    /// The imperative API equivalent to [`InteractiveElement::occlude`]
    pub fn occlude_mouse(&mut self) {
        self.hitbox_behavior = HitboxBehavior::BlockMouse;
    }

    /// Set the bounds of this element as a window control area for the platform window.
    /// The imperative API equivalent to [`InteractiveElement::window_control_area`]
    pub fn window_control_area(&mut self, area: WindowControlArea) {
        self.window_control = Some(area);
    }

    /// Block non-scroll mouse interactions with elements behind this element's hitbox.
    /// The imperative API equivalent to [`InteractiveElement::block_mouse_except_scroll`].
    ///
    /// See [`Hitbox::is_hovered`] for details.
    pub fn block_mouse_except_scroll(&mut self) {
        self.hitbox_behavior = HitboxBehavior::BlockMouseExceptScroll;
    }

    fn has_pinch_listeners(&self) -> bool {
        !self.pinch_listeners.is_empty()
    }
}

/// A trait for elements that want to use the standard GPUI event handlers that don't
/// require any state.
pub trait InteractiveElement: Sized {
    /// Retrieve the interactivity state associated with this element
    fn interactivity(&mut self) -> &mut Interactivity;

    /// Assign this element to a group of elements that can be styled together
    fn group(mut self, group: impl Into<SharedString>) -> Self {
        self.interactivity().group = Some(group.into());
        self
    }

    /// Assign this element an ID, so that it can be used with interactivity
    fn id(mut self, id: impl Into<ElementId>) -> Stateful<Self> {
        self.interactivity().element_id = Some(id.into());

        Stateful { element: self }
    }

    /// Track the focus state of the given focus handle on this element.
    /// If the focus handle is focused by the application, this element will
    /// apply its focused styles.
    fn track_focus(mut self, focus_handle: &FocusHandle) -> Self {
        self.interactivity().focusable = true;
        self.interactivity().tracked_focus_handle = Some(focus_handle.clone());
        self
    }

    /// Makes this element and everything inside it inert (Astryx patch R20), as HTML's
    /// `inert`: out of the tab order, never the pointer's target (the pointer reaches what is
    /// beneath) and out of the accessibility tree.
    fn inert(mut self, inert: bool) -> Self {
        self.interactivity().inert = inert;
        self
    }

    /// Hides this element and everything inside it from assistive technology (Astryx patch
    /// R41), as `aria-hidden="true"`: it leaves the accessibility tree, and no accessible
    /// name or text node reads its text. It still paints, takes the pointer and keeps its
    /// tab stops, and its text stays in `Window::text_content`, as in `innerText`.
    fn aria_hidden(mut self, hidden: bool) -> Self {
        self.interactivity().aria_hidden = hidden;
        self
    }

    /// Whether a text selection can hold the text this element and everything inside it
    /// paints (Astryx patch R54), as CSS's `user-select: none` (`false`) and
    /// `user-select: text` (`true`). Without it an element is as its parent, except that a
    /// control's text (the role of a button, a tab, a menu item, an option, a checkbox, a
    /// switch, a slider or a text field) is left out, as a browser leaves out a button's.
    fn user_select(mut self, selectable: bool) -> Self {
        self.interactivity().user_select = Some(selectable);
        self
    }

    /// Keeps this element's look after each frame under `id` (Astryx patch
    /// R3): the element is drawn to an offscreen layer that the window keeps,
    /// so [`crate::layer_snapshot`] or [`Window::paint_layer_snapshot`] can
    /// draw it again later, even after the element is gone. Ids are shared by
    /// the whole window. Renderers without offscreen layers keep nothing.
    fn retain_layer(mut self, id: impl Into<ElementId>) -> Self {
        self.interactivity().retain_layer = Some(id.into());
        self
    }

    /// Set whether this element is a tab stop.
    ///
    /// When false, the element remains in tab-index order but cannot be reached via keyboard navigation.
    /// Useful for container elements: focus the container, then call `window.focus_next(cx)` to focus
    /// the first tab stop inside it while having the container element itself be unreachable via the keyboard.
    /// Should only be used with `tab_index`.
    fn tab_stop(mut self, tab_stop: bool) -> Self {
        self.interactivity().tab_stop = tab_stop;
        self
    }

    /// Set index of the tab stop order, and set this node as a tab stop.
    /// This will default the element to being a tab stop. See [`Self::tab_stop`] for more information.
    /// This should only be used in conjunction with `tab_group`
    /// in order to not interfere with the tab index of other elements.
    fn tab_index(mut self, index: isize) -> Self {
        self.interactivity().focusable = true;
        self.interactivity().tab_index = Some(index);
        self.interactivity().tab_stop = true;
        self
    }

    /// Designate this div as a "tab group". Tab groups have their own location in the tab-index order,
    /// but for children of the tab group, the tab index is reset to 0. This can be useful for swapping
    /// the order of tab stops within the group, without having to renumber all the tab stops in the whole
    /// application.
    fn tab_group(mut self) -> Self {
        self.interactivity().tab_group = true;
        if self.interactivity().tab_index.is_none() {
            self.interactivity().tab_index = Some(0);
        }
        self
    }

    /// Designate this element a focus trap: Tab and Shift-Tab that start on
    /// a tab stop inside it cycle among its tab stops, as in a modal dialog
    /// (Astryx patch R12). A Tab that starts outside passes over it in order.
    fn tab_trap(mut self) -> Self {
        self.interactivity().tab_trap = true;
        self
    }

    /// Set the keymap context for this element. This will be used to determine
    /// which action to dispatch from the keymap.
    fn key_context<C, E>(mut self, key_context: C) -> Self
    where
        C: TryInto<KeyContext, Error = E>,
        E: std::fmt::Display,
    {
        if let Some(key_context) = key_context.try_into().log_err() {
            self.interactivity().key_context = Some(key_context);
        }
        self
    }

    /// Apply the given style to this element when the mouse hovers over it
    fn hover(mut self, f: impl FnOnce(StyleRefinement) -> StyleRefinement) -> Self {
        debug_assert!(
            self.interactivity().hover_style.is_none(),
            "hover style already set"
        );
        self.interactivity().hover_style = Some(Box::new(f(StyleRefinement::default())));
        self
    }

    /// Apply the given style to this element when the mouse hovers over a group member
    fn group_hover(
        mut self,
        group_name: impl Into<SharedString>,
        f: impl FnOnce(StyleRefinement) -> StyleRefinement,
    ) -> Self {
        self.interactivity().group_hover_style = Some(GroupStyle {
            group: group_name.into(),
            style: Box::new(f(StyleRefinement::default())),
        });
        self
    }

    /// Bind the given callback to the mouse down event for the given mouse button.
    /// The fluent API equivalent to [`Interactivity::on_mouse_down`].
    ///
    /// See [`Context::listener`](crate::Context::listener) to get access to the view state from this callback.
    #[inline(always)]
    fn on_mouse_down(
        mut self,
        button: MouseButton,
        listener: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.interactivity().on_mouse_down(button, listener);
        self
    }

    /// Set a key that can be used to look up this element's bounds
    /// in the [`crate::VisualTestContext::debug_bounds`] map.
    ///
    /// Selectors are only recorded in debug builds with the `test-support`
    /// feature. Elsewhere this is a no-op, so `test-support` can stay enabled
    /// in release builds without the per-frame cost.
    #[cfg(any(test, all(debug_assertions, feature = "test-support")))]
    fn debug_selector(mut self, f: impl FnOnce() -> String) -> Self {
        self.interactivity().debug_selector = Some(f());
        self
    }

    /// Set a key that can be used to look up this element's bounds
    /// in the [`crate::VisualTestContext::debug_bounds`] map.
    ///
    /// Selectors are only recorded in debug builds with the `test-support`
    /// feature. Elsewhere this is a no-op, so `test-support` can stay enabled
    /// in release builds without the per-frame cost.
    #[cfg(not(any(test, all(debug_assertions, feature = "test-support"))))]
    #[inline]
    fn debug_selector(self, _: impl FnOnce() -> String) -> Self {
        self
    }

    /// Bind the given callback to the mouse down event for any button, during the capture phase.
    /// The fluent API equivalent to [`Interactivity::capture_any_mouse_down`].
    ///
    /// See [`Context::listener`](crate::Context::listener) to get access to a view's state from this callback.
    fn capture_any_mouse_down(
        mut self,
        listener: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.interactivity().capture_any_mouse_down(listener);
        self
    }

    /// Bind the given callback to the mouse down event for any button, during the capture phase.
    /// The fluent API equivalent to [`Interactivity::on_any_mouse_down`].
    ///
    /// See [`Context::listener`](crate::Context::listener) to get access to a view's state from this callback.
    fn on_any_mouse_down(
        mut self,
        listener: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.interactivity().on_any_mouse_down(listener);
        self
    }

    /// Bind the given callback to the mouse up event for the given button, during the bubble phase.
    /// The fluent API equivalent to [`Interactivity::on_mouse_up`].
    ///
    /// See [`Context::listener`](crate::Context::listener) to get access to a view's state from this callback.
    fn on_mouse_up(
        mut self,
        button: MouseButton,
        listener: impl Fn(&MouseUpEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.interactivity().on_mouse_up(button, listener);
        self
    }

    /// Bind the given callback to the mouse up event for any button, during the capture phase.
    /// The fluent API equivalent to [`Interactivity::capture_any_mouse_up`].
    ///
    /// See [`Context::listener`](crate::Context::listener) to get access to a view's state from this callback.
    fn capture_any_mouse_up(
        mut self,
        listener: impl Fn(&MouseUpEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.interactivity().capture_any_mouse_up(listener);
        self
    }

    /// Bind the given callback to the mouse pressure event, during the bubble phase
    /// the fluent API equivalent to [`Interactivity::on_mouse_pressure`]
    ///
    /// See [`Context::listener`](crate::Context::listener) to get access to a view's state from this callback.
    fn on_mouse_pressure(
        mut self,
        listener: impl Fn(&MousePressureEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.interactivity().on_mouse_pressure(listener);
        self
    }

    /// Bind the given callback to the mouse pressure event, during the capture phase
    /// the fluent API equivalent to [`Interactivity::on_mouse_pressure`]
    ///
    /// See [`Context::listener`](crate::Context::listener) to get access to a view's state from this callback.
    fn capture_mouse_pressure(
        mut self,
        listener: impl Fn(&MousePressureEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.interactivity().capture_mouse_pressure(listener);
        self
    }

    /// Bind the given callback to the mouse down event, on any button, during the capture phase,
    /// when the mouse is outside of the bounds of this element.
    /// The fluent API equivalent to [`Interactivity::on_mouse_down_out`].
    ///
    /// See [`Context::listener`](crate::Context::listener) to get access to a view's state from this callback.
    fn on_mouse_down_out(
        mut self,
        listener: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.interactivity().on_mouse_down_out(listener);
        self
    }

    /// Bind the given callback to the mouse up event, for the given button, during the capture phase,
    /// when the mouse is outside of the bounds of this element.
    /// The fluent API equivalent to [`Interactivity::on_mouse_up_out`].
    ///
    /// See [`Context::listener`](crate::Context::listener) to get access to a view's state from this callback.
    fn on_mouse_up_out(
        mut self,
        button: MouseButton,
        listener: impl Fn(&MouseUpEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.interactivity().on_mouse_up_out(button, listener);
        self
    }

    /// Bind the given callback to the mouse move event, during the bubble phase.
    /// The fluent API equivalent to [`Interactivity::on_mouse_move`].
    ///
    /// See [`Context::listener`](crate::Context::listener) to get access to a view's state from this callback.
    fn on_mouse_move(
        mut self,
        listener: impl Fn(&MouseMoveEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.interactivity().on_mouse_move(listener);
        self
    }

    /// Bind the given callback to the mouse exit event, during the bubble phase.
    /// The fluent API equivalent to [`Interactivity::on_mouse_exit`].
    ///
    /// See [`Context::listener`](crate::Context::listener) to get access to a view's state from this callback.
    fn on_mouse_exit(
        mut self,
        listener: impl Fn(&MouseExitEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.interactivity().on_mouse_exit(listener);
        self
    }

    /// Bind the given callback to [`FileDropEvent::Exited`] when a platform file drag
    /// leaves this element's window while the element is hovered.
    ///
    /// This is a window-local exit event, not notification that the platform drag session ended.
    /// The fluent API equivalent to [`Interactivity::on_file_drop_exit`].
    ///
    /// See [`Context::listener`](crate::Context::listener) to get access to a view's state from this callback.
    fn on_file_drop_exit(
        mut self,
        listener: impl Fn(&FileDropEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.interactivity().on_file_drop_exit(listener);
        self
    }

    /// Bind the given callback to the mouse drag event of the given type. Note that this
    /// will be called for all move events, inside or outside of this element, as long as the
    /// drag was started with this element under the mouse. Useful for implementing draggable
    /// UIs that don't conform to a drag and drop style interaction, like resizing.
    /// The fluent API equivalent to [`Interactivity::on_drag_move`].
    ///
    /// See [`Context::listener`](crate::Context::listener) to get access to a view's state from this callback.
    fn on_drag_move<T: 'static>(
        mut self,
        listener: impl Fn(&DragMoveEvent<T>, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.interactivity().on_drag_move(listener);
        self
    }

    /// Bind the given callback to scroll events during the bubble phase.
    /// The fluent API equivalent to [`Interactivity::on_scroll`].
    ///
    /// See [`Context::listener`](crate::Context::listener) to get access to a view's state from this callback.
    fn on_scroll(
        mut self,
        listener: impl Fn(&ScrollEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.interactivity().on_scroll(listener);
        self
    }

    /// The former name of [`InteractiveElement::on_scroll`].
    #[deprecated(note = "renamed to `on_scroll`")]
    fn on_scroll_wheel(
        self,
        listener: impl Fn(&ScrollEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_scroll(listener)
    }

    /// Bind the given callback to pinch gesture events during the bubble phase.
    /// The fluent API equivalent to [`Interactivity::on_pinch`].
    ///
    /// See [`Context::listener`](crate::Context::listener) to get access to a view's state from this callback.
    fn on_pinch(mut self, listener: impl Fn(&PinchEvent, &mut Window, &mut App) + 'static) -> Self {
        self.interactivity().on_pinch(listener);
        self
    }

    /// Bind the given callback to back-navigation gestures that start over this
    /// element, such as the iOS swipe from the leading screen edge. The innermost
    /// element with a back listener claims the gesture and receives every phase.
    /// The fluent API equivalent to [`Interactivity::on_back_gesture`].
    ///
    /// See [`Context::listener`](crate::Context::listener) to get access to a view's state from this callback.
    fn on_back_gesture(
        mut self,
        listener: impl Fn(&BackGestureEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.interactivity().on_back_gesture(listener);
        self
    }

    /// Bind the given callback to pinch gesture events during the capture phase.
    /// The fluent API equivalent to [`Interactivity::capture_pinch`].
    ///
    /// See [`Context::listener`](crate::Context::listener) to get access to a view's state from this callback.
    fn capture_pinch(
        mut self,
        listener: impl Fn(&PinchEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.interactivity().capture_pinch(listener);
        self
    }
    /// Capture the given action, before normal action dispatch can fire.
    /// The fluent API equivalent to [`Interactivity::capture_action`].
    ///
    /// See [`Context::listener`](crate::Context::listener) to get access to a view's state from this callback.
    fn capture_action<A: Action>(
        mut self,
        listener: impl Fn(&A, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.interactivity().capture_action(listener);
        self
    }

    /// Bind the given callback to an action dispatch during the bubble phase.
    /// The fluent API equivalent to [`Interactivity::on_action`].
    ///
    /// See [`Context::listener`](crate::Context::listener) to get access to a view's state from this callback.
    #[track_caller]
    #[inline(always)]
    fn on_action<A: Action>(
        mut self,
        listener: impl Fn(&A, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.interactivity().on_action(listener);
        self
    }

    /// Bind the given callback to an action dispatch, based on a dynamic action parameter
    /// instead of a type parameter. Useful for component libraries that want to expose
    /// action bindings to their users.
    /// The fluent API equivalent to [`Interactivity::on_boxed_action`].
    ///
    /// See [`Context::listener`](crate::Context::listener) to get access to a view's state from this callback.
    fn on_boxed_action(
        mut self,
        action: &dyn Action,
        listener: impl Fn(&dyn Action, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.interactivity().on_boxed_action(action, listener);
        self
    }

    /// Bind the given callback to key down events during the bubble phase.
    /// The fluent API equivalent to [`Interactivity::on_key_down`].
    ///
    /// See [`Context::listener`](crate::Context::listener) to get access to a view's state from this callback.
    fn on_key_down(
        mut self,
        listener: impl Fn(&KeyDownEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.interactivity().on_key_down(listener);
        self
    }

    /// Bind the given callback to key down events during the capture phase.
    /// The fluent API equivalent to [`Interactivity::capture_key_down`].
    ///
    /// See [`Context::listener`](crate::Context::listener) to get access to a view's state from this callback.
    fn capture_key_down(
        mut self,
        listener: impl Fn(&KeyDownEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.interactivity().capture_key_down(listener);
        self
    }

    /// Bind the given callback to key up events during the bubble phase.
    /// The fluent API equivalent to [`Interactivity::on_key_up`].
    ///
    /// See [`Context::listener`](crate::Context::listener) to get access to a view's state from this callback.
    fn on_key_up(
        mut self,
        listener: impl Fn(&KeyUpEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.interactivity().on_key_up(listener);
        self
    }

    /// Bind the given callback to key up events during the capture phase.
    /// The fluent API equivalent to [`Interactivity::capture_key_up`].
    ///
    /// See [`Context::listener`](crate::Context::listener) to get access to a view's state from this callback.
    fn capture_key_up(
        mut self,
        listener: impl Fn(&KeyUpEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.interactivity().capture_key_up(listener);
        self
    }

    /// Bind the given callback to modifiers changing events.
    /// The fluent API equivalent to [`Interactivity::on_modifiers_changed`].
    ///
    /// See [`Context::listener`](crate::Context::listener) to get access to a view's state from this callback.
    #[inline(always)]
    fn on_modifiers_changed(
        mut self,
        listener: impl Fn(&ModifiersChangedEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.interactivity().on_modifiers_changed(listener);
        self
    }

    /// Apply the given style when the given data type is dragged over this element
    fn drag_over<S: 'static>(
        mut self,
        f: impl 'static + Fn(StyleRefinement, &S, &mut Window, &mut App) -> StyleRefinement,
    ) -> Self {
        self.interactivity().drag_over_styles.push((
            TypeId::of::<S>(),
            Box::new(move |currently_dragged: &dyn Any, window, cx| {
                f(
                    StyleRefinement::default(),
                    currently_dragged.downcast_ref::<S>().unwrap(),
                    window,
                    cx,
                )
            }),
        ));
        self
    }

    /// Apply the given style when the given data type is dragged over this element's group
    fn group_drag_over<S: 'static>(
        mut self,
        group_name: impl Into<SharedString>,
        f: impl FnOnce(StyleRefinement) -> StyleRefinement,
    ) -> Self {
        self.interactivity().group_drag_over_styles.push((
            TypeId::of::<S>(),
            GroupStyle {
                group: group_name.into(),
                style: Box::new(f(StyleRefinement::default())),
            },
        ));
        self
    }

    /// Bind the given callback to drop events of the given type, whether or not the drag started on this element.
    /// The fluent API equivalent to [`Interactivity::on_drop`].
    ///
    /// See [`Context::listener`](crate::Context::listener) to get access to a view's state from this callback.
    fn on_drop<T: 'static>(
        mut self,
        listener: impl Fn(&T, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.interactivity().on_drop(listener);
        self
    }

    /// Use the given predicate to determine whether or not a drop event should be dispatched to this element.
    /// The fluent API equivalent to [`Interactivity::can_drop`].
    fn can_drop(
        mut self,
        predicate: impl Fn(&dyn Any, &mut Window, &mut App) -> bool + 'static,
    ) -> Self {
        self.interactivity().can_drop(predicate);
        self
    }

    /// Block the mouse from all interactions with elements behind this element's hitbox. Typically
    /// `block_mouse_except_scroll` should be preferred.
    /// The fluent API equivalent to [`Interactivity::occlude_mouse`].
    fn occlude(mut self) -> Self {
        self.interactivity().occlude_mouse();
        self
    }

    /// Set the bounds of this element as a window control area for the platform window.
    /// The fluent API equivalent to [`Interactivity::window_control_area`].
    fn window_control_area(mut self, area: WindowControlArea) -> Self {
        self.interactivity().window_control_area(area);
        self
    }

    /// Block non-scroll mouse interactions with elements behind this element's hitbox.
    /// The fluent API equivalent to [`Interactivity::block_mouse_except_scroll`].
    ///
    /// See [`Hitbox::is_hovered`] for details.
    fn block_mouse_except_scroll(mut self) -> Self {
        self.interactivity().block_mouse_except_scroll();
        self
    }

    /// Set the given styles to be applied when this element, specifically, is focused.
    /// Requires that the element is focusable. Elements can be made focusable using [`InteractiveElement::track_focus`].
    fn focus(mut self, f: impl FnOnce(StyleRefinement) -> StyleRefinement) -> Self
    where
        Self: Sized,
    {
        self.interactivity().focus_style = Some(Box::new(f(StyleRefinement::default())));
        self
    }

    /// Set the given styles to be applied when this element is inside another element that is focused.
    /// Requires that the element is focusable. Elements can be made focusable using [`InteractiveElement::track_focus`].
    fn in_focus(mut self, f: impl FnOnce(StyleRefinement) -> StyleRefinement) -> Self
    where
        Self: Sized,
    {
        self.interactivity().in_focus_style = Some(Box::new(f(StyleRefinement::default())));
        self
    }

    /// Set the given styles to be applied when this element is focused via keyboard navigation.
    /// This is similar to CSS's `:focus-visible` pseudo-class - it only applies when the element
    /// is focused AND the user is navigating via keyboard (not mouse clicks).
    /// Requires that the element is focusable. Elements can be made focusable using [`InteractiveElement::track_focus`].
    fn focus_visible(mut self, f: impl FnOnce(StyleRefinement) -> StyleRefinement) -> Self
    where
        Self: Sized,
    {
        self.interactivity().focus_visible_style = Some(Box::new(f(StyleRefinement::default())));
        self
    }
}

/// A trait for elements that want to use the standard GPUI interactivity features
/// that require state.
pub trait StatefulInteractiveElement: InteractiveElement {
    /// Set the accessible role for this element.
    ///
    /// See the [accessibility guide](crate::_accessibility) for an overview.
    fn role(mut self, role: accesskit::Role) -> Self {
        debug_assert!(
            role != accesskit::Role::GenericContainer,
            "GenericContainer is filtered out of the a11y tree and has no effect"
        );
        self.interactivity().override_role = Some(role);
        self
    }

    /// Set the author-provided identifier exposed to accessibility clients.
    ///
    /// Unlike the GPUI element ID, this value is visible outside the process.
    /// Keep it stable and unique within its accessibility tree.
    /// AccessKit maps it to platform identifiers where supported, including
    /// UIA `AutomationId` on Windows, `AXIdentifier` on macOS, and AT-SPI
    /// `AccessibleId` on Linux stacks whose deployed adapter exposes it.
    fn accessibility_id(mut self, id: impl Into<SharedString>) -> Self {
        self.interactivity().aria.author_id = Some(id.into());
        self
    }

    /// Set the accessible label for this element.
    fn aria_label(mut self, label: impl Into<SharedString>) -> Self {
        self.interactivity().aria.label = Some(label.into());
        self
    }

    /// Set the accessible description for this element. Unlike the label (which
    /// names the element), the description provides supplementary information
    /// that assistive technology announces after the name, role, and value -
    /// for example a settings subtitle or a hint.
    fn aria_description(mut self, description: impl Into<SharedString>) -> Self {
        self.interactivity().aria.description = Some(description.into());
        self
    }

    /// Set the keyboard shortcut(s) that activate this element, announced by
    /// assistive technology (maps to AccessKit's `keyboard_shortcut`).
    ///
    /// Note that this does not create a keymap. It simply instructs assistive
    /// technology what the keymap is.
    fn aria_keyshortcuts(mut self, keyshortcuts: impl Into<SharedString>) -> Self {
        self.interactivity().aria.keyshortcuts = Some(keyshortcuts.into());
        self
    }

    /// Report this element as the focused node in the accessibility tree,
    /// overriding the element that holds real keyboard focus — but only while
    /// one of its ancestors actually holds focus.
    ///
    /// This implements the `aria-activedescendant` pattern for composite
    /// widgets that keep keyboard focus on a container (e.g. a menu or
    /// listbox) while a child is "selected": set this on the selected child so
    /// assistive technology announces and highlights it as focused.
    ///
    /// The element must also have a [`role`][Self::role] (and an id) so it
    /// produces an accessibility node. Unlike the web's container-side
    /// `aria-activedescendant`, this is set on the descendant; GPUI honors it
    /// only when a focused ancestor is present in the tree, so it is safe to
    /// set unconditionally on the selected child — if the container isn't
    /// focused, the claim is ignored.
    fn aria_active_descendant(mut self) -> Self {
        self.interactivity().report_active_descendant_focus = true;
        self
    }

    /// Contribute synthetic accessibility nodes — nodes that don't correspond
    /// to any element — as children of this element's a11y node. For example,
    /// text runs describing an editor's text content.
    ///
    /// The closure is called after this element is prepainted, and only if it
    /// contributed a node to the accessibility tree (i.e. it has an id and a
    /// [`role`][StatefulInteractiveElement::role]).
    ///
    /// See [`Element::a11y_synthetic_children`] for details.
    fn a11y_synthetic_children(
        mut self,
        f: impl FnOnce(&mut crate::A11ySubtreeBuilder) + 'static,
    ) -> Self {
        self.interactivity().a11y_synthetic_children = Some(Box::new(f));
        self
    }

    /// Set the selected state for this element.
    fn aria_selected(mut self, selected: bool) -> Self {
        self.interactivity().aria.selected = Some(selected);
        self
    }

    /// Set the expanded state for this element.
    fn aria_expanded(mut self, expanded: bool) -> Self {
        self.interactivity().aria.expanded = Some(expanded);
        self
    }

    /// Set the toggled state for this element.
    fn aria_toggled(mut self, toggled: accesskit::Toggled) -> Self {
        self.interactivity().aria.toggled = Some(toggled);
        self
    }

    /// Set the numeric value for this element.
    fn aria_numeric_value(mut self, value: f64) -> Self {
        self.interactivity().aria.numeric_value = Some(value);
        self
    }

    /// Set the step by which assistive technology should expect the numeric
    /// value of this element to change (e.g. when incrementing a spin button).
    fn aria_numeric_value_step(mut self, step: f64) -> Self {
        self.interactivity().aria.numeric_value_step = Some(step);
        self
    }

    /// Set the string value of this element, e.g. the text content of a simple
    /// text input.
    fn aria_value(mut self, value: impl Into<SharedString>) -> Self {
        self.interactivity().aria.value = Some(value.into());
        self
    }

    /// Set the placeholder text reported to assistive technology for this
    /// element, shown when a text input is empty.
    fn aria_placeholder(mut self, placeholder: impl Into<SharedString>) -> Self {
        self.interactivity().aria.placeholder = Some(placeholder.into());
        self
    }

    /// Mark this control as disabled for assistive technology (`aria-disabled`).
    /// It stays focusable if it tracks focus; the flag only tells assistive
    /// technology that it does not accept input.
    fn aria_disabled(mut self, disabled: bool) -> Self {
        self.interactivity().aria.disabled = disabled;
        self
    }

    /// Mark a text field (or similar) as read-only: focusable and selectable,
    /// but not editable (`aria-readonly`).
    fn aria_read_only(mut self, read_only: bool) -> Self {
        self.interactivity().aria.read_only = read_only;
        self
    }

    /// Mark this control as requiring a value (`aria-required`).
    fn aria_required(mut self, required: bool) -> Self {
        self.interactivity().aria.required = required;
        self
    }

    /// Mark this control's value as invalid (`aria-invalid="true"`).
    fn aria_invalid(mut self, invalid: bool) -> Self {
        self.interactivity().aria.invalid = invalid;
        self
    }

    /// Mark this element as busy, e.g. while it loads or saves (`aria-busy`).
    fn aria_busy(mut self, busy: bool) -> Self {
        self.interactivity().aria.busy = busy;
        self
    }

    /// Mark a dialog as modal (`aria-modal`).
    fn aria_modal(mut self, modal: bool) -> Self {
        self.interactivity().aria.modal = modal;
        self
    }

    /// Mark a list or grid as allowing more than one selected item
    /// (`aria-multiselectable`).
    fn aria_multiselectable(mut self, multiselectable: bool) -> Self {
        self.interactivity().aria.multiselectable = multiselectable;
        self
    }

    /// Mark this element as the current one of a set (`aria-current`): the
    /// current page of a trail or a pager, the current step of a flow, the
    /// current date or location.
    fn aria_current(mut self, current: accesskit::AriaCurrent) -> Self {
        self.interactivity().aria.current = Some(current);
        self
    }

    /// Astryx patch R15: names this element's accessibility node, as an HTML
    /// `id` does, so another element's relation can point at it. Names are
    /// per frame and should be unique in the window.
    fn aria_id(mut self, name: impl Into<SharedString>) -> Self {
        self.interactivity().a11y_name = Some(name.into());
        self
    }

    /// Astryx patch R15: the elements this one controls (`aria-controls`),
    /// by the names their `aria_id` gives. A name no node has this frame is
    /// skipped.
    fn aria_controls(mut self, names: impl IntoIterator<Item = impl Into<SharedString>>) -> Self {
        self.interactivity().aria_controls = names.into_iter().map(Into::into).collect();
        self
    }

    /// Astryx patch R31: the elements whose text names this one (`aria-labelledby`), by
    /// the names their `aria_id` gives, in order. A name no node has this frame is
    /// skipped.
    fn aria_labelled_by(
        mut self,
        names: impl IntoIterator<Item = impl Into<SharedString>>,
    ) -> Self {
        self.interactivity().aria_labelled_by = names.into_iter().map(Into::into).collect();
        self
    }

    /// Astryx patch R31: the elements whose text describes this one
    /// (`aria-describedby`), by the names their `aria_id` gives, in order.
    fn aria_described_by(
        mut self,
        names: impl IntoIterator<Item = impl Into<SharedString>>,
    ) -> Self {
        self.interactivity().aria_described_by = names.into_iter().map(Into::into).collect();
        self
    }

    /// Astryx patch R31: makes this element a live region (`aria-live`): assistive
    /// technology announces changes to its content as it does a browser's.
    fn aria_live(mut self, live: accesskit::Live) -> Self {
        self.interactivity().aria.live = Some(live);
        self
    }

    /// Astryx patch R31: a live region announced whole on any change (`aria-atomic`).
    fn aria_atomic(mut self, atomic: bool) -> Self {
        self.interactivity().aria.atomic = atomic;
        self
    }

    /// Report this element as the active descendant of the element that
    /// tracks `focus` (`aria-activedescendant`), while that element holds
    /// focus, wherever this element sits in the tree: the options of a
    /// listbox that a combobox keeps in another layer, such as a select's
    /// popup or a typeahead's results. Assistive technology then announces
    /// this element as focused. It needs a role, as any node does.
    ///
    /// Unlike [`InteractiveElement::aria_active_descendant`], the focused
    /// element need not be an ancestor.
    fn aria_active_descendant_of(mut self, focus: &FocusHandle) -> Self {
        self.interactivity().active_descendant_of = Some(focus.clone());
        self
    }

    /// Mark this element as the trigger of a popup of `kind`
    /// (`aria-haspopup`): a dialog, menu, listbox, tree or grid (Astryx
    /// patch R12).
    fn aria_has_popup(mut self, kind: accesskit::HasPopup) -> Self {
        self.interactivity().aria.has_popup = Some(kind);
        self
    }

    /// Set the minimum numeric value for this element.
    fn aria_min_numeric_value(mut self, value: f64) -> Self {
        self.interactivity().aria.min_numeric_value = Some(value);
        self
    }

    /// Set the maximum numeric value for this element.
    fn aria_max_numeric_value(mut self, value: f64) -> Self {
        self.interactivity().aria.max_numeric_value = Some(value);
        self
    }

    /// Set the orientation of this element.
    fn aria_orientation(mut self, orientation: accesskit::Orientation) -> Self {
        self.interactivity().aria.orientation = Some(orientation);
        self
    }

    /// Set the heading level of this element.
    fn aria_level(mut self, level: usize) -> Self {
        self.interactivity().aria.level = Some(level);
        self
    }

    /// Set the position in set of this element.
    fn aria_position_in_set(mut self, position: usize) -> Self {
        self.interactivity().aria.position_in_set = Some(position);
        self
    }

    /// Set the size of set for this element.
    fn aria_size_of_set(mut self, size: usize) -> Self {
        self.interactivity().aria.size_of_set = Some(size);
        self
    }

    /// Set the row index for this element.
    fn aria_row_index(mut self, index: usize) -> Self {
        self.interactivity().aria.row_index = Some(index);
        self
    }

    /// Set the column index for this element.
    fn aria_column_index(mut self, index: usize) -> Self {
        self.interactivity().aria.column_index = Some(index);
        self
    }

    /// Set the row count for this element.
    fn aria_row_count(mut self, count: usize) -> Self {
        self.interactivity().aria.row_count = Some(count);
        self
    }

    /// Set the column count for this element.
    fn aria_column_count(mut self, count: usize) -> Self {
        self.interactivity().aria.column_count = Some(count);
        self
    }

    /// Set the sort direction of a column header (`aria-sort`, Astryx patch R14).
    fn aria_sort(mut self, direction: accesskit::SortDirection) -> Self {
        self.interactivity().aria.sort_direction = Some(direction);
        self
    }

    /// Register a handler for an accessibility action on this element.
    /// The handler is called when a screen reader requests the given action.
    ///
    /// See the [accessibility guide](crate::_accessibility) for an overview.
    #[inline(always)]
    fn on_a11y_action(
        mut self,
        action: accesskit::Action,
        listener: impl FnMut(Option<&accesskit::ActionData>, &mut crate::Window, &mut crate::App)
        + 'static,
    ) -> Self {
        self.interactivity()
            .a11y_action_listeners
            .push((action, Box::new(listener)));
        self
    }

    /// Set this element to focusable.
    fn focusable(mut self) -> Self {
        self.interactivity().focusable = true;
        self
    }

    /// Set the overflow x and y to scroll.
    fn overflow_scroll(mut self) -> Self {
        self.interactivity().base_style.overflow.x = Some(Overflow::Scroll);
        self.interactivity().base_style.overflow.y = Some(Overflow::Scroll);
        self
    }

    /// Set the overflow x to scroll.
    fn overflow_x_scroll(mut self) -> Self {
        self.interactivity().base_style.overflow.x = Some(Overflow::Scroll);
        self
    }

    /// Set the overflow y to scroll.
    fn overflow_y_scroll(mut self) -> Self {
        self.interactivity().base_style.overflow.y = Some(Overflow::Scroll);
        self
    }

    /// Restrict scrolling of this element to the axis of the input gesture.
    ///
    /// See [`Style::restrict_scroll_to_axis`](crate::Style::restrict_scroll_to_axis) for details.
    fn restrict_scroll_to_axis(mut self) -> Self {
        self.interactivity().base_style.restrict_scroll_to_axis = Some(true);
        self
    }

    /// Track the scroll state of this element with the given handle.
    fn track_scroll(mut self, scroll_handle: &ScrollHandle) -> Self {
        self.interactivity().tracked_scroll_handle = Some(scroll_handle.clone());
        self
    }

    /// Track the scroll state of this element with the given handle.
    fn anchor_scroll(mut self, scroll_anchor: Option<ScrollAnchor>) -> Self {
        self.interactivity().scroll_anchor = scroll_anchor;
        self
    }

    /// Set the given styles to be applied when this element is active.
    fn active(mut self, f: impl FnOnce(StyleRefinement) -> StyleRefinement) -> Self
    where
        Self: Sized,
    {
        self.interactivity().active_style = Some(Box::new(f(StyleRefinement::default())));
        self
    }

    /// Set the given styles to be applied when this element's group is active.
    fn group_active(
        mut self,
        group_name: impl Into<SharedString>,
        f: impl FnOnce(StyleRefinement) -> StyleRefinement,
    ) -> Self
    where
        Self: Sized,
    {
        self.interactivity().group_active_style = Some(GroupStyle {
            group: group_name.into(),
            style: Box::new(f(StyleRefinement::default())),
        });
        self
    }

    /// Bind the given callback to click events of this element.
    /// The fluent API equivalent to [`Interactivity::on_click`].
    ///
    /// See [`Context::listener`](crate::Context::listener) to get access to a view's state from this callback.
    #[inline(always)]
    fn on_click(mut self, listener: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self
    where
        Self: Sized,
    {
        self.interactivity().on_click(listener);
        self
    }

    /// Bind the given callback to non-primary click events of this element.
    /// The fluent API equivalent to [`Interactivity::on_aux_click`].
    ///
    /// See [`Context::listener`](crate::Context::listener) to get access to a view's state from this callback.
    fn on_aux_click(
        mut self,
        listener: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self
    where
        Self: Sized,
    {
        self.interactivity().on_aux_click(listener);
        self
    }

    /// On drag initiation, this callback will be used to create a new view to render the dragged value for a
    /// drag and drop operation. This API should also be used as the equivalent of 'on drag start' with
    /// the [`InteractiveElement::on_drag_move`] API.
    /// The callback also has access to the offset of triggering click from the origin of parent element.
    /// The fluent API equivalent to [`Interactivity::on_drag`].
    ///
    /// See [`Context::listener`](crate::Context::listener) to get access to a view's state from this callback.
    fn on_drag<T, W>(
        mut self,
        value: T,
        constructor: impl Fn(&T, Point<Pixels>, &mut Window, &mut App) -> Entity<W> + 'static,
    ) -> Self
    where
        Self: Sized,
        T: 'static,
        W: 'static + Render,
    {
        self.interactivity().on_drag(value, constructor);
        self
    }

    /// Registers a callback resolving a payload to offer the platform if a drag started by this
    /// element leaves the window. It is invoked at most once per drag gesture, when the pointer
    /// exits the viewport. Must be called after [`Self::on_drag`], with the same dragged value
    /// type `T`.
    /// The fluent API equivalent to [`Interactivity::external_drag_payload`].
    fn external_drag_payload<T>(
        mut self,
        resolver: impl Fn(&T, &mut Window, &mut App) -> Option<ExternalDragPayload> + 'static,
    ) -> Self
    where
        Self: Sized,
        T: 'static,
    {
        self.interactivity().external_drag_payload(resolver);
        self
    }

    /// Bind the given callback on the hover start and end events of this element. Note that the boolean
    /// passed to the callback is true when the hover starts and false when it ends.
    /// Transitions caused by layout changes under a stationary mouse also invoke the callback.
    ///
    /// By default, keyboard input suppresses hover until the next mouse move, mouse down, or touch. Set
    /// [`HoverListenerMode::InputModalityIndependent`] with [`Self::hover_listener_mode`] to
    /// continue hit-testing hover after keyboard input.
    /// The fluent API equivalent to [`Interactivity::on_hover`].
    ///
    /// See [`Context::listener`](crate::Context::listener) to get access to a view's state from this callback.
    fn on_hover(mut self, listener: impl Fn(&bool, &mut Window, &mut App) + 'static) -> Self
    where
        Self: Sized,
    {
        self.interactivity().on_hover(listener);
        self
    }

    /// Sets how [`Self::on_hover`] responds to key presses while the mouse is stationary.
    /// This affects only the hover listener, not hover styles or tooltips. The fluent API
    /// equivalent to [`Interactivity::hover_listener_mode`].
    fn hover_listener_mode(mut self, mode: HoverListenerMode) -> Self
    where
        Self: Sized,
    {
        self.interactivity().hover_listener_mode(mode);
        self
    }

    /// Constructs a tooltip when the element is hovered or long-pressed.
    /// The fluent API equivalent to [`Interactivity::tooltip`].
    fn tooltip(mut self, build_tooltip: impl Fn(&mut Window, &mut App) -> AnyView + 'static) -> Self
    where
        Self: Sized,
    {
        self.interactivity().tooltip(build_tooltip);
        self
    }

    /// Constructs a tooltip when the element is hovered or long-pressed.
    /// The tooltip itself is also hoverable and won't disappear when the user moves the mouse into
    /// the tooltip. The fluent API equivalent to [`Interactivity::hoverable_tooltip`].
    fn hoverable_tooltip(
        mut self,
        build_tooltip: impl Fn(&mut Window, &mut App) -> AnyView + 'static,
    ) -> Self
    where
        Self: Sized,
    {
        self.interactivity().hoverable_tooltip(build_tooltip);
        self
    }

    /// Sets the delay before this element's tooltip is shown on hover.
    ///
    /// Touch long presses show the tooltip immediately once the gesture is recognized.
    /// The fluent API equivalent to [`Interactivity::tooltip_show_delay`].
    fn tooltip_show_delay(mut self, delay: Duration) -> Self
    where
        Self: Sized,
    {
        self.interactivity().tooltip_show_delay(delay);
        self
    }
}

pub(crate) type MouseDownListener =
    Box<dyn Fn(&MouseDownEvent, DispatchPhase, &Hitbox, &mut Window, &mut App) + 'static>;
pub(crate) type MouseUpListener =
    Box<dyn Fn(&MouseUpEvent, DispatchPhase, &Hitbox, &mut Window, &mut App) + 'static>;
pub(crate) type MousePressureListener =
    Box<dyn Fn(&MousePressureEvent, DispatchPhase, &Hitbox, &mut Window, &mut App) + 'static>;
pub(crate) type MouseMoveListener =
    Box<dyn Fn(&MouseMoveEvent, DispatchPhase, &Hitbox, &mut Window, &mut App) + 'static>;
pub(crate) type MouseExitListener =
    Box<dyn Fn(&MouseExitEvent, DispatchPhase, &Hitbox, &mut Window, &mut App) + 'static>;

pub(crate) type FileDropExitListener =
    Box<dyn Fn(&FileDropEvent, DispatchPhase, &Hitbox, &mut Window, &mut App) + 'static>;

pub(crate) type ScrollListener =
    Box<dyn Fn(&ScrollEvent, DispatchPhase, &Hitbox, &mut Window, &mut App) + 'static>;

pub(crate) type PinchListener =
    Box<dyn Fn(&PinchEvent, DispatchPhase, &Hitbox, &mut Window, &mut App) + 'static>;

pub(crate) type BackGestureListener =
    Box<dyn Fn(&BackGestureEvent, DispatchPhase, &Hitbox, &mut Window, &mut App) + 'static>;

pub(crate) type ClickListener = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>;

/// Controls how [`StatefulInteractiveElement::on_hover`] responds to key presses while the mouse
/// is stationary.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum HoverListenerMode {
    /// Use input-modality-aware hit testing. Keyboard input suppresses hover until the mouse moves
    /// again, unless pointer capture or an active mouse-down interaction keeps the listener hovered.
    #[default]
    InputModalityAware,
    /// Use hit testing even when the last input was from the keyboard. This changes only
    /// keyboard-modality filtering; all other [`StatefulInteractiveElement::on_hover`] behavior
    /// remains unchanged.
    InputModalityIndependent,
}

impl HoverListenerMode {
    fn is_hovered(self, hitbox: &Hitbox, window: &Window) -> bool {
        match self {
            Self::InputModalityAware => hitbox.is_hovered(window),
            Self::InputModalityIndependent => hitbox.id.is_hovered_ignoring_last_input(window),
        }
    }
}

pub(crate) struct DragListener {
    value: Arc<dyn Any>,
    render: Box<dyn Fn(&dyn Any, Point<Pixels>, &mut Window, &mut App) -> AnyView + 'static>,
    external_payload: Option<ExternalDragPayloadResolver>,
}

type ExternalDragPayloadResolver =
    Box<dyn Fn(&dyn Any, &mut Window, &mut App) -> Option<ExternalDragPayload> + 'static>;

type DropListener = Box<dyn Fn(&dyn Any, &mut Window, &mut App) + 'static>;

type CanDropPredicate = Box<dyn Fn(&dyn Any, &mut Window, &mut App) -> bool + 'static>;

pub(crate) struct TooltipBuilder {
    build: Rc<dyn Fn(&mut Window, &mut App) -> AnyView + 'static>,
    hoverable: bool,
}

pub(crate) type KeyDownListener =
    Box<dyn Fn(&KeyDownEvent, DispatchPhase, &mut Window, &mut App) + 'static>;

pub(crate) type KeyUpListener =
    Box<dyn Fn(&KeyUpEvent, DispatchPhase, &mut Window, &mut App) + 'static>;

pub(crate) type ModifiersChangedListener =
    Box<dyn Fn(&ModifiersChangedEvent, &mut Window, &mut App) + 'static>;

pub(crate) type ActionListener =
    Box<dyn Fn(&dyn Any, DispatchPhase, &mut Window, &mut App) + 'static>;

/// Construct a new [`Div`] element
#[track_caller]
pub fn div() -> Div {
    #[allow(unused_mut)]
    let mut interactivity = InteractivityBox::new();
    #[cfg(any(feature = "inspector", debug_assertions))]
    {
        interactivity.source_location = Some(core::panic::Location::caller());
    }
    Div {
        interactivity,
        children: SmallVec::default(),
        prepaint_listener: None,
        image_cache: None,
        prepaint_order_fn: None,
        sticky_children: SmallVec::new(),
        sticky_delta: Point::default(),
        layout_glide: None,
        glide: Default::default(),
        site: core::panic::Location::caller(),
    }
}

/// Where a [`Div`]'s [`Interactivity`] lives. Divs built while a frame is drawn, which is
/// nearly all of them, use the element arena so they don't each cost a heap allocation;
/// the arena outlives every element built during the frame.
enum InteractivityBox {
    Arena(crate::ArenaBox<Interactivity>),
    Heap(Box<Interactivity>),
}

impl InteractivityBox {
    /// Builds the `Interactivity` in place, since moving one in would copy over a kilobyte.
    #[inline]
    fn new() -> Self {
        if crate::window::draw_in_progress() {
            Self::Arena(crate::window::with_element_arena(|arena| {
                arena.alloc(Interactivity::default)
            }))
        } else {
            Self::Heap(Box::default())
        }
    }
}

impl std::ops::Deref for InteractivityBox {
    type Target = Interactivity;

    #[inline]
    fn deref(&self) -> &Interactivity {
        match self {
            Self::Arena(interactivity) => interactivity,
            Self::Heap(interactivity) => interactivity,
        }
    }
}

impl std::ops::DerefMut for InteractivityBox {
    #[inline]
    fn deref_mut(&mut self) -> &mut Interactivity {
        match self {
            Self::Arena(interactivity) => interactivity,
            Self::Heap(interactivity) => interactivity,
        }
    }
}

/// A [`Div`] element, the all-in-one element for building complex UIs in GPUI
pub struct Div {
    // Kept out of line because builder methods move the `Div` by value on every call,
    // and `Interactivity` is over a kilobyte.
    interactivity: InteractivityBox,
    children: SmallVec<[StackSafe<AnyElement>; 2]>,
    prepaint_listener: Option<Box<dyn Fn(Vec<Bounds<Pixels>>, &mut Window, &mut App) + 'static>>,
    image_cache: Option<Box<dyn ImageCacheProvider>>,
    prepaint_order_fn: Option<Box<dyn Fn(&mut Window, &mut App) -> SmallVec<[usize; 8]>>>,
    /// Which children are sticky, from their layout: they prepaint and paint after their
    /// siblings (Astryx patch R18).
    sticky_children: SmallVec<[bool; 8]>,
    /// How far sticky positioning, and a layout glide (patch R19), moved this element this
    /// frame.
    sticky_delta: Point<Pixels>,
    /// The layout glide area this element contains (Astryx patch R19).
    layout_glide: Option<crate::LayoutGlide>,
    /// This element's place in its glide area this frame.
    glide: crate::elements::GlideEntry,
    /// Where in the source this element was built, which names it in a glide area.
    site: &'static core::panic::Location<'static>,
}

impl Div {
    /// Makes this element a layout glide area (Astryx patch R19): when a change is reported
    /// through `glide.armed`, the content inside it that the change moves glides there.
    pub fn layout_glide(mut self, glide: crate::LayoutGlide) -> Self {
        self.layout_glide = Some(glide);
        self
    }

    /// Add a listener to be called when the children of this `Div` are prepainted.
    /// This allows you to store the [`Bounds`] of the children for later use.
    pub fn on_children_prepainted(
        mut self,
        listener: impl Fn(Vec<Bounds<Pixels>>, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.prepaint_listener = Some(Box::new(listener));
        self
    }

    /// Add an image cache at the location of this div in the element tree.
    pub fn image_cache(mut self, cache: impl ImageCacheProvider) -> Self {
        self.image_cache = Some(Box::new(cache));
        self
    }

    /// Specify a function that determines the order in which children are prepainted.
    ///
    /// The function is called at prepaint time and should return a vector of child indices
    /// in the desired prepaint order. Each index should appear exactly once.
    ///
    /// This is useful when the prepaint of one child affects state that another child reads.
    /// For example, in split editor views, the editor with an autoscroll request should
    /// be prepainted first so its scroll position update is visible to the other editor.
    pub fn with_dynamic_prepaint_order(
        mut self,
        order_fn: impl Fn(&mut Window, &mut App) -> SmallVec<[usize; 8]> + 'static,
    ) -> Self {
        self.prepaint_order_fn = Some(Box::new(order_fn));
        self
    }
}

/// A frame state for a `Div` element, which contains layout IDs for its children.
///
/// This struct is used internally by the `Div` element to manage the layout state of its children
/// during the UI update cycle. It holds a small vector of `LayoutId` values, each corresponding to
/// a child element of the `Div`. These IDs are used to query the layout engine for the computed
/// bounds of the children after the layout phase is complete.
pub struct DivFrameState {
    child_layout_ids: SmallVec<[LayoutId; 2]>,
}

/// Interactivity state displayed an manipulated in the inspector.
#[derive(Clone)]
pub struct DivInspectorState {
    /// The inspected element's base style. This is used for both inspecting and modifying the
    /// state. In the future it will make sense to separate the read and write, possibly tracking
    /// the modifications.
    #[cfg(any(feature = "inspector", debug_assertions))]
    pub base_style: Box<StyleRefinement>,
    /// Inspects the bounds of the element.
    pub bounds: Bounds<Pixels>,
    /// Size of the children of the element, or `bounds.size` if it has no children.
    pub content_size: Size<Pixels>,
}

impl Styled for Div {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.interactivity.base_style
    }
}

impl InteractiveElement for Div {
    fn interactivity(&mut self) -> &mut Interactivity {
        &mut self.interactivity
    }
}

impl ParentElement for Div {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        #[cfg(feature = "stacker")]
        self.children
            .extend(elements.into_iter().map(StackSafe::new));
        #[cfg(not(feature = "stacker"))]
        self.children.extend(elements);
    }
}

impl Element for Div {
    type RequestLayoutState = DivFrameState;
    type PrepaintState = Option<Hitbox>;

    fn id(&self) -> Option<ElementId> {
        self.interactivity.element_id.clone()
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        self.interactivity.source_location()
    }

    fn is_inert(&self) -> bool {
        self.interactivity.inert
    }

    fn is_aria_hidden(&self) -> bool {
        self.interactivity.aria_hidden
    }

    fn a11y_role(&self) -> Option<accesskit::Role> {
        // Nodes with `GenericContainer` should never be reported to accesskit.
        // Equivalent to an HTML div with no role.
        self.interactivity
            .override_role
            .filter(|role| *role != accesskit::Role::GenericContainer)
    }

    fn write_a11y_info(&self, node: &mut accesskit::Node) {
        self.interactivity.write_a11y_info(node);
    }

    fn a11y_synthetic_children(
        &mut self,
        _prepaint: &mut Self::PrepaintState,
        builder: &mut crate::A11ySubtreeBuilder,
    ) {
        if let Some(f) = self.interactivity.a11y_synthetic_children.take() {
            f(builder);
        }
    }

    #[cfg_attr(feature = "stacker", stacksafe::stacksafe)]
    fn request_layout(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut child_layout_ids = SmallVec::new();
        let mut sticky_children = SmallVec::new();
        let image_cache = self
            .image_cache
            .as_mut()
            .map(|provider| provider.provide(window, cx));

        let layout_id = window.with_image_cache(image_cache, |window| {
            self.interactivity.request_layout(
                global_id,
                inspector_id,
                window,
                cx,
                |style, window, cx| {
                    window.with_text_style(style.text_style().cloned(), |window| {
                        child_layout_ids = self
                            .children
                            .iter_mut()
                            .map(|child| {
                                // Each sticky child reports itself (patch R18).
                                window.sticky_report = false;
                                let id = child.request_layout(window, cx);
                                sticky_children.push(window.sticky_report);
                                id
                            })
                            .collect::<SmallVec<_>>();
                        window.request_layout(style, child_layout_ids.iter().copied(), cx)
                    })
                },
            )
        });
        self.sticky_children = sticky_children;
        window.sticky_report = is_sticky(&self.interactivity.base_style.sticky);

        (layout_id, DivFrameState { child_layout_ids })
    }

    #[cfg_attr(feature = "stacker", stacksafe::stacksafe)]
    fn prepaint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Hitbox> {
        let image_cache = self
            .image_cache
            .as_mut()
            .map(|provider| provider.provide(window, cx));

        // Patch R18: a sticky element moves within its scrollport (the content mask), never
        // leaving its parent's box.
        let sticky = &self.interactivity.base_style.sticky;
        self.sticky_delta = if is_sticky(sticky) {
            window.sticky_prepaints += 1;
            sticky_delta(
                bounds,
                sticky,
                window.sticky_scrollport(),
                window.sticky_containers.last().copied(),
            )
        } else {
            Point::default()
        };
        // Patch R19: inside a glide area, a moved element glides to its new place.
        self.glide = if window.layout_glides.active() {
            let stuck = self.sticky_delta != Point::default();
            let absolute = matches!(
                self.interactivity.base_style.position,
                Some(crate::Position::Absolute)
            );
            window
                .layout_glides
                .register(global_id, self.site, bounds, stuck || absolute)
        } else {
            Default::default()
        };
        self.sticky_delta = self.sticky_delta + self.glide.delta;
        let delta = self.sticky_delta;
        let bounds = Bounds {
            origin: bounds.origin + delta,
            size: bounds.size,
        };

        let has_prepaint_listener = self.prepaint_listener.is_some();
        let mut children_bounds = Vec::with_capacity(if has_prepaint_listener {
            request_layout.child_layout_ids.len()
        } else {
            0
        });

        let mut child_min = point(Pixels::MAX, Pixels::MAX);
        let mut child_max = Point::default();
        if let Some(handle) = self.interactivity.scroll_anchor.as_ref() {
            *handle.last_origin.borrow_mut() = bounds.origin - window.element_offset();
        }
        let content_size = if request_layout.child_layout_ids.is_empty() {
            bounds.size
        } else if let Some(scroll_handle) = self.interactivity.tracked_scroll_handle.as_ref() {
            let mut state = scroll_handle.0.borrow_mut();
            state.child_bounds = Vec::with_capacity(request_layout.child_layout_ids.len());
            for child_layout_id in &request_layout.child_layout_ids {
                let child_bounds = window.layout_bounds(*child_layout_id);
                child_min = child_min.min(&child_bounds.origin);
                child_max = child_max.max(&child_bounds.bottom_right());
                state.child_bounds.push(child_bounds);
            }
            (child_max - child_min).into()
        } else {
            for child_layout_id in &request_layout.child_layout_ids {
                let child_bounds = window.layout_bounds(*child_layout_id);
                child_min = child_min.min(&child_bounds.origin);
                child_max = child_max.max(&child_bounds.bottom_right());

                if has_prepaint_listener {
                    children_bounds.push(child_bounds);
                }
            }
            (child_max - child_min).into()
        };

        self.interactivity.prepaint(
            global_id,
            inspector_id,
            bounds,
            content_size,
            window,
            cx,
            |style, scroll_offset, hitbox, window, cx| {
                // skip children
                if style.display == Display::None {
                    return hitbox;
                }

                let glide_area = self.layout_glide.clone();
                let glide = self.glide;
                let content_origin = bounds.origin + scroll_offset;
                if let Some(area) = glide_area.clone() {
                    let visible = window.content_mask().bounds.intersect(&bounds);
                    let now = cx.background_executor().now();
                    window
                        .layout_glides
                        .push_area(area, visible, content_origin, now);
                } else if glide.tracked {
                    window
                        .layout_glides
                        .push_children(glide.key, content_origin);
                }
                window.with_image_cache(image_cache, |window| {
                    window.sticky_containers.push(bounds);
                    window.with_element_offset(scroll_offset + delta, |window| {
                        if let Some(order_fn) = &self.prepaint_order_fn {
                            let order = order_fn(window, cx);
                            for idx in order {
                                if let Some(child) = self.children.get_mut(idx) {
                                    child.prepaint(window, cx);
                                }
                            }
                        } else {
                            // Sticky children last, so their hitboxes sit on top.
                            for pass_sticky in [false, true] {
                                for (ix, child) in self.children.iter_mut().enumerate() {
                                    let sticky =
                                        self.sticky_children.get(ix).copied().unwrap_or(false);
                                    if sticky == pass_sticky {
                                        child.prepaint(window, cx);
                                    }
                                }
                            }
                        }
                    });
                    window.sticky_containers.pop();

                    if let Some(listener) = self.prepaint_listener.as_ref() {
                        listener(children_bounds, window, cx);
                    }
                });
                if glide_area.is_some() {
                    if window.layout_glides.pop_area() {
                        window.request_animation_frame();
                    }
                } else if glide.tracked {
                    window.layout_glides.pop_children();
                }

                hitbox
            },
        )
    }

    #[cfg_attr(feature = "stacker", stacksafe::stacksafe)]
    fn paint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        hitbox: &mut Option<Hitbox>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let image_cache = self
            .image_cache
            .as_mut()
            .map(|provider| provider.provide(window, cx));

        let bounds = Bounds {
            origin: bounds.origin + self.sticky_delta,
            size: bounds.size,
        };
        let ordered = self.prepaint_order_fn.is_none();
        let glide_opacity = self.glide.opacity;
        window.with_image_cache(image_cache, |window| {
            window.with_element_opacity(glide_opacity, |window| {
                self.interactivity.paint(
                    global_id,
                    inspector_id,
                    bounds,
                    hitbox.as_ref(),
                    window,
                    cx,
                    |style, window, cx| {
                        // skip children
                        if style.display == Display::None {
                            return;
                        }

                        if !ordered {
                            for child in &mut self.children {
                                child.paint(window, cx);
                            }
                            return;
                        }
                        // Sticky children paint above their siblings (patch R18).
                        for pass_sticky in [false, true] {
                            for (ix, child) in self.children.iter_mut().enumerate() {
                                let sticky = self.sticky_children.get(ix).copied().unwrap_or(false);
                                if sticky == pass_sticky {
                                    child.paint(window, cx);
                                }
                            }
                        }
                    },
                )
            })
        });
    }
}

#[derive(Default)]
pub(crate) struct AriaProperties {
    pub(crate) author_id: Option<SharedString>,
    pub(crate) label: Option<SharedString>,
    pub(crate) description: Option<SharedString>,
    pub(crate) keyshortcuts: Option<SharedString>,
    pub(crate) selected: Option<bool>,
    pub(crate) expanded: Option<bool>,
    pub(crate) toggled: Option<accesskit::Toggled>,
    pub(crate) numeric_value: Option<f64>,
    pub(crate) min_numeric_value: Option<f64>,
    pub(crate) max_numeric_value: Option<f64>,
    pub(crate) numeric_value_step: Option<f64>,
    pub(crate) value: Option<SharedString>,
    pub(crate) placeholder: Option<SharedString>,
    pub(crate) orientation: Option<accesskit::Orientation>,
    pub(crate) level: Option<usize>,
    pub(crate) position_in_set: Option<usize>,
    pub(crate) size_of_set: Option<usize>,
    pub(crate) row_index: Option<usize>,
    pub(crate) column_index: Option<usize>,
    pub(crate) row_count: Option<usize>,
    pub(crate) column_count: Option<usize>,
    // Astryx patch R6: ARIA states.
    pub(crate) disabled: bool,
    pub(crate) read_only: bool,
    pub(crate) required: bool,
    pub(crate) invalid: bool,
    pub(crate) busy: bool,
    pub(crate) modal: bool,
    pub(crate) multiselectable: bool,
    // Astryx patch R9: aria-current.
    pub(crate) current: Option<accesskit::AriaCurrent>,
    // Astryx patch R12: the kind of popup a trigger opens.
    pub(crate) has_popup: Option<accesskit::HasPopup>,
    // Astryx patch R14: a sorted column header's direction.
    pub(crate) sort_direction: Option<accesskit::SortDirection>,
    // Astryx patch R31: live regions.
    pub(crate) live: Option<accesskit::Live>,
    pub(crate) atomic: bool,
}

/// The interactivity struct. Powers all of the general-purpose
/// interactivity in the `Div` element.
#[derive(Default)]
pub struct Interactivity {
    /// The element ID of the element. In id is required to support a stateful subset of the interactivity such as on_click.
    pub element_id: Option<ElementId>,
    /// Whether the element was clicked. This will only be present after layout.
    pub active: Option<bool>,
    /// Whether the element was hovered. This will only be present after paint if an hitbox
    /// was created for the interactive element.
    pub hovered: Option<bool>,
    pub(crate) tooltip_id: Option<TooltipId>,
    pub(crate) content_size: Size<Pixels>,
    pub(crate) key_context: Option<KeyContext>,
    pub(crate) focusable: bool,
    pub(crate) tracked_focus_handle: Option<FocusHandle>,
    pub(crate) tracked_scroll_handle: Option<ScrollHandle>,
    pub(crate) scroll_anchor: Option<ScrollAnchor>,
    pub(crate) scroll_offset: Option<Rc<RefCell<Point<Pixels>>>>,
    pub(crate) ongoing_scroll: Option<Rc<RefCell<OngoingScroll>>>,
    /// How far the element can scroll, from its last prepaint (Astryx patch R17).
    pub(crate) scroll_max: Option<Rc<Cell<Point<Pixels>>>>,
    /// Its scrollbars' state (Astryx patch R17).
    pub(crate) scrollbar: Option<Rc<RefCell<super::scrollbars::ScrollbarState>>>,
    /// Its smooth scrolling and snapping (Astryx patches R42 and R43).
    pub(crate) scroll_motion: Option<Rc<RefCell<ScrollMotion>>>,
    /// This frame's scrollbar hitboxes, above the children.
    pub(crate) scrollbar_hitboxes: Vec<(crate::Axis, Hitbox)>,
    pub(crate) group: Option<SharedString>,
    /// The base style of the element, before any modifications are applied
    /// by focus, active, etc.
    pub base_style: Box<StyleRefinement>,
    pub(crate) focus_style: Option<Box<StyleRefinement>>,
    pub(crate) in_focus_style: Option<Box<StyleRefinement>>,
    pub(crate) focus_visible_style: Option<Box<StyleRefinement>>,
    pub(crate) hover_style: Option<Box<StyleRefinement>>,
    pub(crate) group_hover_style: Option<GroupStyle>,
    pub(crate) active_style: Option<Box<StyleRefinement>>,
    pub(crate) group_active_style: Option<GroupStyle>,
    pub(crate) drag_over_styles: Vec<(
        TypeId,
        Box<dyn Fn(&dyn Any, &mut Window, &mut App) -> StyleRefinement>,
    )>,
    pub(crate) group_drag_over_styles: Vec<(TypeId, GroupStyle)>,
    pub(crate) mouse_down_listeners: Vec<MouseDownListener>,
    pub(crate) mouse_up_listeners: Vec<MouseUpListener>,
    pub(crate) mouse_pressure_listeners: Vec<MousePressureListener>,
    pub(crate) mouse_move_listeners: Vec<MouseMoveListener>,
    pub(crate) mouse_exit_listeners: Vec<MouseExitListener>,
    pub(crate) file_drop_exit_listeners: Vec<FileDropExitListener>,
    pub(crate) scroll_listeners: Vec<ScrollListener>,
    pub(crate) pinch_listeners: Vec<PinchListener>,
    pub(crate) back_gesture_listeners: Vec<BackGestureListener>,
    pub(crate) key_down_listeners: Vec<KeyDownListener>,
    pub(crate) key_up_listeners: Vec<KeyUpListener>,
    pub(crate) modifiers_changed_listeners: Vec<ModifiersChangedListener>,
    pub(crate) action_listeners: Vec<(TypeId, ActionListener)>,
    pub(crate) drop_listeners: Vec<(TypeId, DropListener)>,
    pub(crate) can_drop_predicate: Option<CanDropPredicate>,
    pub(crate) click_listeners: Vec<ClickListener>,
    pub(crate) aux_click_listeners: Vec<ClickListener>,
    pub(crate) drag_listener: Option<DragListener>,
    pub(crate) hover_listener: Option<Box<dyn Fn(&bool, &mut Window, &mut App)>>,
    pub(crate) hover_listener_mode: HoverListenerMode,
    pub(crate) tooltip_builder: Option<TooltipBuilder>,
    pub(crate) tooltip_show_delay: Option<Duration>,
    pub(crate) window_control: Option<WindowControlArea>,
    pub(crate) hitbox_behavior: HitboxBehavior,
    pub(crate) tab_index: Option<isize>,
    /// Astryx patch R20: this element and its subtree are inert.
    pub(crate) inert: bool,
    /// Astryx patch R41: this element and its subtree are hidden from assistive technology.
    pub(crate) aria_hidden: bool,
    /// Astryx patch R54: whether text selections hold this element's text; `None` follows
    /// its parent and its role.
    pub(crate) user_select: Option<bool>,
    /// Where this element's offscreen layer is kept for snapshots (Astryx patch R3).
    pub(crate) retain_layer: Option<ElementId>,
    pub(crate) tab_group: bool,
    /// Astryx patch R12: a focus trap.
    pub(crate) tab_trap: bool,
    pub(crate) tab_stop: bool,

    pub(crate) a11y_action_listeners:
        Vec<(accesskit::Action, crate::window::a11y::A11yActionListener)>,
    pub(crate) a11y_synthetic_children: Option<Box<dyn FnOnce(&mut crate::A11ySubtreeBuilder)>>,
    pub(crate) report_active_descendant_focus: bool,
    // Astryx patch R13: the active descendant of an element elsewhere.
    pub(crate) active_descendant_of: Option<FocusHandle>,
    // Astryx patch R15: a name other elements' relations refer to, and the
    // named elements this one controls (`aria-controls`).
    pub(crate) a11y_name: Option<SharedString>,
    pub(crate) aria_controls: SmallVec<[SharedString; 2]>,
    // Astryx patch R31: naming and describing relations.
    pub(crate) aria_labelled_by: SmallVec<[SharedString; 2]>,
    pub(crate) aria_described_by: SmallVec<[SharedString; 2]>,
    pub(crate) override_role: Option<accesskit::Role>,
    pub(crate) aria: AriaProperties,

    #[cfg(any(feature = "inspector", debug_assertions))]
    pub(crate) source_location: Option<&'static core::panic::Location<'static>>,

    #[cfg(any(test, all(debug_assertions, feature = "test-support")))]
    pub(crate) debug_selector: Option<String>,
}

impl Interactivity {
    /// Layout this element according to this interactivity state's configured styles
    pub fn request_layout(
        &mut self,
        global_id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
        f: impl FnOnce(Style, &mut Window, &mut App) -> LayoutId,
    ) -> LayoutId {
        #[cfg(any(feature = "inspector", debug_assertions))]
        window.with_inspector_state(
            _inspector_id,
            cx,
            |inspector_state: &mut Option<DivInspectorState>, _window| {
                if let Some(inspector_state) = inspector_state {
                    self.base_style = inspector_state.base_style.clone();
                } else {
                    *inspector_state = Some(DivInspectorState {
                        base_style: self.base_style.clone(),
                        bounds: Default::default(),
                        content_size: Default::default(),
                    })
                }
            },
        );

        window.with_optional_element_state::<InteractiveElementState, _>(
            global_id,
            |element_state, window| {
                let mut element_state =
                    element_state.map(|element_state| element_state.unwrap_or_default());

                if let Some(element_state) = element_state.as_ref()
                    && cx.has_active_drag()
                {
                    if let Some(pending_mouse_down) = element_state.pending_mouse_down.as_ref() {
                        *pending_mouse_down.borrow_mut() = None;
                    }
                    if let Some(clicked_state) = element_state.clicked_state.as_ref() {
                        *clicked_state.borrow_mut() = ElementClickedState::default();
                    }
                }

                // Ensure we store a focus handle in our element state if we're focusable.
                // If there's an explicit focus handle we're tracking, use that. Otherwise
                // create a new handle and store it in the element state, which lives for as
                // as frames contain an element with this id.
                if self.focusable
                    && self.tracked_focus_handle.is_none()
                    && let Some(element_state) = element_state.as_mut()
                {
                    let mut handle = element_state
                        .focus_handle
                        .get_or_insert_with(|| cx.focus_handle())
                        .clone()
                        .tab_stop(self.tab_stop);

                    if let Some(index) = self.tab_index {
                        handle = handle.tab_index(index);
                    }

                    self.tracked_focus_handle = Some(handle);
                }

                if let Some(scroll_handle) = self.tracked_scroll_handle.as_ref() {
                    let scroll_handle_state = scroll_handle.0.borrow();
                    self.scroll_offset = Some(scroll_handle_state.offset.clone());
                    self.ongoing_scroll = Some(scroll_handle_state.ongoing_scroll.clone());
                    self.scroll_motion = Some(scroll_handle_state.motion.clone());
                } else if (self.base_style.overflow.x == Some(Overflow::Scroll)
                    || self.base_style.overflow.y == Some(Overflow::Scroll))
                    && let Some(element_state) = element_state.as_mut()
                {
                    self.scroll_offset = Some(
                        element_state
                            .scroll_offset
                            .get_or_insert_with(Rc::default)
                            .clone(),
                    );
                    self.ongoing_scroll = Some(
                        element_state
                            .ongoing_scroll
                            .get_or_insert_with(|| Rc::new(RefCell::new(OngoingScroll::default())))
                            .clone(),
                    );
                    self.scroll_motion = Some(
                        element_state
                            .scroll_motion
                            .get_or_insert_with(Rc::default)
                            .clone(),
                    );
                }

                if self.scroll_offset.is_some()
                    && let Some(element_state) = element_state.as_mut()
                {
                    self.scroll_max = Some(
                        element_state
                            .scroll_max
                            .get_or_insert_with(Rc::default)
                            .clone(),
                    );
                    self.scrollbar = Some(
                        element_state
                            .scrollbar
                            .get_or_insert_with(Rc::default)
                            .clone(),
                    );
                }

                let style = self.compute_style_internal(None, element_state.as_mut(), window, cx);
                // The element's children lay out in the direction it sets (Astryx patch R27).
                let layout_id = match style.text_direction {
                    Some(direction) => {
                        window.with_layout_direction(direction, |window| f(style, window, cx))
                    }
                    None => f(style, window, cx),
                };
                (layout_id, element_state)
            },
        )
    }

    /// Commit the bounds of this element according to this interactivity state's configured styles.
    pub fn prepaint<R>(
        &mut self,
        global_id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        content_size: Size<Pixels>,
        window: &mut Window,
        cx: &mut App,
        f: impl FnOnce(&Style, Point<Pixels>, Option<Hitbox>, &mut Window, &mut App) -> R,
    ) -> R {
        self.content_size = content_size;

        #[cfg(any(feature = "inspector", debug_assertions))]
        window.with_inspector_state(
            _inspector_id,
            cx,
            |inspector_state: &mut Option<DivInspectorState>, _window| {
                if let Some(inspector_state) = inspector_state {
                    inspector_state.bounds = bounds;
                    inspector_state.content_size = content_size;
                }
            },
        );

        if let Some(focus_handle) = self.tracked_focus_handle.as_ref() {
            window.set_focus_handle(focus_handle, cx);
            // Astryx patch R42: a snap area holding focus is preferred.
            if focus_handle.is_focused(window) {
                window.snap_focus_count += 1;
            }

            if window.a11y.is_active() {
                if let Some(global_id) = global_id {
                    let node_id = global_id.accesskit_node_id();
                    window.a11y.set_focusable(node_id, focus_handle.id);
                    if focus_handle.is_focused(window) {
                        window.a11y.set_focus(node_id);
                    }
                } else if focus_handle.is_focused(window) {
                    // Focusable, but with no element id it can't have an
                    // accessibility node, so screen readers fall back to the
                    // whole window.
                    window
                        .a11y
                        .note_focus_without_node(focus_handle.id, "it has no element id");
                }
            }
        }

        if self.report_active_descendant_focus && window.a11y.is_active() {
            if let Some(global_id) = global_id {
                window
                    .a11y
                    .set_active_descendant(global_id.accesskit_node_id());
            }
        }
        if let Some(owner) = self.active_descendant_of.as_ref()
            && window.a11y.is_active()
            && let Some(global_id) = global_id
        {
            // Recorded whether or not the owner is focused, so that a cached view's reuse
            // works it out again (Astryx patch R15's addition).
            let focus = window.focus;
            window
                .a11y
                .set_active_descendant_of(global_id.accesskit_node_id(), owner.id, focus);
        }
        // Astryx patch R15: names and the relations that use them resolve
        // when the frame's tree is finished.
        if window.a11y.is_active()
            && let Some(global_id) = global_id
        {
            let node_id = global_id.accesskit_node_id();
            if let Some(name) = self.a11y_name.clone() {
                window.a11y.nodes.name_node(name, node_id);
            }
            for (relation, names) in [
                (
                    crate::window::a11y::A11yRelation::Controls,
                    &self.aria_controls,
                ),
                (
                    crate::window::a11y::A11yRelation::LabelledBy,
                    &self.aria_labelled_by,
                ),
                (
                    crate::window::a11y::A11yRelation::DescribedBy,
                    &self.aria_described_by,
                ),
            ] {
                if !names.is_empty() {
                    window.a11y.nodes.relate(node_id, relation, names.clone());
                }
            }
        }
        window.with_optional_element_state::<InteractiveElementState, _>(
            global_id,
            |element_state, window| {
                let mut element_state =
                    element_state.map(|element_state| element_state.unwrap_or_default());
                let style = self.compute_style_internal(None, element_state.as_mut(), window, cx);

                if let Some(element_state) = element_state.as_mut() {
                    if let Some(clicked_state) = element_state.clicked_state.as_ref() {
                        let clicked_state = clicked_state.borrow();
                        self.active = Some(clicked_state.element);
                    }
                    if self.hover_style.is_some() || self.group_hover_style.is_some() {
                        element_state
                            .hover_state
                            .get_or_insert_with(Default::default);
                    }
                    if let Some(active_tooltip) = element_state.active_tooltip.as_ref() {
                        if self.tooltip_builder.is_some() {
                            self.tooltip_id = set_tooltip_on_window(active_tooltip, window);
                        } else {
                            // If there is no longer a tooltip builder, remove the active tooltip.
                            if let Some(long_press_tooltip_active) =
                                element_state.long_press_tooltip_active.as_ref()
                            {
                                long_press_tooltip_active.set(false);
                            }
                            element_state.active_tooltip.take();
                        }
                    }
                }

                // Patch R3: an element that rotates composites its scale and
                // translation with its layer.
                let layer_effects =
                    style.layer_effects(bounds, window.rem_size(), self.retain_layer.is_some());
                let transform = if style.rotates() {
                    None
                } else {
                    style.element_transform(bounds, window.rem_size())
                };
                let retain_layer = self.retain_layer.clone();
                window.with_optional_offscreen_layer(
                    retain_layer,
                    bounds,
                    layer_effects.as_ref(),
                    |window| {
                        window.with_element_transform(transform, |window| {
                            // Patch R25: the element's forced colors and direction.
                            window.with_element_paint(&style, |window| {
                                window.with_text_style(style.text_style().cloned(), |window| {
                                    let overflow_mask =
                                        style.overflow_mask(bounds, window.rem_size());
                                    // Patch R18: a fitting `WhenScrollable` clip still clips,
                                    // but its sticky descendants keep the scrollport outside
                                    // it. The fit is this frame's layout, so the first frame
                                    // that overflows already bounds them.
                                    let outer_port = (overflow_mask.is_some()
                                        && style.sticky_containment
                                            == crate::StickyContainment::WhenScrollable
                                        && !self.overflows(bounds, &style, window))
                                    .then(|| window.screen_sticky_scrollport());
                                    // Patch R18: otherwise a scroller's own box is its sticky
                                    // descendants' scrollport, as a CSS scroll container's is,
                                    // not its box cut down by the clips around it: a sticky
                                    // element in a scroller scrolled partly out of the page
                                    // stays in that scroller. A clip that does not scroll
                                    // (`overflow_hidden`, which stands for CSS's `clip` as
                                    // often as for `hidden`) passes the clip around it on.
                                    let scroller = style.overflow.x == Overflow::Scroll
                                        || style.overflow.y == Overflow::Scroll;
                                    let sticky_port = outer_port.or_else(|| {
                                        overflow_mask.as_ref().filter(|_| scroller).map(|mask| {
                                            window.element_transform().apply_bounds(mask.bounds)
                                        })
                                    });
                                    window.with_content_mask(overflow_mask, |window| {
                                        // Patch R20: nothing inert is a pointer target.
                                        let hitbox = if window.inert_depth == 0
                                            && self.should_insert_hitbox(&style, window, cx)
                                        {
                                            Some(window.insert_hitbox(bounds, self.hitbox_behavior))
                                        } else {
                                            None
                                        };

                                        // Window prepaint checks whether the active tooltip is still hovered
                                        // after this, so it needs the bounds from this frame rather than the
                                        // ones from when the tooltip was scheduled.
                                        if self.tooltip_builder.is_some()
                                            && let Some(hitbox) = hitbox.as_ref()
                                            && let Some(element_state) = element_state.as_mut()
                                        {
                                            element_state
                                                .tooltip_source_bounds
                                                .get_or_insert_with(Default::default)
                                                .set(
                                                    hitbox
                                                        .bounds
                                                        .intersect(&hitbox.content_mask.bounds),
                                                );
                                        }

                                        let scroll_offset =
                                            self.clamp_scroll_position(bounds, &style, window, cx);
                                        // Astryx patch R42: this element as a snap area of the
                                        // scroll container around it, and as a container itself.
                                        let snap_area =
                                            self.begin_snap_area(global_id, bounds, &style, window);
                                        let snap_frame = self.begin_snap_frame(
                                            bounds,
                                            &style,
                                            scroll_offset,
                                            window,
                                        );
                                        let result =
                                            window.with_element_opacity(style.opacity, |window| {
                                                window.with_sticky_scrollport(
                                                    sticky_port,
                                                    |window| {
                                                        f(&style, scroll_offset, hitbox, window, cx)
                                                    },
                                                )
                                            });
                                        if snap_frame {
                                            self.end_snap_frame(
                                                bounds,
                                                &style,
                                                scroll_offset,
                                                window,
                                            );
                                        }
                                        self.end_snap_area(snap_area, window);
                                        self.insert_scrollbar_hitboxes(
                                            bounds,
                                            &style,
                                            scroll_offset,
                                            window,
                                            cx,
                                        );
                                        (result, element_state)
                                    })
                                })
                            })
                        })
                    },
                )
            },
        )
    }

    fn should_insert_hitbox(&self, style: &Style, window: &Window, cx: &App) -> bool {
        self.hitbox_behavior != HitboxBehavior::Normal
            || self.window_control.is_some()
            || style.mouse_cursor.is_some()
            || self.group.is_some()
            || self.scroll_offset.is_some()
            || self.tracked_focus_handle.is_some()
            || self.hover_style.is_some()
            || self.group_hover_style.is_some()
            || self.hover_listener.is_some()
            || !self.mouse_up_listeners.is_empty()
            || !self.mouse_pressure_listeners.is_empty()
            || !self.mouse_down_listeners.is_empty()
            || !self.mouse_move_listeners.is_empty()
            || !self.mouse_exit_listeners.is_empty()
            || !self.file_drop_exit_listeners.is_empty()
            || !self.click_listeners.is_empty()
            || !self.aux_click_listeners.is_empty()
            || !self.scroll_listeners.is_empty()
            || self.has_pinch_listeners()
            || !self.back_gesture_listeners.is_empty()
            || self.drag_listener.is_some()
            || !self.drop_listeners.is_empty()
            || !self.drag_over_styles.is_empty()
            || self.tooltip_builder.is_some()
            || window.is_inspector_picking(cx)
    }

    /// Astryx patch R42: records this element as a snap area of the scroll container
    /// prepainting around it, if it aligns on an axis and that container snaps. Returns its
    /// place in the container's list and the focus count before its descendants.
    fn begin_snap_area(
        &self,
        global_id: Option<&GlobalElementId>,
        bounds: Bounds<Pixels>,
        style: &Style,
        window: &mut Window,
    ) -> Option<(usize, u64)> {
        let align = style.scroll_snap_align;
        if align.block == crate::SnapAlign::None && align.inline == crate::SnapAlign::None {
            return None;
        }
        let margin = style.scroll_margin.to_pixels(window.rem_size());
        let focused = self
            .tracked_focus_handle
            .as_ref()
            .is_some_and(|handle| handle.is_focused(window));
        let focus_count = window.snap_focus_count;
        let frame = window
            .snap_frames
            .last_mut()
            .filter(|frame| frame.collect)?;
        let rect = super::scroll_snap::SnapRect::new(
            f32::from(bounds.left() - margin.left - frame.origin.x),
            f32::from(bounds.top() - margin.top - frame.origin.y),
            f32::from(bounds.size.width + margin.left + margin.right),
            f32::from(bounds.size.height + margin.top + margin.bottom),
        );
        let index = frame.areas.len();
        let inline = if frame.rtl {
            super::scroll_snap::flip(align.inline)
        } else {
            align.inline
        };
        frame.areas.push(super::scroll_snap::SnapArea {
            align: point(inline, align.block),
            rect,
            stop: style.scroll_snap_stop,
            focus_within: focused,
            id: global_id.map_or(super::scroll_snap::UNNAMED_AREA | index as u64, |id| {
                id.accesskit_node_id().0
            }),
            parent_offset: frame.open.last().map_or(0, |parent| index - parent),
        });
        frame.open.push(index);
        Some((index, focus_count))
    }

    /// Astryx patch R42: closes this element's snap area; it holds focus when a focused
    /// element prepainted inside it.
    fn end_snap_area(&self, area: Option<(usize, u64)>, window: &mut Window) {
        let Some((index, focus_count)) = area else {
            return;
        };
        let focus_within = window.snap_focus_count != focus_count;
        if let Some(frame) = window.snap_frames.last_mut() {
            frame.open.pop();
            if let Some(area) = frame.areas.get_mut(index) {
                area.focus_within |= focus_within;
            }
        }
    }

    /// Astryx patch R42: a scroll container collects the snap areas among its descendants
    /// while they prepaint; one that doesn't snap still keeps them from the containers
    /// around it. Returns whether it pushed a frame.
    fn begin_snap_frame(
        &self,
        bounds: Bounds<Pixels>,
        style: &Style,
        scroll_offset: Point<Pixels>,
        window: &mut Window,
    ) -> bool {
        if self.scroll_offset.is_none()
            || (style.overflow.x != Overflow::Scroll && style.overflow.y != Overflow::Scroll)
        {
            return false;
        }
        let collect =
            style.scroll_snap_axis != crate::ScrollSnapAxis::None && self.scroll_motion.is_some();
        if !collect && let Some(motion) = self.scroll_motion.as_ref() {
            motion.borrow_mut().snap = None;
        }
        let rtl = window.text_direction() == crate::TextDirection::Rtl;
        // Children land on the device pixel grid by their whole offset (`layout_bounds`).
        let element_offset = window.element_offset();
        let origin = bounds.origin + window.pixel_snap_point(element_offset + scroll_offset)
            - window.pixel_snap_point(element_offset);
        window.snap_frames.push(super::scroll_snap::SnapFrame {
            origin,
            element_offset,
            collect,
            rtl,
            areas: Vec::new(),
            open: Vec::new(),
        });
        true
    }

    /// Astryx patch R42: the snapport in the element's own coordinates, as Blink's
    /// `SnapCoordinator` takes it: the padding box less the scroll padding.
    fn snapport(
        bounds: Bounds<Pixels>,
        style: &Style,
        rem_size: Pixels,
    ) -> super::scroll_snap::SnapRect {
        let border = style.border_widths.to_pixels(rem_size);
        let padding = style.scroll_padding.to_pixels(bounds.size.into(), rem_size);
        super::scroll_snap::SnapRect::new(
            f32::from(border.left + padding.left),
            f32::from(border.top + padding.top),
            f32::from(
                (bounds.size.width - border.left - border.right - padding.left - padding.right)
                    .max(px(0.)),
            ),
            f32::from(
                (bounds.size.height - border.top - border.bottom - padding.top - padding.bottom)
                    .max(px(0.)),
            ),
        )
    }

    /// Astryx patch R42: builds this frame's snap container from the areas its descendants
    /// recorded, and snaps again after a layout change (`SnapAfterLayout`): back to the
    /// areas it was snapped to, at once, when nothing else is moving it.
    fn end_snap_frame(
        &self,
        bounds: Bounds<Pixels>,
        style: &Style,
        frame_offset: Point<Pixels>,
        window: &mut Window,
    ) {
        let Some(frame) = window.snap_frames.pop() else {
            return;
        };
        let (Some(motion), Some(offset), true) = (
            self.scroll_motion.as_ref(),
            self.scroll_offset.as_ref(),
            frame.collect,
        ) else {
            return;
        };
        let snapport = Self::snapport(bounds, style, window.rem_size());
        let max = self
            .scroll_max
            .as_ref()
            .map_or(Point::default(), |max| max.get());
        let mut container = super::scroll_snap::SnapContainer::new(
            style.scroll_snap_axis,
            style.scroll_snap_strictness,
            snapport,
            point(f32::from(max.x), f32::from(max.y)),
        );
        // An element that moved its own offset while its children prepainted (a uniform
        // list scrolling to an item) placed them by the new one.
        let scroll_offset = *offset.borrow();
        let shift = window.pixel_snap_point(frame.element_offset + scroll_offset)
            - window.pixel_snap_point(frame.element_offset + frame_offset);
        for mut area in frame.areas {
            area.rect.x -= f32::from(shift.x);
            area.rect.y -= f32::from(shift.y);
            container.add_area(area);
        }
        let dragging = self
            .scrollbar
            .as_ref()
            .is_some_and(|scrollbar| scrollbar.borrow().drag.is_some());
        let mut motion = motion.borrow_mut();
        motion.viewport = crate::size(snapport.width, snapport.height);
        let previous = motion.snap.take();
        if let Some(previous) = previous.as_ref() {
            container.carry_targets(previous.targets());
        }
        let changed = previous.as_ref() != Some(&container);
        motion.snap = Some(container);
        if changed && !dragging && !motion.is_animating() && !motion.gesture.pending_end {
            let current = position_of(scroll_offset);
            if let Some(target) =
                motion.snap_position(&super::scroll_snap::SnapStrategy::target_element(current))
                && target != current
            {
                *offset.borrow_mut() = offset_of(target);
                // This frame's children are already in place: draw again at the snap.
                window.request_animation_frame();
            }
        }
    }

    /// Whether this element's content overflows an axis it clips, by this frame's layout
    /// (Astryx patch R18).
    fn overflows(&self, bounds: Bounds<Pixels>, style: &Style, window: &Window) -> bool {
        let scroll_max = self.scroll_max(bounds, style, window);
        (style.overflow.x != Overflow::Visible && scroll_max.x > Pixels::ZERO)
            || (style.overflow.y != Overflow::Visible && scroll_max.y > Pixels::ZERO)
    }

    /// How far the padded content reaches past the bounds on each axis: as far as it scrolls.
    fn scroll_max(&self, bounds: Bounds<Pixels>, style: &Style, window: &Window) -> Point<Pixels> {
        fn round_to_two_decimals(pixels: Pixels) -> Pixels {
            const ROUNDING_FACTOR: f32 = 100.0;
            (pixels * ROUNDING_FACTOR).round() / ROUNDING_FACTOR
        }

        let rem_size = window.rem_size();
        // Taffy lays the box out with the padding snapped to the device pixel
        // grid (`to_taffy`); recomputed unsnapped, e.g. py_1 at a fractional
        // rem size, it exceeds `bounds` and leaves the box scrollable by the
        // sub-pixel difference.
        let padding = style
            .padding
            .to_pixels(bounds.size.into(), rem_size)
            .map(|edge| window.pixel_snap(*edge));
        let padding_size = size(padding.left + padding.right, padding.top + padding.bottom);
        // The floating point values produced by Taffy and ours often vary
        // slightly after ~5 decimal places. This can lead to cases where after
        // subtracting these, the container becomes scrollable for less than
        // 0.00000x pixels. As we generally don't benefit from a precision that
        // high for the maximum scroll, we round the scroll max to 2 decimal
        // places here.
        let padded_content_size = self.content_size + padding_size;
        Point::from(padded_content_size - bounds.size)
            .map(round_to_two_decimals)
            .max(&Default::default())
    }

    fn clamp_scroll_position(
        &self,
        bounds: Bounds<Pixels>,
        style: &Style,
        window: &mut Window,
        cx: &mut App,
    ) -> Point<Pixels> {
        if let Some(scroll_offset) = self.scroll_offset.as_ref() {
            let offset_cell = scroll_offset.clone();
            let mut scroll_to_bottom = false;
            if let Some(scroll_handle) = self.tracked_scroll_handle.as_ref() {
                {
                    let mut scroll_handle_state = scroll_handle.0.borrow_mut();
                    scroll_handle_state.overflow = style.overflow;
                    // Scrolling to an item needs this frame's bounds and overflow.
                    // What the handle remembers is from the last frame, and is
                    // empty the first time the element is drawn.
                    scroll_handle_state.bounds = bounds;
                    // Astryx patch R43: a smooth scroll to an item aims inside this frame's
                    // range.
                    scroll_handle_state.max_offset = self.scroll_max(bounds, style, window);
                    scroll_to_bottom = mem::take(&mut scroll_handle_state.scroll_to_bottom);
                }
                scroll_handle.scroll_to_active_item();
            }
            let tracked_scroll_handle = self
                .tracked_scroll_handle
                .as_ref()
                .map(|handle| handle.0.borrow_mut());

            let scroll_max = self.scroll_max(bounds, style, window);
            // Clamp scroll offset in case scroll max is smaller now (e.g., if children
            // were removed or the bounds became larger).
            let mut scroll_offset = scroll_offset.borrow_mut();

            // Astryx patches R42 and R43: a smooth scroll, a snap or a snap fling moves the
            // offset frame by frame.
            if let Some(motion) = self.scroll_motion.as_ref() {
                let now = cx.background_executor().now();
                let mut motion = motion.borrow_mut();
                motion.reduce_motion = cx.reduce_motion();
                motion.smooth_style = style.scroll_behavior == crate::ScrollBehavior::Smooth;
                let snapport = Self::snapport(bounds, style, window.rem_size());
                motion.viewport = size(snapport.width, snapport.height);
                if let Some(position) = motion.tick(now, position_of(*scroll_offset)) {
                    *scroll_offset = offset_of(position);
                    if let Some(scrollbar) = self.scrollbar.as_ref() {
                        scrollbar.borrow_mut().last_activity = Some(now);
                    }
                }
                if motion.is_animating() {
                    window.request_animation_frame();
                }
            }

            scroll_offset.x = scroll_offset.x.clamp(-scroll_max.x, px(0.));
            if scroll_to_bottom {
                scroll_offset.y = -scroll_max.y;
            } else {
                scroll_offset.y = scroll_offset.y.clamp(-scroll_max.y, px(0.));
            }

            if let Some(mut scroll_handle_state) = tracked_scroll_handle {
                scroll_handle_state.max_offset = scroll_max;
                scroll_handle_state.bounds = bounds;
            }
            if let Some(max) = self.scroll_max.as_ref() {
                max.set(scroll_max);
            }

            // Astryx patch R70: the window keeps the scroll containers it prepaints, so that
            // a screen reader's press can first scroll what it presses into view. Only the
            // axes the element clips scroll.
            let reach = point(
                if style.overflow.x != Overflow::Visible {
                    scroll_max.x
                } else {
                    Pixels::ZERO
                },
                if style.overflow.y != Overflow::Visible {
                    scroll_max.y
                } else {
                    Pixels::ZERO
                },
            );
            if reach != Point::default() {
                window.register_scroll_region(bounds, offset_cell, reach);
            }

            *scroll_offset
        } else {
            Point::default()
        }
    }

    /// Paint this element according to this interactivity state's configured styles
    /// and bind the element's mouse and keyboard events.
    ///
    /// content_size is the size of the content of the element, which may be larger than the
    /// element's bounds if the element is scrollable.
    ///
    /// the final computed style will be passed to the provided function, along
    /// with the current scroll offset
    pub fn paint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        hitbox: Option<&Hitbox>,
        window: &mut Window,
        cx: &mut App,
        f: impl FnOnce(&Style, &mut Window, &mut App),
    ) {
        // Astryx patch R41: the element's text is found by its `aria_id` name and the focus
        // handle it tracks.
        let own_text_span = window.alias_text_span(
            global_id,
            self.a11y_name.as_ref(),
            self.tracked_focus_handle.as_ref().map(|handle| handle.id),
        );
        self.hovered = hitbox.map(|hitbox| hitbox.is_hovered(window));
        window.with_optional_element_state::<InteractiveElementState, _>(
            global_id,
            |element_state, window| {
                let mut element_state =
                    element_state.map(|element_state| element_state.unwrap_or_default());

                let style = self.compute_style_internal(hitbox, element_state.as_mut(), window, cx);

                #[cfg(any(test, all(debug_assertions, feature = "test-support")))]
                if let Some(debug_selector) = &self.debug_selector {
                    window
                        .next_frame
                        .record_debug_bounds(debug_selector.clone(), bounds);
                }

                // Where this element's focus handle is (Astryx patch R30).
                if let Some(focus_handle) = &self.tracked_focus_handle {
                    window
                        .next_frame
                        .focus_bounds
                        .push((focus_handle.id, bounds));
                }

                self.paint_hover_group_handler(window, cx);

                if style.visibility == Visibility::Hidden {
                    // A hidden image or SVG records nothing (Astryx patch R26).
                    #[cfg(any(test, feature = "test-support"))]
                    window.name_next_painted_element(None);
                    return ((), element_state);
                }

                let mut tab_group = None;
                if self.tab_group {
                    tab_group = self.tab_index;
                }

                let layer_effects =
                    style.layer_effects(bounds, window.rem_size(), self.retain_layer.is_some());
                let transform = if style.rotates() {
                    None
                } else {
                    style.element_transform(bounds, window.rem_size())
                };
                #[cfg(any(test, feature = "test-support"))]
                let own_backdrop_blur = style.backdrop_blur;
                // Astryx patches R2 and R35: an element with a layer of its own (a mask, an
                // opacity, a filter) filters what is behind the layer, masked and faded as
                // the layer is.
                let mut style = style;
                if let (Some(filter), Some(effects)) =
                    (style.backdrop_filter(), layer_effects.as_ref())
                {
                    let corner_radii = style
                        .corner_radii
                        .to_pixels(window.rem_size())
                        .clamp_radii_for_quad_size(bounds.size);
                    let mask = match &effects.mask {
                        Some(crate::LayerMask::Linear(mask)) => Some(mask),
                        _ => None,
                    };
                    window.with_element_transform(transform, |window| {
                        window.with_element_opacity(style.opacity, |window| {
                            window.paint_backdrop_filter_masked(
                                bounds,
                                corner_radii,
                                filter,
                                mask,
                                effects.opacity,
                            )
                        })
                    });
                    style.backdrop_blur = None;
                    style.backdrop_brightness = None;
                    style.backdrop_contrast = None;
                    style.backdrop_saturate = None;
                }
                let retain_layer = self.retain_layer.clone();
                window.with_optional_offscreen_layer(
                    retain_layer,
                    bounds,
                    layer_effects.as_ref(),
                    |window| {
                        window.with_element_transform(transform, |window| {
                            window.with_element_opacity(style.opacity, |window| {
                                // Patch R25: the element's forced colors and direction.
                                window.with_element_paint(&style, |window| {
                                    style.paint(
                                        bounds,
                                        window,
                                        cx,
                                        |window: &mut Window, cx: &mut App| {
                                            window.with_text_style(
                                                style.text_style().cloned(),
                                                |window| {
                                                    window.with_content_mask(
                                    style.overflow_mask(bounds, window.rem_size()),
                                    |window| {
                                        window.with_tab_scope(tab_group, self.tab_trap, |window| {
                                            // Register the container's own focus handle *inside* its
                                            // tab group, so that focusing the container and then
                                            // calling `focus_next` descends into this group's first
                                            // item. Inserting it before `with_tab_group` would give the
                                            // container a shallower tab path than its children; with
                                            // sibling groups every container would then sort ahead of
                                            // every item, and `focus_next` from a container would jump
                                            // to the first item in the whole window instead of its own.
                                            if let Some(focus_handle) = &self.tracked_focus_handle
                                                && window.inert_depth == 0
                                            {
                                                window.next_frame.tab_stops.insert(focus_handle);
                                            }
                                            if let Some(hitbox) = hitbox {
                                                #[cfg(debug_assertions)]
                                                self.paint_debug_info(
                                                    global_id, hitbox, &style, window, cx,
                                                );

                                                if let Some(drag) = cx.active_drag.as_ref() {
                                                    if let Some(mouse_cursor) = drag.cursor_style {
                                                        window
                                                            .set_window_cursor_style(mouse_cursor);
                                                    }
                                                } else {
                                                    if let Some(mouse_cursor) = style.mouse_cursor {
                                                        window
                                                            .set_cursor_style(mouse_cursor, hitbox);
                                                    }
                                                }

                                                if let Some(group) = self.group.clone() {
                                                    GroupHitboxes::push(group, hitbox.id, cx);
                                                }

                                                if let Some(area) = self.window_control {
                                                    window.insert_window_control_hitbox(
                                                        area,
                                                        hitbox.clone(),
                                                    );
                                                }

                                                self.paint_mouse_listeners(
                                                    hitbox,
                                                    element_state.as_mut(),
                                                    window,
                                                    cx,
                                                );
                                                self.paint_scroll_listener(
                                                    hitbox, &style, window, cx,
                                                );
                                            }

                                            self.paint_keyboard_listeners(window, cx);

                                            if window.a11y.is_active() {
                                                if let Some(global_id) = global_id {
                                                    if !self.a11y_action_listeners.is_empty() {
                                                        let node_id = global_id.accesskit_node_id();
                                                        for (action, listener) in
                                                            self.a11y_action_listeners.drain(..)
                                                        {
                                                            window.on_a11y_action(
                                                                node_id, action, listener,
                                                            );
                                                        }
                                                    }
                                                }
                                            }

                                            // Astryx patch R26: what headless tools read.
                                            #[cfg(any(test, feature = "test-support"))]
                                            let recording = window.records_painted_elements();
                                            #[cfg(any(test, feature = "test-support"))]
                                            if recording {
                                                let mut element =
                                                    window.painted_element("div", bounds);
                                                window.painted_style(&mut element, &style);
                                                element.backdrop_blur = own_backdrop_blur;
                                                element.role = self
                                                    .override_role
                                                    .filter(|role| {
                                                        *role != accesskit::Role::GenericContainer
                                                    })
                                                    .map(|role| format!("{role:?}").into());
                                                element.label = self.aria.label.clone();
                                                #[cfg(debug_assertions)]
                                                {
                                                    element.selector = self
                                                        .debug_selector
                                                        .clone()
                                                        .map(Into::into);
                                                }
                                                element.hovered = self.hovered.unwrap_or(false);
                                                element.active = element_state
                                                    .as_ref()
                                                    .and_then(|state| state.clicked_state.as_ref())
                                                    .is_some_and(|clicked| {
                                                        clicked.borrow().element
                                                    });
                                                element.focused = self
                                                    .tracked_focus_handle
                                                    .as_ref()
                                                    .is_some_and(|handle| {
                                                        handle.is_focused(window)
                                                    });
                                                window.record_painted_element(element, true);
                                            }
                                            // Patch R41: the breaks a paragraph, a row or
                                            // a cell sets around its text.
                                            let text_role =
                                                window.enter_text_role(self.override_role);
                                            let user_select = window.enter_user_select(
                                                self.user_select,
                                                self.override_role,
                                                bounds,
                                            );
                                            f(&style, window, cx);
                                            window.leave_user_select(user_select);
                                            window.leave_text_role(text_role);
                                            #[cfg(any(test, feature = "test-support"))]
                                            if recording {
                                                window.leave_painted_element();
                                            }
                                            self.paint_scrollbars(
                                                bounds, hitbox, &style, window, cx,
                                            );

                                            if let Some(_hitbox) = hitbox {
                                                #[cfg(any(
                                                    feature = "inspector",
                                                    debug_assertions
                                                ))]
                                                window.insert_inspector_hitbox(
                                                    _hitbox.id,
                                                    _inspector_id,
                                                    cx,
                                                );

                                                if let Some(group) = self.group.as_ref() {
                                                    GroupHitboxes::pop(group, cx);
                                                }
                                            }
                                        })
                                    },
                                );
                                                },
                                            );
                                        },
                                    );
                                });
                            });
                        });
                    },
                );

                ((), element_state)
            },
        );
        if let Some(span) = own_text_span {
            window.close_text_span(span);
        }
    }

    #[cfg(debug_assertions)]
    fn paint_debug_info(
        &self,
        global_id: Option<&GlobalElementId>,
        hitbox: &Hitbox,
        style: &Style,
        window: &mut Window,
        cx: &mut App,
    ) {
        use crate::{BorderStyle, TextAlign};

        if let Some(global_id) = global_id
            && (style.debug || style.debug_below || cx.has_global::<crate::DebugBelow>())
            && hitbox.is_hovered(window)
        {
            const FONT_SIZE: crate::Pixels = crate::Pixels(10.);
            let element_id = format!("{global_id:?}");
            let str_len = element_id.len();

            let render_debug_text = |window: &mut Window| {
                if let Some(text) = window
                    .text_system()
                    .shape_text(
                        element_id.into(),
                        FONT_SIZE,
                        &[window.text_style().to_run(str_len)],
                        None,
                        None,
                    )
                    .ok()
                    .and_then(|mut text| text.pop())
                {
                    text.paint(hitbox.origin, FONT_SIZE, TextAlign::Left, None, window, cx)
                        .ok();

                    let text_bounds = crate::Bounds {
                        origin: hitbox.origin,
                        size: text.size(FONT_SIZE),
                    };
                    if let Some(source_location) = self.source_location
                        && text_bounds.contains(&window.mouse_position())
                        && window.modifiers().secondary(cx)
                    {
                        let secondary_held = window.modifiers().secondary(cx);
                        window.on_key_event({
                            move |e: &crate::ModifiersChangedEvent, _phase, window, cx| {
                                if e.modifiers.secondary(cx) != secondary_held
                                    && text_bounds.contains(&window.mouse_position())
                                {
                                    window.refresh();
                                }
                            }
                        });

                        let was_hovered = hitbox.is_hovered(window);
                        let current_view = window.current_view();
                        window.on_mouse_event({
                            let hitbox = hitbox.clone();
                            move |_: &MouseMoveEvent, phase, window, cx| {
                                if phase == DispatchPhase::Capture {
                                    let hovered = hitbox.is_hovered(window);
                                    if hovered != was_hovered {
                                        cx.notify(current_view)
                                    }
                                }
                            }
                        });

                        window.on_mouse_event({
                            let hitbox = hitbox.clone();
                            move |e: &crate::MouseDownEvent, phase, window, cx| {
                                if text_bounds.contains(&e.position)
                                    && phase.capture()
                                    && hitbox.is_hovered(window)
                                {
                                    cx.stop_propagation();
                                    let Ok(dir) = std::env::current_dir() else {
                                        return;
                                    };

                                    eprintln!(
                                        "This element was created at:\n{}:{}:{}",
                                        dir.join(source_location.file()).to_string_lossy(),
                                        source_location.line(),
                                        source_location.column()
                                    );
                                }
                            }
                        });
                        window.paint_quad(crate::outline(
                            crate::Bounds {
                                origin: hitbox.origin
                                    + crate::point(crate::px(0.), FONT_SIZE - px(2.)),
                                size: crate::Size {
                                    width: text_bounds.size.width,
                                    height: crate::px(1.),
                                },
                            },
                            crate::red(),
                            BorderStyle::default(),
                        ))
                    }
                }
            };

            window.with_text_style(
                Some(crate::TextStyleRefinement {
                    color: Some(crate::red()),
                    line_height: Some(FONT_SIZE.into()),
                    background_color: Some(crate::white()),
                    ..Default::default()
                }),
                render_debug_text,
            )
        }
    }

    fn paint_mouse_listeners(
        &mut self,
        hitbox: &Hitbox,
        element_state: Option<&mut InteractiveElementState>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let is_focused = self
            .tracked_focus_handle
            .as_ref()
            .map(|handle| handle.is_focused(window))
            .unwrap_or(false);

        // If this element can be focused, register a mouse down listener
        // that will automatically transfer focus when hitting the element.
        // This behavior can be suppressed by using `cx.prevent_default()`.
        if let Some(focus_handle) = self.tracked_focus_handle.clone() {
            let hitbox = hitbox.clone();
            window.on_mouse_event(move |_: &MouseDownEvent, phase, window, cx| {
                if phase == DispatchPhase::Bubble
                    && hitbox.is_hovered(window)
                    && !window.default_prevented()
                {
                    window.focus(&focus_handle, cx);
                    // If there is a parent that is also focusable, prevent it
                    // from transferring focus because we already did so.
                    window.prevent_default();
                }
            });
        }

        for listener in self.mouse_down_listeners.drain(..) {
            let hitbox = hitbox.clone();
            window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                listener(event, phase, &hitbox, window, cx);
            })
        }

        for listener in self.mouse_up_listeners.drain(..) {
            let hitbox = hitbox.clone();
            window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                listener(event, phase, &hitbox, window, cx);
            })
        }

        for listener in self.mouse_pressure_listeners.drain(..) {
            let hitbox = hitbox.clone();
            window.on_mouse_event(move |event: &MousePressureEvent, phase, window, cx| {
                listener(event, phase, &hitbox, window, cx);
            })
        }

        for listener in self.mouse_move_listeners.drain(..) {
            let hitbox = hitbox.clone();
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                listener(event, phase, &hitbox, window, cx);
            })
        }

        for listener in self.mouse_exit_listeners.drain(..) {
            let hitbox = hitbox.clone();
            window.on_mouse_event(move |event: &MouseExitEvent, phase, window, cx| {
                listener(event, phase, &hitbox, window, cx);
            })
        }

        for listener in self.file_drop_exit_listeners.drain(..) {
            let hitbox = hitbox.clone();
            window.on_mouse_event(move |event: &FileDropEvent, phase, window, cx| {
                listener(event, phase, &hitbox, window, cx);
            })
        }

        for listener in self.scroll_listeners.drain(..) {
            let hitbox = hitbox.clone();
            window.on_mouse_event(move |event: &ScrollEvent, phase, window, cx| {
                listener(event, phase, &hitbox, window, cx);
            })
        }

        for listener in self.pinch_listeners.drain(..) {
            let hitbox = hitbox.clone();
            window.on_mouse_event(move |event: &PinchEvent, phase, window, cx| {
                listener(event, phase, &hitbox, window, cx);
            })
        }

        for listener in self.back_gesture_listeners.drain(..) {
            let hitbox = hitbox.clone();
            window.on_mouse_event(move |event: &BackGestureEvent, phase, window, cx| {
                listener(event, phase, &hitbox, window, cx);
            })
        }

        if self.hover_style.is_some()
            || self.base_style.mouse_cursor.is_some()
            || cx.active_drag.is_some() && !self.drag_over_styles.is_empty()
        {
            let hitbox = hitbox.clone();
            let hover_state = self.hover_style.as_ref().and_then(|_| {
                element_state
                    .as_ref()
                    .and_then(|state| state.hover_state.as_ref())
                    .cloned()
            });
            let current_view = window.current_view();

            window.on_mouse_event(move |_: &MouseMoveEvent, phase, window, cx| {
                let hovered = hitbox.is_hovered(window);
                let was_hovered = hover_state
                    .as_ref()
                    .is_some_and(|state| state.borrow().element);
                if phase == DispatchPhase::Capture && hovered != was_hovered {
                    if let Some(hover_state) = &hover_state {
                        hover_state.borrow_mut().element = hovered;
                        cx.notify(current_view);
                    }
                }
            });
        }

        if let Some(group_hover) = self.group_hover_style.as_ref() {
            if let Some(group_hitbox_id) = GroupHitboxes::get(&group_hover.group, cx) {
                let hover_state = element_state
                    .as_ref()
                    .and_then(|element| element.hover_state.as_ref())
                    .cloned();
                let current_view = window.current_view();

                window.on_mouse_event(move |_: &MouseMoveEvent, phase, window, cx| {
                    let group_hovered = group_hitbox_id.is_hovered(window);
                    let was_group_hovered = hover_state
                        .as_ref()
                        .is_some_and(|state| state.borrow().group);
                    if phase == DispatchPhase::Capture && group_hovered != was_group_hovered {
                        if let Some(hover_state) = &hover_state {
                            hover_state.borrow_mut().group = group_hovered;
                            cx.notify(current_view);
                        }
                    }
                });
            }
        }

        let drag_cursor_style = self.base_style.as_ref().mouse_cursor;

        let mut drag_listener = mem::take(&mut self.drag_listener);
        let drop_listeners = mem::take(&mut self.drop_listeners);
        let click_listeners = mem::take(&mut self.click_listeners);
        let aux_click_listeners = mem::take(&mut self.aux_click_listeners);
        let can_drop_predicate = mem::take(&mut self.can_drop_predicate);

        // Astryx patch R32: an element that tracks a focus handle and takes clicks can be
        // clicked from code (`Window::click`), as `HTMLElement.click()` does.
        if let Some(focus_handle) = &self.tracked_focus_handle
            && !click_listeners.is_empty()
        {
            window.next_frame.programmatic_clicks.push((
                focus_handle.id,
                hitbox.bounds,
                click_listeners.clone().into(),
            ));
        }

        if !drop_listeners.is_empty() {
            let hitbox = hitbox.clone();
            window.on_mouse_event({
                move |_: &MouseUpEvent, phase, window, cx| {
                    if let Some(drag) = &cx.active_drag
                        && phase == DispatchPhase::Bubble
                        && hitbox.is_hovered(window)
                    {
                        let drag_state_type = drag.value.as_ref().type_id();
                        for (drop_state_type, listener) in &drop_listeners {
                            if *drop_state_type == drag_state_type {
                                let drag = cx
                                    .active_drag
                                    .take()
                                    .expect("checked for type drag state type above");

                                let mut can_drop = true;
                                if let Some(predicate) = &can_drop_predicate {
                                    can_drop = predicate(drag.value.as_ref(), window, cx);
                                }

                                if can_drop {
                                    listener(drag.value.as_ref(), window, cx);
                                    window.refresh();
                                    cx.stop_propagation();
                                }
                            }
                        }
                    }
                }
            });
        }

        if let Some(element_state) = element_state {
            if !click_listeners.is_empty()
                || !aux_click_listeners.is_empty()
                || drag_listener.is_some()
            {
                let pending_mouse_down = element_state
                    .pending_mouse_down
                    .get_or_insert_with(Default::default)
                    .clone();

                let pending_keyboard_down = element_state
                    .pending_keyboard_down
                    .get_or_insert_with(Default::default)
                    .clone();

                let clicked_state = element_state
                    .clicked_state
                    .get_or_insert_with(Default::default)
                    .clone();

                window.on_mouse_event({
                    let pending_mouse_down = pending_mouse_down.clone();
                    let hitbox = hitbox.clone();
                    let has_aux_click_listeners = !aux_click_listeners.is_empty();
                    move |event: &MouseDownEvent, phase, window, _cx| {
                        if phase == DispatchPhase::Bubble
                            && (event.button == MouseButton::Left || has_aux_click_listeners)
                            && hitbox.is_hovered(window)
                        {
                            *pending_mouse_down.borrow_mut() = Some(event.clone());
                            window.refresh();
                        }
                    }
                });

                window.on_mouse_event({
                    let pending_mouse_down = pending_mouse_down.clone();
                    let hitbox = hitbox.clone();
                    move |event: &MouseMoveEvent, phase, window, cx| {
                        if phase == DispatchPhase::Capture {
                            return;
                        }

                        let mut pending_mouse_down = pending_mouse_down.borrow_mut();
                        if let Some(mouse_down) = pending_mouse_down.clone()
                            && !cx.has_active_drag()
                            && (event.position - mouse_down.position).magnitude() > DRAG_THRESHOLD
                            && let Some(listener) = drag_listener.take()
                            && mouse_down.button == MouseButton::Left
                        {
                            *clicked_state.borrow_mut() = ElementClickedState::default();
                            let cursor_offset = event.position - hitbox.origin;
                            let drag = (listener.render)(
                                listener.value.as_ref(),
                                cursor_offset,
                                window,
                                cx,
                            );
                            let external_payload_source =
                                listener.external_payload.map(|external_payload| {
                                    let value = listener.value.clone();
                                    Box::new(move |window: &mut Window, cx: &mut App| {
                                        external_payload(value.as_ref(), window, cx)
                                    })
                                        as ExternalDragPayloadSource
                                });
                            cx.active_drag = Some(AnyDrag {
                                view: drag,
                                value: listener.value,
                                cursor_offset,
                                cursor_style: drag_cursor_style,
                                external_payload_source,
                            });
                            pending_mouse_down.take();
                            window.refresh();
                            cx.stop_propagation();
                        }
                    }
                });

                if is_focused {
                    // Record the focus generation at which an enter/space key
                    // down event happened on this element. The next key up
                    // event will be mapped to a click event if both of the
                    // following are true:
                    // - no other key events happen in between
                    // - the focus generation is the same (implying focus did not move)
                    //
                    // This design avoids an ABA problem that happens if you
                    // store the focus handle that registered the keypress.
                    window.on_key_event({
                        let pending_keyboard_down = pending_keyboard_down.clone();
                        move |event: &KeyDownEvent, phase, window, _cx| {
                            if phase.bubble() && !window.default_prevented() {
                                let stroke = &event.keystroke;
                                let is_activation_key = (stroke.key.eq("enter")
                                    || stroke.key.eq("space"))
                                    && !stroke.modifiers.modified();
                                *pending_keyboard_down.borrow_mut() =
                                    is_activation_key.then_some(window.focus_generation);
                            }
                        }
                    });

                    // Press enter, space to trigger click, when the element is focused.
                    window.on_key_event({
                        let click_listeners = click_listeners.clone();
                        let hitbox = hitbox.clone();
                        move |event: &KeyUpEvent, phase, window, cx| {
                            if phase.bubble() && !window.default_prevented() {
                                let stroke = &event.keystroke;
                                let keyboard_button = if stroke.key.eq("enter") {
                                    Some(KeyboardButton::Enter)
                                } else if stroke.key.eq("space") {
                                    Some(KeyboardButton::Space)
                                } else {
                                    None
                                };

                                if let Some(button) = keyboard_button
                                    && !stroke.modifiers.modified()
                                {
                                    let pending =
                                        std::mem::take(&mut *pending_keyboard_down.borrow_mut());
                                    if pending != Some(window.focus_generation) {
                                        return;
                                    }

                                    let click_event = ClickEvent::Keyboard(KeyboardClickEvent {
                                        button,
                                        bounds: hitbox.bounds,
                                    });

                                    for listener in &click_listeners {
                                        listener(&click_event, window, cx);
                                    }
                                } else {
                                    // Releasing any other key mid-press means
                                    // this isn't a clean activation, so cancel
                                    // the pending keydown.
                                    *pending_keyboard_down.borrow_mut() = None;
                                }
                            }
                        }
                    });
                }

                window.on_mouse_event({
                    let mut captured_mouse_down = None;
                    let hitbox = hitbox.clone();
                    move |event: &MouseUpEvent, phase, window, cx| match phase {
                        // Clear the pending mouse down during the capture phase,
                        // so that it happens even if another event handler stops
                        // propagation.
                        DispatchPhase::Capture => {
                            let mut pending_mouse_down = pending_mouse_down.borrow_mut();
                            if pending_mouse_down.is_some() && hitbox.is_hovered(window) {
                                captured_mouse_down = pending_mouse_down.take();
                                window.refresh();
                            } else if pending_mouse_down.is_some() {
                                // Clear the pending mouse down event (without firing click handlers)
                                // if the hitbox is not being hovered.
                                // This avoids dragging elements that changed their position
                                // immediately after being clicked.
                                // See https://github.com/zed-industries/zed/issues/24600 for more details
                                pending_mouse_down.take();
                                window.refresh();
                            }
                        }
                        // Fire click handlers during the bubble phase.
                        DispatchPhase::Bubble => {
                            if let Some(mouse_down) = captured_mouse_down.take() {
                                let btn = mouse_down.button;

                                let mouse_click = ClickEvent::Mouse(MouseClickEvent {
                                    down: mouse_down,
                                    up: event.clone(),
                                });

                                match btn {
                                    MouseButton::Left => {
                                        for listener in &click_listeners {
                                            listener(&mouse_click, window, cx);
                                        }
                                    }
                                    _ => {
                                        for listener in &aux_click_listeners {
                                            listener(&mouse_click, window, cx);
                                        }
                                    }
                                }
                            }
                        }
                    }
                });
            }

            if let Some(hover_listener) = self.hover_listener.take() {
                let was_hovered = element_state
                    .hover_listener_state
                    .get_or_insert_with(Default::default)
                    .clone();
                let has_mouse_down = element_state
                    .pending_mouse_down
                    .get_or_insert_with(Default::default)
                    .clone();
                let hover_listener = Rc::new(hover_listener);
                let hover_listener_state = was_hovered.clone();
                let update_hover = move |is_hovered: bool, window: &mut Window, cx: &mut App| {
                    let mut was_hovered = hover_listener_state.borrow_mut();
                    if is_hovered != *was_hovered {
                        *was_hovered = is_hovered;
                        drop(was_hovered);
                        hover_listener(&is_hovered, window, cx);
                    }
                };
                let hover_listener_mode = self.hover_listener_mode;

                if has_mouse_down.borrow().is_none() {
                    let is_hovered =
                        !cx.has_active_drag() && hover_listener_mode.is_hovered(hitbox, window);
                    if is_hovered != *was_hovered.borrow() {
                        let update_hover = update_hover.clone();
                        window.defer(cx, move |window, cx| {
                            update_hover(is_hovered, window, cx);
                        });
                    }
                }

                window.on_mouse_event({
                    let update_hover = update_hover.clone();
                    let hitbox = hitbox.clone();
                    move |_: &MouseMoveEvent, phase, window, cx| {
                        if phase == DispatchPhase::Bubble {
                            let is_hovered = has_mouse_down.borrow().is_none()
                                && !cx.has_active_drag()
                                && hover_listener_mode.is_hovered(&hitbox, window);
                            update_hover(is_hovered, window, cx);
                        }
                    }
                });

                // The pointer can leave the window without a final MouseMove, so also
                // clear hover on MouseExited.
                window.on_mouse_event(move |_: &MouseExitEvent, phase, window, cx| {
                    if phase == DispatchPhase::Bubble {
                        update_hover(false, window, cx);
                    }
                });
            }

            if let Some(tooltip_builder) = self.tooltip_builder.take() {
                let active_tooltip = element_state
                    .active_tooltip
                    .get_or_insert_with(Default::default)
                    .clone();
                let pending_mouse_down = element_state
                    .pending_mouse_down
                    .get_or_insert_with(Default::default)
                    .clone();
                let long_press_tooltip_active = element_state
                    .long_press_tooltip_active
                    .get_or_insert_with(Default::default)
                    .clone();

                let tooltip_is_hoverable = tooltip_builder.hoverable;
                let build_tooltip = Rc::new(move |window: &mut Window, cx: &mut App| {
                    Some(((tooltip_builder.build)(window, cx), tooltip_is_hoverable))
                });
                // Use bounds instead of testing hitbox since this is called during prepaint. They
                // are updated every prepaint, so the check follows the element when it moves.
                let check_is_hovered_during_prepaint = Rc::new({
                    let pending_mouse_down = pending_mouse_down.clone();
                    let source_bounds = element_state.tooltip_source_bounds.clone();
                    move |window: &Window| {
                        !(window.last_input_was_keyboard() && window.keyboard_hides_hover.get())
                            && pending_mouse_down.borrow().is_none()
                            && source_bounds.as_ref().is_some_and(|bounds| {
                                bounds.get().contains(&window.mouse_position())
                            })
                    }
                });
                let check_is_hovered = Rc::new({
                    let hitbox = hitbox.clone();
                    move |window: &Window| {
                        pending_mouse_down.borrow().is_none() && hitbox.is_hovered(window)
                    }
                });
                register_tooltip_mouse_handlers(
                    &active_tooltip,
                    self.tooltip_id,
                    build_tooltip,
                    check_is_hovered,
                    check_is_hovered_during_prepaint,
                    long_press_tooltip_active,
                    self.tooltip_show_delay,
                    window,
                );
            }

            // We unconditionally bind both the mouse up and mouse down active state handlers
            // Because we might not get a chance to render a frame before the mouse up event arrives.
            let active_state = element_state
                .clicked_state
                .get_or_insert_with(Default::default)
                .clone();

            {
                let active_state = active_state.clone();
                window.on_mouse_event(move |_: &MouseUpEvent, phase, window, _cx| {
                    if phase == DispatchPhase::Capture && active_state.borrow().is_clicked() {
                        *active_state.borrow_mut() = ElementClickedState::default();
                        window.refresh();
                    }
                });
            }

            {
                let active_group_hitbox = self
                    .group_active_style
                    .as_ref()
                    .and_then(|group_active| GroupHitboxes::get(&group_active.group, cx));
                let hitbox = hitbox.clone();
                window.on_mouse_event(move |_: &MouseDownEvent, phase, window, _cx| {
                    if phase == DispatchPhase::Bubble && !window.default_prevented() {
                        let group_hovered = active_group_hitbox
                            .is_some_and(|group_hitbox_id| group_hitbox_id.is_hovered(window));
                        let element_hovered = hitbox.is_hovered(window);
                        if group_hovered || element_hovered {
                            *active_state.borrow_mut() = ElementClickedState {
                                group: group_hovered,
                                element: element_hovered,
                            };
                            window.refresh();
                        }
                    }
                });
            }
        }
    }

    fn paint_keyboard_listeners(&mut self, window: &mut Window, _cx: &mut App) {
        let key_down_listeners = mem::take(&mut self.key_down_listeners);
        let key_up_listeners = mem::take(&mut self.key_up_listeners);
        let modifiers_changed_listeners = mem::take(&mut self.modifiers_changed_listeners);
        let action_listeners = mem::take(&mut self.action_listeners);
        if let Some(context) = self.key_context.clone() {
            window.set_key_context(context);
        }

        for listener in key_down_listeners {
            window.on_key_event(move |event: &KeyDownEvent, phase, window, cx| {
                listener(event, phase, window, cx);
            })
        }

        for listener in key_up_listeners {
            window.on_key_event(move |event: &KeyUpEvent, phase, window, cx| {
                listener(event, phase, window, cx);
            })
        }

        for listener in modifiers_changed_listeners {
            window.on_modifiers_changed(move |event: &ModifiersChangedEvent, window, cx| {
                listener(event, window, cx);
            })
        }

        for (action_type, listener) in action_listeners {
            window.on_action(action_type, listener)
        }
    }

    fn paint_hover_group_handler(&self, window: &mut Window, cx: &mut App) {
        let group_hitbox = self
            .group_hover_style
            .as_ref()
            .and_then(|group_hover| GroupHitboxes::get(&group_hover.group, cx));

        if let Some(group_hitbox) = group_hitbox {
            let was_hovered = group_hitbox.is_hovered(window);
            let current_view = window.current_view();
            window.on_mouse_event(move |_: &MouseMoveEvent, phase, window, cx| {
                let hovered = group_hitbox.is_hovered(window);
                if phase == DispatchPhase::Capture && hovered != was_hovered {
                    cx.notify(current_view);
                }
            });
        }
    }

    /// Astryx patch R17: the hitboxes of this frame's visible scrollbars, above the
    /// children so a press on a bar never reaches them.
    fn insert_scrollbar_hitboxes(
        &mut self,
        bounds: Bounds<Pixels>,
        style: &Style,
        offset: Point<Pixels>,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.scrollbar_hitboxes.clear();
        let (Some(state), Some(max)) = (self.scrollbar.as_ref(), self.scroll_max.as_ref()) else {
            return;
        };
        let auto_hide = super::scrollbars::auto_hide(cx);
        let now = cx.background_executor().now();
        let (alpha, _) = state.borrow().alpha(now, auto_hide);
        if alpha <= 0. {
            return;
        }
        let rtl = window.text_direction() == crate::TextDirection::Rtl;
        for bar in super::scrollbars::bars(
            bounds,
            max.get(),
            offset,
            style.overflow,
            style.scrollbar_size,
            rtl,
        ) {
            let hitbox = window.insert_hitbox(bar.track, HitboxBehavior::BlockMouseExceptScroll);
            self.scrollbar_hitboxes.push((bar.axis, hitbox));
        }
    }

    /// Astryx patch R17: paints the scrollbars over the children and makes them work.
    fn paint_scrollbars(
        &self,
        bounds: Bounds<Pixels>,
        hitbox: Option<&Hitbox>,
        style: &Style,
        window: &mut Window,
        cx: &mut App,
    ) {
        use super::scrollbars::{PAGE_FRACTION, bars, colors, painted_thumb};
        use crate::Axis;

        let (Some(state), Some(max), Some(offset)) = (
            self.scrollbar.clone(),
            self.scroll_max.clone(),
            self.scroll_offset.clone(),
        ) else {
            return;
        };
        if style.scrollbar_size == crate::ScrollbarSize::None {
            return;
        }
        let auto_hide = super::scrollbars::auto_hide(cx);
        let now = cx.background_executor().now();
        let (alpha, animating) = state.borrow().alpha(now, auto_hide);
        if animating {
            window.request_animation_frame();
        }
        let current_view = window.current_view();
        let overflow = style.overflow;
        let bar_size = style.scrollbar_size;
        // Patch R25: a right-to-left scroller's vertical bar runs along its left edge.
        let rtl = window.text_direction() == crate::TextDirection::Rtl;
        let bars_now = bars(bounds, max.get(), *offset.borrow(), overflow, bar_size, rtl);
        if bars_now.is_empty() {
            return;
        }

        // Pointer movement over the element shows auto-hiding bars.
        if auto_hide && let Some(hitbox) = hitbox {
            let (state, hitbox) = (state.clone(), hitbox.clone());
            window.on_mouse_event(move |_: &MouseMoveEvent, phase, window, cx| {
                if phase == DispatchPhase::Capture && hitbox.is_hovered(window) {
                    let now = cx.background_executor().now();
                    let hidden = state.borrow().alpha(now, true).0 <= 0.;
                    state.borrow_mut().last_activity = Some(now);
                    if hidden {
                        cx.notify(current_view);
                    }
                }
            });
        }

        if alpha > 0. {
            let (hovered, dragged) = {
                let state = state.borrow();
                (state.hovered, state.drag.map(|(axis, _)| axis))
            };
            // Patch R25: forced colors reset `scrollbar-color`, and the platform draws its
            // forced-colors bars (Chromium's Fluent scrollbars): a `ButtonText` thumb,
            // `Highlight` while hovered or dragged, on a `ButtonFace` track outlined in
            // `ButtonText`.
            let forced = window.forced_colors().copied().filter(|_| {
                style.scrollbar_color.is_none()
                    || window
                        .forced_color_scope()
                        .is_some_and(|scope| scope.forces())
            });
            for bar in &bars_now {
                let active = hovered == Some(bar.axis) || dragged == Some(bar.axis);
                if let Some(palette) = forced {
                    use crate::SystemColor;
                    let outline = palette.get(SystemColor::ButtonText).opacity(alpha);
                    window.paint_quad_unforced(crate::quad(
                        bar.track,
                        crate::Corners::default(),
                        palette.get(SystemColor::ButtonFace).opacity(alpha),
                        crate::Edges::all(px(1.)),
                        outline,
                        crate::BorderStyle::Solid,
                    ));
                    let thumb = painted_thumb(bar);
                    let radius = thumb.size.width.min(thumb.size.height) / 2.;
                    let thumb_color = if active {
                        palette.get(SystemColor::Highlight)
                    } else {
                        palette.get(SystemColor::ButtonText)
                    };
                    window.paint_quad_unforced(
                        crate::fill(thumb, thumb_color.opacity(alpha)).corner_radii(radius),
                    );
                    continue;
                }
                let color = colors(style.scrollbar_color, active);
                if color.track.a > 0. {
                    window.paint_quad(crate::fill(bar.track, color.track.opacity(alpha)));
                }
                let thumb = painted_thumb(bar);
                let radius = thumb.size.width.min(thumb.size.height) / 2.;
                window.paint_quad(
                    crate::fill(thumb, color.thumb.opacity(alpha)).corner_radii(radius),
                );
            }
        }

        let geometry = {
            let (max, offset) = (max.clone(), offset.clone());
            move |axis: Axis| {
                bars(bounds, max.get(), *offset.borrow(), overflow, bar_size, rtl)
                    .into_iter()
                    .find(|bar| bar.axis == axis)
            }
        };
        let along = |axis: Axis, position: Point<Pixels>| match axis {
            Axis::Vertical => position.y,
            Axis::Horizontal => position.x,
        };

        for (axis, bar_hitbox) in self.scrollbar_hitboxes.iter().cloned() {
            // Hover marks the bar.
            {
                let (state, bar_hitbox) = (state.clone(), bar_hitbox.clone());
                window.on_mouse_event(move |_: &MouseMoveEvent, phase, window, cx| {
                    if phase != DispatchPhase::Bubble {
                        return;
                    }
                    let over = bar_hitbox.is_hovered(window);
                    let mut state = state.borrow_mut();
                    let was = state.hovered == Some(axis);
                    if over != was {
                        state.hovered = if over { Some(axis) } else { None };
                        if !over {
                            state.last_activity = Some(cx.background_executor().now());
                        }
                        cx.notify(current_view);
                    }
                });
            }
            // A press takes the thumb, or pages toward the press.
            let (state, offset, max, geometry, motion) = (
                state.clone(),
                offset.clone(),
                max.clone(),
                geometry.clone(),
                self.scroll_motion.clone(),
            );
            window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                if phase != DispatchPhase::Bubble
                    || event.button != MouseButton::Left
                    || !bar_hitbox.is_hovered(window)
                {
                    return;
                }
                let Some(bar) = geometry(axis) else {
                    return;
                };
                cx.stop_propagation();
                let at = along(axis, event.position);
                let thumb_start = bar.thumb_start();
                let thumb_len = along(axis, bar.thumb.size.into());
                if at >= thumb_start && at <= thumb_start + thumb_len {
                    state.borrow_mut().drag = Some((axis, at - thumb_start));
                    // Astryx patch R43: the user takes over from a smooth scroll.
                    if let Some(motion) = motion.as_ref() {
                        motion.borrow_mut().cancel();
                    }
                } else {
                    let viewport = along(axis, bounds.size.into());
                    let page = viewport * PAGE_FRACTION;
                    let mut offset = offset.borrow_mut();
                    let before = *offset;
                    let max = max.get();
                    match axis {
                        Axis::Vertical => {
                            let step = if at < thumb_start { page } else { -page };
                            offset.y = (offset.y + step).clamp(-max.y, px(0.));
                        }
                        Axis::Horizontal => {
                            let step = if at < thumb_start { page } else { -page };
                            offset.x = (offset.x + step).clamp(-max.x, px(0.));
                        }
                    }
                    // Astryx patch R42: in a snap container the page goes to its snap
                    // position (`AdjustScrollDeltaForScrollbarSnap`).
                    if let Some(motion) = motion.as_ref()
                        && motion.borrow().snaps()
                    {
                        let sign = if at < thumb_start { -1. } else { 1. };
                        let direction = match axis {
                            Axis::Vertical => point(0., sign),
                            Axis::Horizontal => point(sign, 0.),
                        };
                        let snapped = motion
                            .borrow_mut()
                            .page_snap(position_of(before), direction);
                        if let Some(target) = snapped {
                            let target = offset_of(target);
                            *offset = point(
                                target.x.clamp(-max.x, px(0.)),
                                target.y.clamp(-max.y, px(0.)),
                            );
                        }
                    }
                }
                state.borrow_mut().last_activity = Some(cx.background_executor().now());
                cx.notify(current_view);
            });
        }

        // A dragged thumb follows the pointer anywhere in the window until release.
        if state.borrow().drag.is_some() {
            let state_move = state.clone();
            let (end_offset, end_motion) = (offset.clone(), self.scroll_motion.clone());
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, _window, cx| {
                if phase != DispatchPhase::Capture {
                    return;
                }
                let Some((axis, grab)) = state_move.borrow().drag else {
                    return;
                };
                let Some(bar) = geometry(axis) else {
                    return;
                };
                let max = max.get();
                let at = along(axis, event.position) - grab;
                let mut offset = offset.borrow_mut();
                match axis {
                    Axis::Vertical => offset.y = bar.offset_for_thumb_at(at, max.y),
                    Axis::Horizontal => offset.x = bar.offset_for_thumb_at(at, max.x),
                }
                cx.stop_propagation();
                cx.notify(current_view);
            });
            window.on_mouse_event(move |event: &MouseUpEvent, phase, _window, cx| {
                if phase == DispatchPhase::Capture && event.button == MouseButton::Left {
                    let mut state = state.borrow_mut();
                    let dragged = state.drag.take();
                    state.last_activity = Some(cx.background_executor().now());
                    // Astryx patch R42: the drag's end snaps on its axis (`SnapAtScrollEnd`).
                    if let (Some((axis, _)), Some(motion)) = (dragged, end_motion.as_ref()) {
                        let current = position_of(*end_offset.borrow());
                        let jump = motion
                            .borrow_mut()
                            .end_drag(current, axis == Axis::Horizontal);
                        if let Some(position) = jump {
                            *end_offset.borrow_mut() = offset_of(position);
                        }
                    }
                    cx.notify(current_view);
                }
            });
        }
    }

    fn paint_scroll_listener(
        &self,
        hitbox: &Hitbox,
        style: &Style,
        window: &mut Window,
        _cx: &mut App,
    ) {
        if let Some(scroll_offset) = self.scroll_offset.clone() {
            let ongoing_scroll = self.ongoing_scroll.clone();
            let scroll_max = self.scroll_max.clone();
            let scrollbar = self.scrollbar.clone();
            let motion = self.scroll_motion.clone();
            let contain = style.overscroll_contain;
            let overflow = style.overflow;
            let allow_concurrent_scroll = style.allow_concurrent_scroll;
            let restrict_scroll_to_axis = style.restrict_scroll_to_axis;
            let line_height = window.line_height();
            let hitbox = hitbox.clone();
            let current_view = window.current_view();
            // Astryx patch R37: this scroller, as a gesture latches to it: its offset cell.
            let key = Rc::as_ptr(&scroll_offset) as *const () as usize;
            window.on_mouse_event(move |event: &ScrollEvent, phase, window, cx| {
                // Astryx patch R37: a gesture stays with the scroller that took its first
                // movement, whether the pointer is still over it or not, and chains no
                // further at its edge; while it lasts, no other scroller takes it.
                let latched = window.scroll_gesture.and_then(|gesture| gesture.target);
                let mine = latched == Some(key);
                // Astryx patch R55: where Ctrl+wheel is the platform's zoom, it scrolls
                // nothing.
                if event.modifiers.control && window.ctrl_wheel_zooms() {
                    return;
                }
                if phase == DispatchPhase::Bubble
                    && (mine || (latched.is_none() && hitbox.should_handle_scroll(window)))
                {
                    let mut delta = event.delta.pixel_delta(line_height);

                    if restrict_scroll_to_axis
                        && event.delta.precise()
                        && let Some(ongoing_scroll) = &ongoing_scroll
                    {
                        ongoing_scroll
                            .borrow_mut()
                            .filter(&mut delta, event.touch_phase);
                    }

                    let mut delta_x = match overflow.x {
                        Overflow::Scroll if !delta.x.is_zero() => delta.x,
                        Overflow::Scroll
                            if !restrict_scroll_to_axis && overflow.y != Overflow::Scroll =>
                        {
                            delta.y
                        }
                        _ => Pixels::ZERO,
                    };
                    let mut delta_y = match overflow.y {
                        Overflow::Scroll if !delta.y.is_zero() => delta.y,
                        Overflow::Scroll
                            if !restrict_scroll_to_axis && overflow.x != Overflow::Scroll =>
                        {
                            delta.x
                        }
                        _ => Pixels::ZERO,
                    };
                    if !allow_concurrent_scroll && !delta_x.is_zero() && !delta_y.is_zero() {
                        if delta_x.abs() > delta_y.abs() {
                            delta_y = Pixels::ZERO;
                        } else {
                            delta_x = Pixels::ZERO;
                        }
                    }
                    let max = scroll_max.as_ref().map(|max| max.get());
                    // Astryx patch R79: a wheel's notch glides, and is no precise scroll however
                    // the platform measured it.
                    let notch = event.source == ScrollSource::Wheel;
                    let precise = event.delta.precise() && !notch;

                    // Astryx patches R42 and R43: the user takes over from a smooth scroll; in
                    // a snap container a wheel's notch heads for its snap position and
                    // momentum for the one it predicts.
                    let mut constrain = None;
                    if let Some(motion) = motion.as_ref() {
                        let now = cx.background_executor().now();
                        let current = position_of(*scroll_offset.borrow());
                        let max_position = max.map_or(point(f32::MAX, f32::MAX), |max| {
                            point(f32::from(max.x), f32::from(max.y))
                        });
                        let serial = window.scroll_gesture.map(|gesture| gesture.serial);
                        let outcome = motion.borrow_mut().user_scroll(
                            now,
                            current,
                            max_position,
                            point(-f32::from(delta_x), -f32::from(delta_y)),
                            precise,
                            notch,
                            event.touch_phase,
                            serial,
                        );
                        match outcome {
                            InputOutcome::Consumed(position) => {
                                if let Some(position) = position {
                                    *scroll_offset.borrow_mut() = offset_of(position);
                                }
                                if let Some(scrollbar) = scrollbar.as_ref() {
                                    scrollbar.borrow_mut().last_activity = Some(now);
                                }
                                if let Some(gesture) = window.scroll_gesture.as_mut() {
                                    gesture.target.get_or_insert(key);
                                }
                                if precise {
                                    motion.borrow_mut().after_user_scroll(point(false, false));
                                    arm_gesture_end(
                                        motion,
                                        &scroll_offset,
                                        current_view,
                                        window,
                                        cx,
                                    );
                                }
                                cx.stop_propagation();
                                cx.notify(current_view);
                                return;
                            }
                            InputOutcome::Apply(held) => constrain = held,
                            InputOutcome::Pass => {
                                // Astryx patch R79: a notch this scroller cannot use goes on to
                                // its parent at once, its glide running or not: a latch here
                                // lets go, unless the scroller contains the scroll that way.
                                if mine && let Some(gesture) = window.scroll_gesture.as_mut() {
                                    gesture.target = None;
                                }
                                let held = max.is_some_and(|max| {
                                    (contain.y
                                        && overflow.y == Overflow::Scroll
                                        && max.y > px(0.)
                                        && !delta_y.is_zero())
                                        || (contain.x
                                            && overflow.x == Overflow::Scroll
                                            && max.x > px(0.)
                                            && !delta_x.is_zero())
                                });
                                if held {
                                    cx.stop_propagation();
                                }
                                return;
                            }
                        }
                    }

                    // Astryx patch R17: scroll chaining. The element takes what it can
                    // move; at its edge the scroll goes on to a scrolling ancestor, unless
                    // the element contains it on that axis.
                    let clamp = |value: Pixels, max: Option<Pixels>| match max {
                        Some(max) => value.clamp(-max, px(0.)),
                        None => value,
                    };
                    let old_scroll_offset = *scroll_offset.borrow();
                    let mut new_offset = point(
                        clamp(old_scroll_offset.x + delta_x, max.map(|m| m.x)),
                        clamp(old_scroll_offset.y + delta_y, max.map(|m| m.y)),
                    );
                    if let Some((x, y)) = constrain {
                        new_offset = offset_of(super::smooth_scroll::constrain_fling(
                            position_of(old_scroll_offset),
                            position_of(new_offset),
                            x,
                            y,
                        ));
                    }
                    *scroll_offset.borrow_mut() = new_offset;
                    let changed = new_offset != old_scroll_offset;
                    if let Some(motion) = motion.as_ref()
                        && precise
                        && (changed || mine)
                    {
                        motion.borrow_mut().after_user_scroll(point(
                            new_offset.x != old_scroll_offset.x,
                            new_offset.y != old_scroll_offset.y,
                        ));
                        arm_gesture_end(motion, &scroll_offset, current_view, window, cx);
                    }
                    if changed {
                        if let Some(scrollbar) = scrollbar.as_ref() {
                            scrollbar.borrow_mut().last_activity =
                                Some(cx.background_executor().now());
                        }
                        if let Some(gesture) = window.scroll_gesture.as_mut() {
                            gesture.target.get_or_insert(key);
                        }
                        cx.stop_propagation();
                        cx.notify(current_view);
                    } else if mine && !notch {
                        cx.stop_propagation();
                    } else if let Some(max) = max {
                        // Astryx patch R79: a notch a latched scroller cannot use goes on.
                        if mine && let Some(gesture) = window.scroll_gesture.as_mut() {
                            gesture.target = None;
                        }
                        let held_y = contain.y
                            && overflow.y == Overflow::Scroll
                            && max.y > px(0.)
                            && !delta_y.is_zero();
                        let held_x = contain.x
                            && overflow.x == Overflow::Scroll
                            && max.x > px(0.)
                            && !delta_x.is_zero();
                        if held_x || held_y {
                            cx.stop_propagation();
                        }
                    }
                }
            });
        }
    }

    /// Compute the visual style for this element, based on the current bounds and the element's state.
    pub fn compute_style(
        &self,
        global_id: Option<&GlobalElementId>,
        hitbox: Option<&Hitbox>,
        window: &mut Window,
        cx: &mut App,
    ) -> Style {
        window.with_optional_element_state(global_id, |element_state, window| {
            let mut element_state =
                element_state.map(|element_state| element_state.unwrap_or_default());
            let style = self.compute_style_internal(hitbox, element_state.as_mut(), window, cx);
            (style, element_state)
        })
    }

    /// Called from internal methods that have already called with_element_state.
    fn compute_style_internal(
        &self,
        hitbox: Option<&Hitbox>,
        element_state: Option<&mut InteractiveElementState>,
        window: &mut Window,
        cx: &mut App,
    ) -> Style {
        let mut style = Style::default();
        style.refine(&self.base_style);

        if let Some(focus_handle) = self.tracked_focus_handle.as_ref() {
            if let Some(in_focus_style) = self.in_focus_style.as_ref()
                && focus_handle.within_focused(window, cx)
            {
                style.refine(in_focus_style);
            }

            if let Some(focus_style) = self.focus_style.as_ref()
                && focus_handle.is_focused(window)
            {
                style.refine(focus_style);
            }

            if let Some(focus_visible_style) = self.focus_visible_style.as_ref()
                && focus_handle.is_focused(window)
                && window.last_input_was_keyboard()
            {
                style.refine(focus_visible_style);
            }
        }

        if !cx.has_active_drag() {
            if let Some(group_hover) = self.group_hover_style.as_ref() {
                let is_group_hovered =
                    if let Some(group_hitbox_id) = GroupHitboxes::get(&group_hover.group, cx) {
                        !window.last_input_was_touch() && group_hitbox_id.is_hovered(window)
                    } else if let Some(element_state) = element_state.as_ref() {
                        !window.last_input_was_touch()
                            && element_state
                                .hover_state
                                .as_ref()
                                .map(|state| state.borrow().group)
                                .unwrap_or(false)
                    } else {
                        false
                    };

                if is_group_hovered {
                    style.refine(&group_hover.style);
                }
            }

            if let Some(hover_style) = self.hover_style.as_ref() {
                let is_hovered = if let Some(hitbox) = hitbox {
                    !window.last_input_was_touch() && hitbox.is_hovered(window)
                } else if let Some(element_state) = element_state.as_ref() {
                    !window.last_input_was_touch()
                        && element_state
                            .hover_state
                            .as_ref()
                            .map(|state| state.borrow().element)
                            .unwrap_or(false)
                } else {
                    false
                };

                if is_hovered {
                    style.refine(hover_style);
                }
            }
        }

        if let Some(hitbox) = hitbox {
            if let Some(drag) = cx.active_drag.take() {
                let mut can_drop = true;
                if let Some(can_drop_predicate) = &self.can_drop_predicate {
                    can_drop = can_drop_predicate(drag.value.as_ref(), window, cx);
                }

                if can_drop {
                    for (state_type, group_drag_style) in &self.group_drag_over_styles {
                        if let Some(group_hitbox_id) =
                            GroupHitboxes::get(&group_drag_style.group, cx)
                            && *state_type == drag.value.as_ref().type_id()
                            && group_hitbox_id.is_hovered(window)
                        {
                            style.refine(&group_drag_style.style);
                        }
                    }

                    for (state_type, build_drag_over_style) in &self.drag_over_styles {
                        if *state_type == drag.value.as_ref().type_id() && hitbox.is_hovered(window)
                        {
                            style.refine(&build_drag_over_style(drag.value.as_ref(), window, cx));
                        }
                    }
                }

                style.mouse_cursor = drag.cursor_style;
                cx.active_drag = Some(drag);
            }
        }

        if let Some(element_state) = element_state {
            let clicked_state = element_state
                .clicked_state
                .get_or_insert_with(Default::default)
                .borrow();
            if clicked_state.group
                && let Some(group) = self.group_active_style.as_ref()
            {
                style.refine(&group.style)
            }

            if let Some(active_style) = self.active_style.as_ref()
                && clicked_state.element
            {
                style.refine(active_style)
            }
        }

        style
    }

    pub(crate) fn write_a11y_info(&self, node: &mut accesskit::Node) {
        if let Some(id) = &self.aria.author_id {
            node.set_author_id(id.to_string());
        }
        if let Some(label) = &self.aria.label {
            node.set_label(label.to_string());
        }
        if let Some(description) = &self.aria.description {
            node.set_description(description.to_string());
        }
        if let Some(keyshortcuts) = &self.aria.keyshortcuts {
            node.set_keyboard_shortcut(keyshortcuts.to_string());
        }
        if let Some(live) = self.aria.live {
            node.set_live(live);
        }
        if self.aria.atomic {
            node.set_live_atomic();
        }
        if let Some(selected) = self.aria.selected {
            node.set_selected(selected);
        }
        if let Some(expanded) = self.aria.expanded {
            node.set_expanded(expanded);
        }
        if let Some(toggled) = self.aria.toggled {
            node.set_toggled(toggled);
        }
        if let Some(value) = self.aria.numeric_value {
            node.set_numeric_value(value);
        }
        if let Some(value) = self.aria.min_numeric_value {
            node.set_min_numeric_value(value);
        }
        if let Some(value) = self.aria.max_numeric_value {
            node.set_max_numeric_value(value);
        }
        if let Some(step) = self.aria.numeric_value_step {
            node.set_numeric_value_step(step);
        }
        if let Some(value) = &self.aria.value {
            node.set_value(value.to_string());
        }
        if let Some(placeholder) = &self.aria.placeholder {
            node.set_placeholder(placeholder.to_string());
        }
        if let Some(orientation) = self.aria.orientation {
            node.set_orientation(orientation);
        }
        if let Some(level) = self.aria.level {
            node.set_level(level);
        }
        if let Some(position) = self.aria.position_in_set {
            node.set_position_in_set(position);
        }
        if let Some(size) = self.aria.size_of_set {
            node.set_size_of_set(size);
        }
        if let Some(index) = self.aria.row_index {
            node.set_row_index(index);
        }
        if let Some(index) = self.aria.column_index {
            node.set_column_index(index);
        }
        if let Some(count) = self.aria.row_count {
            node.set_row_count(count);
        }
        if let Some(count) = self.aria.column_count {
            node.set_column_count(count);
        }
        if let Some(direction) = self.aria.sort_direction {
            node.set_sort_direction(direction);
        }
        if self.aria.disabled {
            node.set_disabled();
        }
        if self.aria.read_only {
            node.set_read_only();
        }
        if self.aria.required {
            node.set_required();
        }
        if self.aria.invalid {
            node.set_invalid(accesskit::Invalid::True);
        }
        if self.aria.busy {
            node.set_busy();
        }
        if self.aria.modal {
            node.set_modal();
        }
        if self.aria.multiselectable {
            node.set_multiselectable();
        }
        if let Some(current) = self.aria.current {
            node.set_aria_current(current);
        }
        if let Some(kind) = self.aria.has_popup {
            node.set_has_popup(kind);
        }
        if !self.click_listeners.is_empty() {
            node.add_action(accesskit::Action::Click);
        }
        if self.tracked_focus_handle.is_some() || self.focusable {
            node.add_action(accesskit::Action::Focus);
        }
        for (action, _) in &self.a11y_action_listeners {
            node.add_action(*action);
        }
    }
}

/// The per-frame state of an interactive element. Used for tracking stateful interactions like clicks
/// and scroll offsets.
#[derive(Default)]
pub struct InteractiveElementState {
    pub(crate) focus_handle: Option<FocusHandle>,
    pub(crate) clicked_state: Option<Rc<RefCell<ElementClickedState>>>,
    pub(crate) hover_state: Option<Rc<RefCell<ElementHoverState>>>,
    pub(crate) hover_listener_state: Option<Rc<RefCell<bool>>>,
    pub(crate) pending_mouse_down: Option<Rc<RefCell<Option<MouseDownEvent>>>>,
    /// Set to the window's [`focus_generation`](crate::Window::focus_generation)
    /// when an Enter/Space keydown is received while this element is focused,
    /// recording that we are waiting for the matching keyup to fire a keyboard
    /// click. On keyup the click only fires if the stored generation still
    /// matches the window's current one, i.e. focus never moved during the
    /// press (mirroring the browser clearing a control's pressed state on
    /// blur). `None` means no activation key is pending.
    pub(crate) pending_keyboard_down: Option<Rc<RefCell<Option<u64>>>>,
    pub(crate) scroll_offset: Option<Rc<RefCell<Point<Pixels>>>>,
    ongoing_scroll: Option<Rc<RefCell<OngoingScroll>>>,
    scroll_max: Option<Rc<Cell<Point<Pixels>>>>,
    scrollbar: Option<Rc<RefCell<super::scrollbars::ScrollbarState>>>,
    scroll_motion: Option<Rc<RefCell<ScrollMotion>>>,
    pub(crate) active_tooltip: Option<Rc<RefCell<Option<ActiveTooltip>>>>,
    /// The bounds of the element's hitbox in the latest prepaint, used to check whether a pending
    /// or visible tooltip is still hovered after the element has moved.
    tooltip_source_bounds: Option<Rc<Cell<Bounds<Pixels>>>>,
    long_press_tooltip_active: Option<Rc<Cell<bool>>>,
}

/// Whether or not the element or a group that contains it is clicked by the mouse.
#[derive(Copy, Clone, Default, Eq, PartialEq)]
pub struct ElementClickedState {
    /// True if this element's group has been clicked, false otherwise
    pub group: bool,

    /// True if this element has been clicked, false otherwise
    pub element: bool,
}

impl ElementClickedState {
    fn is_clicked(&self) -> bool {
        self.group || self.element
    }
}

/// Whether or not the element or a group that contains it is hovered.
#[derive(Copy, Clone, Default, Eq, PartialEq)]
pub struct ElementHoverState {
    /// True if this element's group is hovered, false otherwise
    pub group: bool,

    /// True if this element is hovered, false otherwise
    pub element: bool,
}

pub(crate) enum ActiveTooltip {
    /// Currently delaying before showing the tooltip.
    WaitingForShow { _task: Task<()> },
    /// Tooltip is visible, element was hovered or for hoverable tooltips, the tooltip was hovered.
    Visible {
        tooltip: AnyTooltip,
        is_hoverable: bool,
    },
    /// Tooltip is visible and hoverable, but the mouse is no longer hovering. Currently delaying
    /// before hiding it.
    WaitingForHide {
        tooltip: AnyTooltip,
        _task: Task<()>,
    },
}

pub(crate) fn clear_active_tooltip(
    active_tooltip: &Rc<RefCell<Option<ActiveTooltip>>>,
    window: &mut Window,
) {
    match active_tooltip.borrow_mut().take() {
        None => {}
        Some(ActiveTooltip::WaitingForShow { .. }) => {}
        Some(ActiveTooltip::Visible { .. }) => window.refresh(),
        Some(ActiveTooltip::WaitingForHide { .. }) => window.refresh(),
    }
}

pub(crate) fn clear_active_tooltip_if_not_hoverable(
    active_tooltip: &Rc<RefCell<Option<ActiveTooltip>>>,
    window: &mut Window,
) {
    let should_clear = match active_tooltip.borrow().as_ref() {
        None => false,
        Some(ActiveTooltip::WaitingForShow { .. }) => false,
        Some(ActiveTooltip::Visible { is_hoverable, .. }) => !is_hoverable,
        Some(ActiveTooltip::WaitingForHide { .. }) => false,
    };
    if should_clear {
        active_tooltip.borrow_mut().take();
        window.refresh();
    }
}

pub(crate) fn set_tooltip_on_window(
    active_tooltip: &Rc<RefCell<Option<ActiveTooltip>>>,
    window: &mut Window,
) -> Option<TooltipId> {
    let tooltip = match active_tooltip.borrow().as_ref() {
        None => return None,
        Some(ActiveTooltip::WaitingForShow { .. }) => return None,
        Some(ActiveTooltip::Visible { tooltip, .. }) => tooltip.clone(),
        Some(ActiveTooltip::WaitingForHide { tooltip, .. }) => tooltip.clone(),
    };
    Some(window.set_tooltip(tooltip))
}

pub(crate) fn register_tooltip_mouse_handlers(
    active_tooltip: &Rc<RefCell<Option<ActiveTooltip>>>,
    tooltip_id: Option<TooltipId>,
    build_tooltip: Rc<dyn Fn(&mut Window, &mut App) -> Option<(AnyView, bool)>>,
    check_is_hovered: Rc<dyn Fn(&Window) -> bool>,
    check_is_hovered_during_prepaint: Rc<dyn Fn(&Window) -> bool>,
    long_press_tooltip_active: Rc<Cell<bool>>,
    show_delay: Option<Duration>,
    window: &mut Window,
) {
    let current_view = window.current_view();
    let show_delay = show_delay.unwrap_or(DEFAULT_TOOLTIP_SHOW_DELAY);

    window.on_mouse_event({
        let active_tooltip = active_tooltip.clone();
        let build_tooltip = build_tooltip.clone();
        let check_is_hovered = check_is_hovered.clone();
        let check_is_hovered_during_prepaint = check_is_hovered_during_prepaint.clone();
        move |_: &MouseMoveEvent, phase, window, cx| {
            handle_tooltip_mouse_move(
                &active_tooltip,
                &build_tooltip,
                &check_is_hovered,
                &check_is_hovered_during_prepaint,
                tooltip_id,
                current_view,
                phase,
                show_delay,
                window,
                cx,
            )
        }
    });

    window.on_mouse_event({
        let active_tooltip = active_tooltip.clone();
        move |_: &MouseDownEvent, _phase, window: &mut Window, _cx| {
            if !tooltip_id.is_some_and(|tooltip_id| tooltip_id.is_hovered(window)) {
                clear_active_tooltip_if_not_hoverable(&active_tooltip, window);
            }
        }
    });

    window.on_mouse_event({
        let active_tooltip = active_tooltip.clone();
        let build_tooltip = build_tooltip.clone();
        let check_is_hovered_during_prepaint = check_is_hovered_during_prepaint.clone();
        move |event: &LongPressEvent, phase, window, cx| {
            if !phase.bubble() {
                return;
            }

            match event.phase {
                TouchPhase::Started if !window.default_prevented() && check_is_hovered(window) => {
                    if show_tooltip(
                        &active_tooltip,
                        &build_tooltip,
                        &check_is_hovered_during_prepaint,
                        Some(long_press_tooltip_active.clone()),
                        window,
                        cx,
                    ) {
                        long_press_tooltip_active.set(true);
                        window.prevent_default();
                        cx.stop_propagation();
                    }
                }
                TouchPhase::Ended | TouchPhase::Cancelled
                    if long_press_tooltip_active.replace(false) =>
                {
                    clear_active_tooltip(&active_tooltip, window);
                    cx.stop_propagation();
                }
                TouchPhase::Started
                | TouchPhase::Moved
                | TouchPhase::Ended
                | TouchPhase::Cancelled => {}
            }
        }
    });

    window.on_mouse_event({
        let active_tooltip = active_tooltip.clone();
        move |_: &ScrollEvent, _phase, window: &mut Window, _cx| {
            // Scrolling moves content under a still pointer, so a pending tooltip would otherwise
            // be shown over whatever element ends up beneath it.
            let is_waiting_for_show = matches!(
                active_tooltip.borrow().as_ref(),
                Some(ActiveTooltip::WaitingForShow { .. })
            );
            if is_waiting_for_show {
                active_tooltip.borrow_mut().take();
            } else if !tooltip_id.is_some_and(|tooltip_id| tooltip_id.is_hovered(window)) {
                clear_active_tooltip_if_not_hoverable(&active_tooltip, window);
            }
        }
    });
}

/// Handles displaying tooltips when an element is hovered.
///
/// The mouse hovering logic also relies on being called from window prepaint in order to handle the
/// case where the element the tooltip is on is not rendered - in that case its mouse listeners are
/// also not registered. During window prepaint, the hitbox information is not available, so
/// `check_is_hovered_during_prepaint` is used which bases the check off of the absolute bounds of
/// the element.
///
/// TODO: There's a minor bug due to the use of absolute bounds while checking during prepaint - it
/// does not know if the hitbox is occluded. In the case where a tooltip gets displayed and then
/// gets occluded after display, it will stick around until the mouse exits the hover bounds.
fn handle_tooltip_mouse_move(
    active_tooltip: &Rc<RefCell<Option<ActiveTooltip>>>,
    build_tooltip: &Rc<dyn Fn(&mut Window, &mut App) -> Option<(AnyView, bool)>>,
    check_is_hovered: &Rc<dyn Fn(&Window) -> bool>,
    check_is_hovered_during_prepaint: &Rc<dyn Fn(&Window) -> bool>,
    tooltip_id: Option<TooltipId>,
    current_view: EntityId,
    phase: DispatchPhase,
    show_delay: Duration,
    window: &mut Window,
    cx: &mut App,
) {
    // Separates logic for what mutation should occur from applying it, to avoid overlapping
    // RefCell borrows.
    enum Action {
        None,
        CancelShow,
        ScheduleShow,
        CheckVisible,
    }

    let action = match active_tooltip.borrow().as_ref() {
        None => {
            let is_hovered = check_is_hovered(window);
            if is_hovered && phase.bubble() {
                Action::ScheduleShow
            } else {
                Action::None
            }
        }
        Some(ActiveTooltip::WaitingForShow { .. }) => {
            let is_hovered = check_is_hovered(window);
            if is_hovered {
                Action::None
            } else {
                Action::CancelShow
            }
        }
        Some(ActiveTooltip::Visible { is_hoverable, .. }) => {
            if phase.capture()
                && !check_is_hovered(window)
                && (!*is_hoverable
                    || !tooltip_id.is_some_and(|tooltip_id| tooltip_id.is_hovered(window)))
            {
                Action::CheckVisible
            } else {
                Action::None
            }
        }
        Some(ActiveTooltip::WaitingForHide { .. }) => {
            if phase.capture()
                && (check_is_hovered(window)
                    || tooltip_id.is_some_and(|tooltip_id| tooltip_id.is_hovered(window)))
            {
                Action::CheckVisible
            } else {
                Action::None
            }
        }
    };

    match action {
        Action::None => {}
        Action::CancelShow => {
            // Cancel waiting to show tooltip when it is no longer hovered.
            active_tooltip.borrow_mut().take();
        }
        Action::ScheduleShow => {
            let delayed_show_task = window.spawn(cx, {
                let weak_active_tooltip = Rc::downgrade(active_tooltip);
                let build_tooltip = build_tooltip.clone();
                let check_is_hovered_during_prepaint = check_is_hovered_during_prepaint.clone();
                async move |cx| {
                    cx.background_executor().timer(show_delay).await;
                    let Some(active_tooltip) = weak_active_tooltip.upgrade() else {
                        return;
                    };
                    cx.update(|window, cx| {
                        if !check_is_hovered_during_prepaint(window) {
                            active_tooltip.borrow_mut().take();
                            return;
                        }
                        show_tooltip(
                            &active_tooltip,
                            &build_tooltip,
                            &check_is_hovered_during_prepaint,
                            None,
                            window,
                            cx,
                        );
                    })
                    .ok();
                }
            });
            active_tooltip
                .borrow_mut()
                .replace(ActiveTooltip::WaitingForShow {
                    _task: delayed_show_task,
                });
        }
        Action::CheckVisible => cx.notify(current_view),
    }
}

fn show_tooltip(
    active_tooltip: &Rc<RefCell<Option<ActiveTooltip>>>,
    build_tooltip: &Rc<dyn Fn(&mut Window, &mut App) -> Option<(AnyView, bool)>>,
    check_is_hovered_during_prepaint: &Rc<dyn Fn(&Window) -> bool>,
    long_press_tooltip_active: Option<Rc<Cell<bool>>>,
    window: &mut Window,
    cx: &mut App,
) -> bool {
    let new_tooltip = build_tooltip(window, cx).map(|(view, tooltip_is_hoverable)| {
        let weak_active_tooltip = Rc::downgrade(active_tooltip);
        let check_is_hovered_during_prepaint = check_is_hovered_during_prepaint.clone();
        ActiveTooltip::Visible {
            tooltip: AnyTooltip {
                view,
                mouse_position: window.mouse_position(),
                check_visible_and_update: Rc::new(move |tooltip_bounds, window, cx| {
                    if long_press_tooltip_active
                        .as_ref()
                        .is_some_and(|active| active.get())
                    {
                        return true;
                    }
                    let Some(active_tooltip) = weak_active_tooltip.upgrade() else {
                        return false;
                    };
                    handle_tooltip_check_visible_and_update(
                        &active_tooltip,
                        tooltip_is_hoverable,
                        &check_is_hovered_during_prepaint,
                        tooltip_bounds,
                        window,
                        cx,
                    )
                }),
            },
            is_hoverable: tooltip_is_hoverable,
        }
    });
    let did_show = new_tooltip.is_some();
    *active_tooltip.borrow_mut() = new_tooltip;
    window.refresh();
    did_show
}

/// Returns a callback which will be called by window prepaint to update tooltip visibility. The
/// purpose of doing this logic here instead of the mouse move handler is that the mouse move
/// handler won't get called when the element is not painted (e.g. via use of `visible_on_hover`).
fn handle_tooltip_check_visible_and_update(
    active_tooltip: &Rc<RefCell<Option<ActiveTooltip>>>,
    tooltip_is_hoverable: bool,
    check_is_hovered: &Rc<dyn Fn(&Window) -> bool>,
    tooltip_bounds: Bounds<Pixels>,
    window: &mut Window,
    cx: &mut App,
) -> bool {
    // Separates logic for what mutation should occur from applying it, to avoid overlapping RefCell
    // borrows.
    enum Action {
        None,
        Hide,
        ScheduleHide(AnyTooltip),
        CancelHide(AnyTooltip),
    }

    let is_hovered = check_is_hovered(window)
        || (tooltip_is_hoverable && tooltip_bounds.contains(&window.mouse_position()));
    let action = match active_tooltip.borrow().as_ref() {
        Some(ActiveTooltip::Visible { tooltip, .. }) => {
            if is_hovered {
                Action::None
            } else {
                if tooltip_is_hoverable {
                    Action::ScheduleHide(tooltip.clone())
                } else {
                    Action::Hide
                }
            }
        }
        Some(ActiveTooltip::WaitingForHide { tooltip, .. }) => {
            if is_hovered {
                Action::CancelHide(tooltip.clone())
            } else {
                Action::None
            }
        }
        None | Some(ActiveTooltip::WaitingForShow { .. }) => Action::None,
    };

    match action {
        Action::None => {}
        Action::Hide => clear_active_tooltip(active_tooltip, window),
        Action::ScheduleHide(tooltip) => {
            let delayed_hide_task = window.spawn(cx, {
                let weak_active_tooltip = Rc::downgrade(active_tooltip);
                async move |cx| {
                    cx.background_executor()
                        .timer(HOVERABLE_TOOLTIP_HIDE_DELAY)
                        .await;
                    let Some(active_tooltip) = weak_active_tooltip.upgrade() else {
                        return;
                    };
                    if active_tooltip.borrow_mut().take().is_some() {
                        cx.update(|window, _cx| window.refresh()).ok();
                    }
                }
            });
            active_tooltip
                .borrow_mut()
                .replace(ActiveTooltip::WaitingForHide {
                    tooltip,
                    _task: delayed_hide_task,
                });
        }
        Action::CancelHide(tooltip) => {
            // Cancel waiting to hide tooltip when it becomes hovered.
            active_tooltip.borrow_mut().replace(ActiveTooltip::Visible {
                tooltip,
                is_hoverable: true,
            });
        }
    }

    active_tooltip.borrow().is_some()
}

#[derive(Default)]
pub(crate) struct GroupHitboxes(FxHashMap<SharedString, SmallVec<[HitboxId; 1]>>);

impl Global for GroupHitboxes {}

impl GroupHitboxes {
    pub fn get(name: &SharedString, cx: &mut App) -> Option<HitboxId> {
        cx.default_global::<Self>()
            .0
            .get(name)
            .and_then(|bounds_stack| bounds_stack.last())
            .cloned()
    }

    pub fn push(name: SharedString, hitbox_id: HitboxId, cx: &mut App) {
        cx.default_global::<Self>()
            .0
            .entry(name)
            .or_default()
            .push(hitbox_id);
    }

    pub fn pop(name: &SharedString, cx: &mut App) {
        cx.default_global::<Self>().0.get_mut(name).unwrap().pop();
    }
}

/// A wrapper around an element that can store state, produced after assigning an ElementId.
pub struct Stateful<E> {
    pub(crate) element: E,
}

impl Stateful<Div> {
    /// Makes this element a layout glide area (Astryx patch R19); see `Div::layout_glide`.
    pub fn layout_glide(mut self, glide: crate::LayoutGlide) -> Self {
        self.element.layout_glide = Some(glide);
        self
    }
}

impl<E> Styled for Stateful<E>
where
    E: Styled,
{
    fn style(&mut self) -> &mut StyleRefinement {
        self.element.style()
    }
}

impl<E> StatefulInteractiveElement for Stateful<E>
where
    E: Element,
    Self: InteractiveElement,
{
}

impl<E> InteractiveElement for Stateful<E>
where
    E: InteractiveElement,
{
    fn interactivity(&mut self) -> &mut Interactivity {
        self.element.interactivity()
    }
}

impl<E> Element for Stateful<E>
where
    E: Element,
{
    type RequestLayoutState = E::RequestLayoutState;
    type PrepaintState = E::PrepaintState;

    fn id(&self) -> Option<ElementId> {
        self.element.id()
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        self.element.source_location()
    }

    fn is_inert(&self) -> bool {
        self.element.is_inert()
    }

    fn is_aria_hidden(&self) -> bool {
        self.element.is_aria_hidden()
    }

    fn a11y_role(&self) -> Option<accesskit::Role> {
        self.element.a11y_role()
    }

    fn write_a11y_info(&self, node: &mut accesskit::Node) {
        self.element.write_a11y_info(node);
    }

    fn a11y_synthetic_children(
        &mut self,
        prepaint: &mut Self::PrepaintState,
        builder: &mut crate::A11ySubtreeBuilder,
    ) {
        self.element.a11y_synthetic_children(prepaint, builder);
    }

    fn request_layout(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        self.element.request_layout(id, inspector_id, window, cx)
    }

    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> E::PrepaintState {
        self.element
            .prepaint(id, inspector_id, bounds, state, window, cx)
    }

    fn paint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.element.paint(
            id,
            inspector_id,
            bounds,
            request_layout,
            prepaint,
            window,
            cx,
        );
    }
}

impl<E> ParentElement for Stateful<E>
where
    E: ParentElement,
{
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.element.extend(elements)
    }
}

/// Astryx patch R42: a precise gesture ends after a pause without events (R37's), and a snap
/// container then snaps (`SnapAtScrollEnd`). Each event pushes the end back; a finger still
/// on the trackpad holds it until it lifts.
fn arm_gesture_end(
    motion: &Rc<RefCell<ScrollMotion>>,
    offset: &Rc<RefCell<Point<Pixels>>>,
    view: EntityId,
    window: &mut Window,
    cx: &mut App,
) {
    if !motion.borrow().snaps() {
        return;
    }
    let (ending, offset) = (motion.clone(), offset.clone());
    let task = window.spawn(cx, async move |cx| {
        cx.background_executor()
            .timer(super::smooth_scroll::PRECISE_GESTURE_END)
            .await;
        cx.update(|window, cx| {
            let serial = ending.borrow().gesture.serial;
            if window
                .scroll_gesture
                .is_some_and(|gesture| gesture.serial == serial && gesture.touching)
            {
                return;
            }
            let current = position_of(*offset.borrow());
            let jump = ending.borrow_mut().end_gesture(current);
            if let Some(position) = jump {
                *offset.borrow_mut() = offset_of(position);
            }
            cx.notify(view);
        })
        .ok();
    });
    motion.borrow_mut().end_task = Some(task);
}

/// Represents an element that can be scrolled *to* in its parent element.
/// Contrary to [ScrollHandle::scroll_to_active_item], an anchored element does not have to be an immediate child of the parent.
#[derive(Clone)]
pub struct ScrollAnchor {
    handle: ScrollHandle,
    last_origin: Rc<RefCell<Point<Pixels>>>,
}

impl ScrollAnchor {
    /// Creates a [ScrollAnchor] associated with a given [ScrollHandle].
    pub fn for_handle(handle: ScrollHandle) -> Self {
        Self {
            handle,
            last_origin: Default::default(),
        }
    }
    /// Request scroll to this item on the next frame.
    pub fn scroll_to(&self, window: &mut Window, _cx: &mut App) {
        let this = self.clone();

        window.on_next_frame(move |_, _| {
            let viewport_bounds = this.handle.bounds();
            let self_bounds = *this.last_origin.borrow();
            this.handle.set_offset(viewport_bounds.origin - self_bounds);
        });
    }

    /// Scrolls to this item on the next frame as `behavior` says, as `scrollIntoView` with
    /// `behavior` does (Astryx patch R43); a snap container snaps there (Astryx patch R42).
    pub fn scroll_to_with(&self, behavior: crate::ScrollBehavior, window: &mut Window) {
        let this = self.clone();
        window.on_next_frame(move |window, _| {
            let viewport_bounds = this.handle.bounds();
            let self_bounds = *this.last_origin.borrow();
            this.handle
                .scroll_to_offset(viewport_bounds.origin - self_bounds, behavior);
            window.refresh();
        });
    }
}

#[derive(Default, Debug)]
struct ScrollHandleState {
    offset: Rc<RefCell<Point<Pixels>>>,
    ongoing_scroll: Rc<RefCell<OngoingScroll>>,
    /// Smooth scrolling and snapping (Astryx patches R42 and R43).
    motion: Rc<RefCell<ScrollMotion>>,
    bounds: Bounds<Pixels>,
    max_offset: Point<Pixels>,
    child_bounds: Vec<Bounds<Pixels>>,
    scroll_to_bottom: bool,
    overflow: Point<Overflow>,
    active_item: Option<ScrollActiveItem>,
}

#[derive(Default, Debug, Clone, Copy)]
struct ScrollActiveItem {
    index: usize,
    strategy: ScrollStrategy,
    behavior: crate::ScrollBehavior,
}

#[derive(Default, Debug, Clone, Copy)]
enum ScrollStrategy {
    #[default]
    FirstVisible,
    Top,
}

/// A keyboard scroll's unit, as Chromium's `ScrollGranularity` for keys (Astryx patch R42).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScrollGranularity {
    /// An arrow key: 40 px.
    Line,
    /// Page Up, Page Down and Space: 87.5% of the snapport.
    Page,
    /// Home and End: the whole way.
    Document,
}

/// Which way a keyboard scroll goes (Astryx patch R42).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScrollDirection {
    /// Toward the top.
    Up,
    /// Toward the bottom.
    Down,
    /// Toward the left.
    Left,
    /// Toward the right.
    Right,
}

fn clamp_to(position: Point<f32>, max: Point<f32>) -> Point<f32> {
    point(
        position.x.clamp(0., max.x.max(0.)),
        position.y.clamp(0., max.y.max(0.)),
    )
}

/// A handle to the scrollable aspects of an element.
/// Used for accessing scroll state, like the current scroll offset,
/// and for mutating the scroll state, like scrolling to a specific child.
#[derive(Clone, Debug)]
pub struct ScrollHandle(Rc<RefCell<ScrollHandleState>>);

impl Default for ScrollHandle {
    fn default() -> Self {
        Self::new()
    }
}

impl ScrollHandle {
    /// Construct a new scroll handle.
    pub fn new() -> Self {
        Self(Rc::default())
    }

    /// Get the current scroll offset.
    pub fn offset(&self) -> Point<Pixels> {
        *self.0.borrow().offset.borrow()
    }

    /// Get the maximum scroll offset.
    pub fn max_offset(&self) -> Point<Pixels> {
        self.0.borrow().max_offset
    }

    /// Get the top child that's scrolled into view.
    pub fn top_item(&self) -> usize {
        let state = self.0.borrow();
        let top = state.bounds.top() - state.offset.borrow().y;

        match state.child_bounds.binary_search_by(|bounds| {
            if top < bounds.top() {
                Ordering::Greater
            } else if top > bounds.bottom() {
                Ordering::Less
            } else {
                Ordering::Equal
            }
        }) {
            Ok(ix) => ix,
            Err(ix) => ix.min(state.child_bounds.len().saturating_sub(1)),
        }
    }

    /// Get the bottom child that's scrolled into view.
    pub fn bottom_item(&self) -> usize {
        let state = self.0.borrow();
        let bottom = state.bounds.bottom() - state.offset.borrow().y;

        match state.child_bounds.binary_search_by(|bounds| {
            if bottom < bounds.top() {
                Ordering::Greater
            } else if bottom > bounds.bottom() {
                Ordering::Less
            } else {
                Ordering::Equal
            }
        }) {
            Ok(ix) => ix,
            Err(ix) => ix.min(state.child_bounds.len().saturating_sub(1)),
        }
    }

    /// Return the bounds into which this child is painted
    pub fn bounds(&self) -> Bounds<Pixels> {
        self.0.borrow().bounds
    }

    /// Get the bounds for a specific child.
    pub fn bounds_for_item(&self, ix: usize) -> Option<Bounds<Pixels>> {
        self.0.borrow().child_bounds.get(ix).cloned()
    }

    /// Update [ScrollHandleState]'s active item for scrolling to in prepaint
    pub fn scroll_to_item(&self, ix: usize) {
        self.scroll_to_item_with(ix, crate::ScrollBehavior::Auto);
    }

    /// Update [ScrollHandleState]'s active item for scrolling to in prepaint
    /// This scrolls the minimal amount to ensure that the child is the first visible element
    pub fn scroll_to_top_of_item(&self, ix: usize) {
        self.scroll_to_top_of_item_with(ix, crate::ScrollBehavior::Auto);
    }

    /// [`Self::scroll_to_item`] as `behavior` says, as `scrollIntoView({behavior})`
    /// (Astryx patch R43); a snap container snaps there (Astryx patch R42).
    pub fn scroll_to_item_with(&self, ix: usize, behavior: crate::ScrollBehavior) {
        let mut state = self.0.borrow_mut();
        state.active_item = Some(ScrollActiveItem {
            index: ix,
            strategy: ScrollStrategy::default(),
            behavior,
        });
    }

    /// [`Self::scroll_to_top_of_item`] as `behavior` says (Astryx patch R43).
    pub fn scroll_to_top_of_item_with(&self, ix: usize, behavior: crate::ScrollBehavior) {
        let mut state = self.0.borrow_mut();
        state.active_item = Some(ScrollActiveItem {
            index: ix,
            strategy: ScrollStrategy::Top,
            behavior,
        });
    }

    /// Scrolls the minimal amount to either ensure that the child is
    /// fully visible or the top element of the view depends on the
    /// scroll strategy
    fn scroll_to_active_item(&self) {
        let mut state = self.0.borrow_mut();

        let Some(active_item) = state.active_item else {
            return;
        };

        let current = *state.offset.borrow();
        let max = state.max_offset;
        let active_item = match state.child_bounds.get(active_item.index) {
            Some(bounds) => {
                let mut target = current;
                let scroll_offset = &mut target;

                match active_item.strategy {
                    ScrollStrategy::FirstVisible => {
                        if state.overflow.y == Overflow::Scroll {
                            let child_height = bounds.size.height;
                            let viewport_height = state.bounds.size.height;
                            if child_height > viewport_height {
                                scroll_offset.y = state.bounds.top() - bounds.top();
                            } else if bounds.top() + scroll_offset.y < state.bounds.top() {
                                scroll_offset.y = state.bounds.top() - bounds.top();
                            } else if bounds.bottom() + scroll_offset.y > state.bounds.bottom() {
                                scroll_offset.y = state.bounds.bottom() - bounds.bottom();
                            }
                        }
                    }
                    ScrollStrategy::Top => {
                        scroll_offset.y = state.bounds.top() - bounds.top();
                    }
                }

                if state.overflow.x == Overflow::Scroll {
                    let child_width = bounds.size.width;
                    let viewport_width = state.bounds.size.width;
                    if child_width > viewport_width {
                        scroll_offset.x = state.bounds.left() - bounds.left();
                    } else if bounds.left() + scroll_offset.x < state.bounds.left() {
                        scroll_offset.x = state.bounds.left() - bounds.left();
                    } else if bounds.right() + scroll_offset.x > state.bounds.right() {
                        scroll_offset.x = state.bounds.right() - bounds.right();
                    }
                }
                // Astryx patches R42 and R43: as `scrollIntoView`, snapping as it does and
                // smooth when asked.
                let mut motion = state.motion.borrow_mut();
                let smooth = motion.smooth_for(active_item.behavior);
                let target_position = position_of(target);
                let strategy = motion
                    .snaps()
                    .then(|| SnapStrategy::end_position(target_position, true, true));
                // An instant scroll is clamped by the frame; a smooth one aims inside it.
                let max = smooth.then(|| point(f32::from(max.x), f32::from(max.y)));
                let jump = motion.programmatic(
                    position_of(current),
                    target_position,
                    strategy,
                    smooth,
                    max,
                );
                drop(motion);
                if let Some(position) = jump {
                    *state.offset.borrow_mut() = offset_of(position);
                }
                None
            }
            None => Some(active_item),
        };
        state.active_item = active_item;
    }

    /// Scrolls to the bottom.
    pub fn scroll_to_bottom(&self) {
        let mut state = self.0.borrow_mut();
        state.scroll_to_bottom = true;
    }

    /// Set the offset explicitly. The offset is the distance from the top left of the
    /// parent container to the top left of the first child.
    /// As you scroll further down the offset becomes more negative.
    ///
    /// In a snap container the offset snaps, as a script's `scrollTo` does (Astryx patch R42),
    /// and a smooth scroll under way stops (Astryx patch R43).
    pub fn set_offset(&self, position: Point<Pixels>) {
        let state = self.0.borrow();
        let mut motion = state.motion.borrow_mut();
        motion.cancel();
        let snapped = if motion.snaps() {
            let target = position_of(position);
            motion.snap_position(&SnapStrategy::end_position(target, true, true))
        } else {
            None
        };
        *state.offset.borrow_mut() = snapped.map_or(position, offset_of);
    }

    /// Scrolls to `offset` (as [`Self::set_offset`] takes it) as `behavior` says: CSS
    /// `scrollTo({left, top, behavior})` (Astryx patch R43). A smooth scroll eases as
    /// Chromium's does and stops when the user scrolls; it starts on the next frame. In a snap
    /// container it ends on the snap position nearest `offset` (Astryx patch R42).
    pub fn scroll_to_offset(&self, offset: Point<Pixels>, behavior: crate::ScrollBehavior) {
        let state = self.0.borrow();
        let current = position_of(*state.offset.borrow());
        let target = position_of(offset);
        let max = self.known_max(&state);
        let mut motion = state.motion.borrow_mut();
        let smooth = motion.smooth_for(behavior);
        let strategy = motion
            .snaps()
            .then(|| SnapStrategy::end_position(target, true, true));
        let target = max.map_or(target, |max| clamp_to(target, max));
        let jump = motion.programmatic(current, target, strategy, smooth, max);
        drop(motion);
        if let Some(position) = jump {
            *state.offset.borrow_mut() = offset_of(position);
        }
    }

    /// Scrolls by `delta` as `behavior` says: CSS `scrollBy({left, top, behavior})`, so a
    /// positive delta scrolls toward the end, the offset growing more negative (Astryx patch
    /// R43). In a snap container it ends on the snap position nearest the end of the move
    /// that way (`CreateForDisplacement`, Astryx patch R42).
    pub fn scroll_by(&self, delta: Point<Pixels>, behavior: crate::ScrollBehavior) {
        let state = self.0.borrow();
        let current = position_of(*state.offset.borrow());
        let displacement = point(f32::from(delta.x), f32::from(delta.y));
        let max = self.known_max(&state);
        let mut motion = state.motion.borrow_mut();
        let smooth = motion.smooth_for(behavior);
        let strategy = motion
            .snaps()
            .then(|| SnapStrategy::displacement(current, displacement, true));
        let target = current + displacement;
        let target = max.map_or(target, |max| clamp_to(target, max));
        let jump = motion.programmatic(current, target, strategy, smooth, max);
        drop(motion);
        if let Some(position) = jump {
            *state.offset.borrow_mut() = offset_of(position);
        }
    }

    /// Scrolls as a key does in a browser (Astryx patches R42 and R43): an arrow
    /// ([`ScrollGranularity::Line`], 40 px), a page key ([`ScrollGranularity::Page`], 87.5%
    /// of the snapport) or Home and End ([`ScrollGranularity::Document`]), animated unless
    /// `behavior` is [`crate::ScrollBehavior::Instant`] or motion is reduced. In a snap
    /// container it goes to the next snap position that way (`SnapForDirection`), the page's
    /// (`SnapForPageScroll`) or the last one (`SnapForDocumentScroll`). Returns `false` when
    /// it cannot scroll that way, so the key can go on to an ancestor.
    pub fn scroll_by_keyboard(
        &self,
        granularity: ScrollGranularity,
        direction: ScrollDirection,
        behavior: crate::ScrollBehavior,
    ) -> bool {
        let state = self.0.borrow();
        let current = position_of(*state.offset.borrow());
        let max = point(f32::from(state.max_offset.x), f32::from(state.max_offset.y));
        let unit = match direction {
            ScrollDirection::Up => point(0., -1.),
            ScrollDirection::Down => point(0., 1.),
            ScrollDirection::Left => point(-1., 0.),
            ScrollDirection::Right => point(1., 0.),
        };
        let step = match granularity {
            ScrollGranularity::Line => super::smooth_scroll::KeyStep::Line,
            ScrollGranularity::Page => super::smooth_scroll::KeyStep::Page,
            ScrollGranularity::Document => super::smooth_scroll::KeyStep::Document,
        };
        let outcome = state.motion.borrow_mut().keyboard(
            current,
            max,
            step,
            unit,
            behavior != crate::ScrollBehavior::Instant,
        );
        match outcome {
            None => false,
            Some(jump) => {
                if let Some(position) = jump {
                    *state.offset.borrow_mut() = offset_of(position);
                }
                true
            }
        }
    }

    /// Whether a smooth scroll or a snap is moving this scroller (Astryx patches R42, R43).
    pub fn is_scroll_animating(&self) -> bool {
        self.0.borrow().motion.borrow().is_animating()
    }

    /// Where the scroller is headed: the running animation's offset, or the offset itself.
    pub fn target_offset(&self) -> Point<Pixels> {
        let state = self.0.borrow();
        let target = state.motion.borrow().animation_target();
        target.map_or(*state.offset.borrow(), offset_of)
    }

    /// Stops a smooth scroll or a snap where it is (Astryx patch R43).
    pub fn stop_scroll_animation(&self) {
        self.0.borrow().motion.borrow_mut().cancel();
    }

    /// The largest scroll position, once the element has been laid out.
    fn known_max(&self, state: &ScrollHandleState) -> Option<Point<f32>> {
        (state.bounds.size != Size::default())
            .then(|| point(f32::from(state.max_offset.x), f32::from(state.max_offset.y)))
    }

    /// Get the logical scroll top, based on a child index and a pixel offset.
    pub fn logical_scroll_top(&self) -> (usize, Pixels) {
        let ix = self.top_item();
        let state = self.0.borrow();

        if let Some(child_bounds) = state.child_bounds.get(ix) {
            (
                ix,
                child_bounds.top() + state.offset.borrow().y - state.bounds.top(),
            )
        } else {
            (ix, px(0.))
        }
    }

    /// Get the logical scroll bottom, based on a child index and a pixel offset.
    pub fn logical_scroll_bottom(&self) -> (usize, Pixels) {
        let ix = self.bottom_item();
        let state = self.0.borrow();

        if let Some(child_bounds) = state.child_bounds.get(ix) {
            (
                ix,
                child_bounds.bottom() + state.offset.borrow().y - state.bounds.bottom(),
            )
        } else {
            (ix, px(0.))
        }
    }

    /// Get the count of children for scrollable item.
    pub fn children_count(&self) -> usize {
        self.0.borrow().child_bounds.len()
    }
}

#[cfg(test)]
mod tests {
    /// Astryx patch R6: ARIA states reach the accessibility node, and unset
    /// ones stay absent.
    #[test]
    fn aria_states_reach_the_node() {
        use crate::{InteractiveElement as _, StatefulInteractiveElement as _, div};
        let mut el = div()
            .id("field")
            .aria_disabled(true)
            .aria_read_only(true)
            .aria_required(true)
            .aria_invalid(true)
            .aria_busy(true)
            .aria_modal(true)
            .aria_multiselectable(true)
            .aria_current(accesskit::AriaCurrent::Step)
            .aria_has_popup(accesskit::HasPopup::Dialog);
        let mut node = accesskit::Node::new(accesskit::Role::TextInput);
        el.interactivity().write_a11y_info(&mut node);
        assert_eq!(node.aria_current(), Some(accesskit::AriaCurrent::Step));
        assert_eq!(node.has_popup(), Some(accesskit::HasPopup::Dialog));
        assert!(node.is_disabled());
        assert!(node.is_read_only());
        assert!(node.is_required());
        assert_eq!(node.invalid(), Some(accesskit::Invalid::True));
        assert!(node.is_busy());
        assert!(node.is_modal());
        assert!(node.is_multiselectable());

        let mut plain = div().id("plain").aria_disabled(false);
        let mut node = accesskit::Node::new(accesskit::Role::TextInput);
        plain.interactivity().write_a11y_info(&mut node);
        assert!(!node.is_disabled());
        assert!(!node.is_required());
        assert_eq!(node.invalid(), None);
        assert_eq!(node.aria_current(), None);
    }

    use super::*;
    use crate::{
        AnyWindowHandle, AppContext as _, Context, GestureTuning, InputEvent, IntoElement,
        Keystroke, MouseMoveEvent, ScrollDelta, TestAppContext, TouchEvent, TouchId, canvas,
        util::FluentBuilder as _,
    };
    use std::{cell::Cell, rc::Weak};

    struct GroupHoverTestView {
        render_count: Rc<Cell<usize>>,
        anonymous_paint_count: Rc<Cell<usize>>,
        stateful_width: Rc<Cell<Pixels>>,
    }

    impl Render for GroupHoverTestView {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            self.render_count.set(self.render_count.get() + 1);
            let anonymous_paint_count = self.anonymous_paint_count.clone();
            let stateful_width = self.stateful_width.clone();
            div().size_full().child(
                div()
                    .ml(px(20.))
                    .mt(px(20.))
                    .size(px(50.))
                    .relative()
                    .group("hover-group")
                    .child(
                        div()
                            .absolute()
                            .size_full()
                            .invisible()
                            .group_hover("hover-group", |style| style.visible())
                            .child(canvas(
                                |_, _, _| {},
                                move |_, _, _, _| {
                                    anonymous_paint_count.set(anonymous_paint_count.get() + 1)
                                },
                            )),
                    )
                    .child(
                        div()
                            .id("stateful-group-hover-target")
                            .absolute()
                            .top_0()
                            .left_0()
                            .size(px(10.))
                            .group_hover("hover-group", |style| style.size(px(20.)))
                            .child(canvas(
                                move |bounds, _, _| stateful_width.set(bounds.size.width),
                                |_, _, _, _| {},
                            )),
                    ),
            )
        }
    }

    #[gpui::test]
    fn group_hover_styles_update_only_on_transitions(cx: &mut TestAppContext) {
        let render_count = Rc::new(Cell::new(0));
        let anonymous_paint_count = Rc::new(Cell::new(0));
        let stateful_width = Rc::new(Cell::new(px(0.)));
        let window = cx.add_window({
            let render_count = render_count.clone();
            let anonymous_paint_count = anonymous_paint_count.clone();
            let stateful_width = stateful_width.clone();
            move |_, _| GroupHoverTestView {
                render_count,
                anonymous_paint_count,
                stateful_width,
            }
        });
        let window = AnyWindowHandle::from(window);

        cx.update_window(window, |_, window, cx| window.draw(cx).clear(cx))
            .unwrap();
        assert_eq!(anonymous_paint_count.get(), 0);
        assert_eq!(stateful_width.get(), px(10.));

        let move_mouse = |cx: &mut TestAppContext, position| {
            cx.update_window(window, |_, window, cx| {
                window.simulate_mouse_move(position, cx)
            })
            .unwrap();
        };

        let initial_render_count = render_count.get();
        move_mouse(cx, point(px(25.), px(25.)));
        assert_eq!(render_count.get(), initial_render_count + 1);
        assert_eq!(anonymous_paint_count.get(), 1);
        assert_eq!(stateful_width.get(), px(20.));

        move_mouse(cx, point(px(30.), px(30.)));
        assert_eq!(render_count.get(), initial_render_count + 1);
        assert_eq!(anonymous_paint_count.get(), 1);
        assert_eq!(stateful_width.get(), px(20.));

        move_mouse(cx, point(px(5.), px(5.)));
        assert_eq!(render_count.get(), initial_render_count + 2);
        assert_eq!(anonymous_paint_count.get(), 1);
        assert_eq!(stateful_width.get(), px(10.));

        move_mouse(cx, point(px(10.), px(10.)));
        assert_eq!(render_count.get(), initial_render_count + 2);
        assert_eq!(anonymous_paint_count.get(), 1);
        assert_eq!(stateful_width.get(), px(10.));
    }

    struct HoverListenerLayoutTestView {
        target_left: Pixels,
        hover_transitions: Rc<RefCell<Vec<bool>>>,
    }

    impl Render for HoverListenerLayoutTestView {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            let hover_transitions = self.hover_transitions.clone();
            div().relative().size_full().child(
                div()
                    .id("hover-target")
                    .absolute()
                    .left(self.target_left)
                    .top_0()
                    .size(px(20.))
                    .on_click(|_, _, _| {})
                    .on_hover(move |is_hovered, _, _| {
                        hover_transitions.borrow_mut().push(*is_hovered);
                    }),
            )
        }
    }

    #[gpui::test]
    fn default_hover_listener_updates_when_layout_changes_under_stationary_mouse(
        cx: &mut TestAppContext,
    ) {
        let hover_transitions = Rc::new(RefCell::new(Vec::new()));
        let window = cx.add_window({
            let hover_transitions = hover_transitions.clone();
            move |_, _| HoverListenerLayoutTestView {
                target_left: px(40.),
                hover_transitions,
            }
        });
        let any_window = AnyWindowHandle::from(window);

        cx.update_window(any_window, |_, window, cx| {
            window.draw(cx).clear(cx);
            window.simulate_mouse_move(point(px(10.), px(10.)), cx);
        })
        .unwrap();
        assert!(hover_transitions.borrow().is_empty());

        window
            .update(cx, |view, _, cx| {
                view.target_left = px(0.);
                cx.notify();
            })
            .unwrap();
        cx.update_window(any_window, |_, window, cx| window.draw(cx).clear(cx))
            .unwrap();
        assert_eq!(*hover_transitions.borrow(), [true]);

        window
            .update(cx, |view, _, cx| {
                view.target_left = px(40.);
                cx.notify();
            })
            .unwrap();
        cx.update_window(any_window, |_, window, cx| window.draw(cx).clear(cx))
            .unwrap();
        assert_eq!(*hover_transitions.borrow(), [true, false]);
    }

    #[gpui::test]
    fn default_hover_listener_ends_after_key_press(cx: &mut TestAppContext) {
        let hover_transitions = Rc::new(RefCell::new(Vec::new()));
        let window = cx.add_window({
            let hover_transitions = hover_transitions.clone();
            move |_, _| HoverListenerLayoutTestView {
                target_left: px(0.),
                hover_transitions,
            }
        });
        let any_window = AnyWindowHandle::from(window);

        cx.update_window(any_window, |_, window, cx| {
            window.draw(cx).clear(cx);
            window.simulate_mouse_move(point(px(10.), px(10.)), cx);
        })
        .unwrap();
        assert_eq!(*hover_transitions.borrow(), [true]);

        key_down(cx, any_window, "a");
        cx.update_window(any_window, |_, window, cx| window.draw(cx).clear(cx))
            .unwrap();
        assert_eq!(*hover_transitions.borrow(), [true, false]);
    }

    struct HoverListenerModeLayoutTestView {
        target_left: Pixels,
        hover_transitions: Rc<RefCell<Vec<bool>>>,
    }

    impl Render for HoverListenerModeLayoutTestView {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            let hover_transitions = self.hover_transitions.clone();
            div().relative().size_full().child(
                div()
                    .id("hover-target")
                    .absolute()
                    .left(self.target_left)
                    .top_0()
                    .size(px(20.))
                    .hover_listener_mode(HoverListenerMode::InputModalityIndependent)
                    .on_hover(move |is_hovered, _, _| {
                        hover_transitions.borrow_mut().push(*is_hovered);
                    }),
            )
        }
    }

    #[gpui::test]
    fn input_modality_independent_hover_listener_updates_after_key_press(cx: &mut TestAppContext) {
        let hover_transitions = Rc::new(RefCell::new(Vec::new()));
        let window = cx.add_window({
            let hover_transitions = hover_transitions.clone();
            move |_, _| HoverListenerModeLayoutTestView {
                target_left: px(40.),
                hover_transitions,
            }
        });
        let any_window = AnyWindowHandle::from(window);
        let pointer_position = point(px(10.), px(10.));

        cx.update_window(any_window, |_, window, cx| {
            window.draw(cx).clear(cx);
            window.simulate_mouse_move(pointer_position, cx);
        })
        .unwrap();
        assert!(hover_transitions.borrow().is_empty());

        key_down(cx, any_window, "a");
        window
            .update(cx, |view, _, cx| {
                view.target_left = px(0.);
                cx.notify();
            })
            .unwrap();
        cx.update_window(any_window, |_, window, cx| window.draw(cx).clear(cx))
            .unwrap();
        assert_eq!(*hover_transitions.borrow(), [true]);

        key_down(cx, any_window, "b");
        cx.update_window(any_window, |_, window, cx| window.draw(cx).clear(cx))
            .unwrap();
        assert_eq!(*hover_transitions.borrow(), [true]);

        cx.update_window(any_window, |_, window, cx| {
            window.simulate_mouse_move(point(px(30.), px(10.)), cx);
        })
        .unwrap();
        assert_eq!(*hover_transitions.borrow(), [true, false]);

        cx.update_window(any_window, |_, window, cx| {
            window.simulate_mouse_move(pointer_position, cx);
            window.dispatch_event(
                MouseExitEvent {
                    position: pointer_position,
                    ..Default::default()
                }
                .to_platform_input(),
                cx,
            );
        })
        .unwrap();
        assert_eq!(*hover_transitions.borrow(), [true, false, true, false]);
    }

    #[gpui::test]
    fn default_hover_listener_remains_hovered_during_stationary_mouse_press(
        cx: &mut TestAppContext,
    ) {
        let hover_transitions = Rc::new(RefCell::new(Vec::new()));
        let window = cx.add_window({
            let hover_transitions = hover_transitions.clone();
            move |_, _| HoverListenerLayoutTestView {
                target_left: px(0.),
                hover_transitions,
            }
        });
        let any_window = AnyWindowHandle::from(window);
        let mouse_position = point(px(10.), px(10.));

        cx.update_window(any_window, |_, window, cx| {
            window.draw(cx).clear(cx);
            window.simulate_mouse_move(mouse_position, cx);
        })
        .unwrap();
        assert_eq!(*hover_transitions.borrow(), [true]);

        cx.update_window(any_window, |_, window, cx| {
            window.dispatch_event(
                MouseDownEvent {
                    position: mouse_position,
                    button: MouseButton::Left,
                    modifiers: Default::default(),
                    click_count: 1,
                    first_mouse: false,
                }
                .to_platform_input(),
                cx,
            );
            window.draw(cx).clear(cx);
        })
        .unwrap();
        assert_eq!(*hover_transitions.borrow(), [true]);

        cx.update_window(any_window, |_, window, cx| {
            window.dispatch_event(
                MouseUpEvent {
                    position: mouse_position,
                    button: MouseButton::Left,
                    modifiers: Default::default(),
                    click_count: 1,
                }
                .to_platform_input(),
                cx,
            );
            window.draw(cx).clear(cx);
        })
        .unwrap();
        assert_eq!(*hover_transitions.borrow(), [true]);
    }

    struct TestTooltipView;

    impl Render for TestTooltipView {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div().w(px(20.)).h(px(20.)).child("tooltip")
        }
    }

    type CapturedActiveTooltip = Rc<RefCell<Option<Weak<RefCell<Option<ActiveTooltip>>>>>>;

    struct TooltipCaptureElement {
        child: AnyElement,
        captured_active_tooltip: CapturedActiveTooltip,
    }

    impl Element for TooltipCaptureElement {
        type RequestLayoutState = ();
        type PrepaintState = ();

        fn id(&self) -> Option<ElementId> {
            None
        }

        fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
            None
        }

        fn request_layout(
            &mut self,
            _id: Option<&GlobalElementId>,
            _inspector_id: Option<&InspectorElementId>,
            window: &mut Window,
            cx: &mut App,
        ) -> (LayoutId, Self::RequestLayoutState) {
            (self.child.request_layout(window, cx), ())
        }

        fn prepaint(
            &mut self,
            _id: Option<&GlobalElementId>,
            _inspector_id: Option<&InspectorElementId>,
            _bounds: Bounds<Pixels>,
            _request_layout: &mut Self::RequestLayoutState,
            window: &mut Window,
            cx: &mut App,
        ) -> Self::PrepaintState {
            self.child.prepaint(window, cx);
        }

        fn paint(
            &mut self,
            _id: Option<&GlobalElementId>,
            _inspector_id: Option<&InspectorElementId>,
            _bounds: Bounds<Pixels>,
            _request_layout: &mut Self::RequestLayoutState,
            _prepaint: &mut Self::PrepaintState,
            window: &mut Window,
            cx: &mut App,
        ) {
            self.child.paint(window, cx);
            window.with_global_id("target".into(), |global_id, window| {
                window.with_element_state::<InteractiveElementState, _>(
                    global_id,
                    |state, _window| {
                        let state = state.unwrap();
                        *self.captured_active_tooltip.borrow_mut() =
                            state.active_tooltip.as_ref().map(Rc::downgrade);
                        ((), state)
                    },
                )
            });
        }
    }

    struct TooltipOwner {
        captured_active_tooltip: CapturedActiveTooltip,
        show_delay_override: Option<Duration>,
        target_top: Pixels,
        clip_height: Option<Pixels>,
        hoverable: bool,
    }

    impl Render for TooltipOwner {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            TooltipCaptureElement {
                child: div()
                    .size_full()
                    .when_some(self.clip_height, |parent, height| {
                        parent.h(height).overflow_hidden()
                    })
                    .child(
                        div()
                            .id("target")
                            .mt(self.target_top)
                            .w(px(50.))
                            .h(px(50.))
                            .map(|target| {
                                let build = |_: &mut Window, cx: &mut App| {
                                    cx.new(|_| TestTooltipView).into()
                                };
                                if self.hoverable {
                                    target.hoverable_tooltip(build)
                                } else {
                                    target.tooltip(build)
                                }
                            })
                            .when_some(self.show_delay_override, |this, delay| {
                                this.tooltip_show_delay(delay)
                            }),
                    )
                    .into_any_element(),
                captured_active_tooltip: self.captured_active_tooltip.clone(),
            }
        }
    }

    #[test]
    fn scroll_handle_aligns_wide_children_to_left_edge() {
        let handle = ScrollHandle::new();
        {
            let mut state = handle.0.borrow_mut();
            state.bounds = Bounds::new(point(px(0.), px(0.)), size(px(80.), px(20.)));
            state.child_bounds = vec![Bounds::new(point(px(25.), px(0.)), size(px(200.), px(20.)))];
            state.overflow.x = Overflow::Scroll;
            state.active_item = Some(ScrollActiveItem {
                index: 0,
                ..Default::default()
            });
        }

        handle.scroll_to_active_item();

        assert_eq!(handle.offset().x, px(-25.));
    }

    #[test]
    fn scroll_handle_aligns_tall_children_to_top_edge() {
        let handle = ScrollHandle::new();
        {
            let mut state = handle.0.borrow_mut();
            state.bounds = Bounds::new(point(px(0.), px(0.)), size(px(20.), px(80.)));
            state.child_bounds = vec![Bounds::new(point(px(0.), px(25.)), size(px(20.), px(200.)))];
            state.overflow.y = Overflow::Scroll;
            state.active_item = Some(ScrollActiveItem {
                index: 0,
                ..Default::default()
            });
        }

        handle.scroll_to_active_item();

        assert_eq!(handle.offset().y, px(-25.));
    }

    #[test]
    fn long_press_shows_tooltip_until_touch_ends() {
        let (mut test_app, any_window, captured_active_tooltip) = create_tooltip_owner_test(None);
        let active_tooltip = captured_active_tooltip
            .borrow()
            .clone()
            .unwrap()
            .upgrade()
            .unwrap();
        let touch_id = TouchId(1);
        let touch_position = point(px(49.), px(10.));

        test_app
            .update_window(any_window, |_, window, cx| {
                window.dispatch_event(
                    TouchEvent {
                        id: touch_id,
                        phase: TouchPhase::Started,
                        position: touch_position,
                        predicted_position: None,
                        force: None,
                    }
                    .to_platform_input(),
                    cx,
                );
            })
            .unwrap();
        test_app
            .dispatcher
            .advance_clock(GestureTuning::default().long_press_duration + Duration::from_millis(1));
        test_app.run_until_parked();

        assert!(matches!(
            active_tooltip.borrow().as_ref(),
            Some(ActiveTooltip::Visible { .. })
        ));

        let moved_position = point(px(55.), px(10.));
        test_app
            .update_window(any_window, |_, window, cx| {
                window.dispatch_event(
                    TouchEvent {
                        id: touch_id,
                        phase: TouchPhase::Moved,
                        position: moved_position,
                        predicted_position: None,
                        force: None,
                    }
                    .to_platform_input(),
                    cx,
                );
                window.draw(cx).clear(cx);
            })
            .unwrap();
        assert!(matches!(
            active_tooltip.borrow().as_ref(),
            Some(ActiveTooltip::Visible { .. })
        ));

        test_app
            .update_window(any_window, |_, window, cx| {
                window.dispatch_event(
                    TouchEvent {
                        id: touch_id,
                        phase: TouchPhase::Ended,
                        position: moved_position,
                        predicted_position: None,
                        force: None,
                    }
                    .to_platform_input(),
                    cx,
                );
            })
            .unwrap();

        assert!(active_tooltip.borrow().is_none());
    }

    fn setup_tooltip_owner_test(
        show_delay_override: Option<Duration>,
    ) -> (
        TestAppContext,
        crate::AnyWindowHandle,
        CapturedActiveTooltip,
    ) {
        let (mut test_app, any_window, captured_active_tooltip) =
            create_tooltip_owner_test(show_delay_override);

        test_app
            .update_window(any_window, |_, window, cx| {
                window.dispatch_event(
                    MouseMoveEvent {
                        position: point(px(10.), px(10.)),
                        modifiers: Default::default(),
                        pressed_button: None,
                    }
                    .to_platform_input(),
                    cx,
                );
            })
            .unwrap();

        test_app
            .update_window(any_window, |_, window, cx| {
                window.draw(cx).clear(cx);
            })
            .unwrap();

        (test_app, any_window, captured_active_tooltip)
    }

    fn create_tooltip_owner_test(
        show_delay_override: Option<Duration>,
    ) -> (
        TestAppContext,
        crate::AnyWindowHandle,
        CapturedActiveTooltip,
    ) {
        let mut test_app = TestAppContext::single();
        let captured_active_tooltip: CapturedActiveTooltip = Rc::new(RefCell::new(None));
        let window = test_app.add_window({
            let captured_active_tooltip = captured_active_tooltip.clone();
            move |_, _| TooltipOwner {
                captured_active_tooltip,
                show_delay_override,
                target_top: px(0.),
                clip_height: None,
                hoverable: false,
            }
        });
        let any_window = window.into();

        test_app
            .update_window(any_window, |_, window, cx| {
                window.draw(cx).clear(cx);
            })
            .unwrap();

        (test_app, any_window, captured_active_tooltip)
    }

    #[test]
    fn tooltip_waiting_for_show_is_released_when_its_owner_disappears() {
        let (mut test_app, any_window, captured_active_tooltip) = setup_tooltip_owner_test(None);

        let weak_active_tooltip = captured_active_tooltip.borrow().clone().unwrap();
        let active_tooltip = weak_active_tooltip.upgrade().unwrap();
        assert!(matches!(
            active_tooltip.borrow().as_ref(),
            Some(ActiveTooltip::WaitingForShow { .. })
        ));

        test_app
            .update_window(any_window, |_, window, _| {
                window.remove_window();
            })
            .unwrap();
        test_app.run_until_parked();
        drop(active_tooltip);

        assert!(weak_active_tooltip.upgrade().is_none());
    }

    #[test]
    fn tooltip_respects_custom_show_delay() {
        let extra_delay = Duration::from_secs(1);
        let show_delay_override = DEFAULT_TOOLTIP_SHOW_DELAY + extra_delay;
        let (test_app, _any_window, captured_active_tooltip) =
            setup_tooltip_owner_test(Some(show_delay_override));

        let weak_active_tooltip = captured_active_tooltip.borrow().clone().unwrap();
        let active_tooltip = weak_active_tooltip.upgrade().unwrap();

        test_app
            .dispatcher
            .advance_clock(DEFAULT_TOOLTIP_SHOW_DELAY);
        test_app.run_until_parked();

        assert!(matches!(
            active_tooltip.borrow().as_ref(),
            Some(ActiveTooltip::WaitingForShow { .. })
        ));

        test_app.dispatcher.advance_clock(extra_delay);
        test_app.run_until_parked();

        assert!(matches!(
            active_tooltip.borrow().as_ref(),
            Some(ActiveTooltip::Visible { .. })
        ));
    }

    #[test]
    fn tooltip_is_released_when_its_owner_disappears() {
        let (mut test_app, any_window, captured_active_tooltip) = setup_tooltip_owner_test(None);

        let weak_active_tooltip = captured_active_tooltip.borrow().clone().unwrap();
        let active_tooltip = weak_active_tooltip.upgrade().unwrap();

        test_app
            .dispatcher
            .advance_clock(DEFAULT_TOOLTIP_SHOW_DELAY);
        test_app.run_until_parked();

        assert!(matches!(
            active_tooltip.borrow().as_ref(),
            Some(ActiveTooltip::Visible { .. })
        ));

        test_app
            .update_window(any_window, |_, window, _| {
                window.remove_window();
            })
            .unwrap();
        test_app.run_until_parked();
        drop(active_tooltip);

        assert!(weak_active_tooltip.upgrade().is_none());
    }

    #[test]
    fn tooltip_waiting_for_show_is_cancelled_by_scroll() {
        let (mut test_app, any_window, captured_active_tooltip) = setup_tooltip_owner_test(None);

        let weak_active_tooltip = captured_active_tooltip.borrow().clone().unwrap();
        let active_tooltip = weak_active_tooltip.upgrade().unwrap();
        assert!(matches!(
            active_tooltip.borrow().as_ref(),
            Some(ActiveTooltip::WaitingForShow { .. })
        ));

        test_app
            .update_window(any_window, |_, window, cx| {
                window.dispatch_event(
                    ScrollEvent {
                        position: point(px(10.), px(10.)),
                        delta: ScrollDelta::Lines(point(0., -1.)),
                        ..Default::default()
                    }
                    .to_platform_input(),
                    cx,
                );
            })
            .unwrap();

        assert!(active_tooltip.borrow().is_none());

        test_app
            .dispatcher
            .advance_clock(DEFAULT_TOOLTIP_SHOW_DELAY);
        test_app.run_until_parked();

        assert!(active_tooltip.borrow().is_none());
    }

    #[test]
    fn tooltip_hides_when_parent_clips_the_pointer() {
        let (mut test_app, any_window, captured_active_tooltip) = setup_tooltip_owner_test(None);
        test_app
            .dispatcher
            .advance_clock(DEFAULT_TOOLTIP_SHOW_DELAY);
        test_app.run_until_parked();

        let active_tooltip = captured_active_tooltip
            .borrow()
            .as_ref()
            .unwrap()
            .upgrade()
            .unwrap();
        assert!(matches!(
            active_tooltip.borrow().as_ref(),
            Some(ActiveTooltip::Visible { .. })
        ));

        test_app
            .update_window(any_window, |root_view, window, cx| {
                root_view
                    .downcast::<TooltipOwner>()
                    .unwrap()
                    .update(cx, |owner, _| owner.clip_height = Some(px(5.)));
                window.draw(cx).clear(cx);
            })
            .unwrap();
        assert!(active_tooltip.borrow().is_none());
    }

    #[test]
    fn pending_hoverable_tooltip_does_not_show_after_target_moves() {
        let (mut test_app, any_window, captured_active_tooltip) = create_tooltip_owner_test(None);
        test_app
            .update_window(any_window, |root_view, window, cx| {
                root_view
                    .downcast::<TooltipOwner>()
                    .unwrap()
                    .update(cx, |owner, _| owner.hoverable = true);
                window.draw(cx).clear(cx);
                window.simulate_mouse_move(point(px(10.), px(10.)), cx);
            })
            .unwrap();
        let weak_active_tooltip = captured_active_tooltip.borrow().clone().unwrap();
        let active_tooltip = weak_active_tooltip.upgrade().unwrap();
        assert!(matches!(
            active_tooltip.borrow().as_ref(),
            Some(ActiveTooltip::WaitingForShow { .. })
        ));

        test_app
            .update_window(any_window, |root_view, window, cx| {
                root_view
                    .downcast::<TooltipOwner>()
                    .unwrap()
                    .update(cx, |owner, _| owner.target_top = px(100.));
                window.draw(cx).clear(cx);
            })
            .unwrap();
        test_app
            .dispatcher
            .advance_clock(DEFAULT_TOOLTIP_SHOW_DELAY);
        test_app.run_until_parked();
        test_app
            .update_window(any_window, |_, window, cx| window.draw(cx).clear(cx))
            .unwrap();
        assert!(active_tooltip.borrow().is_none());
    }

    #[test]
    fn tooltip_hides_after_mouse_leaves_origin() {
        let (mut test_app, any_window, captured_active_tooltip) = setup_tooltip_owner_test(None);

        let weak_active_tooltip = captured_active_tooltip.borrow().clone().unwrap();
        let active_tooltip = weak_active_tooltip.upgrade().unwrap();

        test_app
            .dispatcher
            .advance_clock(DEFAULT_TOOLTIP_SHOW_DELAY);
        test_app.run_until_parked();

        assert!(matches!(
            active_tooltip.borrow().as_ref(),
            Some(ActiveTooltip::Visible { .. })
        ));

        test_app
            .update_window(any_window, |_, window, cx| {
                window.dispatch_event(
                    MouseMoveEvent {
                        position: point(px(75.), px(75.)),
                        modifiers: Default::default(),
                        pressed_button: None,
                    }
                    .to_platform_input(),
                    cx,
                );
            })
            .unwrap();

        assert!(active_tooltip.borrow().is_none());
    }

    struct MouseDownOutOwner {
        mouse_down_out_count: Rc<RefCell<usize>>,
    }

    impl Render for MouseDownOutOwner {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            let mouse_down_out_count = self.mouse_down_out_count.clone();
            div()
                .size_full()
                .child(div().id("target").w(px(50.)).h(px(50.)).on_mouse_down_out(
                    move |_, _, _| {
                        *mouse_down_out_count.borrow_mut() += 1;
                    },
                ))
        }
    }

    #[test]
    fn mouse_down_out_is_suppressed_while_window_prompt_is_active() {
        let mut test_app = TestAppContext::single();
        let mouse_down_out_count = Rc::new(RefCell::new(0));
        let window = test_app.add_window({
            let mouse_down_out_count = mouse_down_out_count.clone();
            move |_, _| MouseDownOutOwner {
                mouse_down_out_count,
            }
        });
        let any_window: AnyWindowHandle = window.into();

        fn dispatch_mouse_down_outside_target(
            test_app: &mut TestAppContext,
            any_window: AnyWindowHandle,
        ) {
            test_app
                .update_window(any_window, |_, window, cx| {
                    window.dispatch_event(
                        MouseDownEvent {
                            position: point(px(75.), px(75.)),
                            button: MouseButton::Left,
                            modifiers: Default::default(),
                            click_count: 1,
                            first_mouse: false,
                        }
                        .to_platform_input(),
                        cx,
                    );
                })
                .unwrap();
        }

        test_app
            .update_window(any_window, |_, window, cx| {
                window.draw(cx).clear(cx);
            })
            .unwrap();

        dispatch_mouse_down_outside_target(&mut test_app, any_window);
        assert_eq!(
            *mouse_down_out_count.borrow(),
            1,
            "mouse down outside the element should fire mouse-down-out listeners"
        );

        test_app
            .update_window(any_window, |_, window, cx| {
                cx.set_prompt_builder(crate::fallback_prompt_renderer);
                let _receiver =
                    window.prompt(crate::PromptLevel::Warning, "message", None, &["Ok"], cx);
                assert!(window.has_active_prompt());
                window.draw(cx).clear(cx);
            })
            .unwrap();

        dispatch_mouse_down_outside_target(&mut test_app, any_window);
        assert_eq!(
            *mouse_down_out_count.borrow(),
            1,
            "mouse down over an active prompt should not fire mouse-down-out listeners"
        );
    }

    #[test]
    fn touch_tap_out_fires_once_after_release() {
        let mut test_app = TestAppContext::single();
        let mouse_down_out_count = Rc::new(RefCell::new(0));
        let window = test_app.add_window({
            let mouse_down_out_count = mouse_down_out_count.clone();
            move |_, _| MouseDownOutOwner {
                mouse_down_out_count,
            }
        });
        let any_window: AnyWindowHandle = window.into();

        test_app
            .update_window(any_window, |_, window, cx| {
                window.draw(cx).clear(cx);
                let started = TouchEvent {
                    id: TouchId(1),
                    phase: TouchPhase::Started,
                    position: point(px(75.), px(75.)),
                    force: None,
                    predicted_position: None,
                };
                window.dispatch_event(started.clone().to_platform_input(), cx);
                assert_eq!(*mouse_down_out_count.borrow(), 0);
                window.dispatch_event(
                    TouchEvent {
                        phase: TouchPhase::Ended,
                        ..started
                    }
                    .to_platform_input(),
                    cx,
                );
            })
            .unwrap();

        assert_eq!(
            *mouse_down_out_count.borrow(),
            1,
            "a touch tap outside the element should use mouse-down-out listeners"
        );
    }

    #[crate::test]
    fn touch_pan_and_cancel_do_not_fire_mouse_down_out(cx: &mut TestAppContext) {
        let mouse_down_out_count = Rc::new(RefCell::new(0));
        let window = cx.add_window({
            let mouse_down_out_count = mouse_down_out_count.clone();
            move |_, _| MouseDownOutOwner {
                mouse_down_out_count,
            }
        });
        cx.update_window(window.into(), |_, window, cx| {
            window.draw(cx).clear(cx);
            for (id, samples) in [
                (
                    TouchId(1),
                    [
                        (TouchPhase::Started, 100.),
                        (TouchPhase::Moved, 75.),
                        (TouchPhase::Ended, 75.),
                    ],
                ),
                (
                    TouchId(2),
                    [
                        (TouchPhase::Started, 100.),
                        (TouchPhase::Moved, 100.),
                        (TouchPhase::Cancelled, 100.),
                    ],
                ),
            ] {
                for (phase, vertical_position) in samples {
                    window.dispatch_event(
                        TouchEvent {
                            id,
                            phase,
                            position: point(px(75.), px(vertical_position)),
                            predicted_position: None,
                            force: None,
                        }
                        .to_platform_input(),
                        cx,
                    );
                }
            }
        })
        .unwrap();
        assert_eq!(*mouse_down_out_count.borrow(), 0);
    }

    #[test]
    fn test_accessibility_id_builder_writes_author_id() {
        let mut element = div()
            .id("buffer-font-size")
            .accessibility_id("settings.buffer-font-size");
        let mut node = accesskit::Node::new(accesskit::Role::SpinButton);

        element.interactivity().write_a11y_info(&mut node);

        assert_eq!(node.author_id(), Some("settings.buffer-font-size"));
    }

    #[test]
    fn test_write_a11y_info_string_and_numeric_properties() {
        let mut interactivity = Interactivity::default();
        interactivity.aria.author_id = Some("settings.buffer-font-size".into());
        interactivity.aria.label = Some("Buffer Font Size".into());
        interactivity.aria.value = Some("15".into());
        interactivity.aria.placeholder = Some("Search".into());
        interactivity.aria.numeric_value = Some(15.0);
        interactivity.aria.min_numeric_value = Some(6.0);
        interactivity.aria.max_numeric_value = Some(72.0);
        interactivity.aria.numeric_value_step = Some(1.0);

        let mut node = accesskit::Node::new(accesskit::Role::SpinButton);
        interactivity.write_a11y_info(&mut node);

        assert_eq!(node.author_id(), Some("settings.buffer-font-size"));
        assert_eq!(node.label(), Some("Buffer Font Size"));
        assert_eq!(node.value(), Some("15"));
        assert_eq!(node.placeholder(), Some("Search"));
        assert_eq!(node.numeric_value(), Some(15.0));
        assert_eq!(node.min_numeric_value(), Some(6.0));
        assert_eq!(node.max_numeric_value(), Some(72.0));
        assert_eq!(node.numeric_value_step(), Some(1.0));
    }

    /// Two focusable, clickable elements ("a" and "b") used to exercise the
    /// Enter/Space -> synthesized click press/release pairing.
    struct KeyboardActivationTest {
        focus_a: FocusHandle,
        focus_b: FocusHandle,
        clicks: Rc<RefCell<Vec<&'static str>>>,
    }

    impl Render for KeyboardActivationTest {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            let clicks_a = self.clicks.clone();
            let clicks_b = self.clicks.clone();
            div()
                .size_full()
                .child(
                    div()
                        .id("a")
                        .w(px(50.))
                        .h(px(50.))
                        .track_focus(&self.focus_a)
                        .on_click(move |_, _, _| clicks_a.borrow_mut().push("a")),
                )
                .child(
                    div()
                        .id("b")
                        .w(px(50.))
                        .h(px(50.))
                        .track_focus(&self.focus_b)
                        .on_click(move |_, _, _| clicks_b.borrow_mut().push("b")),
                )
        }
    }

    fn setup_keyboard_activation_test() -> (
        TestAppContext,
        AnyWindowHandle,
        Rc<RefCell<Vec<&'static str>>>,
        FocusHandle,
        FocusHandle,
    ) {
        let mut cx = TestAppContext::single();
        let (focus_a, focus_b) = cx.update(|cx| (cx.focus_handle(), cx.focus_handle()));
        let clicks: Rc<RefCell<Vec<&'static str>>> = Rc::new(RefCell::new(Vec::new()));
        let window = cx.add_window({
            let focus_a = focus_a.clone();
            let focus_b = focus_b.clone();
            let clicks = clicks.clone();
            move |_, _| KeyboardActivationTest {
                focus_a,
                focus_b,
                clicks,
            }
        });
        (cx, window.into(), clicks, focus_a, focus_b)
    }

    /// Move focus to `handle`, flush effects, then paint so the newly focused
    /// element registers its key handlers for the next dispatched event.
    fn focus_and_draw(cx: &mut TestAppContext, window: AnyWindowHandle, handle: &FocusHandle) {
        cx.update_window(window, |_, window, cx| window.focus(handle, cx))
            .unwrap();
        cx.run_until_parked();
        cx.update_window(window, |_, window, cx| {
            window.draw(cx).clear(cx);
        })
        .unwrap();
    }

    fn key_down(cx: &mut TestAppContext, window: AnyWindowHandle, key: &str) {
        let os = cx.read(|cx| cx.platform_info().os);
        let keystroke = Keystroke::parse_with_os(key, os).unwrap();
        cx.update_window(window, |_, window, cx| {
            window.dispatch_event(
                KeyDownEvent {
                    keystroke,
                    is_held: false,
                    prefer_character_input: false,
                }
                .to_platform_input(),
                cx,
            );
        })
        .unwrap();
    }

    fn key_up(cx: &mut TestAppContext, window: AnyWindowHandle, key: &str) {
        let os = cx.read(|cx| cx.platform_info().os);
        let keystroke = Keystroke::parse_with_os(key, os).unwrap();
        cx.update_window(window, |_, window, cx| {
            window.dispatch_event(KeyUpEvent { keystroke }.to_platform_input(), cx);
        })
        .unwrap();
    }

    /// Pressing and releasing Enter on the same focused element fires a click.
    #[test]
    fn keyboard_activation_fires_click_on_same_element() {
        let (mut cx, window, clicks, focus_a, _focus_b) = setup_keyboard_activation_test();

        focus_and_draw(&mut cx, window, &focus_a);
        key_down(&mut cx, window, "enter");
        key_up(&mut cx, window, "enter");

        assert_eq!(*clicks.borrow(), vec!["a"]);
    }

    /// A key-down whose key-up lands on a *different* element (because focus
    /// moved in between) must not leak a synthesized click onto the newly
    /// focused element. This is the core regression: previously the key-up
    /// handler fired unconditionally on whatever was focused at key-up time.
    #[test]
    fn keyboard_activation_does_not_leak_across_focus_change() {
        let (mut cx, window, clicks, focus_a, focus_b) = setup_keyboard_activation_test();

        // Enter pressed while "a" is focused...
        focus_and_draw(&mut cx, window, &focus_a);
        key_down(&mut cx, window, "enter");

        // ...focus moves to "b" before the release (as a confirm action would)...
        focus_and_draw(&mut cx, window, &focus_b);
        key_up(&mut cx, window, "enter");

        // ...so neither element is clicked: "a" never saw the up, and "b"
        // never saw the down.
        assert!(clicks.borrow().is_empty(), "clicks: {:?}", clicks.borrow());
    }

    /// A keydown whose flag is left pending because focus moved away before
    /// the keyup must not fire a click when focus later *returns* to the same
    /// element (the menu trigger reopening case). The stamped focus generation
    /// no longer matches, so the stale pending state is ignored.
    #[test]
    fn keyboard_activation_does_not_leak_when_focus_returns() {
        let (mut cx, window, clicks, focus_a, focus_b) = setup_keyboard_activation_test();

        // Enter pressed on "a"...
        focus_and_draw(&mut cx, window, &focus_a);
        key_down(&mut cx, window, "enter");

        // ...focus leaves "a" before its keyup (so the pending state is never
        // consumed), then comes back to "a"...
        focus_and_draw(&mut cx, window, &focus_b);
        focus_and_draw(&mut cx, window, &focus_a);
        key_up(&mut cx, window, "enter");

        // ...and the now-stale pending keydown must not fire a click.
        assert!(clicks.borrow().is_empty(), "clicks: {:?}", clicks.borrow());
    }

    /// A non-activation key *released* during the press must cancel the pending
    /// activation. For the sequence escape-down, space-down, escape-up,
    /// space-up the space forms a clean down/up pair, but the intervening
    /// escape-up means this isn't a plain space activation, so no click fires.
    #[test]
    fn keyboard_activation_cleared_by_intervening_key_release() {
        let (mut cx, window, clicks, focus_a, _focus_b) = setup_keyboard_activation_test();

        focus_and_draw(&mut cx, window, &focus_a);
        key_down(&mut cx, window, "escape");
        key_down(&mut cx, window, "space");
        key_up(&mut cx, window, "escape");
        key_up(&mut cx, window, "space");

        assert!(clicks.borrow().is_empty(), "clicks: {:?}", clicks.borrow());
    }

    /// The flag is a single activation marker, not keyed by which activation
    /// key was used, so a Space down paired with an Enter up on the same
    /// element still fires a click.
    #[test]
    fn keyboard_activation_does_not_distinguish_space_and_enter() {
        let (mut cx, window, clicks, focus_a, _focus_b) = setup_keyboard_activation_test();

        focus_and_draw(&mut cx, window, &focus_a);
        key_down(&mut cx, window, "space");
        key_up(&mut cx, window, "enter");

        assert_eq!(*clicks.borrow(), vec!["a"]);
    }

    /// A non-activation key pressed between the activation down and up clears
    /// the pending flag, suppressing the click.
    #[test]
    fn keyboard_activation_cleared_by_intervening_keydown() {
        let (mut cx, window, clicks, focus_a, _focus_b) = setup_keyboard_activation_test();

        focus_and_draw(&mut cx, window, &focus_a);
        key_down(&mut cx, window, "enter");
        key_down(&mut cx, window, "a");
        key_up(&mut cx, window, "enter");

        assert!(clicks.borrow().is_empty(), "clicks: {:?}", clicks.borrow());
    }

    /// A modified Enter (e.g. cmd-enter) is not treated as an activation key,
    /// so it neither sets the pending flag nor fires a click on release.
    #[test]
    fn keyboard_activation_ignores_modified_keys() {
        let (mut cx, window, clicks, focus_a, _focus_b) = setup_keyboard_activation_test();

        focus_and_draw(&mut cx, window, &focus_a);
        key_down(&mut cx, window, "cmd-enter");
        key_up(&mut cx, window, "cmd-enter");

        assert!(clicks.borrow().is_empty(), "clicks: {:?}", clicks.borrow());
    }

    /// Two sibling tab groups, each a focusable container that is *not* itself a
    /// tab stop and holds a single tab stop. Mirrors how the title bar and
    /// status bar expose their controls as ARIA toolbars.
    struct TabGroupFocus {
        group_a: FocusHandle,
        item_a: FocusHandle,
        group_b: FocusHandle,
        item_b: FocusHandle,
    }

    impl Render for TabGroupFocus {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            fn group(container: &FocusHandle, item: &FocusHandle) -> Div {
                div()
                    .track_focus(container)
                    .tab_group()
                    .child(div().track_focus(item))
            }
            div()
                .child(group(&self.group_a, &self.item_a))
                .child(group(&self.group_b, &self.item_b))
        }
    }

    /// Focusing a tab-group container and pressing Tab (`focus_next`) must move
    /// focus to the first tab stop *inside that container*, as documented on
    /// [`InteractiveElement::tab_stop`].
    #[test]
    fn focus_next_from_tab_group_container_enters_that_group() {
        let mut cx = TestAppContext::single();
        let (group_a, item_a, group_b, item_b) = cx.update(|cx| {
            (
                cx.focus_handle(),
                cx.focus_handle().tab_stop(true),
                cx.focus_handle(),
                cx.focus_handle().tab_stop(true),
            )
        });
        let window: AnyWindowHandle = cx
            .add_window({
                let (group_a, item_a, group_b, item_b) =
                    (group_a, item_a, group_b.clone(), item_b.clone());
                move |_, _| TabGroupFocus {
                    group_a,
                    item_a,
                    group_b,
                    item_b,
                }
            })
            .into();
        cx.update_window(window, |_, window, cx| window.draw(cx).clear(cx))
            .unwrap();

        // Focus the *second* group's container, then advance like Tab would.
        let focused = cx
            .update_window(window, |_, window, cx| {
                window.focus(&group_b, cx);
                window.focus_next(cx);
                window.focused(cx).map(|handle| handle.id)
            })
            .unwrap();

        assert_eq!(focused, Some(item_b.id));
    }

    #[gpui::test]
    fn test_fractional_padding_does_not_make_a_fitting_container_scrollable(
        cx: &mut TestAppContext,
    ) {
        struct PaddedContainer {
            scroll_handle: ScrollHandle,
        }

        impl Render for PaddedContainer {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut Context<Self>,
            ) -> impl IntoElement {
                // 4.25px of padding snaps to 4px in layout, so a 42px child
                // fits the 50px box exactly.
                div().size_full().child(
                    div()
                        .id("container")
                        .h(px(50.))
                        .w(px(100.))
                        .py(px(4.25))
                        .overflow_y_scroll()
                        .track_scroll(&self.scroll_handle)
                        .child(div().w_full().h(px(42.))),
                )
            }
        }

        let scroll_handle = ScrollHandle::new();
        let window: AnyWindowHandle = cx
            .add_window({
                let scroll_handle = scroll_handle.clone();
                move |_, _| PaddedContainer { scroll_handle }
            })
            .into();
        cx.update_window(window, |_, window, cx| window.draw(cx).clear(cx))
            .unwrap();

        assert_eq!(scroll_handle.max_offset().y, px(0.));
    }

    /// Astryx patch R79: a wheel's notch glides on the clock to where it would have jumped,
    /// moving on every frame; an element that counts notches still sees it once; a pointer's
    /// pixels move the scroller in the same event, as before.
    #[gpui::test]
    fn a_wheel_notch_glides_to_where_it_would_have_jumped(cx: &mut TestAppContext) {
        use crate::{
            Context, IntoElement, Modifiers, ParentElement as _, PlatformInput, Render,
            ScrollDelta, ScrollEvent, ScrollHandle, ScrollSource, Styled as _, TouchPhase, Window,
            point, px,
        };
        use std::{cell::Cell, rc::Rc, time::Duration};

        struct Tall {
            scroll_handle: ScrollHandle,
            notches: Rc<Cell<usize>>,
        }

        impl Render for Tall {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let notches = self.notches.clone();
                div()
                    .id("scroller")
                    .size(px(100.))
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll_handle)
                    .child(div().id("content").w_full().h(px(1000.)).on_scroll(
                        move |event, _, _| {
                            if event.source == ScrollSource::Wheel {
                                notches.set(notches.get() + 1);
                            }
                        },
                    ))
            }
        }

        let scroll_handle = ScrollHandle::new();
        let notches = Rc::new(Cell::new(0));
        let window: AnyWindowHandle = cx
            .add_window({
                let scroll_handle = scroll_handle.clone();
                let notches = notches.clone();
                move |_, _| Tall {
                    scroll_handle,
                    notches,
                }
            })
            .into();
        let scroll = |cx: &mut TestAppContext, dy: f32, source: ScrollSource| {
            cx.update_window(window, |_, window, cx| {
                window.draw(cx).clear(cx);
                window.dispatch_event(
                    PlatformInput::Scroll(ScrollEvent {
                        position: point(px(50.), px(50.)),
                        delta: ScrollDelta::Pixels(point(px(0.), px(dy))),
                        modifiers: Modifiers::default(),
                        touch_phase: TouchPhase::Moved,
                        source,
                    }),
                    cx,
                );
            })
            .unwrap();
        };
        let frame = |cx: &mut TestAppContext| {
            cx.background_executor
                .advance_clock(Duration::from_millis(5));
            cx.update_window(window, |_, window, cx| window.draw(cx).clear(cx))
                .unwrap();
            scroll_handle.offset().y
        };

        scroll(cx, -100., ScrollSource::Wheel);
        assert_eq!(
            scroll_handle.offset().y,
            px(0.),
            "a notch glides, from the next frame"
        );
        assert_eq!(notches.get(), 1);
        let mut last = px(0.);
        let mut frames = 0;
        while last != px(-100.) {
            let offset = frame(cx);
            assert!(
                offset < last,
                "it moves on every frame: {offset:?} after {last:?}"
            );
            assert!(
                last - offset <= px(25.),
                "a quarter of a notch at most a frame"
            );
            last = offset;
            frames += 1;
            assert!(frames <= 31, "it reaches its target in 150 ms");
        }
        assert!(frames >= 29, "{frames} frames");
        assert_eq!(frame(cx), px(-100.), "it rests where the jump would have");

        // A pointer's pixels (a trackpad) move it at once.
        scroll(cx, -40., ScrollSource::Pointer);
        assert_eq!(scroll_handle.offset().y, px(-140.));
        assert_eq!(notches.get(), 1);
    }

    /// Astryx patch R79: notches latch to the scroller their glide started in: one that comes
    /// while the pointer is over a nested scroller still extends the outer glide.
    #[gpui::test]
    fn a_glide_keeps_its_scroller_when_the_pointer_moves_onto_a_nested_one(
        cx: &mut TestAppContext,
    ) {
        use crate::{
            Context, IntoElement, Modifiers, ParentElement as _, PlatformInput, Render,
            ScrollDelta, ScrollEvent, ScrollHandle, ScrollSource, Styled as _, TouchPhase, Window,
            point, px,
        };
        use std::time::Duration;

        struct Nested {
            outer: ScrollHandle,
            inner: ScrollHandle,
        }

        impl Render for Nested {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div()
                    .id("outer")
                    .size(px(200.))
                    .overflow_y_scroll()
                    .track_scroll(&self.outer)
                    .child(
                        div()
                            .id("inner")
                            .w_full()
                            .h(px(100.))
                            .overflow_y_scroll()
                            .track_scroll(&self.inner)
                            .child(div().w_full().h(px(1000.))),
                    )
                    .child(div().w_full().h(px(2000.)))
            }
        }

        let outer = ScrollHandle::new();
        let inner = ScrollHandle::new();
        let window: AnyWindowHandle = cx
            .add_window({
                let (outer, inner) = (outer.clone(), inner.clone());
                move |_, _| Nested { outer, inner }
            })
            .into();
        let notch = |cx: &mut TestAppContext, y: f32| {
            cx.update_window(window, |_, window, cx| {
                window.draw(cx).clear(cx);
                window.dispatch_event(
                    PlatformInput::Scroll(ScrollEvent {
                        position: point(px(50.), px(y)),
                        delta: ScrollDelta::Pixels(point(px(0.), px(-100.))),
                        modifiers: Modifiers::default(),
                        touch_phase: TouchPhase::Moved,
                        source: ScrollSource::Wheel,
                    }),
                    cx,
                );
            })
            .unwrap();
        };
        let frames = |cx: &mut TestAppContext, count: usize| {
            for _ in 0..count {
                cx.background_executor
                    .advance_clock(Duration::from_millis(5));
                cx.update_window(window, |_, window, cx| window.draw(cx).clear(cx))
                    .unwrap();
            }
        };

        // Below the inner scroller: the outer one glides.
        notch(cx, 150.);
        frames(cx, 12);
        // The inner scroller (100 px tall, moved up with the outer content) is under y = 20.
        let moved = outer.offset().y;
        assert!(moved < px(0.) && moved > px(-80.), "{moved:?}");
        // The next notch, 60 ms later, over the inner scroller: still the outer glide's.
        notch(cx, 20.);
        frames(cx, 40);
        assert_eq!(outer.offset().y, px(-200.));
        assert_eq!(inner.offset().y, px(0.), "the nested scroller never moved");
    }

    /// Astryx patch R79: a notch over a nested scroller that cannot use it (it has no range, or
    /// it is at its end) goes on to the parent at once, glide or not, as a jump did.
    #[gpui::test]
    fn a_notch_a_nested_scroller_cannot_use_goes_to_the_parent(cx: &mut TestAppContext) {
        use crate::{
            Context, IntoElement, Modifiers, ParentElement as _, PlatformInput, Render,
            ScrollDelta, ScrollEvent, ScrollHandle, ScrollSource, Styled as _, TouchPhase, Window,
            point, px,
        };
        use std::time::Duration;

        struct Nested {
            outer: ScrollHandle,
            inner: ScrollHandle,
            inner_content: f32,
        }

        impl Render for Nested {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div()
                    .id("outer")
                    .size(px(200.))
                    .overflow_y_scroll()
                    .track_scroll(&self.outer)
                    .child(
                        div()
                            .id("inner")
                            .w_full()
                            .h(px(150.))
                            .overflow_y_scroll()
                            .track_scroll(&self.inner)
                            .child(div().w_full().h(px(self.inner_content))),
                    )
                    .child(div().w_full().h(px(3000.)))
            }
        }

        for inner_content in [100., 250.] {
            let outer = ScrollHandle::new();
            let inner = ScrollHandle::new();
            let window: AnyWindowHandle = cx
                .add_window({
                    let (outer, inner) = (outer.clone(), inner.clone());
                    move |_, _| Nested {
                        outer,
                        inner,
                        inner_content,
                    }
                })
                .into();
            let notch = |cx: &mut TestAppContext| {
                cx.update_window(window, |_, window, cx| {
                    window.draw(cx).clear(cx);
                    window.dispatch_event(
                        PlatformInput::Scroll(ScrollEvent {
                            position: point(px(50.), px(10.)),
                            delta: ScrollDelta::Pixels(point(px(0.), px(-100.))),
                            modifiers: Modifiers::default(),
                            touch_phase: TouchPhase::Moved,
                            source: ScrollSource::Wheel,
                        }),
                        cx,
                    );
                })
                .unwrap();
            };
            let frames = |cx: &mut TestAppContext, count: usize| {
                for _ in 0..count {
                    cx.background_executor
                        .advance_clock(Duration::from_millis(5));
                    cx.update_window(window, |_, window, cx| window.draw(cx).clear(cx))
                        .unwrap();
                }
            };
            // Notches 10 ms apart over the inner scroller (the extent probe of LAM ASM's
            // wheel suite), the pointer kept at the top: the inner one takes what it can, the
            // parent the rest, as jumps did.
            for _ in 0..8 {
                notch(cx);
                frames(cx, 2);
            }
            frames(cx, 200);
            let inner_max = (inner_content - 150.).max(0.);
            assert_eq!(inner.offset().y, px(-inner_max), "inner {inner_content}");
            assert!(
                outer.offset().y <= px(-(800. - inner_max) + 1.),
                "the parent took the rest (inner {inner_content}): {:?}",
                outer.offset().y
            );
        }
    }

    /// Astryx patch R55: where Ctrl+wheel is the platform's zoom (a browser), a scroller
    /// leaves it alone and lets it through; elsewhere it scrolls as any wheel.
    #[gpui::test]
    fn a_ctrl_wheel_scrolls_nothing_where_it_zooms(cx: &mut TestAppContext) {
        use crate::{
            Context, IntoElement, Modifiers, ParentElement as _, PlatformInput, Render,
            ScrollDelta, ScrollEvent, ScrollHandle, ScrollSource, Styled as _, TouchPhase, Window,
            point, px,
        };

        struct Tall {
            scroll_handle: ScrollHandle,
        }

        impl Render for Tall {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div()
                    .id("scroller")
                    .size(px(100.))
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll_handle)
                    .child(div().w_full().h(px(1000.)))
            }
        }

        let scroll_handle = ScrollHandle::new();
        let window: AnyWindowHandle = cx
            .add_window({
                let scroll_handle = scroll_handle.clone();
                move |_, _| Tall { scroll_handle }
            })
            .into();
        // A wheel towards the content's end; whether anything took it.
        let wheel = |cx: &mut TestAppContext, control: bool| {
            cx.update_window(window, |_, window, cx| {
                window.draw(cx).clear(cx);
                let result = window.dispatch_event(
                    PlatformInput::Scroll(ScrollEvent {
                        position: point(px(50.), px(50.)),
                        delta: ScrollDelta::Pixels(point(px(0.), px(-40.))),
                        modifiers: Modifiers {
                            control,
                            ..Modifiers::default()
                        },
                        touch_phase: TouchPhase::Moved,
                        source: ScrollSource::Pointer,
                    }),
                    cx,
                );
                !result.propagate || result.default_prevented
            })
            .unwrap()
        };

        // A native platform: Ctrl+wheel is a wheel.
        assert!(wheel(cx, true));
        assert_eq!(scroll_handle.offset().y, px(-40.));

        cx.update_window(window, |_, window, _| {
            assert!(!window.ctrl_wheel_zooms());
            window.set_ctrl_wheel_zooms(true);
        })
        .unwrap();
        assert!(!wheel(cx, true), "nothing took it: the browser zooms");
        assert_eq!(scroll_handle.offset().y, px(-40.));
        assert!(wheel(cx, false));
        assert_eq!(scroll_handle.offset().y, px(-80.));
    }

    /// Astryx patch R79, Firefox's notches: Firefox's wheel as recorded (the lead's wheel
    /// driver, Firefox 161 on Windows, 2026-12-19: a notch of 102 px about every 60 ms, ten
    /// down and five up, at the times Firefox stamped them; then a busy page's coalesced
    /// events of two, eight, four, one and two notches) moves a scroller on every frame while
    /// the wheel turns, a quarter of a notch at most a frame, and rests where its jumps rest.
    /// As a pointer's pixels (what gpui_web made of them when a script had read the deltas
    /// first) it moved on a frame in ten, a whole notch at a time.
    #[gpui::test]
    fn firefoxs_recorded_notches_glide_and_rest_where_they_jump(cx: &mut TestAppContext) {
        use crate::{
            Context, IntoElement, Modifiers, ParentElement as _, PlatformInput, Render,
            ScrollDelta, ScrollEvent, ScrollHandle, ScrollSource, Styled as _, TouchPhase, Window,
            point, px,
        };
        use std::time::Duration;

        struct Tall {
            scroll_handle: ScrollHandle,
        }

        impl Render for Tall {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div()
                    .id("scroller")
                    .size(px(100.))
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll_handle)
                    .child(div().w_full().h(px(5000.)))
            }
        }

        // Each event's time (ms, Firefox's `timeStamp`) and `deltaY`.
        let notches: Vec<(u64, f32)> = [
            4917, 4980, 5041, 5105, 5167, 5214, 5276, 5338, 5401, 5464, 5526, 5589, 5635, 5697,
            5761,
        ]
        .into_iter()
        .enumerate()
        .map(|(index, time)| (time - 4917, if index < 10 { 102. } else { -102. }))
        .collect();
        let coalesced: Vec<(u64, f32)> = vec![
            (0, 204.),
            (94, 816.),
            (111, -408.),
            (137, -102.),
            (293, -204.),
        ];

        // The scroller's offset after each 5 ms frame (a 200 Hz display), the events
        // dispatched before the frame that follows them.
        let run = |cx: &mut TestAppContext, events: &[(u64, f32)], source: ScrollSource| {
            let scroll_handle = ScrollHandle::new();
            let window: AnyWindowHandle = cx
                .add_window({
                    let scroll_handle = scroll_handle.clone();
                    move |_, _| Tall { scroll_handle }
                })
                .into();
            let mut offsets = Vec::new();
            let mut next = 0;
            let mut now = 0;
            let end = events.last().map_or(0, |event| event.0) + 400;
            while now <= end {
                cx.update_window(window, |_, window, cx| {
                    window.draw(cx).clear(cx);
                    while let Some(&(time, delta_y)) = events.get(next)
                        && time <= now
                    {
                        window.dispatch_event(
                            PlatformInput::Scroll(ScrollEvent {
                                position: point(px(50.), px(50.)),
                                delta: ScrollDelta::Pixels(point(px(0.), px(-delta_y))),
                                modifiers: Modifiers::default(),
                                touch_phase: TouchPhase::Moved,
                                source,
                            }),
                            cx,
                        );
                        next += 1;
                    }
                })
                .unwrap();
                cx.background_executor
                    .advance_clock(Duration::from_millis(5));
                now += 5;
                cx.update_window(window, |_, window, cx| window.draw(cx).clear(cx))
                    .unwrap();
                offsets.push((now, -f32::from(scroll_handle.offset().y)));
            }
            offsets
        };
        // While the wheel turns: the share of frames that moved, and the largest step.
        let turning = |offsets: &[(u64, f32)], events: &[(u64, f32)]| {
            let last = events.last().map_or(0, |event| event.0);
            let steps: Vec<f32> = offsets
                .windows(2)
                .filter(|pair| pair[1].0 <= last + 5)
                .map(|pair| (pair[1].1 - pair[0].1).abs())
                .collect();
            let moved = steps.iter().filter(|step| **step >= 0.5).count();
            (
                moved as f32 / steps.len() as f32,
                steps.iter().copied().fold(0., f32::max),
            )
        };

        let glide = run(cx, &notches, ScrollSource::Wheel);
        let jumps = run(cx, &notches, ScrollSource::Pointer);
        assert_eq!(jumps.last().unwrap().1, 510.);
        assert_eq!(
            glide.last().unwrap().1,
            510.,
            "it rests where the jumps rest"
        );
        let (moved, largest) = turning(&glide, &notches);
        assert!(moved >= 0.9, "it moves on {moved} of the frames");
        assert!(largest <= 25.5 + 1e-3, "{largest} px in one frame");
        let (moved, largest) = turning(&jumps, &notches);
        assert!(moved < 0.15, "the jumps moved on {moved} of the frames");
        assert_eq!(largest, 102.);

        let glide = run(cx, &coalesced, ScrollSource::Wheel);
        let jumps = run(cx, &coalesced, ScrollSource::Pointer);
        assert_eq!(jumps.last().unwrap().1, 306.);
        assert_eq!(
            glide.last().unwrap().1,
            306.,
            "it rests where the jumps rest"
        );
    }

    #[gpui::test]
    fn test_scrolls_to_an_item_requested_before_the_first_frame(cx: &mut TestAppContext) {
        struct Strip {
            scroll_handle: ScrollHandle,
        }

        impl Render for Strip {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut Context<Self>,
            ) -> impl IntoElement {
                div().size_full().child(
                    div()
                        .id("strip")
                        .flex()
                        .h(px(20.))
                        .w(px(100.))
                        .overflow_x_scroll()
                        .track_scroll(&self.scroll_handle)
                        .children((0..5).map(|_| div().flex_none().w(px(40.)).h_full())),
                )
            }
        }

        // The handle has never been drawn, so it knows neither its element's
        // bounds nor that the element scrolls.
        let scroll_handle = ScrollHandle::new();
        scroll_handle.scroll_to_item(4);
        let window: AnyWindowHandle = cx
            .add_window({
                let scroll_handle = scroll_handle.clone();
                move |_, _| Strip { scroll_handle }
            })
            .into();
        cx.update_window(window, |_, window, cx| window.draw(cx).clear(cx))
            .unwrap();

        // Five 40px items in a 100px strip: the last one ends at 200px.
        assert_eq!(scroll_handle.offset().x, px(-100.));
    }

    struct ContentSizedGrid;

    impl Render for ContentSizedGrid {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            let widths = [px(100.), px(200.), px(50.)];
            div().size_full().child(
                div()
                    .w_full()
                    .grid()
                    .grid_cols_max_content(widths.len() as u16)
                    .children(widths.into_iter().enumerate().map(|(index, width)| {
                        div()
                            .debug_selector(move || format!("cell-{index}"))
                            .w(width)
                            .h(px(10.))
                    })),
            )
        }
    }

    /// Astryx patch R20: an inert subtree is out of the tab order and is no pointer target.
    #[gpui::test]
    fn inert_subtrees_leave_tab_order_and_pointer(cx: &mut TestAppContext) {
        use crate::{
            Context, FocusHandle, InteractiveElement as _, IntoElement, ParentElement as _, Render,
            StatefulInteractiveElement as _, Styled as _, Window, div, point, px,
        };
        use std::{cell::Cell, rc::Rc};

        struct Page {
            inert: bool,
            a: FocusHandle,
            b: FocusHandle,
            clicks: Rc<Cell<u32>>,
        }
        impl Render for Page {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let clicks = self.clicks.clone();
                div()
                    .size_full()
                    .child(div().id("a").track_focus(&self.a).tab_index(0).h(px(10.)))
                    .child(
                        div().inert(self.inert).child(
                            div()
                                .id("b")
                                .track_focus(&self.b)
                                .tab_index(0)
                                .h(px(10.))
                                .on_click(move |_, _, _| clicks.set(clicks.get() + 1)),
                        ),
                    )
            }
        }

        let clicks = Rc::new(Cell::new(0));
        let window = cx.add_window({
            let clicks = clicks.clone();
            move |_, cx| Page {
                inert: true,
                a: cx.focus_handle().tab_stop(true),
                b: cx.focus_handle().tab_stop(true),
                clicks,
            }
        });
        let cx = &mut crate::VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();
        let (a, b) = window
            .update(cx, |page, _, _| (page.a.clone(), page.b.clone()))
            .unwrap();

        cx.simulate_click(point(px(5.), px(15.)), crate::Modifiers::none());
        assert_eq!(clicks.get(), 0, "an inert element is no pointer target");
        cx.update(|window, cx| window.focus(&a, cx));
        cx.run_until_parked();
        cx.update(|window, cx| window.focus_next(cx));
        cx.run_until_parked();
        assert!(
            !cx.update(|window, _| b.is_focused(window)),
            "nor a tab stop"
        );

        window
            .update(cx, |page, _, cx| {
                page.inert = false;
                cx.notify();
            })
            .unwrap();
        cx.run_until_parked();
        cx.simulate_click(point(px(5.), px(15.)), crate::Modifiers::none());
        assert_eq!(clicks.get(), 1);
        cx.update(|window, cx| window.focus(&a, cx));
        cx.run_until_parked();
        cx.update(|window, cx| window.focus_next(cx));
        cx.run_until_parked();
        assert!(cx.update(|window, _| b.is_focused(window)));
    }

    #[gpui::test]
    fn grid_cols_max_content_sizes_columns_to_their_content(cx: &mut TestAppContext) {
        let window = cx.add_window(|_, _| ContentSizedGrid);
        cx.update_window(window.into(), |_, window, cx| window.draw(cx).clear(cx))
            .unwrap();

        let mut bounds = |selector: &'static str| {
            cx.update_window(window.into(), |_, window, _| {
                window.rendered_frame.debug_bounds.get(selector).copied()
            })
            .unwrap()
            .unwrap_or_else(|| panic!("{selector} was not rendered"))
        };

        assert_eq!(bounds("cell-0").origin.x, px(0.));
        assert_eq!(bounds("cell-1").origin.x, px(100.));
        assert_eq!(bounds("cell-2").origin.x, px(300.));
    }
}

/// Whether any sticky offset is set (Astryx patch R18).
fn is_sticky(sticky: &crate::EdgesRefinement<Option<Pixels>>) -> bool {
    matches!(sticky.top, Some(Some(_)))
        || matches!(sticky.bottom, Some(Some(_)))
        || matches!(sticky.left, Some(Some(_)))
        || matches!(sticky.right, Some(Some(_)))
}

/// How far a sticky element at `bounds` moves to keep its offsets inside `scrollport`,
/// as CSS `position: sticky`: a top (left) offset wins over a bottom (right) one, and it
/// never leaves `container`, its parent's box (Astryx patch R18).
pub(crate) fn sticky_delta(
    bounds: Bounds<Pixels>,
    sticky: &crate::EdgesRefinement<Option<Pixels>>,
    scrollport: Bounds<Pixels>,
    container: Option<Bounds<Pixels>>,
) -> Point<Pixels> {
    let zero = Pixels::ZERO;
    let axis = |start: Option<Pixels>,
                end: Option<Pixels>,
                lo: Pixels,
                hi: Pixels,
                port_lo: Pixels,
                port_hi: Pixels,
                box_lo: Option<Pixels>,
                box_hi: Option<Pixels>| {
        let mut d = zero;
        if let Some(offset) = start
            && lo < port_lo + offset
        {
            d = port_lo + offset - lo;
        } else if let Some(offset) = end
            && hi > port_hi - offset
        {
            d = port_hi - offset - hi;
        }
        if d > zero
            && let Some(box_hi) = box_hi
        {
            d = d.min((box_hi - hi).max(zero));
        } else if d < zero
            && let Some(box_lo) = box_lo
        {
            d = d.max((box_lo - lo).min(zero));
        }
        d
    };
    let flat = |e: Option<Option<Pixels>>| e.flatten();
    point(
        axis(
            flat(sticky.left),
            flat(sticky.right),
            bounds.left(),
            bounds.right(),
            scrollport.left(),
            scrollport.right(),
            container.map(|c| c.left()),
            container.map(|c| c.right()),
        ),
        axis(
            flat(sticky.top),
            flat(sticky.bottom),
            bounds.top(),
            bounds.bottom(),
            scrollport.top(),
            scrollport.bottom(),
            container.map(|c| c.top()),
            container.map(|c| c.bottom()),
        ),
    )
}

#[cfg(test)]
mod sticky_tests {
    use super::*;
    use crate::{EdgesRefinement, px, size};

    fn top(offset: f32) -> EdgesRefinement<Option<Pixels>> {
        EdgesRefinement {
            top: Some(Some(px(offset))),
            ..Default::default()
        }
    }

    #[test]
    fn a_sticky_top_stays_at_its_offset_within_its_parent() {
        let port = Bounds::new(point(px(0.), px(100.)), size(px(200.), px(300.)));
        let parent = Bounds::new(point(px(0.), px(-500.)), size(px(200.), px(1000.)));
        // Scrolled 40px above the port's top: it moves down to the port's edge.
        let el = Bounds::new(point(px(0.), px(60.)), size(px(200.), px(50.)));
        assert_eq!(
            sticky_delta(el, &top(0.), port, Some(parent)),
            point(px(0.), px(40.))
        );
        // Still below the edge: it stays.
        let el = Bounds::new(point(px(0.), px(150.)), size(px(200.), px(50.)));
        assert_eq!(
            sticky_delta(el, &top(0.), port, Some(parent)),
            point(px(0.), px(0.))
        );
        // Its parent ends: it leaves with it.
        let parent = Bounds::new(point(px(0.), px(0.)), size(px(200.), px(130.)));
        let el = Bounds::new(point(px(0.), px(60.)), size(px(200.), px(50.)));
        assert_eq!(
            sticky_delta(el, &top(0.), port, Some(parent)),
            point(px(0.), px(20.))
        );
    }
}

// Astryx patch R18 addition: a `StickyContainment::WhenScrollable` clip passes its sticky
// descendants to the scroller outside it while its content fits, and bounds them again from
// the first frame its content overflows. It clips their paint either way.
#[cfg(test)]
mod sticky_containment_tests {
    use std::{cell::Cell, rc::Rc};

    use crate::{
        Context, Hsla, InteractiveElement as _, IntoElement, ParentElement, Render, ScrollHandle,
        StatefulInteractiveElement as _, StickyContainment, Styled, TestAppContext,
        VisualTestContext, Window, div, hsla, point, px,
    };

    fn probe() -> Hsla {
        hsla(0.3, 0.8, 0.5, 1.)
    }

    /// A 200 px scroller holding 40 px of space, a 100 px scroller whose content (`content`
    /// px tall) starts with a 10 px header stuck 30 px below its scrollport's top, then
    /// 400 px more.
    struct Page {
        containment: StickyContainment,
        content: Rc<Cell<f32>>,
        outer: ScrollHandle,
    }

    impl Render for Page {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .id("outer")
                .w(px(200.))
                .h(px(200.))
                .overflow_y_scroll()
                .track_scroll(&self.outer)
                .child(div().h(px(40.)))
                .child(
                    div()
                        .id("inner")
                        .h(px(100.))
                        .overflow_y_scroll()
                        .sticky_containment(self.containment)
                        .child(
                            div()
                                .h(px(self.content.get()))
                                .child(div().sticky_top(px(30.)).h(px(10.)).bg(probe())),
                        ),
                )
                .child(div().h(px(400.)))
        }
    }

    /// Draws a frame and reads the header's top and the top and bottom of the clip it
    /// painted in.
    fn header(cx: &mut VisualTestContext) -> (f32, f32, f32) {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        let scale = cx.update(|window, _| window.scale_factor());
        let quads = cx.update(|window, _| window.painted_quads());
        let quad = quads
            .iter()
            .find(|quad| quad.background.as_solid() == Some(probe()))
            .expect("the header's quad");
        let mask = quad.content_mask.bounds;
        (
            quad.bounds.origin.y.0 / scale,
            mask.origin.y.0 / scale,
            mask.bottom_right().y.0 / scale,
        )
    }

    fn page(
        cx: &mut TestAppContext,
        containment: StickyContainment,
    ) -> (Rc<Cell<f32>>, ScrollHandle, &mut VisualTestContext) {
        let content = Rc::new(Cell::new(60.));
        let outer = ScrollHandle::new();
        let view = Page {
            containment,
            content: content.clone(),
            outer: outer.clone(),
        };
        let (_, cx): (_, &mut VisualTestContext) = cx.add_window_view(move |_, _| view);
        (content, outer, cx)
    }

    #[crate::test]
    fn a_fitting_scroller_passes_its_sticky_header_to_the_outer_one(cx: &mut TestAppContext) {
        let (content, outer, cx) = page(cx, StickyContainment::WhenScrollable);
        // At rest the header is 40 px down, already below the outer scrollport's 30 px
        // offset: it stays. It paints inside the inner box, which still clips.
        assert_eq!(header(cx), (40., 40., 140.));

        // Scrolled 20 px, the inner box starts at 20: the header sticks 30 px below the
        // outer scroller's top.
        outer.set_offset(point(px(0.), px(-20.)));
        assert_eq!(header(cx), (30., 20., 120.));

        // The inner content now overflows: from this very frame the inner scroller is the
        // header's scrollport again, 30 px below its top, and clips it.
        content.set(300.);
        assert_eq!(header(cx), (50., 20., 120.));

        // It fits again: the outer scroller takes the header back.
        content.set(60.);
        assert_eq!(header(cx), (30., 20., 120.));
    }

    #[crate::test]
    fn a_scroller_contains_its_sticky_header_by_default(cx: &mut TestAppContext) {
        let (_, outer, cx) = page(cx, StickyContainment::Always);
        // Any clip is the scrollport, as in R18: 30 px below the inner box's top.
        assert_eq!(header(cx), (70., 40., 140.));
        outer.set_offset(point(px(0.), px(-20.)));
        assert_eq!(header(cx), (50., 20., 120.));
        // Scrolled 60 px, the inner box starts at -20, partly above the page: its own box
        // is the scrollport, as a CSS scroll container's is, so the header sits 30 px below
        // its top (10), not below the visible part's (30); the clip it paints in is the
        // visible part.
        outer.set_offset(point(px(0.), px(-60.)));
        assert_eq!(header(cx), (10., 0., 80.));
    }
}
