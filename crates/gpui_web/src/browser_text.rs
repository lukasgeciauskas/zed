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
//! - **Glyphs** (`canvas`): a pseudo-glyph id names a cluster's text in a font and direction;
//!   its image is the page's `fillText` of that text on an `OffscreenCanvas`, read back with
//!   `getImageData` (a coverage mask, or BGRA for an emoji drawn in color). Words of scripts
//!   whose letters join (Arabic and its kin) are one image on their leftmost cluster, the
//!   others drawing nothing (`EMPTY_GLYPH`). The page address's `gpui-text=word` draws every
//!   word that way (contextual forms and ligatures as the page shapes them), for comparison;
//!   `gpui-text=prefix` measures prefixes even where the page has clusters.
//! - **Fonts** (`sfnt`, `system`): the bytes the app loads become `FontFace`s under aliases
//!   of their own (one per face, and one per face and OpenType feature set, since features
//!   reach a canvas only through `font-feature-settings`); a face is matched as the
//!   cosmic-text system matches it (style, then the nearest weight), and drawn in its own
//!   weight and style so the page synthesizes nothing. Line metrics are read from the font's
//!   tables as swash reads them. Characters the app's fonts lack fall back to the page's
//!   system fonts.
//! - `window.__gpuiTextStats()` reports what was measured and drawn, and how long it took.

#[cfg(any(target_family = "wasm", test))]
mod layout;
#[cfg(any(target_family = "wasm", test))]
mod sfnt;

#[cfg(target_family = "wasm")]
mod canvas;
#[cfg(target_family = "wasm")]
mod system;

#[cfg(target_family = "wasm")]
pub(crate) use system::BrowserTextSystem;
