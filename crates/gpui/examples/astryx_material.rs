//! Material (Astryx fork patch R88): gradients of up to five stops for backgrounds and
//! borders, a still glow around a line, a bevel and a fine grain.

#![cfg_attr(target_family = "wasm", no_main)]

#[path = "example_support/fonts.rs"]
mod example_support;

use gpui::{
    App, Background, Bounds, Context, Div, Window, WindowBounds, WindowOptions, black, div, hsla,
    linear_color_stop, linear_gradient_stops, prelude::*, px, rgb, size, white,
};
use gpui_platform::application;

struct Material;

/// White light along an edge: each stop's opacity and place.
fn metal(angle: f32, stops: [(f32, f32); 5]) -> Background {
    linear_gradient_stops(
        angle,
        stops.map(|(opacity, place)| linear_color_stop(white().opacity(opacity), place)),
    )
}

fn frame() -> Background {
    metal(
        140.,
        [
            (0.32, 0.),
            (0.17, 0.22),
            (0.13, 0.55),
            (0.18, 1.),
            (0.18, 1.),
        ],
    )
}

fn edge() -> Background {
    metal(
        180.,
        [
            (0.14, 0.),
            (0.28, 0.16),
            (0.17, 0.36),
            (0.12, 0.64),
            (0.15, 1.),
        ],
    )
}

fn slot(caption: &'static str, content: Div) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_2()
        .child(content.w(px(200.)).h(px(110.)))
        .child(div().text_sm().text_color(rgb(0x959595)).child(caption))
}

impl Render for Material {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let spectrum = linear_gradient_stops(
            90.,
            [
                linear_color_stop(rgb(0xff5a5f), 0.),
                linear_color_stop(rgb(0xf5a524), 0.25),
                linear_color_stop(rgb(0x3ecf8e), 0.5),
                linear_color_stop(rgb(0x4aa8ff), 0.75),
                linear_color_stop(rgb(0xb07cff), 1.),
            ],
        );
        div()
            .size_full()
            .p_8()
            .flex()
            .flex_wrap()
            .gap_8()
            .bg(black())
            .child(slot("five stops", div().bg(spectrum)))
            .child(slot(
                "metal border, 2 px",
                div().border_2().border_gradient(edge()),
            ))
            .child(slot(
                "rounded border",
                div()
                    .border_2()
                    .rounded(px(16.))
                    .bg(rgb(0x0a0a0a))
                    .border_gradient(spectrum),
            ))
            .child(slot(
                "frame and bevel",
                div()
                    .border_1()
                    .bg(rgb(0x090909))
                    .border_gradient(frame())
                    .bevel(white().opacity(0.07), black().opacity(0.6)),
            ))
            .child(slot(
                "a line that glows",
                div().flex().items_center().child(
                    div()
                        .w_full()
                        .h(px(2.))
                        .bg(rgb(0x3ecf8e))
                        .glow(px(14.), hsla(0.43, 0.6, 0.53, 0.55)),
                ),
            ))
            .child(slot("grain", div().bg(edge().grain(0.02))))
    }
}

fn run_example() {
    application().run(|cx: &mut App| {
        if !example_support::load_fonts(cx) {
            return;
        }
        let bounds = Bounds::centered(None, size(px(760.0), px(380.0)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            |_, cx| cx.new(|_| Material),
        )
        .detach_and_log_err(cx);
        cx.activate(true);
    });
}

#[cfg(not(target_family = "wasm"))]
fn main() {
    run_example();
}

#[cfg(target_family = "wasm")]
#[wasm_bindgen::prelude::wasm_bindgen(start)]
pub fn start() {
    gpui_platform::web_init();
    run_example();
}
