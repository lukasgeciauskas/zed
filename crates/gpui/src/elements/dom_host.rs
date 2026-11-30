//! A box that hosts a DOM element on the web (Astryx patch R46).

use crate::{
    A11ySubtreeBuilder, App, Bounds, Div, Element, ElementId, GlobalElementId, InspectorElementId,
    InteractiveElement, Interactivity, LayoutId, Pixels, SharedString, Stateful,
    StatefulInteractiveElement, StyleRefinement, Styled, Window, div,
};

/// A box in the layout that shows, on the web, the DOM element the app registered under
/// `name` (`gpui_web::dom_host::register`), over the canvas at the box's bounds (Astryx
/// patch R46). It is for widgets that must be real DOM: Cloudflare Turnstile, the browser's
/// colour picker, a video the browser plays.
///
/// The DOM element moves with the box and is clipped with it (by its scrolling and clipping
/// ancestors); what the frame paints over the box after it (a popover, a dialog's
/// backdrop) cuts it away, so layers drawn above it stay above it; it hides while the box
/// isn't painted, without leaving the page (an iframe keeps its state). Style the box as
/// any `div`; it has no children. Give it a focus handle (`track_focus`) for the DOM
/// element to take part in the focus: focusing the handle focuses the DOM element, and the
/// DOM element taking the focus focuses the handle. Its accessibility node (a generic
/// container unless it is given a role) is where the DOM element joins the accessibility
/// tree.
///
/// Elsewhere it draws only what it is styled with; check [`Window::supports_dom_overlays`]
/// and show another path there.
#[track_caller]
pub fn dom_host(name: impl Into<SharedString>) -> DomHost {
    let name = name.into();
    DomHost {
        div: div().id(ElementId::Name(name.clone())),
        name,
    }
}

/// The element [`dom_host`] makes.
pub struct DomHost {
    name: SharedString,
    div: Stateful<Div>,
}

impl DomHost {
    /// The name the app registers the DOM element under.
    pub fn name(&self) -> &SharedString {
        &self.name
    }
}

impl Styled for DomHost {
    fn style(&mut self) -> &mut StyleRefinement {
        self.div.style()
    }
}

impl InteractiveElement for DomHost {
    fn interactivity(&mut self) -> &mut Interactivity {
        self.div.interactivity()
    }
}

impl StatefulInteractiveElement for DomHost {}

impl Element for DomHost {
    type RequestLayoutState = <Stateful<Div> as Element>::RequestLayoutState;
    type PrepaintState = <Stateful<Div> as Element>::PrepaintState;

    fn id(&self) -> Option<ElementId> {
        Element::id(&self.div)
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        Element::source_location(&self.div)
    }

    fn is_inert(&self) -> bool {
        Element::is_inert(&self.div)
    }

    fn is_aria_hidden(&self) -> bool {
        Element::is_aria_hidden(&self.div)
    }

    fn a11y_role(&self) -> Option<accesskit::Role> {
        // A node always, where the DOM element joins the accessibility tree.
        Element::a11y_role(&self.div).or(Some(accesskit::Role::GenericContainer))
    }

    fn write_a11y_info(&self, node: &mut accesskit::Node) {
        Element::write_a11y_info(&self.div, node);
    }

    fn a11y_synthetic_children(
        &mut self,
        prepaint: &mut Self::PrepaintState,
        builder: &mut A11ySubtreeBuilder,
    ) {
        Element::a11y_synthetic_children(&mut self.div, prepaint, builder);
    }

    fn request_layout(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        Element::request_layout(&mut self.div, id, inspector_id, window, cx)
    }

    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        Element::prepaint(
            &mut self.div,
            id,
            inspector_id,
            bounds,
            request_layout,
            window,
            cx,
        )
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
        Element::paint(
            &mut self.div,
            id,
            inspector_id,
            bounds,
            request_layout,
            prepaint,
            window,
            cx,
        );
        // After its own background: only what is painted later covers the DOM element.
        let focus = self.div.interactivity().tracked_focus_handle.clone();
        let a11y_node = id.map(|id| id.accesskit_node_id().0);
        window.paint_dom_host(bounds, self.name.clone(), focus.as_ref(), a11y_node);
    }
}
