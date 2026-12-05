//! The system tray and desktop notifications (Astryx fork patches R47 and R48), as LAM ASM's
//! desktop app uses them: a green, amber or red icon with a tooltip, a menu (open the window,
//! change the status, notify, close the window, quit), a click on the icon that opens the window,
//! the window closing to the tray (`QuitMode::Default` keeps an app with a tray icon running),
//! and a notification whose click opens the window again. The browser has no tray: there the
//! example says so. `cargo run -p gpui --example astryx_tray`.

#![cfg_attr(target_family = "wasm", no_main)]

#[path = "example_support/fonts.rs"]
mod example_support;

use gpui::{
    App, Bounds, Context, SharedString, SystemNotificationAction, TrayEvent, TrayIcon,
    TrayIconImage, TrayMenuItem, Window, WindowBounds, WindowOptions, div, prelude::*, px, rgb,
    size,
};
use gpui_platform::application;

/// The three states, as LAM ASM's tray shows them: connected, something to look at, not
/// connected.
const STATES: [(&str, [u8; 3]); 3] = [
    ("LAM ASM: 2 of 2 accounts connected", [0x3f, 0xb9, 0x50]),
    ("LAM ASM: connecting…", [0xd2, 0x99, 0x22]),
    ("LAM ASM: this PC is not linked", [0xf8, 0x51, 0x49]),
];

/// LAM ASM's tray picture: an accent ring with a status dot at the bottom right.
fn picture(dot: [u8; 3]) -> TrayIconImage {
    const SIZE: u32 = 32;
    let mut pixels = vec![0u8; (SIZE * SIZE * 4) as usize];
    for y in 0..SIZE {
        for x in 0..SIZE {
            let distance =
                |cx: f32, cy: f32| ((x as f32 - cx).powi(2) + (y as f32 - cy).powi(2)).sqrt();
            let ring = distance(15.5, 15.5);
            let colour = if distance(24.0, 24.0) <= 5.5 {
                Some([dot[0], dot[1], dot[2]])
            } else if distance(24.0, 24.0) <= 7.0 {
                Some([0x0b, 0x0d, 0x0f])
            } else if (11.5..=15.0).contains(&ring) {
                Some([0x00, 0xa0, 0xd0])
            } else if ring < 11.5 {
                Some([0x11, 0x14, 0x17])
            } else {
                None
            };
            if let Some([r, g, b]) = colour {
                let offset = ((y * SIZE + x) * 4) as usize;
                pixels[offset..offset + 4].copy_from_slice(&[r, g, b, 0xff]);
            }
        }
    }
    TrayIconImage::from_rgba(SIZE, SIZE, pixels).expect("a 32 by 32 picture")
}

fn tray_icon(state: usize, notifications: bool) -> TrayIcon {
    let (tooltip, colour) = STATES[state];
    TrayIcon::new(picture(colour)).tooltip(tooltip).menu([
        TrayMenuItem::action("open", "Open LAM ASM"),
        TrayMenuItem::submenu(
            "Status",
            STATES.iter().enumerate().map(|(index, (label, _))| {
                TrayMenuItem::action(
                    format!("state-{index}"),
                    label.trim_start_matches("LAM ASM: "),
                )
                .checked(index == state)
            }),
        ),
        TrayMenuItem::action("alerts", "Notifications").checked(notifications),
        TrayMenuItem::action("notify", "Show a notification").enabled(notifications),
        TrayMenuItem::separator(),
        TrayMenuItem::action("close", "Close the window"),
        TrayMenuItem::action("quit", "Quit"),
    ])
}

struct TrayExample {
    status: SharedString,
}

impl Render for TrayExample {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let supported = cx.tray_icon_supported();
        div()
            .flex()
            .flex_col()
            .size_full()
            .gap_3()
            .p_8()
            .bg(rgb(0x111417))
            .text_color(rgb(0xe6e9ec))
            .child(div().text_2xl().child("The system tray"))
            .child(div().text_sm().text_color(rgb(0x9aa4ad)).child(if supported {
                "Close this window: the app stays in the tray. Click the icon to open it again; \
                 right-click it for its menu."
            } else {
                "This platform has no system tray."
            }))
            .child(div().mt_2().p_4().rounded_md().bg(rgb(0x1b2026)).child(self.status.clone()))
    }
}

fn open_window(cx: &mut App) {
    if let Some(window) = cx.windows().into_iter().next() {
        window
            .update(cx, |_, window, _| window.activate_window())
            .ok();
        return;
    }
    let bounds = Bounds::centered(None, size(px(520.), px(260.)), cx);
    cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            ..Default::default()
        },
        |_, cx| {
            cx.new(|_| TrayExample {
                status: "In the tray.".into(),
            })
        },
    )
    .detach_and_log_err(cx);
}

fn run_example() {
    application().run(|cx: &mut App| {
        if !example_support::load_fonts(cx) {
            return;
        }
        cx.set_app_identity("dev.zed.gpui.astryx-tray", "GPUI tray");
        let mut state = 0;
        let mut notifications = true;
        if let Err(error) = cx.set_tray_icon(tray_icon(state, notifications)) {
            eprintln!("no tray icon: {error}");
        }
        cx.on_tray_event(move |event, cx| match event {
            TrayEvent::Click | TrayEvent::DoubleClick => open_window(cx),
            TrayEvent::MenuItem(id) => match id.as_ref() {
                "open" => open_window(cx),
                "alerts" => {
                    notifications = !notifications;
                    cx.set_tray_icon(tray_icon(state, notifications)).ok();
                }
                "notify" => {
                    cx.show_notification(
                        "Demo stopped reporting",
                        "Check that its MetaTrader terminal is open and LAM ASM is on a chart.",
                        [SystemNotificationAction {
                            id: "open".into(),
                            label: "Open LAM ASM".into(),
                        }],
                        |_action, cx| open_window(cx),
                    );
                }
                "close" => {
                    for window in cx.windows() {
                        window
                            .update(cx, |_, window, _| window.remove_window())
                            .ok();
                    }
                }
                "quit" => cx.quit(),
                other => {
                    if let Some(index) = other
                        .strip_prefix("state-")
                        .and_then(|index| index.parse::<usize>().ok())
                    {
                        state = index.min(STATES.len() - 1);
                        cx.set_tray_icon(tray_icon(state, notifications)).ok();
                    }
                }
            },
        });
        cx.request_notification_permission().detach();
        open_window(cx);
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
