//! Pictures in a browser build, decoded and drawn by the page (Astryx patch R58).
//!
//! Raster images go through `createImageBitmap` and are read back from a canvas into
//! [`Frame`]s, so the module links no image decoder; the same canvas rasterizes SVG for
//! `svg_renderer`'s browser half. What the browser reads is what decodes: PNG, JPEG, GIF, WebP,
//! AVIF, BMP and ICO everywhere (TIFF in Safari only), whatever gpui's `image-formats` feature
//! says. Differences from a native build:
//! - an animated GIF or WebP shows its first frame;
//! - a canvas keeps premultiplied pixels, so a partly transparent pixel's colour can come back
//!   a unit or two off;
//! - colour profiles are ignored, as the `image` crate ignores them (`colorSpaceConversion:
//!   "none"`); EXIF orientation is applied, as natively.

use crate::SendForegroundExecutor;
use anyhow::{Context as _, Result, anyhow, ensure};
use futures::channel::oneshot;
use image::{Frame, ImageBuffer};
use smallvec::SmallVec;
use std::{cell::RefCell, future::Future};
use wasm_bindgen::{JsCast as _, JsValue, prelude::*};
use wasm_bindgen_futures::JsFuture;
use web_sys::{Blob, BlobPropertyBag, OffscreenCanvas, OffscreenCanvasRenderingContext2d};

#[wasm_bindgen]
extern "C" {
    // The global function, so that it is found in a window and in a worker alike.
    #[wasm_bindgen(catch, js_name = "createImageBitmap")]
    fn create_image_bitmap(
        image: &Blob,
        options: &web_sys::ImageBitmapOptions,
    ) -> Result<js_sys::Promise, JsValue>;
}

/// A canvas with more pixels than this is shrunk after its readback rather than kept that size
/// for the next one.
const KEPT_CANVAS_PIXELS: u32 = 1024 * 1024;

thread_local! {
    static CANVAS: RefCell<Option<Canvas>> = const { RefCell::new(None) };
}

struct Canvas {
    canvas: OffscreenCanvas,
    context: OffscreenCanvasRenderingContext2d,
}

impl Canvas {
    fn new() -> Result<Self> {
        let canvas = OffscreenCanvas::new(1, 1)
            .map_err(|error| anyhow!("creating an OffscreenCanvas for pictures: {error:?}"))?;
        let options = js_sys::Object::new();
        // Every picture drawn on it is read back.
        js_sys::Reflect::set(
            &options,
            &JsValue::from_str("willReadFrequently"),
            &JsValue::TRUE,
        )
        .map_err(|error| anyhow!("setting the canvas's readback option: {error:?}"))?;
        let context = canvas
            .get_context_with_context_options("2d", &options)
            .map_err(|error| anyhow!("getting an OffscreenCanvas 2D context: {error:?}"))?
            .context("this browser has no OffscreenCanvas 2D context")?
            .dyn_into::<OffscreenCanvasRenderingContext2d>()
            .map_err(|error| anyhow!("unexpected OffscreenCanvas 2D context: {error:?}"))?;
        Ok(Self { canvas, context })
    }
}

/// Runs `f` with this thread's 2D canvas context, made on first use.
pub(crate) fn with_context<R>(
    f: impl FnOnce(&OffscreenCanvasRenderingContext2d) -> Result<R>,
) -> Result<R> {
    CANVAS.with(|cell| {
        let mut slot = cell.borrow_mut();
        let canvas = match slot.as_mut() {
            Some(canvas) => canvas,
            None => slot.insert(Canvas::new()?),
        };
        f(&canvas.context)
    })
}

/// Draws with `draw` on a clear canvas `width` by `height` pixels and reads it back: straight
/// (not premultiplied) RGBA, rows from the top, as `getImageData` gives it.
pub(crate) fn read_back(
    width: u32,
    height: u32,
    draw: impl FnOnce(&OffscreenCanvasRenderingContext2d) -> Result<(), JsValue>,
) -> Result<Vec<u8>> {
    ensure!(width > 0 && height > 0, "can't read back an empty canvas");
    CANVAS.with(|cell| {
        let mut slot = cell.borrow_mut();
        let canvas = match slot.as_mut() {
            Some(canvas) => canvas,
            None => slot.insert(Canvas::new()?),
        };
        if (canvas.canvas.width(), canvas.canvas.height()) == (width, height) {
            canvas
                .context
                .clear_rect(0., 0., f64::from(width), f64::from(height));
        } else {
            // A new size clears the canvas and resets its context.
            canvas.canvas.set_width(width);
            canvas.canvas.set_height(height);
        }
        let pixels = draw(&canvas.context)
            .map_err(|error| anyhow!("drawing a picture on a canvas: {error:?}"))
            .and_then(|()| {
                canvas
                    .context
                    .get_image_data(0., 0., f64::from(width), f64::from(height))
                    .map_err(|error| anyhow!("reading a canvas's pixels: {error:?}"))
            })
            .map(|image| image.data().0);
        if width.saturating_mul(height) > KEPT_CANVAS_PIXELS {
            canvas.canvas.set_width(1);
            canvas.canvas.set_height(1);
        }
        let pixels = pixels?;
        ensure!(
            pixels.len() == width as usize * height as usize * 4,
            "a {width} by {height} canvas read back {} bytes",
            pixels.len()
        );
        Ok(pixels)
    })
}

/// A `Blob` of `bytes`, of the MIME type given.
pub(crate) fn blob(bytes: &[u8], mime_type: Option<&str>) -> Result<Blob> {
    let parts = js_sys::Array::of1(&js_sys::Uint8Array::from(bytes));
    let options = BlobPropertyBag::new();
    if let Some(mime_type) = mime_type {
        options.set_type(mime_type);
    }
    Blob::new_with_u8_array_sequence_and_options(&parts, &options)
        .map_err(|error| anyhow!("making a Blob of a picture's bytes: {error:?}"))
}

/// Decodes a raster image's bytes into one BGRA frame (an animation's first). It runs on the
/// thread that awaits it, a window's or a worker's: both have `createImageBitmap` and
/// `OffscreenCanvas`.
pub(crate) async fn decode_frames(bytes: &[u8]) -> Result<SmallVec<[Frame; 1]>> {
    let blob = blob(bytes, None)?;
    let options = web_sys::ImageBitmapOptions::new();
    // The `image` crate ignores embedded colour profiles; so does this, keeping a picture's
    // pixels the values a native build shows.
    options.set_color_space_conversion(web_sys::ColorSpaceConversion::None);
    let promise = create_image_bitmap(&blob, &options)
        .map_err(|error| anyhow!("createImageBitmap threw: {error:?}"))?;
    let bitmap: web_sys::ImageBitmap = JsFuture::from(promise)
        .await
        .map_err(|error| anyhow!("the browser could not decode the image: {error:?}"))?
        .dyn_into()
        .map_err(|error| anyhow!("createImageBitmap gave no ImageBitmap: {error:?}"))?;
    let (width, height) = (bitmap.width(), bitmap.height());
    let pixels = read_back(width, height, |context| {
        context.draw_image_with_image_bitmap(&bitmap, 0., 0.)
    });
    bitmap.close();
    let mut pixels = pixels?;
    for pixel in pixels.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
    let buffer = ImageBuffer::from_raw(width, height, pixels)
        .context("a decoded image's pixels don't fill its size")?;
    Ok(SmallVec::from_elem(Frame::new(buffer), 1))
}

/// [`decode_frames`] on the main thread, for a future that must be `Send`.
pub(crate) fn decode_frames_on_main_thread(
    executor: SendForegroundExecutor,
    bytes: Vec<u8>,
) -> impl Future<Output = Result<SmallVec<[Frame; 1]>>> + Send + 'static {
    let decoded = on_main_thread(executor, move || async move { decode_frames(&bytes).await });
    async move { decoded.await? }
}

/// Runs `work` on the main thread, where the page's DOM is, and hands its answer to whichever
/// thread awaits it: an asset loader's future is polled wherever the executor runs it, and
/// must be `Send`, which a future holding JavaScript objects is not.
pub(crate) fn on_main_thread<R, F>(
    executor: SendForegroundExecutor,
    work: impl FnOnce() -> F + Send + 'static,
) -> impl Future<Output = Result<R>> + Send + 'static
where
    F: Future<Output = R> + 'static,
    R: Send + 'static,
{
    let (sender, receiver) = oneshot::channel();
    executor
        .spawn(async move {
            wasm_bindgen_futures::spawn_local(async move {
                sender.send(work().await).ok();
            });
        })
        .detach();
    async move {
        receiver
            .await
            .map_err(|_| anyhow!("the browser's work on a picture was dropped"))
    }
}
