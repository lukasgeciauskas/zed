//! SVG in a browser build (Astryx patch R58): the page's own SVG engine draws it, so the module
//! links no SVG parser or rasterizer (usvg, resvg and tiny-skia in a native build).
//!
//! Each distinct document is decoded once, by an `<img>` from a `Blob` (`decode()`), which is
//! asynchronous. After that it is drawn on a canvas synchronously, at every size asked for, and
//! read back: the alpha channel for an icon's mask, BGRA for a [`RenderImage`]. The size rules
//! are native's (`super::root`): the document's size is the one usvg would give it, and a
//! rasterization is that size scaled as `rasterize_tree` scales it.
//!
//! Until a document's decode has settled, [`SvgRenderer::render_alpha_mask`] answers `Ok(None)`
//! and [`Window::paint_svg`](crate::Window::paint_svg) has the view that painted it drawn again
//! when it settles, so an icon appears a frame or so after a native one would, and an app with
//! nothing decoding draws no frames. A document that fails to decode is remembered and not tried
//! again. [`SvgRenderer::parse_svg`] keeps the bytes and starts their decode;
//! [`SvgRenderer::render_parsed`] and [`SvgRenderer::render_single_frame`] answer
//! [`SvgError::Decoding`] until it has finished, and the asset loaders await it instead.
//!
//! Differences from a native build:
//! - text in an SVG is set in the system's fonts: an `<img>` loads no web fonts, nor GPUI's
//!   bundled ones (IBM Plex Sans and Lilex), and [`SvgRenderer::measure_text_width`] measures
//!   with the page's canvas text;
//! - edges are antialiased by the browser's rasterizer (Skia in Chrome), not tiny-skia;
//! - as in any SVG drawn as an image, nothing outside the document loads (an `<image>` or a
//!   `<use>` of another file; `data:` URLs do), and scripts and animations don't run;
//! - a `width` or `height` in `em` or `ex` is sized by the browser's default font (usvg's is
//!   12 pixels, the browser's 16).
//!
//! Where the page's readback is randomized or blocked (a fingerprinting protection, Astryx
//! patch R61), nothing is read back: an icon's mask is staged for the atlas as a snapshot of the
//! canvas (`atlas_staging`), and a [`RenderImage`] holds transparent pixels and is painted
//! from the page's snapshot of it (`web_image`).

use super::{
    RenderSvgParams, SMOOTH_SVG_SCALE_FACTOR, SvgSize, SvgTextFont,
    root::{SvgRoot, raster_size},
};
use crate::{
    AssetSource, DevicePixels, EntityId, IsZero, RenderImage, Result, SendForegroundExecutor,
    SharedString, Size, atlas_staging, web_image,
};
use gpui_util::collections::FxHashMap;
use futures::channel::oneshot;
use image::{Frame, ImageBuffer};
use smallvec::SmallVec;
use std::{borrow::Cow, cell::RefCell, fmt, future::Future, sync::Arc};
use wasm_bindgen::{JsCast as _, prelude::*};
use wasm_bindgen_futures::JsFuture;
use web_sys::HtmlImageElement;

#[wasm_bindgen]
extern "C" {
    // web-sys has it only behind `web_sys_unstable_apis`; every browser has it.
    #[wasm_bindgen(js_name = "DecompressionStream")]
    type DecompressionStream;

    #[wasm_bindgen(catch, constructor, js_class = "DecompressionStream")]
    fn new(format: &str) -> Result<DecompressionStream, JsValue>;
}

/// Why an SVG could not be drawn in a browser build (usvg's error in a native one).
#[derive(Clone, Debug)]
pub enum SvgError {
    /// The page is still decoding the document: a synchronous render was asked for before its
    /// decode finished. It has been started; ask again later.
    Decoding,
    /// Not a document the browser could decode, or not an SVG document.
    Invalid(SharedString),
    /// The size asked for has no pixels.
    InvalidSize,
}

impl fmt::Display for SvgError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SvgError::Decoding => f.write_str("the browser is still decoding this SVG document"),
            SvgError::Invalid(message) => f.write_str(message),
            SvgError::InvalidSize => f.write_str("SVG has an invalid size"),
        }
    }
}

impl std::error::Error for SvgError {}

#[derive(Clone)]
/// A struct holding everything necessary to render SVGs.
pub struct SvgRenderer {
    asset_source: Arc<dyn AssetSource>,
}

/// A parsed SVG document that can be rasterized at any scale.
///
/// In a browser build it holds the document's bytes, whose decode
/// [`SvgRenderer::parse_svg`] has started; [`SvgRenderer::render_parsed`] draws it once the
/// decode has finished.
pub struct ParsedSvg {
    bytes: Arc<[u8]>,
}

thread_local! {
    /// Every document seen on this thread, by a hash of its bytes. The `<img>`s live here
    /// because JavaScript objects can't leave the thread, while an `SvgRenderer` must.
    static DECODES: RefCell<FxHashMap<u64, Decode>> = RefCell::new(FxHashMap::default());
}

enum Decode {
    /// The page is decoding it; each waiter hears when that settles, a view at most once.
    Pending {
        waiters: Vec<(Option<EntityId>, oneshot::Sender<()>)>,
    },
    Ready(Decoded),
    Failed(SharedString),
}

#[derive(Clone)]
struct Decoded {
    image: HtmlImageElement,
    /// The document's size, as usvg gives it.
    size: (f32, f32),
}

impl SvgRenderer {
    /// Creates a new SVG renderer with the provided asset source.
    pub fn new(asset_source: Arc<dyn AssetSource>) -> Self {
        Self { asset_source }
    }

    /// Parses SVG data into a [`ParsedSvg`] that can be rasterized at any scale.
    ///
    /// In a browser this checks that the document's root is an `<svg>` element, keeps the
    /// bytes and starts the page's decode; a document the page already failed to decode is an
    /// error.
    pub fn parse_svg(&self, bytes: &[u8]) -> Result<ParsedSvg, SvgError> {
        if !is_gzip(bytes) && SvgRoot::parse(bytes).is_none() {
            return Err(not_svg());
        }
        decoded(bytes)?;
        Ok(ParsedSvg {
            bytes: bytes.into(),
        })
    }

    /// Returns the advance of `text` drawn by this renderer as a single line of SVG `<text>`.
    ///
    /// In a browser it is measured with the page's canvas text (`measureText`), in the fonts
    /// the page has.
    pub fn measure_text_width(&self, text: &str, font: &SvgTextFont<'_>) -> Result<f32, SvgError> {
        let css_font = format!(
            "{} {} {}px {}",
            font.style, font.weight, font.size, font.family
        );
        web_image::with_context(|context| {
            // An invalid font is ignored by the canvas; start from a known one.
            context.set_font("10px sans-serif");
            context.set_font(&css_font);
            let metrics = context
                .measure_text(text)
                .map_err(|error| anyhow::anyhow!("measuring canvas text: {error:?}"))?;
            Ok(metrics.width() as f32)
        })
        .map_err(|error| SvgError::Invalid(error.to_string().into()))
    }

    /// Rasterizes a previously parsed SVG into an image buffer.
    ///
    /// In a browser, [`SvgError::Decoding`] until the page has decoded the document.
    pub fn render_parsed(
        &self,
        svg: &ParsedSvg,
        size: impl Into<SvgSize>,
    ) -> Result<Arc<RenderImage>, SvgError> {
        let decoded = decoded(&svg.bytes)?.ok_or(SvgError::Decoding)?;
        render_image(&decoded, size.into())
    }

    /// Renders the given bytes into an image buffer.
    ///
    /// In a browser, [`SvgError::Decoding`] until the page has decoded the document.
    pub fn render_single_frame(
        &self,
        bytes: &[u8],
        scale_factor: f32,
    ) -> Result<Arc<RenderImage>, SvgError> {
        let svg = self.parse_svg(bytes)?;
        self.render_parsed(&svg, scale_factor)
    }

    /// [`Self::render_single_frame`] once the page has decoded the document, on the main
    /// thread, for the asset loaders.
    pub(crate) fn render_single_frame_async(
        &self,
        executor: SendForegroundExecutor,
        bytes: Vec<u8>,
        scale_factor: f32,
    ) -> impl Future<Output = Result<Arc<RenderImage>, SvgError>> + Send + use<> {
        let rendered = web_image::on_main_thread(executor, move || async move {
            let decoded = settled(&bytes).await?;
            render_image(&decoded, SvgSize::ScaleFactor(scale_factor))
        });
        async move {
            rendered
                .await
                .map_err(|error| SvgError::Invalid(error.to_string().into()))?
        }
    }

    /// An icon's alpha mask, as natively; `Ok(None)` while the page decodes the document (and
    /// when there is no such asset).
    pub(crate) fn render_alpha_mask(
        &self,
        params: &RenderSvgParams,
        bytes: Option<&[u8]>,
    ) -> Result<Option<(Size<DevicePixels>, Vec<u8>)>> {
        anyhow::ensure!(!params.size.is_zero(), "can't render at a zero size");

        let render = |bytes: &[u8]| -> Result<Option<(Size<DevicePixels>, Vec<u8>)>> {
            let Some(decoded) = decoded(bytes)? else {
                return Ok(None);
            };
            // R61: where readback is noise, the mask is a snapshot the atlas copies (no bytes).
            if !atlas_staging::readback_is_trusted() {
                let (width, height, image) = snapshot(&decoded, SvgSize::Size(params.size), true)?;
                atlas_staging::stage_atlas_upload(image);
                let size = Size::new(DevicePixels(width as i32), DevicePixels(height as i32));
                return Ok(Some((size, Vec::new())));
            }
            let (width, height, pixels) = rasterize(&decoded, SvgSize::Size(params.size))?;
            let size = Size::new(DevicePixels(width as i32), DevicePixels(height as i32));
            let alpha_mask = pixels.chunks_exact(4).map(|pixel| pixel[3]).collect();
            Ok(Some((size, alpha_mask)))
        };

        if let Some(bytes) = bytes {
            render(bytes)
        } else if let Some(bytes) = self.asset_source.load(&params.path)? {
            render(&bytes)
        } else {
            Ok(None)
        }
    }

    /// When the document of an icon `view` painted is still being decoded, a receiver that
    /// hears when the decode settles; `None` when it is not being decoded or `view` already
    /// waits for it.
    pub(crate) fn wait_for_decode(
        &self,
        params: &RenderSvgParams,
        bytes: Option<&[u8]>,
        view: EntityId,
    ) -> Option<oneshot::Receiver<()>> {
        let loaded;
        let bytes = match bytes {
            Some(bytes) => bytes,
            None => {
                loaded = self.asset_source.load(&params.path).ok()??;
                &loaded
            }
        };
        on_settled(key(bytes), Some(view))
    }
}

fn key(bytes: &[u8]) -> u64 {
    crate::hash(&bytes)
}

fn is_gzip(bytes: &[u8]) -> bool {
    bytes.starts_with(&[0x1f, 0x8b])
}

const NOT_SVG: &str = "not an SVG document: its root is not an <svg> element";

fn not_svg() -> SvgError {
    SvgError::Invalid(NOT_SVG.into())
}

/// The document decoded, or `None` while the page decodes it (started here if it wasn't).
fn decoded(bytes: &[u8]) -> Result<Option<Decoded>, SvgError> {
    let key = key(bytes);
    let known = DECODES.with(|decodes| {
        let mut decodes = decodes.borrow_mut();
        let known = match decodes.get(&key) {
            Some(Decode::Ready(decoded)) => Some(Ok(Some(decoded.clone()))),
            Some(Decode::Failed(message)) => Some(Err(SvgError::Invalid(message.clone()))),
            Some(Decode::Pending { .. }) => Some(Ok(None)),
            None => None,
        };
        if known.is_none() {
            decodes.insert(
                key,
                Decode::Pending {
                    waiters: Vec::new(),
                },
            );
        }
        known
    });
    known.unwrap_or_else(|| {
        start_decode(key, bytes.to_vec());
        Ok(None)
    })
}

/// A receiver that hears when the decode of `key` settles, while it is pending; `None` when it
/// isn't, or when `view` already waits for it.
fn on_settled(key: u64, view: Option<EntityId>) -> Option<oneshot::Receiver<()>> {
    DECODES.with(|decodes| match decodes.borrow_mut().get_mut(&key) {
        Some(Decode::Pending { waiters }) => {
            if view.is_some() && waiters.iter().any(|(waiting, _)| *waiting == view) {
                return None;
            }
            let (sender, receiver) = oneshot::channel();
            waiters.push((view, sender));
            Some(receiver)
        }
        _ => None,
    })
}

/// The document decoded, once the page's decode has settled.
async fn settled(bytes: &[u8]) -> Result<Decoded, SvgError> {
    if let Some(decoded) = decoded(bytes)? {
        return Ok(decoded);
    }
    if let Some(receiver) = on_settled(key(bytes), None) {
        receiver.await.ok();
    }
    decoded(bytes)?.ok_or(SvgError::Decoding)
}

fn start_decode(key: u64, bytes: Vec<u8>) {
    wasm_bindgen_futures::spawn_local(async move {
        let decode = match decode(bytes).await {
            Ok(decoded) => Decode::Ready(decoded),
            Err(message) => Decode::Failed(message),
        };
        let settled = DECODES.with(|decodes| decodes.borrow_mut().insert(key, decode));
        if let Some(Decode::Pending { waiters }) = settled {
            for (_, waiter) in waiters {
                waiter.send(()).ok();
            }
        }
    });
}

async fn decode(bytes: Vec<u8>) -> Result<Decoded, SharedString> {
    let bytes = if is_gzip(&bytes) {
        gunzip(&bytes).await?
    } else {
        bytes
    };
    let root = SvgRoot::parse(&bytes).ok_or(SharedString::new_static(NOT_SVG))?;
    // The page's natural size for a document with no `width` or `height` is 300 by 150, and
    // rounded to whole pixels; usvg's size, written on the root, is what both draw it at.
    let size = root.size();
    let source = match size {
        Some(size) => root.with_size(&bytes, size),
        None => Cow::Borrowed(bytes.as_slice()),
    };
    let image = load_image(&source).await?;
    let (width, height) =
        size.unwrap_or_else(|| (image.natural_width() as f32, image.natural_height() as f32));
    if !(width > 0. && height > 0. && width.is_finite() && height.is_finite()) {
        return Err(SvgError::InvalidSize.to_string().into());
    }
    Ok(Decoded {
        image,
        size: (width, height),
    })
}

fn js_error(what: &str, error: JsValue) -> SharedString {
    format!("{what}: {error:?}").into()
}

/// An `<img>` of the document, decoded.
async fn load_image(bytes: &[u8]) -> Result<HtmlImageElement, SharedString> {
    let blob = web_image::blob(bytes, Some("image/svg+xml"))
        .map_err(|error| SharedString::from(error.to_string()))?;
    let image = HtmlImageElement::new().map_err(|error| {
        js_error(
            "making an <img> for an SVG document (only a window's thread has one)",
            error,
        )
    })?;
    let url = web_sys::Url::create_object_url_with_blob(&blob)
        .map_err(|error| js_error("making a URL for an SVG document", error))?;
    image.set_src(&url);
    let decoded = JsFuture::from(image.decode()).await;
    // A decoded image keeps its document: it draws at any size without the URL.
    web_sys::Url::revoke_object_url(&url).ok();
    decoded.map_err(|error| js_error("the browser could not decode the SVG document", error))?;
    Ok(image)
}

/// An SVGZ document's bytes, through the browser's `DecompressionStream`.
async fn gunzip(bytes: &[u8]) -> Result<Vec<u8>, SharedString> {
    let blob =
        web_image::blob(bytes, None).map_err(|error| SharedString::from(error.to_string()))?;
    let decompression = DecompressionStream::new("gzip")
        .map_err(|error| js_error("making a DecompressionStream", error))?;
    let stream = blob.stream().pipe_through(decompression.unchecked_ref());
    let response = web_sys::Response::new_with_opt_readable_stream(Some(&stream))
        .map_err(|error| js_error("reading an SVGZ document", error))?;
    let promise = response
        .array_buffer()
        .map_err(|error| js_error("reading an SVGZ document", error))?;
    let buffer = JsFuture::from(promise)
        .await
        .map_err(|error| js_error("decompressing an SVGZ document", error))?;
    Ok(js_sys::Uint8Array::new(&buffer).to_vec())
}

/// Draws the document at `size` (native `rasterize_tree`'s rule): its width, height and
/// straight RGBA pixels.
fn rasterize(decoded: &Decoded, size: SvgSize) -> Result<(u32, u32, Vec<u8>), SvgError> {
    let (width, height) = raster_size(decoded.size, size);
    let (pixel_width, pixel_height) = (width as u32, height as u32);
    if pixel_width == 0 || pixel_height == 0 {
        return Err(SvgError::InvalidSize);
    }
    let pixels = web_image::read_back(pixel_width, pixel_height, |context| {
        context.draw_image_with_html_image_element_and_dw_and_dh(
            &decoded.image,
            0.,
            0.,
            f64::from(width),
            f64::from(height),
        )
    })
    .map_err(|error| SvgError::Invalid(error.to_string().into()))?;
    Ok((pixel_width, pixel_height, pixels))
}

/// R61: a snapshot of the document drawn at `size` for the atlas (see [`web_image::snapshot`]):
/// its width, height and image.
fn snapshot(
    decoded: &Decoded,
    size: SvgSize,
    coverage: bool,
) -> Result<(u32, u32, web_sys::ImageBitmap), SvgError> {
    let (width, height) = raster_size(decoded.size, size);
    let (pixel_width, pixel_height) = (width as u32, height as u32);
    if pixel_width == 0 || pixel_height == 0 {
        return Err(SvgError::InvalidSize);
    }
    let image = web_image::snapshot(pixel_width, pixel_height, coverage, |context| {
        context.draw_image_with_html_image_element_and_dw_and_dh(
            &decoded.image,
            0.,
            0.,
            f64::from(width),
            f64::from(height),
        )
    })
    .map_err(|error| SvgError::Invalid(error.to_string().into()))?;
    Ok((pixel_width, pixel_height, image))
}

/// The document as a [`RenderImage`], as native `render_parsed` makes it.
fn render_image(decoded: &Decoded, size: SvgSize) -> Result<Arc<RenderImage>, SvgError> {
    let (size, image_scale_factor) = match size {
        SvgSize::Size(size) => (SvgSize::Size(size), 1.0),
        SvgSize::ExactSize(size) => (SvgSize::ExactSize(size), 1.0),
        SvgSize::ScaleFactor(scale_factor) => (
            SvgSize::ScaleFactor(scale_factor * SMOOTH_SVG_SCALE_FACTOR),
            SMOOTH_SVG_SCALE_FACTOR,
        ),
    };
    // R61: where readback is noise, transparent pixels painted from the page's snapshot.
    if !atlas_staging::readback_is_trusted() {
        let (width, height, image) = snapshot(decoded, size, false)?;
        let mut image = web_image::snapshot_image(width, height, image)
            .map_err(|error| SvgError::Invalid(error.to_string().into()))?;
        image.scale_factor = image_scale_factor;
        return Ok(Arc::new(image));
    }
    let (width, height, mut pixels) = rasterize(decoded, size)?;
    // Straight RGBA to BGRA, which is what `swap_rgba_pa_to_bgra` makes of a native pixmap.
    for pixel in pixels.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
    let buffer = ImageBuffer::from_raw(width, height, pixels).ok_or(SvgError::InvalidSize)?;
    let mut image = RenderImage::new(SmallVec::from_const([Frame::new(buffer)]));
    image.scale_factor = image_scale_factor;
    Ok(Arc::new(image))
}
