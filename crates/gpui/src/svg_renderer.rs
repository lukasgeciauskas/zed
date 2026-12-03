//! Rasterizing SVG: icons through [`Window::paint_svg`](crate::Window::paint_svg) as alpha
//! masks, and `img()` sources and clipboard images as [`RenderImage`](crate::RenderImage)s.
//!
//! A native build parses a document with usvg and draws it with resvg (`native`). A browser
//! build has the page's own SVG engine draw it (`web`, Astryx patch R58), so its module links
//! no SVG parser or rasterizer: each document is decoded once by an `<img>` and drawn on a
//! canvas at every size asked for. The types here are what the two builds share.

use crate::{DevicePixels, SharedString, Size};

#[cfg(not(target_family = "wasm"))]
mod native;
#[cfg(not(target_family = "wasm"))]
pub use native::*;

#[cfg(target_family = "wasm")]
mod web;
#[cfg(target_family = "wasm")]
pub use web::*;

// The browser build's size rules, checked natively against usvg and resvg.
#[cfg(any(test, target_family = "wasm"))]
mod root;

/// When rendering SVGs, we render them at twice the size to get a higher-quality result.
pub const SMOOTH_SVG_SCALE_FACTOR: f32 = 2.;

#[derive(Clone, PartialEq, Hash, Eq)]
#[expect(missing_docs)]
pub struct RenderSvgParams {
    pub path: SharedString,
    pub size: Size<DevicePixels>,
}

/// The font of an SVG `<text>` element, as the values of its presentation attributes.
#[derive(Clone, Copy, Debug)]
pub struct SvgTextFont<'a> {
    /// The `font-family` list.
    pub family: &'a str,
    /// The `font-size`, in pixels.
    pub size: f32,
    /// The `font-weight`.
    pub weight: &'a str,
    /// The `font-style`.
    pub style: &'a str,
}

/// The size in which to rasterize the SVG.
#[derive(Clone, Copy)]
pub enum SvgSize {
    /// A width in device pixels. The SVG retains its aspect ratio.
    Size(Size<DevicePixels>),
    /// An exact width and height in device pixels.
    ExactSize(Size<DevicePixels>),
    /// A logical scaling factor to apply to the size provided by the SVG.
    ScaleFactor(f32),
}

impl From<f32> for SvgSize {
    fn from(scale_factor: f32) -> Self {
        Self::ScaleFactor(scale_factor)
    }
}
