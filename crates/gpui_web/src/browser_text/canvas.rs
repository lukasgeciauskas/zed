//! Astryx patch R59: the page's 2D canvas, which measures and draws text for the browser text
//! system: `measureText` for advances and ink boxes, `getTextClusters` where the page has it
//! (Chrome's extended `TextMetrics`), `fillText` and `getImageData` for glyph images, and
//! `FontFace` for the app's fonts. One `OffscreenCanvas` on the main thread, which draws with
//! the document's fonts.
//!
//! Where the page's readback is randomized or blocked (a fingerprinting protection:
//! Firefox's `privacy.resistFingerprinting`), `getImageData` gives noise, so a glyph is not
//! read back: a snapshot of the canvas is staged for GPUI's atlas, which copies it into the
//! glyph's tile on the GPU (`gpui_wgpu::stage_atlas_upload`).

use anyhow::{Context as _, Result, anyhow, bail, ensure};
use gpui::{Bounds, DevicePixels};
use std::cell::RefCell;
use wasm_bindgen::{JsCast as _, JsValue, prelude::wasm_bindgen};
use web_sys::{OffscreenCanvas, OffscreenCanvasRenderingContext2d};

const MAX_RASTER_DIMENSION: u32 = 4096;
const MAX_RASTER_PIXELS: usize = 4 * 1024 * 1024;

#[wasm_bindgen]
extern "C" {
    /// The 2D context with `measureText` taking a JavaScript string, so prefixes of one text
    /// are cut on the page's side instead of each crossing from Rust.
    #[wasm_bindgen(extends = OffscreenCanvasRenderingContext2d)]
    type TextContext;
    #[wasm_bindgen(method, js_name = measureText)]
    fn measure_js(this: &TextContext, text: &js_sys::JsString) -> web_sys::TextMetrics;

    /// `TextMetrics` with Chrome's extended text metrics (`getTextClusters`).
    #[wasm_bindgen(extends = web_sys::TextMetrics)]
    type ClusterMetrics;
    #[wasm_bindgen(method, js_name = getTextClusters)]
    fn get_text_clusters(this: &ClusterMetrics) -> js_sys::Array;

    type TextCluster;
    #[wasm_bindgen(method, getter)]
    fn x(this: &TextCluster) -> f64;
    #[wasm_bindgen(method, getter)]
    fn start(this: &TextCluster) -> u32;
    #[wasm_bindgen(method, getter)]
    fn end(this: &TextCluster) -> u32;
}

thread_local! {
    static CANVAS: RefCell<Option<TextCanvas>> = const { RefCell::new(None) };
}

/// A text's ink box and advance, from its origin on the baseline at the left edge.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Ink {
    pub(crate) advance: f32,
    pub(crate) left: f32,
    pub(crate) right: f32,
    pub(crate) ascent: f32,
    pub(crate) descent: f32,
}

struct TextCanvas {
    canvas: OffscreenCanvas,
    context: OffscreenCanvasRenderingContext2d,
    font: String,
    rtl: Option<bool>,
    has_clusters: bool,
    /// Whether `getImageData` returns what was drawn (a fingerprinting protection can
    /// randomize it).
    reads_back: bool,
}

/// A glyph image: its pixels, or staged for the atlas to copy from the canvas.
pub(crate) enum Raster {
    Pixels(Vec<u8>),
    Staged,
}

impl TextCanvas {
    fn new() -> Result<Self> {
        let canvas = OffscreenCanvas::new(2, 1)
            .map_err(|error| anyhow!("creating the text OffscreenCanvas: {error:?}"))?;
        let options = js_sys::Object::new();
        // Every glyph image is read back for GPUI's atlas.
        js_sys::Reflect::set(&options, &"willReadFrequently".into(), &JsValue::TRUE)
            .map_err(|error| anyhow!("setting the canvas's readback option: {error:?}"))?;
        let context = canvas
            .get_context_with_context_options("2d", &options)
            .map_err(|error| anyhow!("getting the OffscreenCanvas 2D context: {error:?}"))?
            .context("OffscreenCanvas 2D text is unavailable")?
            .dyn_into::<OffscreenCanvasRenderingContext2d>()
            .map_err(|error| anyhow!("unexpected OffscreenCanvas context: {error:?}"))?;
        let reads_back = reads_back(&context);
        if !reads_back {
            log::warn!(
                "the page's canvas readback is randomized or blocked (a fingerprinting protection): glyph images are copied to GPUI's atlas on the GPU"
            );
            // Before any atlas texture exists: the atlas makes them able to take the copies.
            gpui_wgpu::enable_staged_atlas_uploads();
        }
        context.set_text_align("left");
        context.set_text_baseline("alphabetic");
        context.set_fill_style_str("white");
        let probe = context
            .measure_text("a")
            .map_err(|error| anyhow!("measuring text: {error:?}"))?;
        let has_clusters = js_sys::Reflect::get(&probe, &"getTextClusters".into())
            .is_ok_and(|method| method.is_function());
        Ok(Self {
            canvas,
            context,
            font: String::new(),
            rtl: None,
            has_clusters,
            reads_back,
        })
    }

    fn configure(&mut self, css_font: &str, rtl: bool) -> Result<()> {
        if self.font != css_font {
            // An invalid font is ignored by the canvas, which would keep the last one: reset it.
            self.context.set_font("10px sans-serif");
            self.context.set_font(css_font);
            self.font.clear();
            self.font.push_str(css_font);
        }
        if self.rtl != Some(rtl) {
            // web-sys has no `direction` on the offscreen context.
            let assigned = js_sys::Reflect::set(
                self.context.as_ref(),
                &"direction".into(),
                &(if rtl { "rtl" } else { "ltr" }).into(),
            )
            .map_err(|error| anyhow!("setting the canvas's text direction: {error:?}"))?;
            ensure!(assigned, "the canvas's text direction could not be set");
            self.rtl = Some(rtl);
        }
        Ok(())
    }
}

/// Whether the 2D context reads back what it drew: one opaque black pixel beside a
/// transparent one (a randomized readback misses with odds of one in 2^64). The canvas is
/// left clear.
fn reads_back(context: &OffscreenCanvasRenderingContext2d) -> bool {
    context.clear_rect(0., 0., 2., 1.);
    context.set_fill_style_str("black");
    context.fill_rect(0., 0., 1., 1.);
    let pixels = context.get_image_data(0., 0., 2., 1.);
    context.clear_rect(0., 0., 2., 1.);
    pixels.is_ok_and(|image| image.data().0 == [0, 0, 0, 255, 0, 0, 0, 0])
}

fn with_canvas<T>(operation: impl FnOnce(&mut TextCanvas) -> Result<T>) -> Result<T> {
    CANVAS.with(|canvas| {
        let mut canvas = canvas
            .try_borrow_mut()
            .context("the text canvas was called reentrantly")?;
        if canvas.is_none() {
            *canvas = Some(TextCanvas::new()?);
        }
        operation(canvas.as_mut().context("the text canvas is unavailable")?)
    })
}

/// Whether the page has text clusters (`TextMetrics.getTextClusters`).
pub(crate) fn has_clusters() -> bool {
    with_canvas(|canvas| Ok(canvas.has_clusters)).unwrap_or(false)
}

/// The advance of `text`.
pub(crate) fn width(css_font: &str, rtl: bool, text: &str) -> Result<f32> {
    with_canvas(|canvas| {
        canvas.configure(css_font, rtl)?;
        let metrics = canvas
            .context
            .measure_text(text)
            .map_err(|error| anyhow!("measuring text: {error:?}"))?;
        finite(metrics.width() as f32)
    })
}

/// The advances of `text`'s prefixes that end at each of `ends` (UTF-16 offsets).
pub(crate) fn prefix_widths(
    css_font: &str,
    rtl: bool,
    text: &str,
    ends: &[u32],
) -> Result<Vec<f32>> {
    with_canvas(|canvas| {
        canvas.configure(css_font, rtl)?;
        let context: &TextContext = canvas.context.unchecked_ref();
        let text = js_sys::JsString::from(text);
        let length = text.length();
        ends.iter()
            .map(|end| {
                let prefix = if *end >= length {
                    text.clone()
                } else {
                    text.substring(0, *end)
                };
                finite(context.measure_js(&prefix).width() as f32)
            })
            .collect()
    })
}

/// The page's clusters of `text` (UTF-16 ranges and left edges) and its advance; `None`
/// where the page has no `getTextClusters`.
pub(crate) fn clusters(
    css_font: &str,
    rtl: bool,
    text: &str,
) -> Result<Option<(f32, Vec<(u32, u32, f32)>)>> {
    with_canvas(|canvas| {
        if !canvas.has_clusters {
            return Ok(None);
        }
        canvas.configure(css_font, rtl)?;
        let metrics = canvas
            .context
            .measure_text(text)
            .map_err(|error| anyhow!("measuring text: {error:?}"))?;
        let width = finite(metrics.width() as f32)?;
        let clusters = metrics
            .unchecked_ref::<ClusterMetrics>()
            .get_text_clusters();
        let clusters = clusters
            .iter()
            .map(|cluster| {
                let cluster: TextCluster = cluster.unchecked_into();
                Ok((cluster.start(), cluster.end(), finite(cluster.x() as f32)?))
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(Some((width, clusters)))
    })
}

/// `text`'s ink box and advance.
pub(crate) fn ink(css_font: &str, rtl: bool, text: &str) -> Result<Ink> {
    with_canvas(|canvas| {
        canvas.configure(css_font, rtl)?;
        let metrics = canvas
            .context
            .measure_text(text)
            .map_err(|error| anyhow!("measuring text: {error:?}"))?;
        Ok(Ink {
            advance: finite(metrics.width() as f32)?,
            left: finite(-metrics.actual_bounding_box_left() as f32)?,
            right: finite(metrics.actual_bounding_box_right() as f32)?,
            ascent: finite(metrics.actual_bounding_box_ascent() as f32)?,
            descent: finite(metrics.actual_bounding_box_descent() as f32)?,
        })
    })
}

/// The font's ascent and descent (`fontBoundingBox`), for a family the page names but the
/// app did not load.
pub(crate) fn font_box(css_font: &str) -> Result<(f32, f32)> {
    with_canvas(|canvas| {
        canvas.configure(css_font, false)?;
        let metrics = canvas
            .context
            .measure_text("H")
            .map_err(|error| anyhow!("measuring text: {error:?}"))?;
        Ok((
            finite(metrics.font_bounding_box_ascent() as f32)?,
            finite(metrics.font_bounding_box_descent() as f32)?,
        ))
    })
}

/// Draws `text` into `bounds` (device pixels from the glyph's origin) and reads back its
/// coverage, or its colors as BGRA for an emoji. Where the page's readback cannot be
/// trusted, a snapshot of the canvas is staged for the atlas instead (`Raster::Staged`):
/// opaque with the coverage in its color channels, or the emoji's colors, in its top left
/// corner.
pub(crate) fn rasterize(
    css_font: &str,
    rtl: bool,
    text: &str,
    bounds: Bounds<DevicePixels>,
    subpixel_offset: (f32, f32),
    color: bool,
) -> Result<Raster> {
    let width = u32::try_from(bounds.size.width.0).context("negative raster width")?;
    let height = u32::try_from(bounds.size.height.0).context("negative raster height")?;
    if width == 0 || height == 0 {
        return Ok(Raster::Pixels(Vec::new()));
    }
    ensure!(
        width <= MAX_RASTER_DIMENSION && height <= MAX_RASTER_DIMENSION,
        "glyph image exceeds {MAX_RASTER_DIMENSION} pixels: {width}x{height}"
    );
    let pixel_count = usize::try_from(width)? * usize::try_from(height)?;
    ensure!(
        pixel_count <= MAX_RASTER_PIXELS,
        "glyph image exceeds {MAX_RASTER_PIXELS} pixels: {width}x{height}"
    );
    with_canvas(|canvas| {
        // The canvas only grows (in steps, so a few sizes serve every glyph): resizing it
        // reallocates its pixels and resets its state, which cost more than the drawing.
        if width > canvas.canvas.width() || height > canvas.canvas.height() {
            let grown_width = width.max(canvas.canvas.width()).next_multiple_of(64);
            let grown_height = height.max(canvas.canvas.height()).next_multiple_of(32);
            ensure!(
                usize::try_from(grown_width)? * usize::try_from(grown_height)? <= MAX_RASTER_PIXELS,
                "glyph image exceeds {MAX_RASTER_PIXELS} pixels: {width}x{height}"
            );
            canvas.canvas.set_width(grown_width);
            canvas.canvas.set_height(grown_height);
            canvas.font.clear();
            canvas.rtl = None;
            canvas.context.set_text_align("left");
            canvas.context.set_text_baseline("alphabetic");
            canvas.context.set_fill_style_str("white");
        }
        canvas.configure(css_font, rtl)?;
        // The page's coverage depends on the fill's lightness (Skia boosts light text the
        // most); GPUI's shader adds its own contrast and gamma for the real color, so a mask
        // is drawn in black, the least boosted (measured: white text covers 46 % more).
        canvas
            .context
            .set_fill_style_str(if color { "white" } else { "black" });
        canvas
            .context
            .clear_rect(0., 0., f64::from(width), f64::from(height));
        canvas
            .context
            .fill_text(
                text,
                -f64::from(bounds.origin.x.0) + f64::from(subpixel_offset.0),
                -f64::from(bounds.origin.y.0) + f64::from(subpixel_offset.1),
            )
            .map_err(|error| anyhow!("drawing text: {error:?}"))?;
        if !canvas.reads_back {
            if !color {
                // Opaque with the coverage in every color channel (the monochrome atlas
                // keeps red): white where the text is, over black. The text is still drawn
                // in black first, for black's weight.
                let (w, h) = (f64::from(width), f64::from(height));
                set_composite(&canvas.context, "source-in")?;
                canvas.context.set_fill_style_str("white");
                canvas.context.fill_rect(0., 0., w, h);
                set_composite(&canvas.context, "destination-over")?;
                canvas.context.set_fill_style_str("black");
                canvas.context.fill_rect(0., 0., w, h);
                set_composite(&canvas.context, "source-over")?;
            }
            let image = canvas
                .canvas
                .transfer_to_image_bitmap()
                .map_err(|error| anyhow!("taking the glyph image: {error:?}"))?;
            // The canvas has a new, clear bitmap; its drawing state is set again before the
            // next glyph.
            canvas.font.clear();
            canvas.rtl = None;
            canvas.context.set_text_align("left");
            canvas.context.set_text_baseline("alphabetic");
            gpui_wgpu::stage_atlas_upload(image);
            return Ok(Raster::Staged);
        }
        let image = canvas
            .context
            .get_image_data(0., 0., f64::from(width), f64::from(height))
            .map_err(|error| anyhow!("reading the glyph image back: {error:?}"))?;
        let mut pixels = image.data().0;
        ensure!(
            pixels.len() == pixel_count * 4,
            "the glyph image has {} bytes, not {}",
            pixels.len(),
            pixel_count * 4
        );
        if color {
            for pixel in pixels.chunks_exact_mut(4) {
                pixel.swap(0, 2);
            }
            Ok(Raster::Pixels(pixels))
        } else {
            Ok(Raster::Pixels(
                pixels.chunks_exact(4).map(|pixel| pixel[3]).collect(),
            ))
        }
    })
}

fn set_composite(context: &OffscreenCanvasRenderingContext2d, operation: &str) -> Result<()> {
    context
        .set_global_composite_operation(operation)
        .map_err(|error| anyhow!("setting the canvas's compositing to {operation}: {error:?}"))
}

/// Adds a face to the document's fonts under `family` (an alias only GPUI's text uses),
/// with its own weight and style and, for an alias with OpenType features, those features.
/// A face made from bytes is ready at once in Chrome; one still loading is reported.
pub(crate) fn register_face(
    family: &str,
    bytes: &[u8],
    weight: u16,
    style: &str,
    features: Option<&str>,
) -> Result<()> {
    let descriptors = web_sys::FontFaceDescriptors::new();
    descriptors.set_weight(&weight.to_string());
    descriptors.set_style(style);
    if let Some(features) = features {
        descriptors.set_feature_settings(features);
    }
    let data = js_sys::Uint8Array::from(bytes);
    let face = web_sys::FontFace::new_with_js_u8_array_and_descriptors(family, &data, &descriptors)
        .map_err(|error| anyhow!("creating a FontFace: {error:?}"))?;
    match face.status() {
        web_sys::FontFaceLoadStatus::Error => bail!("the page could not read the font"),
        web_sys::FontFaceLoadStatus::Loaded => {}
        status => log::warn!(
            "font face {family} is {status:?} when added: text measured before it loads uses a fallback"
        ),
    }
    web_sys::window()
        .and_then(|window| window.document())
        .context("no document")?
        .fonts()
        .add(&face)
        .map_err(|error| anyhow!("adding a FontFace to the document: {error:?}"))?;
    Ok(())
}

fn finite(value: f32) -> Result<f32> {
    ensure!(value.is_finite(), "the page measured a non-finite length");
    Ok(value)
}
