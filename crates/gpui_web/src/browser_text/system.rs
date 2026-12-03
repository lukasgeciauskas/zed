//! Astryx patch R59: GPUI's text shaped and drawn by the page (`BrowserTextSystem`). See
//! `browser_text.rs` for the design; this file holds the fonts, the caches and the counters.

use super::canvas;
use super::layout::{self, BrowserCluster, EMPTY_GLYPH, LayoutOptions, Measure};
use super::sfnt::{self, FaceInfo};
use anyhow::{Context as _, Result, bail, ensure};
use gpui::{
    Bounds, DevicePixels, Font, FontFallbacks, FontFeatures, FontId, FontMetrics, FontRun,
    FontStyle, GlyphId, LineLayout, Pixels, PlatformTextSystem, RenderGlyphParams,
    SUBPIXEL_VARIANTS_X, SUBPIXEL_VARIANTS_Y, Size, TextRenderingMode, point, size,
};
use parking_lot::RwLock;
use std::{borrow::Cow, cell::RefCell, collections::HashMap, fmt::Write as _, sync::Arc};
use wasm_bindgen::{JsValue, closure::Closure};

/// Measurements kept before the caches start over.
const MAX_CACHED: usize = 50_000;

/// Families the page knows without the app loading them.
const GENERIC_FAMILIES: &[&str] = &[
    "sans-serif",
    "serif",
    "monospace",
    "cursive",
    "fantasy",
    "system-ui",
    "ui-sans-serif",
    "ui-serif",
    "ui-monospace",
    "ui-rounded",
    "emoji",
    "math",
];

/// Emoji fonts named before a font's own families when a cluster is drawn in color.
const EMOJI_FAMILIES: &str =
    "\"Apple Color Emoji\", \"Segoe UI Emoji\", \"Noto Color Emoji\", emoji";

pub(crate) struct BrowserTextSystem {
    state: RwLock<State>,
    options: LayoutOptions,
    system_font_fallback: String,
}

#[derive(Default)]
struct State {
    faces: Vec<Face>,
    fonts: Vec<BrowserFont>,
    font_ids: HashMap<FontKey, FontId>,
    glyphs: Vec<GlyphEntry>,
    glyph_ids: HashMap<(FontId, bool, bool), HashMap<Box<str>, GlyphId>>,
    widths: HashMap<(FontId, u32, bool), HashMap<Box<str>, f32>>,
    prefixes: HashMap<(FontId, u32, bool), HashMap<Box<str>, Arc<[f32]>>>,
    cached: usize,
    has_clusters: bool,
}

/// A face the app loaded, registered with the page under an alias of its own.
struct Face {
    info: FaceInfo,
    bytes: Cow<'static, [u8]>,
    alias: String,
    /// Aliases of the face with OpenType features, by their `font-feature-settings`.
    feature_aliases: HashMap<String, String>,
}

/// What a `FontId` names: a CSS font without its size.
struct BrowserFont {
    families: String,
    weight: u16,
    style: &'static str,
    metrics: FontMetrics,
    draws_clusters: bool,
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct FontKey {
    family: gpui::SharedString,
    features: FontFeatures,
    fallbacks: Option<FontFallbacks>,
    weight: u32,
    style: FontStyle,
}

/// A pseudo-glyph: a cluster (or a word drawn whole) in a font and direction.
struct GlyphEntry {
    font: FontId,
    text: Box<str>,
    rtl: bool,
    color: bool,
}

/// What the browser text system did, for `window.__gpuiTextStats()`.
#[derive(Default)]
struct Stats {
    layouts: u64,
    layout_ms: f64,
    measured: u64,
    prefix_units: u64,
    prefixes: u64,
    cluster_calls: u64,
    rasters: u64,
    raster_ms: f64,
    ink_boxes: u64,
}

thread_local! {
    static STATS: RefCell<Stats> = RefCell::new(Stats::default());
    static PERFORMANCE: Option<web_sys::Performance> =
        web_sys::window().and_then(|window| window.performance());
}

fn now() -> f64 {
    PERFORMANCE.with(|performance| performance.as_ref().map_or(0., |p| p.now()))
}

fn count(update: impl FnOnce(&mut Stats)) {
    STATS.with(|stats| update(&mut stats.borrow_mut()));
}

impl BrowserTextSystem {
    pub(crate) fn new(system_font_fallback: &str) -> Self {
        let has_clusters = canvas::has_clusters();
        let options = options_from_page(has_clusters);
        install_stats(options, has_clusters);
        Self {
            state: RwLock::new(State {
                has_clusters,
                ..State::default()
            }),
            options,
            system_font_fallback: system_font_fallback.to_string(),
        }
    }
}

/// The page address's `gpui-text` options (a measuring prototype's switches): `word` draws
/// each word as one image, `prefix` measures prefixes even where the page has clusters.
fn options_from_page(has_clusters: bool) -> LayoutOptions {
    let search = web_sys::window()
        .and_then(|window| window.location().search().ok())
        .unwrap_or_default();
    let switches: Vec<String> = search
        .trim_start_matches('?')
        .split('&')
        .filter_map(|pair| pair.strip_prefix("gpui-text="))
        .flat_map(|value| value.split(',').map(str::to_owned).collect::<Vec<_>>())
        .collect();
    LayoutOptions {
        word_images: switches.iter().any(|switch| switch == "word"),
        browser_clusters: has_clusters && !switches.iter().any(|switch| switch == "prefix"),
    }
}

fn install_stats(options: LayoutOptions, has_clusters: bool) {
    let report = Closure::<dyn Fn() -> String>::new(move || {
        STATS.with(|stats| {
            let stats = stats.borrow();
            let mut json = String::new();
            let _ = write!(
                json,
                "{{\"images\":\"{}\",\"positions\":\"{}\",\"pageHasClusters\":{has_clusters},\"layouts\":{},\"layoutMs\":{:.2},\"measured\":{},\"prefixUnits\":{},\"prefixes\":{},\"clusterCalls\":{},\"inkBoxes\":{},\"rasters\":{},\"rasterMs\":{:.2}}}",
                if options.word_images { "word" } else { "cluster" },
                if options.browser_clusters { "clusters" } else { "prefix" },
                stats.layouts,
                stats.layout_ms,
                stats.measured,
                stats.prefix_units,
                stats.prefixes,
                stats.cluster_calls,
                stats.ink_boxes,
                stats.rasters,
                stats.raster_ms,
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

impl State {
    fn css(&self, font: FontId, font_size: f32, color: bool) -> String {
        let Some(font) = self.fonts.get(font.0) else {
            return format!("{font_size}px sans-serif");
        };
        if color {
            format!("{font_size}px {EMOJI_FAMILIES}, {}", font.families)
        } else {
            format!(
                "{} {} {font_size}px {}",
                font.style, font.weight, font.families
            )
        }
    }

    fn best_face(&self, family: &str, font: &Font) -> Option<usize> {
        // As the cosmic-text system matches without font-kit: the style first, then the
        // nearest weight.
        let italic = !matches!(font.style, FontStyle::Normal);
        self.faces
            .iter()
            .enumerate()
            .filter(|(_, face)| face.info.family.eq_ignore_ascii_case(family))
            .min_by_key(|(_, face)| {
                let face_italic = face.info.style != sfnt::FaceStyle::Normal;
                let style_penalty = if face_italic == italic { 0 } else { 1000 };
                style_penalty + (f32::from(face.info.weight) - font.weight.0).abs() as u32
            })
            .map(|(index, _)| index)
    }

    fn face_alias(&mut self, face: usize, features: Option<&str>) -> Result<String> {
        let face = &mut self.faces[face];
        let Some(features) = features else {
            return Ok(face.alias.clone());
        };
        if let Some(alias) = face.feature_aliases.get(features) {
            return Ok(alias.clone());
        }
        let alias = format!("{} f{}", face.alias, face.feature_aliases.len());
        canvas::register_face(
            &alias,
            &face.bytes,
            face.info.weight,
            face.info.style.css(),
            Some(features),
        )?;
        face.feature_aliases
            .insert(features.to_string(), alias.clone());
        Ok(alias)
    }

    fn intern(&mut self, font: FontId, text: &str, rtl: bool, color: bool) -> GlyphId {
        let ids = self.glyph_ids.entry((font, rtl, color)).or_default();
        if let Some(id) = ids.get(text) {
            return *id;
        }
        let id = GlyphId(
            u32::try_from(self.glyphs.len())
                .unwrap_or(u32::MAX - 1)
                .min(u32::MAX - 1),
        );
        self.glyphs.push(GlyphEntry {
            font,
            text: text.into(),
            rtl,
            color,
        });
        ids.insert(text.into(), id);
        id
    }

    fn glyph_entry(&self, font: FontId, glyph: GlyphId) -> Result<&GlyphEntry> {
        self.glyphs
            .get(glyph.0 as usize)
            .filter(|entry| entry.font == font)
            .context("unknown pseudo-glyph")
    }

    fn note_cached(&mut self) {
        self.cached += 1;
        if self.cached > MAX_CACHED {
            self.widths.clear();
            self.prefixes.clear();
            self.cached = 0;
        }
    }
}

impl Measure for State {
    fn width(&mut self, font: FontId, font_size: Pixels, text: &str, rtl: bool) -> f32 {
        let size = f32::from(font_size);
        let key = (font, size.to_bits(), rtl);
        if let Some(width) = self.widths.get(&key).and_then(|widths| widths.get(text)) {
            return *width;
        }
        let css = self.css(font, size, false);
        count(|stats| stats.measured += 1);
        let width = canvas::width(&css, rtl, text).unwrap_or_else(|error| {
            log::warn!("measuring text failed: {error:#}");
            0.
        });
        self.widths
            .entry(key)
            .or_default()
            .insert(text.into(), width);
        self.note_cached();
        width
    }

    fn prefix_widths(
        &mut self,
        font: FontId,
        font_size: Pixels,
        text: &str,
        ends: &[usize],
        rtl: bool,
    ) -> Vec<f32> {
        let size = f32::from(font_size);
        let key = (font, size.to_bits(), rtl);
        if let Some(prefixes) = self.prefixes.get(&key).and_then(|cache| cache.get(text))
            && prefixes.len() == ends.len()
        {
            return prefixes.to_vec();
        }
        // UTF-16 offsets of the byte offsets.
        let mut ends16 = Vec::with_capacity(ends.len());
        let mut units = 0u32;
        let mut wanted = ends.iter().peekable();
        for (index, character) in text.char_indices() {
            while wanted.peek().is_some_and(|end| **end <= index) {
                wanted.next();
                ends16.push(units);
            }
            units += character.len_utf16() as u32;
        }
        ends16.extend(wanted.map(|_| units));
        let css = self.css(font, size, false);
        count(|stats| {
            stats.prefix_units += 1;
            stats.prefixes += ends.len() as u64;
        });
        let prefixes: Arc<[f32]> = canvas::prefix_widths(&css, rtl, text, &ends16)
            .unwrap_or_else(|error| {
                log::warn!("measuring text failed: {error:#}");
                vec![0.; ends.len()]
            })
            .into();
        self.prefixes
            .entry(key)
            .or_default()
            .insert(text.into(), prefixes.clone());
        self.note_cached();
        prefixes.to_vec()
    }

    fn clusters(
        &mut self,
        font: FontId,
        font_size: Pixels,
        text: &str,
        rtl: bool,
    ) -> Option<(f32, Vec<BrowserCluster>)> {
        if !self.has_clusters {
            return None;
        }
        let css = self.css(font, f32::from(font_size), false);
        count(|stats| stats.cluster_calls += 1);
        let (width, clusters) = match canvas::clusters(&css, rtl, text) {
            Ok(Some(found)) => found,
            Ok(None) => return None,
            Err(error) => {
                log::warn!("reading text clusters failed: {error:#}");
                return None;
            }
        };
        // Byte offsets of the UTF-16 offsets.
        let mut offsets = Vec::with_capacity(text.len() + 1);
        let mut units = 0u32;
        for (index, character) in text.char_indices() {
            offsets.push((units, index));
            units += character.len_utf16() as u32;
        }
        offsets.push((units, text.len()));
        let byte = |unit: u32| {
            let at = offsets.partition_point(|(start, _)| *start <= unit);
            offsets[at.saturating_sub(1)].1
        };
        Some((
            width,
            clusters
                .into_iter()
                .map(|(start, end, x)| (byte(start)..byte(end), x))
                .collect(),
        ))
    }

    fn glyph(&mut self, font: FontId, text: &str, rtl: bool, color: bool) -> GlyphId {
        self.intern(font, text, rtl, color)
    }

    fn line_metrics(&mut self, font: FontId, font_size: Pixels) -> (f32, f32) {
        self.fonts.get(font.0).map_or((0., 0.), |font| {
            let scale = f32::from(font_size) / font.metrics.units_per_em as f32;
            (font.metrics.ascent * scale, -font.metrics.descent * scale)
        })
    }

    fn draws_clusters(&mut self, font: FontId) -> bool {
        self.fonts
            .get(font.0)
            .is_some_and(|font| font.draws_clusters)
    }
}

impl PlatformTextSystem for BrowserTextSystem {
    fn add_fonts(&self, fonts: Vec<Cow<'static, [u8]>>) -> Result<()> {
        let mut state = self.state.write();
        for bytes in fonts {
            let Some(info) = sfnt::read_face(&bytes) else {
                log::warn!("skipping a font the browser text system cannot read");
                continue;
            };
            let alias = format!("gpui {} {}", info.family, state.faces.len());
            if let Err(error) =
                canvas::register_face(&alias, &bytes, info.weight, info.style.css(), None)
            {
                log::warn!("skipping font {}: {error:#}", info.family);
                continue;
            }
            state.faces.push(Face {
                info,
                bytes,
                alias,
                feature_aliases: HashMap::new(),
            });
        }
        // Fonts resolve again (GPUI asks once more): a family named as a fallback may be
        // the app's own now. Ids already handed out keep their fonts.
        state.font_ids.clear();
        Ok(())
    }

    fn all_font_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .state
            .read()
            .faces
            .iter()
            .map(|face| face.info.family.clone())
            .collect();
        names.sort_unstable();
        names.dedup();
        names
    }

    fn font_id(&self, font: &Font) -> Result<FontId> {
        let key = FontKey {
            family: font.family.clone(),
            features: font.features.clone(),
            fallbacks: font.fallbacks.clone(),
            weight: font.weight.0.to_bits(),
            style: font.style,
        };
        if let Some(id) = self.state.read().font_ids.get(&key) {
            return Ok(*id);
        }
        let mut state = self.state.write();
        if let Some(id) = state.font_ids.get(&key) {
            return Ok(*id);
        }
        let family = gpui::font_name_with_fallbacks(&font.family, &self.system_font_fallback);
        let features = feature_settings(&font.features);
        let (primary, weight, style, metrics, monospace) =
            if let Some(face) = state.best_face(family, font) {
                let alias = state.face_alias(face, features.as_deref())?;
                let info = &state.faces[face].info;
                (
                    quote(&alias),
                    info.weight,
                    info.style.css(),
                    face_metrics(&info.metrics),
                    info.monospace,
                )
            } else if let Some(generic) = GENERIC_FAMILIES
                .iter()
                .find(|generic| generic.eq_ignore_ascii_case(family))
            {
                (
                    (*generic).to_string(),
                    font.weight.0.round().clamp(1., 1000.) as u16,
                    css_style(font.style),
                    generic_metrics(generic)?,
                    *generic == "monospace" || *generic == "ui-monospace",
                )
            } else {
                bail!("font family {family} is not loaded");
            };
        let mut families = vec![primary];
        if let Some(fallbacks) = &font.fallbacks {
            for name in fallbacks.fallback_list() {
                let name = gpui::font_name_with_fallbacks(name, &self.system_font_fallback);
                match state.best_face(name, font) {
                    Some(face) => {
                        families.push(quote(&state.face_alias(face, features.as_deref())?))
                    }
                    None => families.push(quote(name)),
                }
            }
        }
        families.push((if monospace { "monospace" } else { "sans-serif" }).to_string());
        let draws_clusters = font
            .features
            .tag_value_list()
            .iter()
            .any(|(tag, value)| *value == 0 && matches!(tag.as_str(), "liga" | "calt"));
        ensure!(state.fonts.len() < usize::MAX, "font ids exhausted");
        let id = FontId(state.fonts.len());
        state.fonts.push(BrowserFont {
            families: families.join(", "),
            weight,
            style,
            metrics,
            draws_clusters,
        });
        state.font_ids.insert(key, id);
        Ok(id)
    }

    fn font_metrics(&self, font_id: FontId) -> FontMetrics {
        self.state.read().fonts.get(font_id.0).map_or_else(
            || {
                face_metrics(&sfnt::FaceMetrics {
                    units_per_em: 1000,
                    ascent: 900.,
                    descent: 250.,
                    ..sfnt::FaceMetrics::default()
                })
            },
            |font| font.metrics,
        )
    }

    fn typographic_bounds(&self, font_id: FontId, glyph_id: GlyphId) -> Result<Bounds<f32>> {
        let ink = self.unit_ink(font_id, glyph_id)?;
        Ok(Bounds {
            origin: point(ink.left, -ink.ascent),
            size: size(ink.right - ink.left, ink.ascent + ink.descent),
        })
    }

    fn advance(&self, font_id: FontId, glyph_id: GlyphId) -> Result<Size<f32>> {
        Ok(size(self.unit_ink(font_id, glyph_id)?.advance, 0.))
    }

    fn glyph_for_char(&self, font_id: FontId, character: char) -> Option<GlyphId> {
        let mut buffer = [0; 4];
        let text = character.encode_utf8(&mut buffer);
        let color = layout::is_emoji(text);
        Some(self.state.write().intern(font_id, text, false, color))
    }

    fn glyph_raster_bounds(&self, params: &RenderGlyphParams) -> Result<Bounds<DevicePixels>> {
        if params.glyph_id == EMPTY_GLYPH {
            return Ok(Bounds::default());
        }
        let (css, rtl, text) = self.glyph_drawing(params)?;
        count(|stats| stats.ink_boxes += 1);
        let ink = canvas::ink(&css, rtl, &text)?;
        if ink.right <= ink.left || ink.ascent + ink.descent <= 0. {
            return Ok(Bounds::default());
        }
        let (offset_x, offset_y) = subpixel_offset(params);
        let left = (f64::from(ink.left) + f64::from(offset_x)).floor() - 1.;
        let top = (-f64::from(ink.ascent) + f64::from(offset_y)).floor() - 1.;
        let right = (f64::from(ink.right) + f64::from(offset_x)).ceil() + 1.;
        let bottom = (f64::from(ink.descent) + f64::from(offset_y)).ceil() + 1.;
        ensure!(
            [left, top, right, bottom]
                .into_iter()
                .all(|value| value.abs() < f64::from(i32::MAX)),
            "glyph bounds exceed device coordinates"
        );
        Ok(Bounds {
            origin: point((left as i32).into(), (top as i32).into()),
            size: size(
                ((right - left) as i32).into(),
                ((bottom - top) as i32).into(),
            ),
        })
    }

    fn rasterize_glyph(
        &self,
        params: &RenderGlyphParams,
        bounds: Bounds<DevicePixels>,
    ) -> Result<(Size<DevicePixels>, Vec<u8>)> {
        if params.glyph_id == EMPTY_GLYPH {
            return Ok((Size::default(), Vec::new()));
        }
        let start = now();
        let (css, rtl, text) = self.glyph_drawing(params)?;
        let color = self
            .state
            .read()
            .glyph_entry(params.font_id, params.glyph_id)?
            .color;
        let mut pixels =
            match canvas::rasterize(&css, rtl, &text, bounds, subpixel_offset(params), color)? {
                canvas::Raster::Pixels(pixels) => pixels,
                // Copied into the atlas from the canvas: no bytes.
                canvas::Raster::Staged => Vec::new(),
            };
        if params.subpixel_rendering && !color {
            pixels = pixels.into_iter().flat_map(|alpha| [alpha; 4]).collect();
        }
        let elapsed = now() - start;
        count(|stats| {
            stats.rasters += 1;
            stats.raster_ms += elapsed;
        });
        Ok((bounds.size, pixels))
    }

    fn layout_line(&self, text: &str, font_size: Pixels, runs: &[FontRun]) -> LineLayout {
        let start = now();
        let layout = layout::layout_line(
            text,
            font_size,
            runs,
            &mut *self.state.write(),
            self.options,
        );
        let elapsed = now() - start;
        count(|stats| {
            stats.layouts += 1;
            stats.layout_ms += elapsed;
        });
        layout
    }

    fn recommended_rendering_mode(
        &self,
        _font_id: FontId,
        _font_size: Pixels,
    ) -> TextRenderingMode {
        // A canvas draws text in grayscale over a transparent background.
        TextRenderingMode::Grayscale
    }
}

impl BrowserTextSystem {
    /// A pseudo-glyph's text in its font at the font's own em size (so in font units).
    fn unit_ink(&self, font_id: FontId, glyph_id: GlyphId) -> Result<canvas::Ink> {
        if glyph_id == EMPTY_GLYPH {
            return Ok(canvas::Ink::default());
        }
        let state = self.state.read();
        let entry = state.glyph_entry(font_id, glyph_id)?;
        let font = state.fonts.get(font_id.0).context("unknown font")?;
        let css = state.css(font_id, font.metrics.units_per_em as f32, entry.color);
        canvas::ink(&css, entry.rtl, &entry.text)
    }

    /// What drawing a glyph at its device size takes: the CSS font, the direction, the text.
    fn glyph_drawing(&self, params: &RenderGlyphParams) -> Result<(String, bool, String)> {
        let state = self.state.read();
        let entry = state.glyph_entry(params.font_id, params.glyph_id)?;
        let font_size = f32::from(params.font_size) * params.scale_factor;
        ensure!(
            font_size.is_finite() && font_size > 0.,
            "invalid glyph size {font_size}"
        );
        Ok((
            state.css(params.font_id, font_size, entry.color),
            entry.rtl,
            entry.text.to_string(),
        ))
    }
}

/// `font-feature-settings` for GPUI's features, or `None` for none.
fn feature_settings(features: &FontFeatures) -> Option<String> {
    let list = features.tag_value_list();
    if list.is_empty() {
        return None;
    }
    Some(
        list.iter()
            .filter(|(tag, _)| {
                tag.len() == 4 && tag.chars().all(|c| c.is_ascii_graphic() && c != '"')
            })
            .map(|(tag, value)| format!("\"{tag}\" {value}"))
            .collect::<Vec<_>>()
            .join(", "),
    )
}

fn face_metrics(metrics: &sfnt::FaceMetrics) -> FontMetrics {
    FontMetrics {
        units_per_em: u32::from(metrics.units_per_em.max(1)),
        ascent: metrics.ascent,
        descent: -metrics.descent,
        line_gap: metrics.line_gap,
        underline_position: metrics.underline_position,
        underline_thickness: metrics.underline_thickness,
        cap_height: metrics.cap_height,
        x_height: metrics.x_height,
        bounding_box: Bounds {
            origin: point(0., 0.),
            size: size(metrics.max_advance, metrics.ascent + metrics.descent),
        },
    }
}

/// A generic family's metrics, measured by the page at 1000 px (so in units of a 1000 em).
fn generic_metrics(generic: &str) -> Result<FontMetrics> {
    let css = format!("1000px {generic}");
    let (ascent, descent) =
        canvas::font_box(&css).with_context(|| format!("measuring {generic}"))?;
    let cap_height = canvas::ink(&css, false, "H")?.ascent;
    let x_height = canvas::ink(&css, false, "x")?.ascent;
    let max_advance = canvas::width(&css, false, "W")?;
    Ok(face_metrics(&sfnt::FaceMetrics {
        units_per_em: 1000,
        ascent,
        descent,
        line_gap: 0.,
        underline_position: -100.,
        underline_thickness: 50.,
        cap_height,
        x_height,
        max_advance,
    }))
}

fn css_style(style: FontStyle) -> &'static str {
    match style {
        FontStyle::Normal => "normal",
        FontStyle::Italic => "italic",
        FontStyle::Oblique => "oblique",
    }
}

fn quote(family: &str) -> String {
    let mut quoted = String::from("\"");
    for character in family.chars() {
        match character {
            '\\' | '"' => {
                quoted.push('\\');
                quoted.push(character);
            }
            character if character.is_control() => quoted.push(' '),
            character => quoted.push(character),
        }
    }
    quoted.push('"');
    quoted
}

fn subpixel_offset(params: &RenderGlyphParams) -> (f32, f32) {
    (
        f32::from(params.subpixel_variant.x) / SUBPIXEL_VARIANTS_X as f32,
        f32::from(params.subpixel_variant.y) / SUBPIXEL_VARIANTS_Y as f32,
    )
}
