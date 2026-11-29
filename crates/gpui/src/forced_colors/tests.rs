//! Forced colors (Astryx patch R25): the scope's resolution against Chromium's rules, and
//! the window forcing what elements paint.

use super::*;
use crate::{
    Context, InteractiveElement as _, IntoElement, ParentElement as _, Render,
    StatefulInteractiveElement as _, Styled as _, TestAppContext, TextDirection, VisualTestContext,
    Window, div, hsla, linear_color_stop, linear_gradient, prelude::FluentBuilder as _, px, rgb,
};

/// Windows 11's "Night sky" contrast theme, as Chromium maps it to system colors.
fn night_sky() -> ForcedColors {
    let hex = |value: u32| -> Hsla { rgb(value).into() };
    ForcedColors::from_fn(|color| match color {
        SystemColor::Canvas | SystemColor::Field | SystemColor::ButtonFace => hex(0x000000),
        SystemColor::CanvasText | SystemColor::FieldText => hex(0xFFFFFF),
        SystemColor::LinkText | SystemColor::VisitedText | SystemColor::ActiveText => hex(0x8080FF),
        SystemColor::GrayText => hex(0xA6A6A6),
        SystemColor::Highlight | SystemColor::SelectedItem | SystemColor::AccentColor => {
            hex(0xD5B4FD)
        }
        SystemColor::HighlightText
        | SystemColor::SelectedItemText
        | SystemColor::AccentColorText => hex(0x2B2B2B),
        SystemColor::ButtonText | SystemColor::ButtonBorder => hex(0xFFEE32),
        SystemColor::Mark => hex(0xFFFF00),
        SystemColor::MarkText => hex(0x000000),
    })
}

fn style(f: impl FnOnce(&mut Style)) -> Style {
    let mut style = Style::default();
    f(&mut style);
    style
}

fn token() -> Hsla {
    hsla(0.6, 0.5, 0.4, 1.)
}

#[test]
fn system_colors_round_trip_their_css_names() {
    for color in SystemColor::ALL {
        assert_eq!(SystemColor::from_css_name(color.css_name()), Some(color));
    }
    assert_eq!(
        SystemColor::from_css_name(" canvastext "),
        Some(SystemColor::CanvasText)
    );
    assert_eq!(SystemColor::from_css_name("transparent"), None);
}

#[test]
fn the_page_forces_text_to_canvas_text_and_fills_to_canvas_with_their_alpha() {
    let p = night_sky();
    let root = ForcedColorScope::root(&p);
    let el = root.child(&style(|s| s.text.color = Some(token())), &p);
    assert_eq!(el.text(token()), p.get(SystemColor::CanvasText));
    // A run in another color is an authored color too.
    assert_eq!(
        el.text(hsla(0., 1., 0.5, 1.)),
        p.get(SystemColor::CanvasText)
    );
    let faint = el
        .background(hsla(0.1, 0.8, 0.5, 0.25).into())
        .and_then(|b| b.as_solid())
        .unwrap();
    assert_eq!(
        faint,
        Hsla {
            a: 0.25,
            ..p.get(SystemColor::Canvas)
        }
    );
    // Borders take the forced text color, opaque: a transparent border shows.
    assert_eq!(
        el.own_border(Some(Hsla::transparent_black())),
        Some(p.get(SystemColor::CanvasText))
    );
    assert!(el.drops_shadows());
}

#[test]
fn gradients_and_patterns_drop() {
    let p = night_sky();
    let el = ForcedColorScope::root(&p).child(&Style::default(), &p);
    let gradient = linear_gradient(
        90.,
        linear_color_stop(token(), 0.),
        linear_color_stop(hsla(0., 0., 1., 1.), 1.),
    );
    assert_eq!(el.background(gradient), None);
    assert_eq!(el.background(crate::pattern_slash(token(), 1., 4.)), None);
}

#[test]
fn a_button_role_takes_button_face_border_and_text_and_its_text_is_inherited() {
    let p = night_sky();
    let root = ForcedColorScope::root(&p);
    let button = root.child(
        &style(|s| {
            s.forced_color_role = Some(ForcedColorRole::Button);
            s.text.color = Some(token());
        }),
        &p,
    );
    assert_eq!(button.text(token()), p.get(SystemColor::ButtonText));
    assert_eq!(
        button.own_background(Some(token().into())),
        Some(p.get(SystemColor::ButtonFace).into())
    );
    assert_eq!(
        button.own_border(Some(token())),
        Some(p.get(SystemColor::ButtonBorder))
    );
    // A label inside: ButtonText is inherited, the background is not.
    let label = button.child(&style(|s| s.text.color = Some(hsla(0.3, 0.3, 0.3, 1.))), &p);
    assert_eq!(
        label.text(hsla(0.3, 0.3, 0.3, 1.)),
        p.get(SystemColor::ButtonText)
    );
    assert_eq!(
        label.own_background(Some(token().into())),
        Some(p.get(SystemColor::Canvas).into())
    );
    // An icon inside follows the forced text color.
    assert_eq!(label.fill(token()), p.get(SystemColor::ButtonText));
}

#[test]
fn hovered_and_disabled_buttons_follow_the_browsers_sheet() {
    let p = night_sky();
    let root = ForcedColorScope::root(&p);
    let hovered = root.child(
        &style(|s| s.forced_color_role = Some(ForcedColorRole::ButtonHovered)),
        &p,
    );
    assert_eq!(
        hovered.own_border(Some(token())),
        Some(p.get(SystemColor::Highlight))
    );
    let disabled = root.child(
        &style(|s| s.forced_color_role = Some(ForcedColorRole::ButtonDisabled)),
        &p,
    );
    assert_eq!(disabled.text(token()), p.get(SystemColor::GrayText));
    assert_eq!(
        disabled.own_border(Some(token())),
        Some(p.get(SystemColor::GrayText))
    );
    let field = root.child(
        &style(|s| s.forced_color_role = Some(ForcedColorRole::FieldDisabled)),
        &p,
    );
    assert_eq!(
        field.own_background(Some(token().into())),
        Some(p.get(SystemColor::ButtonFace).into())
    );
}

#[test]
fn a_rule_that_writes_system_colors_is_never_forced() {
    let p = night_sky();
    let root = ForcedColorScope::root(&p);
    let selected = root.child(
        &style(|s| {
            s.text.color = Some(token());
            s.forced_background = Some(SystemColor::Highlight);
            s.forced_text_color = Some(SystemColor::HighlightText);
            s.forced_border_color = Some(SystemColor::CanvasText);
        }),
        &p,
    );
    assert_eq!(
        selected.own_background(Some(token().into())),
        Some(p.get(SystemColor::Highlight).into())
    );
    assert_eq!(selected.text(token()), p.get(SystemColor::HighlightText));
    assert_eq!(
        selected.own_border(None),
        Some(p.get(SystemColor::CanvasText))
    );
    // A child that sets no color, or repeats its parent's, keeps HighlightText; one
    // with a color of its own is forced to the inherited forced color.
    let inherits = selected.child(&Style::default(), &p);
    assert_eq!(inherits.text(token()), p.get(SystemColor::HighlightText));
    assert_eq!(inherits.fill(token()), p.get(SystemColor::HighlightText));
    let repeats = selected.child(&style(|s| s.text.color = Some(token())), &p);
    assert_eq!(repeats.text(token()), p.get(SystemColor::HighlightText));
    let other = hsla(0.9, 0.4, 0.4, 1.);
    let own = selected.child(&style(|s| s.text.color = Some(other)), &p);
    assert_eq!(own.text(other), p.get(SystemColor::CanvasText));
    // A colored run inside the selected element is forced too.
    assert_eq!(inherits.text(other), p.get(SystemColor::CanvasText));
}

#[test]
fn opting_out_keeps_authored_colors_in_the_subtree() {
    let p = night_sky();
    let root = ForcedColorScope::root(&p);
    let none = root.child(
        &style(|s| {
            s.forced_color_adjust = Some(ForcedColorAdjust::None);
            s.text.color = Some(token());
        }),
        &p,
    );
    assert!(!none.forces());
    assert_eq!(none.text(token()), token());
    assert_eq!(none.fill(token()), token());
    assert_eq!(
        none.own_background(Some(token().into())),
        Some(token().into())
    );
    assert_eq!(none.own_border(Some(token())), Some(token()));
    assert!(!none.drops_shadows());
    let child = none.child(&Style::default(), &p);
    assert!(!child.forces());
    // An opted-out element's forced-colors rule still applies.
    let rule = none.child(
        &style(|s| s.forced_background = Some(SystemColor::Highlight)),
        &p,
    );
    assert_eq!(
        rule.own_background(Some(token().into())),
        Some(p.get(SystemColor::Highlight).into())
    );
    // A descendant that opts back in is forced again.
    let back = none.child(
        &style(|s| s.forced_color_adjust = Some(ForcedColorAdjust::Auto)),
        &p,
    );
    assert_eq!(back.text(token()), p.get(SystemColor::CanvasText));
}

#[test]
fn preserve_parent_color_keeps_the_forced_color_it_inherits() {
    let p = night_sky();
    let link = ForcedColorScope::root(&p).child(
        &style(|s| {
            s.forced_color_role = Some(ForcedColorRole::Link);
            s.text.color = Some(token());
        }),
        &p,
    );
    let preserved = link.child(
        &style(|s| s.forced_color_adjust = Some(ForcedColorAdjust::PreserveParentColor)),
        &p,
    );
    assert_eq!(preserved.text(token()), p.get(SystemColor::LinkText));
    assert_eq!(
        preserved.own_background(Some(token().into())),
        Some(token().into())
    );
}

#[test]
fn resolve_answers_per_property() {
    let p = night_sky();
    let scope = ForcedColorScope::root(&p).child(
        &style(|s| {
            s.forced_color_role = Some(ForcedColorRole::Highlight);
            s.text.color = Some(token());
        }),
        &p,
    );
    assert_eq!(
        scope.resolve(ForcedColorProperty::Text, token()),
        p.get(SystemColor::HighlightText)
    );
    assert_eq!(
        scope.resolve(ForcedColorProperty::Background, token()),
        p.get(SystemColor::Highlight)
    );
    assert_eq!(
        scope.resolve(ForcedColorProperty::Border, token()),
        p.get(SystemColor::HighlightText)
    );
    assert_eq!(
        scope.resolve(ForcedColorProperty::Fill, token()),
        p.get(SystemColor::HighlightText)
    );
}

// ---------------------------------------------------------------------------
// The window
// ---------------------------------------------------------------------------

struct Page {
    rtl: bool,
}

impl Render for Page {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .text_color(token())
            // 0: a card with a shadow, a faint fill and a transparent border.
            .child(
                div()
                    .w(px(40.))
                    .h(px(20.))
                    .bg(hsla(0.1, 0.8, 0.5, 0.5))
                    .border_1()
                    .border_color(Hsla::transparent_black())
                    .shadow_md(),
            )
            // 1: a button.
            .child(
                div()
                    .w(px(40.))
                    .h(px(20.))
                    .bg(token())
                    .forced_color_role(ForcedColorRole::Button),
            )
            // 2: a selected row.
            .child(
                div()
                    .w(px(40.))
                    .h(px(20.))
                    .bg(token())
                    .forced_bg(SystemColor::Highlight),
            )
            // 3: a swatch that opts out.
            .child(
                div()
                    .w(px(40.))
                    .h(px(20.))
                    .bg(hsla(0.3, 0.9, 0.5, 1.))
                    .forced_color_adjust_none(),
            )
            // 4: a scroller.
            .child(
                div()
                    .id("scroller")
                    .w(px(100.))
                    .h(px(50.))
                    .overflow_y_scroll()
                    .when(self.rtl, |el| el.text_direction(TextDirection::Rtl))
                    .child(div().h(px(400.)).w_full()),
            )
    }
}

fn page(
    cx: &mut TestAppContext,
    palette: Option<ForcedColors>,
    rtl: bool,
) -> &mut VisualTestContext {
    cx.update(|cx| cx.set_forced_colors(palette));
    let (_, cx) = cx.add_window_view(|_, _| Page { rtl });
    cx.run_until_parked();
    cx
}

fn solid(quad: &crate::Quad) -> Option<Hsla> {
    quad.background.as_solid()
}

#[crate::test]
fn without_forced_colors_nothing_changes(cx: &mut TestAppContext) {
    let cx = page(cx, None, false);
    let quads = cx.update(|window, _| window.painted_quads());
    assert!(quads.iter().any(|q| solid(q) == Some(token())));
    assert!(!cx.update(|window, _| window.painted_shadows()).is_empty());
}

#[crate::test]
fn forced_colors_force_fills_borders_and_drop_shadows(cx: &mut TestAppContext) {
    let p = night_sky();
    let cx = page(cx, Some(p), false);
    assert!(cx.update(|window, _| window.forced_colors().copied()) == Some(p));
    assert!(cx.update(|window, _| window.painted_shadows()).is_empty());
    let quads = cx.update(|window, _| window.painted_quads());
    let fills: Vec<Hsla> = quads.iter().filter_map(solid).collect();
    // The card: Canvas at half alpha, and its transparent border shows in CanvasText.
    assert!(fills.contains(&Hsla {
        a: 0.5,
        ..p.get(SystemColor::Canvas)
    }));
    assert!(fills.contains(&p.get(SystemColor::CanvasText)));
    // The button's face, the selected row's Highlight and the opted-out swatch.
    assert!(fills.contains(&p.get(SystemColor::ButtonFace)));
    assert!(fills.contains(&p.get(SystemColor::Highlight)));
    assert!(fills.contains(&hsla(0.3, 0.9, 0.5, 1.)));
    // Nothing paints the token any more.
    assert!(!fills.contains(&token()));
}

#[crate::test]
fn a_window_can_keep_its_own_palette(cx: &mut TestAppContext) {
    let p = night_sky();
    let cx = page(cx, Some(p), false);
    cx.update(|window, _| window.set_forced_colors(None));
    cx.run_until_parked();
    assert!(cx.update(|window, _| window.forced_colors().is_none()));
    let quads = cx.update(|window, _| window.painted_quads());
    assert!(quads.iter().any(|q| solid(q) == Some(token())));
    cx.update(|window, cx| window.follow_app_forced_colors(cx));
    cx.run_until_parked();
    assert!(cx.update(|window, _| window.forced_colors().copied()) == Some(p));
}

#[crate::test]
fn scrollbars_run_along_the_left_edge_right_to_left(cx: &mut TestAppContext) {
    let p = night_sky();
    let cx = page(cx, Some(p), true);
    let scale = cx.update(|window, _| window.scale_factor());
    let quads = cx.update(|window, _| window.painted_quads());
    // The forced track: ButtonFace with a ButtonText outline, at the scroller's left.
    let track = quads
        .iter()
        .find(|q| {
            solid(q) == Some(p.get(SystemColor::ButtonFace))
                && q.border_color == p.get(SystemColor::ButtonText)
        })
        .expect("the forced scrollbar track");
    assert_eq!(track.bounds.origin.x.0 / scale, 0.);
    assert_eq!(track.bounds.size.width.0 / scale, 12.);
}

#[crate::test]
fn scrollbars_run_along_the_right_edge_left_to_right(cx: &mut TestAppContext) {
    let p = night_sky();
    let cx = page(cx, Some(p), false);
    let scale = cx.update(|window, _| window.scale_factor());
    let quads = cx.update(|window, _| window.painted_quads());
    let track = quads
        .iter()
        .find(|q| {
            solid(q) == Some(p.get(SystemColor::ButtonFace))
                && q.border_color == p.get(SystemColor::ButtonText)
        })
        .expect("the forced scrollbar track");
    assert_eq!(track.bounds.origin.x.0 / scale, 88.);
}

struct Deferred;

impl Render for Deferred {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(
            div()
                .w(px(40.))
                .h(px(20.))
                .forced_color_role(ForcedColorRole::Button)
                .text_color(token())
                .child(crate::deferred(crate::anchored().child(
                    div().w(px(30.)).h(px(10.)).border_1().border_color(token()),
                ))),
        )
    }
}

#[crate::test]
fn deferred_draws_inherit_where_they_were_deferred(cx: &mut TestAppContext) {
    let p = night_sky();
    cx.update(|cx| cx.set_forced_colors(Some(p)));
    let (_, cx) = cx.add_window_view(|_, _| Deferred);
    cx.run_until_parked();
    let quads = cx.update(|window, _| window.painted_quads());
    // The deferred box's border is its forced text color, inherited from the button.
    assert!(
        quads
            .iter()
            .any(|q| q.border_color == p.get(SystemColor::ButtonText))
    );
}

#[crate::test]
fn custom_painting_asks_the_window(cx: &mut TestAppContext) {
    let p = night_sky();
    cx.update(|cx| cx.set_forced_colors(Some(p)));
    let (_, cx) = cx.add_window_view(|_, _| Page { rtl: false });
    cx.run_until_parked();
    cx.update(|window, _| {
        assert_eq!(
            window.forced_color(ForcedColorProperty::Text, token()),
            p.get(SystemColor::CanvasText)
        );
        let kept = window.with_forced_color_adjust(ForcedColorAdjust::None, |window| {
            window.forced_color(ForcedColorProperty::Background, token())
        });
        assert_eq!(kept, token());
    });
}

struct CanvasInside;

impl Render for CanvasInside {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(
            div()
                .w(px(40.))
                .h(px(20.))
                .bg(token())
                .forced_bg(SystemColor::Highlight)
                .child(crate::canvas(|_, _, _| {}, |_, _, _, _| {}).size_full()),
        )
    }
}

/// A `canvas` paints no scope of its own: its parent's forced-colors rule is not its
/// own, so it paints no background.
#[crate::test]
fn a_canvas_child_does_not_repaint_its_parents_rule(cx: &mut TestAppContext) {
    let p = night_sky();
    cx.update(|cx| cx.set_forced_colors(Some(p)));
    let (_, cx) = cx.add_window_view(|_, _| CanvasInside);
    cx.run_until_parked();
    let quads = cx.update(|window, _| window.painted_quads());
    let highlights = quads
        .iter()
        .filter(|q| q.background.as_solid() == Some(p.get(SystemColor::Highlight)))
        .count();
    assert_eq!(highlights, 1, "the element's own fill only");
}
