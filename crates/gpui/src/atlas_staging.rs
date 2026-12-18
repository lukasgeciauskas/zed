//! Astryx patches R60 and R61: atlas tiles the page draws, handed to a browser build's atlas
//! (gpui_wgpu's) without a readback of their own.
//!
//! - **Snapshots** (R60, R61): where the page's canvas readback is randomized or blocked (a
//!   fingerprinting protection: Firefox's `privacy.resistFingerprinting`, on in Tor Browser,
//!   Mullvad Browser and LibreWolf), `getImageData` gives noise, and so does WebGL's
//!   `readPixels`; an image uploaded to a texture is not touched. A tile is then drawn on a
//!   canvas and staged as an `ImageBitmap` snapshot, which the atlas copies into the tile on
//!   the GPU: glyphs (gpui_web's browser text), icons (`svg_renderer`) and images
//!   (`web_image`). A snapshot, not the canvas: WebGL2 runs the copy when the queue is
//!   submitted, after the canvas has drawn the frame's other tiles.
//! - **Deferred bytes** (R61): where readback is trusted, a tile's bytes can be handed over when
//!   the atlas uploads the frame's tiles instead of when the tile is made, so a stager draws a
//!   frame's tiles on one canvas and reads it back once (gpui_web's glyph sheet).
//!
//! A builder that stages returns no bytes, and the atlas's next insert with no bytes takes what
//! was staged. All of it lives on the page's main thread, with the atlas and the canvases.

use crate::{AtlasTextureKind, DevicePixels, Size};
use std::{
    cell::RefCell,
    sync::atomic::{AtomicU8, Ordering},
};
use wasm_bindgen::JsCast as _;

/// What the atlas's next insert with no bytes takes.
pub enum StagedUpload {
    /// The top left corner of this snapshot, as large as the tile, its alpha not premultiplied:
    /// opaque with the coverage in its color channels for a monochrome tile (the atlas keeps
    /// red), the colors for a polychrome one.
    Snapshot(web_sys::ImageBitmap),
    /// The tile's bytes, which the deferred source gives for this token when the atlas uploads
    /// the frame's tiles.
    Deferred(u64),
}

/// Gives a deferred tile's bytes, in the atlas's layout for its kind: one byte a pixel for a
/// monochrome tile, four (BGRA) for the others.
type DeferredSource = Box<dyn Fn(u64, AtlasTextureKind, Size<DevicePixels>) -> Option<Vec<u8>>>;

struct Source {
    bytes: DeferredSource,
    done: Box<dyn Fn()>,
}

thread_local! {
    static NEXT: RefCell<Option<StagedUpload>> = const { RefCell::new(None) };
    static SOURCE: RefCell<Option<Source>> = const { RefCell::new(None) };
}

const UNKNOWN: u8 = 0;
const TRUSTED: u8 = 1;
const UNTRUSTED: u8 = 2;
static READBACK: AtomicU8 = AtomicU8::new(UNKNOWN);

/// Whether the page's 2D canvas reads back what it drew. Asked once (one opaque black pixel
/// beside a transparent one: a randomized readback misses with odds of one in 2^64), at the
/// latest when the atlas makes its first texture, which then takes snapshots if not.
pub fn readback_is_trusted() -> bool {
    match READBACK.load(Ordering::Relaxed) {
        TRUSTED => true,
        UNTRUSTED => false,
        _ => {
            let trusted = probe_readback();
            if !trusted {
                log::warn!(
                    "the page's canvas readback is randomized or blocked (a fingerprinting protection): glyphs, icons and images are copied to GPUI's atlas on the GPU"
                );
            }
            READBACK.store(if trusted { TRUSTED } else { UNTRUSTED }, Ordering::Relaxed);
            trusted
        }
    }
}

/// Whether readback is known to be untrusted, without asking the page.
pub(crate) fn readback_known_untrusted() -> bool {
    READBACK.load(Ordering::Relaxed) == UNTRUSTED
}

fn probe_readback() -> bool {
    // A page with no 2D OffscreenCanvas has nothing to protect: nothing here draws there.
    let Ok(canvas) = web_sys::OffscreenCanvas::new(2, 1) else {
        return true;
    };
    // Astryx patch R80: a canvas made to be read back (`willReadFrequently`), as the glyph
    // canvas is: the default one draws on the GPU, and its first readback (here, before the
    // first frame) waited for the browser to start GPU drawing for 2D canvases and copy the
    // pixel back, 50-90 ms on the main thread. A fingerprinting protection randomizes what
    // `getImageData` gives on either kind, so the answer is the same.
    let options = js_sys::Object::new();
    if js_sys::Reflect::set(
        &options,
        &"willReadFrequently".into(),
        &wasm_bindgen::JsValue::TRUE,
    )
    .is_err()
    {
        return true;
    }
    let Some(context) = canvas
        .get_context_with_context_options("2d", &options)
        .ok()
        .flatten()
        .and_then(|context| {
            context
                .dyn_into::<web_sys::OffscreenCanvasRenderingContext2d>()
                .ok()
        })
    else {
        return true;
    };
    context.set_fill_style_str("black");
    context.fill_rect(0., 0., 1., 1.);
    context
        .get_image_data(0., 0., 2., 1.)
        .is_ok_and(|image| image.data().0 == [0, 0, 0, 255, 0, 0, 0, 0])
}

/// The atlas's next tile made from no bytes is the top left corner of `image` (R60).
pub fn stage_atlas_upload(image: web_sys::ImageBitmap) {
    NEXT.with(|next| *next.borrow_mut() = Some(StagedUpload::Snapshot(image)));
}

/// The atlas's next tile made from no bytes takes its bytes from the deferred source, by
/// `token`, when the atlas uploads the frame's tiles (R61).
pub fn stage_deferred_atlas_upload(token: u64) {
    NEXT.with(|next| *next.borrow_mut() = Some(StagedUpload::Deferred(token)));
}

/// What was staged for the next tile made from no bytes, for the atlas.
pub fn take_staged_upload() -> Option<StagedUpload> {
    NEXT.with(|next| next.borrow_mut().take())
}

/// Where deferred tiles' bytes come from (one source a page: gpui_web's glyph sheet), and what
/// to tell it once the atlas has uploaded every deferred tile it had, when the source may
/// start over.
pub fn set_deferred_atlas_source(
    bytes: impl Fn(u64, AtlasTextureKind, Size<DevicePixels>) -> Option<Vec<u8>> + 'static,
    done: impl Fn() + 'static,
) {
    SOURCE.with(|source| {
        *source.borrow_mut() = Some(Source {
            bytes: Box::new(bytes),
            done: Box::new(done),
        })
    });
}

/// A deferred tile's bytes, for the atlas.
pub fn deferred_atlas_bytes(
    token: u64,
    kind: AtlasTextureKind,
    size: Size<DevicePixels>,
) -> Option<Vec<u8>> {
    SOURCE.with(|source| {
        source
            .borrow()
            .as_ref()
            .and_then(|source| (source.bytes)(token, kind, size))
    })
}

/// Tells the deferred source that the atlas has uploaded every deferred tile it had.
pub fn deferred_atlas_uploads_done() {
    SOURCE.with(|source| {
        if let Some(source) = source.borrow().as_ref() {
            (source.done)();
        }
    });
}
