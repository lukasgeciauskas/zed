//! Astryx patch R72: the page's word on which graphics backend an app starts with, and the
//! event that tells the page the one in use was lost.
//!
//! A browser can lose its graphics device after the app has drawn (CI's headless Chrome loses
//! WebGPU on SwiftShader's Vulkan after the first frame). GPUI cannot rebuild a browser device
//! in place, so it tells the page, and the page reloads with WebGL2 named here.

/// The property of the page's `window` that an app leaving the backend to GPUI
/// (`WebBackendPreference::Auto`) reads once, as it starts: `"webgl"` or `"webgpu"`, set
/// before the module runs. The web template sets `"webgl"` once WebGPU failed or was lost in
/// this version of the app, so a module that would try WebGPU first starts on WebGL2. An app
/// that names a backend itself keeps its own.
pub const BACKEND_PREFERENCE_PROPERTY: &str = "gpuiBackend";

/// The cancelable `CustomEvent` dispatched on the page's `window` once, when the graphics
/// device is lost after the app started. Its `detail` names the backend that was lost
/// (`"webgpu"` or `"webgl"`). A page that cancels it takes over (the web template reloads
/// onto WebGL2 after a lost WebGPU device); otherwise GPUI says on the page that drawing
/// stopped.
pub const GRAPHICS_LOST_EVENT: &str = "gpui:graphics-lost";

/// A backend the page can name.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PageBackend {
    WebGpu,
    WebGl,
}

impl PageBackend {
    /// The backend `value` names, ignoring case and surrounding spaces; `None` for anything
    /// else (`"auto"` included), which leaves the choice to GPUI.
    pub(crate) fn named(value: &str) -> Option<Self> {
        let value = value.trim();
        if value.eq_ignore_ascii_case("webgl") || value.eq_ignore_ascii_case("webgl2") {
            Some(Self::WebGl)
        } else if value.eq_ignore_ascii_case("webgpu") {
            Some(Self::WebGpu)
        } else {
            None
        }
    }

    /// Its name in the graphics-lost event's `detail`.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::WebGpu => "webgpu",
            Self::WebGl => "webgl",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{BACKEND_PREFERENCE_PROPERTY, GRAPHICS_LOST_EVENT, PageBackend};

    /// The web template names both (tools/web-template in Rustryx); a rename breaks its pages.
    #[test]
    fn the_names_pages_use_stay() {
        assert_eq!(BACKEND_PREFERENCE_PROPERTY, "gpuiBackend");
        assert_eq!(GRAPHICS_LOST_EVENT, "gpui:graphics-lost");
    }

    #[test]
    fn the_page_names_a_backend_or_leaves_the_choice() {
        assert_eq!(PageBackend::named("webgl"), Some(PageBackend::WebGl));
        assert_eq!(PageBackend::named(" WebGL2 "), Some(PageBackend::WebGl));
        assert_eq!(PageBackend::named("WEBGPU"), Some(PageBackend::WebGpu));
        assert_eq!(PageBackend::named("auto"), None);
        assert_eq!(PageBackend::named(""), None);
        assert_eq!(PageBackend::named("gl"), None);
        for backend in [PageBackend::WebGpu, PageBackend::WebGl] {
            assert_eq!(PageBackend::named(backend.name()), Some(backend));
        }
    }
}
