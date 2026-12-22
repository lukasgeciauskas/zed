use crate::{
    self as gpui, AbsoluteLength, AlignContent, AlignItems, AlignSelf, Background, BorderStyle,
    CursorStyle, DefiniteLength, Display, Fill, FlexDirection, FlexWrap, Font, FontFeatures,
    FontStyle, FontWeight, GridAutoFlow, GridPlacement, GridTemplate, GridTemplateMinSize,
    GridTrack, Hsla, JustifyContent, Length, SharedString, StrikethroughStyle, StyleRefinement,
    TextAlign, TextOverflow, TextStyleRefinement, UnderlineStyle, WhiteSpace, point, px, relative,
    rems,
};
pub use gpui_macros::{
    border_style_methods, box_shadow_style_methods, cursor_style_methods, margin_style_methods,
    overflow_style_methods, padding_style_methods, position_style_methods,
    visibility_style_methods,
};
const ELLIPSIS: SharedString = SharedString::new_static("…");

/// A trait for elements that can be styled.
/// Use this to opt-in to a utility CSS-like styling API.
// gate on rust-analyzer so rust-analyzer never needs to expand this macro, it takes up to 10 seconds to expand due to inefficiencies in rust-analyzers proc-macro srv
#[cfg_attr(
    all(any(feature = "inspector", debug_assertions), not(rust_analyzer)),
    gpui_macros::derive_inspector_reflection
)]
pub trait Styled: Sized {
    /// Returns a reference to the style memory of this element.
    fn style(&mut self) -> &mut StyleRefinement;

    gpui_macros::style_helpers!();
    gpui_macros::visibility_style_methods!();
    gpui_macros::margin_style_methods!();
    gpui_macros::padding_style_methods!();
    gpui_macros::position_style_methods!();
    gpui_macros::overflow_style_methods!();
    gpui_macros::cursor_style_methods!();
    gpui_macros::border_style_methods!();
    gpui_macros::box_shadow_style_methods!();

    /// Sets the display type of the element to `block`.
    /// [Docs](https://tailwindcss.com/docs/display)
    fn block(mut self) -> Self {
        self.style().display = Some(Display::Block);
        self
    }

    /// Sets the display type of the element to `inline-block`: an inline-level box that
    /// flows in line boxes inside a block container. See [`Display::InlineBlock`].
    /// [Docs](https://tailwindcss.com/docs/display)
    fn inline_block(mut self) -> Self {
        self.style().display = Some(Display::InlineBlock);
        self
    }

    /// Sets the display type of the element to `inline-flex`: a flex container that flows
    /// like a word inside a block container. See [`Display::InlineBlock`].
    /// [Docs](https://tailwindcss.com/docs/display)
    fn inline_flex(mut self) -> Self {
        self.style().display = Some(Display::InlineFlex);
        self
    }

    /// Sets the display type of the element to `inline-grid`: a grid container that flows
    /// like a word inside a block container. See [`Display::InlineBlock`].
    /// [Docs](https://tailwindcss.com/docs/display)
    fn inline_grid(mut self) -> Self {
        self.style().display = Some(Display::InlineGrid);
        self
    }

    /// Sets the width to `fit-content`: the content's width, capped at the space available.
    /// [Docs](https://tailwindcss.com/docs/width#fit-content)
    fn w_fit(mut self) -> Self {
        self.style().size.width = Some(Length::FitContent);
        self
    }

    /// Sets the width to `min-content`: the content's narrowest width.
    /// [Docs](https://tailwindcss.com/docs/width#min-content)
    fn w_min(mut self) -> Self {
        self.style().size.width = Some(Length::MinContent);
        self
    }

    /// Sets the width to `max-content`: the content's widest width.
    /// [Docs](https://tailwindcss.com/docs/width#max-content)
    fn w_max(mut self) -> Self {
        self.style().size.width = Some(Length::MaxContent);
        self
    }

    /// Sets the height to `fit-content`.
    /// [Docs](https://tailwindcss.com/docs/height)
    fn h_fit(mut self) -> Self {
        self.style().size.height = Some(Length::FitContent);
        self
    }

    /// Sets the height to `min-content`.
    /// [Docs](https://tailwindcss.com/docs/height)
    fn h_min(mut self) -> Self {
        self.style().size.height = Some(Length::MinContent);
        self
    }

    /// Sets the height to `max-content`.
    /// [Docs](https://tailwindcss.com/docs/height)
    fn h_max(mut self) -> Self {
        self.style().size.height = Some(Length::MaxContent);
        self
    }

    /// Sets the display type of the element to `flex`.
    /// [Docs](https://tailwindcss.com/docs/display)
    fn flex(mut self) -> Self {
        self.style().display = Some(Display::Flex);
        self
    }

    /// Sets the display type of the element to `grid`.
    /// [Docs](https://tailwindcss.com/docs/display)
    fn grid(mut self) -> Self {
        self.style().display = Some(Display::Grid);
        self
    }

    /// Sets the display type of the element to `none`.
    /// [Docs](https://tailwindcss.com/docs/display)
    fn hidden(mut self) -> Self {
        self.style().display = Some(Display::None);
        self
    }

    /// Set the space to be reserved for rendering the scrollbar.
    ///
    /// This will only affect the layout of the element when overflow for this element is set to
    /// `Overflow::Scroll`.
    fn scrollbar_width(mut self, width: impl Into<AbsoluteLength>) -> Self {
        self.style().scrollbar_width = Some(width.into());
        self
    }

    /// Narrower scrollbars, as CSS `scrollbar-width: thin` (Astryx patch R17).
    fn scrollbar_thin(mut self) -> Self {
        self.style().scrollbar_size = Some(crate::ScrollbarSize::Thin);
        self
    }

    /// No scrollbars while the element still scrolls, as CSS `scrollbar-width: none`
    /// (Astryx patch R17).
    fn scrollbar_none(mut self) -> Self {
        self.style().scrollbar_size = Some(crate::ScrollbarSize::None);
        self
    }

    /// The scrollbar's thumb and track colors, as CSS `scrollbar-color` (Astryx patch R17).
    fn scrollbar_color(mut self, thumb: impl Into<Hsla>, track: impl Into<Hsla>) -> Self {
        self.style().scrollbar_color = Some(crate::ScrollbarColor {
            thumb: thumb.into(),
            track: track.into(),
        });
        self
    }

    /// Whether forced colors force this element's colors and its subtree's, CSS
    /// `forced-color-adjust` (Astryx patch R25).
    fn forced_color_adjust(mut self, adjust: crate::ForcedColorAdjust) -> Self {
        self.style().forced_color_adjust = Some(adjust);
        self
    }

    /// Keeps this element's colors and its subtree's in forced colors, CSS
    /// `forced-color-adjust: none` (Astryx patch R25).
    fn forced_color_adjust_none(self) -> Self {
        self.forced_color_adjust(crate::ForcedColorAdjust::None)
    }

    /// Paints this element in forced colors as the browser paints the native element
    /// `role` names: a button's face, border and text, a link's text (Astryx patch R25).
    fn forced_color_role(mut self, role: crate::ForcedColorRole) -> Self {
        self.style().forced_color_role = Some(role);
        self
    }

    /// The background this element's `@media (forced-colors: active)` rule writes: the
    /// system color `color`, painted while forced colors are on and never forced (Astryx
    /// patch R25).
    fn forced_bg(mut self, color: crate::SystemColor) -> Self {
        self.style().forced_background = Some(color);
        self
    }

    /// The border color this element's forced-colors rule writes (Astryx patch R25).
    fn forced_border_color(mut self, color: crate::SystemColor) -> Self {
        self.style().forced_border_color = Some(color);
        self
    }

    /// The text color this element's forced-colors rule writes, which its subtree
    /// inherits; SVGs inside follow it too (Astryx patch R25).
    fn forced_text_color(mut self, color: crate::SystemColor) -> Self {
        self.style().forced_text_color = Some(color);
        self
    }

    /// The element's inline direction, CSS `direction`, which its subtree inherits
    /// (Astryx patch R25). GPUI lays out physically; a right-to-left scroller draws its
    /// vertical scrollbar along its left edge, as browsers do.
    fn text_direction(mut self, direction: crate::TextDirection) -> Self {
        self.style().text_direction = Some(direction);
        self
    }

    /// Sticks this element `offset` below its scrollport's top edge while scrolling would carry
    /// it higher, within its parent, as CSS `position: sticky; top` (Astryx patch R18). It
    /// draws, and takes the pointer, above its siblings.
    fn sticky_top(mut self, offset: impl Into<crate::Pixels>) -> Self {
        self.style().sticky.top = Some(Some(offset.into()));
        self
    }

    /// `sticky_top` against the scrollport's bottom edge.
    fn sticky_bottom(mut self, offset: impl Into<crate::Pixels>) -> Self {
        self.style().sticky.bottom = Some(Some(offset.into()));
        self
    }

    /// `sticky_top` against the scrollport's left edge.
    fn sticky_left(mut self, offset: impl Into<crate::Pixels>) -> Self {
        self.style().sticky.left = Some(Some(offset.into()));
        self
    }

    /// `sticky_top` against the scrollport's right edge.
    fn sticky_right(mut self, offset: impl Into<crate::Pixels>) -> Self {
        self.style().sticky.right = Some(Some(offset.into()));
        self
    }

    /// Whether this element's clip bounds its sticky descendants (Astryx patch R18):
    /// [`crate::StickyContainment::WhenScrollable`] makes it their scrollport only while its
    /// content overflows, as Astryx's ScrollableArea `stickyContainment`.
    fn sticky_containment(mut self, containment: crate::StickyContainment) -> Self {
        self.style().sticky_containment = Some(containment);
        self
    }

    /// A scroll that reaches this element's edge on either axis stays here instead of moving a
    /// scrolling ancestor, as CSS `overscroll-behavior: contain` (Astryx patch R17).
    fn overscroll_contain(mut self) -> Self {
        self.style().overscroll_contain.x = Some(true);
        self.style().overscroll_contain.y = Some(true);
        self
    }

    /// `overscroll_contain` on the horizontal axis only.
    fn overscroll_x_contain(mut self) -> Self {
        self.style().overscroll_contain.x = Some(true);
        self
    }

    /// `overscroll_contain` on the vertical axis only.
    fn overscroll_y_contain(mut self) -> Self {
        self.style().overscroll_contain.y = Some(true);
        self
    }

    /// This scroll container snaps on the horizontal axis, CSS `scroll-snap-type: x`
    /// (Astryx patch R42). Strictness stays as set, `proximity` by default.
    fn snap_x(mut self) -> Self {
        self.style().scroll_snap_axis = Some(crate::ScrollSnapAxis::X);
        self
    }

    /// This scroll container snaps on the vertical axis, CSS `scroll-snap-type: y`.
    fn snap_y(mut self) -> Self {
        self.style().scroll_snap_axis = Some(crate::ScrollSnapAxis::Y);
        self
    }

    /// This scroll container snaps on both axes, CSS `scroll-snap-type: both`.
    fn snap_both(mut self) -> Self {
        self.style().scroll_snap_axis = Some(crate::ScrollSnapAxis::Both);
        self
    }

    /// This scroll container does not snap, CSS `scroll-snap-type: none`.
    fn snap_none(mut self) -> Self {
        self.style().scroll_snap_axis = Some(crate::ScrollSnapAxis::None);
        self
    }

    /// A scroll always rests on a snap position, `scroll-snap-type`'s `mandatory`.
    fn snap_mandatory(mut self) -> Self {
        self.style().scroll_snap_strictness = Some(crate::ScrollSnapStrictness::Mandatory);
        self
    }

    /// A scroll rests on a snap position only near one, `scroll-snap-type`'s `proximity`.
    fn snap_proximity(mut self) -> Self {
        self.style().scroll_snap_strictness = Some(crate::ScrollSnapStrictness::Proximity);
        self
    }

    /// This element's start edges rest on its scroll container's snapport's, CSS
    /// `scroll-snap-align: start` (Astryx patch R42).
    fn snap_start(self) -> Self {
        self.snap_align(crate::SnapAlign::Start, crate::SnapAlign::Start)
    }

    /// This element's center rests on its scroll container's snapport's, CSS
    /// `scroll-snap-align: center`.
    fn snap_center(self) -> Self {
        self.snap_align(crate::SnapAlign::Center, crate::SnapAlign::Center)
    }

    /// This element's end edges rest on its scroll container's snapport's, CSS
    /// `scroll-snap-align: end`.
    fn snap_end(self) -> Self {
        self.snap_align(crate::SnapAlign::End, crate::SnapAlign::End)
    }

    /// CSS `scroll-snap-align: <block> <inline>`: vertical, then horizontal.
    fn snap_align(mut self, block: crate::SnapAlign, inline: crate::SnapAlign) -> Self {
        self.style().scroll_snap_align = Some(crate::ScrollSnapAlign { block, inline });
        self
    }

    /// A directional scroll stops at this snap area at the latest, CSS
    /// `scroll-snap-stop: always`.
    fn snap_always(mut self) -> Self {
        self.style().scroll_snap_stop = Some(crate::ScrollSnapStop::Always);
        self
    }

    /// A scroll may pass this snap area, CSS `scroll-snap-stop: normal`.
    fn snap_normal(mut self) -> Self {
        self.style().scroll_snap_stop = Some(crate::ScrollSnapStop::Normal);
        self
    }

    /// Insets this scroll container's snapport on every side, CSS `scroll-padding`.
    fn scroll_padding(mut self, length: impl Into<DefiniteLength>) -> Self {
        let length = length.into();
        let padding = &mut self.style().scroll_padding;
        padding.top = Some(length);
        padding.right = Some(length);
        padding.bottom = Some(length);
        padding.left = Some(length);
        self
    }

    /// Insets this scroll container's snapport on its left and right, CSS
    /// `scroll-padding-inline`.
    fn scroll_padding_x(mut self, length: impl Into<DefiniteLength>) -> Self {
        let length = length.into();
        let padding = &mut self.style().scroll_padding;
        padding.right = Some(length);
        padding.left = Some(length);
        self
    }

    /// Insets this scroll container's snapport at its top and bottom, CSS
    /// `scroll-padding-block`.
    fn scroll_padding_y(mut self, length: impl Into<DefiniteLength>) -> Self {
        let length = length.into();
        let padding = &mut self.style().scroll_padding;
        padding.top = Some(length);
        padding.bottom = Some(length);
        self
    }

    /// Insets this scroll container's snapport at its top, CSS `scroll-padding-top`.
    fn scroll_padding_top(mut self, length: impl Into<DefiniteLength>) -> Self {
        self.style().scroll_padding.top = Some(length.into());
        self
    }

    /// Insets this scroll container's snapport at its bottom, CSS `scroll-padding-bottom`.
    fn scroll_padding_bottom(mut self, length: impl Into<DefiniteLength>) -> Self {
        self.style().scroll_padding.bottom = Some(length.into());
        self
    }

    /// Outsets this snap area on every side, CSS `scroll-margin`.
    fn scroll_margin(mut self, length: impl Into<AbsoluteLength>) -> Self {
        let length = length.into();
        let margin = &mut self.style().scroll_margin;
        margin.top = Some(length);
        margin.right = Some(length);
        margin.bottom = Some(length);
        margin.left = Some(length);
        self
    }

    /// This scroll container's programmatic scrolls animate when they ask for
    /// [`crate::ScrollBehavior::Auto`], CSS `scroll-behavior: smooth` (Astryx patch R43).
    fn scroll_smooth(mut self) -> Self {
        self.style().scroll_behavior = Some(crate::ScrollBehavior::Smooth);
        self
    }

    /// This scroll container's programmatic scrolls asking for
    /// [`crate::ScrollBehavior::Auto`] move at once, CSS `scroll-behavior: auto`.
    fn scroll_auto(mut self) -> Self {
        self.style().scroll_behavior = Some(crate::ScrollBehavior::Auto);
        self
    }

    /// Sets the whitespace of the element to `normal`.
    /// [Docs](https://tailwindcss.com/docs/whitespace#normal)
    fn whitespace_normal(mut self) -> Self {
        self.text_style().white_space = Some(WhiteSpace::Normal);
        self
    }

    /// Sets the whitespace of the element to `nowrap`.
    /// [Docs](https://tailwindcss.com/docs/whitespace#nowrap)
    fn whitespace_nowrap(mut self) -> Self {
        self.text_style().white_space = Some(WhiteSpace::Nowrap);
        self
    }

    /// Sets the truncate overflowing text with an ellipsis (…) at the end if needed.
    /// [Docs](https://tailwindcss.com/docs/text-overflow#ellipsis)
    fn text_ellipsis(mut self) -> Self {
        self.text_style().text_overflow = Some(TextOverflow::Truncate(ELLIPSIS));
        self
    }

    /// Sets the truncate overflowing text with an ellipsis (…) at the start if needed.
    /// Typically more adequate for file paths where the end is more important than the beginning.
    /// Note: This doesn't exist in Tailwind CSS.
    fn text_ellipsis_start(mut self) -> Self {
        self.text_style().text_overflow = Some(TextOverflow::TruncateStart(ELLIPSIS));
        self
    }

    /// Sets the truncate overflowing text with an ellipsis (…) in the middle if needed.
    /// Preserves the beginning and end of the text. Useful for filenames.
    /// Note: This doesn't exist in Tailwind CSS.
    fn text_ellipsis_middle(mut self) -> Self {
        self.text_style().text_overflow = Some(TextOverflow::TruncateMiddle(ELLIPSIS));
        self
    }

    /// Sets the text overflow behavior of the element.
    fn text_overflow(mut self, overflow: TextOverflow) -> Self {
        self.text_style().text_overflow = Some(overflow);
        self
    }

    /// Set the text alignment of the element.
    fn text_align(mut self, align: TextAlign) -> Self {
        self.text_style().text_align = Some(align);
        self
    }

    /// Sets the text alignment to left
    fn text_left(self) -> Self {
        self.text_align(TextAlign::Left)
    }

    /// Sets the text alignment to center
    fn text_center(self) -> Self {
        self.text_align(TextAlign::Center)
    }

    /// Sets the text alignment to right
    fn text_right(self) -> Self {
        self.text_align(TextAlign::Right)
    }

    /// Aligns text to the start edge of its direction, as CSS's `text-align: start`
    /// (Astryx patch R34).
    fn text_align_start(self) -> Self {
        self.text_align(TextAlign::Start)
    }

    /// Aligns text to the end edge of its direction, as CSS's `text-align: end` (Astryx
    /// patch R34).
    fn text_align_end(self) -> Self {
        self.text_align(TextAlign::End)
    }

    /// Sets the truncate to prevent text from wrapping and truncate overflowing text with an ellipsis (…) if needed.
    /// [Docs](https://tailwindcss.com/docs/text-overflow#truncate)
    fn truncate(self) -> Self {
        self.overflow_hidden().whitespace_nowrap().text_ellipsis()
    }

    /// Sets number of lines to show before truncating the text.
    /// [Docs](https://tailwindcss.com/docs/line-clamp)
    fn line_clamp(mut self, lines: usize) -> Self {
        let text_style = self.text_style();
        text_style.line_clamp = Some(lines);
        self.overflow_hidden()
    }

    /// Sets the flex direction of the element to `column`.
    /// [Docs](https://tailwindcss.com/docs/flex-direction#column)
    fn flex_col(mut self) -> Self {
        self.style().flex_direction = Some(FlexDirection::Column);
        self
    }

    /// Sets the flex direction of the element to `column-reverse`.
    /// [Docs](https://tailwindcss.com/docs/flex-direction#column-reverse)
    fn flex_col_reverse(mut self) -> Self {
        self.style().flex_direction = Some(FlexDirection::ColumnReverse);
        self
    }

    /// Sets the flex direction of the element to `row`.
    /// [Docs](https://tailwindcss.com/docs/flex-direction#row)
    fn flex_row(mut self) -> Self {
        self.style().flex_direction = Some(FlexDirection::Row);
        self
    }

    /// Sets the flex direction of the element to `row-reverse`.
    /// [Docs](https://tailwindcss.com/docs/flex-direction#row-reverse)
    fn flex_row_reverse(mut self) -> Self {
        self.style().flex_direction = Some(FlexDirection::RowReverse);
        self
    }

    /// Sets the element to allow a flex item to grow and shrink as needed, ignoring its initial size.
    /// [Docs](https://tailwindcss.com/docs/flex#flex-1)
    fn flex_1(mut self) -> Self {
        self.style().flex_grow = Some(1.);
        self.style().flex_shrink = Some(1.);
        self.style().flex_basis = Some(relative(0.).into());
        self
    }

    /// Sets the element to allow a flex item to grow and shrink, taking into account its initial size.
    /// [Docs](https://tailwindcss.com/docs/flex#auto)
    fn flex_auto(mut self) -> Self {
        self.style().flex_grow = Some(1.);
        self.style().flex_shrink = Some(1.);
        self.style().flex_basis = Some(Length::Auto);
        self
    }

    /// Sets the element to allow a flex item to shrink but not grow, taking into account its initial size.
    /// [Docs](https://tailwindcss.com/docs/flex#initial)
    fn flex_initial(mut self) -> Self {
        self.style().flex_grow = Some(0.);
        self.style().flex_shrink = Some(1.);
        self.style().flex_basis = Some(Length::Auto);
        self
    }

    /// Sets the element to prevent a flex item from growing or shrinking.
    /// [Docs](https://tailwindcss.com/docs/flex#none)
    fn flex_none(mut self) -> Self {
        self.style().flex_grow = Some(0.);
        self.style().flex_shrink = Some(0.);
        self.style().flex_basis = Some(Length::Auto);
        self
    }

    /// Sets the initial size of flex items for this element.
    /// [Docs](https://tailwindcss.com/docs/flex-basis)
    fn flex_basis(mut self, basis: impl Into<Length>) -> Self {
        self.style().flex_basis = Some(basis.into());
        self
    }

    /// Sets the flex item's grow factor.
    /// [Docs](https://tailwindcss.com/docs/flex-grow)
    fn flex_grow(mut self, grow: f32) -> Self {
        self.style().flex_grow = Some(grow);
        self
    }

    /// Disables flex item growth (flex-grow: 0).
    /// [Docs](https://tailwindcss.com/docs/flex-grow#dont-grow)
    fn flex_grow_0(mut self) -> Self {
        self.style().flex_grow = Some(0.);
        self
    }

    /// Enables flex item growth (flex-grow: 1).
    /// [Docs](https://tailwindcss.com/docs/flex-grow#grow-1)
    fn flex_grow_1(mut self) -> Self {
        self.style().flex_grow = Some(1.);
        self
    }

    /// Sets the flex item's shrink factor.
    /// [Docs](https://tailwindcss.com/docs/flex-shrink)
    fn flex_shrink(mut self, shrink: f32) -> Self {
        self.style().flex_shrink = Some(shrink);
        self
    }

    /// Disables flex item shrinking (flex-shrink: 0).
    /// [Docs](https://tailwindcss.com/docs/flex-shrink#dont-shrink)
    fn flex_shrink_0(mut self) -> Self {
        self.style().flex_shrink = Some(0.);
        self
    }

    /// Enables flex item shrinking (flex-shrink: 1).
    /// [Docs](https://tailwindcss.com/docs/flex-shrink#shrink-1)
    fn flex_shrink_1(mut self) -> Self {
        self.style().flex_shrink = Some(1.);
        self
    }

    /// Sets the element to allow flex items to wrap.
    /// [Docs](https://tailwindcss.com/docs/flex-wrap#wrap-normally)
    fn flex_wrap(mut self) -> Self {
        self.style().flex_wrap = Some(FlexWrap::Wrap);
        self
    }

    /// Sets the element wrap flex items in the reverse direction.
    /// [Docs](https://tailwindcss.com/docs/flex-wrap#wrap-reversed)
    fn flex_wrap_reverse(mut self) -> Self {
        self.style().flex_wrap = Some(FlexWrap::WrapReverse);
        self
    }

    /// Sets the element to prevent flex items from wrapping, causing inflexible items to overflow the container if necessary.
    /// [Docs](https://tailwindcss.com/docs/flex-wrap#dont-wrap)
    fn flex_nowrap(mut self) -> Self {
        self.style().flex_wrap = Some(FlexWrap::NoWrap);
        self
    }

    /// Sets the element to align flex items to the start of the container's cross axis.
    /// [Docs](https://tailwindcss.com/docs/align-items#start)
    fn items_start(mut self) -> Self {
        self.style().align_items = Some(AlignItems::FlexStart);
        self
    }

    /// Sets the element to align flex items to the end of the container's cross axis.
    /// [Docs](https://tailwindcss.com/docs/align-items#end)
    fn items_end(mut self) -> Self {
        self.style().align_items = Some(AlignItems::FlexEnd);
        self
    }

    /// Sets the element to align flex items along the center of the container's cross axis.
    /// [Docs](https://tailwindcss.com/docs/align-items#center)
    fn items_center(mut self) -> Self {
        self.style().align_items = Some(AlignItems::Center);
        self
    }

    /// Sets the element to align flex items along the baseline of the container's cross axis.
    /// [Docs](https://tailwindcss.com/docs/align-items#baseline)
    fn items_baseline(mut self) -> Self {
        self.style().align_items = Some(AlignItems::Baseline);
        self
    }

    /// Sets the element to stretch flex items to fill the available space along the container's cross axis.
    /// [Docs](https://tailwindcss.com/docs/align-items#stretch)
    fn items_stretch(mut self) -> Self {
        self.style().align_items = Some(AlignItems::Stretch);
        self
    }

    /// Sets how this specific element is aligned along the container's cross axis.
    /// [Docs](https://tailwindcss.com/docs/align-self#start)
    fn self_start(mut self) -> Self {
        self.style().align_self = Some(AlignSelf::Start);
        self
    }

    /// Sets this element to align against the end of the container's cross axis.
    /// [Docs](https://tailwindcss.com/docs/align-self#end)
    fn self_end(mut self) -> Self {
        self.style().align_self = Some(AlignSelf::End);
        self
    }

    /// Sets this element to align against the start of the container's cross axis.
    /// [Docs](https://tailwindcss.com/docs/align-self#start)
    fn self_flex_start(mut self) -> Self {
        self.style().align_self = Some(AlignSelf::FlexStart);
        self
    }

    /// Sets this element to align against the end of the container's cross axis.
    /// [Docs](https://tailwindcss.com/docs/align-self#end)
    fn self_flex_end(mut self) -> Self {
        self.style().align_self = Some(AlignSelf::FlexEnd);
        self
    }

    /// Sets this element to align along the center of the container's cross axis.
    /// [Docs](https://tailwindcss.com/docs/align-self#center)
    fn self_center(mut self) -> Self {
        self.style().align_self = Some(AlignSelf::Center);
        self
    }

    /// Sets this element to align along the baseline of the container's cross axis.
    /// [Docs](https://tailwindcss.com/docs/align-self#baseline)
    fn self_baseline(mut self) -> Self {
        self.style().align_self = Some(AlignSelf::Baseline);
        self
    }

    /// Sets this element to stretch to fill the available space along the container's cross axis.
    /// [Docs](https://tailwindcss.com/docs/align-self#stretch)
    fn self_stretch(mut self) -> Self {
        self.style().align_self = Some(AlignSelf::Stretch);
        self
    }

    /// Sets the element to justify flex items against the start of the container's main axis.
    /// [Docs](https://tailwindcss.com/docs/justify-content#start)
    fn justify_start(mut self) -> Self {
        self.style().justify_content = Some(JustifyContent::Start);
        self
    }

    /// Sets the element to justify flex items against the end of the container's main axis.
    /// [Docs](https://tailwindcss.com/docs/justify-content#end)
    fn justify_end(mut self) -> Self {
        self.style().justify_content = Some(JustifyContent::End);
        self
    }

    /// Sets the element to justify flex items along the center of the container's main axis.
    /// [Docs](https://tailwindcss.com/docs/justify-content#center)
    fn justify_center(mut self) -> Self {
        self.style().justify_content = Some(JustifyContent::Center);
        self
    }

    /// Sets the element to justify flex items along the container's main axis
    /// such that there is an equal amount of space between each item.
    /// [Docs](https://tailwindcss.com/docs/justify-content#space-between)
    fn justify_between(mut self) -> Self {
        self.style().justify_content = Some(JustifyContent::SpaceBetween);
        self
    }

    /// Sets the element to justify items along the container's main axis such
    /// that there is an equal amount of space on each side of each item.
    /// [Docs](https://tailwindcss.com/docs/justify-content#space-around)
    fn justify_around(mut self) -> Self {
        self.style().justify_content = Some(JustifyContent::SpaceAround);
        self
    }

    /// Sets the element to justify items along the container's main axis such
    /// that there is an equal amount of space around each item, but also
    /// accounting for the doubling of space you would normally see between
    /// each item when using justify-around.
    /// [Docs](https://tailwindcss.com/docs/justify-content#space-evenly)
    fn justify_evenly(mut self) -> Self {
        self.style().justify_content = Some(JustifyContent::SpaceEvenly);
        self
    }

    /// Sets the element to pack content items in their default position as if no align-content value was set.
    /// [Docs](https://tailwindcss.com/docs/align-content#normal)
    fn content_normal(mut self) -> Self {
        self.style().align_content = None;
        self
    }

    /// Sets the element to pack content items in the center of the container's cross axis.
    /// [Docs](https://tailwindcss.com/docs/align-content#center)
    fn content_center(mut self) -> Self {
        self.style().align_content = Some(AlignContent::Center);
        self
    }

    /// Sets the element to pack content items against the start of the container's cross axis.
    /// [Docs](https://tailwindcss.com/docs/align-content#start)
    fn content_start(mut self) -> Self {
        self.style().align_content = Some(AlignContent::FlexStart);
        self
    }

    /// Sets the element to pack content items against the end of the container's cross axis.
    /// [Docs](https://tailwindcss.com/docs/align-content#end)
    fn content_end(mut self) -> Self {
        self.style().align_content = Some(AlignContent::FlexEnd);
        self
    }

    /// Sets the element to pack content items along the container's cross axis
    /// such that there is an equal amount of space between each item.
    /// [Docs](https://tailwindcss.com/docs/align-content#space-between)
    fn content_between(mut self) -> Self {
        self.style().align_content = Some(AlignContent::SpaceBetween);
        self
    }

    /// Sets the element to pack content items along the container's cross axis
    /// such that there is an equal amount of space on each side of each item.
    /// [Docs](https://tailwindcss.com/docs/align-content#space-around)
    fn content_around(mut self) -> Self {
        self.style().align_content = Some(AlignContent::SpaceAround);
        self
    }

    /// Sets the element to pack content items along the container's cross axis
    /// such that there is an equal amount of space between each item.
    /// [Docs](https://tailwindcss.com/docs/align-content#space-evenly)
    fn content_evenly(mut self) -> Self {
        self.style().align_content = Some(AlignContent::SpaceEvenly);
        self
    }

    /// Sets the element to allow content items to fill the available space along the container's cross axis.
    /// [Docs](https://tailwindcss.com/docs/align-content#stretch)
    fn content_stretch(mut self) -> Self {
        self.style().align_content = Some(AlignContent::Stretch);
        self
    }

    /// Sets the aspect ratio of the element.
    /// [Docs](https://tailwindcss.com/docs/aspect-ratio)
    fn aspect_ratio(mut self, ratio: f32) -> Self {
        self.style().aspect_ratio = Some(ratio);
        self
    }

    /// Sets the aspect ratio of the element to 1/1 – equal width and height.
    /// [Docs](https://tailwindcss.com/docs/aspect-ratio)
    fn aspect_square(mut self) -> Self {
        self.style().aspect_ratio = Some(1.0);
        self
    }

    /// Sets the background color of the element.
    fn bg<F>(mut self, fill: F) -> Self
    where
        F: Into<Fill>,
        Self: Sized,
    {
        self.style().background = Some(fill.into());
        self
    }

    /// Sets the border style of the element.
    fn border_dashed(mut self) -> Self {
        self.style().border_style = Some(BorderStyle::Dashed);
        self
    }

    /// Paints this element's border with a gradient over its whole box instead of
    /// `border_color` (Astryx patch R88): `div().border_1().border_gradient(...)`. Up to five
    /// stops ([`crate::linear_gradient_stops`]); forced colors keep the border and drop the
    /// gradient.
    fn border_gradient(mut self, gradient: impl Into<Background>) -> Self {
        self.style().border_gradient = Some(Box::new(gradient.into()));
        self
    }

    /// Gives this element, usually a thin line, a still glow that reaches `radius` past its
    /// edges (Astryx patch R88). `gradient` is a color or a gradient along the element. It
    /// is painted below the element's background and costs one rectangle.
    fn glow(mut self, radius: impl Into<crate::Pixels>, gradient: impl Into<Background>) -> Self {
        self.style().glow = Some(Box::new(crate::Glow {
            gradient: gradient.into(),
            radius: radius.into(),
        }));
        self
    }

    /// Lights this element's inner top edge and darkens its inner bottom edge, a line of one
    /// pixel each, as a sheet of glass or metal catches light (Astryx patch R88); CSS
    /// `box-shadow: inset 0 1px light, inset 0 -1px dark`. Added to the element's shadows.
    fn bevel(mut self, light: impl Into<Hsla>, dark: impl Into<Hsla>) -> Self {
        let one = crate::px(1.);
        let zero = crate::px(0.);
        self.style().box_shadow.get_or_insert_default().extend([
            crate::BoxShadow::new(zero, one, light.into()).inset(),
            crate::BoxShadow::new(zero, -one, dark.into()).inset(),
        ]);
        self
    }

    /// Returns a mutable reference to the text style that has been configured on this element.
    fn text_style(&mut self) -> &mut TextStyleRefinement {
        let style: &mut StyleRefinement = self.style();
        &mut style.text
    }

    /// Sets the text color of this element.
    ///
    /// This value cascades to its child elements.
    fn text_color(mut self, color: impl Into<Hsla>) -> Self {
        self.text_style().color = Some(color.into());
        self
    }

    /// Sets the font weight of this element
    ///
    /// This value cascades to its child elements.
    fn font_weight(mut self, weight: FontWeight) -> Self {
        self.text_style().font_weight = Some(weight);
        self
    }

    /// Sets the background color of this element.
    ///
    /// This value cascades to its child elements.
    fn text_bg(mut self, bg: impl Into<Hsla>) -> Self {
        self.text_style().background_color = Some(bg.into());
        self
    }

    /// Sets the text size of this element.
    ///
    /// This value cascades to its child elements.
    fn text_size(mut self, size: impl Into<AbsoluteLength>) -> Self {
        self.text_style().font_size = Some(size.into());
        self
    }

    /// Sets the text size to 'extra small'.
    /// [Docs](https://tailwindcss.com/docs/font-size#setting-the-font-size)
    fn text_xs(mut self) -> Self {
        self.text_style().font_size = Some(rems(0.75).into());
        self
    }

    /// Sets the text size to 'small'.
    /// [Docs](https://tailwindcss.com/docs/font-size#setting-the-font-size)
    fn text_sm(mut self) -> Self {
        self.text_style().font_size = Some(rems(0.875).into());
        self
    }

    /// Sets the text size to 'base'.
    /// [Docs](https://tailwindcss.com/docs/font-size#setting-the-font-size)
    fn text_base(mut self) -> Self {
        self.text_style().font_size = Some(rems(1.0).into());
        self
    }

    /// Sets the text size to 'large'.
    /// [Docs](https://tailwindcss.com/docs/font-size#setting-the-font-size)
    fn text_lg(mut self) -> Self {
        self.text_style().font_size = Some(rems(1.125).into());
        self
    }

    /// Sets the text size to 'extra large'.
    /// [Docs](https://tailwindcss.com/docs/font-size#setting-the-font-size)
    fn text_xl(mut self) -> Self {
        self.text_style().font_size = Some(rems(1.25).into());
        self
    }

    /// Sets the text size to 'extra extra large'.
    /// [Docs](https://tailwindcss.com/docs/font-size#setting-the-font-size)
    fn text_2xl(mut self) -> Self {
        self.text_style().font_size = Some(rems(1.5).into());
        self
    }

    /// Sets the text size to 'extra extra extra large'.
    /// [Docs](https://tailwindcss.com/docs/font-size#setting-the-font-size)
    fn text_3xl(mut self) -> Self {
        self.text_style().font_size = Some(rems(1.875).into());
        self
    }

    /// Sets the font style of the element to italic.
    /// [Docs](https://tailwindcss.com/docs/font-style#italicizing-text)
    fn italic(mut self) -> Self {
        self.text_style().font_style = Some(FontStyle::Italic);
        self
    }

    /// Sets the font style of the element to normal (not italic).
    /// [Docs](https://tailwindcss.com/docs/font-style#displaying-text-normally)
    fn not_italic(mut self) -> Self {
        self.text_style().font_style = Some(FontStyle::Normal);
        self
    }

    /// Sets the text decoration to underline.
    /// [Docs](https://tailwindcss.com/docs/text-decoration-line#underling-text)
    fn underline(mut self) -> Self {
        let style = self.text_style();
        style.underline = Some(UnderlineStyle {
            thickness: px(1.),
            ..Default::default()
        });
        self
    }

    /// Sets the decoration of the text to have a line through it.
    /// [Docs](https://tailwindcss.com/docs/text-decoration-line#adding-a-line-through-text)
    fn line_through(mut self) -> Self {
        let style = self.text_style();
        style.strikethrough = Some(StrikethroughStyle {
            thickness: px(1.),
            ..Default::default()
        });
        self
    }

    /// Removes the text decoration on this element.
    ///
    /// This value cascades to its child elements.
    fn text_decoration_none(mut self) -> Self {
        self.text_style().underline = None;
        self
    }

    /// Sets the color for the underline on this element
    fn text_decoration_color(mut self, color: impl Into<Hsla>) -> Self {
        let style = self.text_style();
        let underline = style.underline.get_or_insert_with(Default::default);
        underline.color = Some(color.into());
        self
    }

    /// Sets the text decoration style to a solid line.
    /// [Docs](https://tailwindcss.com/docs/text-decoration-style)
    fn text_decoration_solid(mut self) -> Self {
        let style = self.text_style();
        let underline = style.underline.get_or_insert_with(Default::default);
        underline.wavy = false;
        self
    }

    /// Sets the text decoration style to a wavy line.
    /// [Docs](https://tailwindcss.com/docs/text-decoration-style)
    fn text_decoration_wavy(mut self) -> Self {
        let style = self.text_style();
        let underline = style.underline.get_or_insert_with(Default::default);
        underline.wavy = true;
        self
    }

    /// Sets the text decoration to be 0px thick.
    /// [Docs](https://tailwindcss.com/docs/text-decoration-thickness)
    fn text_decoration_0(mut self) -> Self {
        let style = self.text_style();
        let underline = style.underline.get_or_insert_with(Default::default);
        underline.thickness = px(0.);
        self
    }

    /// Sets the text decoration to be 1px thick.
    /// [Docs](https://tailwindcss.com/docs/text-decoration-thickness)
    fn text_decoration_1(mut self) -> Self {
        let style = self.text_style();
        let underline = style.underline.get_or_insert_with(Default::default);
        underline.thickness = px(1.);
        self
    }

    /// Sets the text decoration to be 2px thick.
    /// [Docs](https://tailwindcss.com/docs/text-decoration-thickness)
    fn text_decoration_2(mut self) -> Self {
        let style = self.text_style();
        let underline = style.underline.get_or_insert_with(Default::default);
        underline.thickness = px(2.);
        self
    }

    /// Sets the text decoration to be 4px thick.
    /// [Docs](https://tailwindcss.com/docs/text-decoration-thickness)
    fn text_decoration_4(mut self) -> Self {
        let style = self.text_style();
        let underline = style.underline.get_or_insert_with(Default::default);
        underline.thickness = px(4.);
        self
    }

    /// Sets the text decoration to be 8px thick.
    /// [Docs](https://tailwindcss.com/docs/text-decoration-thickness)
    fn text_decoration_8(mut self) -> Self {
        let style = self.text_style();
        let underline = style.underline.get_or_insert_with(Default::default);
        underline.thickness = px(8.);
        self
    }

    /// Sets the font family of this element and its children.
    fn font_family(mut self, family_name: impl Into<SharedString>) -> Self {
        self.text_style().font_family = Some(family_name.into());
        self
    }

    /// Sets the font features of this element and its children.
    fn font_features(mut self, features: FontFeatures) -> Self {
        self.text_style().font_features = Some(features);
        self
    }

    /// Sets the font of this element and its children.
    fn font(mut self, font: Font) -> Self {
        let Font {
            family,
            features,
            fallbacks,
            weight,
            style,
        } = font;

        let text_style = self.text_style();
        text_style.font_family = Some(family);
        text_style.font_features = Some(features);
        text_style.font_weight = Some(weight);
        text_style.font_style = Some(style);
        text_style.font_fallbacks = fallbacks;

        self
    }

    /// Sets the line height of this element and its children.
    fn line_height(mut self, line_height: impl Into<DefiniteLength>) -> Self {
        self.text_style().line_height = Some(line_height.into());
        self
    }

    /// Sets the space added after each character of this element's text and its children's
    /// (CSS `letter-spacing`, Astryx patch R38): pixels or rems, or a fraction of the font
    /// size, an `em` (see [`Self::letter_spacing_em`]). Zero is CSS's `normal`. It resolves
    /// to pixels here, against this element's font size, so children keep it.
    fn letter_spacing(mut self, spacing: impl Into<DefiniteLength>) -> Self {
        self.text_style().letter_spacing = Some(spacing.into());
        self
    }

    /// Sets the letter spacing in `em`s of this element's font size, as CSS's `0.08em` (R38).
    fn letter_spacing_em(mut self, em: f32) -> Self {
        self.text_style().letter_spacing = Some(DefiniteLength::Fraction(em));
        self
    }

    /// Sets the opacity of this element and its children.
    fn opacity(mut self, opacity: f32) -> Self {
        self.style().opacity = Some(opacity);
        self
    }

    /// Scales this element and its children when painted, around the
    /// transform origin (the center by default), like CSS `scale`. Layout,
    /// and so the space the element takes, is unaffected.
    fn scale(mut self, scale: f32) -> Self {
        self.style().scale = Some(point(scale, scale));
        self
    }

    /// Scales each axis separately, like CSS `scale: x y`. A negative factor
    /// mirrors that axis.
    fn scale_xy(mut self, x: f32, y: f32) -> Self {
        self.style().scale = Some(point(x, y));
        self
    }

    /// Moves this element and its children when painted, like CSS
    /// `translate`. Relative lengths are fractions of the element's own size.
    fn translate(mut self, x: impl Into<DefiniteLength>, y: impl Into<DefiniteLength>) -> Self {
        self.style().translate = Some(point(x.into(), y.into()));
        self
    }

    /// Moves this element horizontally when painted, like CSS `translate: x`.
    fn translate_x(self, x: impl Into<DefiniteLength>) -> Self {
        self.translate(x, px(0.))
    }

    /// Moves this element vertically when painted, like CSS `translate: 0 y`.
    fn translate_y(self, y: impl Into<DefiniteLength>) -> Self {
        self.translate(px(0.), y)
    }

    /// Sets the point `scale` happens around, as fractions of the element's
    /// size, like CSS `transform-origin`. The default is the center,
    /// `(0.5, 0.5)`.
    fn transform_origin(mut self, x: f32, y: f32) -> Self {
        self.style().transform_origin = Some(point(x, y));
        self
    }

    /// Rotates this element and its children clockwise when painted, around
    /// the transform origin, like CSS `rotate`. Layout is unaffected. The
    /// subtree is drawn to an offscreen layer and composited rotated, with
    /// the element's `scale` and `translate`, and hit testing follows (Astryx
    /// patch R3). Renderers without offscreen layers paint it unrotated.
    fn rotate(mut self, angle: impl Into<crate::Radians>) -> Self {
        self.style().rotate = Some(angle.into().0);
        self
    }

    /// Rotates this element by `degrees` clockwise; see [`Self::rotate`].
    fn rotate_degrees(mut self, degrees: f32) -> Self {
        self.style().rotate = Some(degrees.to_radians());
        self
    }

    /// Fades this element and its children as one group, like CSS
    /// `opacity`: overlapping children don't show through each other. The
    /// subtree is drawn to an offscreen layer (Astryx patch R3). `opacity`
    /// fades each primitive instead, which needs no layer.
    fn layer_opacity(mut self, opacity: f32) -> Self {
        self.style().layer_opacity = Some(opacity);
        self
    }

    /// Blurs this element and its children with a Gaussian of standard
    /// deviation `radius`, like CSS `filter: blur()` (Astryx patch R3).
    fn filter_blur(mut self, radius: impl Into<crate::Pixels>) -> Self {
        self.style().filter_blur = Some(radius.into());
        self
    }

    /// Blurs what is drawn behind this element, inside its rounded rectangle, with a
    /// Gaussian of standard deviation `radius`, like CSS `backdrop-filter: blur()`; give it
    /// a translucent background to frost it (Astryx patch R2).
    fn backdrop_blur(mut self, radius: impl Into<crate::Pixels>) -> Self {
        self.style().backdrop_blur = Some(radius.into());
        self
    }

    /// Multiplies the colors of what is drawn behind this element, after its backdrop blur,
    /// like CSS `backdrop-filter: brightness()` (Astryx patch R35).
    fn backdrop_brightness(mut self, amount: f32) -> Self {
        self.style().backdrop_brightness = Some(amount);
        self
    }

    /// Scales the contrast of what is drawn behind this element, after its backdrop blur
    /// and brightness, like CSS `backdrop-filter: contrast()` (Astryx patch R35).
    fn backdrop_contrast(mut self, amount: f32) -> Self {
        self.style().backdrop_contrast = Some(amount);
        self
    }

    /// Saturates what is drawn behind this element, after its backdrop blur, brightness
    /// and contrast, like CSS `backdrop-filter: saturate()`: 1 leaves it as it is, 0 makes
    /// it gray and 1.8 is `saturate(180%)` (Astryx patch R35).
    fn backdrop_saturate(mut self, amount: f32) -> Self {
        self.style().backdrop_saturate = Some(amount);
        self
    }

    /// Multiplies the colors of this element and its children, like CSS
    /// `filter: brightness()` (Astryx patch R3).
    fn filter_brightness(mut self, brightness: f32) -> Self {
        self.style().filter_brightness = Some(brightness);
        self
    }

    /// Desaturates this element and its children by `amount`, from 0 to 1,
    /// like CSS `filter: grayscale()` (Astryx patch R3).
    fn filter_grayscale(mut self, amount: f32) -> Self {
        self.style().filter_grayscale = Some(amount);
        self
    }

    /// Masks this element and its children's alpha with a linear gradient,
    /// like CSS `mask-image: linear-gradient(...)` (Astryx patch R3).
    fn mask_linear(mut self, mask: crate::LinearMask) -> Self {
        self.style().mask = Some(crate::LayerMask::Linear(mask));
        self
    }

    /// Masks this element and its children's alpha, like CSS `mask-image`
    /// (Astryx patch R3).
    fn mask(mut self, mask: impl Into<crate::LayerMask>) -> Self {
        self.style().mask = Some(mask.into());
        self
    }

    /// Lays this element's children out as children of its parent, with no box of its
    /// own: CSS `display: contents` (Astryx patch R7).
    fn display_contents(mut self) -> Self {
        self.style().display = Some(Display::Contents);
        self
    }

    /// Sets explicit column tracks, CSS `grid-template-columns` (Astryx patch R7):
    /// `[GridTrack::Auto, GridTrack::Fr(1.)]` is `auto 1fr`.
    fn grid_template_columns(mut self, tracks: impl IntoIterator<Item = GridTrack>) -> Self {
        self.style().grid_template_columns = Some(tracks.into_iter().collect());
        self
    }

    /// Sets explicit row tracks, CSS `grid-template-rows` (Astryx patch R7).
    fn grid_template_rows(mut self, tracks: impl IntoIterator<Item = GridTrack>) -> Self {
        self.style().grid_template_rows = Some(tracks.into_iter().collect());
        self
    }

    /// Sets how auto-placed items fill the grid, CSS `grid-auto-flow` (Astryx patch R7).
    fn grid_auto_flow(mut self, flow: GridAutoFlow) -> Self {
        self.style().grid_auto_flow = Some(flow);
        self
    }

    /// Sizes implicitly created columns, CSS `grid-auto-columns` (Astryx patch R7).
    fn grid_auto_columns(mut self, tracks: impl IntoIterator<Item = GridTrack>) -> Self {
        self.style().grid_auto_columns = Some(tracks.into_iter().collect());
        self
    }

    /// Sizes implicitly created rows, CSS `grid-auto-rows` (Astryx patch R7).
    fn grid_auto_rows(mut self, tracks: impl IntoIterator<Item = GridTrack>) -> Self {
        self.style().grid_auto_rows = Some(tracks.into_iter().collect());
        self
    }

    /// Sets the grid columns of this element.
    fn grid_cols(mut self, cols: u16) -> Self {
        self.style().grid_cols = Some(GridTemplate {
            repeat: cols,
            min_size: GridTemplateMinSize::Zero,
        });
        self
    }

    /// Sets the grid columns with min-content minimum sizing.
    /// Unlike grid_cols, it won't shrink to width 0 in AvailableSpace::MinContent constraints.
    fn grid_cols_min_content(mut self, cols: u16) -> Self {
        self.style().grid_cols = Some(GridTemplate {
            repeat: cols,
            min_size: GridTemplateMinSize::MinContent,
        });
        self
    }

    /// Sets the grid columns with max-content maximum sizing for content-based column widths.
    fn grid_cols_max_content(mut self, cols: u16) -> Self {
        self.style().grid_cols = Some(GridTemplate {
            repeat: cols,
            min_size: GridTemplateMinSize::MaxContent,
        });
        self
    }

    /// Sets the grid rows of this element.
    fn grid_rows(mut self, rows: u16) -> Self {
        self.style().grid_rows = Some(GridTemplate {
            repeat: rows,
            min_size: GridTemplateMinSize::Zero,
        });
        self
    }

    /// Sets the grid rows with min-content minimum sizing.
    /// Unlike grid_rows, it won't shrink to height 0 in AvailableSpace::MinContent constraints.
    fn grid_rows_min_content(mut self, rows: u16) -> Self {
        self.style().grid_rows = Some(GridTemplate {
            repeat: rows,
            min_size: GridTemplateMinSize::MinContent,
        });
        self
    }

    /// Sets the grid rows with max-content maximum sizing for content-based row heights.
    fn grid_rows_max_content(mut self, rows: u16) -> Self {
        self.style().grid_rows = Some(GridTemplate {
            repeat: rows,
            min_size: GridTemplateMinSize::MaxContent,
        });
        self
    }

    /// Sets the column start of this element.
    fn col_start(mut self, start: i16) -> Self {
        let grid_location = self.style().grid_location_mut();
        grid_location.column.start = GridPlacement::Line(start);
        self
    }

    /// Sets the column start of this element to auto.
    fn col_start_auto(mut self) -> Self {
        let grid_location = self.style().grid_location_mut();
        grid_location.column.start = GridPlacement::Auto;
        self
    }

    /// Sets the column end of this element.
    fn col_end(mut self, end: i16) -> Self {
        let grid_location = self.style().grid_location_mut();
        grid_location.column.end = GridPlacement::Line(end);
        self
    }

    /// Sets the column end of this element to auto.
    fn col_end_auto(mut self) -> Self {
        let grid_location = self.style().grid_location_mut();
        grid_location.column.end = GridPlacement::Auto;
        self
    }

    /// Sets the column span of this element.
    fn col_span(mut self, span: u16) -> Self {
        let grid_location = self.style().grid_location_mut();
        grid_location.column = GridPlacement::Span(span)..GridPlacement::Span(span);
        self
    }

    /// Sets the row span of this element.
    fn col_span_full(mut self) -> Self {
        let grid_location = self.style().grid_location_mut();
        grid_location.column = GridPlacement::Line(1)..GridPlacement::Line(-1);
        self
    }

    /// Sets the row start of this element.
    fn row_start(mut self, start: i16) -> Self {
        let grid_location = self.style().grid_location_mut();
        grid_location.row.start = GridPlacement::Line(start);
        self
    }

    /// Sets the row start of this element to "auto"
    fn row_start_auto(mut self) -> Self {
        let grid_location = self.style().grid_location_mut();
        grid_location.row.start = GridPlacement::Auto;
        self
    }

    /// Sets the row end of this element.
    fn row_end(mut self, end: i16) -> Self {
        let grid_location = self.style().grid_location_mut();
        grid_location.row.end = GridPlacement::Line(end);
        self
    }

    /// Sets the row end of this element to "auto"
    fn row_end_auto(mut self) -> Self {
        let grid_location = self.style().grid_location_mut();
        grid_location.row.end = GridPlacement::Auto;
        self
    }

    /// Sets the row span of this element.
    fn row_span(mut self, span: u16) -> Self {
        let grid_location = self.style().grid_location_mut();
        grid_location.row = GridPlacement::Span(span)..GridPlacement::Span(span);
        self
    }

    /// Sets the row span of this element.
    fn row_span_full(mut self) -> Self {
        let grid_location = self.style().grid_location_mut();
        grid_location.row = GridPlacement::Line(1)..GridPlacement::Line(-1);
        self
    }

    /// Draws a debug border around this element.
    #[cfg(debug_assertions)]
    fn debug(mut self) -> Self {
        self.style().debug = Some(true);
        self
    }

    /// Draws a debug border on all conforming elements below this element.
    #[cfg(debug_assertions)]
    fn debug_below(mut self) -> Self {
        self.style().debug_below = Some(true);
        self
    }
}
