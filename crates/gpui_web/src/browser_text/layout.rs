//! Astryx patch R59: a line laid out by the browser. The page shapes; this file turns what it
//! measures into GPUI's `LineLayout`: one pseudo-glyph per grapheme cluster, in visual
//! order, each with its byte index and its x, which is all wrapping, selection (R54), boxed
//! values (R53) and letter spacing (R38) read. Directions come from the Unicode bidi
//! algorithm here, so each piece the page measures has one direction and one font.

pub(crate) use super::glyphs::EMPTY_GLYPH;
use crate::canvas_fallback::classify_canvas_fallback;
use gpui::{FontId, FontRun, GlyphId, LineLayout, Pixels, ShapedGlyph, ShapedRun, point, px};
use std::ops::Range;
use unicode_bidi::BidiInfo;
use unicode_script::{Script, UnicodeScript as _};
use unicode_segmentation::UnicodeSegmentation as _;

/// A unit measured by prefixes is cut after this many clusters, which keeps the prefix
/// measurement of a long word linear (positions across a cut lose only kerning).
const MAX_UNIT_CLUSTERS: usize = 24;

/// How lines are measured.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct LayoutOptions {
    /// Positions come from the page's text clusters (`TextMetrics.getTextClusters`), where
    /// it has them, instead of from measured prefixes.
    pub(crate) browser_clusters: bool,
}

/// Characters of the code symbols a monospaced font may join by context (JetBrains Mono's
/// `->`, `!=`, `=>`, `::`, `</`, `|>`, `//`): a run of two or more is drawn as one image
/// in such a font (R61), so its contextual forms are the page's. A monospaced font's clusters
/// keep their places either way.
const CODE_SYMBOLS: &[u8] = b"!#$%&()*+-./:;<=>?@[\\]^_{|}~";

/// A piece of text the page measured as its own clusters: its byte range in the measured
/// text and its left edge.
pub(crate) type BrowserCluster = (Range<usize>, f32);

/// What laying a line out asks of the page. Every width is in pixels at the given size.
pub(crate) trait Measure {
    /// The advance of `text` drawn alone.
    fn width(&mut self, font: FontId, font_size: Pixels, text: &str, rtl: bool) -> f32;
    /// The advances of the prefixes of `text` that end at each of `ends` (byte offsets,
    /// increasing; the last is `text.len()`).
    fn prefix_widths(
        &mut self,
        font: FontId,
        font_size: Pixels,
        text: &str,
        ends: &[usize],
        rtl: bool,
    ) -> Vec<f32>;
    /// The page's own clusters of `text` and its advance, or `None` without the API.
    fn clusters(
        &mut self,
        font: FontId,
        font_size: Pixels,
        text: &str,
        rtl: bool,
    ) -> Option<(f32, Vec<BrowserCluster>)>;
    /// The pseudo-glyph that draws `text` (in color for an emoji).
    fn glyph(&mut self, font: FontId, text: &str, rtl: bool, color: bool) -> GlyphId;
    /// The font's ascent and descent at this size, both positive.
    fn line_metrics(&mut self, font: FontId, font_size: Pixels) -> (f32, f32);
    /// Whether runs of code symbols are drawn whole in this font (R61): a monospaced font
    /// that is not letter-spaced (GPUI turns ligatures off for letter-spaced text, R38, whose
    /// clusters move).
    fn draws_symbol_runs(&mut self, font: FontId) -> bool;
}

/// Lays a line out: bidi runs in visual order, each split by font, each piece measured.
pub(crate) fn layout_line(
    text: &str,
    font_size: Pixels,
    runs: &[FontRun],
    measure: &mut impl Measure,
    options: LayoutOptions,
) -> LineLayout {
    let mut layout = LineLayout {
        font_size,
        len: text.len(),
        ..LineLayout::default()
    };
    if text.is_empty() || !f32::from(font_size).is_finite() || font_size <= px(0.) {
        return layout;
    }

    let (mut ascent, mut descent) = (0f32, 0f32);
    let mut offset = 0;
    for run in runs {
        if run.len > 0 && offset < text.len() {
            let (run_ascent, run_descent) = measure.line_metrics(run.font_id, font_size);
            ascent = ascent.max(run_ascent);
            descent = descent.max(run_descent);
        }
        offset += run.len;
    }

    let mut glyphs = Vec::new();
    let mut x = 0f32;
    for (range, rtl) in direction_runs(text) {
        let mut pieces = font_pieces(runs, range);
        if rtl {
            pieces.reverse();
        }
        for (range, font) in pieces {
            x += layout_piece(
                text,
                range,
                font,
                rtl,
                x,
                font_size,
                measure,
                options,
                &mut glyphs,
            );
        }
    }

    for (font_id, glyph) in glyphs {
        match layout.runs.last_mut() {
            Some(run) if run.font_id == font_id => run.glyphs.push(glyph),
            _ => layout.runs.push(ShapedRun {
                font_id,
                glyphs: gpui::ShapedGlyphs::from_vec(vec![glyph]),
            }),
        }
    }
    layout.width = px(x);
    layout.ascent = px(ascent);
    layout.descent = px(descent);
    layout
}

/// The line's runs of one direction, in visual order, each with whether it is right to left.
/// Text with no right-to-left character is one run and skips the algorithm.
fn direction_runs(text: &str) -> Vec<(Range<usize>, bool)> {
    if !text.chars().any(may_be_rtl) {
        return vec![(0..text.len(), false)];
    }
    let bidi = BidiInfo::new(text, None);
    if !bidi.has_rtl() {
        return vec![(0..text.len(), false)];
    }
    let mut runs = Vec::new();
    for paragraph in &bidi.paragraphs {
        let (levels, visual) = bidi.visual_runs(paragraph, paragraph.range.clone());
        for run in visual {
            let rtl = levels[run.start].is_rtl();
            runs.push((run, rtl));
        }
    }
    runs
}

/// Whether a character can start right-to-left text (a strong right-to-left letter or an
/// explicit right-to-left mark, embedding, override or isolate).
fn may_be_rtl(c: char) -> bool {
    matches!(c as u32,
        0x0590..=0x08FF | 0xFB1D..=0xFDFF | 0xFE70..=0xFEFF | 0x10800..=0x10FFF
        | 0x1E800..=0x1EFFF | 0x200F | 0x202B | 0x202E | 0x2067)
}

/// The parts of `range` in each font, in logical order.
fn font_pieces(runs: &[FontRun], range: Range<usize>) -> Vec<(Range<usize>, FontId)> {
    let mut pieces = Vec::new();
    let mut start = 0;
    for run in runs {
        let end = start + run.len;
        let piece = start.max(range.start)..end.min(range.end);
        if !piece.is_empty() {
            pieces.push((piece, run.font_id));
        }
        start = end;
        if start >= range.end {
            break;
        }
    }
    // Text past the runs (which GPUI does not send) takes the last run's font.
    if start < range.end
        && let Some(last) = runs.last()
    {
        pieces.push((start.max(range.start)..range.end, last.font_id));
    }
    pieces
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum UnitKind {
    /// Letters drawn cluster by cluster (or whole, as a word image).
    Plain,
    /// Letters of a script whose letters join (Arabic and its kin): always drawn whole.
    Joined,
    /// One emoji, drawn in color.
    Emoji,
}

/// A run of clusters measured (and, for a word image, drawn) together.
struct Unit {
    clusters: Range<usize>,
    kind: UnitKind,
}

/// Lays one piece (one font, one direction) out from `x0` and returns its advance.
#[allow(clippy::too_many_arguments)]
fn layout_piece(
    text: &str,
    range: Range<usize>,
    font: FontId,
    rtl: bool,
    x0: f32,
    font_size: Pixels,
    measure: &mut impl Measure,
    options: LayoutOptions,
    out: &mut Vec<(FontId, ShapedGlyph)>,
) -> f32 {
    let piece = &text[range.clone()];
    let clusters: Vec<Range<usize>> = piece
        .grapheme_indices(true)
        .map(|(start, cluster)| start..start + cluster.len())
        .collect();
    let units = units(piece, &clusters);
    // Each cluster's left edge from the piece's left edge, and the cluster that draws the
    // group it belongs to (a group is more than one cluster where the page's own cluster
    // spans several, as a ligature does).
    let mut lefts = vec![0f32; clusters.len()];
    let mut group = (0..clusters.len()).collect::<Vec<_>>();
    let mut group_end = (1..=clusters.len()).collect::<Vec<_>>();

    let browser = if options.browser_clusters {
        measure.clusters(font, font_size, piece, rtl)
    } else {
        None
    };
    let width = if let Some((width, browser)) = browser {
        place_by_browser_clusters(
            &clusters,
            &browser,
            width,
            &mut lefts,
            &mut group,
            &mut group_end,
        );
        width
    } else {
        place_by_prefixes(
            piece, &clusters, &units, font, font_size, rtl, measure, &mut lefts,
        )
    };

    let symbol_runs = !rtl && measure.draws_symbol_runs(font);
    let mut emit = |cluster: usize, glyph: GlyphId, left: f32, is_emoji: bool| {
        out.push((
            font,
            ShapedGlyph {
                id: glyph,
                position: point(px(x0 + left), px(0.)),
                index: range.start + clusters[cluster].start,
                is_emoji,
            },
        ));
    };
    let unit_order: Vec<&Unit> = if rtl {
        units.iter().rev().collect()
    } else {
        units.iter().collect()
    };
    for unit in unit_order {
        let order: Vec<usize> = if rtl {
            unit.clusters.clone().rev().collect()
        } else {
            unit.clusters.clone().collect()
        };
        if unit.kind == UnitKind::Joined {
            // The leftmost cluster carries the unit's image, drawn from the unit's left edge.
            let unit_text =
                &piece[clusters[unit.clusters.start].start..clusters[unit.clusters.end - 1].end];
            let left = order
                .iter()
                .map(|cluster| lefts[*cluster])
                .fold(f32::INFINITY, f32::min);
            for (position, cluster) in order.iter().enumerate() {
                let glyph = if position == 0 {
                    measure.glyph(font, unit_text, rtl, false)
                } else {
                    EMPTY_GLYPH
                };
                let at = if position == 0 { left } else { lefts[*cluster] };
                emit(*cluster, glyph, at, false);
            }
            continue;
        }
        let mut order = order.into_iter().peekable();
        while let Some(cluster) = order.next() {
            // A run of code symbols in a monospaced font (left to right, each its own group):
            // one image on its first cluster.
            let alone = |cluster: usize| {
                group[cluster] == cluster
                    && group_end[cluster] == cluster + 1
                    && is_code_symbol(&piece[clusters[cluster].clone()])
            };
            if symbol_runs && unit.kind == UnitKind::Plain && alone(cluster) {
                let mut end = cluster + 1;
                while order.next_if(|next| *next == end && alone(*next)).is_some() {
                    end += 1;
                }
                if end - cluster > 1 {
                    let run = &piece[clusters[cluster].start..clusters[end - 1].end];
                    emit(
                        cluster,
                        measure.glyph(font, run, false, false),
                        lefts[cluster],
                        false,
                    );
                    for inside in cluster + 1..end {
                        emit(inside, EMPTY_GLYPH, lefts[inside], false);
                    }
                    continue;
                }
            }
            let is_emoji = unit.kind == UnitKind::Emoji;
            let glyph = if group[cluster] != cluster {
                EMPTY_GLYPH
            } else {
                let drawn = &piece[clusters[cluster].start..clusters[group_end[cluster] - 1].end];
                measure.glyph(font, drawn, rtl, is_emoji)
            };
            emit(cluster, glyph, lefts[cluster], is_emoji);
        }
    }
    width
}

/// A cluster of one code symbol (`CODE_SYMBOLS`).
fn is_code_symbol(cluster: &str) -> bool {
    matches!(cluster.as_bytes(), [byte] if CODE_SYMBOLS.contains(byte))
}

/// Splits a piece's clusters into units: a word ends after its spaces; an emoji, an
/// ideograph or a syllable of a script written without spaces is a unit of its own; letters
/// of a joining script form a unit of their own.
fn units(piece: &str, clusters: &[Range<usize>]) -> Vec<Unit> {
    let mut units: Vec<Unit> = Vec::new();
    let mut open: Option<Unit> = None;
    for (index, range) in clusters.iter().enumerate() {
        let cluster = &piece[range.clone()];
        let first = cluster.chars().next().unwrap_or(' ');
        let kind = if is_emoji(cluster) {
            UnitKind::Emoji
        } else if joins(first) {
            UnitKind::Joined
        } else {
            UnitKind::Plain
        };
        let alone = kind == UnitKind::Emoji || stands_alone(first);
        let space = first.is_whitespace();
        match &mut open {
            // A plain word takes its trailing spaces and is cut when long; a joined word is
            // never cut (its letters' forms depend on their neighbours) and ends at a space.
            Some(unit)
                if !alone
                    && ((unit.kind == UnitKind::Plain
                        && (kind == UnitKind::Plain || space)
                        && unit.clusters.len() < MAX_UNIT_CLUSTERS)
                        || (unit.kind == UnitKind::Joined
                            && kind == UnitKind::Joined
                            && !space)) =>
            {
                unit.clusters.end = index + 1;
            }
            _ => {
                units.extend(open.take());
                open = Some(Unit {
                    clusters: index..index + 1,
                    kind: if space { UnitKind::Plain } else { kind },
                });
            }
        }
        if alone || space {
            units.extend(open.take());
        }
    }
    units.extend(open);
    units
}

/// An emoji drawn in color: a cluster with emoji presentation (by default, by its selector,
/// a modifier, a keycap, a flag or a joined sequence).
pub(crate) fn is_emoji(cluster: &str) -> bool {
    if cluster.is_ascii() {
        return false;
    }
    if let Some(fallback) = classify_canvas_fallback(cluster) {
        return fallback.is_emoji && fallback.emoji_presentation;
    }
    // Sequences the fallback's list leaves out are still emoji where they join emoji.
    let mut chars = cluster.chars();
    let first = chars.next();
    first.is_some_and(|first| {
        unicode_properties::UnicodeEmoji::is_emoji_char(first)
            && !first.is_ascii()
            && cluster.contains(['\u{200d}', '\u{fe0f}'])
    })
}

/// Letters of the scripts Chromium calls cursive (`IsCursiveScript`), which take no letter
/// spacing and whose words are drawn whole here.
fn joins(c: char) -> bool {
    matches!(
        c.script(),
        Script::Arabic
            | Script::Syriac
            | Script::Nko
            | Script::Mandaic
            | Script::Mongolian
            | Script::Phags_Pa
            | Script::Hanifi_Rohingya
    )
}

/// Characters of scripts written without spaces, each its own unit (a line may break between
/// any two of them, so no image spans two).
fn stands_alone(c: char) -> bool {
    matches!(c as u32,
        0x1100..=0x11FF | 0x2E80..=0x2FDF | 0x3000..=0x30FF | 0x3130..=0x318F
        | 0x31A0..=0x31FF | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xA960..=0xA97F
        | 0xAC00..=0xD7FF | 0xF900..=0xFAFF | 0xFF00..=0xFFEF | 0x20000..=0x3FFFF)
}

/// Positions from measured prefixes, unit by unit: a cluster ends where the prefix through
/// it ends, so it starts that far less its own advance (kerning with the cluster before it
/// is in the prefix, and kerning with the one after is not yet). Right to left, a cluster's
/// left edge is the unit's advance less the prefix through it.
#[allow(clippy::too_many_arguments)]
fn place_by_prefixes(
    piece: &str,
    clusters: &[Range<usize>],
    units: &[Unit],
    font: FontId,
    font_size: Pixels,
    rtl: bool,
    measure: &mut impl Measure,
    lefts: &mut [f32],
) -> f32 {
    let mut widths = Vec::with_capacity(units.len());
    for unit in units {
        let base = clusters[unit.clusters.start].start;
        let unit_text = &piece[base..clusters[unit.clusters.end - 1].end];
        if unit.clusters.len() == 1 {
            lefts[unit.clusters.start] = 0.;
            widths.push(measure.width(font, font_size, unit_text, rtl));
            continue;
        }
        let ends: Vec<usize> = clusters[unit.clusters.clone()]
            .iter()
            .map(|cluster| cluster.end - base)
            .collect();
        let prefixes = measure.prefix_widths(font, font_size, unit_text, &ends, rtl);
        let width = prefixes.last().copied().unwrap_or(0.).max(0.);
        let mut previous = 0f32;
        for (position, cluster) in unit.clusters.clone().enumerate() {
            let prefix = prefixes.get(position).copied().unwrap_or(width);
            let left = if rtl {
                (width - prefix).clamp(0., width)
            } else if position == 0 {
                0.
            } else {
                let own = measure.width(font, font_size, &piece[clusters[cluster].clone()], rtl);
                (prefix - own).clamp(previous, width)
            };
            previous = left;
            lefts[cluster] = left;
        }
        widths.push(width);
    }
    // Units follow one another: left to right in logical order, or right to left.
    let total: f32 = widths.iter().sum();
    let mut before = 0f32;
    for (unit, width) in units.iter().zip(&widths) {
        let unit_left = if rtl { total - before - width } else { before };
        for cluster in unit.clusters.clone() {
            lefts[cluster] += unit_left;
        }
        before += width;
    }
    total
}

/// Positions from the page's own clusters: each grapheme cluster takes the left edge of the
/// page's cluster that holds its start; graphemes that share one of the page's clusters (a
/// ligature) form a group drawn by its first.
fn place_by_browser_clusters(
    clusters: &[Range<usize>],
    browser: &[BrowserCluster],
    width: f32,
    lefts: &mut [f32],
    group: &mut [usize],
    group_end: &mut [usize],
) {
    let mut sorted: Vec<&BrowserCluster> = browser.iter().collect();
    sorted.sort_by_key(|(range, _)| range.start);
    let mut owner: Option<(usize, usize)> = None; // (browser cluster, first grapheme)
    for (index, cluster) in clusters.iter().enumerate() {
        let at = sorted
            .partition_point(|(range, _)| range.start <= cluster.start)
            .saturating_sub(1);
        let Some((range, left)) = sorted.get(at) else {
            lefts[index] = 0.;
            continue;
        };
        lefts[index] = left.clamp(0., width);
        match owner {
            Some((browser_index, first)) if browser_index == at && range.end > cluster.start => {
                group[index] = first;
                group_end[first] = index + 1;
            }
            _ => owner = Some((at, index)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    /// A monospaced page: every character 10 px wide, `AV` kerned by -2 px, glyphs named by
    /// their text.
    #[derive(Default)]
    struct Fake {
        glyphs: HashMap<(String, bool, bool), GlyphId>,
        prefix_calls: usize,
        clusters: Option<Vec<BrowserCluster>>,
        symbol_run_fonts: Vec<FontId>,
    }

    impl Fake {
        fn advance(text: &str) -> f32 {
            text.graphemes(true).count() as f32 * 10. - 2. * text.matches("AV").count() as f32
        }
        fn name(&self, id: GlyphId) -> String {
            if id == EMPTY_GLYPH {
                return "·".into();
            }
            let ((text, _, color), _) =
                self.glyphs.iter().find(|(_, glyph)| **glyph == id).unwrap();
            if *color {
                format!("[{text}]")
            } else {
                text.clone()
            }
        }
    }

    impl Measure for Fake {
        fn width(&mut self, _: FontId, _: Pixels, text: &str, _: bool) -> f32 {
            Self::advance(text)
        }
        fn prefix_widths(
            &mut self,
            _: FontId,
            _: Pixels,
            text: &str,
            ends: &[usize],
            _: bool,
        ) -> Vec<f32> {
            self.prefix_calls += 1;
            ends.iter()
                .map(|end| Self::advance(&text[..*end]))
                .collect()
        }
        fn clusters(
            &mut self,
            _: FontId,
            _: Pixels,
            text: &str,
            _: bool,
        ) -> Option<(f32, Vec<BrowserCluster>)> {
            self.clusters
                .clone()
                .map(|clusters| (Self::advance(text), clusters))
        }
        fn glyph(&mut self, _: FontId, text: &str, rtl: bool, color: bool) -> GlyphId {
            let next = GlyphId(self.glyphs.len() as u32);
            *self
                .glyphs
                .entry((text.to_string(), rtl, color))
                .or_insert(next)
        }
        fn line_metrics(&mut self, font: FontId, _: Pixels) -> (f32, f32) {
            (8. + font.0 as f32, 2.)
        }
        fn draws_symbol_runs(&mut self, font: FontId) -> bool {
            self.symbol_run_fonts.contains(&font)
        }
    }

    fn lay(
        text: &str,
        runs: &[FontRun],
        fake: &mut Fake,
        options: LayoutOptions,
    ) -> (LineLayout, Vec<(String, usize, f32)>) {
        let layout = layout_line(text, px(10.), runs, fake, options);
        let glyphs = layout
            .runs
            .iter()
            .flat_map(|run| &run.glyphs)
            .map(|glyph| {
                (
                    fake.name(glyph.id),
                    glyph.index,
                    f32::from(glyph.position.x),
                )
            })
            .collect();
        (layout, glyphs)
    }

    fn run(len: usize, font: usize) -> FontRun {
        FontRun {
            len,
            font_id: FontId(font),
        }
    }

    #[test]
    fn one_glyph_a_cluster_with_kerned_positions() {
        let mut fake = Fake::default();
        let (layout, glyphs) = lay(
            "AVo e\u{301}",
            &[run(7, 0)],
            &mut fake,
            LayoutOptions::default(),
        );
        assert_eq!(
            glyphs,
            vec![
                ("A".into(), 0, 0.),
                ("V".into(), 1, 8.),
                ("o".into(), 2, 18.),
                (" ".into(), 3, 28.),
                ("e\u{301}".into(), 4, 38.),
            ]
        );
        assert_eq!(layout.width, px(48.));
        assert_eq!(layout.len, 7);
        assert_eq!((layout.ascent, layout.descent), (px(8.), px(2.)));
    }

    #[test]
    fn fonts_split_runs_and_metrics_take_the_largest() {
        let mut fake = Fake::default();
        let (layout, glyphs) = lay(
            "ab cd",
            &[run(2, 0), run(3, 3)],
            &mut fake,
            LayoutOptions::default(),
        );
        assert_eq!(layout.runs.len(), 2);
        assert_eq!(layout.runs[1].font_id, FontId(3));
        assert_eq!(
            glyphs.iter().map(|g| g.2).collect::<Vec<_>>(),
            vec![0., 10., 20., 30., 40.]
        );
        assert_eq!(layout.ascent, px(11.));
    }

    #[test]
    fn right_to_left_runs_are_reversed_and_placed_from_the_right() {
        let mut fake = Fake::default();
        // "ab " then Hebrew alef, bet: the Hebrew run is drawn right to left after "ab ".
        let text = "ab \u{5d0}\u{5d1}";
        let (layout, glyphs) = lay(
            text,
            &[run(text.len(), 0)],
            &mut fake,
            LayoutOptions::default(),
        );
        assert_eq!(
            glyphs,
            vec![
                ("a".into(), 0, 0.),
                ("b".into(), 1, 10.),
                (" ".into(), 2, 20.),
                ("\u{5d1}".into(), 5, 30.),
                ("\u{5d0}".into(), 3, 40.),
            ]
        );
        assert_eq!(layout.width, px(50.));
    }

    #[test]
    fn joining_scripts_draw_each_word_whole_from_its_left_edge() {
        let mut fake = Fake::default();
        let text = "\u{628}\u{64a}\u{62a} \u{643}";
        let (_, glyphs) = lay(
            text,
            &[run(text.len(), 0)],
            &mut fake,
            LayoutOptions::default(),
        );
        // Visual order: kaf (alone), the space, then the word, whose leftmost cluster (its
        // last letter) carries the word's image.
        assert_eq!(
            glyphs,
            vec![
                ("\u{643}".into(), 7, 0.),
                (" ".into(), 6, 10.),
                ("\u{628}\u{64a}\u{62a}".into(), 4, 20.),
                ("·".into(), 2, 30.),
                ("·".into(), 0, 40.),
            ]
        );
    }

    #[test]
    fn emoji_are_their_own_units_in_color() {
        let mut fake = Fake::default();
        let text = "ok\u{1f600}!";
        let (_, glyphs) = lay(
            text,
            &[run(text.len(), 0)],
            &mut fake,
            LayoutOptions::default(),
        );
        assert_eq!(glyphs[2], ("[\u{1f600}]".into(), 2, 20.));
        assert_eq!(glyphs[3], ("!".into(), 6, 30.));
    }

    #[test]
    fn code_symbol_runs_are_whole_in_a_font_that_draws_them() {
        let text = "a->b != c(); -1.5";
        let mut fake = Fake {
            symbol_run_fonts: vec![FontId(0)],
            ..Fake::default()
        };
        let (layout, glyphs) = lay(
            text,
            &[run(text.len(), 0)],
            &mut fake,
            LayoutOptions::default(),
        );
        let names: Vec<_> = glyphs.iter().map(|g| g.0.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "a", "->", "·", "b", " ", "!=", "·", " ", "c", "();", "·", "·", " ", "-", "1", ".",
                "5"
            ]
        );
        // Every cluster keeps its index and place.
        assert_eq!(
            glyphs.iter().map(|g| g.1).collect::<Vec<_>>(),
            (0..text.len()).collect::<Vec<_>>()
        );
        assert!(glyphs.windows(2).all(|pair| pair[1].2 - pair[0].2 == 10.));
        assert_eq!(layout.width, px(170.));
        // Other fonts draw each cluster.
        let mut fake = Fake::default();
        let (_, glyphs) = lay(
            text,
            &[run(text.len(), 0)],
            &mut fake,
            LayoutOptions::default(),
        );
        assert!(glyphs.iter().all(|g| g.0 != "·"));
    }

    #[test]
    fn long_words_are_measured_in_bounded_units() {
        let mut fake = Fake::default();
        let text = "x".repeat(100);
        let (layout, glyphs) = lay(&text, &[run(100, 0)], &mut fake, LayoutOptions::default());
        assert_eq!(fake.prefix_calls, 100usize.div_ceil(MAX_UNIT_CLUSTERS));
        assert_eq!(layout.width, px(1000.));
        assert!(glyphs.windows(2).all(|pair| pair[1].2 - pair[0].2 == 10.));
    }

    #[test]
    fn browser_clusters_place_glyphs_and_group_ligatures() {
        let options = LayoutOptions {
            browser_clusters: true,
        };
        // The page's clusters of "fia": a ligature "fi" at 0 and "a" at 12.
        let mut fake = Fake {
            clusters: Some(vec![(2..3, 12.), (0..2, 0.)]),
            ..Fake::default()
        };
        let (_, glyphs) = lay("fia", &[run(3, 0)], &mut fake, options);
        assert_eq!(
            glyphs,
            vec![
                ("fi".into(), 0, 0.),
                ("·".into(), 1, 0.),
                ("a".into(), 2, 12.)
            ]
        );
        assert_eq!(fake.prefix_calls, 0);
    }

    #[test]
    fn empty_and_degenerate_lines() {
        let mut fake = Fake::default();
        let (layout, glyphs) = lay("", &[run(0, 0)], &mut fake, LayoutOptions::default());
        assert!(glyphs.is_empty());
        assert_eq!((layout.width, layout.ascent), (px(0.), px(0.)));
        let layout = layout_line(
            "abc",
            px(0.),
            &[run(3, 0)],
            &mut fake,
            LayoutOptions::default(),
        );
        assert!(layout.runs.is_empty());
        assert_eq!(layout.len, 3);
    }

    /// R61: a page whose text keeps changing lays out far more distinct clusters than the glyph
    /// table keeps. Run through GPUI's caches as GPUI runs them (line layouts kept while used,
    /// an atlas keyed by font, id and subpixel offset, the table asked to forget at each
    /// frame's start, and what it forgot dropped from both), every line still draws its own
    /// text from its glyphs' images, at its own places, `rasterize_glyph` is never asked for
    /// an id whose text is gone, and the table stays bounded.
    #[test]
    fn a_stream_of_new_text_stays_right_through_a_bounded_glyph_table() {
        use super::super::glyphs::GlyphTable;

        /// The page as `Fake` measures it, with glyphs from the real table.
        struct Page {
            table: GlyphTable,
        }
        impl Measure for Page {
            fn width(&mut self, _: FontId, _: Pixels, text: &str, _: bool) -> f32 {
                Fake::advance(text)
            }
            fn prefix_widths(
                &mut self,
                _: FontId,
                _: Pixels,
                text: &str,
                ends: &[usize],
                _: bool,
            ) -> Vec<f32> {
                ends.iter()
                    .map(|end| Fake::advance(&text[..*end]))
                    .collect()
            }
            fn clusters(
                &mut self,
                _: FontId,
                _: Pixels,
                _: &str,
                _: bool,
            ) -> Option<(f32, Vec<BrowserCluster>)> {
                None
            }
            fn glyph(&mut self, font: FontId, text: &str, rtl: bool, color: bool) -> GlyphId {
                self.table.intern(font, text, rtl, color)
            }
            fn line_metrics(&mut self, _: FontId, _: Pixels) -> (f32, f32) {
                (8., 2.)
            }
            fn draws_symbol_runs(&mut self, font: FontId) -> bool {
                font == FontId(1)
            }
        }

        // A small random source, so the stream is the same every run.
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = move |below: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % below as u64) as usize
        };
        const CAPACITY: usize = 64;
        let mut page = Page {
            table: GlyphTable::new(CAPACITY),
        };
        // GPUI's caches: line layouts by text and font, and atlas tiles holding the text they
        // were drawn from.
        let mut lines: HashMap<(String, usize), LineLayout> = HashMap::new();
        let mut atlas: HashMap<(FontId, GlyphId, usize), String> = HashMap::new();
        let mut distinct = std::collections::HashSet::new();
        let (mut collections, mut most) = (0, 0);
        let marks = ["\u{301}", "\u{308}", "\u{323}"];
        let arabic = [
            '\u{628}', '\u{62a}', '\u{643}', '\u{644}', '\u{645}', '\u{646}',
        ];
        for frame in 0..600 {
            let forgotten = page.table.collect();
            if !forgotten.is_empty() {
                collections += 1;
                atlas.retain(|(font, id, _), _| !forgotten.contains(&(*font, *id)));
                lines.clear();
            }
            // A label that never changes, a price ticking, a word with a new mark, a new
            // Arabic word, and code in the monospaced font (FontId(1)).
            let price = format!("{}.{:02} +{}%", 1000 + frame * 7, next(100), next(10));
            let accented = format!("x{}{}y", ['a', 'e', 'o', 'u'][next(4)], marks[next(3)]);
            let word: String = (0..3 + next(3))
                .map(|_| arabic[next(arabic.len())])
                .collect();
            let code = format!(
                "a{}b",
                ["->", "!=", "=>", "::", "<=", "|>"][next(6)].repeat(1 + next(3))
            );
            // And lines kept for a while (GPUI keeps their layouts, which hold their ids).
            let heading: String = (0..4)
                .map(|n| arabic[(frame / 50 + n) % arabic.len()])
                .collect();
            let snippet = format!("fn f() -> u{} {{ x != y }}", frame / 37);
            let shown = [
                ("Balance".to_string(), 0),
                (price, 0),
                (accented, 0),
                (format!("{word} {}", next(1000)), 0),
                (code, 1),
                (heading, 0),
                (snippet, 1),
            ];
            for (text, font) in &shown {
                let layout = lines.entry((text.clone(), *font)).or_insert_with(|| {
                    layout_line(
                        text,
                        px(10.),
                        &[run(text.len(), *font)],
                        &mut page,
                        LayoutOptions::default(),
                    )
                });
                // Paint: each glyph's image from the atlas, or drawn (and kept) when missing,
                // at a subpixel offset that moves with the frame.
                let mut drawn = Vec::new();
                for shaped in layout.runs.iter().flat_map(|run| &run.glyphs) {
                    if shaped.id == EMPTY_GLYPH {
                        continue;
                    }
                    let key = (FontId(*font), shaped.id, frame % 4);
                    let image = atlas.entry(key).or_insert_with(|| {
                        let glyph = page
                            .table
                            .get(FontId(*font), shaped.id)
                            .expect("rasterize_glyph asked for an id whose text is gone");
                        if glyph.text.chars().count() > 1 {
                            distinct.insert(glyph.text.to_string());
                        }
                        glyph.text.into_owned()
                    });
                    drawn.push((shaped.index, f32::from(shaped.position.x), image.clone()));
                }
                // The images, in logical order, are the line's text; places are each cluster's.
                drawn.sort_by_key(|(index, _, _)| *index);
                let rebuilt: String = drawn.iter().map(|(_, _, image)| image.as_str()).collect();
                assert_eq!(&rebuilt, text, "frame {frame}");
                let rtl = text.chars().any(|c| ('\u{600}'..'\u{700}').contains(&c));
                if !rtl {
                    for (index, x, _) in &drawn {
                        let expected = Fake::advance(&text[..*index]);
                        assert_eq!(*x, expected, "{text:?} at {index}");
                    }
                }
                assert_eq!(layout.width, px(Fake::advance(text)));
            }
            most = most.max(page.table.len());
            // Lines not shown this frame leave GPUI's cache.
            lines.retain(|key, _| {
                shown
                    .iter()
                    .any(|(text, font)| (text, *font) == (&key.0, key.1))
            });
        }
        assert!(
            distinct.len() > 8 * CAPACITY,
            "only {} distinct texts",
            distinct.len()
        );
        assert!(collections > 5, "only {collections} collections");
        assert!(most <= CAPACITY + 20, "the table grew to {most}");
    }

    #[test]
    fn hit_testing_and_wrapping_read_the_clusters() {
        let mut fake = Fake::default();
        let (layout, _) = lay(
            "hello world",
            &[run(11, 0)],
            &mut fake,
            LayoutOptions::default(),
        );
        assert_eq!(layout.index_for_x(px(65.)), Some(6));
        assert_eq!(layout.x_for_index(6), px(60.));
        assert_eq!(layout.closest_index_for_x(px(57.)), 6);
    }
}
