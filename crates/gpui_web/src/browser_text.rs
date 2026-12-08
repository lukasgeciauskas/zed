//! Astryx patch R59: text shaped and drawn by the browser (gpui_web's `browser-text`
//! feature), in place of the cosmic-text system (harfrust shaping, swash rasterizing), which
//! a browser build then links none of.
//!
//! - **Layout** (`layout`): the line is split into runs of one direction (the Unicode bidi
//!   algorithm, here) and one font, and each piece is measured by the page's 2D canvas in its
//!   direction. Each grapheme cluster becomes one pseudo-glyph carrying its byte index and x,
//!   which is all GPUI's wrapping, hit testing, selection (R54), boxed values (R53) and letter
//!   spacing (R38) read. Positions come from `TextMetrics.getTextClusters()` where the page
//!   has it (Chrome's extended text metrics), else from prefix measurement: a cluster ends
//!   where the prefix through it ends, measured word by word (a word is cut after 24
//!   clusters, so the cost stays linear).
//! - **Glyphs** (`glyphs`, `canvas`): a pseudo-glyph id names a cluster's text in a font and
//!   direction (R61: a one-character cluster is its own id, longer texts are kept in a bounded
//!   table whose forgotten ids GPUI drops from its caches). Its image is the page's `fillText`
//!   of that text: a coverage mask, or the colors of an emoji. Words of scripts whose letters
//!   join (Arabic and its kin), and in a monospaced font runs of code symbols (R61: `->`,
//!   `!=`, so JetBrains Mono's contextual forms show), are one image on their leftmost
//!   cluster, the others drawing nothing (`EMPTY_GLYPH`). R61: a frame's new masks are drawn on
//!   one sheet and read back once, when GPUI's atlas uploads the frame's tiles
//!   (`gpui::atlas_staging`); where the page's readback is noise (R60), each is staged as a
//!   snapshot the atlas copies on the GPU.
//! - **Fonts** (`sfnt`, `system`): the bytes the app loads become `FontFace`s under aliases
//!   of their own (one per face, and one per face and OpenType feature set, since features
//!   reach a canvas only through `font-feature-settings`); a face is matched as the
//!   cosmic-text system matches it (style, then the nearest weight), and drawn in its own
//!   weight and style so the page synthesizes nothing. R73: a variable font (`fvar`'s `wght`
//!   axis) is one face for its whole range, its `FontFace` given the range, and draws each
//!   weight asked for within it. Line metrics are read from the font's
//!   tables as swash reads them. Characters the app's fonts lack fall back to the page's
//!   system fonts.
//! - With the `browser-text-stats` feature (off by default, for measuring),
//!   `window.__gpuiTextStats()` reports what was measured and drawn, and how long it took.

/// Counts what the browser text system did, with the `browser-text-stats` feature (else
/// nothing is compiled): `count!(|stats| stats.layouts += 1)`.
#[cfg(target_family = "wasm")]
macro_rules! count {
    ($update:expr) => {
        #[cfg(feature = "browser-text-stats")]
        super::stats::update($update);
    };
}

#[cfg(any(target_family = "wasm", test))]
mod glyphs;
#[cfg(any(target_family = "wasm", test))]
mod layout;
#[cfg(any(target_family = "wasm", test))]
mod sfnt;

#[cfg(target_family = "wasm")]
mod canvas;
#[cfg(all(target_family = "wasm", feature = "browser-text-stats"))]
mod stats;
#[cfg(target_family = "wasm")]
mod system;

#[cfg(target_family = "wasm")]
pub(crate) use system::BrowserTextSystem;
