use std::{
    borrow::Cow,
    ffi::{c_uint, c_void},
    mem::ManuallyDrop,
};

use anyhow::{Context, Result};
use gpui_util::{ResultExt, collections::FxHashMap, maybe};
use parking_lot::{RwLock, RwLockUpgradableReadGuard};
use smallvec::SmallVec;
use windows::{
    Win32::{
        Foundation::*,
        Globalization::GetUserDefaultLocaleName,
        Graphics::{DirectWrite::*, Gdi::LOGFONTW},
        System::SystemServices::LOCALE_NAME_MAX_LENGTH,
        UI::WindowsAndMessaging::*,
    },
    core::*,
};
use windows_numerics::Vector2;

use crate::*;
use gpui::*;

#[derive(Debug)]
struct FontInfo {
    font_family_h: HSTRING,
    font_face: IDWriteFontFace3,
    features: IDWriteTypography,
    fallbacks: Option<IDWriteFontFallback>,
    font_collection: IDWriteFontCollection1,
}

pub(crate) struct DirectWriteTextSystem {
    components: DirectWriteComponents,
    state: RwLock<DirectWriteState>,
}

struct DirectWriteComponents {
    locale: HSTRING,
    factory: IDWriteFactory5,
    in_memory_loader: IDWriteInMemoryFontFileLoader,
    builder: IDWriteFontSetBuilder1,
    text_renderer: TextRendererWrapper,
    system_ui_font_name: SharedString,
    system_subpixel_rendering: bool,
}

impl Drop for DirectWriteComponents {
    fn drop(&mut self) {
        unsafe {
            let _ = self
                .factory
                .UnregisterFontFileLoader(&self.in_memory_loader);
        }
    }
}

struct DirectWriteState {
    system_font_collection: IDWriteFontCollection1,
    custom_font_collection: IDWriteFontCollection1,
    fonts: Vec<FontInfo>,
    font_to_font_id: FxHashMap<Font, FontId>,
    font_info_cache: FxHashMap<usize, FontId>,
    tab_intervals: FxHashMap<(FontId, Pixels), Pixels>,
    layout_line_scratch: Vec<u16>,
    glyph_utf16_starts_scratch: Vec<usize>,
    run_order_scratch: Vec<(f32, usize)>,
    index_converter: StringIndexConverter,
    /// Numbers put together from glyphs shaped once, by font and size (Astryx patch R69).
    composed: FxHashMap<(FontId, u32), Composed>,
}

impl DirectWriteTextSystem {
    pub(crate) fn new() -> Result<Self> {
        let factory: IDWriteFactory5 = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)? };
        // The `IDWriteInMemoryFontFileLoader` here is supported starting from
        // Windows 10 Creators Update, which consequently requires the entire
        // `DirectWriteTextSystem` to run on `win10 1703`+.
        let in_memory_loader = unsafe { factory.CreateInMemoryFontFileLoader()? };
        unsafe { factory.RegisterFontFileLoader(&in_memory_loader)? };
        let builder = unsafe { factory.CreateFontSetBuilder()? };
        let mut locale = [0u16; LOCALE_NAME_MAX_LENGTH as usize];
        unsafe { GetUserDefaultLocaleName(&mut locale) };
        let locale = HSTRING::from_wide(&locale);
        let text_renderer = TextRendererWrapper::new(locale.clone());

        let system_subpixel_rendering = get_system_subpixel_rendering();
        let system_ui_font_name = get_system_ui_font_name();
        let components = DirectWriteComponents {
            locale,
            factory,
            in_memory_loader,
            builder,
            text_renderer,
            system_ui_font_name,
            system_subpixel_rendering,
        };

        let system_font_collection = unsafe {
            let mut result = None;
            components
                .factory
                .GetSystemFontCollection(false, &mut result, false)?;
            result.context("Failed to get system font collection")?
        };
        let custom_font_set = unsafe { components.builder.CreateFontSet()? };
        let custom_font_collection = unsafe {
            components
                .factory
                .CreateFontCollectionFromFontSet(&custom_font_set)?
        };

        Ok(Self {
            components,
            state: RwLock::new(DirectWriteState {
                system_font_collection,
                custom_font_collection,
                fonts: Vec::new(),
                font_to_font_id: FxHashMap::default(),
                font_info_cache: FxHashMap::default(),
                tab_intervals: FxHashMap::default(),
                layout_line_scratch: Vec::new(),
                glyph_utf16_starts_scratch: Vec::new(),
                run_order_scratch: Vec::new(),
                index_converter: StringIndexConverter::default(),
                composed: FxHashMap::default(),
            }),
        })
    }
}

impl PlatformTextSystem for DirectWriteTextSystem {
    fn add_fonts(&self, fonts: Vec<Cow<'static, [u8]>>) -> Result<()> {
        self.state.write().add_fonts(&self.components, fonts)
    }

    fn all_font_names(&self) -> Vec<String> {
        self.state.read().all_font_names(&self.components)
    }

    fn font_id(&self, font: &Font) -> Result<FontId> {
        let lock = self.state.upgradable_read();
        if let Some(font_id) = lock.font_to_font_id.get(font) {
            Ok(*font_id)
        } else {
            RwLockUpgradableReadGuard::upgrade(lock)
                .select_and_cache_font(&self.components, font)
                .with_context(|| format!("Failed to select font: {:?}", font))
        }
    }

    fn font_metrics(&self, font_id: FontId) -> FontMetrics {
        self.state.read().font_metrics(font_id)
    }

    fn typographic_bounds(&self, font_id: FontId, glyph_id: GlyphId) -> Result<Bounds<f32>> {
        self.state.read().get_typographic_bounds(font_id, glyph_id)
    }

    fn advance(&self, font_id: FontId, glyph_id: GlyphId) -> anyhow::Result<Size<f32>> {
        self.state.read().get_advance(font_id, glyph_id)
    }

    fn glyph_for_char(&self, font_id: FontId, ch: char) -> Option<GlyphId> {
        self.state.read().glyph_for_char(font_id, ch)
    }

    fn glyph_raster_bounds(
        &self,
        params: &RenderGlyphParams,
    ) -> anyhow::Result<Bounds<DevicePixels>> {
        self.state.read().raster_bounds(&self.components, params)
    }

    fn rasterize_glyph(
        &self,
        params: &RenderGlyphParams,
        raster_bounds: Bounds<DevicePixels>,
    ) -> anyhow::Result<(Size<DevicePixels>, Vec<u8>)> {
        self.state
            .read()
            .rasterize_glyph(&self.components, params, raster_bounds)
    }

    fn layout_line(&self, text: &str, font_size: Pixels, runs: &[FontRun]) -> LineLayout {
        self.state
            .write()
            .layout_line(&self.components, text, font_size, runs)
            .log_err()
            .unwrap_or(LineLayout {
                font_size,
                ..Default::default()
            })
    }

    fn recommended_rendering_mode(
        &self,
        _font_id: FontId,
        _font_size: Pixels,
    ) -> TextRenderingMode {
        if self.components.system_subpixel_rendering {
            TextRenderingMode::Subpixel
        } else {
            TextRenderingMode::Grayscale
        }
    }
}

impl DirectWriteState {
    fn select_and_cache_font(
        &mut self,
        components: &DirectWriteComponents,
        font: &Font,
    ) -> Option<FontId> {
        let select_font = |this: &mut DirectWriteState, font: &Font| -> Option<FontId> {
            let info = [&this.custom_font_collection, &this.system_font_collection]
                .into_iter()
                .find_map(|font_collection| unsafe {
                    DirectWriteState::make_font_from_font_collection(
                        font,
                        font_collection,
                        &components.factory,
                        &this.system_font_collection,
                        &components.system_ui_font_name,
                    )
                })?;

            let font_id = FontId(this.fonts.len());
            let font_face_key = info.font_face.cast::<IUnknown>().unwrap().as_raw().addr();
            this.fonts.push(info);
            this.font_info_cache.insert(font_face_key, font_id);
            Some(font_id)
        };

        let mut font_id = select_font(self, font);
        if font_id.is_none() {
            // try updating system fonts and reselect
            let mut collection = None;
            let font_collection_updated = unsafe {
                components
                    .factory
                    .GetSystemFontCollection(false, &mut collection, true)
            }
            .log_err()
            .is_some();
            if font_collection_updated && let Some(collection) = collection {
                self.system_font_collection = collection;
            }
            font_id = select_font(self, font);
        };
        let font_id = font_id?;
        self.font_to_font_id.insert(font.clone(), font_id);
        Some(font_id)
    }

    fn add_fonts(
        &mut self,
        components: &DirectWriteComponents,
        fonts: Vec<Cow<'static, [u8]>>,
    ) -> Result<()> {
        for font_data in fonts {
            match font_data {
                Cow::Borrowed(data) => unsafe {
                    let font_file = components
                        .in_memory_loader
                        .CreateInMemoryFontFileReference(
                            &components.factory,
                            data.as_ptr().cast(),
                            data.len() as _,
                            None,
                        )?;
                    components.builder.AddFontFile(&font_file)?;
                },
                Cow::Owned(data) => unsafe {
                    let font_file = components
                        .in_memory_loader
                        .CreateInMemoryFontFileReference(
                            &components.factory,
                            data.as_ptr().cast(),
                            data.len() as _,
                            None,
                        )?;
                    components.builder.AddFontFile(&font_file)?;
                },
            }
        }
        let set = unsafe { components.builder.CreateFontSet()? };
        let collection = unsafe { components.factory.CreateFontCollectionFromFontSet(&set)? };
        self.custom_font_collection = collection;

        Ok(())
    }

    fn generate_font_fallbacks(
        fallbacks: &FontFallbacks,
        factory: &IDWriteFactory5,
        system_font_collection: &IDWriteFontCollection1,
    ) -> Result<Option<IDWriteFontFallback>> {
        let fallback_list = fallbacks.fallback_list();
        if fallback_list.is_empty() {
            return Ok(None);
        }
        unsafe {
            let builder = factory.CreateFontFallbackBuilder()?;
            let font_set = &system_font_collection.GetFontSet()?;
            let mut unicode_ranges = Vec::new();
            for family_name in fallback_list {
                let family_name = HSTRING::from(family_name);
                let Some(fonts) = font_set
                    .GetMatchingFonts(
                        &family_name,
                        DWRITE_FONT_WEIGHT_NORMAL,
                        DWRITE_FONT_STRETCH_NORMAL,
                        DWRITE_FONT_STYLE_NORMAL,
                    )
                    .log_err()
                else {
                    continue;
                };
                let Ok(font_face) = fonts.GetFontFaceReference(0) else {
                    continue;
                };
                let font = font_face.CreateFontFace()?;
                let mut count = 0;
                font.GetUnicodeRanges(None, &mut count).ok();
                if count == 0 {
                    continue;
                }
                unicode_ranges.clear();
                unicode_ranges.resize_with(count as usize, DWRITE_UNICODE_RANGE::default);
                let Some(_) = font
                    .GetUnicodeRanges(Some(&mut unicode_ranges), &mut count)
                    .log_err()
                else {
                    continue;
                };
                builder.AddMapping(
                    &unicode_ranges,
                    &[family_name.as_ptr()],
                    None,
                    None,
                    None,
                    1.0,
                )?;
            }
            let system_fallbacks = factory.GetSystemFontFallback()?;
            builder.AddMappings(&system_fallbacks)?;
            Ok(Some(builder.CreateFontFallback()?))
        }
    }

    unsafe fn generate_font_features(
        factory: &IDWriteFactory5,
        font_features: &FontFeatures,
    ) -> Result<IDWriteTypography> {
        let direct_write_features = unsafe { factory.CreateTypography()? };
        apply_font_features(&direct_write_features, font_features)?;
        Ok(direct_write_features)
    }

    unsafe fn make_font_from_font_collection(
        &Font {
            ref family,
            ref features,
            ref fallbacks,
            weight,
            style,
        }: &Font,
        collection: &IDWriteFontCollection1,
        factory: &IDWriteFactory5,
        system_font_collection: &IDWriteFontCollection1,
        system_ui_font_name: &SharedString,
    ) -> Option<FontInfo> {
        const SYSTEM_UI_FONT_NAME: &str = ".SystemUIFont";
        let family = if family == SYSTEM_UI_FONT_NAME {
            system_ui_font_name
        } else {
            gpui::font_name_with_fallbacks_shared(&family, &system_ui_font_name)
        };
        let fontset = unsafe { collection.GetFontSet().log_err()? };
        let font_family_h = HSTRING::from(family.as_str());
        let font = unsafe {
            fontset
                .GetMatchingFonts(
                    &font_family_h,
                    font_weight_to_dwrite(weight),
                    DWRITE_FONT_STRETCH_NORMAL,
                    font_style_to_dwrite(style),
                )
                .log_err()?
        };
        let total_number = unsafe { font.GetFontCount() };
        for index in 0..total_number {
            let res = maybe!({
                let font_face_ref = unsafe { font.GetFontFaceReference(index).log_err()? };
                let font_face = unsafe { font_face_ref.CreateFontFace().log_err()? };
                let direct_write_features =
                    unsafe { Self::generate_font_features(factory, features).log_err()? };
                let fallbacks = fallbacks.as_ref().and_then(|fallbacks| {
                    Self::generate_font_fallbacks(fallbacks, factory, system_font_collection)
                        .log_err()
                        .flatten()
                });
                let font_info = FontInfo {
                    font_family_h: font_family_h.clone(),
                    font_face,
                    features: direct_write_features,
                    fallbacks,
                    font_collection: collection.clone(),
                };
                Some(font_info)
            });
            if res.is_some() {
                return res;
            }
        }
        None
    }

    /// A line of digits and the signs numbers are written with, put together from glyphs
    /// this font shaped once (Astryx patch R69), or `None` to shape it.
    fn compose_line(
        &mut self,
        components: &DirectWriteComponents,
        text: &str,
        font_size: Pixels,
        font_id: FontId,
    ) -> Option<LineLayout> {
        if text.is_empty() || text.len() > COMPOSED_MAX_BYTES {
            return None;
        }
        let mut symbols = SmallVec::<[u8; 32]>::new();
        for character in text.chars() {
            symbols.push(composed_symbol(character)?);
        }
        let key = (font_id, font_size.as_f32().to_bits());
        let entry = self.composed.entry(key).or_insert(Composed::Counting(0));
        match entry {
            Composed::Counting(count) if *count + 1 < COMPOSED_AFTER_LINES => {
                *count += 1;
                return None;
            }
            Composed::Counting(_) => {
                let glyphs = ComposedGlyphs::shape(self, components, font_id, font_size);
                self.composed.insert(
                    key,
                    glyphs.map_or(Composed::Unusable, |glyphs| {
                        Composed::Ready(Box::new(glyphs))
                    }),
                );
            }
            Composed::Ready(_) | Composed::Unusable => {}
        }
        match self.composed.get(&key) {
            Some(Composed::Ready(glyphs)) if glyphs.composes(&symbols) => {
                // The font id DirectWrite's run would report: the one GPUI keeps for the
                // face now (a font registered later with the same face takes it over).
                let run_font_id = *self.font_info_cache.get(&glyphs.face_key)?;
                Some(glyphs.compose(text, &symbols, font_size, run_font_id))
            }
            _ => None,
        }
    }

    fn layout_line(
        &mut self,
        components: &DirectWriteComponents,
        text: &str,
        font_size: Pixels,
        font_runs: &[FontRun],
    ) -> Result<LineLayout> {
        if let [run] = font_runs
            && run.len == text.len()
            && let Some(layout) = self.compose_line(components, text, font_size, run.font_id)
        {
            return Ok(layout);
        }
        let tab_interval = if let Some(first_run) = font_runs.first() {
            let key = (first_run.font_id, font_size);
            let interval = match self.tab_intervals.get(&key).copied() {
                Some(interval) => interval,
                None => {
                    let space = self
                        .glyph_for_char(first_run.font_id, ' ')
                        .context("failed to find the initial font's space glyph")?;
                    let advance = self.get_advance(first_run.font_id, space)?.width;
                    let units_per_em = self.font_metrics(first_run.font_id).units_per_em;
                    let interval = font_size * (4.0 * advance / units_per_em as f32);
                    self.tab_intervals.insert(key, interval);
                    interval
                }
            };
            Some(interval)
        } else {
            None
        };
        if !text.contains(is_line_separator) {
            return self.layout_line_without_separators(
                components,
                text,
                font_size,
                font_runs,
                tab_interval,
            );
        }

        // DirectWrite honors mandatory breaks even without wrapping. Keep each
        // separator at a segment's end so no subsequent text moves to a new baseline.
        let mut layout = LineLayout {
            font_size,
            len: text.len(),
            ..Default::default()
        };
        let mut remaining_runs = font_runs;
        let mut run_offset = 0;
        let mut text_offset = 0;
        let mut segment_runs = SmallVec::<[FontRun; 4]>::new();
        for segment in text.split_inclusive(is_line_separator) {
            segment_runs.clear();
            let mut remaining_bytes = segment.len();
            while remaining_bytes > 0 {
                let Some(run) = remaining_runs.first() else {
                    break;
                };
                let len = remaining_bytes.min(run.len - run_offset);
                if len > 0 {
                    segment_runs.push(FontRun {
                        len,
                        font_id: run.font_id,
                    });
                }
                remaining_bytes -= len;
                run_offset += len;
                if run_offset == run.len {
                    remaining_runs = &remaining_runs[1..];
                    run_offset = 0;
                }
            }

            let segment_layout = self.layout_line_without_separators(
                components,
                segment,
                font_size,
                &segment_runs,
                tab_interval,
            )?;
            for mut run in segment_layout.runs {
                run.glyphs.translate(text_offset, layout.width);
                if let Some(last) = layout.runs.last_mut()
                    && last.font_id == run.font_id
                {
                    last.glyphs.append(&mut run.glyphs);
                } else {
                    layout.runs.push(run);
                }
            }
            layout.width += segment_layout.width;
            layout.ascent = layout.ascent.max(segment_layout.ascent);
            layout.descent = layout.descent.max(segment_layout.descent);
            text_offset += segment.len();
        }
        Ok(layout)
    }

    fn layout_line_without_separators(
        &mut self,
        components: &DirectWriteComponents,
        text: &str,
        font_size: Pixels,
        font_runs: &[FontRun],
        tab_interval: Option<Pixels>,
    ) -> Result<LineLayout> {
        self.layout_line_captured(components, text, font_size, font_runs, tab_interval, None)
    }

    /// Lays a line out, and hands `raw` what DirectWrite shaped: each glyph's advance and
    /// offsets as it gave them (Astryx patch R69).
    fn layout_line_captured(
        &mut self,
        components: &DirectWriteComponents,
        text: &str,
        font_size: Pixels,
        font_runs: &[FontRun],
        tab_interval: Option<Pixels>,
        raw: Option<&mut Vec<RawGlyph>>,
    ) -> Result<LineLayout> {
        if font_runs.is_empty() {
            return Ok(LineLayout {
                font_size,
                ..Default::default()
            });
        }
        unsafe {
            self.layout_line_scratch.clear();
            self.layout_line_scratch.extend(text.encode_utf16());
            let text_wide = &*self.layout_line_scratch;

            let mut utf8_offset = 0usize;
            let mut utf16_offset = 0u32;
            let text_layout = {
                let first_run = &font_runs[0];
                let font_info = &self.fonts[first_run.font_id.0];
                let collection = &font_info.font_collection;
                let format: IDWriteTextFormat1 = components
                    .factory
                    .CreateTextFormat(
                        &font_info.font_family_h,
                        collection,
                        font_info.font_face.GetWeight(),
                        font_info.font_face.GetStyle(),
                        DWRITE_FONT_STRETCH_NORMAL,
                        font_size.as_f32(),
                        &components.locale,
                    )?
                    .cast()?;
                if let Some(ref fallbacks) = font_info.fallbacks {
                    format.SetFontFallback(fallbacks)?;
                }
                if let Some(tab_interval) = tab_interval {
                    format.SetIncrementalTabStop(tab_interval.as_f32())?;
                }

                let layout = components.factory.CreateTextLayout(
                    text_wide,
                    &format,
                    f32::INFINITY,
                    f32::INFINITY,
                )?;
                let current_text = &text[utf8_offset..(utf8_offset + first_run.len)];
                utf8_offset += first_run.len;
                let current_text_utf16_length = current_text.encode_utf16().count() as u32;
                let text_range = DWRITE_TEXT_RANGE {
                    startPosition: utf16_offset,
                    length: current_text_utf16_length,
                };
                layout.SetTypography(&font_info.features, text_range)?;
                utf16_offset += current_text_utf16_length;

                layout
            };

            let (ascent, descent) = {
                let mut first_metrics = [DWRITE_LINE_METRICS::default(); 4];
                let mut line_count = 0u32;
                text_layout.GetLineMetrics(Some(&mut first_metrics), &mut line_count)?;
                (
                    px(first_metrics[0].baseline),
                    px(first_metrics[0].height - first_metrics[0].baseline),
                )
            };
            let mut break_ligatures = true;
            for run in &font_runs[1..] {
                let font_info = &self.fonts[run.font_id.0];
                let current_text = &text[utf8_offset..(utf8_offset + run.len)];
                utf8_offset += run.len;
                let current_text_utf16_length = current_text.encode_utf16().count() as u32;

                let collection = &font_info.font_collection;
                let text_range = DWRITE_TEXT_RANGE {
                    startPosition: utf16_offset,
                    length: current_text_utf16_length,
                };
                utf16_offset += current_text_utf16_length;
                text_layout.SetFontCollection(collection, text_range)?;
                text_layout.SetFontFamilyName(&font_info.font_family_h, text_range)?;
                let font_size = if break_ligatures {
                    font_size.as_f32().next_up()
                } else {
                    font_size.as_f32()
                };
                text_layout.SetFontSize(font_size, text_range)?;
                text_layout.SetFontStyle(font_info.font_face.GetStyle(), text_range)?;
                text_layout.SetFontWeight(font_info.font_face.GetWeight(), text_range)?;
                text_layout.SetTypography(&font_info.features, text_range)?;

                break_ligatures = !break_ligatures;
            }

            self.index_converter.reset(text);
            self.run_order_scratch.clear();
            let mut renderer_context = RendererContext {
                text_system: self,
                components,
                runs: Vec::new(),
                runs_in_visual_order: true,
                layout: &text_layout,
                width: 0.0,
                raw,
            };
            text_layout.Draw(
                Some((&raw mut renderer_context).cast::<c_void>().cast_const()),
                &components.text_renderer.0,
                0.0,
                0.0,
            )?;
            let width = px(renderer_context.width);
            let runs = renderer_context.finish_runs();

            Ok(LineLayout {
                font_size,
                width,
                ascent,
                descent,
                runs,
                len: text.len(),
            })
        }
    }

    fn font_metrics(&self, font_id: FontId) -> FontMetrics {
        unsafe {
            let font_info = &self.fonts[font_id.0];
            let mut metrics = std::mem::zeroed();
            font_info.font_face.GetMetrics(&mut metrics);

            FontMetrics {
                units_per_em: metrics.Base.designUnitsPerEm as _,
                ascent: metrics.Base.ascent as _,
                descent: -(metrics.Base.descent as f32),
                line_gap: metrics.Base.lineGap as _,
                underline_position: metrics.Base.underlinePosition as _,
                underline_thickness: metrics.Base.underlineThickness as _,
                cap_height: metrics.Base.capHeight as _,
                x_height: metrics.Base.xHeight as _,
                bounding_box: Bounds {
                    origin: Point {
                        x: metrics.glyphBoxLeft as _,
                        y: metrics.glyphBoxBottom as _,
                    },
                    size: Size {
                        width: (metrics.glyphBoxRight - metrics.glyphBoxLeft) as _,
                        height: (metrics.glyphBoxTop - metrics.glyphBoxBottom) as _,
                    },
                },
            }
        }
    }

    fn with_glyph_run<R>(
        &self,
        params: &RenderGlyphParams,
        f: impl FnOnce(&DWRITE_GLYPH_RUN, Vector2) -> R,
    ) -> R {
        let font = &self.fonts[params.font_id.0];
        let glyph_id = [params.glyph_id.0 as u16];
        let advance = [0.0];
        let offset = [DWRITE_GLYPH_OFFSET::default()];
        let glyph_run = DWRITE_GLYPH_RUN {
            fontFace: ManuallyDrop::new(Some(unsafe { std::ptr::read(&***font.font_face) })),
            fontEmSize: params.font_size.as_f32() * params.scale_factor,
            glyphCount: 1,
            glyphIndices: glyph_id.as_ptr(),
            glyphAdvances: advance.as_ptr(),
            glyphOffsets: offset.as_ptr(),
            isSideways: BOOL(0),
            bidiLevel: 0,
        };
        let baseline_origin = Vector2::new(
            params.subpixel_variant.x as f32 / SUBPIXEL_VARIANTS_X as f32,
            params.subpixel_variant.y as f32 / gpui::SUBPIXEL_VARIANTS_Y as f32,
        );
        f(&glyph_run, baseline_origin)
    }

    fn rendering_mode(
        &self,
        params: &RenderGlyphParams,
    ) -> Result<(DWRITE_RENDERING_MODE1, DWRITE_GRID_FIT_MODE)> {
        let font = &self.fonts[params.font_id.0];
        let mut rendering_mode = DWRITE_RENDERING_MODE1::default();
        let mut grid_fit_mode = DWRITE_GRID_FIT_MODE::default();
        unsafe {
            font.font_face.GetRecommendedRenderingMode(
                params.font_size.as_f32() * params.scale_factor,
                96.0,
                96.0,
                None,
                false,
                DWRITE_OUTLINE_THRESHOLD_ANTIALIASED,
                DWRITE_MEASURING_MODE_NATURAL,
                None,
                &mut rendering_mode,
                &mut grid_fit_mode,
            )?;
        }
        // We rasterize into bitmaps, which outline rendering can't produce.
        let rendering_mode = match rendering_mode {
            DWRITE_RENDERING_MODE1_OUTLINE => DWRITE_RENDERING_MODE1_NATURAL_SYMMETRIC,
            mode => mode,
        };
        Ok((rendering_mode, grid_fit_mode))
    }

    fn glyph_analysis(
        &self,
        components: &DirectWriteComponents,
        params: &RenderGlyphParams,
    ) -> Result<IDWriteGlyphRunAnalysis> {
        let (rendering_mode, grid_fit_mode) = self.rendering_mode(params)?;
        let antialias_mode = if params.subpixel_rendering {
            DWRITE_TEXT_ANTIALIAS_MODE_CLEARTYPE
        } else {
            DWRITE_TEXT_ANTIALIAS_MODE_GRAYSCALE
        };
        self.with_glyph_run(params, |glyph_run, origin| unsafe {
            Ok(components.factory.CreateGlyphRunAnalysis(
                glyph_run,
                None,
                rendering_mode,
                DWRITE_MEASURING_MODE_NATURAL,
                grid_fit_mode,
                antialias_mode,
                origin.X,
                origin.Y,
            )?)
        })
    }

    fn color_layers(
        &self,
        components: &DirectWriteComponents,
        params: &RenderGlyphParams,
    ) -> Result<Vec<ColorLayer>> {
        let (rendering_mode, grid_fit_mode) = self.rendering_mode(params)?;
        self.with_glyph_run(params, |glyph_run, origin| {
            // todo: support formats other than COLR
            let color_runs = match unsafe {
                components.factory.TranslateColorGlyphRun(
                    origin,
                    glyph_run,
                    None,
                    DWRITE_GLYPH_IMAGE_FORMATS_COLR,
                    DWRITE_MEASURING_MODE_NATURAL,
                    None,
                    0,
                )
            } {
                Ok(color_runs) => color_runs,
                Err(error) if error.code() == DWRITE_E_NOCOLOR => return Ok(Vec::new()),
                Err(error) => return Err(error.into()),
            };
            let mut layers = Vec::new();
            while unsafe { color_runs.MoveNext() }?.as_bool() {
                let color_run = unsafe { &*color_runs.GetCurrentRun()? };
                let image_format =
                    color_run.glyphImageFormat & !DWRITE_GLYPH_IMAGE_FORMATS_TRUETYPE;
                if image_format != DWRITE_GLYPH_IMAGE_FORMATS_COLR {
                    continue;
                }
                let analysis = unsafe {
                    components.factory.CreateGlyphRunAnalysis(
                        &color_run.Base.glyphRun,
                        None,
                        rendering_mode,
                        DWRITE_MEASURING_MODE_NATURAL,
                        grid_fit_mode,
                        DWRITE_TEXT_ANTIALIAS_MODE_GRAYSCALE,
                        color_run.Base.baselineOriginX,
                        color_run.Base.baselineOriginY,
                    )?
                };
                let color = color_run.Base.runColor;
                layers.push(ColorLayer {
                    color: Rgba {
                        r: color.r,
                        g: color.g,
                        b: color.b,
                        a: color.a,
                    },
                    analysis,
                });
            }
            Ok(layers)
        })
    }

    fn raster_bounds(
        &self,
        components: &DirectWriteComponents,
        params: &RenderGlyphParams,
    ) -> Result<Bounds<DevicePixels>> {
        let color_layers = if params.is_emoji {
            self.color_layers(components, params)
                .context("Failed to measure color glyph layers")
                .log_err()
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let analyses: SmallVec<[IDWriteGlyphRunAnalysis; 1]> = if color_layers.is_empty() {
            smallvec::smallvec![self.glyph_analysis(components, params)?]
        } else {
            color_layers
                .into_iter()
                .map(|layer| layer.analysis)
                .collect()
        };
        let texture_type = if params.subpixel_rendering {
            DWRITE_TEXTURE_CLEARTYPE_3x1
        } else {
            DWRITE_TEXTURE_ALIASED_1x1
        };

        let mut union: Option<Bounds<DevicePixels>> = None;
        for analysis in analyses {
            let rect = unsafe { analysis.GetAlphaTextureBounds(texture_type)? };
            let bounds = Bounds::from_corners(
                point(rect.left.into(), rect.top.into()),
                point(rect.right.into(), rect.bottom.into()),
            );
            if !bounds.is_empty() {
                union = Some(union.map_or(bounds, |union| union.union(&bounds)));
            }
        }
        Ok(union.unwrap_or_default())
    }

    fn glyph_for_char(&self, font_id: FontId, ch: char) -> Option<GlyphId> {
        let font_info = &self.fonts[font_id.0];
        let codepoints = ch as u32;
        let mut glyph_indices = 0u16;
        unsafe {
            font_info
                .font_face
                .GetGlyphIndices(&raw const codepoints, 1, &raw mut glyph_indices)
                .log_err()
        }
        .map(|_| GlyphId(glyph_indices as u32))
    }

    fn rasterize_glyph(
        &self,
        components: &DirectWriteComponents,
        params: &RenderGlyphParams,
        glyph_bounds: Bounds<DevicePixels>,
    ) -> Result<(Size<DevicePixels>, Vec<u8>)> {
        if glyph_bounds.size.width.0 == 0 || glyph_bounds.size.height.0 == 0 {
            anyhow::bail!("glyph bounds are empty");
        }

        let bitmap_data = if params.is_emoji {
            if let Ok(color) = self.rasterize_color(components, params, glyph_bounds) {
                color
            } else {
                let monochrome = self.rasterize_monochrome(components, params, glyph_bounds)?;
                monochrome
                    .into_iter()
                    .flat_map(|pixel| [0, 0, 0, pixel])
                    .collect::<Vec<_>>()
            }
        } else {
            self.rasterize_monochrome(components, params, glyph_bounds)?
        };

        Ok((glyph_bounds.size, bitmap_data))
    }

    fn rasterize_monochrome(
        &self,
        components: &DirectWriteComponents,
        params: &RenderGlyphParams,
        glyph_bounds: Bounds<DevicePixels>,
    ) -> Result<Vec<u8>> {
        let glyph_analysis = self.glyph_analysis(components, params)?;
        if !params.subpixel_rendering {
            let mut bitmap_data =
                vec![0u8; glyph_bounds.size.width.0 as usize * glyph_bounds.size.height.0 as usize];
            unsafe {
                glyph_analysis.CreateAlphaTexture(
                    DWRITE_TEXTURE_ALIASED_1x1,
                    &RECT {
                        left: glyph_bounds.origin.x.0,
                        top: glyph_bounds.origin.y.0,
                        right: glyph_bounds.size.width.0 + glyph_bounds.origin.x.0,
                        bottom: glyph_bounds.size.height.0 + glyph_bounds.origin.y.0,
                    },
                    &mut bitmap_data,
                )?;
            }

            return Ok(bitmap_data);
        }

        let width = glyph_bounds.size.width.0 as usize;
        let height = glyph_bounds.size.height.0 as usize;
        let pixel_count = width * height;

        let mut bitmap_data = vec![0u8; pixel_count * 4];

        unsafe {
            glyph_analysis.CreateAlphaTexture(
                DWRITE_TEXTURE_CLEARTYPE_3x1,
                &RECT {
                    left: glyph_bounds.origin.x.0,
                    top: glyph_bounds.origin.y.0,
                    right: glyph_bounds.size.width.0 + glyph_bounds.origin.x.0,
                    bottom: glyph_bounds.size.height.0 + glyph_bounds.origin.y.0,
                },
                &mut bitmap_data[..pixel_count * 3],
            )?;
        }

        // The output buffer expects RGBA data, so pad the alpha channel with zeros.
        for pixel_ix in (0..pixel_count).rev() {
            let src = pixel_ix * 3;
            let dst = pixel_ix * 4;
            (
                bitmap_data[dst],
                bitmap_data[dst + 1],
                bitmap_data[dst + 2],
                bitmap_data[dst + 3],
            ) = (
                bitmap_data[src],
                bitmap_data[src + 1],
                bitmap_data[src + 2],
                0,
            );
        }

        Ok(bitmap_data)
    }

    fn rasterize_color(
        &self,
        components: &DirectWriteComponents,
        params: &RenderGlyphParams,
        glyph_bounds: Bounds<DevicePixels>,
    ) -> Result<Vec<u8>> {
        let layers = self.color_layers(components, params)?;
        anyhow::ensure!(!layers.is_empty(), "the glyph has no color layers");
        let mut bitmap = ColorGlyphBitmap::new(glyph_bounds.size);
        let font_info = DirectXRenderer::get_font_info();
        let mut coverage = Vec::new();
        for layer in layers {
            let layer_bounds = unsafe {
                layer
                    .analysis
                    .GetAlphaTextureBounds(DWRITE_TEXTURE_ALIASED_1x1)?
            };
            let layer_size = size(
                layer_bounds.right - layer_bounds.left,
                layer_bounds.bottom - layer_bounds.top,
            );
            if layer_size.width <= 0 || layer_size.height <= 0 {
                continue;
            }
            coverage.clear();
            coverage.resize((layer_size.width * layer_size.height) as usize, 0);
            unsafe {
                layer.analysis.CreateAlphaTexture(
                    DWRITE_TEXTURE_ALIASED_1x1,
                    &layer_bounds,
                    &mut coverage,
                )?
            };
            bitmap.composite(
                layer.color,
                bounds(
                    point(
                        layer_bounds.left - glyph_bounds.origin.x.0,
                        layer_bounds.top - glyph_bounds.origin.y.0,
                    ),
                    layer_size,
                ),
                &coverage,
                font_info,
            );
        }
        Ok(bitmap.into_straight_bgra())
    }

    fn get_typographic_bounds(&self, font_id: FontId, glyph_id: GlyphId) -> Result<Bounds<f32>> {
        unsafe {
            let font = &self.fonts[font_id.0].font_face;
            let glyph_indices = [glyph_id.0 as u16];
            let mut metrics = [DWRITE_GLYPH_METRICS::default()];
            font.GetDesignGlyphMetrics(glyph_indices.as_ptr(), 1, metrics.as_mut_ptr(), false)?;

            let metrics = &metrics[0];
            let advance_width = metrics.advanceWidth as i32;
            let advance_height = metrics.advanceHeight as i32;
            let left_side_bearing = metrics.leftSideBearing;
            let right_side_bearing = metrics.rightSideBearing;
            let top_side_bearing = metrics.topSideBearing;
            let bottom_side_bearing = metrics.bottomSideBearing;
            let vertical_origin_y = metrics.verticalOriginY;

            let y_offset = vertical_origin_y + bottom_side_bearing - advance_height;
            let width = advance_width - (left_side_bearing + right_side_bearing);
            let height = advance_height - (top_side_bearing + bottom_side_bearing);

            Ok(Bounds {
                origin: Point {
                    x: left_side_bearing as f32,
                    y: y_offset as f32,
                },
                size: Size {
                    width: width as f32,
                    height: height as f32,
                },
            })
        }
    }

    fn get_advance(&self, font_id: FontId, glyph_id: GlyphId) -> Result<Size<f32>> {
        unsafe {
            let font = &self.fonts[font_id.0].font_face;
            let glyph_indices = [glyph_id.0 as u16];
            let mut metrics = [DWRITE_GLYPH_METRICS::default()];
            font.GetDesignGlyphMetrics(glyph_indices.as_ptr(), 1, metrics.as_mut_ptr(), false)?;

            let metrics = &metrics[0];

            Ok(Size {
                width: metrics.advanceWidth as f32,
                height: 0.0,
            })
        }
    }

    fn all_font_names(&self, components: &DirectWriteComponents) -> Vec<String> {
        let mut result =
            get_font_names_from_collection(&self.system_font_collection, &components.locale);
        result.extend(get_font_names_from_collection(
            &self.custom_font_collection,
            &components.locale,
        ));
        result
    }
}

struct ColorLayer {
    color: Rgba,
    analysis: IDWriteGlyphRunAnalysis,
}

struct ColorGlyphBitmap {
    width: usize,
    height: usize,
    blue: Vec<f32>,
    green: Vec<f32>,
    red: Vec<f32>,
    alpha: Vec<f32>,
}

impl ColorGlyphBitmap {
    fn new(size: Size<DevicePixels>) -> Self {
        let width = size.width.0.max(0) as usize;
        let height = size.height.0.max(0) as usize;
        let len = width * height;
        Self {
            width,
            height,
            blue: vec![0.0; len],
            green: vec![0.0; len],
            red: vec![0.0; len],
            alpha: vec![0.0; len],
        }
    }

    fn composite(
        &mut self,
        color: Rgba,
        bounds: Bounds<i32>,
        coverage: &[u8],
        font_info: &crate::FontInfo,
    ) {
        let Rgba {
            r: red,
            g: green,
            b: blue,
            a: color_alpha,
        } = color;
        let brightness = color_brightness([red, green, blue]);
        let contrast = light_on_dark_contrast(font_info.grayscale_enhanced_contrast, brightness);

        let width = self.width as i32;
        let height = self.height as i32;
        let left = bounds.origin.x.clamp(0, width);
        let right = (bounds.origin.x + bounds.size.width).clamp(left, width);
        let top = bounds.origin.y.clamp(0, height);
        let bottom = (bounds.origin.y + bounds.size.height).clamp(top, height);
        let len = (right - left) as usize;
        let skipped_columns = (left - bounds.origin.x) as usize;
        for y in top..bottom {
            let coverage_start =
                (y - bounds.origin.y) as usize * bounds.size.width as usize + skipped_columns;
            let pixel_start = y as usize * self.width + left as usize;
            let pixels = pixel_start..pixel_start + len;
            // Equal-length slices let the compiler drop the bounds checks in the loop below.
            let (
                Some(coverage_row),
                Some(blue_row),
                Some(green_row),
                Some(red_row),
                Some(alpha_row),
            ) = (
                coverage.get(coverage_start..coverage_start + len),
                self.blue.get_mut(pixels.clone()),
                self.green.get_mut(pixels.clone()),
                self.red.get_mut(pixels.clone()),
                self.alpha.get_mut(pixels),
            )
            else {
                log::error!("color glyph layer coverage is smaller than its bounds");
                return;
            };
            for index in 0..len {
                let corrected = apply_alpha_correction(
                    enhance_contrast(coverage_row[index] as f32 / 255.0, contrast),
                    brightness,
                    font_info.gamma_ratios,
                );
                let alpha = (corrected * color_alpha).clamp(0.0, 1.0);
                let remaining = 1.0 - alpha;
                blue_row[index] = blue * alpha + blue_row[index] * remaining;
                green_row[index] = green * alpha + green_row[index] * remaining;
                red_row[index] = red * alpha + red_row[index] * remaining;
                alpha_row[index] = alpha + alpha_row[index] * remaining;
            }
        }
    }

    fn into_straight_bgra(self) -> Vec<u8> {
        let len = self.alpha.len();
        let mut bytes = vec![0u8; len * 4];
        let (blue, green, red, alpha) = (
            &self.blue[..len],
            &self.green[..len],
            &self.red[..len],
            &self.alpha[..len],
        );
        for (index, pixel) in bytes.chunks_exact_mut(4).enumerate() {
            let pixel_alpha = alpha[index].clamp(0.0, 1.0);
            let unpremultiply = if pixel_alpha > 0.0 {
                1.0 / pixel_alpha
            } else {
                0.0
            };
            pixel[0] = to_unorm8(blue[index] * unpremultiply);
            pixel[1] = to_unorm8(green[index] * unpremultiply);
            pixel[2] = to_unorm8(red[index] * unpremultiply);
            pixel[3] = to_unorm8(pixel_alpha);
        }
        bytes
    }
}

fn to_unorm8(value: f32) -> u8 {
    // Not `round()`, since SSE2 has no rounding instruction.
    (value.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
}

// These mirror the functions of the same names in `alpha_correction.hlsl`.

fn color_brightness([red, green, blue]: [f32; 3]) -> f32 {
    red * 0.30 + green * 0.59 + blue * 0.11
}

fn light_on_dark_contrast(enhanced_contrast: f32, brightness: f32) -> f32 {
    enhanced_contrast * (4.0 * (0.75 - brightness)).clamp(0.0, 1.0)
}

fn enhance_contrast(alpha: f32, contrast: f32) -> f32 {
    alpha * (contrast + 1.0) / (alpha * contrast + 1.0)
}

fn apply_alpha_correction(alpha: f32, brightness: f32, gamma_ratios: [f32; 4]) -> f32 {
    let brightness_adjustment = gamma_ratios[0] * brightness + gamma_ratios[1];
    let correction =
        brightness_adjustment * alpha + (gamma_ratios[2] * brightness + gamma_ratios[3]);
    alpha + alpha * (1.0 - alpha) * correction
}

struct TextRendererWrapper(IDWriteTextRenderer);

impl TextRendererWrapper {
    fn new(locale_str: HSTRING) -> Self {
        let inner = TextRenderer::new(locale_str);
        TextRendererWrapper(inner.into())
    }
}

#[implement(IDWriteTextRenderer)]
struct TextRenderer {
    locale: HSTRING,
}

impl TextRenderer {
    fn new(locale: HSTRING) -> Self {
        TextRenderer { locale }
    }
}

struct RendererContext<'t, 'a, 'b> {
    text_system: &'t mut DirectWriteState,
    components: &'a DirectWriteComponents,
    runs: Vec<ShapedRun>,
    runs_in_visual_order: bool,
    layout: &'b IDWriteTextLayout,
    width: f32,
    /// Where a caller wants the glyphs as DirectWrite shaped them (Astryx patch R69).
    raw: Option<&'b mut Vec<RawGlyph>>,
}

impl RendererContext<'_, '_, '_> {
    fn push_run(&mut self, left: f32, run: ShapedRun) {
        let order = &mut self.text_system.run_order_scratch;
        if order
            .last()
            .is_some_and(|(previous_left, _)| previous_left.total_cmp(&left).is_gt())
        {
            self.runs_in_visual_order = false;
        }
        order.push((left, self.runs.len()));
        self.runs.push(run);
    }

    fn finish_runs(mut self) -> Vec<ShapedRun> {
        if self.runs_in_visual_order {
            return self.runs;
        }

        // A style boundary can split an RTL span into callbacks delivered rightmost first.
        let order = &mut self.text_system.run_order_scratch;
        order.sort_unstable_by(|(left_a, source_a), (left_b, source_b)| {
            left_a
                .total_cmp(left_b)
                .then_with(|| source_a.cmp(source_b))
        });
        // Each entry names the source for that destination. Follow each cycle in place,
        // marking destinations as fixed so later iterations skip them.
        for start in 0..order.len() {
            let mut destination = start;
            loop {
                let source = std::mem::replace(&mut order[destination].1, destination);
                if source == start {
                    break;
                }
                self.runs.swap(destination, source);
                destination = source;
            }
        }
        self.runs
    }
}

#[allow(non_snake_case)]
impl IDWritePixelSnapping_Impl for TextRenderer_Impl {
    fn IsPixelSnappingDisabled(
        &self,
        _clientdrawingcontext: *const ::core::ffi::c_void,
    ) -> windows::core::Result<BOOL> {
        Ok(BOOL(0))
    }

    fn GetCurrentTransform(
        &self,
        _clientdrawingcontext: *const ::core::ffi::c_void,
        transform: *mut DWRITE_MATRIX,
    ) -> windows::core::Result<()> {
        unsafe {
            *transform = DWRITE_MATRIX {
                m11: 1.0,
                m12: 0.0,
                m21: 0.0,
                m22: 1.0,
                dx: 0.0,
                dy: 0.0,
            };
        }
        Ok(())
    }

    fn GetPixelsPerDip(
        &self,
        _clientdrawingcontext: *const ::core::ffi::c_void,
    ) -> windows::core::Result<f32> {
        Ok(1.0)
    }
}

#[allow(non_snake_case)]
impl IDWriteTextRenderer_Impl for TextRenderer_Impl {
    fn DrawGlyphRun(
        &self,
        clientdrawingcontext: *const ::core::ffi::c_void,
        baselineoriginx: f32,
        _baselineoriginy: f32,
        _measuringmode: DWRITE_MEASURING_MODE,
        glyphrun: *const DWRITE_GLYPH_RUN,
        glyphrundescription: *const DWRITE_GLYPH_RUN_DESCRIPTION,
        _clientdrawingeffect: windows::core::Ref<windows::core::IUnknown>,
    ) -> windows::core::Result<()> {
        let glyphrun = unsafe { &*glyphrun };
        let glyph_count = glyphrun.glyphCount as usize;
        let desc = unsafe { &*glyphrundescription };
        let text = match glyph_count {
            0 => Some(unsafe {
                slice_from_nullable(
                    desc.string.as_ptr(),
                    desc.stringLength as usize,
                    "DirectWrite returned a null run string",
                )?
            }),
            _ => None,
        };
        let context = unsafe { &mut *(clientdrawingcontext.cast::<RendererContext>().cast_mut()) };
        let Some(font_face) = glyphrun.fontFace.as_ref() else {
            return Ok(());
        };
        // This `cast()` action here should never fail since we are running on Win10+, and
        // `IDWriteFontFace3` requires Win10
        let Ok(font_face) = &font_face.cast::<IDWriteFontFace3>() else {
            return Err(Error::new(
                DWRITE_E_UNSUPPORTEDOPERATION,
                "Failed to cast font face",
            ));
        };

        let font_face_key = font_face.cast::<IUnknown>().unwrap().as_raw().addr();
        let font_id = context
            .text_system
            .font_info_cache
            .get(&font_face_key)
            .copied()
            // in some circumstances, we might be getting served a FontFace that we did not create ourselves
            // so create a new font from it and cache it accordingly. The usual culprit here seems to be Segoe UI Symbol
            .map_or_else(
                || {
                    let font = font_face_to_font(font_face, &self.locale)
                        .ok_or_else(|| Error::new(DWRITE_E_NOFONT, "Failed to create font"))?;
                    let font_id = match context.text_system.font_to_font_id.get(&font) {
                        Some(&font_id) => font_id,
                        None => context
                            .text_system
                            .select_and_cache_font(context.components, &font)
                            .ok_or_else(|| Error::new(DWRITE_E_NOFONT, "Failed to create font"))?,
                    };
                    context
                        .text_system
                        .font_info_cache
                        .insert(font_face_key, font_id);
                    windows::core::Result::Ok(font_id)
                },
                Ok,
            )?;

        if let Some(text) = text {
            // Tabs have layout advances but no glyph advances. Keep invisible
            // glyphs so LineLayout can map their byte indices to caret positions.
            let mut glyphs = ShapedGlyphs::default();
            let mut run_left = f32::INFINITY;
            for (offset, &character) in text.iter().enumerate() {
                if character != u16::from(b'\t') {
                    continue;
                }
                let position = desc.textPosition + offset as u32;
                let mut x = 0.0;
                let mut y = 0.0;
                let mut metrics = DWRITE_HIT_TEST_METRICS::default();
                let mut space = 0;
                unsafe {
                    context.layout.HitTestTextPosition(
                        position,
                        false,
                        &mut x,
                        &mut y,
                        &mut metrics,
                    )?;
                    font_face.GetGlyphIndices(&u32::from(b' '), 1, &mut space)?;
                }
                glyphs.push(ShapedGlyph {
                    id: GlyphId(u32::from(space)),
                    position: point(px(metrics.left), px(0.0)),
                    index: context
                        .text_system
                        .index_converter
                        .utf8_ix_for_utf16_ix(position as usize),
                    is_emoji: false,
                });
                context.width = context.width.max(metrics.left + metrics.width);
                run_left = run_left.min(metrics.left);
                // A tab is never a composed character (Astryx patch R69).
                if let Some(raw) = context.raw.as_deref_mut() {
                    raw.push(RawGlyph {
                        face_key: font_face_key,
                        font_id,
                        id: space,
                        advance: metrics.width,
                        advance_offset: 0.,
                        ascender_offset: 0.,
                        one_to_one: false,
                        is_emoji: false,
                    });
                }
            }
            if !glyphs.is_empty() {
                context.push_run(run_left, ShapedRun { font_id, glyphs });
            }
        } else {
            let color_font = unsafe { font_face.IsColorFont().as_bool() };

            let glyph_ids = unsafe {
                slice_from_nullable(
                    glyphrun.glyphIndices,
                    glyph_count,
                    "DirectWrite returned a null glyph indices array",
                )?
            };
            let glyph_advances = unsafe {
                slice_from_nullable(
                    glyphrun.glyphAdvances,
                    glyph_count,
                    "DirectWrite returned a null glyph advances array",
                )?
            };
            let glyph_offsets = unsafe {
                slice_from_nullable(
                    glyphrun.glyphOffsets,
                    glyph_count,
                    "DirectWrite returned a null glyph offsets array",
                )?
            };
            let cluster_map = unsafe {
                slice_from_nullable(
                    desc.clusterMap,
                    desc.stringLength as usize,
                    "DirectWrite returned a null cluster map",
                )?
            };

            let glyph_utf16_starts = glyph_utf16_start_indices(
                cluster_map,
                glyph_count,
                &mut context.text_system.glyph_utf16_starts_scratch,
            );
            // Astryx patch R69: which glyphs are one character each, for the composed numbers'
            // table (only while it is being built or checked).
            let one_to_one = context
                .raw
                .is_some()
                .then(|| one_to_one_glyphs(cluster_map, glyph_count));
            // At odd bidi levels the glyphs extend leftwards from the baseline origin.
            let is_rtl = glyphrun.bidiLevel % 2 == 1;
            let mut advance = 0.0;
            let glyphs = glyph_ids.iter().enumerate().map(|(glyph_idx, glyph_id)| {
                let id = GlyphId(*glyph_id as u32);
                let is_emoji =
                    color_font && is_color_glyph(font_face, id, &context.components.factory);
                let glyph_advance = glyph_advances[glyph_idx];
                let offset = glyph_offsets[glyph_idx];
                let x = if is_rtl {
                    baselineoriginx - advance - glyph_advance - offset.advanceOffset
                } else {
                    baselineoriginx + advance + offset.advanceOffset
                };
                let utf16_idx = desc.textPosition as usize + glyph_utf16_starts[glyph_idx];
                advance += glyph_advance;
                if let Some(raw) = context.raw.as_deref_mut() {
                    raw.push(RawGlyph {
                        face_key: font_face_key,
                        font_id,
                        id: *glyph_id,
                        advance: glyph_advance,
                        advance_offset: offset.advanceOffset,
                        ascender_offset: offset.ascenderOffset,
                        one_to_one: one_to_one.as_ref().is_some_and(|flags| flags[glyph_idx]),
                        is_emoji,
                    });
                }
                ShapedGlyph {
                    id,
                    position: point(px(x), px(-offset.ascenderOffset)),
                    index: context
                        .text_system
                        .index_converter
                        .utf8_ix_for_utf16_ix(utf16_idx),
                    is_emoji,
                }
            });
            let glyphs = if is_rtl {
                let mut glyphs: Vec<_> = glyphs.collect();
                glyphs.sort_by(|a, b| {
                    a.position
                        .x
                        .partial_cmp(&b.position.x)
                        .unwrap_or(std::cmp::Ordering::Equal)
                });
                ShapedGlyphs::from_vec(glyphs)
            } else {
                glyphs.collect()
            };
            let (left, right) = if is_rtl {
                (baselineoriginx - advance, baselineoriginx)
            } else {
                (baselineoriginx, baselineoriginx + advance)
            };
            context.width = context.width.max(right);
            context.push_run(left, ShapedRun { font_id, glyphs });
        }
        Ok(())
    }

    fn DrawUnderline(
        &self,
        _clientdrawingcontext: *const ::core::ffi::c_void,
        _baselineoriginx: f32,
        _baselineoriginy: f32,
        _underline: *const DWRITE_UNDERLINE,
        _clientdrawingeffect: windows::core::Ref<windows::core::IUnknown>,
    ) -> windows::core::Result<()> {
        Err(windows::core::Error::new(
            E_NOTIMPL,
            "DrawUnderline unimplemented",
        ))
    }

    fn DrawStrikethrough(
        &self,
        _clientdrawingcontext: *const ::core::ffi::c_void,
        _baselineoriginx: f32,
        _baselineoriginy: f32,
        _strikethrough: *const DWRITE_STRIKETHROUGH,
        _clientdrawingeffect: windows::core::Ref<windows::core::IUnknown>,
    ) -> windows::core::Result<()> {
        Err(windows::core::Error::new(
            E_NOTIMPL,
            "DrawStrikethrough unimplemented",
        ))
    }

    fn DrawInlineObject(
        &self,
        _clientdrawingcontext: *const ::core::ffi::c_void,
        _originx: f32,
        _originy: f32,
        _inlineobject: windows::core::Ref<IDWriteInlineObject>,
        _issideways: BOOL,
        _isrighttoleft: BOOL,
        _clientdrawingeffect: windows::core::Ref<windows::core::IUnknown>,
    ) -> windows::core::Result<()> {
        Err(windows::core::Error::new(
            E_NOTIMPL,
            "DrawInlineObject unimplemented",
        ))
    }
}

/// Interprets an optional DirectWrite array pointer as a slice, treating a
/// null pointer with a zero length as an empty slice. A null pointer with a
/// nonzero length fails with `null_error_message`.
///
/// # Safety
///
/// When `ptr` is non-null, the caller must guarantee that it points to a valid
/// array of at least `len` elements that outlives the returned slice.
unsafe fn slice_from_nullable<'a, T>(
    ptr: *const T,
    len: usize,
    null_error_message: &str,
) -> windows::core::Result<&'a [T]> {
    if ptr.is_null() {
        if len != 0 {
            return Err(Error::new(E_INVALIDARG, null_error_message));
        }
        Ok(&[])
    } else {
        Ok(unsafe { std::slice::from_raw_parts(ptr, len) })
    }
}

/// Maps UTF-16 offsets to UTF-8 byte offsets in any order, since right-to-left
/// glyph runs visit their clusters in descending text order.
#[derive(Default)]
struct StringIndexConverter {
    /// Empty for ASCII text, where UTF-16 and UTF-8 offsets are equal.
    utf16_to_utf8: Vec<usize>,
    len: usize,
}

impl StringIndexConverter {
    fn reset(&mut self, text: &str) {
        self.len = text.len();
        self.utf16_to_utf8.clear();
        if text.is_ascii() {
            return;
        }
        self.utf16_to_utf8.push(0);
        for (utf8_ix, c) in text.char_indices() {
            self.utf16_to_utf8
                .extend(std::iter::repeat_n(utf8_ix + c.len_utf8(), c.len_utf16()));
        }
    }

    fn utf8_ix_for_utf16_ix(&self, utf16_ix: usize) -> usize {
        if self.utf16_to_utf8.is_empty() {
            return utf16_ix.min(self.len);
        }
        self.utf16_to_utf8
            .get(utf16_ix)
            .copied()
            .unwrap_or(self.len)
    }
}

/// Astryx patch R69: for each glyph of a run, whether it is one UTF-16 unit drawn as one glyph,
/// from DirectWrite's cluster map (the UTF-16 unit to the first glyph of its cluster). Only
/// such glyphs can be put together into a number from the table.
fn one_to_one_glyphs(cluster_map: &[u16], glyph_count: usize) -> Vec<bool> {
    let mut units = vec![0usize; glyph_count];
    let mut starts: Vec<usize> = Vec::new();
    for &glyph in cluster_map {
        let glyph = glyph as usize;
        if glyph < glyph_count {
            units[glyph] += 1;
            if starts.last() != Some(&glyph) {
                starts.push(glyph);
            }
        }
    }
    starts.sort_unstable();
    starts.dedup();
    let mut flags = vec![false; glyph_count];
    for (i, &start) in starts.iter().enumerate() {
        let next = starts.get(i + 1).copied().unwrap_or(glyph_count);
        flags[start] = units[start] == 1 && next == start + 1;
    }
    flags
}

/// Returns the UTF-16 offset, relative to the run, of the cluster each glyph
/// belongs to. Unlike walking the cluster map forwards, this also handles
/// right-to-left runs, where cluster glyph indices descend.
fn glyph_utf16_start_indices<'a>(
    cluster_map: &[u16],
    glyph_count: usize,
    glyph_utf16_starts: &'a mut Vec<usize>,
) -> &'a [usize] {
    glyph_utf16_starts.clear();
    glyph_utf16_starts.resize(glyph_count, usize::MAX);
    for (utf16_ix, &glyph_ix) in cluster_map.iter().enumerate() {
        if let Some(start) = glyph_utf16_starts.get_mut(glyph_ix as usize) {
            *start = (*start).min(utf16_ix);
        }
    }

    // Glyphs that don't start a cluster belong to the preceding glyph's cluster.
    let mut previous = 0;
    for start in glyph_utf16_starts.iter_mut() {
        if *start == usize::MAX {
            *start = previous;
        } else {
            previous = *start;
        }
    }
    glyph_utf16_starts
}

fn font_style_to_dwrite(style: FontStyle) -> DWRITE_FONT_STYLE {
    match style {
        FontStyle::Normal => DWRITE_FONT_STYLE_NORMAL,
        FontStyle::Italic => DWRITE_FONT_STYLE_ITALIC,
        FontStyle::Oblique => DWRITE_FONT_STYLE_OBLIQUE,
    }
}

fn font_style_from_dwrite(value: DWRITE_FONT_STYLE) -> FontStyle {
    match value.0 {
        0 => FontStyle::Normal,
        1 => FontStyle::Italic,
        2 => FontStyle::Oblique,
        _ => unreachable!(),
    }
}

fn font_weight_to_dwrite(weight: FontWeight) -> DWRITE_FONT_WEIGHT {
    DWRITE_FONT_WEIGHT(weight.0 as i32)
}

fn font_weight_from_dwrite(value: DWRITE_FONT_WEIGHT) -> FontWeight {
    FontWeight(value.0 as f32)
}

fn get_font_names_from_collection(
    collection: &IDWriteFontCollection1,
    locale: &HSTRING,
) -> Vec<String> {
    unsafe {
        let mut result = Vec::new();
        let family_count = collection.GetFontFamilyCount();
        for index in 0..family_count {
            let Some(font_family) = collection.GetFontFamily(index).log_err() else {
                continue;
            };
            let Some(localized_family_name) = font_family.GetFamilyNames().log_err() else {
                continue;
            };
            let Some(family_name) = get_name(localized_family_name, locale).log_err() else {
                continue;
            };
            result.push(family_name);
        }

        result
    }
}

fn font_face_to_font(font_face: &IDWriteFontFace3, locale: &HSTRING) -> Option<Font> {
    let localized_family_name = unsafe { font_face.GetFamilyNames().log_err() }?;
    let family_name = get_name(localized_family_name, locale).log_err()?;
    let weight = unsafe { font_face.GetWeight() };
    let style = unsafe { font_face.GetStyle() };
    Some(Font {
        family: family_name.into(),
        features: FontFeatures::default(),
        weight: font_weight_from_dwrite(weight),
        style: font_style_from_dwrite(style),
        fallbacks: None,
    })
}

// https://learn.microsoft.com/en-us/windows/win32/api/dwrite/ne-dwrite-dwrite_font_feature_tag
fn apply_font_features(
    direct_write_features: &IDWriteTypography,
    features: &FontFeatures,
) -> Result<()> {
    let tag_values = features.tag_value_list();

    // All of these features are enabled by default by DirectWrite.
    // If you want to (and can) peek into the source of DirectWrite
    let mut feature_liga = make_direct_write_feature("liga", 1);
    let mut feature_clig = make_direct_write_feature("clig", 1);
    let mut feature_calt = make_direct_write_feature("calt", 1);

    for (tag, value) in tag_values {
        if tag.as_str() == "liga" && *value == 0 {
            feature_liga.parameter = 0;
            continue;
        }
        if tag.as_str() == "clig" && *value == 0 {
            feature_clig.parameter = 0;
            continue;
        }
        if tag.as_str() == "calt" && *value == 0 {
            feature_calt.parameter = 0;
            continue;
        }

        unsafe {
            direct_write_features.AddFontFeature(make_direct_write_feature(tag, *value))?;
        }
    }
    unsafe {
        direct_write_features.AddFontFeature(feature_liga)?;
        direct_write_features.AddFontFeature(feature_clig)?;
        direct_write_features.AddFontFeature(feature_calt)?;
    }

    Ok(())
}

#[inline]
const fn make_direct_write_feature(feature_name: &str, parameter: u32) -> DWRITE_FONT_FEATURE {
    let tag = make_direct_write_tag(feature_name);
    DWRITE_FONT_FEATURE {
        nameTag: tag,
        parameter,
    }
}

#[inline]
const fn make_open_type_tag(tag_name: &str) -> u32 {
    let bytes = tag_name.as_bytes();
    debug_assert!(bytes.len() == 4);
    u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}

#[inline]
const fn make_direct_write_tag(tag_name: &str) -> DWRITE_FONT_FEATURE_TAG {
    DWRITE_FONT_FEATURE_TAG(make_open_type_tag(tag_name))
}

#[inline]
fn get_name(string: IDWriteLocalizedStrings, locale: &HSTRING) -> Result<String> {
    let mut locale_name_index = 0u32;
    let mut exists = BOOL(0);
    unsafe { string.FindLocaleName(locale, &mut locale_name_index, &mut exists as _)? };
    if !exists.as_bool() {
        unsafe {
            string.FindLocaleName(
                DEFAULT_LOCALE_NAME,
                &mut locale_name_index as _,
                &mut exists as _,
            )?
        };
        anyhow::ensure!(exists.as_bool(), "No localised string for {locale}");
    }

    let name_length = unsafe { string.GetStringLength(locale_name_index) }? as usize;
    let mut name_vec = vec![0u16; name_length + 1];
    unsafe {
        string.GetString(locale_name_index, &mut name_vec)?;
    }

    Ok(String::from_utf16_lossy(&name_vec[..name_length]))
}

fn get_system_subpixel_rendering() -> bool {
    let mut value = c_uint::default();
    let result = unsafe {
        SystemParametersInfoW(
            SPI_GETFONTSMOOTHINGTYPE,
            0,
            Some((&mut value) as *mut c_uint as *mut c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS::default(),
        )
    };
    if result.log_err().is_some() {
        value == FE_FONTSMOOTHINGCLEARTYPE
    } else {
        true
    }
}

fn get_system_ui_font_name() -> SharedString {
    unsafe {
        let mut info: LOGFONTW = std::mem::zeroed();
        let font_family = if SystemParametersInfoW(
            SPI_GETICONTITLELOGFONT,
            std::mem::size_of::<LOGFONTW>() as u32,
            Some(&mut info as *mut _ as _),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
        .log_err()
        .is_none()
        {
            // https://learn.microsoft.com/en-us/windows/win32/uxguide/vis-fonts
            // Segoe UI is the Windows font intended for user interface text strings.
            "Segoe UI".into()
        } else {
            let font_name = String::from_utf16_lossy(&info.lfFaceName);
            font_name.trim_matches(char::from(0)).to_owned().into()
        };
        log::info!("Use {} as UI font.", font_family);
        font_family
    }
}

// One would think that with newer DirectWrite method: IDWriteFontFace4::GetGlyphImageFormats
// but that doesn't seem to work for some glyphs, say ❤
fn is_color_glyph(
    font_face: &IDWriteFontFace3,
    glyph_id: GlyphId,
    factory: &IDWriteFactory5,
) -> bool {
    let glyph_run = DWRITE_GLYPH_RUN {
        fontFace: ManuallyDrop::new(Some(unsafe { std::ptr::read(&****font_face) })),
        fontEmSize: 14.0,
        glyphCount: 1,
        glyphIndices: &(glyph_id.0 as u16),
        glyphAdvances: &0.0,
        glyphOffsets: &DWRITE_GLYPH_OFFSET {
            advanceOffset: 0.0,
            ascenderOffset: 0.0,
        },
        isSideways: BOOL(0),
        bidiLevel: 0,
    };
    unsafe {
        factory.TranslateColorGlyphRun(
            Vector2::default(),
            &glyph_run as _,
            None,
            DWRITE_GLYPH_IMAGE_FORMATS_COLR
                | DWRITE_GLYPH_IMAGE_FORMATS_SVG
                | DWRITE_GLYPH_IMAGE_FORMATS_PNG
                | DWRITE_GLYPH_IMAGE_FORMATS_JPEG
                | DWRITE_GLYPH_IMAGE_FORMATS_PREMULTIPLIED_B8G8R8A8,
            DWRITE_MEASURING_MODE_NATURAL,
            None,
            0,
        )
    }
    .is_ok()
}

/// What a font and size compose (Astryx patch R69).
enum Composed {
    /// How many lines of composable characters it shaped so far. A table is made only once
    /// a font and size has shaped [`COMPOSED_AFTER_LINES`] of them, so a window's first
    /// frames, which show few numbers in many fonts, pay nothing for it.
    Counting(u32),
    Ready(Box<ComposedGlyphs>),
    /// Its glyphs depend on more than the pair they are in (contextual alternates, a
    /// fallback font, a ligature): every line is shaped.
    Unusable,
}

const COMPOSED_AFTER_LINES: u32 = 32;
const COMPOSED_MAX_BYTES: usize = 64;

/// The characters numbers are written with: digits, their separators, signs and percent.
const COMPOSED_CHARACTERS: [char; 16] = [
    '0', '1', '2', '3', '4', '5', '6', '7', '8', '9', '.', ',', '+', '-', '%', '\u{2212}',
];

fn composed_symbol(character: char) -> Option<u8> {
    match character {
        '0'..='9' => Some(character as u8 - b'0'),
        '.' => Some(10),
        ',' => Some(11),
        '+' => Some(12),
        '-' => Some(13),
        '%' => Some(14),
        '\u{2212}' => Some(15),
        _ => None,
    }
}

/// A glyph as DirectWrite shaped it.
#[derive(Clone, Copy, Debug, PartialEq)]
struct RawGlyph {
    /// The face DirectWrite drew it from, and the font id GPUI reports for that face.
    face_key: usize,
    font_id: FontId,
    id: u16,
    advance: f32,
    advance_offset: f32,
    ascender_offset: f32,
    /// One glyph for one UTF-16 unit.
    one_to_one: bool,
    is_emoji: bool,
}

/// A font's glyphs for [`COMPOSED_CHARACTERS`] at one size, and their advances before each
/// other one and at a line's end: everything DirectWrite's shaping of a line of them gives,
/// when the font kerns them in pairs and substitutes none of them in context (Astryx patch
/// R69). A character the font does substitute in context (Inter draws a sign after a digit
/// as a figure-height one) is composed only where nothing comes before it, at a line's
/// start: a leading sign.
///
/// Shaping a line is most of what a changing number costs (about 15 µs a line, in
/// `IDWriteTextLayout`'s analysis); a dashboard changes a hundred of them a second. A line
/// put together from this table is the line DirectWrite would give, glyph for glyph and
/// bit for bit: the table is only used once lines holding every pair of its characters, in
/// two orders and after each leading sign, came out of DirectWrite exactly as the table
/// puts them together.
struct ComposedGlyphs {
    /// The face DirectWrite shapes them from. A line's run reports the font id GPUI keeps
    /// for that face when it is composed, as when it is shaped.
    face_key: usize,
    glyphs: [u16; 16],
    /// The advance of each character at a line's end.
    alone: [f32; 16],
    /// The advance of each character before each other one (kerning included); for a
    /// character composed only at a line's start, its advance there.
    pairs: [[f32; 16]; 16],
    /// Composed anywhere: the font never draws it otherwise.
    free: [bool; 16],
    /// Composed at a line's start.
    leading: [bool; 16],
    /// A leading character's glyph before each free one (Inter draws a sign beside a
    /// figure as a figure-height one).
    lead_glyphs: [[u16; 16]; 16],
    advance_offset: f32,
    ascender_offset: f32,
    ascent: Pixels,
    descent: Pixels,
}

impl ComposedGlyphs {
    /// Shapes the characters alone, in lines holding every pair of them and after each
    /// other at a line's start, and keeps what they shaped to if lines of them come out
    /// exactly as the table puts them together.
    fn shape(
        state: &mut DirectWriteState,
        components: &DirectWriteComponents,
        font_id: FontId,
        font_size: Pixels,
    ) -> Option<Self> {
        let mut shape = |text: &str| -> Option<(LineLayout, Vec<RawGlyph>)> {
            let mut raw = Vec::with_capacity(text.len());
            let layout = state
                .layout_line_captured(
                    components,
                    text,
                    font_size,
                    &[FontRun {
                        len: text.len(),
                        font_id,
                    }],
                    None,
                    Some(&mut raw),
                )
                .ok()?;
            (raw.len() == text.chars().count()).then_some((layout, raw))
        };
        let mut table = ComposedGlyphs {
            face_key: 0,
            glyphs: [0; 16],
            alone: [0.; 16],
            pairs: [[0.; 16]; 16],
            free: [true; 16],
            leading: [true; 16],
            lead_glyphs: [[0; 16]; 16],
            advance_offset: 0.,
            ascender_offset: 0.,
            ascent: px(0.),
            descent: px(0.),
        };
        // Every glyph from one face, the first character's: no fallback.
        let mut run_font_id = font_id;
        for (symbol, character) in COMPOSED_CHARACTERS.iter().enumerate() {
            let (layout, raw) = shape(&character.to_string())?;
            let [glyph] = raw.as_slice() else {
                return None;
            };
            if symbol == 0 {
                table.face_key = glyph.face_key;
                run_font_id = glyph.font_id;
            }
            if glyph.face_key != table.face_key
                || !glyph.one_to_one
                || glyph.is_emoji
                || glyph.id == 0
            {
                return None;
            }
            if symbol == 0 {
                table.advance_offset = glyph.advance_offset;
                table.ascender_offset = glyph.ascender_offset;
                table.ascent = layout.ascent;
                table.descent = layout.descent;
            } else if glyph.advance_offset.to_bits() != table.advance_offset.to_bits()
                || glyph.ascender_offset.to_bits() != table.ascender_offset.to_bits()
                || layout.ascent != table.ascent
                || layout.descent != table.descent
            {
                return None;
            }
            table.glyphs[symbol] = glyph.id;
            table.alone[symbol] = glyph.advance;
        }
        let face_key = table.face_key;
        let usable =
            move |raw: &RawGlyph| raw.face_key == face_key && raw.one_to_one && !raw.is_emoji;
        let all: Vec<u8> = (0..16).collect();
        // Every ordered pair, in two orders: which characters the font draws otherwise in
        // some company, and the others' advances before each other.
        let probe = every_pair(&all);
        let reversed: String = probe.chars().rev().collect();
        for text in [&probe, &reversed] {
            let (_, raw) = shape(text)?;
            let symbols: Vec<u8> = text.chars().filter_map(composed_symbol).collect();
            for (i, glyph) in raw.iter().enumerate() {
                let symbol = symbols[i] as usize;
                if !usable(glyph)
                    || glyph.id != table.glyphs[symbol]
                    || glyph.advance_offset.to_bits() != table.advance_offset.to_bits()
                    || glyph.ascender_offset.to_bits() != table.ascender_offset.to_bits()
                {
                    table.free[symbol] = false;
                }
            }
        }
        let (_, raw) = shape(&probe)?;
        let symbols: Vec<u8> = probe.chars().filter_map(composed_symbol).collect();
        for (i, glyph) in raw.iter().enumerate() {
            let (symbol, next) = (symbols[i] as usize, symbols.get(i + 1));
            if let Some(&next) = next
                && table.free[symbol]
                && table.free[next as usize]
            {
                table.pairs[symbol][next as usize] = glyph.advance;
            }
        }
        // A character drawn otherwise in some company is composed at a line's start, where
        // only what follows it can change it: it is shaped before each free character.
        let free: Vec<u8> = all
            .iter()
            .copied()
            .filter(|s| table.free[*s as usize])
            .collect();
        if free.is_empty() {
            return None;
        }
        for symbol in all.iter().map(|s| *s as usize).filter(|s| !table.free[*s]) {
            for &next in &free {
                let text: String = [
                    COMPOSED_CHARACTERS[symbol],
                    COMPOSED_CHARACTERS[next as usize],
                ]
                .iter()
                .collect();
                match shape(&text) {
                    Some((_, raw))
                        if raw.iter().all(usable)
                            && raw[0].id != 0
                            && raw[1].id == table.glyphs[next as usize] =>
                    {
                        table.lead_glyphs[symbol][next as usize] = raw[0].id;
                        table.pairs[symbol][next as usize] = raw[0].advance;
                    }
                    _ => {
                        table.leading[symbol] = false;
                        break;
                    }
                }
            }
        }
        // Lines of them must come out as the table puts them together: every pair of the
        // free characters in two orders, and after each leading character.
        let lines = every_pair(&free);
        let mut checks = vec![lines.clone(), lines.chars().rev().collect::<String>()];
        for symbol in (0..16).filter(|s| !table.free[*s] && table.leading[*s]) {
            for &next in &free {
                checks.push(format!(
                    "{}{}{lines}",
                    COMPOSED_CHARACTERS[symbol], COMPOSED_CHARACTERS[next as usize]
                ));
            }
        }
        for text in &checks {
            let symbols: Vec<u8> = text.chars().filter_map(composed_symbol).collect();
            let (layout, _) = shape(text)?;
            if !table.same_as(text, &symbols, &layout, font_size, run_font_id) {
                return None;
            }
        }
        Some(table)
    }

    /// Whether the table composes a line of these characters: one drawn otherwise in
    /// some company only at its start.
    fn composes(&self, symbols: &[u8]) -> bool {
        symbols.iter().enumerate().all(|(i, &symbol)| {
            let symbol = symbol as usize;
            self.free[symbol] || (i == 0 && self.leading[symbol])
        })
    }

    /// Whether `layout`, which DirectWrite shaped from `text`, is what the table composes
    /// with `font_id` as its run's font.
    fn same_as(
        &self,
        text: &str,
        symbols: &[u8],
        layout: &LineLayout,
        font_size: Pixels,
        font_id: FontId,
    ) -> bool {
        let composed = self.compose(text, symbols, font_size, font_id);
        let bits = |p: Pixels| p.as_f32().to_bits();
        composed.len == layout.len
            && bits(composed.width) == bits(layout.width)
            && composed.ascent == layout.ascent
            && composed.descent == layout.descent
            && composed.runs.len() == layout.runs.len()
            && composed.runs.iter().zip(&layout.runs).all(|(a, b)| {
                a.font_id == b.font_id
                    && a.glyphs.len() == b.glyphs.len()
                    && a.glyphs.iter().zip(&b.glyphs).all(|(a, b)| {
                        a.id == b.id
                            && a.index == b.index
                            && a.is_emoji == b.is_emoji
                            && bits(a.position.x) == bits(b.position.x)
                            && bits(a.position.y) == bits(b.position.y)
                    })
            })
    }

    /// The line DirectWrite shapes `text` to: its glyphs placed as its renderer places
    /// them, each advance added in turn.
    fn compose(
        &self,
        text: &str,
        symbols: &[u8],
        font_size: Pixels,
        font_id: FontId,
    ) -> LineLayout {
        let mut glyphs = Vec::with_capacity(symbols.len());
        let mut width = 0.0f32;
        for (i, (index, _)) in text.char_indices().enumerate() {
            let symbol = symbols[i] as usize;
            let glyph = match symbols.get(i + 1) {
                Some(&next) if !self.free[symbol] => self.lead_glyphs[symbol][next as usize],
                _ => self.glyphs[symbol],
            };
            glyphs.push(ShapedGlyph {
                id: GlyphId(u32::from(glyph)),
                position: point(px(width + self.advance_offset), px(-self.ascender_offset)),
                index,
                is_emoji: false,
            });
            width += match symbols.get(i + 1) {
                Some(&next) => self.pairs[symbol][next as usize],
                None => self.alone[symbol],
            };
        }
        LineLayout {
            font_size,
            width: px(width),
            ascent: self.ascent,
            descent: self.descent,
            runs: vec![ShapedRun {
                font_id,
                glyphs: ShapedGlyphs::from_vec(glyphs),
            }],
            len: text.len(),
        }
    }
}

/// These [`COMPOSED_CHARACTERS`] in a line that holds every ordered pair of them once: a de
/// Bruijn sequence of order two, closed by its first character.
fn every_pair(symbols: &[u8]) -> String {
    let k = symbols.len();
    let mut sequence = Vec::with_capacity(k * k + 1);
    for a in 0..k {
        // Lyndon words of length 1 and 2 in order: a, then a b for every b > a.
        sequence.push(a);
        for b in a + 1..k {
            sequence.push(a);
            sequence.push(b);
        }
    }
    sequence.push(0);
    sequence
        .into_iter()
        .map(|i| COMPOSED_CHARACTERS[symbols[i] as usize])
        .collect()
}

const DEFAULT_LOCALE_NAME: PCWSTR = windows::core::w!("en-US");

fn is_line_separator(character: char) -> bool {
    matches!(character, '\u{2028}' | '\u{2029}')
}

#[cfg(test)]
mod tests {
    use super::DirectWriteTextSystem;
    use crate::direct_write::{StringIndexConverter, glyph_utf16_start_indices};
    use anyhow::Result;
    use gpui::{
        Font, FontRun, FontWeight, PlatformTextSystem, TextRun, TextSystem, WindowTextSystem, px,
    };
    use std::sync::Arc;
    use windows::Win32::Graphics::DirectWrite::{DWRITE_FONT_STRETCH_NORMAL, DWRITE_TEXT_METRICS};

    /// Not a check: prints what shaping a short line costs and where the time goes, the
    /// numbers behind Astryx patch R52. Run by hand:
    /// `cargo test -p gpui_windows --features test-support --release -- --ignored shaping_cost --nocapture`
    #[test]
    #[ignore = "prints timings; run by hand"]
    fn shaping_cost() -> Result<()> {
        use gpui::FontRun;
        use std::time::{Duration, Instant};
        use windows::Win32::Graphics::DirectWrite::{DWRITE_LINE_METRICS, DWRITE_TEXT_RANGE};

        let platform_text_system = DirectWriteTextSystem::new()?;
        // Numbers as a dashboard shows them, no two alike.
        let lines: Vec<String> = (0..4000u32)
            .map(|i| {
                format!(
                    "{},{:03}.{:02}",
                    100 + i % 900,
                    (i * 37) % 1000,
                    (i * 7) % 100
                )
            })
            .collect();
        // A face from a file, as an app brings its own: SHAPING_FONT_FILE and its family in
        // SHAPING_FONT_FAMILY.
        let mut families = vec!["Segoe UI".to_string(), "Consolas".to_string()];
        if let (Ok(file), Ok(family)) = (
            std::env::var("SHAPING_FONT_FILE"),
            std::env::var("SHAPING_FONT_FAMILY"),
        ) {
            platform_text_system.add_fonts(vec![std::borrow::Cow::Owned(std::fs::read(file)?)])?;
            families.push(family);
        }
        for family in families.iter().map(String::as_str) {
            let font = Font {
                family: family.to_string().into(),
                ..Default::default()
            };
            let font_id = platform_text_system.font_id(&font)?;
            let font_size = px(14.0);

            let start = Instant::now();
            let mut width = 0.0;
            for line in &lines {
                let layout = platform_text_system.layout_line(
                    line,
                    font_size,
                    &[FontRun {
                        len: line.len(),
                        font_id,
                    }],
                );
                width += layout.width.as_f32();
            }
            let whole = start.elapsed();

            // The same steps by hand, each timed.
            let state = platform_text_system.state.read();
            let info = &state.fonts[font_id.0];
            let factory = &platform_text_system.components.factory;
            let (mut format_time, mut layout_time, mut typography_time, mut metrics_time) = (
                Duration::ZERO,
                Duration::ZERO,
                Duration::ZERO,
                Duration::ZERO,
            );
            for line in &lines {
                let wide: Vec<u16> = line.encode_utf16().collect();
                unsafe {
                    let at = Instant::now();
                    let format = factory.CreateTextFormat(
                        &info.font_family_h,
                        &info.font_collection,
                        info.font_face.GetWeight(),
                        info.font_face.GetStyle(),
                        DWRITE_FONT_STRETCH_NORMAL,
                        font_size.as_f32(),
                        &platform_text_system.components.locale,
                    )?;
                    format_time += at.elapsed();
                    let at = Instant::now();
                    let layout =
                        factory.CreateTextLayout(&wide, &format, f32::INFINITY, f32::INFINITY)?;
                    layout_time += at.elapsed();
                    let at = Instant::now();
                    layout.SetTypography(
                        &info.features,
                        DWRITE_TEXT_RANGE {
                            startPosition: 0,
                            length: wide.len() as u32,
                        },
                    )?;
                    typography_time += at.elapsed();
                    let at = Instant::now();
                    let mut metrics = [DWRITE_LINE_METRICS::default(); 4];
                    let mut count = 0u32;
                    layout.GetLineMetrics(Some(&mut metrics), &mut count)?;
                    metrics_time += at.elapsed();
                }
            }
            let micros = |d: Duration| d.as_secs_f64() * 1e6 / lines.len() as f64;
            eprintln!(
                "{family}: {:.1} µs a line (total width {width:.0}); by hand: format {:.1}, layout {:.1}, typography {:.1}, line metrics (the shaping) {:.1}",
                micros(whole),
                micros(format_time),
                micros(layout_time),
                micros(typography_time),
                micros(metrics_time),
            );
        }
        Ok(())
    }

    /// Astryx patch R69: a number put together from a font's composed glyphs is the line
    /// DirectWrite shapes, glyph for glyph and bit for bit, for every font whose table is
    /// usable. `SHAPING_FONT_FILE` and `SHAPING_FONT_FAMILY` add a face from a file (Inter,
    /// which kerns its digits and separators, is the one to try).
    #[test]
    fn composed_numbers_are_the_lines_directwrite_shapes() -> Result<()> {
        use super::{ComposedGlyphs, composed_symbol};
        use gpui::FontRun;

        let platform_text_system = DirectWriteTextSystem::new()?;
        let mut families = vec![
            "Consolas".to_string(),
            "Segoe UI".to_string(),
            "Arial".to_string(),
        ];
        if let (Ok(file), Ok(family)) = (
            std::env::var("SHAPING_FONT_FILE"),
            std::env::var("SHAPING_FONT_FAMILY"),
        ) {
            platform_text_system.add_fonts(vec![std::borrow::Cow::Owned(std::fs::read(file)?)])?;
            families.push(family);
        }
        let lines: Vec<String> = (0..600u32)
            .map(|i| {
                let sign = ["", "+", "-", "\u{2212}"][i as usize % 4];
                match i % 3 {
                    0 => format!(
                        "{sign}{},{:03}.{:02}",
                        1 + i % 997,
                        (i * 37) % 1000,
                        (i * 7) % 100
                    ),
                    1 => format!("{sign}{}.{:02}%", i % 100, (i * 13) % 100),
                    _ => format!("{}", u64::from(i) * 7_919),
                }
            })
            .collect();
        let weight = std::env::var("SHAPING_FONT_WEIGHT")
            .ok()
            .and_then(|w| w.parse().ok())
            .map_or(FontWeight::NORMAL, FontWeight);
        let mut usable = Vec::new();
        let fonts = families.iter().flat_map(|family| {
            // Tabular figures too, as a dashboard's numbers ask for.
            [None, Some("tnum")].map(|feature| (family.clone(), feature))
        });
        for (family, feature) in fonts {
            let font = Font {
                family: family.clone().into(),
                weight: if families.last() == Some(&family) && families.len() > 3 {
                    weight
                } else {
                    FontWeight::NORMAL
                },
                features: gpui::FontFeatures(Arc::new(
                    feature.map(|f| (f.to_string(), 1)).into_iter().collect(),
                )),
                ..Default::default()
            };
            let font_id = platform_text_system.font_id(&font)?;
            let family = format!(
                "{family}{}",
                feature.map_or(String::new(), |f| format!(" {f}"))
            );
            for font_size in [px(12.0), px(14.0), px(16.5)] {
                let mut state = platform_text_system.state.write();
                let components = &platform_text_system.components;
                let Some(table) = ComposedGlyphs::shape(&mut state, components, font_id, font_size)
                else {
                    continue;
                };
                let leading: String = (0..16)
                    .filter(|s| !table.free[*s] && table.leading[*s])
                    .map(|s| super::COMPOSED_CHARACTERS[s])
                    .collect();
                let mut composed = 0;
                for line in &lines {
                    let symbols: Vec<u8> = line.chars().filter_map(composed_symbol).collect();
                    if !table.composes(&symbols) {
                        continue;
                    }
                    composed += 1;
                    let shaped = state.layout_line_without_separators(
                        components,
                        line,
                        font_size,
                        &[FontRun {
                            len: line.len(),
                            font_id,
                        }],
                        None,
                    )?;
                    let run_font_id = state.font_info_cache[&table.face_key];
                    assert!(
                        table.same_as(line, &symbols, &shaped, font_size, run_font_id),
                        "{family} at {}: {line:?} composes otherwise than it shapes",
                        font_size.as_f32()
                    );
                }
                usable.push(format!(
                    "{family} {}: {composed} of {} lines, leading only {leading:?}",
                    font_size.as_f32(),
                    lines.len()
                ));
            }
        }
        eprintln!("composed: {usable:#?}");
        assert!(
            usable.iter().any(|f| f.starts_with("Consolas")),
            "a monospace font composes"
        );
        Ok(())
    }

    /// Astryx patch R69: lines are shaped until a font and size has shaped enough of them,
    /// and composed after, with the same result.
    #[test]
    fn numbers_are_composed_once_a_font_has_shaped_enough_of_them() -> Result<()> {
        use super::{COMPOSED_AFTER_LINES, Composed};
        use gpui::FontRun;

        let platform_text_system = DirectWriteTextSystem::new()?;
        let font = Font {
            family: "Consolas".into(),
            ..Default::default()
        };
        let font_id = platform_text_system.font_id(&font)?;
        let font_size = px(13.0);
        let key = (font_id, font_size.as_f32().to_bits());
        let ready = |system: &DirectWriteTextSystem| {
            matches!(
                system.state.read().composed.get(&key),
                Some(Composed::Ready(_))
            )
        };
        for i in 0..COMPOSED_AFTER_LINES + 8 {
            let line = format!("{},{:03}.{:02}", 100 + i, i * 3, i % 100);
            let run = [FontRun {
                len: line.len(),
                font_id,
            }];
            let layout = platform_text_system.layout_line(&line, font_size, &run);
            let shaped = {
                let mut state = platform_text_system.state.write();
                state.layout_line_without_separators(
                    &platform_text_system.components,
                    &line,
                    font_size,
                    &run,
                    None,
                )?
            };
            assert_eq!(
                layout.width.as_f32().to_bits(),
                shaped.width.as_f32().to_bits()
            );
            let ids = |l: &gpui::LineLayout| {
                l.runs
                    .iter()
                    .flat_map(|r| {
                        r.glyphs
                            .iter()
                            .map(|g| (g.id, g.index, g.position.x.as_f32().to_bits()))
                    })
                    .collect::<Vec<_>>()
            };
            assert_eq!(ids(&layout), ids(&shaped));
            assert_eq!(
                ready(&platform_text_system),
                i + 1 >= COMPOSED_AFTER_LINES,
                "line {i}"
            );
        }
        // Text that is not a number is always shaped.
        let words = "1,234 apples";
        let layout = platform_text_system.layout_line(
            words,
            font_size,
            &[FontRun {
                len: words.len(),
                font_id,
            }],
        );
        assert_eq!(layout.len, words.len());
        Ok(())
    }

    #[test]
    fn tab_intervals_are_cached_by_font_and_size() -> Result<()> {
        let fonts = DirectWriteTextSystem::new()?;
        let mut entry_count = 0;
        for family in ["Consolas", "Segoe UI"] {
            let font_id = fonts.font_id(&Font {
                family: family.into(),
                ..Default::default()
            })?;
            for font_size in [px(12.0), px(24.0)] {
                fonts.layout_line("abc", font_size, &[FontRun { font_id, len: 3 }]);
                entry_count += 1;
                let interval = {
                    let state = fonts.state.read();
                    assert_eq!(state.tab_intervals.len(), entry_count);
                    state.tab_intervals.get(&(font_id, font_size)).copied()
                };
                assert!(interval.is_some());
                for text in ["def", "\t", "a\tb"] {
                    let layout = fonts.layout_line(
                        text,
                        font_size,
                        &[FontRun {
                            font_id,
                            len: text.len(),
                        }],
                    );
                    let state = fonts.state.read();
                    assert_eq!(state.tab_intervals.len(), entry_count);
                    assert_eq!(
                        state.tab_intervals.get(&(font_id, font_size)).copied(),
                        interval
                    );
                    if text == "\t" {
                        assert_eq!(Some(layout.width), interval);
                    }
                }
            }
        }
        Ok(())
    }

    #[test]
    fn tabs_preserve_native_advances_and_cursor() -> Result<()> {
        let platform_text_system = Arc::new(DirectWriteTextSystem::new()?);
        let text_system =
            WindowTextSystem::new(Arc::new(TextSystem::new(platform_text_system.clone())));
        for family in ["Consolas", "Segoe UI"] {
            let font = Font {
                family: family.into(),
                ..Default::default()
            };
            let font_id = platform_text_system.font_id(&font)?;
            for font_size in [px(12.0), px(16.0)] {
                let format = {
                    let state = platform_text_system.state.read();
                    let font = &state.fonts[font_id.0];
                    unsafe {
                        platform_text_system.components.factory.CreateTextFormat(
                            &font.font_family_h,
                            &font.font_collection,
                            font.font_face.GetWeight(),
                            font.font_face.GetStyle(),
                            DWRITE_FONT_STRETCH_NORMAL,
                            font_size.as_f32(),
                            &platform_text_system.components.locale,
                        )?
                    }
                };
                let tab_interval = text_system
                    .shape_line(
                        "    ".into(),
                        font_size,
                        &[TextRun {
                            len: 4,
                            font: font.clone(),
                            ..Default::default()
                        }],
                        None,
                    )
                    .width;
                unsafe {
                    format.SetIncrementalTabStop(tab_interval.as_f32())?;
                }
                for text in [
                    "ab",
                    "\t",
                    "\t\t",
                    "\t\tab",
                    "a\tb",
                    "abcd\te",
                    "ab\t",
                    "ab\t\t",
                    "a\tb\tc",
                    "é\t𐐀\tz",
                    "a \tb  ",
                ] {
                    let mut native_metrics = DWRITE_TEXT_METRICS::default();
                    unsafe {
                        let layout = platform_text_system.components.factory.CreateTextLayout(
                            &text.encode_utf16().collect::<Vec<_>>(),
                            &format,
                            f32::INFINITY,
                            f32::INFINITY,
                        )?;
                        layout.GetMetrics(&mut native_metrics)?;
                    }
                    for split_runs in [false, true] {
                        let runs = if split_runs {
                            text.chars()
                                .map(|character| TextRun {
                                    len: character.len_utf8(),
                                    font: font.clone(),
                                    ..Default::default()
                                })
                                .collect::<Vec<_>>()
                        } else {
                            vec![TextRun {
                                len: text.len(),
                                font: font.clone(),
                                ..Default::default()
                            }]
                        };
                        let shaped = text_system.shape_line(text.into(), font_size, &runs, None);
                        let mut cursor = shaped.cursor();
                        let mut expected_x = px(0.0);
                        for (index, character) in text.char_indices() {
                            let end = index + character.len_utf8();
                            let expected_end = if character == '\t' {
                                tab_interval * ((expected_x / tab_interval).floor() + 1.0)
                            } else {
                                let character_run = TextRun {
                                    len: character.len_utf8(),
                                    font: font.clone(),
                                    ..Default::default()
                                };
                                expected_x
                                    + text_system
                                        .shape_line(
                                            character.to_string().into(),
                                            font_size,
                                            &[character_run],
                                            None,
                                        )
                                        .width
                            };
                            assert!(
                                (shaped.x_for_index(index) - expected_x).abs() < px(0.001),
                                "{family}, {font_size:?}, {text:?}, {split_runs}, index={index}: \
                                 expected {expected_x:?}, got {:?}",
                                shaped.x_for_index(index)
                            );
                            assert_eq!(
                                shaped.index_for_x(expected_x + px(0.01)),
                                Some(index),
                                "{family}, {text:?}, index={index}"
                            );
                            let piece = cursor.take_until(end);
                            assert_eq!(piece.text.as_ref(), character.to_string());
                            assert!(
                                (piece.width - (expected_end - expected_x)).abs() < px(0.001),
                                "{family}, {text:?}, index={index}"
                            );
                            expected_x = expected_end;
                        }
                        assert!((shaped.width - expected_x).abs() < px(0.001));
                        assert!(
                            (shaped.width - px(native_metrics.widthIncludingTrailingWhitespace))
                                .abs()
                                < px(0.001)
                        );
                        assert_eq!(shaped.x_for_index(text.len()), shaped.width);
                    }
                }
            }
        }
        Ok(())
    }

    #[test]
    fn tab_stops_use_the_initial_font() -> Result<()> {
        let platform_text_system = Arc::new(DirectWriteTextSystem::new()?);
        let text_system = WindowTextSystem::new(Arc::new(TextSystem::new(platform_text_system)));
        for (initial_family, other_family) in [("Consolas", "Segoe UI"), ("Segoe UI", "Consolas")] {
            let initial_font = Font {
                family: initial_family.into(),
                ..Default::default()
            };
            let other_font = Font {
                family: other_family.into(),
                ..Default::default()
            };
            for font_size in [px(12.0), px(24.0)] {
                let tab_interval = text_system
                    .shape_line(
                        "    ".into(),
                        font_size,
                        &[TextRun {
                            len: 4,
                            font: initial_font.clone(),
                            ..Default::default()
                        }],
                        None,
                    )
                    .width;
                let letter_width = text_system
                    .shape_line(
                        "b".into(),
                        font_size,
                        &[TextRun {
                            len: 1,
                            font: other_font.clone(),
                            ..Default::default()
                        }],
                        None,
                    )
                    .width;
                for text in ["\t\tb\t", "\t\u{2028}\tb\t", "\t\u{2029}\tb\t"] {
                    let shaped = text_system.shape_line(
                        text.into(),
                        font_size,
                        &[
                            TextRun {
                                len: 1,
                                font: initial_font.clone(),
                                ..Default::default()
                            },
                            TextRun {
                                len: text.len() - 1,
                                font: other_font.clone(),
                                ..Default::default()
                            },
                        ],
                        None,
                    );
                    let second_tab = text.len() - 3;
                    assert!((shaped.x_for_index(second_tab) - tab_interval).abs() < px(0.001));
                    assert!(
                        (shaped.x_for_index(second_tab + 1) - tab_interval * 2.0).abs() < px(0.001)
                    );
                    assert!(
                        (shaped.x_for_index(second_tab + 2) - (tab_interval * 2.0 + letter_width))
                            .abs()
                            < px(0.001)
                    );
                    assert!((shaped.width - tab_interval * 3.0).abs() < px(0.001));
                }
            }
        }
        Ok(())
    }

    #[test]
    fn unicode_line_separators_preserve_shaped_line_cursor() -> Result<()> {
        check_unicode_separator_cursor('\u{2028}')
    }

    #[test]
    fn unicode_paragraph_separators_preserve_shaped_line_cursor() -> Result<()> {
        check_unicode_separator_cursor('\u{2029}')
    }

    fn check_unicode_separator_cursor(separator: char) -> Result<()> {
        let platform_text_system = Arc::new(DirectWriteTextSystem::new()?);
        let font = Font {
            family: "Segoe UI".into(),
            ..Default::default()
        };
        platform_text_system.font_id(&font)?;
        let text_system = WindowTextSystem::new(Arc::new(TextSystem::new(platform_text_system)));

        let separated_letters = ["a", "b", "c", "d", "e", "f"].join(&separator.to_string());
        for text in [
            separated_letters,
            format!("{separator}ab{separator}{separator}cd{separator}"),
            format!("{separator}{separator}{separator}{separator}{separator}"),
            format!("é{separator}𐐀{separator}z"),
        ] {
            for multiple_fonts in [false, true] {
                let mut runs = vec![TextRun {
                    len: text.len(),
                    font: font.clone(),
                    ..Default::default()
                }];
                if multiple_fonts {
                    let first_len = text.chars().next().map_or(0, char::len_utf8);
                    runs[0].len = first_len;
                    let mut bold_font = font.clone();
                    bold_font.weight = FontWeight::BOLD;
                    runs.push(TextRun {
                        len: text.len() - first_len,
                        font: bold_font,
                        ..Default::default()
                    });
                }
                let shaped = text_system.shape_line(text.clone().into(), px(14.0), &runs, None);
                let mut reference_runs = runs.clone();
                let mut offset = 0;
                for run in &mut reference_runs {
                    let end = offset + run.len;
                    run.len = text[offset..end]
                        .chars()
                        .filter(|character| *character != separator)
                        .map(char::len_utf8)
                        .sum();
                    offset = end;
                }
                let reference_text: String = text
                    .chars()
                    .filter(|character| *character != separator)
                    .collect();
                let reference =
                    text_system.shape_line(reference_text.into(), px(14.0), &reference_runs, None);
                assert!(
                    (shaped.width - reference.width).abs() < px(0.001),
                    "{text:?}, multiple_fonts={multiple_fonts}"
                );

                let visible_glyphs: Vec<_> = shaped
                    .runs
                    .iter()
                    .flat_map(|run| run.glyphs.iter().map(|glyph| (run.font_id, glyph)))
                    .filter(|(_, glyph)| !text[glyph.index..].starts_with(separator))
                    .collect();
                let reference_glyphs: Vec<_> = reference
                    .runs
                    .iter()
                    .flat_map(|run| run.glyphs.iter().map(|glyph| (run.font_id, glyph)))
                    .collect();
                assert_eq!(visible_glyphs.len(), reference_glyphs.len(), "{text:?}");
                for ((actual_font, actual), (expected_font, expected)) in
                    visible_glyphs.into_iter().zip(reference_glyphs)
                {
                    assert_eq!(actual_font, expected_font, "{text:?}");
                    assert_eq!(actual.id, expected.id, "{text:?}");
                    assert!((actual.position.x - expected.position.x).abs() < px(0.001));
                    assert!((actual.position.y - expected.position.y).abs() < px(0.001));
                    let reference_index: usize = text[..actual.index]
                        .chars()
                        .filter(|character| *character != separator)
                        .map(char::len_utf8)
                        .sum();
                    assert_eq!(reference_index, expected.index, "{text:?}");
                }

                let mut cursor = shaped.cursor();
                for (index, character) in text.char_indices() {
                    let piece = cursor.take_until(index + character.len_utf8());
                    assert_eq!(piece.text.as_ref(), character.to_string());
                    assert_eq!(piece.len(), character.len_utf8());
                    if character == separator {
                        assert_eq!(piece.width, px(0.0));
                    }
                }
            }
        }
        Ok(())
    }

    #[test]
    fn test_cluster_map() {
        let mut scratch = Vec::new();
        assert_eq!(glyph_utf16_start_indices(&[0], 1, &mut scratch), [0]);
        assert_eq!(
            glyph_utf16_start_indices(&[0, 1, 2], 3, &mut scratch),
            [0, 1, 2]
        );
        // 👨‍👩‍👧‍👦👩‍💻
        let cluster_map = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 4, 4, 4, 4, 4];
        assert_eq!(
            glyph_utf16_start_indices(&cluster_map, 5, &mut scratch),
            [0, 0, 0, 0, 11]
        );
        // 👩‍💻
        let allocation = scratch.as_ptr();
        assert_eq!(
            glyph_utf16_start_indices(&[0, 0, 0, 0, 0], 1, &mut scratch),
            [0]
        );
        assert_eq!(scratch.as_ptr(), allocation);
    }

    #[test]
    fn splitting_an_rtl_run_preserves_visual_order() -> Result<()> {
        let system = DirectWriteTextSystem::new()?;
        let font_id = system.font_id(&Font {
            family: "Segoe UI".into(),
            ..Default::default()
        })?;
        let text = "aאבb";
        for lengths in [&[text.len()][..], &["aא".len(), "בb".len()]] {
            let runs: Vec<_> = lengths
                .iter()
                .map(|&len| FontRun { len, font_id })
                .collect();
            let layout = system.layout_line(text, px(16.), &runs);
            let glyphs: Vec<_> = layout.runs.iter().flat_map(|run| &run.glyphs).collect();
            assert_eq!(
                glyphs.iter().map(|glyph| glyph.index).collect::<Vec<_>>(),
                [0, 3, 1, 5],
                "font run lengths: {lengths:?}"
            );
            let x = (glyphs[2].position.x + glyphs[3].position.x) * 0.5;
            assert_eq!(layout.index_for_x(x), Some(1));
        }
        Ok(())
    }

    #[test]
    fn rtl_runs_are_laid_out_in_visual_order() -> Result<()> {
        let platform_text_system = DirectWriteTextSystem::new()?;
        let font_id = platform_text_system.font_id(&Font {
            family: "Segoe UI".into(),
            ..Default::default()
        })?;
        let font_size = px(16.0);
        let tab_interval = platform_text_system
            .layout_line("    ", font_size, &[FontRun { font_id, len: 4 }])
            .width;
        // Each case lists the logical character positions in left-to-right visual
        // order. Lines have a left-to-right base direction.
        for (text, visual_char_order) in [
            ("abc", vec![0, 1, 2]),
            ("שלום", vec![3, 2, 1, 0]),
            ("ab שלום cd", vec![0, 1, 2, 6, 5, 4, 3, 7, 8, 9]),
            ("שלום abc", vec![3, 2, 1, 0, 4, 5, 6, 7]),
            ("aאבb", vec![0, 2, 1, 3]),
            ("a\tאב\tb", vec![0, 1, 3, 2, 4, 5]),
        ] {
            let layout = platform_text_system.layout_line(
                text,
                font_size,
                &[FontRun {
                    len: text.len(),
                    font_id,
                }],
            );
            let glyphs = layout.runs.iter().flat_map(|run| &run.glyphs);
            let positions = glyphs.clone().map(|glyph| glyph.position.x);
            assert!(
                positions.clone().is_sorted(),
                "{text:?}: glyph x positions are not ascending: {:?}",
                positions.collect::<Vec<_>>()
            );

            let char_starts = text.char_indices().map(|(ix, _)| ix).collect::<Vec<_>>();
            let mut visual_indices = glyphs
                .map(|glyph| char_starts.binary_search(&glyph.index).unwrap())
                .collect::<Vec<_>>();
            visual_indices.dedup();
            assert_eq!(visual_indices, visual_char_order, "{text:?}");

            let mut native_metrics = DWRITE_TEXT_METRICS::default();
            unsafe {
                let state = platform_text_system.state.read();
                let font = &state.fonts[font_id.0];
                let format = platform_text_system.components.factory.CreateTextFormat(
                    &font.font_family_h,
                    &font.font_collection,
                    font.font_face.GetWeight(),
                    font.font_face.GetStyle(),
                    DWRITE_FONT_STRETCH_NORMAL,
                    font_size.as_f32(),
                    &platform_text_system.components.locale,
                )?;
                format.SetIncrementalTabStop(tab_interval.as_f32())?;
                platform_text_system
                    .components
                    .factory
                    .CreateTextLayout(
                        &text.encode_utf16().collect::<Vec<_>>(),
                        &format,
                        f32::INFINITY,
                        f32::INFINITY,
                    )?
                    .GetMetrics(&mut native_metrics)?;
            }
            assert!(
                (layout.width - px(native_metrics.widthIncludingTrailingWhitespace)).abs()
                    < px(0.001),
                "{text:?}: width {:?} != native {}",
                layout.width,
                native_metrics.widthIncludingTrailingWhitespace
            );
        }
        Ok(())
    }

    #[test]
    fn test_cluster_map_handles_rtl_clusters() {
        let mut scratch = Vec::new();
        assert_eq!(
            glyph_utf16_start_indices(&[4, 3, 2, 1, 0], 5, &mut scratch),
            [4, 3, 2, 1, 0]
        );
        assert_eq!(
            glyph_utf16_start_indices(&[2, 2, 0], 3, &mut scratch),
            [2, 2, 0]
        );
    }

    #[test]
    fn test_string_index_converter_handles_descending_utf16_indices() {
        let text = "a😀ب";
        let mut converter = StringIndexConverter::default();
        converter.reset(text);
        assert_eq!(converter.utf8_ix_for_utf16_ix(4), text.len());
        assert_eq!(converter.utf8_ix_for_utf16_ix(3), "a😀".len());
        assert_eq!(converter.utf8_ix_for_utf16_ix(2), "a😀".len());
        assert_eq!(converter.utf8_ix_for_utf16_ix(1), "a".len());
        assert_eq!(converter.utf8_ix_for_utf16_ix(99), text.len());

        let capacity = converter.utf16_to_utf8.capacity();
        converter.reset("abc");
        assert_eq!(converter.utf8_ix_for_utf16_ix(2), 2);
        assert_eq!(converter.utf8_ix_for_utf16_ix(1), 1);
        assert_eq!(converter.utf8_ix_for_utf16_ix(99), 3);
        converter.reset("é");
        assert_eq!(converter.utf8_ix_for_utf16_ix(1), 2);
        assert_eq!(converter.utf16_to_utf8.capacity(), capacity);
    }
}
