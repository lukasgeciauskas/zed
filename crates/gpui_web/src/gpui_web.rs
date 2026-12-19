//! GPUI's browser platform uses one document-owned canvas and supports one top-level window.
//! Browser WebGPU is preferred by default, with an automatic WebGL2 fallback. Applications can
//! force either backend with `WebBackendPreference`, and a page can name one for an app that
//! does not (`BACKEND_PREFERENCE_PROPERTY`, Astryx patch R72). Opening a second top-level
//! window, or reopening one after it closes, returns `WebWindowError`.

pub mod canvas_fallback;

pub use canvas_fallback::CanvasFontFallback;

#[cfg(target_family = "wasm")]
mod a11y;
/// Astryx patch R81: the canvas's device-pixel size under an emulated ratio.
#[cfg(any(target_family = "wasm", test))]
mod canvas_size;
#[cfg(any(target_family = "wasm", test))]
mod a11y_map;
/// Astryx patch R59: text shaped and drawn by the browser (the `browser-text` feature).
#[cfg(feature = "browser-text")]
mod browser_text;
#[cfg(all(target_family = "wasm", not(feature = "browser-text")))]
mod canvas_text;
#[cfg(target_family = "wasm")]
mod dispatcher;
#[cfg(target_family = "wasm")]
mod display;
#[cfg(target_family = "wasm")]
mod dom_overlays;
#[cfg(target_family = "wasm")]
mod events;
#[cfg(any(all(target_family = "wasm", not(feature = "browser-text")), test))]
mod glyph_cache;
#[cfg(target_family = "wasm")]
mod http_client;
#[cfg(target_family = "wasm")]
mod ime_mirror;
#[cfg(target_family = "wasm")]
mod keyboard;
#[cfg(target_family = "wasm")]
mod logging;
/// Astryx patch R48: system notifications through the Notification API.
#[cfg(any(target_family = "wasm", test))]
mod notification_map;
#[cfg(target_family = "wasm")]
mod notifications;
#[cfg(any(target_family = "wasm", test))]
mod overlay_map;
/// Astryx patch R72: the page's backend preference and the graphics-lost event.
#[cfg(any(target_family = "wasm", test))]
mod page_backend;
#[cfg(target_family = "wasm")]
mod platform;
#[cfg(any(all(target_family = "wasm", not(feature = "browser-text")), test))]
mod run_replacements;
#[cfg(all(target_family = "wasm", not(feature = "browser-text")))]
mod text_system;
/// Astryx patch R56: what a touchscreen's pinch does over the canvas.
mod touch_zoom;
/// Astryx patch R74: the Unicode properties text asks about, from the page's RegExp.
mod unicode_props;
#[cfg(target_family = "wasm")]
mod viewport;
#[cfg(target_family = "wasm")]
pub mod web_files;
/// Astryx patch R79: which browser wheel events are a mouse wheel's notches.
#[cfg(any(target_family = "wasm", test))]
mod wheel_notch;
#[cfg(target_family = "wasm")]
mod window;

#[cfg(target_family = "wasm")]
pub use dispatcher::WebDispatcher;
#[cfg(target_family = "wasm")]
pub use display::WebDisplay;
#[cfg(target_family = "wasm")]
pub use dom_overlays::dom_host;
#[cfg(target_family = "wasm")]
pub use gpui_wgpu::WebBackendPreference;
#[cfg(target_family = "wasm")]
pub use http_client::{FetchCredentials, FetchHttpClient};
#[cfg(target_family = "wasm")]
pub use keyboard::WebKeyboardLayout;
#[cfg(target_family = "wasm")]
pub use logging::init_logging;
#[cfg(target_family = "wasm")]
pub use platform::{WebPlatform, WebWindowError};
// Astryx patch R72.
#[cfg(target_family = "wasm")]
pub use page_backend::{BACKEND_PREFERENCE_PROPERTY, GRAPHICS_LOST_EVENT};
// Astryx patch R50.
#[cfg(target_family = "wasm")]
pub use platform::GRAPHICS_UNAVAILABLE_EVENT;
pub use touch_zoom::{TouchZoom, set_touch_zoom, touch_zoom};
#[cfg(target_family = "wasm")]
pub use window::WebWindow;
