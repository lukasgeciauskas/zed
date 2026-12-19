use crate::{FontId, GlyphId, Pixels, PlatformTextSystem, Point, SharedString, Size, point, px};
use gpui_util::collections::{FxHashMap, FxHashSet};
use itertools::Itertools;
use smallvec::SmallVec;
use std::{
    borrow::Borrow,
    cell::RefCell,
    cmp,
    collections::VecDeque,
    hash::{Hash, Hasher},
    ops::Range,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use unicode_segmentation::UnicodeSegmentation;

use super::LineWrapper;

/// A laid out and styled line of text
#[derive(Default, Debug)]
pub struct LineLayout {
    /// The font size for this line
    pub font_size: Pixels,
    /// The width of the line
    pub width: Pixels,
    /// The ascent of the line
    pub ascent: Pixels,
    /// The descent of the line
    pub descent: Pixels,
    /// The shaped runs that make up this line
    pub runs: Vec<ShapedRun>,
    /// The length of the line in utf-8 bytes
    pub len: usize,
}

/// A run of text that has been shaped .
#[derive(Debug, Clone)]
pub struct ShapedRun {
    /// The font id for this run
    pub font_id: FontId,
    /// The glyphs that make up this run
    pub glyphs: ShapedGlyphs,
}

/// Glyphs in paint order, with the order of their source byte indices recorded.
#[derive(Clone, Debug, Default)]
pub struct ShapedGlyphs {
    glyphs: Vec<ShapedGlyph>,
    order: GlyphIndexOrder,
}

/// Order of source byte indices when visiting glyphs in paint order.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum GlyphIndexOrder {
    /// The sequence is empty or all indices are equal.
    #[default]
    Constant,
    /// Indices never decrease, and at least one pair increases.
    Ascending,
    /// Indices never increase, and at least one pair decreases.
    Descending,
    /// Indices both increase and decrease.
    Unordered,
}

impl GlyphIndexOrder {
    fn between(first: usize, second: usize) -> Self {
        match first.cmp(&second) {
            cmp::Ordering::Less => Self::Ascending,
            cmp::Ordering::Equal => Self::Constant,
            cmp::Ordering::Greater => Self::Descending,
        }
    }

    fn combine(self, other: Self) -> Self {
        use GlyphIndexOrder::{Ascending, Constant, Descending, Unordered};
        match (self, other) {
            (Constant, order) | (order, Constant) => order,
            (Ascending, Ascending) => Ascending,
            (Descending, Descending) => Descending,
            (Ascending, Descending | Unordered)
            | (Descending, Ascending | Unordered)
            | (Unordered, Ascending | Descending | Unordered) => Unordered,
        }
    }
}

impl ShapedGlyphs {
    /// Reuse a glyph buffer, scanning its indices in paint order to classify their order.
    pub fn from_vec(glyphs: Vec<ShapedGlyph>) -> Self {
        let mut order = GlyphIndexOrder::Constant;
        for pair in glyphs.windows(2) {
            order = order.combine(GlyphIndexOrder::between(pair[0].index, pair[1].index));
            if order == GlyphIndexOrder::Unordered {
                break;
            }
        }
        Self { glyphs, order }
    }

    /// Create an empty sequence with room for at least `capacity` glyphs.
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            glyphs: Vec::with_capacity(capacity),
            order: GlyphIndexOrder::Constant,
        }
    }

    /// Recover the glyph buffer for edits that may change its order.
    pub fn into_vec(self) -> Vec<ShapedGlyph> {
        self.glyphs
    }

    pub(crate) fn positions_mut(&mut self) -> impl Iterator<Item = &mut Point<Pixels>> {
        self.glyphs.iter_mut().map(|glyph| &mut glyph.position)
    }

    /// Astryx patch R38: each glyph's source byte index with its position, to move glyphs
    /// without changing their order.
    pub(crate) fn indexed_positions_mut(
        &mut self,
    ) -> impl Iterator<Item = (usize, &mut Point<Pixels>)> {
        self.glyphs
            .iter_mut()
            .map(|glyph| (glyph.index, &mut glyph.position))
    }

    /// Append a glyph in paint order.
    pub fn push(&mut self, glyph: ShapedGlyph) {
        if let Some(last) = self.last() {
            self.order = self
                .order
                .combine(GlyphIndexOrder::between(last.index, glyph.index));
        }
        self.glyphs.push(glyph);
    }

    /// Move another sequence of glyphs onto the end of this one.
    pub fn append(&mut self, other: &mut Self) {
        if let (Some(last), Some(first)) = (self.last(), other.first()) {
            self.order = self
                .order
                .combine(GlyphIndexOrder::between(last.index, first.index));
        }
        self.order = self.order.combine(std::mem::take(&mut other.order));
        self.glyphs.append(&mut other.glyphs);
    }

    /// Move a segment's glyphs into the coordinate space of its containing line.
    pub fn translate(&mut self, text_offset: usize, x_offset: Pixels) {
        for glyph in &mut self.glyphs {
            glyph.index += text_offset;
            glyph.position.x += x_offset;
        }
    }

    fn split_at_index(&self, byte_index: usize, x_offset: Pixels) -> (Self, Self) {
        let rebase = |glyph: &ShapedGlyph| ShapedGlyph {
            index: glyph.index - byte_index,
            position: point(glyph.position.x - x_offset, glyph.position.y),
            ..*glyph
        };
        let (left, right) = match self.order {
            GlyphIndexOrder::Constant | GlyphIndexOrder::Ascending => {
                self.split_at(self.partition_point(|glyph| glyph.index < byte_index))
            }
            GlyphIndexOrder::Descending => {
                let (right, left) =
                    self.split_at(self.partition_point(|glyph| glyph.index >= byte_index));
                (left, right)
            }
            GlyphIndexOrder::Unordered => {
                let mut left = Self::default();
                let mut right = Self::default();
                for glyph in self.iter() {
                    if glyph.index < byte_index {
                        left.push(glyph.clone());
                    } else {
                        right.push(rebase(glyph));
                    }
                }
                return (left, right);
            }
        };
        let order = |slice: &[ShapedGlyph]| {
            if slice.first().map(|g| g.index) == slice.last().map(|g| g.index) {
                GlyphIndexOrder::Constant
            } else {
                self.order
            }
        };
        (
            Self {
                glyphs: left.to_vec(),
                order: order(left),
            },
            Self {
                glyphs: right.iter().map(rebase).collect(),
                order: order(right),
            },
        )
    }
}

impl std::ops::Deref for ShapedGlyphs {
    type Target = [ShapedGlyph];

    fn deref(&self) -> &Self::Target {
        &self.glyphs
    }
}

impl FromIterator<ShapedGlyph> for ShapedGlyphs {
    fn from_iter<T: IntoIterator<Item = ShapedGlyph>>(iter: T) -> Self {
        let iter = iter.into_iter();
        let mut result = Self::with_capacity(iter.size_hint().0);
        for glyph in iter {
            result.push(glyph);
        }
        result
    }
}

impl<'a> IntoIterator for &'a ShapedGlyphs {
    type Item = &'a ShapedGlyph;
    type IntoIter = std::slice::Iter<'a, ShapedGlyph>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl IntoIterator for ShapedGlyphs {
    type Item = ShapedGlyph;
    type IntoIter = std::vec::IntoIter<ShapedGlyph>;

    fn into_iter(self) -> Self::IntoIter {
        self.glyphs.into_iter()
    }
}

/// A single glyph, ready to paint.
#[derive(Clone, Debug)]
pub struct ShapedGlyph {
    /// The ID for this glyph, as determined by the text system.
    pub id: GlyphId,

    /// The position of this glyph in its containing line.
    pub position: Point<Pixels>,

    /// The index of this glyph in the original text.
    pub index: usize,

    /// Whether this glyph is an emoji
    pub is_emoji: bool,
}

impl LineLayout {
    /// An estimate of the bytes this layout holds (Astryx patch R87's budget).
    fn approx_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + self
                .runs
                .iter()
                .map(|run| {
                    std::mem::size_of::<ShapedRun>()
                        + run.glyphs.glyphs.capacity() * std::mem::size_of::<ShapedGlyph>()
                })
                .sum::<usize>()
    }

    /// The index for the character at the given x coordinate
    pub fn index_for_x(&self, x: Pixels) -> Option<usize> {
        if x >= self.width {
            None
        } else {
            for run in self.runs.iter().rev() {
                for glyph in run.glyphs.iter().rev() {
                    if glyph.position.x <= x {
                        return Some(glyph.index);
                    }
                }
            }
            Some(0)
        }
    }

    /// closest_index_for_x returns the character boundary closest to the given x coordinate
    /// (e.g. to handle aligning up/down arrow keys)
    pub fn closest_index_for_x(&self, x: Pixels) -> usize {
        let mut prev_index = 0;
        let mut prev_x = px(0.);

        for run in self.runs.iter() {
            for glyph in run.glyphs.iter() {
                if glyph.position.x >= x {
                    if glyph.position.x - x < x - prev_x {
                        return glyph.index;
                    } else {
                        return prev_index;
                    }
                }
                prev_index = glyph.index;
                prev_x = glyph.position.x;
            }
        }

        if self.len == 1 {
            if x > self.width / 2. {
                return 1;
            } else {
                return 0;
            }
        }

        self.len
    }

    /// The x position of the character at the given index
    pub fn x_for_index(&self, index: usize) -> Pixels {
        for run in &self.runs {
            for glyph in &run.glyphs {
                if glyph.index >= index {
                    return glyph.position.x;
                }
            }
        }
        self.width
    }

    /// The corresponding Font at the given index
    pub fn font_id_for_index(&self, index: usize) -> Option<FontId> {
        for run in &self.runs {
            for glyph in &run.glyphs {
                if glyph.index >= index {
                    return Some(run.font_id);
                }
            }
        }
        None
    }

    /// Split this layout at a byte index, returning `(prefix, suffix)`.
    ///
    /// - `prefix` contains glyphs for bytes `[0, byte_index)` with original positions.
    ///   Its width equals the x-advance up to the split point.
    /// - `suffix` contains glyphs for bytes `[byte_index, len)` with positions
    ///   shifted left so the first glyph starts at x=0, and byte indices rebased to 0.
    /// - `font_size`, `ascent`, and `descent` are copied to both halves.
    pub fn split_at(&self, byte_index: usize) -> (LineLayout, LineLayout) {
        let x_offset = self.x_for_index(byte_index);

        // Partition glyph runs. A single run may contribute glyphs to both halves.
        let mut left_runs = Vec::new();
        let mut right_runs = Vec::new();

        for run in &self.runs {
            let (left_glyphs, right_glyphs) = run.glyphs.split_at_index(byte_index, x_offset);

            if !left_glyphs.is_empty() {
                left_runs.push(ShapedRun {
                    font_id: run.font_id,
                    glyphs: left_glyphs,
                });
            }

            if !right_glyphs.is_empty() {
                right_runs.push(ShapedRun {
                    font_id: run.font_id,
                    glyphs: right_glyphs,
                });
            }
        }

        let left = LineLayout {
            font_size: self.font_size,
            width: x_offset,
            ascent: self.ascent,
            descent: self.descent,
            runs: left_runs,
            len: byte_index,
        };

        let right = LineLayout {
            font_size: self.font_size,
            width: self.width - x_offset,
            ascent: self.ascent,
            descent: self.descent,
            runs: right_runs,
            len: self.len - byte_index,
        };

        (left, right)
    }

    fn compute_wrap_boundaries(
        &self,
        text: &str,
        wrap_width: Pixels,
        max_lines: Option<usize>,
        scratch: &mut WrapScratch,
    ) -> SmallVec<[WrapBoundary; 1]> {
        let mut boundaries = SmallVec::new();
        let mut current_segment: Option<Range<usize>> = None;
        let mut last_candidate_ix = None;
        let mut last_candidate_x = px(0.);
        let mut last_boundary = WrapBoundary {
            run_ix: 0,
            glyph_ix: 0,
        };
        let mut last_boundary_x = px(0.);
        // Shaping can combine characters across a line break opportunity, so we ignore those
        // break opportunities that would separate them.
        let WrapScratch {
            glyph_indices,
            break_indices,
        } = scratch;
        glyph_indices.clear();
        glyph_indices.extend(
            self.runs
                .iter()
                .flat_map(|run| run.glyphs.iter().map(|glyph| glyph.index)),
        );
        break_indices.clear();
        break_indices
            .extend(LineWrapper::break_indices(text).filter(|index| glyph_indices.contains(index)));
        let mut glyphs = self
            .runs
            .iter()
            .enumerate()
            .flat_map(move |(run_ix, run)| {
                run.glyphs.iter().enumerate().map(move |(glyph_ix, glyph)| {
                    (
                        WrapBoundary { run_ix, glyph_ix },
                        glyph.index,
                        glyph.position.x,
                    )
                })
            })
            .dedup_by(|(_, previous_index, ..), (_, index, ..)| previous_index == index)
            .peekable();

        while let Some((boundary, index, x)) = glyphs.next() {
            let byte = text.as_bytes()[index];
            if byte == b'\n' {
                continue;
            }

            if byte != b' '
                && current_segment
                    .as_ref()
                    .is_none_or(|segment| !segment.contains(&index))
            {
                // Detect transitions between line-break segments rather than matching glyph
                // indices directly, to accommodate RTL text. Workaround for the lack of complete
                // UAX #9 support.
                let segment = break_indices.partition_point(|break_index| *break_index <= index);
                if current_segment.is_some() {
                    last_candidate_ix = Some(boundary);
                    last_candidate_x = x;
                }
                let start = segment
                    .checked_sub(1)
                    .and_then(|previous| break_indices.get(previous))
                    .copied()
                    .unwrap_or(0);
                let end = break_indices.get(segment).copied().unwrap_or(text.len());
                current_segment = Some(start..end);
            }

            let next_x = glyphs.peek().map_or(self.width, |(_, _, x)| *x);
            let width = next_x - last_boundary_x;

            if width > wrap_width && boundary > last_boundary {
                // When used line_clamp, we should limit the number of lines.
                if let Some(max_lines) = max_lines
                    && boundaries.len() >= max_lines.saturating_sub(1)
                {
                    break;
                }

                if let Some(last_candidate_ix) = last_candidate_ix.take() {
                    last_boundary = last_candidate_ix;
                    last_boundary_x = last_candidate_x;
                } else {
                    last_boundary = boundary;
                    last_boundary_x = x;
                }
                boundaries.push(last_boundary);
            }
        }

        boundaries
    }
}

/// A line of text that has been wrapped to fit a given width
#[derive(Default, Debug)]
pub struct WrappedLineLayout {
    /// The line layout, pre-wrapping.
    pub unwrapped_layout: Arc<LineLayout>,

    /// The boundaries at which the line was wrapped
    pub wrap_boundaries: SmallVec<[WrapBoundary; 1]>,

    /// The width of the line, if it was wrapped
    pub wrap_width: Option<Pixels>,
}

/// A boundary at which a line was wrapped
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct WrapBoundary {
    /// The index in the run just before the line was wrapped
    pub run_ix: usize,
    /// The index of the glyph just before the line was wrapped
    pub glyph_ix: usize,
}

impl WrappedLineLayout {
    /// An estimate of the bytes this layout holds (Astryx patch R87's budget), its unwrapped
    /// line's counted as its own, though another entry may hold it too.
    fn approx_bytes(&self) -> usize {
        let boundaries = if self.wrap_boundaries.spilled() {
            self.wrap_boundaries.capacity() * std::mem::size_of::<WrapBoundary>()
        } else {
            0
        };
        std::mem::size_of::<Self>() + boundaries + self.unwrapped_layout.approx_bytes()
    }

    /// The length of the underlying text, in utf8 bytes.
    pub fn len(&self) -> usize {
        self.unwrapped_layout.len
    }

    /// The width of this line, in pixels, whether or not it was wrapped.
    pub fn width(&self) -> Pixels {
        self.wrap_width
            .unwrap_or(Pixels::MAX)
            .min(self.unwrapped_layout.width)
    }

    /// The size of the whole wrapped text, for the given line_height.
    /// can span multiple lines if there are multiple wrap boundaries.
    pub fn size(&self, line_height: Pixels) -> Size<Pixels> {
        Size {
            width: self.width(),
            height: line_height * (self.wrap_boundaries.len() + 1),
        }
    }

    /// The ascent of a line in this layout
    pub fn ascent(&self) -> Pixels {
        self.unwrapped_layout.ascent
    }

    /// The descent of a line in this layout
    pub fn descent(&self) -> Pixels {
        self.unwrapped_layout.descent
    }

    /// The wrap boundaries in this layout
    pub fn wrap_boundaries(&self) -> &[WrapBoundary] {
        &self.wrap_boundaries
    }

    /// The font size of this layout
    pub fn font_size(&self) -> Pixels {
        self.unwrapped_layout.font_size
    }

    /// The runs in this layout, sans wrapping
    pub fn runs(&self) -> &[ShapedRun] {
        &self.unwrapped_layout.runs
    }

    /// The index corresponding to a given position in this layout for the given line height.
    ///
    /// See also [`Self::closest_index_for_position`].
    pub fn index_for_position(
        &self,
        position: Point<Pixels>,
        line_height: Pixels,
    ) -> Result<usize, usize> {
        self._index_for_position(position, line_height, false)
    }

    /// The closest index to a given position in this layout for the given line height.
    ///
    /// Closest means the character boundary closest to the given position.
    ///
    /// See also [`LineLayout::closest_index_for_x`].
    pub fn closest_index_for_position(
        &self,
        position: Point<Pixels>,
        line_height: Pixels,
    ) -> Result<usize, usize> {
        self._index_for_position(position, line_height, true)
    }

    fn _index_for_position(
        &self,
        position: Point<Pixels>,
        line_height: Pixels,
        closest: bool,
    ) -> Result<usize, usize> {
        let wrapped_line_ix = (position.y / line_height) as usize;

        let wrapped_line_start_index;
        let wrapped_line_start_x;
        if wrapped_line_ix > 0 {
            let Some(line_start_boundary) = self.wrap_boundaries.get(wrapped_line_ix - 1) else {
                return Err(0);
            };
            let run = &self.unwrapped_layout.runs[line_start_boundary.run_ix];
            let glyph = &run.glyphs[line_start_boundary.glyph_ix];
            wrapped_line_start_index = glyph.index;
            wrapped_line_start_x = glyph.position.x;
        } else {
            wrapped_line_start_index = 0;
            wrapped_line_start_x = Pixels::ZERO;
        };

        let wrapped_line_end_index;
        let wrapped_line_end_x;
        if wrapped_line_ix < self.wrap_boundaries.len() {
            let next_wrap_boundary_ix = wrapped_line_ix;
            let next_wrap_boundary = self.wrap_boundaries[next_wrap_boundary_ix];
            let run = &self.unwrapped_layout.runs[next_wrap_boundary.run_ix];
            let glyph = &run.glyphs[next_wrap_boundary.glyph_ix];
            wrapped_line_end_index = glyph.index;
            wrapped_line_end_x = glyph.position.x;
        } else {
            wrapped_line_end_index = self.unwrapped_layout.len;
            wrapped_line_end_x = self.unwrapped_layout.width;
        };

        let mut position_in_unwrapped_line = position;
        position_in_unwrapped_line.x += wrapped_line_start_x;
        if position_in_unwrapped_line.x < wrapped_line_start_x {
            Err(wrapped_line_start_index)
        } else if position_in_unwrapped_line.x >= wrapped_line_end_x {
            Err(wrapped_line_end_index)
        } else {
            if closest {
                Ok(self
                    .unwrapped_layout
                    .closest_index_for_x(position_in_unwrapped_line.x))
            } else {
                // The shaper can place a trailing zero-width wrap boundary glyph slightly past
                // the line's width, so the row can extend past where `index_for_x` has glyphs.
                self.unwrapped_layout
                    .index_for_x(position_in_unwrapped_line.x)
                    .ok_or(wrapped_line_end_index)
            }
        }
    }

    /// Returns the pixel position for the given byte index.
    pub fn position_for_index(&self, index: usize, line_height: Pixels) -> Option<Point<Pixels>> {
        let mut line_start_ix = 0;
        let line_end_indices = self
            .wrap_boundaries
            .iter()
            .map(|wrap_boundary| {
                let run = &self.unwrapped_layout.runs[wrap_boundary.run_ix];
                let glyph = &run.glyphs[wrap_boundary.glyph_ix];
                glyph.index
            })
            .chain([self.len()])
            .enumerate();
        for (ix, line_end_ix) in line_end_indices {
            let line_y = ix as f32 * line_height;
            if index < line_start_ix {
                break;
            } else if index > line_end_ix {
                line_start_ix = line_end_ix;
                continue;
            } else {
                let line_start_x = self.unwrapped_layout.x_for_index(line_start_ix);
                let x = self.unwrapped_layout.x_for_index(index) - line_start_x;
                return Some(point(x, line_y));
            }
        }

        None
    }
}

/// Moves the layouts in `unused` that are held outside the cache into `cache`, and hands the
/// rest to `retire`. `holders` counts a layout's holders outside the frame caches (one or more
/// means held). The two maps never share a key, so only the smaller map's entries are moved.
fn keep_held_layouts<V>(
    cache: &mut FxHashMap<Arc<CacheKey>, Arc<V>>,
    unused: &mut FxHashMap<Arc<CacheKey>, Arc<V>>,
    holders: impl Fn(&Arc<V>) -> usize,
    mut retire: impl FnMut(&Arc<CacheKey>, &Arc<V>),
) {
    unused.retain(|key, layout| {
        let held = holders(layout) > 0;
        if !held {
            retire(key, layout);
        }
        held
    });
    if unused.len() > cache.len() {
        std::mem::swap(cache, unused);
    }
    cache.extend(unused.drain());
}

/// Astryx patch R87: the most bytes of layouts [`RecentLayouts`] keeps (the estimate of
/// [`LineLayout::approx_bytes`]; a page of LAM ASM's lays out about 0.1-0.6 MB of text).
const RECENT_LAYOUT_BYTES: usize = 4 << 20;

/// Astryx patch R87: the layouts no frame used lately, kept so a page shown again (a route
/// switch back, a tab, a drawer) finds its text laid out rather than shaping it all again.
/// The two frame caches keep only what the last two frames used. Bounded by
/// [`RECENT_LAYOUT_BYTES`]: the layouts retired longest ago go first. A layout found here moves
/// back into the current frame's cache. Cleared with the frame caches when the fonts change or
/// glyphs are forgotten, so it never serves a layout made with other fonts.
#[derive(Default)]
struct RecentLayouts {
    lines: FxHashMap<Arc<CacheKey>, Recent<LineLayout>>,
    wrapped_lines: FxHashMap<Arc<CacheKey>, Recent<WrappedLineLayout>>,
    /// The keys in the order they were retired, each with its retirement and kind (`true`:
    /// wrapped); a key taken back or retired again later leaves a stale record, skipped.
    order: VecDeque<(u64, bool, Arc<CacheKey>)>,
    bytes: usize,
    budget: usize,
    retirement: u64,
}

struct Recent<V> {
    layout: Arc<V>,
    retirement: u64,
    bytes: usize,
}

impl RecentLayouts {
    fn new(budget: usize) -> Self {
        Self {
            budget,
            ..Self::default()
        }
    }

    fn retire_line(&mut self, key: &Arc<CacheKey>, layout: &Arc<LineLayout>) {
        let bytes = key.approx_bytes() + layout.approx_bytes();
        let entry = Recent {
            layout: layout.clone(),
            retirement: self.retirement,
            bytes,
        };
        if let Some(old) = self.lines.insert(key.clone(), entry) {
            self.bytes -= old.bytes;
        }
        self.bytes += bytes;
        self.order.push_back((self.retirement, false, key.clone()));
    }

    fn retire_wrapped_line(&mut self, key: &Arc<CacheKey>, layout: &Arc<WrappedLineLayout>) {
        let bytes = key.approx_bytes() + layout.approx_bytes();
        let entry = Recent {
            layout: layout.clone(),
            retirement: self.retirement,
            bytes,
        };
        if let Some(old) = self.wrapped_lines.insert(key.clone(), entry) {
            self.bytes -= old.bytes;
        }
        self.bytes += bytes;
        self.order.push_back((self.retirement, true, key.clone()));
    }

    fn take_line(&mut self, key: &dyn AsCacheKeyRef) -> Option<(Arc<CacheKey>, Arc<LineLayout>)> {
        if self.lines.is_empty() {
            return None;
        }
        let (key, entry) = self.lines.remove_entry(key)?;
        self.bytes -= entry.bytes;
        Some((key, entry.layout))
    }

    fn take_wrapped_line(
        &mut self,
        key: &dyn AsCacheKeyRef,
    ) -> Option<(Arc<CacheKey>, Arc<WrappedLineLayout>)> {
        if self.wrapped_lines.is_empty() {
            return None;
        }
        let (key, entry) = self.wrapped_lines.remove_entry(key)?;
        self.bytes -= entry.bytes;
        Some((key, entry.layout))
    }

    /// Ends a retirement: forgets the layouts retired longest ago while over the budget, and
    /// drops the stale records once they outnumber the live ones.
    fn finish_retirement(&mut self) {
        self.retirement += 1;
        while self.bytes > self.budget {
            let Some((retirement, wrapped, key)) = self.order.pop_front() else {
                break;
            };
            let bytes = if wrapped {
                match self.wrapped_lines.get(&key) {
                    Some(entry) if entry.retirement == retirement => {
                        self.wrapped_lines.remove(&key).map(|entry| entry.bytes)
                    }
                    _ => None,
                }
            } else {
                match self.lines.get(&key) {
                    Some(entry) if entry.retirement == retirement => {
                        self.lines.remove(&key).map(|entry| entry.bytes)
                    }
                    _ => None,
                }
            };
            self.bytes -= bytes.unwrap_or(0);
        }
        let live = self.lines.len() + self.wrapped_lines.len();
        if self.order.len() > 2 * live + 64 {
            let (lines, wrapped_lines) = (&self.lines, &self.wrapped_lines);
            self.order.retain(|(retirement, wrapped, key)| {
                let live = if *wrapped {
                    wrapped_lines.get(key).map(|entry| entry.retirement)
                } else {
                    lines.get(key).map(|entry| entry.retirement)
                };
                live == Some(*retirement)
            });
        }
    }
}

pub(crate) struct LineLayoutCache {
    state: RefCell<LineLayoutCacheState>,
    wrap_scratch: RefCell<WrapScratch>,
    platform_text_system: Arc<dyn PlatformTextSystem>,
    /// Advances when [`TextSystem::add_fonts`] successfully changes the font database.
    font_generation: Arc<AtomicUsize>,
    /// Records the generation represented by both frame caches.
    cached_font_generation: AtomicUsize,
}

#[derive(Default)]
struct WrapScratch {
    glyph_indices: FxHashSet<usize>,
    break_indices: Vec<usize>,
}

struct LineLayoutCacheState {
    previous_frame: FrameCache,
    current_frame: FrameCache,
    recent: RecentLayouts,
}

impl Default for LineLayoutCacheState {
    fn default() -> Self {
        Self {
            previous_frame: FrameCache::default(),
            current_frame: FrameCache::default(),
            recent: RecentLayouts::new(RECENT_LAYOUT_BYTES),
        }
    }
}

#[derive(Default)]
struct FrameCache {
    lines: FxHashMap<Arc<CacheKey>, Arc<LineLayout>>,
    wrapped_lines: FxHashMap<Arc<CacheKey>, Arc<WrappedLineLayout>>,
    used_lines: Vec<Arc<CacheKey>>,
    used_wrapped_lines: Vec<Arc<CacheKey>>,
}

#[derive(Clone, Default)]
pub(crate) struct LineLayoutIndex {
    font_generation: usize,
    lines_index: usize,
    wrapped_lines_index: usize,
}

impl LineLayoutCache {
    pub fn new(
        platform_text_system: Arc<dyn PlatformTextSystem>,
        font_generation: Arc<AtomicUsize>,
    ) -> Self {
        let cached_font_generation = font_generation.load(Ordering::Acquire);
        Self {
            state: RefCell::default(),
            wrap_scratch: RefCell::default(),
            platform_text_system,
            font_generation,
            cached_font_generation: AtomicUsize::new(cached_font_generation),
        }
    }

    pub fn layout_index(&self) -> LineLayoutIndex {
        let font_generation = self.clear_if_font_generation_changed();
        let state = self.state.borrow();
        let frame = &state.current_frame;
        LineLayoutIndex {
            font_generation,
            lines_index: frame.used_lines.len(),
            wrapped_lines_index: frame.used_wrapped_lines.len(),
        }
    }

    pub fn reuse_layouts(&self, range: Range<LineLayoutIndex>) {
        let font_generation = self.clear_if_font_generation_changed();
        if range.start.font_generation != font_generation
            || range.end.font_generation != font_generation
        {
            return;
        }
        let mut state = self.state.borrow_mut();
        let LineLayoutCacheState {
            previous_frame,
            current_frame,
            ..
        } = &mut *state;

        for key in &previous_frame.used_lines[range.start.lines_index..range.end.lines_index] {
            if let Some((key, line)) = previous_frame.lines.remove_entry(key) {
                current_frame.lines.insert(key, line);
            }
            current_frame.used_lines.push(key.clone());
        }

        for key in &previous_frame.used_wrapped_lines
            [range.start.wrapped_lines_index..range.end.wrapped_lines_index]
        {
            if let Some((key, line)) = previous_frame.wrapped_lines.remove_entry(key) {
                current_frame.wrapped_lines.insert(key, line);
            }
            current_frame.used_wrapped_lines.push(key.clone());
        }
    }

    pub fn truncate_layouts(&self, index: LineLayoutIndex) {
        let font_generation = self.clear_if_font_generation_changed();
        if index.font_generation != font_generation {
            return;
        }
        let mut state = self.state.borrow_mut();
        let current_frame = &mut state.current_frame;
        current_frame.used_lines.truncate(index.lines_index);
        current_frame
            .used_wrapped_lines
            .truncate(index.wrapped_lines_index);
    }

    pub fn finish_frame(&self) {
        let _font_generation = self.clear_if_font_generation_changed();
        let LineLayoutCacheState {
            previous_frame,
            current_frame,
            recent,
        } = &mut *self.state.borrow_mut();
        std::mem::swap(previous_frame, current_frame);
        // Text that kept its measurement isn't shaped again, so the layouts it holds must
        // stay cached. Wrapped lines go first, since they hold their unwrapped lines. The
        // rest retire to the recent layouts (R87), where a page shown again finds them.
        let mut retired_unwrapped: FxHashMap<*const LineLayout, usize> = FxHashMap::default();
        keep_held_layouts(
            &mut previous_frame.wrapped_lines,
            &mut current_frame.wrapped_lines,
            |layout| Arc::strong_count(layout) - 1,
            |key, layout| {
                recent.retire_wrapped_line(key, layout);
                *retired_unwrapped
                    .entry(Arc::as_ptr(&layout.unwrapped_layout))
                    .or_default() += 1;
            },
        );
        // An unwrapped line held only by the wrapped lines that just retired retires with
        // them; the recent wrapped lines' own references don't count as held.
        keep_held_layouts(
            &mut previous_frame.lines,
            &mut current_frame.lines,
            |layout| {
                let retired_holders = retired_unwrapped
                    .get(&Arc::as_ptr(layout))
                    .copied()
                    .unwrap_or(0);
                Arc::strong_count(layout) - 1 - retired_holders
            },
            |key, layout| recent.retire_line(key, layout),
        );
        recent.finish_retirement();
        current_frame.used_lines.clear();
        current_frame.used_wrapped_lines.clear();
    }

    /// The bytes the recent layouts hold (R87), by [`LineLayout::approx_bytes`]'s estimate.
    #[cfg(test)]
    fn recent_layout_bytes(&self) -> usize {
        self.state.borrow().recent.bytes
    }

    #[cfg(test)]
    fn set_recent_layout_budget(&self, budget: usize) {
        self.state.borrow_mut().recent.budget = budget;
    }

    #[cfg(test)]
    pub(crate) fn last_frame_wrapped_line_count(&self) -> usize {
        self.state.borrow().previous_frame.used_wrapped_lines.len()
    }

    pub fn layout_wrapped_line<Text>(
        &self,
        text: Text,
        font_size: Pixels,
        runs: &[FontRun],
        letter_spacing: &[LetterSpacingRun],
        wrap_width: Option<Pixels>,
        max_lines: Option<usize>,
    ) -> Arc<WrappedLineLayout>
    where
        Text: AsRef<str>,
        SharedString: From<Text>,
    {
        let _font_generation = self.clear_if_font_generation_changed();
        let key = &CacheKeyRef {
            text: text.as_ref(),
            font_size,
            runs,
            letter_spacing,
            wrap_width,
            max_lines,
            force_width: None,
        } as &dyn AsCacheKeyRef;

        let state = self.state.borrow();
        if let Some(layout) = state.current_frame.wrapped_lines.get(key) {
            return layout.clone();
        }
        drop(state);

        let mut state = self.state.borrow_mut();
        let previous_frame_entry = match state.previous_frame.wrapped_lines.remove_entry(key) {
            Some(entry) => Some(entry),
            None => state.recent.take_wrapped_line(key),
        };
        if let Some((key, layout)) = previous_frame_entry {
            state
                .current_frame
                .wrapped_lines
                .insert(key.clone(), layout.clone());
            state.current_frame.used_wrapped_lines.push(key);
            layout
        } else {
            drop(state);
            let text = SharedString::from(text);
            let unwrapped_layout =
                self.layout_line::<&SharedString>(&text, font_size, runs, letter_spacing, None);
            let wrap_boundaries = if let Some(wrap_width) = wrap_width {
                unwrapped_layout.compute_wrap_boundaries(
                    text.as_ref(),
                    wrap_width,
                    max_lines,
                    &mut self.wrap_scratch.borrow_mut(),
                )
            } else {
                SmallVec::new()
            };
            let layout = Arc::new(WrappedLineLayout {
                unwrapped_layout,
                wrap_boundaries,
                wrap_width,
            });
            let key = Arc::new(CacheKey {
                text,
                font_size,
                runs: SmallVec::from(runs),
                letter_spacing: SmallVec::from(letter_spacing),
                wrap_width,
                max_lines,
                force_width: None,
            });

            let mut state = self.state.borrow_mut();
            state
                .current_frame
                .wrapped_lines
                .insert(key.clone(), layout.clone());
            state.current_frame.used_wrapped_lines.push(key);

            layout
        }
    }

    pub fn layout_line<Text>(
        &self,
        text: Text,
        font_size: Pixels,
        runs: &[FontRun],
        letter_spacing: &[LetterSpacingRun],
        force_width: Option<Pixels>,
    ) -> Arc<LineLayout>
    where
        Text: AsRef<str>,
        SharedString: From<Text>,
    {
        let _font_generation = self.clear_if_font_generation_changed();
        let key = &CacheKeyRef {
            text: text.as_ref(),
            font_size,
            runs,
            letter_spacing,
            wrap_width: None,
            max_lines: None,
            force_width,
        } as &dyn AsCacheKeyRef;

        let state = self.state.borrow();
        if let Some(layout) = state.current_frame.lines.get(key) {
            return layout.clone();
        }
        drop(state);

        let mut state = self.state.borrow_mut();
        let LineLayoutCacheState {
            previous_frame,
            current_frame,
            recent,
        } = &mut *state;
        if let Some((key, layout)) = previous_frame
            .lines
            .remove_entry(key)
            .or_else(|| recent.take_line(key))
        {
            current_frame.lines.insert(key.clone(), layout.clone());
            current_frame.used_lines.push(key);
            layout
        } else {
            let text = SharedString::from(text);
            let mut layout = self
                .platform_text_system
                .layout_line(&text, font_size, runs);

            if let Some(force_width) = force_width {
                apply_force_width_to_layout(&mut layout, force_width);
            }
            if !letter_spacing.is_empty() {
                apply_letter_spacing(&mut layout, &text, letter_spacing);
            }

            let key = Arc::new(CacheKey {
                text,
                font_size,
                runs: SmallVec::from(runs),
                letter_spacing: SmallVec::from(letter_spacing),
                wrap_width: None,
                max_lines: None,
                force_width,
            });
            let layout = Arc::new(layout);
            current_frame.lines.insert(key.clone(), layout.clone());
            current_frame.used_lines.push(key);
            layout
        }
    }

    fn clear_if_font_generation_changed(&self) -> usize {
        let font_generation = self.font_generation.load(Ordering::Acquire);
        if self.cached_font_generation.load(Ordering::Acquire) == font_generation {
            return font_generation;
        }

        let mut state = self.state.borrow_mut();
        if self.cached_font_generation.load(Ordering::Acquire) == font_generation {
            return font_generation;
        }

        let budget = state.recent.budget;
        *state = LineLayoutCacheState::default();
        state.recent.budget = budget;
        self.cached_font_generation
            .store(font_generation, Ordering::Release);
        font_generation
    }
}

// Combining marks (e.g. Thai vowel signs, Arabic diacritics) are shaped by
// HarfBuzz at the same x position as their base character. The force-width
// loop must not advance the cell counter for these zero-advance glyphs,
// otherwise they get displaced into the next cell. We detect them by checking
// whether shaped x has advanced by at least half a cell beyond the last base.
fn apply_force_width_to_layout(layout: &mut LineLayout, force_width: Pixels) {
    let mut glyph_pos: usize = 0;
    // NEG_INFINITY ensures the first glyph is always classified as a base.
    let mut last_base_shaped_x = px(f32::NEG_INFINITY);
    let mut last_base_actual_x = px(0.);

    for run in layout.runs.iter_mut() {
        for position in run.glyphs.positions_mut() {
            let shaped_x = position.x;

            if shaped_x > last_base_shaped_x + force_width * 0.5 {
                let forced_x = glyph_pos * force_width;
                if (shaped_x - forced_x).abs() > px(1.) {
                    position.x = forced_x;
                }
                last_base_shaped_x = shaped_x;
                last_base_actual_x = position.x;
                glyph_pos += 1;
            } else {
                position.x = last_base_actual_x + (shaped_x - last_base_shaped_x);
            }
        }
    }
}

/// A stretch of a line's text with one letter spacing (CSS `letter-spacing`, Astryx patch R38).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub(crate) struct LetterSpacingRun {
    /// Its length in UTF-8 bytes.
    pub len: usize,
    /// The space added after each of its grapheme clusters.
    pub spacing: Pixels,
}

/// Appends a stretch of text with the given spacing, merged into the last when they match.
pub(crate) fn push_letter_spacing(
    runs: &mut SmallVec<[LetterSpacingRun; 1]>,
    len: usize,
    spacing: Pixels,
) {
    match runs.last_mut() {
        Some(last) if last.spacing == spacing => last.len += len,
        _ => runs.push(LetterSpacingRun { len, spacing }),
    }
}

/// The runs a line is shaped with: none when no run has spacing, so unspaced text keeps its
/// cache key and skips [`apply_letter_spacing`].
pub(crate) fn spaced(runs: &[LetterSpacingRun]) -> &[LetterSpacingRun] {
    if runs.iter().all(|run| run.spacing == Pixels::ZERO) {
        &[]
    } else {
        runs
    }
}

/// Spaces a shaped line's letters (R38) as Chromium's `ShapeResult::ApplySpacing` does after
/// shaping: each grapheme cluster's advance grows by its run's spacing, the last one's
/// included, so each glyph moves right by the spacing of the clusters before it and the line
/// grows by the spacing of them all. Clusters are taken in visual order, so right-to-left text
/// spaces as it reads. A cluster that starts with a default-ignorable character (a zero-width
/// space, a joiner, a direction mark) or a letter of a cursive script such as Arabic takes
/// none, as in Chromium; one with no glyph of its own (inside a ligature) adds its spacing
/// after the glyph before it.
fn apply_letter_spacing(layout: &mut LineLayout, text: &str, spacing: &[LetterSpacingRun]) {
    // Where each cluster starts, and the spacing after it.
    let mut clusters = Vec::<(usize, Pixels)>::new();
    let mut runs = spacing.iter();
    let (mut run_end, mut run_spacing) = (0, Pixels::ZERO);
    for (start, grapheme) in text.grapheme_indices(true) {
        while start >= run_end {
            if let Some(run) = runs.next() {
                run_end += run.len;
                run_spacing = run.spacing;
            } else {
                run_end = usize::MAX;
                run_spacing = Pixels::ZERO;
            }
        }
        let spaced = grapheme.chars().next().is_some_and(takes_letter_spacing);
        clusters.push((start, if spaced { run_spacing } else { Pixels::ZERO }));
    }
    let cluster_of = |index: usize| {
        clusters
            .partition_point(|(start, _)| *start <= index)
            .saturating_sub(1)
    };

    // Each cluster's leftmost glyph, for those that have glyphs.
    let mut left = vec![None::<Pixels>; clusters.len()];
    for glyph in layout.runs.iter().flat_map(|run| &run.glyphs) {
        let x = &mut left[cluster_of(glyph.index)];
        *x = Some(x.map_or(glyph.position.x, |x| x.min(glyph.position.x)));
    }
    let Some(mut owner) = left.iter().position(Option::is_some) else {
        return;
    };
    let mut advance = vec![Pixels::ZERO; clusters.len()];
    for (ix, (_, spacing)) in clusters.iter().enumerate() {
        if left[ix].is_some() {
            owner = ix;
        }
        advance[owner] += *spacing;
    }

    let mut order = (0..clusters.len())
        .filter(|ix| left[*ix].is_some())
        .collect::<Vec<_>>();
    order.sort_by(|a, b| {
        let (a_x, b_x) = (left[*a].unwrap_or_default(), left[*b].unwrap_or_default());
        a_x.0.total_cmp(&b_x.0).then(a.cmp(b))
    });
    let mut shift = vec![Pixels::ZERO; clusters.len()];
    let mut total = Pixels::ZERO;
    for ix in order {
        shift[ix] = total;
        total += advance[ix];
    }
    for (index, position) in layout
        .runs
        .iter_mut()
        .flat_map(|run| run.glyphs.indexed_positions_mut())
    {
        position.x += shift[cluster_of(index)];
    }
    layout.width += total;
}

/// Whether a cluster starting with this character takes letter spacing: not a default
/// ignorable one or a form feed, carriage return or object replacement character (Chromium's
/// `TreatAsZeroWidthSpace`), nor a letter of a script Chromium's `IsCursiveScript` names,
/// found here by its Unicode block.
pub(crate) fn takes_letter_spacing(c: char) -> bool {
    !matches!(c as u32,
        // Default ignorable code points.
        0x00AD | 0x034F | 0x061C | 0x115F..=0x1160 | 0x17B4..=0x17B5 | 0x180B..=0x180F
        | 0x200B..=0x200F | 0x202A..=0x202E | 0x2060..=0x206F | 0x3164 | 0xFE00..=0xFE0F
        | 0xFEFF | 0xFFA0 | 0xFFF0..=0xFFF8 | 0x1BCA0..=0x1BCA3 | 0x1D173..=0x1D17A
        | 0xE0000..=0xE0FFF
        // Form feed, carriage return, the object replacement character.
        | 0x0C | 0x0D | 0xFFFC
        // Arabic, Syriac, NKo, Mandaic, Mongolian, Phags-pa, Hanifi Rohingya.
        | 0x0600..=0x06FF | 0x0700..=0x074F | 0x0750..=0x077F | 0x07C0..=0x07FF
        | 0x0840..=0x085F | 0x0860..=0x086F | 0x0870..=0x08FF | 0x1800..=0x18AF
        | 0xA840..=0xA87F | 0xFB50..=0xFDFF | 0xFE70..=0xFEFE | 0x10D00..=0x10D3F
        | 0x10EC0..=0x10EFF | 0x11660..=0x1167F | 0x1EE00..=0x1EEFF
    )
}

/// A run of text with a single font.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
#[expect(missing_docs)]
pub struct FontRun {
    pub len: usize,
    pub font_id: FontId,
}

trait AsCacheKeyRef {
    fn as_cache_key_ref(&self) -> CacheKeyRef<'_>;
}

#[derive(Clone, Debug, Eq)]
struct CacheKey {
    text: SharedString,
    font_size: Pixels,
    runs: SmallVec<[FontRun; 1]>,
    letter_spacing: SmallVec<[LetterSpacingRun; 1]>,
    wrap_width: Option<Pixels>,
    max_lines: Option<usize>,
    force_width: Option<Pixels>,
}

impl CacheKey {
    /// An estimate of the bytes this key holds (R87's budget): its text counted as its own,
    /// though it is often shared with the element that shows it.
    fn approx_bytes(&self) -> usize {
        let spilled = |inline: bool, bytes: usize| if inline { 0 } else { bytes };
        std::mem::size_of::<Self>()
            + self.text.len()
            + spilled(
                !self.runs.spilled(),
                self.runs.capacity() * std::mem::size_of::<FontRun>(),
            )
            + spilled(
                !self.letter_spacing.spilled(),
                self.letter_spacing.capacity() * std::mem::size_of::<LetterSpacingRun>(),
            )
    }
}

#[derive(Copy, Clone, PartialEq, Eq, Hash)]
struct CacheKeyRef<'a> {
    text: &'a str,
    font_size: Pixels,
    runs: &'a [FontRun],
    letter_spacing: &'a [LetterSpacingRun],
    wrap_width: Option<Pixels>,
    max_lines: Option<usize>,
    force_width: Option<Pixels>,
}

impl PartialEq for dyn AsCacheKeyRef + '_ {
    fn eq(&self, other: &dyn AsCacheKeyRef) -> bool {
        self.as_cache_key_ref() == other.as_cache_key_ref()
    }
}

impl Eq for dyn AsCacheKeyRef + '_ {}

impl Hash for dyn AsCacheKeyRef + '_ {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.as_cache_key_ref().hash(state)
    }
}

impl AsCacheKeyRef for CacheKey {
    fn as_cache_key_ref(&self) -> CacheKeyRef<'_> {
        CacheKeyRef {
            text: &self.text,
            font_size: self.font_size,
            runs: self.runs.as_slice(),
            letter_spacing: self.letter_spacing.as_slice(),
            wrap_width: self.wrap_width,
            max_lines: self.max_lines,
            force_width: self.force_width,
        }
    }
}

impl PartialEq for CacheKey {
    fn eq(&self, other: &Self) -> bool {
        self.as_cache_key_ref().eq(&other.as_cache_key_ref())
    }
}

impl Hash for CacheKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.as_cache_key_ref().hash(state);
    }
}

impl<'a> Borrow<dyn AsCacheKeyRef + 'a> for Arc<CacheKey> {
    fn borrow(&self) -> &(dyn AsCacheKeyRef + 'a) {
        self.as_ref() as &dyn AsCacheKeyRef
    }
}

impl AsCacheKeyRef for CacheKeyRef<'_> {
    fn as_cache_key_ref(&self) -> CacheKeyRef<'_> {
        *self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{GlyphId, NoopTextSystem, TextRun, TextSystem, WindowTextSystem, font};

    #[test]
    fn shape_line_shares_its_text_with_the_layout_cache() {
        let text_system =
            WindowTextSystem::new(Arc::new(TextSystem::new(Arc::new(NoopTextSystem::new()))));
        // Long enough to be stored on the heap rather than inline.
        let text = SharedString::from("let value = compute_something(argument_one, argument_two);");
        let runs = [TextRun {
            len: text.len(),
            font: font(".ZedMono"),
            ..Default::default()
        }];

        text_system.shape_line(text.clone(), px(14.), &runs, None);
        let state = text_system.line_layout_cache.state.borrow();
        let (key, _) = state.current_frame.lines.iter().next().unwrap();
        assert_eq!(key.text.as_ptr(), text.as_ptr());
    }

    /// Astryx patch R61: glyphs the platform text system forgets leave the raster bounds and
    /// every layout, the cache's and those held outside it, and the window hears which
    /// rendered glyphs are gone (to drop from its atlas).
    #[test]
    fn forgotten_glyphs_leave_the_raster_bounds_and_every_layout() {
        use crate::{
            Bounds, DevicePixels, Font, FontMetrics, FontRun, LineLayout, PlatformTextSystem,
            RenderGlyphParams, Size, TextRenderingMode,
        };
        use std::{borrow::Cow, sync::atomic::AtomicUsize};

        #[derive(Default)]
        struct Forgetful {
            layouts: AtomicUsize,
            forget: parking_lot::Mutex<Vec<(FontId, GlyphId)>>,
        }

        impl PlatformTextSystem for Forgetful {
            fn add_fonts(&self, _fonts: Vec<Cow<'static, [u8]>>) -> anyhow::Result<()> {
                Ok(())
            }
            fn all_font_names(&self) -> Vec<String> {
                Vec::new()
            }
            fn font_id(&self, descriptor: &Font) -> anyhow::Result<FontId> {
                NoopTextSystem::new().font_id(descriptor)
            }
            fn font_metrics(&self, font_id: FontId) -> FontMetrics {
                NoopTextSystem::new().font_metrics(font_id)
            }
            fn typographic_bounds(
                &self,
                font_id: FontId,
                glyph_id: GlyphId,
            ) -> anyhow::Result<Bounds<f32>> {
                NoopTextSystem::new().typographic_bounds(font_id, glyph_id)
            }
            fn advance(&self, font_id: FontId, glyph_id: GlyphId) -> anyhow::Result<Size<f32>> {
                NoopTextSystem::new().advance(font_id, glyph_id)
            }
            fn glyph_for_char(&self, font_id: FontId, ch: char) -> Option<GlyphId> {
                NoopTextSystem::new().glyph_for_char(font_id, ch)
            }
            fn glyph_raster_bounds(
                &self,
                params: &RenderGlyphParams,
            ) -> anyhow::Result<Bounds<DevicePixels>> {
                NoopTextSystem::new().glyph_raster_bounds(params)
            }
            fn rasterize_glyph(
                &self,
                params: &RenderGlyphParams,
                raster_bounds: Bounds<DevicePixels>,
            ) -> anyhow::Result<(Size<DevicePixels>, Vec<u8>)> {
                NoopTextSystem::new().rasterize_glyph(params, raster_bounds)
            }
            fn layout_line(&self, text: &str, font_size: Pixels, runs: &[FontRun]) -> LineLayout {
                self.layouts.fetch_add(1, Ordering::Relaxed);
                NoopTextSystem::new().layout_line(text, font_size, runs)
            }
            fn recommended_rendering_mode(
                &self,
                font_id: FontId,
                font_size: Pixels,
            ) -> TextRenderingMode {
                NoopTextSystem::new().recommended_rendering_mode(font_id, font_size)
            }
            fn forget_unused_glyphs(&self) -> Vec<(FontId, GlyphId)> {
                std::mem::take(&mut *self.forget.lock())
            }
        }

        let platform = Arc::new(Forgetful::default());
        let text_system = WindowTextSystem::new(Arc::new(TextSystem::new(platform.clone())));
        let shape = |text: &'static str| {
            let runs = [TextRun {
                len: text.len(),
                font: font(".ZedMono"),
                ..Default::default()
            }];
            text_system
                .shape_text(text.into(), px(14.), &runs, Some(px(100.)), None)
                .unwrap()
                .remove(0)
                .layout
        };
        let held = shape("held");
        let laid_out = platform.layouts.load(Ordering::Relaxed);
        let glyph = |id| RenderGlyphParams {
            font_id: FontId(1),
            glyph_id: GlyphId(id),
            font_size: px(14.),
            subpixel_variant: Default::default(),
            scale_factor: 1.,
            is_emoji: false,
            subpixel_rendering: false,
            dilation: 0,
        };
        text_system.raster_bounds(&glyph(1)).unwrap();
        text_system.raster_bounds(&glyph(2)).unwrap();

        // Nothing forgotten: nothing changes.
        assert!(text_system.collect_glyph_garbage().is_empty());
        assert!(Arc::ptr_eq(&shape("held"), &held));
        assert_eq!(platform.layouts.load(Ordering::Relaxed), laid_out);

        *platform.forget.lock() = vec![(FontId(1), GlyphId(1))];
        assert_eq!(text_system.collect_glyph_garbage(), vec![glyph(1)]);
        let raster_bounds = text_system.raster_bounds.read();
        assert!(!raster_bounds.contains_key(&glyph(1)));
        assert!(raster_bounds.contains_key(&glyph(2)));
        drop(raster_bounds);
        // Held, but laid out again: no layout keeps a forgotten id.
        assert!(!Arc::ptr_eq(&shape("held"), &held));
        assert_eq!(platform.layouts.load(Ordering::Relaxed), laid_out + 1);
    }

    #[test]
    fn layouts_held_outside_the_cache_outlive_frames_that_dont_use_them() {
        let text_system =
            WindowTextSystem::new(Arc::new(TextSystem::new(Arc::new(NoopTextSystem::new()))));
        let shape = |text: &'static str| {
            let runs = [TextRun {
                len: text.len(),
                font: font(".ZedMono"),
                ..Default::default()
            }];
            text_system
                .shape_text(text.into(), px(14.), &runs, Some(px(100.)), None)
                .unwrap()
                .remove(0)
                .layout
        };

        // R87's recent layouts would keep the unheld one a while: with no room for them, it
        // goes as soon as no frame uses it.
        text_system.line_layout_cache.set_recent_layout_budget(0);
        let held = shape("held");
        let dropped = Arc::downgrade(&shape("dropped").unwrapped_layout);
        for _ in 0..3 {
            text_system.finish_frame();
        }

        assert!(Arc::ptr_eq(&shape("held"), &held));
        assert!(dropped.upgrade().is_none());
    }

    /// Astryx patch R87's tests: a shaper whose glyphs and advances depend on the text, the font
    /// and the size, counting the lines it lays out.
    #[derive(Default)]
    struct Shaper {
        fonts: parking_lot::Mutex<Vec<crate::Font>>,
        layouts: AtomicUsize,
    }

    impl crate::PlatformTextSystem for Shaper {
        fn add_fonts(&self, _fonts: Vec<std::borrow::Cow<'static, [u8]>>) -> anyhow::Result<()> {
            Ok(())
        }
        fn all_font_names(&self) -> Vec<String> {
            Vec::new()
        }
        fn font_id(&self, descriptor: &crate::Font) -> anyhow::Result<FontId> {
            let mut fonts = self.fonts.lock();
            let id = match fonts.iter().position(|font| font == descriptor) {
                Some(id) => id,
                None => {
                    fonts.push(descriptor.clone());
                    fonts.len() - 1
                }
            };
            Ok(FontId(id))
        }
        fn font_metrics(&self, font_id: FontId) -> crate::FontMetrics {
            NoopTextSystem::new().font_metrics(font_id)
        }
        fn typographic_bounds(
            &self,
            font_id: FontId,
            glyph_id: GlyphId,
        ) -> anyhow::Result<crate::Bounds<f32>> {
            NoopTextSystem::new().typographic_bounds(font_id, glyph_id)
        }
        fn advance(&self, font_id: FontId, glyph_id: GlyphId) -> anyhow::Result<Size<f32>> {
            NoopTextSystem::new().advance(font_id, glyph_id)
        }
        fn glyph_for_char(&self, font_id: FontId, ch: char) -> Option<GlyphId> {
            NoopTextSystem::new().glyph_for_char(font_id, ch)
        }
        fn glyph_raster_bounds(
            &self,
            params: &crate::RenderGlyphParams,
        ) -> anyhow::Result<crate::Bounds<crate::DevicePixels>> {
            NoopTextSystem::new().glyph_raster_bounds(params)
        }
        fn rasterize_glyph(
            &self,
            params: &crate::RenderGlyphParams,
            raster_bounds: crate::Bounds<crate::DevicePixels>,
        ) -> anyhow::Result<(Size<crate::DevicePixels>, Vec<u8>)> {
            NoopTextSystem::new().rasterize_glyph(params, raster_bounds)
        }
        fn layout_line(&self, text: &str, font_size: Pixels, runs: &[FontRun]) -> LineLayout {
            self.layouts.fetch_add(1, Ordering::Relaxed);
            let mut x = px(0.);
            let mut start = 0;
            let mut shaped_runs = Vec::new();
            for run in runs {
                let mut glyphs = ShapedGlyphs::default();
                for (offset, ch) in text[start..start + run.len].char_indices() {
                    glyphs.push(ShapedGlyph {
                        id: GlyphId(ch as u32 * 31 + run.font_id.0 as u32),
                        position: point(x, px(0.)),
                        index: start + offset,
                        is_emoji: ch as u32 >= 0x1F300,
                    });
                    let advance = 0.4 + (ch as u32 % 7) as f32 * 0.05 + run.font_id.0 as f32 * 0.03;
                    x += font_size * advance;
                }
                shaped_runs.push(ShapedRun {
                    font_id: run.font_id,
                    glyphs,
                });
                start += run.len;
            }
            LineLayout {
                font_size,
                width: x,
                ascent: font_size * 0.8,
                descent: font_size * 0.2,
                runs: shaped_runs,
                len: text.len(),
            }
        }
        fn recommended_rendering_mode(
            &self,
            font_id: FontId,
            font_size: Pixels,
        ) -> crate::TextRenderingMode {
            NoopTextSystem::new().recommended_rendering_mode(font_id, font_size)
        }
    }

    /// One piece of text a page shows: how it is shaped.
    #[derive(Clone)]
    struct Shown {
        text: SharedString,
        runs: Vec<TextRun>,
        font_size: Pixels,
        wrap_width: Option<Pixels>,
        line_clamp: Option<usize>,
        /// Shaped as one line (`shape_line`, the unwrapped cache), with this forced width.
        line: Option<Option<Pixels>>,
    }

    /// The fonts the recorded texts use: LAM ASM's sans, its bold, its mono, a fallback.
    fn recorded_font(ix: usize) -> crate::Font {
        match ix % 4 {
            0 => font("IBM Plex Sans"),
            1 => crate::Font {
                weight: crate::FontWeight::BOLD,
                ..font("IBM Plex Sans")
            },
            2 => font("IBM Plex Mono"),
            _ => font(".ZedMono"),
        }
    }

    /// Texts recorded from LAM ASM's pages (Portfolio setup, Analytics, the shell's chrome)
    /// with others in other scripts, each shaped at the sizes, fonts and widths the pages use.
    fn recorded_texts() -> Vec<Shown> {
        const TEXTS: &[&str] = &[
            "Home",
            "Portfolio setup",
            "Analytics",
            "Historical",
            "Risk Management",
            "Trade Copying",
            "Portfolio Tester 1",
            "F1 Live Test",
            "Balance",
            "Equity",
            "Floating P/L",
            "-1,204.55",
            "+12,880.10 USD",
            "0.00%",
            "Max drawdown 4.21% (2026-11-30 14:05)",
            "EURUSD",
            "XAUUSD.r",
            "Magic 1042 · Lots 0.25 · Spread 1.2",
            "Profit factor",
            "1.87",
            "Win rate 61.4% over 1,212 trades",
            "Open the account's Risk Management to change its daily limit",
            "A long note that wraps across the card: the schedule fires at 22:00 broker time and closes every position the strategy opened today",
            "Ελληνικά κείμενα",
            "日本語のテキスト",
            "שלום עולם",
            "مرحبا بالعالم",
            "Emoji 🚀 and ✓ marks",
            "Café — naïve façade",
            "",
            " ",
            "Tab\tseparated",
        ];
        let mut shown = Vec::new();
        for (ix, text) in TEXTS.iter().enumerate() {
            let text = SharedString::new_static(text);
            let font_size = px([12., 14., 20.][ix % 3]);
            let letter_spacing = if ix % 5 == 3 { px(0.5) } else { px(0.) };
            let runs = if ix % 6 == 4 && text.len() > 4 {
                let split = text.char_indices().nth(4).map_or(text.len(), |(at, _)| at);
                vec![
                    TextRun {
                        len: split,
                        font: recorded_font(ix + 1),
                        letter_spacing,
                        ..Default::default()
                    },
                    TextRun {
                        len: text.len() - split,
                        font: recorded_font(ix),
                        ..Default::default()
                    },
                ]
            } else {
                vec![TextRun {
                    len: text.len(),
                    font: recorded_font(ix),
                    letter_spacing,
                    ..Default::default()
                }]
            };
            for (variant, wrap_width) in [None, Some(px(60.)), Some(px(140.))]
                .into_iter()
                .enumerate()
            {
                shown.push(Shown {
                    text: text.clone(),
                    runs: runs.clone(),
                    font_size,
                    wrap_width,
                    line_clamp: (variant == 2 && ix % 2 == 0).then_some(2),
                    line: None,
                });
            }
            if !text.contains('\t') {
                shown.push(Shown {
                    text,
                    runs,
                    font_size,
                    wrap_width: None,
                    line_clamp: None,
                    line: Some((ix % 4 == 2).then_some(px(7.))),
                });
            }
        }
        shown
    }

    /// The pages: the shell's chrome on every page, the rest split among them.
    fn recorded_pages(shown: &[Shown], pages: usize) -> Vec<Vec<Shown>> {
        (0..pages)
            .map(|page| {
                shown
                    .iter()
                    .enumerate()
                    .filter(|(ix, _)| *ix < 8 || (ix / 3) % pages == page)
                    .map(|(_, shown)| shown.clone())
                    .collect()
            })
            .collect()
    }

    /// What a page's text came out as: every glyph, position, index, width, metric and wrap.
    fn shape_page(text_system: &WindowTextSystem, page: &[Shown]) -> Vec<String> {
        page.iter()
            .map(|shown| match shown.line {
                Some(force_width) => format!(
                    "{:?}",
                    text_system
                        .shape_line(
                            shown.text.clone(),
                            shown.font_size,
                            &shown.runs,
                            force_width
                        )
                        .layout
                ),
                None => format!(
                    "{:?}",
                    text_system
                        .shape_text(
                            shown.text.clone(),
                            shown.font_size,
                            &shown.runs,
                            shown.wrap_width,
                            shown.line_clamp,
                        )
                        .unwrap()
                        .iter()
                        .map(|line| line.layout.clone())
                        .collect::<Vec<_>>()
                ),
            })
            .collect()
    }

    /// Draws `frames` frames of `page` through the cached text system, each compared with a
    /// fresh shape (a text system with nothing cached): the lines the platform laid out for the
    /// cached one, and the texts that came out otherwise.
    fn visit(
        platform: &Arc<Shaper>,
        cached: &WindowTextSystem,
        page: &[Shown],
        frames: usize,
    ) -> (usize, Vec<String>) {
        let mut laid_out = 0;
        let mut diverged = Vec::new();
        for _ in 0..frames {
            let before = platform.layouts.load(Ordering::Relaxed);
            let got = shape_page(cached, page);
            laid_out += platform.layouts.load(Ordering::Relaxed) - before;
            cached.finish_frame();
            let fresh = WindowTextSystem::new(Arc::new(TextSystem::new(platform.clone())));
            let want = shape_page(&fresh, page);
            for (ix, (got, want)) in got.iter().zip(&want).enumerate() {
                if got != want {
                    diverged.push(format!("{:?}: {got} != {want}", page[ix].text));
                }
            }
        }
        (laid_out, diverged)
    }

    fn new_cached(platform: &Arc<Shaper>) -> WindowTextSystem {
        WindowTextSystem::new(Arc::new(TextSystem::new(platform.clone())))
    }

    /// R87's equivalence test: over the recorded texts, every frame of every visit (first
    /// visits, second visits from the recent layouts, pages evicted and shaped again) gives the
    /// same glyphs, positions, widths and wraps as a fresh shape; a second visit lays out
    /// nothing.
    #[test]
    fn recent_layouts_give_what_a_fresh_shape_gives() {
        let platform = Arc::new(Shaper::default());
        let cached = new_cached(&platform);
        let pages = recorded_pages(&recorded_texts(), 4);
        let mut visited = [false; 4];
        for page in [0, 1, 0, 2, 1, 3, 0, 3, 2, 2, 1, 0] {
            let (laid_out, diverged) = visit(&platform, &cached, &pages[page], 3);
            assert!(diverged.is_empty(), "page {page}: {diverged:#?}");
            if visited[page] {
                assert_eq!(
                    laid_out, 0,
                    "page {page} shown again laid out its text again"
                );
            } else {
                // A first visit may find its unwrapped lines from another page's wraps.
                assert!(laid_out > 0 || page != 0);
            }
            visited[page] = true;
        }

        // Evicted to make room: shaped again, and the same.
        cached.line_layout_cache.set_recent_layout_budget(0);
        visit(&platform, &cached, &pages[1], 3);
        let (laid_out, diverged) = visit(&platform, &cached, &pages[0], 3);
        assert!(diverged.is_empty(), "{diverged:#?}");
        assert!(laid_out > 0);
    }

    /// The equivalence test catches a stale layout: one planted among the recent layouts (a
    /// key's layout swapped for another text's) comes out of the second visit, and differs.
    #[test]
    fn a_planted_stale_recent_layout_fails_the_equivalence_test() {
        let platform = Arc::new(Shaper::default());
        let cached = new_cached(&platform);
        let pages = recorded_pages(&recorded_texts(), 4);
        visit(&platform, &cached, &pages[0], 2);
        visit(&platform, &cached, &pages[1], 2);
        {
            let mut state = cached.line_layout_cache.state.borrow_mut();
            let recent = &mut state.recent;
            let mut entries = recent.wrapped_lines.values_mut();
            let first = entries.next().unwrap();
            let other = entries
                .find(|entry| {
                    format!("{:?}", entry.layout.unwrapped_layout.runs)
                        != format!("{:?}", first.layout.unwrapped_layout.runs)
                })
                .unwrap()
                .layout
                .clone();
            first.layout = other;
        }
        let (_, diverged) = visit(&platform, &cached, &pages[0], 1);
        assert_eq!(diverged.len(), 1, "{diverged:#?}");
    }

    /// Bounded: the recent layouts stay within their budget, and the ones retired longest ago
    /// go first; nothing is held in the frame caches for them.
    #[test]
    fn recent_layouts_keep_the_latest_pages_within_their_budget() {
        let platform = Arc::new(Shaper::default());
        let cached = new_cached(&platform);
        let page = |n: usize| -> Vec<Shown> {
            (0..20)
                .map(|ix| Shown {
                    text: SharedString::from(format!("page {n} line {ix:02}: a label")),
                    runs: vec![TextRun {
                        len: format!("page {n} line {ix:02}: a label").len(),
                        font: recorded_font(ix),
                        ..Default::default()
                    }],
                    font_size: px(14.),
                    wrap_width: Some(px(120.)),
                    line_clamp: None,
                    line: None,
                })
                .collect()
        };
        let cache = &cached.line_layout_cache;
        visit(&platform, &cached, &page(0), 1);
        visit(&platform, &cached, &[], 2);
        let one_page = cache.recent_layout_bytes();
        assert!(one_page > 0);
        {
            let state = cache.state.borrow();
            // The unwrapped lines retired with their wrapped lines: no frame cache keeps them.
            assert!(state.previous_frame.lines.is_empty() && state.current_frame.lines.is_empty());
            assert_eq!(state.recent.lines.len(), 20);
            assert_eq!(state.recent.wrapped_lines.len(), 20);
        }
        cache.set_recent_layout_budget(one_page * 2 + one_page / 2);
        for n in 1..=3 {
            visit(&platform, &cached, &page(n), 2);
            assert!(cache.recent_layout_bytes() <= one_page * 2 + one_page / 2);
        }
        visit(&platform, &cached, &[], 2);
        // Pages 2 and 3 fit; 0 and 1 went first.
        for (n, kept) in [(3, true), (2, true), (0, false)] {
            let (laid_out, diverged) = visit(&platform, &cached, &page(n), 1);
            assert!(diverged.is_empty());
            assert_eq!(laid_out == 0, kept, "page {n}");
            visit(&platform, &cached, &[], 2);
        }
    }

    /// Pages shown in turn for a long time: the retirement records stay bounded by the layouts.
    #[test]
    fn recent_layouts_drop_their_stale_records() {
        let platform = Arc::new(Shaper::default());
        let cached = new_cached(&platform);
        let pages = recorded_pages(&recorded_texts(), 3);
        for round in 0..60 {
            visit(&platform, &cached, &pages[round % 3], 2);
        }
        let state = cached.line_layout_cache.state.borrow();
        let live = state.recent.lines.len() + state.recent.wrapped_lines.len();
        assert!(state.recent.order.len() <= 2 * live + 64);
    }

    /// New fonts clear the recent layouts with the frame caches, but not their budget.
    #[test]
    fn recent_layouts_go_when_the_fonts_change() {
        let platform = Arc::new(Shaper::default());
        let cached = new_cached(&platform);
        let pages = recorded_pages(&recorded_texts(), 2);
        cached.line_layout_cache.set_recent_layout_budget(1 << 20);
        visit(&platform, &cached, &pages[0], 1);
        visit(&platform, &cached, &pages[1], 2);
        assert!(cached.line_layout_cache.recent_layout_bytes() > 0);
        cached
            .line_layout_cache
            .font_generation
            .fetch_add(1, Ordering::Release);
        let (laid_out, diverged) = visit(&platform, &cached, &pages[0], 1);
        assert!(laid_out > 0 && diverged.is_empty());
        assert_eq!(
            cached.line_layout_cache.state.borrow().recent.budget,
            1 << 20
        );
    }

    fn glyph_at(x: f32, index: usize) -> ShapedGlyph {
        ShapedGlyph {
            id: GlyphId(0),
            position: point(px(x), px(0.)),
            index,
            is_emoji: false,
        }
    }

    #[test]
    fn split_preserves_glyph_order_across_run_joins() {
        for indices in [
            [1, 1, 1, 1],
            [0, 0, 2, 3],
            [3, 1, 1, 0],
            [1, 3, 0, 2],
            [0, 2, 1, 0],
        ] {
            let source: Vec<_> = indices
                .iter()
                .enumerate()
                .map(|(x, &index)| glyph_at(x as f32, index))
                .collect();
            for join in 0..=source.len() {
                let mut glyphs = ShapedGlyphs::from_vec(source[..join].to_vec());
                let mut suffix = source[join..].iter().cloned().collect();
                glyphs.append(&mut suffix);
                assert_eq!(glyphs.order, ShapedGlyphs::from_vec(source.clone()).order);
                assert_eq!(suffix.order, GlyphIndexOrder::Constant);
                for split in 0..=4 {
                    let (left, right) = glyphs.split_at_index(split, px(10.));
                    for (half, is_right) in [(left, false), (right, true)] {
                        assert_eq!(half.order, ShapedGlyphs::from_vec(half.to_vec()).order);
                        let actual = half.iter().map(|g| (g.index, g.position.x));
                        let expected = source
                            .iter()
                            .filter(|g| (g.index >= split) == is_right)
                            .map(|g| {
                                if is_right {
                                    (g.index - split, g.position.x - px(10.))
                                } else {
                                    (g.index, g.position.x)
                                }
                            });
                        assert!(
                            actual.eq(expected),
                            "indices={indices:?}, join={join}, split={split}"
                        );
                    }
                }
            }
        }
    }

    fn make_layout(glyphs: Vec<ShapedGlyph>) -> LineLayout {
        LineLayout {
            font_size: px(16.),
            width: px(100.),
            ascent: px(12.),
            descent: px(4.),
            runs: vec![ShapedRun {
                font_id: FontId(0),
                glyphs: ShapedGlyphs::from_vec(glyphs),
            }],
            len: 0,
        }
    }

    fn glyph_x_positions(layout: &LineLayout) -> Vec<f32> {
        layout.runs[0]
            .glyphs
            .iter()
            .map(|g| f32::from(g.position.x))
            .collect()
    }

    #[test]
    fn test_wrap_preserves_shaped_clusters() {
        let mut layout = make_layout(vec![
            glyph_at(0., 0),
            glyph_at(5., 0),
            glyph_at(10., 3),
            glyph_at(15., 3),
        ]);
        layout.width = px(20.);
        layout.len = "你好".len();
        assert_eq!(
            layout
                .compute_wrap_boundaries("你好", px(15.), None, &mut WrapScratch::default())
                .as_slice(),
            &[WrapBoundary {
                run_ix: 0,
                glyph_ix: 2
            }],
        );

        let mut layout = make_layout(vec![glyph_at(0., 0), glyph_at(10., 0)]);
        layout.width = px(20.);
        layout.len = 1;
        assert!(
            layout
                .compute_wrap_boundaries("a", px(10.), None, &mut WrapScratch::default())
                .is_empty()
        );
    }

    #[test]
    fn test_wrap_right_to_left_text() {
        for (text, indices, expected_boundaries) in [
            ("אבג דהו", vec![11, 9, 7, 6, 4, 2, 0], vec![4]),
            ("a אבג b", vec![0, 1, 6, 4, 2, 8, 9], vec![2, 6]),
        ] {
            let mut layout = make_layout(
                indices
                    .iter()
                    .enumerate()
                    .map(|(position, index)| glyph_at(position as f32 * 10., *index))
                    .collect(),
            );
            layout.width = px(indices.len() as f32 * 10.);
            layout.len = text.len();
            assert_eq!(
                layout.compute_wrap_boundaries(text, px(40.), None, &mut WrapScratch::default()),
                expected_boundaries
                    .into_iter()
                    .map(|glyph_ix| WrapBoundary {
                        run_ix: 0,
                        glyph_ix
                    })
                    .collect::<SmallVec<[WrapBoundary; 1]>>(),
                "{text:?}",
            );
        }
    }

    #[test]
    fn test_wrap_ignores_breaks_inside_shaped_clusters() {
        let text = "x a-bcde";
        let mut layout = make_layout(
            [0, 1, 2, 5, 6, 7]
                .into_iter()
                .map(|index| glyph_at(index as f32 * 10., index))
                .collect(),
        );
        layout.width = px(80.);
        layout.len = text.len();
        assert_eq!(
            layout
                .compute_wrap_boundaries(text, px(60.), None, &mut WrapScratch::default())
                .as_slice(),
            &[WrapBoundary {
                run_ix: 0,
                glyph_ix: 2
            }],
        );
    }

    #[test]
    fn test_force_width_latin_unchanged() {
        let cell_width = px(8.);
        let mut layout = make_layout(vec![glyph_at(0., 0), glyph_at(8., 1), glyph_at(16., 2)]);

        apply_force_width_to_layout(&mut layout, cell_width);

        let positions = glyph_x_positions(&layout);
        assert_eq!(positions, vec![0., 8., 16.]);
    }

    #[test]
    fn test_force_width_combining_marks_not_advanced() {
        let cell_width = px(8.);
        // Simulates Thai "กี" — base consonant at x=0, combining vowel also at x=0
        let mut layout = make_layout(vec![
            glyph_at(0., 0), // ก (base)
            glyph_at(0., 3), // ี (combining mark, same x)
        ]);

        apply_force_width_to_layout(&mut layout, cell_width);

        let positions = glyph_x_positions(&layout);
        assert_eq!(positions, vec![0., 0.]);
    }

    #[test]
    fn test_force_width_base_after_combining_mark() {
        let cell_width = px(8.);
        let mut layout = make_layout(vec![glyph_at(0., 0), glyph_at(0., 3), glyph_at(8., 6)]);

        apply_force_width_to_layout(&mut layout, cell_width);

        let positions = glyph_x_positions(&layout);
        assert_eq!(positions, vec![0., 0., 8.]);
    }

    #[test]
    fn test_force_width_multiple_combining_marks() {
        let cell_width = px(8.);
        // Simulates "ก้" — base + vowel + tone mark (two combining marks stacked)
        let mut layout = make_layout(vec![
            glyph_at(0., 0), // ก (base)
            glyph_at(0., 3), // vowel (combining)
            glyph_at(0., 6), // tone mark (combining)
            glyph_at(8., 9), // next base
        ]);

        apply_force_width_to_layout(&mut layout, cell_width);

        let positions = glyph_x_positions(&layout);
        assert_eq!(positions, vec![0., 0., 0., 8.]);
    }

    #[test]
    fn test_force_width_corrects_drifted_base_positions() {
        let cell_width = px(8.);
        // Font metrics don't perfectly match cell grid — glyphs drift >1px from cell boundary
        let mut layout = make_layout(vec![
            glyph_at(0.5, 0),  // within 1px tolerance, kept as-is
            glyph_at(10.2, 1), // >1px off from 8.0, corrected
            glyph_at(19.8, 2), // >1px off from 16.0, corrected
        ]);

        apply_force_width_to_layout(&mut layout, cell_width);

        let positions = glyph_x_positions(&layout);
        assert_eq!(positions, vec![0.5, 8., 16.]);
    }

    #[test]
    fn test_force_width_combining_mark_after_within_tolerance_base() {
        let cell_width = px(8.);
        // Base glyph is within 1px of grid so it keeps its shaped position.
        // The combining mark must align to the base's actual position, not the grid slot.
        let mut layout = make_layout(vec![glyph_at(0.5, 0), glyph_at(0.5, 3)]);

        apply_force_width_to_layout(&mut layout, cell_width);

        let positions = glyph_x_positions(&layout);
        assert_eq!(positions, vec![0.5, 0.5]);
    }

    #[test]
    fn test_wrap_ignores_the_sign_of_a_zero_wrap_width_in_the_cache() {
        let runs = [FontRun {
            len: 2,
            font_id: FontId(1),
        }];

        let cold_cache = LineLayoutCache::new(Arc::new(NoopTextSystem::new()), Arc::default());
        let cold = cold_cache.layout_wrapped_line("ab", px(0.), &runs, &[], Some(px(0.)), None);

        let warm_cache = LineLayoutCache::new(Arc::new(NoopTextSystem::new()), Arc::default());
        warm_cache.layout_wrapped_line("ab", px(0.), &runs, &[], Some(-px(0.)), None);
        let warm = warm_cache.layout_wrapped_line("ab", px(0.), &runs, &[], Some(px(0.)), None);

        assert_eq!(warm.wrap_boundaries, cold.wrap_boundaries);
    }

    #[test]
    fn test_wrap_cache_distinguishes_max_lines() {
        let text = "one two three four five six";
        let runs = [FontRun {
            len: text.len(),
            font_id: FontId(1),
        }];
        let cache = LineLayoutCache::new(Arc::new(NoopTextSystem::new()), Arc::default());

        let unclamped = cache.layout_wrapped_line(text, px(14.), &runs, &[], Some(px(50.)), None);
        assert!(unclamped.wrap_boundaries.len() > 1);

        let clamped = cache.layout_wrapped_line(text, px(14.), &runs, &[], Some(px(50.)), Some(1));
        assert!(clamped.wrap_boundaries.is_empty());
    }
}

// Astryx patch R38: letter spacing applied after shaping, as Chromium does.
#[cfg(test)]
mod letter_spacing_tests {
    use std::{
        cell::{Cell, RefCell},
        ops::Range,
        rc::Rc,
        sync::Arc,
    };

    // Not a glob: `std::borrow::Borrow` in scope would take the test macro's `RefCell::borrow`.
    use super::{
        LetterSpacingRun, LineLayout, ShapedGlyph, ShapedRun, WrapBoundary, apply_letter_spacing,
    };
    use crate::{
        Context, Font, FontId, GlyphId, InteractiveElement, IntoElement, NoopTextSystem,
        ParentElement, Pixels, Render, Styled, TestAppContext, TextAlign, TextRun, TextSystem,
        TruncateFrom, UnderlineStyle, Window, WindowTextSystem, canvas, div, font, point, px, size,
    };

    fn text_system() -> WindowTextSystem {
        WindowTextSystem::new(Arc::new(TextSystem::new(Arc::new(NoopTextSystem::new()))))
    }

    fn run(len: usize, spacing: f32) -> TextRun {
        TextRun {
            len,
            font: font("Spaced"),
            letter_spacing: px(spacing),
            ..Default::default()
        }
    }

    fn xs(layout: &LineLayout) -> Vec<f32> {
        layout
            .runs
            .iter()
            .flat_map(|run| &run.glyphs)
            .map(|glyph| f32::from(glyph.position.x))
            .collect()
    }

    fn spaced_by(plain: &LineLayout, shifts: &[f32]) -> Vec<f32> {
        xs(plain)
            .iter()
            .zip(shifts)
            .map(|(x, shift)| x + shift)
            .collect()
    }

    #[test]
    fn each_glyph_moves_by_the_spacing_of_the_clusters_before_it() {
        let text_system = text_system();
        let plain = text_system.layout_line("abc", px(10.), &[run(3, 0.)], None);
        let spaced = text_system.layout_line("abc", px(10.), &[run(3, 2.)], None);
        assert_eq!(xs(&spaced), spaced_by(&plain, &[0., 2., 4.]));
        // Chromium adds the spacing after the last character too.
        assert_eq!(spaced.width, plain.width + px(6.));

        // Each run spaces by its own value.
        let plain = text_system.layout_line("abcd", px(10.), &[run(4, 0.)], None);
        let spaced = text_system.layout_line("abcd", px(10.), &[run(2, 1.), run(2, 3.)], None);
        assert_eq!(xs(&spaced), spaced_by(&plain, &[0., 1., 2., 5.]));
        assert_eq!(spaced.width, plain.width + px(8.));
    }

    #[test]
    fn a_grapheme_cluster_takes_the_spacing_once() {
        let text_system = text_system();
        // An e with a combining acute accent, then an x: two clusters.
        let text = "e\u{301}x";
        let plain = text_system.layout_line(text, px(10.), &[run(text.len(), 0.)], None);
        let spaced = text_system.layout_line(text, px(10.), &[run(text.len(), 2.)], None);
        assert_eq!(xs(&spaced), spaced_by(&plain, &[0., 0., 2.]));
        assert_eq!(spaced.width, plain.width + px(4.));
    }

    #[test]
    fn invisible_characters_and_cursive_letters_take_none() {
        let text_system = text_system();
        // A zero-width space takes none, as Chromium's TreatAsZeroWidthSpace.
        let text = "a\u{200B}b";
        let plain = text_system.layout_line(text, px(10.), &[run(text.len(), 0.)], None);
        let spaced = text_system.layout_line(text, px(10.), &[run(text.len(), 2.)], None);
        assert_eq!(xs(&spaced), spaced_by(&plain, &[0., 2., 2.]));
        assert_eq!(spaced.width, plain.width + px(4.));

        // Arabic letters join, so they take none; the space between words still does.
        let text = "\u{627}\u{644} \u{628}";
        let plain = text_system.layout_line(text, px(10.), &[run(text.len(), 0.)], None);
        let spaced = text_system.layout_line(text, px(10.), &[run(text.len(), 2.)], None);
        assert_eq!(xs(&spaced), spaced_by(&plain, &[0., 0., 0., 2.]));
        assert_eq!(spaced.width, plain.width + px(2.));
    }

    fn glyph(x: f32, index: usize) -> ShapedGlyph {
        ShapedGlyph {
            id: GlyphId(1),
            position: point(px(x), px(0.)),
            index,
            is_emoji: false,
        }
    }

    fn layout(glyphs: Vec<ShapedGlyph>, width: f32, len: usize) -> LineLayout {
        LineLayout {
            font_size: px(10.),
            width: px(width),
            ascent: px(8.),
            descent: px(2.),
            runs: vec![ShapedRun {
                font_id: FontId(1),
                glyphs: crate::ShapedGlyphs::from_vec(glyphs),
            }],
            len,
        }
    }

    #[test]
    fn right_to_left_glyphs_space_in_visual_order() {
        // "abc" laid out right to left: c is leftmost.
        let mut line = layout(vec![glyph(0., 2), glyph(10., 1), glyph(20., 0)], 30., 3);
        let spacing = [LetterSpacingRun {
            len: 3,
            spacing: px(2.),
        }];
        apply_letter_spacing(&mut line, "abc", &spacing);
        assert_eq!(xs(&line), vec![0., 12., 24.]);
        assert_eq!(line.width, px(36.));
    }

    #[test]
    fn a_cluster_without_a_glyph_spaces_after_the_glyph_before_it() {
        // An "fi" ligature: one glyph for two clusters, then an x.
        let mut line = layout(vec![glyph(0., 0), glyph(10., 2)], 20., 3);
        let spacing = [LetterSpacingRun {
            len: 3,
            spacing: px(2.),
        }];
        apply_letter_spacing(&mut line, "fix", &spacing);
        assert_eq!(xs(&line), vec![0., 14.]);
        assert_eq!(line.width, px(26.));
    }

    #[test]
    fn spaced_text_wraps_by_its_spaced_width() {
        let text_system = text_system();
        let text = "aaaa bbbb";
        let shape = |spacing: f32| {
            text_system
                .shape_text(
                    text.into(),
                    px(10.),
                    &[run(text.len(), spacing)],
                    Some(px(60.)),
                    None,
                )
                .unwrap()
                .remove(0)
        };
        // Nine glyphs 6 px wide fit 60 px unspaced, not with 2 px after each.
        let plain = shape(0.);
        assert!(plain.layout.wrap_boundaries().is_empty());
        let spaced = shape(2.);
        assert_eq!(
            spaced.layout.wrap_boundaries(),
            &[WrapBoundary {
                run_ix: 0,
                glyph_ix: 5
            }]
        );
        assert_eq!(spaced.layout.unwrapped_layout.width, px(72.));
        assert_eq!(spaced.layout.size(px(20.)), size(px(60.), px(40.)));
        // The second line starts after the space's spacing, where b starts.
        assert_eq!(spaced.layout.unwrapped_layout.x_for_index(5), px(40.));
    }

    #[test]
    fn hit_testing_agrees_with_the_spaced_glyphs() {
        let text_system = text_system();
        // Glyphs 6 px wide, each followed by 4 px: a at 0, b at 10, c at 20, ending at 30.
        let line = text_system.layout_line("abc", px(10.), &[run(3, 4.)], None);
        assert_eq!(line.x_for_index(1), px(10.));
        assert_eq!(line.x_for_index(2), px(20.));
        assert_eq!(line.x_for_index(3), px(30.));
        // The spacing after a belongs to a.
        assert_eq!(line.index_for_x(px(8.)), Some(0));
        assert_eq!(line.index_for_x(px(10.)), Some(1));
        assert_eq!(line.index_for_x(px(29.)), Some(2));
        assert_eq!(line.index_for_x(px(30.)), None);
        assert_eq!(line.closest_index_for_x(px(6.)), 1);
        assert_eq!(line.closest_index_for_x(px(4.)), 0);
    }

    #[test]
    fn a_different_spacing_does_not_reuse_a_cached_layout() {
        let text_system = text_system();
        let two = text_system.layout_line("abc", px(10.), &[run(3, 2.)], None);
        let again = text_system.layout_line("abc", px(10.), &[run(3, 2.)], None);
        assert!(Arc::ptr_eq(&two, &again));
        let three = text_system.layout_line("abc", px(10.), &[run(3, 3.)], None);
        assert!(!Arc::ptr_eq(&two, &three));
        assert_eq!(three.width, two.width + px(3.));
        // No spacing shapes as before: one key whatever the runs say.
        let plain = text_system.layout_line("abc", px(10.), &[run(3, 0.)], None);
        let split = text_system.layout_line("abc", px(10.), &[run(1, 0.), run(2, 0.)], None);
        assert!(Arc::ptr_eq(&plain, &split));
        assert!(!Arc::ptr_eq(&plain, &two));

        let wrapped = |spacing: f32| {
            text_system
                .shape_text(
                    "abc".into(),
                    px(10.),
                    &[run(3, spacing)],
                    Some(px(100.)),
                    None,
                )
                .unwrap()
                .remove(0)
                .layout
        };
        let (wrapped_two, wrapped_three) = (wrapped(2.), wrapped(3.));
        assert!(!Arc::ptr_eq(&wrapped_two, &wrapped_three));
        assert_eq!(wrapped_three.width(), wrapped_two.width() + px(3.));
    }

    #[test]
    fn spaced_runs_shape_without_optional_ligatures() {
        let tags = |font: Font| font.features.tag_value_list().to_vec();
        assert_eq!(
            tags(font("Spaced").without_optional_ligatures()),
            vec![
                ("liga".to_string(), 0),
                ("clig".to_string(), 0),
                ("calt".to_string(), 0)
            ]
        );
        // A feature the font sets itself keeps its value.
        let mut contextual = font("Spaced");
        contextual.features = crate::FontFeatures(Arc::new(vec![("calt".into(), 1)]));
        assert_eq!(
            tags(contextual.without_optional_ligatures()),
            vec![
                ("calt".to_string(), 1),
                ("liga".to_string(), 0),
                ("clig".to_string(), 0)
            ]
        );
    }

    struct Labels(Rc<Cell<Option<Pixels>>>);

    impl Render for Labels {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let seen = self.0.clone();
            div()
                .flex()
                .text_size(px(20.))
                .letter_spacing_em(0.1)
                .child(
                    div()
                        .debug_selector(|| "plain".into())
                        .letter_spacing(px(0.))
                        .child("abc"),
                )
                .child(div().debug_selector(|| "spaced".into()).child("abc"))
                .child(
                    div().text_size(px(10.)).child(
                        canvas(
                            move |_, window, _| {
                                let style = window.text_style();
                                seen.set(Some(style.letter_spacing_in_pixels(window.rem_size())));
                            },
                            |_, _, _, _| {},
                        )
                        .size(px(1.)),
                    ),
                )
        }
    }

    #[crate::test]
    fn an_em_resolves_where_it_is_declared_and_text_measures_with_it(cx: &mut TestAppContext) {
        let seen = Rc::new(Cell::new(None::<Pixels>));
        let labels = Labels(seen.clone());
        let (_, cx): (_, &mut crate::VisualTestContext) = cx.add_window_view(move |_, _| labels);
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        // 0.1em of the 20 px font where it is declared; a 10 px child keeps 2 px, as CSS's
        // computed value is.
        assert_eq!(seen.get(), Some(px(2.)));
        let plain = cx.debug_bounds("plain").unwrap();
        let spaced = cx.debug_bounds("spaced").unwrap();
        assert_eq!(plain.size.width, px(36.));
        assert_eq!(spaced.size.width, px(42.));
    }

    struct Underlined(Rc<RefCell<Vec<(Range<usize>, f32, f32)>>>);

    impl Render for Underlined {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let underlines = self.0.clone();
            canvas(
                |_, _, _| {},
                move |bounds, _, window, cx| {
                    let underline = Some(UnderlineStyle {
                        thickness: px(1.),
                        ..Default::default()
                    });
                    let underlined = TextRun {
                        underline,
                        ..run(2, 2.)
                    };
                    let runs = [underlined.clone(), run(2, 2.), underlined];
                    let line =
                        window
                            .text_system()
                            .shape_line("abcdef".into(), px(10.), &runs, None);
                    line.paint_with_underline_handler(
                        bounds.origin,
                        px(20.),
                        TextAlign::Left,
                        None,
                        window,
                        cx,
                        |range, origin, width, _, _| {
                            let x = f32::from(origin.x - bounds.origin.x);
                            underlines.borrow_mut().push((range, x, f32::from(width)));
                        },
                    )
                    .unwrap();
                },
            )
            .size_full()
        }
    }

    #[crate::test]
    fn an_underline_covers_the_spacing_of_its_letters(cx: &mut TestAppContext) {
        let underlines = Rc::new(RefCell::new(Vec::new()));
        let view = Underlined(underlines.clone());
        let (_, cx): (_, &mut crate::VisualTestContext) = cx.add_window_view(move |_, _| view);
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        // Each letter is 6 px with 2 px after it: "ab" spans 0 to 16, where c starts, and
        // "ef" runs to the line's end, its last spacing included.
        assert_eq!(
            underlines.borrow()[..2],
            [(0..2, 0., 16.), (4..6, 32., 16.)]
        );
    }

    #[test]
    fn truncation_counts_the_spacing() {
        let text_system = Arc::new(TextSystem::new(Arc::new(NoopTextSystem::new())));
        let truncate = |spacing: f32| {
            let mut wrapper = text_system.line_wrapper(font("Spaced"), px(10.));
            wrapper.set_letter_spacing(px(spacing));
            let runs = [run(8, spacing)];
            let (text, _) =
                wrapper.truncate_line("abcdefgh".into(), px(40.), "…", &runs, TruncateFrom::End);
            text
        };
        // Glyphs 6 px wide: five and the ellipsis fit 40 px unspaced, three with 2 px after
        // each (four clusters of 8 px).
        assert_eq!(truncate(0.), "abcde…");
        assert_eq!(truncate(2.), "abc…");
    }
}
