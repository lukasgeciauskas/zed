//! What two fingers on a touchscreen do over the canvas (Astryx patch R56).
//!
//! A browser gives one element one answer: either the page zooms under a pinch, as any
//! site's does, or the element gets the fingers. GPUI's canvas took them (`touch-action:
//! none`), so an app's own pinch recognizers work and the page can never be magnified. An
//! app whose users need to zoom the page on a phone asks for that instead, before it opens
//! its window.

use std::cell::Cell;

/// What a pinch on a touchscreen does.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TouchZoom {
    /// The app gets both fingers (`touch-action: none`): its pinch recognizers work and
    /// the page is never zoomed. GPUI's behavior without this patch.
    #[default]
    App,
    /// The browser zooms the page (`touch-action: pinch-zoom`), and the page's viewport is
    /// allowed to scale: the app's touches are cancelled when a pinch begins, and one
    /// finger still pans and presses in the app.
    Page,
}

thread_local! {
    static TOUCH_ZOOM: Cell<TouchZoom> = const { Cell::new(TouchZoom::App) };
}

/// Chooses what a touchscreen's pinch does over the canvas. Call it before the app opens
/// its window: the canvas takes its `touch-action` when it is made.
pub fn set_touch_zoom(zoom: TouchZoom) {
    TOUCH_ZOOM.set(zoom);
}

/// What [`set_touch_zoom`] chose.
pub fn touch_zoom() -> TouchZoom {
    TOUCH_ZOOM.get()
}

impl TouchZoom {
    /// The canvas's `touch-action`.
    #[cfg_attr(not(target_family = "wasm"), allow(dead_code))]
    pub(crate) fn touch_action(self) -> &'static str {
        match self {
            TouchZoom::App => "none",
            TouchZoom::Page => "pinch-zoom",
        }
    }
}

/// A viewport meta tag's content without what forbids or limits scaling the page
/// (`user-scalable`, `maximum-scale`, `minimum-scale`), its other settings kept in order.
#[cfg_attr(not(target_family = "wasm"), allow(dead_code))]
pub(crate) fn scalable_viewport(content: &str) -> String {
    content
        .split(',')
        .map(str::trim)
        .filter(|setting| {
            let name = setting.split('=').next().unwrap_or_default().trim();
            !["user-scalable", "maximum-scale", "minimum-scale"]
                .iter()
                .any(|limit| name.eq_ignore_ascii_case(limit))
        })
        .filter(|setting| !setting.is_empty())
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_scalable_viewport_keeps_everything_but_the_limits() {
        assert_eq!(
            scalable_viewport(
                "width=device-width, height=device-height, initial-scale=1.0, user-scalable=0, viewport-fit=cover"
            ),
            "width=device-width, height=device-height, initial-scale=1.0, viewport-fit=cover"
        );
        assert_eq!(
            scalable_viewport("width=device-width,Maximum-Scale=1,USER-SCALABLE=no"),
            "width=device-width"
        );
        assert_eq!(scalable_viewport(""), "");
        assert_eq!(TouchZoom::default().touch_action(), "none");
        assert_eq!(TouchZoom::Page.touch_action(), "pinch-zoom");
    }
}
