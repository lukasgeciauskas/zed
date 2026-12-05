//! Forced colors (Astryx fork patch R25).
//!
//! - `App::set_forced_colors` (or `Window::set_forced_colors`) turns forced colors on with
//!   a palette; every color an element paints is then forced at paint time as a browser
//!   forces CSS properties in forced colors mode: text to `CanvasText`, fills to `Canvas`
//!   keeping their alpha, borders (transparent ones too) to the text color, SVG fills,
//!   paths and decorations to the text color; shadows and gradients drop.
//! - `forced_color_role` paints an element as the browser paints a native one (a button,
//!   a text field, a link), `forced_bg`/`forced_text_color`/`forced_border_color` write a
//!   forced-colors rule's system colors, and `forced_color_adjust_none` opts out.
//! - `text_direction(Rtl)` puts a scroller's vertical scrollbar on its left edge.
//!
//! Click the header (or set `ASTRYX_FORCED_COLORS=off|night-sky|desert`) to switch the
//! palette; `ASTRYX_RTL=1` starts right to left.

#![cfg_attr(target_family = "wasm", no_main)]

#[path = "example_support/fonts.rs"]
mod example_support;

use gpui::{
    App, Bounds, Context, Div, ForcedColorRole, ForcedColors, Hsla, PathBuilder, SystemColor,
    TextDirection, Window, WindowBounds, WindowOptions, canvas, div, linear_color_stop,
    linear_gradient, point, prelude::*, px, rgb, size,
};
use gpui_platform::application;

/// Windows 11's "Night sky" and "Desert" contrast themes, as Chromium maps them.
fn palette(name: &str) -> Option<ForcedColors> {
    let colors: [u32; 8] = match name {
        "night-sky" => [
            0x000000, 0xFFFFFF, 0x8080FF, 0xA6A6A6, 0xD5B4FD, 0x2B2B2B, 0x000000, 0xFFEE32,
        ],
        "desert" => [
            0xFFFAEF, 0x3D3D3D, 0x0063B3, 0x676767, 0x903909, 0xFFF5E3, 0xFFFAEF, 0x202020,
        ],
        _ => return None,
    };
    let c = |i: usize| -> Hsla { rgb(colors[i]).into() };
    Some(ForcedColors::from_fn(|color| match color {
        SystemColor::Canvas | SystemColor::Field => c(0),
        SystemColor::CanvasText | SystemColor::FieldText => c(1),
        SystemColor::LinkText | SystemColor::VisitedText | SystemColor::ActiveText => c(2),
        SystemColor::GrayText => c(3),
        SystemColor::Highlight | SystemColor::SelectedItem | SystemColor::AccentColor => c(4),
        SystemColor::HighlightText
        | SystemColor::SelectedItemText
        | SystemColor::AccentColorText => c(5),
        SystemColor::ButtonFace => c(6),
        SystemColor::ButtonText | SystemColor::ButtonBorder => c(7),
        SystemColor::Mark => rgb(0xFFFF00).into(),
        SystemColor::MarkText => rgb(0x000000).into(),
    }))
}

const PALETTES: [&str; 3] = ["off", "night-sky", "desert"];

struct ForcedColorsExample {
    palette: usize,
    rtl: bool,
}

fn row(label: &'static str, sample: impl IntoElement) -> Div {
    div()
        .flex()
        .items_center()
        .gap_3()
        .child(div().w(px(220.)).child(label))
        .child(sample)
}

fn button(label: &'static str, disabled: bool) -> impl IntoElement {
    div()
        .id(label)
        .px_3()
        .py_1()
        .rounded_md()
        .bg(if disabled {
            rgb(0xc9ccd6)
        } else {
            rgb(0x3b63d9)
        })
        .text_color(if disabled {
            rgb(0x80848f)
        } else {
            rgb(0xffffff)
        })
        .shadow_sm()
        .forced_color_role(if disabled {
            ForcedColorRole::ButtonDisabled
        } else {
            ForcedColorRole::Button
        })
        .when(!disabled, |el| {
            el.hover(|s| {
                s.bg(rgb(0x2f52bd))
                    .forced_color_role(ForcedColorRole::ButtonHovered)
            })
        })
        .child(label)
}

impl Render for ForcedColorsExample {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let name = PALETTES[self.palette];
        let direction = if self.rtl {
            TextDirection::Rtl
        } else {
            TextDirection::Ltr
        };
        let forced = window.forced_colors().is_some();
        div()
            .size_full()
            .bg(rgb(0xf4f5f8))
            .text_color(rgb(0x1d2230))
            .text_sm()
            .flex()
            .flex_col()
            .child(
                div()
                    .id("header")
                    .p_3()
                    .bg(rgb(0x1d2230))
                    .text_color(rgb(0xffffff))
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.palette = (this.palette + 1) % PALETTES.len();
                        cx.set_forced_colors(palette(PALETTES[this.palette]));
                    }))
                    .child(format!(
                        "Forced colors: {name} ({}). Click to switch.",
                        if forced { "active" } else { "none" }
                    )),
            )
            .child(
                div()
                    .p_4()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(row(
                        "A card: fill, shadow, no border",
                        div()
                            .w(px(160.))
                            .h(px(36.))
                            .rounded_lg()
                            .bg(rgb(0xffffff))
                            .shadow_md()
                            .p_2()
                            .child("Canvas, no shadow"),
                    ))
                    .child(row(
                        "A transparent border",
                        div()
                            .w(px(160.))
                            .h(px(36.))
                            .rounded_lg()
                            .bg(rgb(0xe3e8ff))
                            .border_1()
                            .border_color(gpui::transparent_black())
                            .p_2()
                            .child("Shows in forced colors"),
                    ))
                    .child(row(
                        "A faint tint (alpha 0.3)",
                        div()
                            .w(px(160.))
                            .h(px(36.))
                            .rounded_lg()
                            .bg(gpui::hsla(0.6, 0.9, 0.5, 0.3))
                            .p_2()
                            .child("Canvas at 0.3"),
                    ))
                    .child(row(
                        "A gradient",
                        div()
                            .w(px(160.))
                            .h(px(36.))
                            .rounded_lg()
                            .bg(linear_gradient(
                                90.,
                                linear_color_stop(rgb(0xff7a59), 0.),
                                linear_color_stop(rgb(0x7a5cff), 1.),
                            )),
                    ))
                    .child(row(
                        "Buttons (role Button)",
                        div()
                            .flex()
                            .gap_2()
                            .child(button("Save", false))
                            .child(button("Disabled", true)),
                    ))
                    .child(row(
                        "A text field (role Field)",
                        div()
                            .w(px(200.))
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .bg(rgb(0xffffff))
                            .border_1()
                            .border_color(rgb(0xb8bfd0))
                            .forced_color_role(ForcedColorRole::Field)
                            .child(
                                div()
                                    .text_color(rgb(0x9aa0ae))
                                    .forced_color_role(ForcedColorRole::Placeholder)
                                    .child("Placeholder"),
                            ),
                    ))
                    .child(row(
                        "A link (role Link)",
                        div()
                            .text_color(rgb(0x3b63d9))
                            .underline()
                            .forced_color_role(ForcedColorRole::Link)
                            .child("Read the docs"),
                    ))
                    .child(row(
                        "A selected row (forced_bg Highlight)",
                        div()
                            .w(px(200.))
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .bg(rgb(0xdde6ff))
                            .text_color(rgb(0x1d2230))
                            .forced_bg(SystemColor::Highlight)
                            .forced_text_color(SystemColor::HighlightText)
                            .child("Selected option"),
                    ))
                    .child(row(
                        "A swatch (forced-color-adjust: none)",
                        div().flex().gap_1().forced_color_adjust_none().children(
                            [0xe5484d, 0xf5a524, 0x30a46c, 0x3b63d9]
                                .map(|c| div().size(px(24.)).rounded_sm().bg(rgb(c))),
                        ),
                    ))
                    .child(row(
                        "A path (follows the text color)",
                        canvas(
                            |_, _, _| {},
                            |bounds, _, window, _| {
                                let mut path = PathBuilder::fill();
                                let o = bounds.origin;
                                path.move_to(point(o.x, o.y + px(24.)));
                                path.line_to(point(o.x + px(14.), o.y));
                                path.line_to(point(o.x + px(28.), o.y + px(24.)));
                                path.close();
                                if let Ok(path) = path.build() {
                                    window.paint_path(path, rgb(0x30a46c));
                                }
                            },
                        )
                        .size(px(28.)),
                    ))
                    .child(row(
                        "A scroller (click to flip direction)",
                        div()
                            .id("scroller")
                            .w(px(220.))
                            .h(px(80.))
                            .border_1()
                            .border_color(rgb(0xb8bfd0))
                            .overflow_y_scroll()
                            .text_direction(direction)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.rtl = !this.rtl;
                                cx.notify();
                            }))
                            .children((1..=12).map(|i| {
                                div().px_2().child(format!(
                                    "Row {i} ({})",
                                    if self.rtl { "rtl" } else { "ltr" }
                                ))
                            })),
                    )),
            )
    }
}

fn run_example() {
    application().run(|cx: &mut App| {
        if !example_support::load_fonts(cx) {
            return;
        }
        let start = std::env::var("ASTRYX_FORCED_COLORS").unwrap_or_default();
        let index = PALETTES.iter().position(|p| *p == start).unwrap_or(0);
        let rtl = std::env::var("ASTRYX_RTL").is_ok_and(|v| v == "1");
        cx.set_forced_colors(palette(PALETTES[index]));
        let bounds = Bounds::centered(None, size(px(720.0), px(640.0)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            move |_, cx| {
                cx.new(|_| ForcedColorsExample {
                    palette: index,
                    rtl,
                })
            },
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
