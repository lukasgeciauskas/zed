//! Right to left, blocks and flex columns start their inline axis on the right (Astryx
//! patch R27).

use crate::{
    AnyElement, Context, Div, Hsla, InteractiveElement as _, IntoElement, ParentElement, Render,
    StatefulInteractiveElement as _, Styled, TestAppContext, TextDirection, VisualTestContext,
    Window, div, hsla, px, util::FluentBuilder as _,
};

/// The probe's color: the one quad each test looks for.
fn probe() -> Hsla {
    hsla(0.6, 0.8, 0.5, 1.)
}

/// A 50 x 10 child with the probe's color.
fn child() -> Div {
    div().w(px(50.)).h(px(10.)).bg(probe())
}

struct Page {
    build: fn() -> AnyElement,
}

impl Render for Page {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().w(px(200.)).child((self.build)())
    }
}

/// The probe's left edge and width, in logical pixels.
fn probe_x(cx: &mut TestAppContext, build: fn() -> AnyElement) -> (f32, f32) {
    let (_, cx): (_, &mut VisualTestContext) = cx.add_window_view(|_, _| Page { build });
    cx.run_until_parked();
    let scale = cx.update(|window, _| window.scale_factor());
    let quads = cx.update(|window, _| window.painted_quads());
    let quad = quads
        .iter()
        .find(|q| q.background.as_solid() == Some(probe()))
        .expect("the probe's quad");
    (
        quad.bounds.origin.x.0 / scale,
        quad.bounds.size.width.0 / scale,
    )
}

#[crate::test]
fn left_to_right_nothing_moves(cx: &mut TestAppContext) {
    let build = || {
        div()
            .w(px(200.))
            .flex()
            .flex_col()
            .child(child())
            .into_any_element()
    };
    assert_eq!(probe_x(cx, build), (0., 50.));
}

#[crate::test]
fn a_column_starts_its_children_on_the_right(cx: &mut TestAppContext) {
    let build = || {
        div()
            .w(px(200.))
            .flex()
            .flex_col()
            .text_direction(TextDirection::Rtl)
            .child(child())
            .into_any_element()
    };
    assert_eq!(probe_x(cx, build), (150., 50.));
}

#[crate::test]
fn a_block_starts_its_children_on_the_right(cx: &mut TestAppContext) {
    let build = || {
        div()
            .w(px(200.))
            .text_direction(TextDirection::Rtl)
            .child(child())
            .into_any_element()
    };
    assert_eq!(probe_x(cx, build), (150., 50.));
}

#[crate::test]
fn the_direction_is_inherited(cx: &mut TestAppContext) {
    let build = || {
        div()
            .w(px(200.))
            .text_direction(TextDirection::Rtl)
            .child(div().flex().flex_col().child(div().child(child())))
            .into_any_element()
    };
    assert_eq!(probe_x(cx, build), (150., 50.));
}

#[crate::test]
fn padding_bounds_the_inline_axis(cx: &mut TestAppContext) {
    let build = || {
        div()
            .w(px(200.))
            .pl(px(10.))
            .pr(px(30.))
            .flex()
            .flex_col()
            .text_direction(TextDirection::Rtl)
            .child(child())
            .into_any_element()
    };
    // The content box runs from 10 to 170.
    assert_eq!(probe_x(cx, build), (120., 50.));
}

#[crate::test]
fn items_end_is_the_left_edge(cx: &mut TestAppContext) {
    let build = || {
        div()
            .w(px(200.))
            .flex()
            .flex_col()
            .items_end()
            .text_direction(TextDirection::Rtl)
            .child(child())
            .into_any_element()
    };
    assert_eq!(probe_x(cx, build), (0., 50.));
}

#[crate::test]
fn centered_and_stretched_children_stay(cx: &mut TestAppContext) {
    let centered = || {
        div()
            .w(px(200.))
            .flex()
            .flex_col()
            .items_center()
            .text_direction(TextDirection::Rtl)
            .child(child())
            .into_any_element()
    };
    assert_eq!(probe_x(cx, centered), (75., 50.));
    let stretched = || {
        div()
            .w(px(200.))
            .flex()
            .flex_col()
            .text_direction(TextDirection::Rtl)
            .child(div().h(px(10.)).bg(probe()))
            .into_any_element()
    };
    assert_eq!(probe_x(cx, stretched), (0., 200.));
}

#[crate::test]
fn a_physical_margin_stays_physical(cx: &mut TestAppContext) {
    let build = || {
        div()
            .w(px(200.))
            .flex()
            .flex_col()
            .text_direction(TextDirection::Rtl)
            .child(child().mr(px(20.)))
            .into_any_element()
    };
    assert_eq!(probe_x(cx, build), (130., 50.));
}

#[crate::test]
fn rows_stay_left_to_right(cx: &mut TestAppContext) {
    // Rustryx mirrors its rows itself (`flex_row_reverse`).
    let build = || {
        div()
            .w(px(200.))
            .flex()
            .text_direction(TextDirection::Rtl)
            .child(child())
            .into_any_element()
    };
    assert_eq!(probe_x(cx, build), (0., 50.));
}

#[crate::test]
fn an_absolute_child_keeps_its_insets(cx: &mut TestAppContext) {
    let build = || {
        div()
            .relative()
            .w(px(200.))
            .h(px(40.))
            .text_direction(TextDirection::Rtl)
            .child(child().absolute().left(px(5.)).top_0())
            .into_any_element()
    };
    assert_eq!(probe_x(cx, build), (5., 50.));
}

#[crate::test]
fn right_to_left_truncation_keeps_the_end_of_left_to_right_text(cx: &mut TestAppContext) {
    use crate::{StyledText, TextLayout};
    use std::cell::RefCell;
    use std::rc::Rc;

    struct Truncated {
        rtl: bool,
        layout: Rc<RefCell<Option<TextLayout>>>,
    }
    impl Render for Truncated {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let text = StyledText::new("Hello world, this is a long line of text");
            *self.layout.borrow_mut() = Some(text.layout().clone());
            div()
                .w(px(80.))
                .when(self.rtl, |d| d.text_direction(TextDirection::Rtl))
                .child(div().truncate().child(text))
        }
    }
    for (rtl, ellipsis_first) in [(false, false), (true, true)] {
        let layout = Rc::new(RefCell::new(None));
        let (_, vcx): (_, &mut VisualTestContext) = cx.add_window_view({
            let layout = layout.clone();
            move |_, _| Truncated { rtl, layout }
        });
        vcx.run_until_parked();
        let shown = layout.borrow().as_ref().unwrap().text();
        assert!(shown.contains('…'), "{shown}");
        assert_eq!(shown.starts_with('…'), ellipsis_first, "{shown}");
        if rtl {
            assert!(shown.ends_with("of text"), "{shown}");
        }
    }
}

#[crate::test]
fn a_box_that_scrolls_sideways_keeps_its_content_at_the_left(cx: &mut TestAppContext) {
    let build = || {
        div()
            .w(px(200.))
            .text_direction(TextDirection::Rtl)
            .child(
                div()
                    .id("scroller")
                    .w(px(100.))
                    .overflow_x_scroll()
                    .child(div().w(px(300.)).h(px(10.)).bg(probe())),
            )
            .into_any_element()
    };
    // The scroller sits at the right of its block; its wide content starts at its left.
    assert_eq!(probe_x(cx, build), (100., 300.));
}

#[crate::test]
fn a_clamped_paragraph_keeps_its_first_lines_right_to_left(cx: &mut TestAppContext) {
    use crate::{StyledText, TextLayout};
    use std::cell::RefCell;
    use std::rc::Rc;

    struct Clamped {
        layout: Rc<RefCell<Option<TextLayout>>>,
    }
    impl Render for Clamped {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let text = StyledText::new(
                "A longer paragraph that is clamped to two lines. Everything after the second \
                 line is cut, and an ellipsis shows that more text follows",
            );
            *self.layout.borrow_mut() = Some(text.layout().clone());
            div()
                .w(px(120.))
                .text_direction(TextDirection::Rtl)
                .child(div().line_clamp(2).text_ellipsis().child(text))
        }
    }
    let layout = Rc::new(RefCell::new(None));
    let (_, vcx): (_, &mut VisualTestContext) = cx.add_window_view({
        let layout = layout.clone();
        move |_, _| Clamped { layout }
    });
    vcx.run_until_parked();
    let shown = layout.borrow().as_ref().unwrap().text();
    assert!(shown.starts_with("A longer"), "{shown}");
    assert!(shown.ends_with('…'), "{shown}");
}
