//! Scroll snapping (Astryx patch R42) and smooth scrolling (Astryx patch R43) in a window:
//! positions after gestures, wheels, keys, scrollbars, scripts and layout changes, on the
//! test executor's clock.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::Duration,
};

use crate::{
    Context, InteractiveElement as _, IntoElement, Modifiers, MouseButton, MouseDownEvent,
    MouseUpEvent, ParentElement as _, Pixels, Point, Render, ScrollBehavior, ScrollDelta,
    ScrollDirection, ScrollEvent, ScrollGranularity, ScrollHandle, StatefulInteractiveElement as _,
    Styled as _, TestAppContext, TouchPhase, UniformListScrollHandle, VisualTestContext, Window,
    div, point, px, uniform_list, util::FluentBuilder as _,
};

/// A strip of items as long as its viewport, each snapping at its start: a carousel
/// (horizontal) or a list (vertical).
struct Strip {
    handle: ScrollHandle,
    vertical: bool,
    snap: bool,
    mandatory: bool,
    smooth_style: bool,
    /// The viewport's and each item's length.
    size: Rc<Cell<f32>>,
    /// The items, by id.
    items: Rc<RefCell<Vec<usize>>>,
}

impl Render for Strip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let size = self.size.get();
        let vertical = self.vertical;
        let strip = div().id("strip").track_scroll(&self.handle).flex();
        let strip = if vertical {
            strip
                .flex_col()
                .overflow_y_scroll()
                .w(px(100.))
                .h(px(size))
                .when(self.snap, |el| el.snap_y())
        } else {
            strip
                .flex_row()
                .overflow_x_scroll()
                .w(px(size))
                .h(px(100.))
                .when(self.snap, |el| el.snap_x())
        };
        strip
            .when(self.mandatory, |el| el.snap_mandatory())
            .when(self.smooth_style, |el| el.scroll_smooth())
            .children(self.items.borrow().iter().map(|id| {
                let item = div().id(("item", *id)).flex_none().snap_start();
                if vertical {
                    item.w_full().h(px(size))
                } else {
                    item.h_full().w(px(size))
                }
            }))
    }
}

struct Setup {
    vertical: bool,
    snap: bool,
    mandatory: bool,
    smooth_style: bool,
    size: f32,
    count: usize,
}

impl Default for Setup {
    fn default() -> Self {
        Self {
            vertical: false,
            snap: true,
            mandatory: true,
            smooth_style: false,
            size: 200.,
            count: 10,
        }
    }
}

struct Fixture<'a> {
    cx: &'a mut VisualTestContext,
    handle: ScrollHandle,
    size: Rc<Cell<f32>>,
    items: Rc<RefCell<Vec<usize>>>,
}

fn strip(cx: &mut TestAppContext, setup: Setup) -> Fixture<'_> {
    let handle = ScrollHandle::new();
    let size = Rc::new(Cell::new(setup.size));
    let items = Rc::new(RefCell::new((0..setup.count).collect::<Vec<_>>()));
    let (_, cx) = cx.add_window_view({
        let (handle, size, items) = (handle.clone(), size.clone(), items.clone());
        move |_, _| Strip {
            handle,
            vertical: setup.vertical,
            snap: setup.snap,
            mandatory: setup.mandatory,
            smooth_style: setup.smooth_style,
            size,
            items,
        }
    });
    cx.run_until_parked();
    let mut fixture = Fixture {
        cx,
        handle,
        size,
        items,
    };
    fixture.frame();
    fixture
}

impl Fixture<'_> {
    /// Draws a frame at the clock's time.
    fn frame(&mut self) {
        self.cx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
        });
    }

    fn wait(&mut self, ms: u64) {
        self.cx.executor().advance_clock(Duration::from_millis(ms));
        self.cx.run_until_parked();
    }

    /// Frames 16 ms apart until nothing animates, then one more.
    fn settle(&mut self) {
        for _ in 0..400 {
            self.frame();
            if !self.handle.is_scroll_animating() {
                break;
            }
            self.wait(16);
        }
        self.frame();
    }

    /// The scroll position on the strip's axis.
    fn at(&self) -> f32 {
        let offset = self.handle.offset();
        -f32::from(if offset.y != px(0.) {
            offset.y
        } else {
            offset.x
        })
    }

    fn scroll(&mut self, delta: Point<f32>, phase: TouchPhase) {
        self.cx.simulate_event(ScrollEvent {
            position: point(px(50.), px(50.)),
            delta: ScrollDelta::Pixels(point(px(delta.x), px(delta.y))),
            modifiers: Modifiers::default(),
            touch_phase: phase,
            ..Default::default()
        });
    }

    fn notch(&mut self, lines: f32) {
        self.cx.simulate_event(ScrollEvent {
            position: point(px(50.), px(50.)),
            delta: ScrollDelta::Lines(point(0., lines)),
            modifiers: Modifiers::default(),
            touch_phase: TouchPhase::Moved,
            ..Default::default()
        });
    }

    /// A trackpad swipe of `distance` toward the end in steps, released without momentum.
    fn swipe(&mut self, steps: &[f32]) {
        for (index, step) in steps.iter().enumerate() {
            let phase = if index == 0 {
                TouchPhase::Started
            } else {
                TouchPhase::Moved
            };
            self.scroll(point(-step, 0.), phase);
            self.wait(8);
        }
        self.scroll(point(0., 0.), TouchPhase::Ended);
    }
}

fn close(actual: f32, expected: f32) -> bool {
    (actual - expected).abs() < 0.01
}

#[crate::test]
fn a_released_swipe_rests_on_the_nearest_snap_position(cx: &mut TestAppContext) {
    let mut strip = strip(cx, Setup::default());
    strip.swipe(&[80., 40.]);
    assert!(
        close(strip.at(), 120.),
        "the swipe moved it: {}",
        strip.at()
    );
    // The gesture ends after a pause of 100 ms; until then nothing snaps.
    strip.wait(50);
    strip.frame();
    assert!(close(strip.at(), 120.));
    assert!(!strip.handle.is_scroll_animating());
    strip.wait(50);
    assert!(strip.handle.is_scroll_animating(), "the snap began");
    // Chromium's `SnapAtScrollEnd` animation: ease-in-out, 12 frames (200 ms) for 80 px.
    strip.frame();
    assert!(
        close(strip.at(), 120.),
        "its first frame is where it starts: {}",
        strip.at()
    );
    strip.wait(100);
    strip.frame();
    let halfway = strip.at();
    assert!(
        close(halfway, 160.),
        "ease-in-out is half way at half time: {halfway}"
    );
    strip.wait(100);
    strip.frame();
    assert!(close(strip.at(), 200.), "{}", strip.at());
    assert!(!strip.handle.is_scroll_animating());
}

#[crate::test]
fn proximity_snaps_only_near_a_snap_position(cx: &mut TestAppContext) {
    let mut strip = strip(
        cx,
        Setup {
            mandatory: false,
            ..Default::default()
        },
    );
    // 100 px from both neighbours, beyond a third of the 200 px snapport: it stays.
    strip.swipe(&[60., 40.]);
    strip.wait(150);
    strip.settle();
    assert!(close(strip.at(), 100.), "{}", strip.at());
    // 50 px from the next one: it snaps.
    strip.swipe(&[50.]);
    strip.wait(150);
    strip.settle();
    assert!(close(strip.at(), 200.), "{}", strip.at());
}

#[crate::test]
fn a_held_finger_does_not_snap(cx: &mut TestAppContext) {
    let mut strip = strip(cx, Setup::default());
    strip.scroll(point(-120., 0.), TouchPhase::Started);
    strip.wait(400);
    strip.settle();
    assert!(close(strip.at(), 120.), "still touching: {}", strip.at());
    strip.scroll(point(0., 0.), TouchPhase::Ended);
    strip.wait(150);
    strip.settle();
    assert!(close(strip.at(), 200.), "{}", strip.at());
}

#[crate::test]
fn a_wheel_notch_goes_to_the_next_snap_position(cx: &mut TestAppContext) {
    let mut strip = strip(cx, Setup::default());
    // A horizontal strip takes a vertical wheel; a notch down goes one item on.
    strip.notch(-1.);
    assert!(strip.handle.is_scroll_animating());
    strip.settle();
    assert!(close(strip.at(), 200.), "{}", strip.at());
    // Two notches in a row go two items on, the second retargeting the first's animation.
    strip.notch(-1.);
    strip.frame();
    strip.wait(16);
    strip.frame();
    strip.notch(-1.);
    assert_eq!(strip.handle.target_offset(), point(px(-600.), px(0.)));
    strip.settle();
    assert!(close(strip.at(), 600.), "{}", strip.at());
    // And back.
    strip.notch(1.);
    strip.settle();
    assert!(close(strip.at(), 400.), "{}", strip.at());
}

#[crate::test]
fn momentum_aims_at_the_snap_position_it_predicts(cx: &mut TestAppContext) {
    let mut strip = strip(cx, Setup::default());
    strip.scroll(point(-50., 0.), TouchPhase::Started);
    strip.scroll(point(-50., 0.), TouchPhase::Moved);
    strip.scroll(point(0., 0.), TouchPhase::Ended);
    // Momentum: the first delta cannot predict anything yet.
    strip.scroll(point(-40., 0.), TouchPhase::Moved);
    assert!(close(strip.at(), 140.), "{}", strip.at());
    // 40 then 30 decays by 0.75: it would come to rest 120 px on, at 260, nearest 200.
    strip.scroll(point(-30., 0.), TouchPhase::Moved);
    assert!(strip.handle.is_scroll_animating(), "a snap fling took over");
    let caught = strip.at();
    assert!(
        caught > 140. && caught < 200.,
        "its first frame moved: {caught}"
    );
    // The rest of the momentum is dropped, its last step (a touch fling's `Ended`) too.
    strip.scroll(point(-20., 0.), TouchPhase::Moved);
    strip.scroll(point(-10., 0.), TouchPhase::Ended);
    assert!(close(strip.at(), caught), "{}", strip.at());
    strip.settle();
    assert!(close(strip.at(), 200.), "{}", strip.at());
    // The gesture's end finds it resting there.
    strip.wait(150);
    strip.settle();
    assert!(close(strip.at(), 200.), "{}", strip.at());
}

#[crate::test]
fn keys_go_to_snap_positions(cx: &mut TestAppContext) {
    let mut strip = strip(
        cx,
        Setup {
            vertical: true,
            size: 100.,
            ..Default::default()
        },
    );
    let handle = strip.handle.clone();
    let key = |strip: &mut Fixture, granularity, direction| {
        let scrolled = handle.scroll_by_keyboard(granularity, direction, ScrollBehavior::Instant);
        strip.frame();
        scrolled
    };
    // An arrow: the next snap position down, though it is past 40 px.
    assert!(key(
        &mut strip,
        ScrollGranularity::Line,
        ScrollDirection::Down
    ));
    assert!(close(strip.at(), 100.), "{}", strip.at());
    // A page: the snap position within a page, at least 40% of one away.
    assert!(key(
        &mut strip,
        ScrollGranularity::Page,
        ScrollDirection::Down
    ));
    assert!(close(strip.at(), 200.), "{}", strip.at());
    // End: the last.
    assert!(key(
        &mut strip,
        ScrollGranularity::Document,
        ScrollDirection::Down
    ));
    assert!(close(strip.at(), 900.), "{}", strip.at());
    assert!(key(
        &mut strip,
        ScrollGranularity::Line,
        ScrollDirection::Up
    ));
    assert!(close(strip.at(), 800.), "{}", strip.at());
    // Smooth, a snap animates as a script's smooth scroll: sqrt(100) / 60 s.
    assert!(handle.scroll_by_keyboard(
        ScrollGranularity::Line,
        ScrollDirection::Up,
        ScrollBehavior::Auto
    ));
    strip.frame();
    assert!(close(strip.at(), 800.));
    strip.wait(167);
    strip.frame();
    assert!(close(strip.at(), 700.), "{}", strip.at());
}

#[crate::test]
fn keys_scroll_lines_and_pages_without_snapping(cx: &mut TestAppContext) {
    let mut strip = strip(
        cx,
        Setup {
            vertical: true,
            snap: false,
            ..Default::default()
        },
    );
    let handle = strip.handle.clone();
    assert!(handle.scroll_by_keyboard(
        ScrollGranularity::Line,
        ScrollDirection::Down,
        ScrollBehavior::Auto
    ));
    strip.frame();
    // A key glides as a wheel's notch does (Astryx patch R79): 150 ms eased out, 80% of the
    // way at half time (it eased in and out over 9 frames before, half way then).
    strip.wait(75);
    strip.frame();
    assert!(close(strip.at(), 32.), "80% of the way: {}", strip.at());
    // A second key goes on from the first's target.
    assert!(handle.scroll_by_keyboard(
        ScrollGranularity::Line,
        ScrollDirection::Down,
        ScrollBehavior::Auto
    ));
    strip.settle();
    assert!(close(strip.at(), 80.), "{}", strip.at());
    assert!(handle.scroll_by_keyboard(
        ScrollGranularity::Page,
        ScrollDirection::Down,
        ScrollBehavior::Instant
    ));
    strip.frame();
    assert!(close(strip.at(), 255.), "87.5% of 200: {}", strip.at());
    assert!(!handle.scroll_by_keyboard(
        ScrollGranularity::Line,
        ScrollDirection::Left,
        ScrollBehavior::Instant
    ));
}

#[crate::test]
fn scripts_snap(cx: &mut TestAppContext) {
    let mut strip = strip(cx, Setup::default());
    let handle = strip.handle.clone();
    // `scrollTo`: the nearest snap position.
    handle.scroll_to_offset(point(px(-130.), px(0.)), ScrollBehavior::Instant);
    strip.frame();
    assert!(close(strip.at(), 200.), "{}", strip.at());
    // `scrollBy`: the one nearest where the move ends.
    handle.scroll_by(point(px(260.), px(0.)), ScrollBehavior::Instant);
    strip.frame();
    assert!(close(strip.at(), 400.), "{}", strip.at());
    // Setting the offset snaps as `scrollTo` does.
    handle.set_offset(point(px(-1010.), px(0.)));
    strip.frame();
    assert!(close(strip.at(), 1000.), "{}", strip.at());
}

#[crate::test]
fn a_scrollbar_drag_snaps_when_released(cx: &mut TestAppContext) {
    let mut strip = strip(
        cx,
        Setup {
            vertical: true,
            ..Default::default()
        },
    );
    // Content 2000 tall in 200: the thumb is 20 px at the right edge.
    let x = px(100.) - super::scrollbars::thickness(crate::ScrollbarSize::Auto) / 2.;
    strip.cx.simulate_event(MouseDownEvent {
        position: point(x, px(10.)),
        button: MouseButton::Left,
        modifiers: Modifiers::default(),
        click_count: 1,
        first_mouse: false,
    });
    strip.frame();
    // 35 of the track's 180 free pixels: 350 of 1800.
    strip.cx.simulate_mouse_move(
        point(x, px(45.)),
        Some(MouseButton::Left),
        Modifiers::default(),
    );
    strip.frame();
    let dragged = strip.at();
    assert!(close(dragged, 350.), "{dragged}");
    strip.cx.simulate_event(MouseUpEvent {
        position: point(x, px(45.)),
        button: MouseButton::Left,
        modifiers: Modifiers::default(),
        click_count: 1,
    });
    strip.settle();
    assert!(close(strip.at(), 400.), "{}", strip.at());
}

#[crate::test]
fn a_resize_keeps_the_snapped_item(cx: &mut TestAppContext) {
    let mut strip = strip(cx, Setup::default());
    strip
        .handle
        .scroll_to_offset(point(px(-600.), px(0.)), ScrollBehavior::Instant);
    strip.frame();
    assert!(close(strip.at(), 600.));
    // Items and viewport grow to 300: item 3 starts at 900.
    strip.size.set(300.);
    strip.frame();
    strip.frame();
    assert!(close(strip.at(), 900.), "{}", strip.at());
}

#[crate::test]
fn inserted_content_keeps_the_snapped_item(cx: &mut TestAppContext) {
    let mut strip = strip(cx, Setup::default());
    strip
        .handle
        .scroll_to_offset(point(px(-600.), px(0.)), ScrollBehavior::Instant);
    strip.frame();
    // An item before it pushes item 3 to 800; the strip follows it.
    strip.items.borrow_mut().insert(0, 99);
    strip.frame();
    strip.frame();
    assert!(close(strip.at(), 800.), "{}", strip.at());
}

#[crate::test]
fn a_smooth_scroll_eases_as_chromium_does(cx: &mut TestAppContext) {
    let mut strip = strip(
        cx,
        Setup {
            vertical: true,
            snap: false,
            ..Default::default()
        },
    );
    strip
        .handle
        .scroll_to_offset(point(px(0.), px(-400.)), ScrollBehavior::Smooth);
    assert!(close(strip.at(), 0.), "nothing moves before a frame");
    strip.frame();
    assert!(close(strip.at(), 0.), "the first frame starts it");
    // cubic-bezier(0.4, 0, 0, 1) over sqrt(400) / 60 s.
    let duration = 20. / 60.;
    strip.wait(100);
    strip.frame();
    let expected = 400. * crate::cubic_bezier(0.4, 0., 0., 1., 0.1 / duration);
    assert!(
        (strip.at() - expected).abs() < 0.5,
        "{} vs {expected}",
        strip.at()
    );
    strip.wait(240);
    strip.frame();
    assert!(close(strip.at(), 400.), "{}", strip.at());
    assert!(!strip.handle.is_scroll_animating());
}

#[crate::test]
fn user_input_interrupts_a_smooth_scroll(cx: &mut TestAppContext) {
    let mut strip = strip(
        cx,
        Setup {
            vertical: true,
            snap: false,
            ..Default::default()
        },
    );
    strip
        .handle
        .scroll_to_offset(point(px(0.), px(-1000.)), ScrollBehavior::Smooth);
    strip.frame();
    strip.wait(100);
    strip.frame();
    let interrupted = strip.at();
    assert!(interrupted > 0. && interrupted < 1000.);
    strip.wait(120);
    strip.scroll(point(0., 30.), TouchPhase::Started);
    assert!(!strip.handle.is_scroll_animating(), "the user took over");
    assert!(close(strip.at(), interrupted - 30.), "{}", strip.at());
    strip.wait(500);
    strip.settle();
    assert!(close(strip.at(), interrupted - 30.), "{}", strip.at());
}

#[crate::test]
fn instant_scrolls_and_reduced_motion_do_not_animate(cx: &mut TestAppContext) {
    let mut strip = strip(
        cx,
        Setup {
            vertical: true,
            snap: false,
            smooth_style: true,
            ..Default::default()
        },
    );
    strip
        .handle
        .scroll_to_offset(point(px(0.), px(-300.)), ScrollBehavior::Instant);
    assert!(close(strip.at(), 300.));
    // CSS `scroll-behavior: smooth` animates a scroll asking for `Auto`.
    strip
        .handle
        .scroll_to_offset(point(px(0.), px(-500.)), ScrollBehavior::Auto);
    assert!(strip.handle.is_scroll_animating());
    strip.settle();
    assert!(close(strip.at(), 500.));
    // Reduced motion makes it instant.
    strip.cx.update(|_, cx| cx.set_reduce_motion(true));
    strip.frame();
    strip
        .handle
        .scroll_to_offset(point(px(0.), px(-100.)), ScrollBehavior::Smooth);
    assert!(!strip.handle.is_scroll_animating());
    assert!(close(strip.at(), 100.));
}

#[crate::test]
fn scrolling_to_an_item_can_be_smooth(cx: &mut TestAppContext) {
    let mut strip = strip(
        cx,
        Setup {
            vertical: true,
            snap: false,
            ..Default::default()
        },
    );
    strip.handle.scroll_to_item_with(5, ScrollBehavior::Smooth);
    strip.frame();
    assert!(strip.handle.is_scroll_animating());
    assert!(close(strip.at(), 0.));
    strip.settle();
    // The item is brought into view at the bottom, as scrolling it into view nearest does.
    assert!(close(strip.at(), 1000.), "{}", strip.at());
}

struct Anchored {
    handle: ScrollHandle,
    anchor: crate::ScrollAnchor,
}

impl Render for Anchored {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("rows")
            .track_scroll(&self.handle)
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .w(px(100.))
            .h(px(200.))
            .children((0..10usize).map(|row| {
                div()
                    .id(("row", row))
                    .flex_none()
                    .h(px(100.))
                    .when(row == 6, |el| el.anchor_scroll(Some(self.anchor.clone())))
            }))
    }
}

#[crate::test]
fn an_anchor_scrolls_into_view_smoothly(cx: &mut TestAppContext) {
    let handle = ScrollHandle::new();
    let anchor = crate::ScrollAnchor::for_handle(handle.clone());
    let (_, cx) = cx.add_window_view({
        let (handle, anchor) = (handle.clone(), anchor.clone());
        move |_, _| Anchored { handle, anchor }
    });
    cx.run_until_parked();
    let frame = |cx: &mut VisualTestContext| {
        cx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
        })
    };
    frame(cx);
    cx.update(|window, cx| {
        anchor.scroll_to_with(ScrollBehavior::Smooth, window);
        window.simulate_next_frame(cx);
    });
    assert!(handle.is_scroll_animating());
    frame(cx);
    assert_eq!(handle.offset().y, px(0.));
    // 600 px: sqrt(600) / 60 s, about 408 ms.
    cx.executor().advance_clock(Duration::from_millis(200));
    frame(cx);
    assert!(handle.offset().y < px(-300.) && handle.offset().y > px(-600.));
    cx.executor().advance_clock(Duration::from_millis(210));
    frame(cx);
    assert_eq!(handle.offset().y, px(-600.));
}

struct List {
    handle: UniformListScrollHandle,
}

impl Render for List {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size(px(200.)).child(
            uniform_list("list", 100, |range, _, _| {
                range
                    .map(|ix| div().id(("row", ix)).h(px(20.)).w_full())
                    .collect()
            })
            .track_scroll(&self.handle)
            .h(px(200.)),
        )
    }
}

#[crate::test]
fn a_uniform_list_scrolls_to_an_item_smoothly(cx: &mut TestAppContext) {
    let handle = UniformListScrollHandle::new();
    let (_, cx) = cx.add_window_view({
        let handle = handle.clone();
        move |_, _| List { handle }
    });
    cx.run_until_parked();
    let frame = |cx: &mut VisualTestContext| {
        cx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
        })
    };
    frame(cx);
    handle.scroll_to_item_with(50, crate::ScrollStrategy::Top, ScrollBehavior::Smooth);
    frame(cx);
    let base = handle.0.borrow().base_handle.clone();
    assert_eq!(base.offset().y, px(0.), "it stays put this frame");
    assert!(base.is_scroll_animating());
    // The next frame starts it: 1000 px take sqrt(1000) / 60 s, about 527 ms.
    frame(cx);
    assert_eq!(base.offset().y, px(0.));
    cx.executor().advance_clock(Duration::from_millis(200));
    frame(cx);
    let partway: Pixels = base.offset().y;
    assert!(partway < px(-500.) && partway > px(-1000.), "{partway:?}");
    cx.executor().advance_clock(Duration::from_millis(400));
    frame(cx);
    assert_eq!(base.offset().y, px(-1000.));
}
