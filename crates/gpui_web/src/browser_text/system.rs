//! Astryx patch R59: GPUI's text shaped and drawn by the page (`BrowserTextSystem`). See
//! `browser_text.rs` for the design; this file holds the fonts and the caches.

use super::canvas;
use super::glyphs::{GlyphTable, GlyphText};
use super::layout::{self, BrowserCluster, EMPTY_GLYPH, LayoutOptions, Measure};
use super::sfnt::{self, FaceInfo};
use anyhow::{Context as _, Result, bail, ensure};
use gpui::{
    Bounds, DevicePixels, Font, FontFallbacks, FontFeatures, FontId, FontMetrics, FontRun,
    FontStyle, GlyphId, LineLayout, Pixels, PlatformTextSystem, RenderGlyphParams,
    SUBPIXEL_VARIANTS_X, SUBPIXEL_VARIANTS_Y, Size, TextRenderingMode, point, size,
};
use parking_lot::RwLock;
use std::{borrow::Cow, collections::HashMap, sync::Arc};

/// Measurements kept before the caches start over.
const MAX_CACHED: usize = 50_000;

/// R61: texts of more than one character kept as pseudo-glyphs before the least recently used
/// are forgotten (`glyphs`). A page draws a few hundred; a live page of Arabic words or code
/// adds more as it runs.
const MAX_GLYPHS: usize = 8192;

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

struct State {
    faces: Vec<Face>,
    fonts: Vec<BrowserFont>,
    font_ids: HashMap<FontKey, FontId>,
    glyphs: GlyphTable,
    /// R61: CSS fonts by font, size and color, since glyphs ask for theirs twice each.
    css: HashMap<(FontId, u32, bool), Arc<str>>,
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
    /// Letter-spaced text (GPUI turns its ligatures off, R38): its clusters move.
    draws_clusters: bool,
    /// R61: monospaced, so its runs of code symbols are drawn whole.
    monospace: bool,
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct FontKey {
    family: gpui::SharedString,
    features: FontFeatures,
    fallbacks: Option<FontFallbacks>,
    weight: u32,
    style: FontStyle,
}

impl BrowserTextSystem {
    pub(crate) fn new(system_font_fallback: &str) -> Self {
        let has_clusters = canvas::has_clusters();
        #[cfg(feature = "browser-text-stats")]
        super::stats::install(has_clusters);
        Self {
            state: RwLock::new(State {
                faces: Vec::new(),
                fonts: Vec::new(),
                font_ids: HashMap::new(),
                glyphs: GlyphTable::new(MAX_GLYPHS),
                css: HashMap::new(),
                widths: HashMap::new(),
                prefixes: HashMap::new(),
                cached: 0,
                has_clusters,
            }),
            options: LayoutOptions {
                browser_clusters: has_clusters,
            },
            system_font_fallback: system_font_fallback.to_string(),
        }
    }
}

impl State {
    fn css(&mut self, font_id: FontId, font_size: f32, color: bool) -> Arc<str> {
        let key = (font_id, font_size.to_bits(), color);
        if let Some(css) = self.css.get(&key) {
            return css.clone();
        }
        let css: Arc<str> = match self.fonts.get(font_id.0) {
            None => format!("{font_size}px sans-serif").into(),
            Some(font) if color => {
                format!("{font_size}px {EMOJI_FAMILIES}, {}", font.families).into()
            }
            Some(font) => format!(
                "{} {} {font_size}px {}",
                font.style, font.weight, font.families
            )
            .into(),
        };
        if self.css.len() >= 4096 {
            self.css.clear();
        }
        self.css.insert(key, css.clone());
        css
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
                // R73: a variable face is as near as its range comes.
                style_penalty + face.info.weight_distance(font.weight.0) as u32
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
            &face.info.weight_descriptor(),
            face.info.style.css(),
            Some(features),
        )?;
        face.feature_aliases
            .insert(features.to_string(), alias.clone());
        Ok(alias)
    }

    /// What a pseudo-glyph draws.
    fn glyph_text(&mut self, font: FontId, glyph: GlyphId) -> Result<GlyphText<'_>> {
        self.glyphs.get(font, glyph).context("unknown pseudo-glyph")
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
        count!(|stats| stats.measured += 1);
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
        count!(|stats| {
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
        count!(|stats| stats.cluster_calls += 1);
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
        self.glyphs.intern(font, text, rtl, color)
    }

    fn line_metrics(&mut self, font: FontId, font_size: Pixels) -> (f32, f32) {
        self.fonts.get(font.0).map_or((0., 0.), |font| {
            let scale = f32::from(font_size) / font.metrics.units_per_em as f32;
            (font.metrics.ascent * scale, -font.metrics.descent * scale)
        })
    }

    fn draws_symbol_runs(&mut self, font: FontId) -> bool {
        self.fonts
            .get(font.0)
            .is_some_and(|font| font.monospace && !font.draws_clusters)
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
            if let Err(error) = canvas::register_face(
                &alias,
                &bytes,
                &info.weight_descriptor(),
                info.style.css(),
                None,
            ) {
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
                    // R73: a variable face draws the weight asked for, within its range.
                    info.drawn_weight(font.weight.0),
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
            monospace,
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
        Some(
            self.state
                .write()
                .glyphs
                .intern(font_id, text, false, color),
        )
    }

    fn glyph_raster_bounds(&self, params: &RenderGlyphParams) -> Result<Bounds<DevicePixels>> {
        if params.glyph_id == EMPTY_GLYPH {
            return Ok(Bounds::default());
        }
        let (css, rtl, text, _) = self.glyph_drawing(params)?;
        count!(|stats| stats.ink_boxes += 1);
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
        #[cfg(feature = "browser-text-stats")]
        let start = super::stats::now();
        let (css, rtl, text, color) = self.glyph_drawing(params)?;
        let mut pixels =
            match canvas::rasterize(&css, rtl, &text, bounds, subpixel_offset(params), color)? {
                canvas::Raster::Pixels(pixels) => pixels,
                // Staged for the atlas, which takes the pixels later: no bytes now.
                canvas::Raster::Staged => Vec::new(),
            };
        if params.subpixel_rendering && !color {
            pixels = pixels.into_iter().flat_map(|alpha| [alpha; 4]).collect();
        }
        count!(|stats| {
            stats.rasters += 1;
            stats.raster_ms += super::stats::now() - start;
        });
        Ok((bounds.size, pixels))
    }

    fn layout_line(&self, text: &str, font_size: Pixels, runs: &[FontRun]) -> LineLayout {
        #[cfg(feature = "browser-text-stats")]
        let start = super::stats::now();
        let mut state = self.state.write();
        let layout = layout::layout_line(text, font_size, runs, &mut *state, self.options);
        count!(|stats| {
            stats.layouts += 1;
            stats.layout_ms += super::stats::now() - start;
            stats.table = state.glyphs.len() as u64;
        });
        layout
    }

    fn forget_unused_glyphs(&self) -> Vec<(FontId, GlyphId)> {
        let forgotten = self.state.write().glyphs.collect();
        count!(|stats| {
            if !forgotten.is_empty() {
                stats.collections += 1;
                stats.forgotten += forgotten.len() as u64;
            }
        });
        forgotten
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
        let mut state = self.state.write();
        let units_per_em = state
            .fonts
            .get(font_id.0)
            .context("unknown font")?
            .metrics
            .units_per_em;
        let (text, rtl, color) = {
            let glyph = state.glyph_text(font_id, glyph_id)?;
            (glyph.text.into_owned(), glyph.rtl, glyph.color)
        };
        let css = state.css(font_id, units_per_em as f32, color);
        canvas::ink(&css, rtl, &text)
    }

    /// What drawing a glyph at its device size takes: the CSS font, the direction, the text and
    /// whether it is drawn in color.
    fn glyph_drawing(&self, params: &RenderGlyphParams) -> Result<(Arc<str>, bool, String, bool)> {
        let font_size = f32::from(params.font_size) * params.scale_factor;
        ensure!(
            font_size.is_finite() && font_size > 0.,
            "invalid glyph size {font_size}"
        );
        let mut state = self.state.write();
        let (text, rtl, color) = {
            let glyph = state.glyph_text(params.font_id, params.glyph_id)?;
            (glyph.text.into_owned(), glyph.rtl, glyph.color)
        };
        Ok((
            state.css(params.font_id, font_size, color),
            rtl,
            text,
            color,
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
