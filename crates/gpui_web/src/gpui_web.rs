//! GPUI's browser platform uses one document-owned canvas and supports one top-level window.
//! Browser WebGPU is preferred by default, with an automatic WebGL2 fallback. Applications can
//! force either backend with `WebBackendPreference`. Opening a second top-level window, or
//! reopening one after it closes, returns `WebWindowError`.

pub mod canvas_fallback;

pub use canvas_fallback::CanvasFontFallback;

#[cfg(target_family = "wasm")]
mod a11y;
#[cfg(any(target_family = "wasm", test))]
mod a11y_map;
#[cfg(target_family = "wasm")]
mod canvas_text;
#[cfg(target_family = "wasm")]
mod dispatcher;
#[cfg(target_family = "wasm")]
mod display;
#[cfg(target_family = "wasm")]
mod dom_overlays;
#[cfg(target_family = "wasm")]
mod events;
#[cfg(any(target_family = "wasm", test))]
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
#[cfg(target_family = "wasm")]
mod platform;
#[cfg(any(target_family = "wasm", test))]
mod run_replacements;
#[cfg(target_family = "wasm")]
mod text_system;
/// Astryx patch R56: what a touchscreen's pinch does over the canvas.
mod touch_zoom;
#[cfg(target_family = "wasm")]
mod viewport;
#[cfg(target_family = "wasm")]
pub mod web_files;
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
// Astryx patch R50.
#[cfg(target_family = "wasm")]
pub use platform::GRAPHICS_UNAVAILABLE_EVENT;
pub use touch_zoom::{TouchZoom, set_touch_zoom, touch_zoom};
#[cfg(target_family = "wasm")]
pub use window::WebWindow;
