//! The elements a frame painted, recorded for headless tools (Astryx patch R26): what an
//! agent reads instead of a screenshot to check a layout, a color or a text style.

use crate::{
    Background, Bounds, BoxShadow, Corners, Edges, ElementId, FontStyle, Hsla, Pixels,
    SharedString, Style, Window,
};

/// An element as the last frame painted it, from [`Window::painted_elements`].
#[derive(Clone, Debug)]
pub struct PaintedElement {
    /// The index in the same list of the element this one painted inside.
    pub parent: Option<usize>,
    /// What painted it: `"div"` (any styled element), `"text"`, `"img"` or `"svg"`.
    pub kind: &'static str,
    /// The element ids from the window's root to this element, each displayed.
    pub path: Vec<SharedString>,
    /// The element's debug selector, in debug builds.
    pub selector: Option<SharedString>,
    /// The role the element declares, as AccessKit names it.
    pub role: Option<SharedString>,
    /// The accessible name the element declares.
    pub label: Option<SharedString>,
    /// Its layout bounds in window pixels, before any transform.
    pub bounds: Bounds<Pixels>,
    /// The part of its bounds that is not clipped away.
    pub visible_bounds: Bounds<Pixels>,
    /// Its opacity times every ancestor's.
    pub opacity: f32,
    /// Its own opacity, when it sets one.
    pub layer_opacity: Option<f32>,
    /// Its solid background as painted (forced colors applied).
    pub background: Option<Hsla>,
    /// Whether its background is a gradient or a pattern.
    pub gradient: bool,
    /// Its border color as painted, where it has a border.
    pub border_color: Option<Hsla>,
    /// Its border widths.
    pub border_widths: Edges<Pixels>,
    /// Its corner radii.
    pub corner_radii: Corners<Pixels>,
    /// Its box shadows (none under forced colors).
    pub shadows: Vec<BoxShadow>,
    /// Its own blur filter.
    pub blur: Option<Pixels>,
    /// The blur of what is behind it (patch R2).
    pub backdrop_blur: Option<Pixels>,
    /// The text, for a text element.
    pub text: Option<SharedString>,
    /// What an `"svg"` draws (its path) or an `"img"` shows (its URI or path).
    pub source: Option<SharedString>,
    /// The text color as painted: a text element's first run, else the inherited color.
    pub text_color: Hsla,
    /// The text style it paints text in (its own or inherited).
    pub font_family: SharedString,
    /// The font size.
    pub font_size: Pixels,
    /// The font weight, 100 to 900.
    pub font_weight: f32,
    /// Whether the font is italic or oblique.
    pub italic: bool,
    /// The line height.
    pub line_height: Pixels,
    /// Whether the pointer is over it (an element with a hitbox).
    pub hovered: bool,
    /// Whether it is pressed.
    pub active: bool,
    /// Whether it holds the focus.
    pub focused: bool,
}

/// What [`Window`] keeps while it records painted elements.
#[derive(Default)]
pub(crate) struct PaintedElementRecorder {
    pub(crate) enabled: bool,
    pub(crate) stack: Vec<usize>,
    /// The kind and source the next styled element records: an image or an SVG paints
    /// through its `Interactivity`, which records it.
    pub(crate) next_kind: Option<(&'static str, Option<SharedString>)>,
}

impl Window {
    /// Records each element the next frames paint, for [`Self::painted_elements`].
    /// A recording frame costs more, so tools turn it on only when they read it.
    pub fn set_record_painted_elements(&mut self, record: bool) {
        self.painted_recorder.enabled = record;
    }

    /// The elements the last frame painted, in paint order (a parent before its
    /// children), while [`Self::set_record_painted_elements`] is on. Views reused from
    /// an earlier frame (`AnyView::cached`) are listed only when the frame redrew them:
    /// [`Self::refresh`] before the frame redraws everything.
    pub fn painted_elements(&self) -> &[PaintedElement] {
        &self.rendered_frame.painted_elements
    }

    pub(crate) fn records_painted_elements(&self) -> bool {
        self.painted_recorder.enabled
    }

    /// Names what the next styled element to record is (`"img"`, `"svg"`), or, with
    /// `None`, forgets a name no element took.
    pub(crate) fn name_next_painted_element(
        &mut self,
        kind: Option<(&'static str, Option<SharedString>)>,
    ) {
        if self.painted_recorder.enabled {
            self.painted_recorder.next_kind = kind;
        }
    }

    /// A record of an element painting `bounds` now, with what it inherits filled in.
    pub(crate) fn painted_element(
        &self,
        kind: &'static str,
        bounds: Bounds<Pixels>,
    ) -> PaintedElement {
        let text_style = self.text_style();
        let rem_size = self.rem_size();
        let font_size = text_style.font_size.to_pixels(rem_size);
        let forced = self.inherited_paint().forced;
        PaintedElement {
            parent: None,
            kind,
            path: self
                .element_id_stack
                .iter()
                .map(|id: &ElementId| SharedString::from(id.to_string()))
                .collect(),
            selector: None,
            role: None,
            label: None,
            bounds,
            // (Astryx patch R75: a kept view drawn for a moved replay paints a wider area
            // than shows; what shows of it is its reuse clip.)
            visible_bounds: match &self.reuse_clip {
                Some(clip) => bounds.intersect(&self.content_mask().intersect(clip).bounds),
                None => bounds.intersect(&self.content_mask().bounds),
            },
            opacity: self.element_opacity(),
            layer_opacity: None,
            background: None,
            gradient: false,
            border_color: None,
            border_widths: Edges::default(),
            corner_radii: Corners::default(),
            shadows: Vec::new(),
            blur: None,
            backdrop_blur: None,
            text: None,
            source: None,
            text_color: forced
                .as_ref()
                .map_or(text_style.color, |forced| forced.text(text_style.color)),
            font_family: text_style.font_family.clone(),
            font_size,
            font_weight: text_style.font_weight.0,
            italic: text_style.font_style != FontStyle::Normal,
            line_height: text_style.line_height.to_pixels(font_size.into(), rem_size),
            hovered: false,
            active: false,
            focused: false,
        }
    }

    /// Fills in what an element styled with `style` paints of its own.
    pub(crate) fn painted_style(&mut self, element: &mut PaintedElement, style: &Style) {
        if let Some((kind, source)) = self.painted_recorder.next_kind.take() {
            element.kind = kind;
            element.source = source;
        }
        let rem_size = self.rem_size();
        let forced = self.inherited_paint().forced;
        let background: Option<Background> = style.background.as_ref().map(|fill| match fill {
            crate::Fill::Color(background) => *background,
        });
        let painted = match &forced {
            Some(forced) => forced.own_background(background),
            None => background,
        };
        element.background = painted.and_then(|background| background.as_solid());
        element.gradient = painted.is_some_and(|background| background.as_solid().is_none());
        element.border_widths = style.border_widths.to_pixels(rem_size);
        // A gradient border counts as its first color (Astryx patch R88).
        let border_color = style
            .border_color
            .or_else(|| style.border_gradient.as_ref().map(|it| it.first_color()));
        element.border_color = match &forced {
            Some(forced) => forced.own_border(border_color),
            None => border_color,
        };
        element.corner_radii = style
            .corner_radii
            .to_pixels(rem_size)
            .clamp_radii_for_quad_size(element.bounds.size);
        if !forced.as_ref().is_some_and(|forced| forced.drops_shadows()) {
            element.shadows = style.box_shadow.clone();
        }
        element.layer_opacity = style.opacity;
        element.blur = style.filter_blur;
        element.backdrop_blur = style.backdrop_blur;
    }

    /// Adds `element` inside the element being painted; `enter` makes it the parent of
    /// what paints until [`Self::leave_painted_element`].
    pub(crate) fn record_painted_element(&mut self, mut element: PaintedElement, enter: bool) {
        element.parent = self.painted_recorder.stack.last().copied();
        let index = self.next_frame.painted_elements.len();
        self.next_frame.painted_elements.push(element);
        if enter {
            self.painted_recorder.stack.push(index);
        }
    }

    /// Ends the element [`Self::record_painted_element`] entered.
    pub(crate) fn leave_painted_element(&mut self) {
        self.painted_recorder.stack.pop();
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        Context, Hsla, InteractiveElement as _, IntoElement, ParentElement as _, Render, Role,
        StatefulInteractiveElement as _, Styled as _, TestAppContext, VisualTestContext, Window,
        div, px, rgb, size,
    };

    struct Card;

    impl Render for Card {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(
                div()
                    .id("card")
                    .role(Role::Button)
                    .aria_label("Open")
                    .w(px(80.))
                    .h(px(30.))
                    .rounded(px(6.))
                    .border_1()
                    .border_color(rgb(0xff0000))
                    .bg(rgb(0x00ff00))
                    .opacity(0.5)
                    .backdrop_blur(px(4.))
                    .text_color(rgb(0x0000ff))
                    .child("Hello"),
            )
        }
    }

    #[crate::test]
    fn records_what_each_element_paints(cx: &mut TestAppContext) {
        let (_, cx): (_, &mut VisualTestContext) = cx.add_window_view(|_, _| Card);
        cx.update(|window, _| {
            window.set_record_painted_elements(true);
            window.refresh();
        });
        cx.run_until_parked();
        let painted = cx.update(|window, _| window.painted_elements().to_vec());
        let card = painted
            .iter()
            .position(|element| element.path.last().is_some_and(|id| id.as_ref() == "card"))
            .expect("the card");
        let element = &painted[card];
        assert_eq!(element.kind, "div");
        assert_eq!(element.role.as_deref(), Some("Button"));
        assert_eq!(element.label.as_deref(), Some("Open"));
        assert_eq!(element.bounds.size, size(px(80.), px(30.)));
        assert_eq!(element.background, Some(Hsla::from(rgb(0x00ff00))));
        assert_eq!(element.border_color, Some(Hsla::from(rgb(0xff0000))));
        assert_eq!(element.border_widths.top, px(1.));
        assert_eq!(element.corner_radii.top_left, px(6.));
        assert_eq!(element.layer_opacity, Some(0.5));
        assert_eq!(element.backdrop_blur, Some(px(4.)));
        let text = painted
            .iter()
            .find(|element| element.kind == "text")
            .expect("the text");
        assert_eq!(text.text.as_deref(), Some("Hello"));
        assert_eq!(text.parent, Some(card));
        assert_eq!(text.opacity, 0.5);
        assert_eq!(text.text_color, Hsla::from(rgb(0x0000ff)));

        // Off, frames record nothing.
        cx.update(|window, _| {
            window.set_record_painted_elements(false);
            window.refresh();
        });
        cx.run_until_parked();
        assert!(cx.update(|window, _| window.painted_elements().is_empty()));
    }
}
