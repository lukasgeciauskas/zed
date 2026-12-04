//! Astryx patch R59: what the browser text system did, for `window.__gpuiTextStats()` (the
//! `browser-text-stats` feature, for measuring; off by default).

use std::{cell::RefCell, fmt::Write as _};
use wasm_bindgen::{JsValue, closure::Closure};

#[derive(Default)]
pub(super) struct Stats {
    pub(super) layouts: u64,
    pub(super) layout_ms: f64,
    pub(super) measured: u64,
    pub(super) prefix_units: u64,
    pub(super) prefixes: u64,
    pub(super) cluster_calls: u64,
    pub(super) ink_boxes: u64,
    pub(super) rasters: u64,
    pub(super) raster_ms: f64,
    /// R61: masks drawn on the sheet, the sheet's readbacks and the time they and the tiles'
    /// bytes took when the atlas asked.
    pub(super) sheet_glyphs: u64,
    pub(super) sheet_readbacks: u64,
    pub(super) sheet_ms: f64,
    /// R61: the glyph table's size, its collections and the ids they forgot.
    pub(super) table: u64,
    pub(super) collections: u64,
    pub(super) forgotten: u64,
}

thread_local! {
    static STATS: RefCell<Stats> = RefCell::new(Stats::default());
    static PERFORMANCE: Option<web_sys::Performance> =
        web_sys::window().and_then(|window| window.performance());
}

pub(super) fn now() -> f64 {
    PERFORMANCE.with(|performance| performance.as_ref().map_or(0., |p| p.now()))
}

pub(super) fn update(update: impl FnOnce(&mut Stats)) {
    STATS.with(|stats| update(&mut stats.borrow_mut()));
}

pub(super) fn install(has_clusters: bool) {
    let report = Closure::<dyn Fn() -> String>::new(move || {
        STATS.with(|stats| {
            let s = stats.borrow();
            let mut json = String::new();
            let _ = write!(
                json,
                "{{\"positions\":\"{}\",\"layouts\":{},\"layoutMs\":{:.2},\"measured\":{},\"prefixUnits\":{},\"prefixes\":{},\"clusterCalls\":{},\"inkBoxes\":{},\"rasters\":{},\"rasterMs\":{:.2},\"sheetGlyphs\":{},\"sheetReadbacks\":{},\"sheetMs\":{:.2},\"table\":{},\"collections\":{},\"forgotten\":{}}}",
                if has_clusters { "clusters" } else { "prefix" },
                s.layouts,
                s.layout_ms,
                s.measured,
                s.prefix_units,
                s.prefixes,
                s.cluster_calls,
                s.ink_boxes,
                s.rasters,
                s.raster_ms,
                s.sheet_glyphs,
                s.sheet_readbacks,
                s.sheet_ms,
                s.table,
                s.collections,
                s.forgotten,
            );
            json
        })
    });
    if let Some(window) = web_sys::window() {
        let _ = js_sys::Reflect::set(
            &window,
            &JsValue::from_str("__gpuiTextStats"),
            report.as_ref(),
        );
    }
    report.forget();
}
