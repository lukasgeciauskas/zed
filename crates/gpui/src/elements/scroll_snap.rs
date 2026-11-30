//! CSS scroll snap (Astryx patch R42): where a scroll comes to rest.
//!
//! A port of Chromium's snap selection: `cc/input/scroll_snap_data.cc`,
//! `cc/input/snap_selection_strategy.cc` and `cc/input/scroll_utils.cc` (Copyright The
//! Chromium Authors, BSD-3-Clause), at Chromium's main branch of 2026-11. Each type and
//! function keeps its Chromium counterpart's name in its comment and its logic step for
//! step; the `pair` axis value, the browser controls' snapport adjustment and `:target`
//! are left out, as GPUI has neither of the last two.
//!
//! Positions here are scroll positions as browsers keep them: 0 at the start of each axis,
//! growing toward its end. GPUI's scroll offsets are their negation.

use crate::{Point, ScrollSnapAxis, ScrollSnapStop, ScrollSnapStrictness, Size, SnapAlign, point};

/// `gfx::RectF`, in the snap container's coordinates.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct SnapRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl SnapRect {
    pub fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    fn right(&self) -> f32 {
        self.x + self.width
    }

    fn bottom(&self) -> f32 {
        self.y + self.height
    }

    fn center(&self) -> Point<f32> {
        point(self.x + self.width / 2., self.y + self.height / 2.)
    }

    fn range(&self, axis: SearchAxis) -> Range {
        match axis {
            SearchAxis::X => Range::new(self.x, self.right()),
            SearchAxis::Y => Range::new(self.y, self.bottom()),
        }
    }

    /// `gfx::RectF::Union`.
    fn union(&self, other: &SnapRect) -> SnapRect {
        if self.width <= 0. || self.height <= 0. {
            return *other;
        }
        if other.width <= 0. || other.height <= 0. {
            return *self;
        }
        let x = self.x.min(other.x);
        let y = self.y.min(other.y);
        let right = self.right().max(other.right());
        let bottom = self.bottom().max(other.bottom());
        SnapRect::new(x, y, right - x, bottom - y)
    }
}

/// `gfx::RectF` built from GPUI bounds.
impl From<crate::Bounds<crate::Pixels>> for SnapRect {
    fn from(bounds: crate::Bounds<crate::Pixels>) -> Self {
        SnapRect::new(
            f32::from(bounds.origin.x),
            f32::from(bounds.origin.y),
            f32::from(bounds.size.width),
            f32::from(bounds.size.height),
        )
    }
}

/// `gfx::RangeF`: a half-open range that may run backwards.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Range {
    pub start: f32,
    pub end: f32,
}

impl Range {
    const INVALID: Range = Range {
        start: f32::MAX,
        end: f32::MAX,
    };

    pub fn new(start: f32, end: f32) -> Self {
        Self { start, end }
    }

    fn at(position: f32) -> Self {
        Self::new(position, position)
    }

    /// `RangeF::ClosedRange`: the max is excluded, so it moves to the next float.
    fn closed(start: f32, end: f32) -> Self {
        if start <= end {
            Self::new(start, end.next_up())
        } else {
            Self::new(start.next_up(), end)
        }
    }

    fn is_valid(&self) -> bool {
        *self != Self::INVALID
    }

    fn is_reversed(&self) -> bool {
        self.start > self.end
    }

    fn is_empty(&self) -> bool {
        self.start == self.end
    }

    fn min(&self) -> f32 {
        self.start.min(self.end)
    }

    fn max(&self) -> f32 {
        self.start.max(self.end)
    }

    fn is_bounded_by(&self, range: &Range) -> bool {
        self.is_valid()
            && range.is_valid()
            && self.min() >= range.min()
            && self.max() <= range.max()
    }

    fn contains(&self, range: &Range) -> bool {
        range.is_bounded_by(self)
            && (range.max() != self.max() || range.is_empty() == self.is_empty())
    }

    fn intersect(&self, range: &Range) -> Range {
        let min = self.min().max(range.min());
        let max = self.max().min(range.max());
        if min < max || self.contains(range) || range.contains(self) {
            Range::new(min, max)
        } else {
            Range::INVALID
        }
    }

    fn intersects(&self, range: &Range) -> bool {
        self.intersect(range).is_valid()
    }
}

/// `cc::SearchAxis`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SearchAxis {
    X,
    Y,
}

impl SearchAxis {
    fn cross(self) -> SearchAxis {
        match self {
            SearchAxis::X => SearchAxis::Y,
            SearchAxis::Y => SearchAxis::X,
        }
    }
}

fn along(p: Point<f32>, axis: SearchAxis) -> f32 {
    match axis {
        SearchAxis::X => p.x,
        SearchAxis::Y => p.y,
    }
}

/// `cc::SnapAreaData`: one snap area, in its container's coordinates as if it were
/// scrolled to its start. `align` is physical: `x` horizontal, `y` vertical.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SnapArea {
    pub align: Point<SnapAlign>,
    pub rect: SnapRect,
    pub stop: ScrollSnapStop,
    pub focus_within: bool,
    /// Which element made it: its global id's hash, or its place in tree order.
    pub id: u64,
    /// How far back in the list its nearest snap area ancestor is; 0 for none.
    pub parent_offset: usize,
}

impl SnapArea {
    fn align_on(&self, axis: SearchAxis) -> SnapAlign {
        match axis {
            SearchAxis::X => self.align.x,
            SearchAxis::Y => self.align.y,
        }
    }
}

/// `cc::TargetSnapAreaElementIds`: what a container is snapped to on each axis.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct SnapTargets {
    pub x: Option<u64>,
    pub y: Option<u64>,
}

/// `cc::SnapPositionData::Type`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SnapKind {
    None,
    Aligned,
    Covered,
}

/// `cc::SnapPositionData`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SnapPosition {
    pub kind: SnapKind,
    pub position: Point<f32>,
    pub targets: SnapTargets,
    pub covered_x: Option<Range>,
    pub covered_y: Option<Range>,
    pub is_extremity: bool,
}

/// `cc::DirectionStrategy::StepPreference`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StepPreference {
    Direction,
    Distance,
}

/// `cc::SnapSelectionStrategy` with its two kinds, `EndPositionStrategy` and
/// `DirectionStrategy`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum SnapStrategy {
    EndPosition {
        current: Point<f32>,
        scrolled_x: bool,
        scrolled_y: bool,
        prioritize_targets: bool,
    },
    Direction {
        current: Point<f32>,
        step: Point<f32>,
        preference: StepPreference,
        min_displacement: Point<f32>,
        max_displacement: Point<f32>,
        require_snap_stop: bool,
        fractional: bool,
    },
}

/// Chromium's `kMinFractionToStepWhenSnapPaging`.
const MIN_FRACTION_TO_STEP_WHEN_SNAP_PAGING: f32 = 0.4;
/// Chromium's `kMinFractionToStepWhenPaging`.
pub(crate) const MIN_FRACTION_TO_STEP_WHEN_PAGING: f32 = 0.875;
/// Chromium's `kMaxOverlapBetweenPages`: 40 on macOS, unbounded elsewhere.
const MAX_OVERLAP_BETWEEN_PAGES: i64 = if cfg!(target_os = "macos") {
    40
} else {
    i32::MAX as i64
};
/// Chromium's `kPixelsPerLineStep`: how far an arrow key scrolls.
pub(crate) const PIXELS_PER_LINE_STEP: f32 = 40.;

/// `ScrollUtils::CalculatePageStep`: how far a page key scrolls a box this long.
pub(crate) fn page_step(length: f32) -> f32 {
    let length = length.round() as i64;
    let min_page_step = (length as f32 * MIN_FRACTION_TO_STEP_WHEN_PAGING) as i64;
    let page_step = min_page_step.max(length - MAX_OVERLAP_BETWEEN_PAGES);
    page_step.max(1) as f32
}

/// `ScrollUtils::CalculateMinPageSnap`.
fn min_page_snap(length: f32) -> f32 {
    let length = length.round() as i64;
    ((length as f32 * MIN_FRACTION_TO_STEP_WHEN_SNAP_PAGING) as i64).max(1) as f32
}

/// `ScrollUtils::CalculateMaxPageSnap`.
fn max_page_snap(length: f32) -> f32 {
    (length.round() as i64).max(1) as f32
}

impl SnapStrategy {
    /// `CreateForEndPosition`: a scroll to a position, such as a drag released without
    /// momentum, the scrollbar's thumb, `scrollTo` or Home and End.
    pub fn end_position(current: Point<f32>, scrolled_x: bool, scrolled_y: bool) -> Self {
        SnapStrategy::EndPosition {
            current,
            scrolled_x,
            scrolled_y,
            prioritize_targets: false,
        }
    }

    /// `CreateForDirection`: a small step in a direction, such as an arrow key or a wheel's
    /// notch; it stops at the first snap position that way.
    pub fn direction(current: Point<f32>, step: Point<f32>, fractional: bool) -> Self {
        Self::direction_filtered(current, step, fractional, false)
    }

    fn direction_filtered(
        current: Point<f32>,
        step: Point<f32>,
        fractional: bool,
        require_snap_stop: bool,
    ) -> Self {
        SnapStrategy::Direction {
            current,
            step,
            preference: StepPreference::Direction,
            min_displacement: point(0., 0.),
            max_displacement: point(0., 0.),
            require_snap_stop,
            fractional,
        }
    }

    /// `CreateForDisplacement`: a large move in a direction, such as a fling or
    /// `scrollBy`; it prefers the snap position nearest where the move would end.
    pub fn displacement(current: Point<f32>, displacement: Point<f32>, fractional: bool) -> Self {
        SnapStrategy::Direction {
            current,
            step: displacement,
            preference: StepPreference::Distance,
            min_displacement: point(0., 0.),
            max_displacement: point(f32::MAX, f32::MAX),
            require_snap_stop: false,
            fractional,
        }
    }

    /// `CreateForPageScroll`: a page key, or a press on the scrollbar's track. `direction`
    /// is -1, 0 or 1 on each axis.
    pub fn page_scroll(
        current: Point<f32>,
        direction: Point<f32>,
        page_size: Size<f32>,
        fractional: bool,
    ) -> Self {
        let displacement = point(
            direction.x * page_step(page_size.width),
            direction.y * page_step(page_size.height),
        );
        let min_displacement = point(
            direction.x * min_page_snap(page_size.width),
            direction.y * min_page_snap(page_size.height),
        );
        let mut max_displacement = point(
            direction.x * max_page_snap(page_size.width),
            direction.y * max_page_snap(page_size.height),
        );
        if direction.x == 0. {
            max_displacement.x = f32::MAX;
        }
        if direction.y == 0. {
            max_displacement.y = f32::MAX;
        }
        SnapStrategy::Direction {
            current,
            step: displacement,
            preference: StepPreference::Distance,
            min_displacement,
            max_displacement,
            require_snap_stop: false,
            fractional,
        }
    }

    /// `CreateForTargetElement`: after layout, back to what the container was snapped to.
    pub fn target_element(current: Point<f32>) -> Self {
        SnapStrategy::EndPosition {
            current,
            scrolled_x: true,
            scrolled_y: true,
            prioritize_targets: true,
        }
    }

    pub fn current(&self) -> Point<f32> {
        match *self {
            SnapStrategy::EndPosition { current, .. } | SnapStrategy::Direction { current, .. } => {
                current
            }
        }
    }

    fn should_snap_on(&self, axis: SearchAxis) -> bool {
        match *self {
            SnapStrategy::EndPosition {
                scrolled_x,
                scrolled_y,
                ..
            } => match axis {
                SearchAxis::X => scrolled_x,
                SearchAxis::Y => scrolled_y,
            },
            SnapStrategy::Direction { step, .. } => along(step, axis) != 0.,
        }
    }

    pub fn should_snap_on_x(&self) -> bool {
        self.should_snap_on(SearchAxis::X)
    }

    pub fn should_snap_on_y(&self) -> bool {
        self.should_snap_on(SearchAxis::Y)
    }

    fn intended_position(&self) -> Point<f32> {
        match *self {
            SnapStrategy::EndPosition { current, .. } => current,
            SnapStrategy::Direction { current, step, .. } => current + step,
        }
    }

    fn base_position(&self) -> Point<f32> {
        match *self {
            SnapStrategy::EndPosition { current, .. } => current,
            SnapStrategy::Direction {
                current,
                step,
                preference,
                ..
            } => match preference {
                StepPreference::Direction => current,
                StepPreference::Distance => current + step,
            },
        }
    }

    fn is_preferred_snap_position(&self, axis: SearchAxis, position: f32) -> bool {
        match *self {
            SnapStrategy::EndPosition { .. } => true,
            SnapStrategy::Direction {
                current,
                min_displacement,
                max_displacement,
                ..
            } => {
                let delta = (position - along(current, axis)).abs();
                delta >= along(min_displacement, axis).abs()
                    && delta <= along(max_displacement, axis).abs()
            }
        }
    }

    fn is_valid_snap_position(&self, axis: SearchAxis, position: f32) -> bool {
        match *self {
            SnapStrategy::EndPosition { .. } => self.should_snap_on(axis),
            SnapStrategy::Direction {
                current,
                step,
                fractional,
                ..
            } => {
                // Without fractional offsets, a position within 1 of the current one counts
                // as the current one.
                let mut delta = position - along(current, axis);
                if !fractional {
                    delta = if delta > 0. {
                        delta.floor()
                    } else {
                        delta.ceil()
                    };
                }
                let step = along(step, axis);
                (step > 0. && delta > 0.) || (step < 0. && delta < 0.)
            }
        }
    }

    fn is_valid_snap_area(&self, axis: SearchAxis, area: &SnapArea) -> bool {
        let aligned = area.align_on(axis) != SnapAlign::None;
        match *self {
            SnapStrategy::EndPosition { .. } => aligned,
            SnapStrategy::Direction {
                require_snap_stop, ..
            } => aligned && (!require_snap_stop || area.stop == ScrollSnapStop::Always),
        }
    }

    fn has_intended_direction(&self) -> bool {
        matches!(self, SnapStrategy::Direction { .. })
    }

    fn should_respect_snap_stop(&self) -> bool {
        matches!(self, SnapStrategy::Direction { .. })
    }

    fn should_prioritize_snap_targets(&self) -> bool {
        matches!(
            self,
            SnapStrategy::EndPosition {
                prioritize_targets: true,
                ..
            }
        )
    }

    fn using_fractional_offsets(&self) -> bool {
        match *self {
            SnapStrategy::EndPosition { .. } => false,
            SnapStrategy::Direction { fractional, .. } => fractional,
        }
    }

    /// `PickBestResult`.
    fn pick_best_result(
        &self,
        closest: Option<SearchResult>,
        covering: Option<SearchResult>,
    ) -> Option<SearchResult> {
        match *self {
            SnapStrategy::EndPosition { .. } => covering.or(closest),
            SnapStrategy::Direction {
                step, preference, ..
            } => {
                let (Some(closest), Some(covering)) = (closest, covering) else {
                    return closest.or(covering);
                };
                // The same area: covering keeps the intended position best.
                if covering.area == closest.area {
                    return Some(covering);
                }
                // Only a direction: the nearer snap position.
                if preference == StepPreference::Direction {
                    if (step.x > 0. || step.y > 0.) && closest.snap_offset < covering.snap_offset {
                        return Some(closest);
                    }
                    if (step.x < 0. || step.y < 0.) && closest.snap_offset > covering.snap_offset {
                        return Some(closest);
                    }
                }
                Some(covering)
            }
        }
    }
}

/// `cc::SnapSearchResult`: one area's snap offset on one axis, with what it needs to
/// stay visible on the other.
#[derive(Clone, Copy, Debug)]
struct SearchResult {
    snap_offset: f32,
    area: Option<usize>,
    covered_range: Option<Range>,
    axis: SearchAxis,
    snapport_visible_range: Range,
    snapport_max_visible: f32,
    rect: Option<SnapRect>,
    /// `SnapSearchResultAlternative`: an area aligned with this one on this axis that
    /// snaps on both, and its offset on the other.
    alternative: Option<(usize, f32)>,
}

impl SearchResult {
    fn new(
        snap_offset: f32,
        axis: SearchAxis,
        snapport_visible_range: Range,
        snapport_max_visible: f32,
    ) -> Self {
        Self {
            snap_offset,
            area: None,
            covered_range: None,
            axis,
            snapport_visible_range,
            snapport_max_visible,
            rect: None,
            alternative: None,
        }
    }

    fn clip(&mut self, max_snap: f32) {
        self.snap_offset = self.snap_offset.clamp(0., max_snap.max(0.));
    }

    fn union(&mut self, other: &SearchResult) {
        if let (Some(rect), Some(other)) = (self.rect, other.rect) {
            self.rect = Some(rect.union(&other));
        }
    }

    /// The scroll positions on the other axis at which the area intersects the snapport.
    fn visible_range(&self) -> Range {
        let Some(rect) = self.rect else {
            return Range::new(0., self.snapport_max_visible);
        };
        let cross = rect.range(self.axis.cross());
        Range::closed(
            cross.start - self.snapport_visible_range.end,
            cross.end - self.snapport_visible_range.start,
        )
        .intersect(&Range::closed(0., self.snapport_max_visible))
    }
}

fn is_mutual_visible(a: &SearchResult, b: &SearchResult) -> bool {
    Range::at(b.snap_offset).is_bounded_by(&a.visible_range())
        && Range::at(a.snap_offset).is_bounded_by(&b.visible_range())
}

/// `DistanceFromCorridor`.
fn distance_from_corridor(dx: f32, dy: f32, area: &SnapRect) -> Point<f32> {
    let x = if dx < 0. {
        -dx
    } else if dx > area.width {
        dx - area.width
    } else {
        0.
    };
    let y = if dy < 0. {
        -dy
    } else if dy > area.height {
        dy - area.height
    } else {
        0.
    };
    point(x, y)
}

/// `CanCoverSnapportOnAxis`.
fn can_cover_snapport_on_axis(axis: SearchAxis, container: &SnapRect, area: &SnapRect) -> bool {
    match axis {
        SearchAxis::Y => area.height >= container.height,
        SearchAxis::X => area.width >= container.width,
    }
}

/// `CalculateCoveredRange`.
fn covered_range(axis: SearchAxis, snapport: &SnapRect, area: &SnapRect) -> Option<Range> {
    match axis {
        SearchAxis::X if area.width > snapport.width => Some(Range::new(
            area.x - snapport.x,
            area.right() - snapport.right(),
        )),
        SearchAxis::Y if area.height > snapport.height => Some(Range::new(
            area.y - snapport.y,
            area.bottom() - snapport.bottom(),
        )),
        _ => None,
    }
}

fn update_min_max(offset: f32, min: &mut Option<f32>, max: &mut Option<f32>) {
    if min.is_none_or(|min| offset < min) {
        *min = Some(offset);
    }
    if max.is_none_or(|max| offset > max) {
        *max = Some(offset);
    }
}

/// `SearchResultForDodgingRange`.
#[allow(clippy::too_many_arguments)]
fn search_result_for_dodging_range(
    area_range: Range,
    dodging_range: Range,
    aligned_candidate: &SearchResult,
    preferred_offset: f32,
    scroll_padding: f32,
    snapport_size: f32,
    alignment: SnapAlign,
) -> Option<SearchResult> {
    if dodging_range.is_empty() || dodging_range.is_reversed() {
        return None;
    }
    let mut result = *aligned_candidate;
    let min_offset = dodging_range.start - scroll_padding;
    let max_offset = dodging_range.end - scroll_padding - snapport_size;
    if max_offset > min_offset {
        result.snap_offset = preferred_offset.clamp(min_offset, max_offset);
        result.covered_range = Some(Range::new(min_offset, max_offset));
        return Some(result);
    }
    // The snapport doesn't fit in the dodging range, but the content there stays
    // reachable: apply the area's alignment.
    let offset = match alignment {
        SnapAlign::Start => min_offset,
        SnapAlign::Center => (min_offset + max_offset) / 2.,
        SnapAlign::End => max_offset,
        SnapAlign::None => return None,
    };
    let min_offset = area_range.start - scroll_padding;
    let max_offset = area_range.end - scroll_padding - snapport_size;
    if max_offset < min_offset {
        return None;
    }
    result.snap_offset = offset.clamp(min_offset, max_offset);
    Some(result)
}

/// `cc::SnapContainerData`: a scroll container that snaps, and its snap areas.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SnapContainer {
    pub axis: ScrollSnapAxis,
    pub strictness: ScrollSnapStrictness,
    /// The snapport: the container's padding box, less its scroll padding.
    rect: SnapRect,
    /// The largest scroll position on each axis.
    max_position: Point<f32>,
    /// A snap position counts only within this distance of where the scroll ends.
    proximity_range: Point<f32>,
    areas: Vec<SnapArea>,
    targets: SnapTargets,
    min_snap_x: Option<f32>,
    max_snap_x: Option<f32>,
    min_snap_y: Option<f32>,
    max_snap_y: Option<f32>,
}

/// Blink's `kProximityRatio`: a proximity container snaps within a third of its snapport.
const PROXIMITY_RATIO: f32 = 1. / 3.;
/// `kSnappedToTolerance`.
const SNAPPED_TO_TOLERANCE: f32 = 1.;

impl SnapContainer {
    /// A container with no areas yet, as Blink's `SnapCoordinator` builds one: a proximity
    /// container's range is a third of its snapport.
    pub fn new(
        axis: ScrollSnapAxis,
        strictness: ScrollSnapStrictness,
        rect: SnapRect,
        max_position: Point<f32>,
    ) -> Self {
        let proximity_range = match strictness {
            ScrollSnapStrictness::Mandatory => point(f32::MAX, f32::MAX),
            ScrollSnapStrictness::Proximity => {
                point(rect.width * PROXIMITY_RATIO, rect.height * PROXIMITY_RATIO)
            }
        };
        Self {
            axis,
            strictness,
            rect,
            max_position,
            proximity_range,
            areas: Vec::new(),
            targets: SnapTargets::default(),
            min_snap_x: None,
            max_snap_x: None,
            min_snap_y: None,
            max_snap_y: None,
        }
    }

    pub fn targets(&self) -> SnapTargets {
        self.targets
    }

    /// Keeps `targets` on the axes whose areas are still here, as Blink carries them from
    /// the last layout's container to the new one.
    pub fn carry_targets(&mut self, targets: SnapTargets) {
        let has = |id: Option<u64>| id.filter(|id| self.areas.iter().any(|area| area.id == *id));
        self.targets = SnapTargets {
            x: has(targets.x),
            y: has(targets.y),
        };
    }

    pub fn set_targets(&mut self, targets: SnapTargets) {
        self.targets = targets;
    }

    pub fn areas(&self) -> &[SnapArea] {
        &self.areas
    }

    #[cfg(test)]
    fn set_proximity_range(&mut self, range: Point<f32>) {
        self.proximity_range = range;
    }

    #[cfg(test)]
    fn set_strictness(&mut self, strictness: ScrollSnapStrictness) {
        self.strictness = strictness;
    }

    /// `AddSnapAreaData`.
    pub fn add_area(&mut self, area: SnapArea) {
        self.areas.push(area);
        let rect = self.rect;
        for axis in [SearchAxis::X, SearchAxis::Y] {
            if area.align_on(axis) == SnapAlign::None {
                continue;
            }
            let result = self.search_result(axis, self.areas.len() - 1, 0., true);
            let (min, max) = match axis {
                SearchAxis::X => (&mut self.min_snap_x, &mut self.max_snap_x),
                SearchAxis::Y => (&mut self.min_snap_y, &mut self.max_snap_y),
            };
            if let Some(covered) = covered_range(axis, &rect, &area.rect) {
                update_min_max(covered.start, min, max);
                update_min_max(covered.end, min, max);
            } else {
                update_min_max(result.snap_offset, min, max);
            }
        }
    }

    fn snaps_on(&self, axis: SearchAxis) -> bool {
        matches!(
            (self.axis, axis),
            (ScrollSnapAxis::Both, _)
                | (ScrollSnapAxis::X, SearchAxis::X)
                | (ScrollSnapAxis::Y, SearchAxis::Y)
        )
    }

    fn proximity(&self, axis: SearchAxis) -> f32 {
        along(self.proximity_range, axis)
    }

    /// `FindSnapPosition`: where `strategy`'s scroll should come to rest.
    pub fn find_snap_position(&self, strategy: &SnapStrategy) -> SnapPosition {
        let mut result = SnapPosition {
            kind: SnapKind::None,
            position: point(0., 0.),
            targets: SnapTargets::default(),
            covered_x: None,
            covered_y: None,
            is_extremity: false,
        };
        if self.axis == ScrollSnapAxis::None {
            return result;
        }
        let base_position = strategy.base_position();
        let should_snap_on_x = strategy.should_snap_on_x() && self.snaps_on(SearchAxis::X);
        let should_snap_on_y = strategy.should_snap_on_y() && self.snaps_on(SearchAxis::Y);
        if !should_snap_on_x && !should_snap_on_y {
            // Keep the target on any axis this container snaps on.
            match self.axis {
                ScrollSnapAxis::Y => result.targets.y = self.targets.y,
                ScrollSnapAxis::X => result.targets.x = self.targets.x,
                _ => result.targets = self.targets,
            }
            return result;
        }
        let prioritize_x = strategy.should_prioritize_snap_targets() && self.targets.x.is_some();
        let prioritize_y = strategy.should_prioritize_snap_targets() && self.targets.y.is_some();

        let mut selected_x = None;
        let mut selected_y = None;
        if should_snap_on_x {
            let initial_y = SearchResult::new(
                base_position.y.clamp(0., self.max_position.y.max(0.)),
                SearchAxis::Y,
                Range::new(self.rect.x, self.rect.right()),
                self.max_position.x,
            );
            if prioritize_x {
                selected_x = self.target_area_search_result(strategy, SearchAxis::X, &initial_y);
            }
            if selected_x.is_none() {
                selected_x = self.find_closest_valid_area(SearchAxis::X, strategy, &initial_y);
            }
        }
        if should_snap_on_y {
            let initial_x = SearchResult::new(
                base_position.x.clamp(0., self.max_position.x.max(0.)),
                SearchAxis::X,
                Range::new(self.rect.y, self.rect.bottom()),
                self.max_position.y,
            );
            if prioritize_y {
                selected_y = self.target_area_search_result(strategy, SearchAxis::Y, &initial_x);
            }
            if selected_y.is_none() {
                selected_y = self.find_closest_valid_area(SearchAxis::Y, strategy, &initial_x);
            }
        }

        if selected_x.is_none() && selected_y.is_none() {
            // Searching each axis alone misses positions off screen on both axes.
            if should_snap_on_x
                && should_snap_on_y
                && !strategy.should_respect_snap_stop()
                && self.find_snap_position_for_mutual_snap(strategy, &mut result)
            {
                result.kind = SnapKind::Aligned;
            }
            return result;
        }

        // Snapping on both axes, the targets must be mutually visible.
        if should_snap_on_x
            && should_snap_on_y
            && !matches!((&selected_x, &selected_y), (Some(x), Some(y)) if is_mutual_visible(x, y))
        {
            let follow_x = match (&selected_x, &selected_y) {
                (Some(x), Some(y)) => self.follow_x_for_mutual_visibility(strategy, x, y),
                (None, Some(_)) => false,
                _ => true,
            };
            if follow_x {
                if let Some(x) = selected_x {
                    selected_y = self.find_closest_valid_area(SearchAxis::Y, strategy, &x);
                }
            } else if let Some(y) = selected_y {
                selected_x = self.find_closest_valid_area(SearchAxis::X, strategy, &y);
            }
        }

        // An alternative is the better pick when it is aligned on the other axis too.
        if let Some(y) = selected_y.as_mut()
            && y.alternative.is_some()
        {
            self.select_alternative(
                y,
                selected_x.as_ref(),
                strategy.current().x,
                self.max_position.x,
            );
        }
        if let Some(x) = selected_x.as_mut()
            && x.alternative.is_some()
        {
            self.select_alternative(
                x,
                selected_y.as_ref(),
                strategy.current().y,
                self.max_position.y,
            );
        }

        result.kind = SnapKind::Aligned;
        result.position = strategy.current();
        // Keep what this container is snapped to on an axis this search found nothing
        // on, if that area is still here.
        for area in &self.areas {
            if Some(area.id) == self.targets.x {
                result.targets.x = self.targets.x;
            }
            if Some(area.id) == self.targets.y {
                result.targets.y = self.targets.y;
            }
        }

        let direction = if strategy.has_intended_direction() {
            strategy.intended_position() - strategy.current()
        } else {
            point(0., 0.)
        };

        if let Some(x) = selected_x {
            result.position.x = x.snap_offset;
            result.targets.x = x.area.map(|index| self.areas[index].id);
            result.covered_x = x.covered_range;
            if self.is_extremity(&x, direction.x, self.min_snap_x, self.max_snap_x) {
                result.is_extremity = true;
            }
        }
        if let Some(y) = selected_y {
            result.position.y = y.snap_offset;
            result.targets.y = y.area.map(|index| self.areas[index].id);
            result.covered_y = y.covered_range;
            if self.is_extremity(&y, direction.y, self.min_snap_y, self.max_snap_y) {
                result.is_extremity = true;
            }
        }
        // Covered when an axis snaps inside a covered range and neither needs an aligned
        // adjustment.
        let x_covered_or_unchanged = selected_x.is_none() || result.covered_x.is_some();
        let y_covered_or_unchanged = selected_y.is_none() || result.covered_y.is_some();
        if (result.covered_x.is_some() || result.covered_y.is_some())
            && x_covered_or_unchanged
            && y_covered_or_unchanged
        {
            result.kind = SnapKind::Covered;
        }
        result
    }

    /// Whether a directional scroll heads for the first or last snap position that way,
    /// one that is not `scroll-snap-stop: always`.
    fn is_extremity(
        &self,
        selected: &SearchResult,
        direction: f32,
        min: Option<f32>,
        max: Option<f32>,
    ) -> bool {
        let Some(area) = selected.area else {
            return false;
        };
        if self.areas[area].stop == ScrollSnapStop::Always {
            return false;
        }
        let toward_max = direction > 0.
            && max.is_some_and(|max| {
                selected.snap_offset == max
                    || selected.covered_range.is_some_and(|range| range.end == max)
            });
        let toward_min = direction < 0.
            && min.is_some_and(|min| {
                selected.snap_offset == min
                    || selected
                        .covered_range
                        .is_some_and(|range| range.start == min)
            });
        toward_max || toward_min
    }

    /// `FindSnapPositionForMutualSnap`: one area for both axes, outside the corridors.
    fn find_snap_position_for_mutual_snap(
        &self,
        strategy: &SnapStrategy,
        result: &mut SnapPosition,
    ) -> bool {
        let mut found = false;
        let mut smallest = point(f32::MAX, f32::MAX);
        for index in 0..self.areas.len() {
            let area = &self.areas[index];
            if !strategy.is_valid_snap_area(SearchAxis::X, area)
                || !strategy.is_valid_snap_area(SearchAxis::Y, area)
            {
                continue;
            }
            let x = self.search_result(SearchAxis::X, index, strategy.intended_position().x, true);
            let dx = x.snap_offset - strategy.current().x;
            if dx.abs() > self.proximity_range.x {
                continue;
            }
            let y = self.search_result(SearchAxis::Y, index, strategy.intended_position().y, true);
            let dy = y.snap_offset - strategy.current().y;
            if dy.abs() > self.proximity_range.y {
                continue;
            }
            // Least block scrolling first, then least inline scrolling.
            let distance = distance_from_corridor(dx, dy, &self.rect);
            if distance.y < smallest.y || (distance.y == smallest.y && distance.x < smallest.x) {
                smallest = distance;
                result.position = point(x.snap_offset, y.snap_offset);
                result.targets.x = x.area.map(|index| self.areas[index].id);
                result.targets.y = y.area.map(|index| self.areas[index].id);
                found = true;
            }
        }
        found
    }

    /// `GetTargetSnapAreaSearchResult`.
    fn target_area_search_result(
        &self,
        strategy: &SnapStrategy,
        axis: SearchAxis,
        cross: &SearchResult,
    ) -> Option<SearchResult> {
        let target = match axis {
            SearchAxis::X => self.targets.x,
            SearchAxis::Y => self.targets.y,
        }?;
        let index = self
            .areas
            .iter()
            .position(|area| area.id == target && strategy.is_valid_snap_area(axis, area))?;
        let area = &self.areas[index];
        let intended = along(strategy.intended_position(), axis);
        let aligned = self.search_result(axis, index, intended, true);
        if can_cover_snapport_on_axis(axis, &self.rect, &area.rect) {
            // After layout, an area larger than the snapport may hold nested areas.
            let range = area.rect.range(axis);
            return Some(
                self.find_closest_valid_area_internal(axis, strategy, cross, true, Some(range))
                    .unwrap_or(aligned),
            );
        }
        Some(aligned)
    }

    /// `FindClosestValidArea`.
    fn find_closest_valid_area(
        &self,
        axis: SearchAxis,
        strategy: &SnapStrategy,
        cross: &SearchResult,
    ) -> Option<SearchResult> {
        let mut result = self.find_closest_valid_area_internal(axis, strategy, cross, true, None);

        // A `scroll-snap-stop: always` area between the start and the result wins.
        if result.is_some() && strategy.should_respect_snap_stop() {
            let must_only = SnapStrategy::direction_filtered(
                strategy.current(),
                strategy.intended_position() - strategy.current(),
                strategy.using_fractional_offsets(),
                true,
            );
            let must_only_result =
                self.find_closest_valid_area_internal(axis, &must_only, cross, false, None);
            result = closest_search_result(strategy.current(), axis, result, must_only_result);
        }
        // A direction finds nothing ahead: a mandatory container then searches without it.
        if result.is_some()
            || self.strictness == ScrollSnapStrictness::Proximity
            || !strategy.has_intended_direction()
        {
            return result;
        }
        let relaxed = SnapStrategy::end_position(
            strategy.current(),
            strategy.should_snap_on_x(),
            strategy.should_snap_on_y(),
        );
        self.find_closest_valid_area_internal(axis, &relaxed, cross, true, None)
    }

    /// `FindClosestValidAreaInternal`.
    fn find_closest_valid_area_internal(
        &self,
        axis: SearchAxis,
        strategy: &SnapStrategy,
        cross: &SearchResult,
        should_consider_covering: bool,
        active_element_range: Option<Range>,
    ) -> Option<SearchResult> {
        struct Search {
            closest: Option<SearchResult>,
            preferred_candidate: bool,
            smallest_distance: f32,
        }
        let intended_position = along(strategy.intended_position(), axis);
        let base_position = along(strategy.base_position(), axis);
        let proximity_distance = self.proximity(axis);
        let mut search = Search {
            closest: None,
            preferred_candidate: false,
            smallest_distance: proximity_distance,
        };
        let mut covering_intended: Option<SearchResult> = None;

        let evaluate = |search: &mut Search, candidate: SearchResult, index: usize| {
            if !is_mutual_visible(&candidate, cross) {
                return;
            }
            if !strategy.is_valid_snap_position(axis, candidate.snap_offset) {
                return;
            }
            let distance = (candidate.snap_offset - base_position).abs();
            if distance > proximity_distance {
                return;
            }
            let is_preferred = strategy.is_preferred_snap_position(axis, candidate.snap_offset);
            if search.preferred_candidate && !is_preferred {
                return;
            }
            if distance > search.smallest_distance && (search.preferred_candidate || !is_preferred)
            {
                return;
            }
            let focus_within = candidate
                .area
                .is_some_and(|index| self.areas[index].focus_within);
            if distance < search.smallest_distance
                || (is_preferred && (!search.preferred_candidate || focus_within))
            {
                search.smallest_distance = distance;
                search.closest = Some(candidate);
                search.preferred_candidate = is_preferred;
            } else if let Some(closest) = search.closest.as_mut()
                && !closest
                    .area
                    .is_some_and(|index| self.areas[index].focus_within)
            {
                // The first aligned area wins ties in tree order, except that an
                // ancestor yields to its aligned descendant.
                let closest_area = closest.area;
                if candidate.snap_offset == closest.snap_offset
                    && closest_area.is_some_and(|ancestor| self.is_descendant(index, ancestor))
                {
                    search.smallest_distance = distance;
                    *closest = candidate;
                    search.preferred_candidate = is_preferred;
                } else if self.axis == ScrollSnapAxis::Both
                    && self.areas[index].align.y != SnapAlign::None
                    && self.areas[index].align.x != SnapAlign::None
                    && is_preferred == search.preferred_candidate
                {
                    // Equally aligned and snapping on both axes: a possible alternative.
                    self.update_search_alternative(closest, index, strategy);
                }
            }
        };

        for index in 0..self.areas.len() {
            let area = &self.areas[index];
            if !strategy.is_valid_snap_area(axis, area) {
                continue;
            }
            if let Some(active) = active_element_range
                && !active.intersects(&area.rect.range(axis))
            {
                continue;
            }
            let candidate = self.search_result(axis, index, intended_position, false);
            if candidate.covered_range.is_some() {
                if candidate.snap_offset == intended_position {
                    if should_consider_covering && is_mutual_visible(&candidate, cross) {
                        set_or_update_result(self, candidate, &mut covering_intended);
                    }
                } else {
                    evaluate(&mut search, candidate, index);
                }
            } else {
                evaluate(&mut search, candidate, index);
                if should_consider_covering
                    && can_cover_snapport_on_axis(axis, &self.rect, &area.rect)
                    && let Some(mut covering) =
                        self.find_covering_candidate(index, axis, &candidate, intended_position)
                {
                    covering.rect = Some(area.rect);
                    if covering.snap_offset == intended_position {
                        if is_mutual_visible(&covering, cross) {
                            set_or_update_result(self, covering, &mut covering_intended);
                        }
                    } else {
                        // Displaced from the intended position, it competes on distance as
                        // an aligned position does.
                        evaluate(&mut search, covering, index);
                    }
                }
            }
        }
        strategy.pick_best_result(search.closest, covering_intended)
    }

    /// `IsDescendantSnapArea`.
    fn is_descendant(&self, mut descendant: usize, ancestor: usize) -> bool {
        let ancestor_id = self.areas[ancestor].id;
        let mut parent_offset = self.areas[descendant].parent_offset;
        while parent_offset > 0 && parent_offset <= descendant {
            descendant -= parent_offset;
            let parent = &self.areas[descendant];
            if parent.id == ancestor_id {
                return true;
            }
            parent_offset = parent.parent_offset;
        }
        false
    }

    /// `GetSnapSearchResult`: where area `index` aligns on `axis`, or a covering offset
    /// near `intended_position` if it covers the snapport there.
    fn search_result(
        &self,
        axis: SearchAxis,
        index: usize,
        intended_position: f32,
        include_covering_at_intended: bool,
    ) -> SearchResult {
        let area = &self.areas[index];
        let rect = self.rect;
        let (offset, max, max_visible, visible) = match axis {
            SearchAxis::X => {
                let offset = match area.align.x {
                    SnapAlign::Start => area.rect.x - rect.x,
                    SnapAlign::Center => area.rect.center().x - rect.center().x,
                    SnapAlign::End => area.rect.right() - rect.right(),
                    SnapAlign::None => 0.,
                };
                (
                    offset,
                    self.max_position.x,
                    self.max_position.y,
                    Range::new(rect.y, rect.bottom()),
                )
            }
            SearchAxis::Y => {
                let offset = match area.align.y {
                    SnapAlign::Start => area.rect.y - rect.y,
                    SnapAlign::Center => area.rect.center().y - rect.center().y,
                    SnapAlign::End => area.rect.bottom() - rect.bottom(),
                    SnapAlign::None => 0.,
                };
                (
                    offset,
                    self.max_position.y,
                    self.max_position.x,
                    Range::new(rect.x, rect.right()),
                )
            }
        };
        let mut result = SearchResult::new(offset, axis, visible, max_visible);
        result.clip(max);
        result.rect = Some(area.rect);
        result.area = Some(index);
        if can_cover_snapport_on_axis(axis, &rect, &area.rect)
            && let Some(mut covering) =
                self.find_covering_candidate(index, axis, &result, intended_position)
            && let Some(range) = covering.covered_range
        {
            covering.rect = Some(area.rect);
            let aligned_inside = range.start < result.snap_offset && result.snap_offset < range.end;
            if (include_covering_at_intended && covering.snap_offset == intended_position)
                || aligned_inside
            {
                return covering;
            }
        }
        result
    }

    /// `FindCoveringCandidate`: a position near `intended_position` where area `index`
    /// covers the snapport, dodging the areas that intrude into it.
    fn find_covering_candidate(
        &self,
        index: usize,
        axis: SearchAxis,
        aligned_candidate: &SearchResult,
        intended_position: f32,
    ) -> Option<SearchResult> {
        let area = &self.areas[index];
        let rect = self.rect;
        let (scroll_padding, snapport_size, cross_snapport_size) = match axis {
            SearchAxis::X => (rect.x, rect.width, rect.height),
            SearchAxis::Y => (rect.y, rect.height, rect.width),
        };
        let alignment = area.align_on(axis);
        let area_range = area.rect.range(axis);
        let area_cross_range = area.rect.range(axis.cross());
        let preferred_snapport = Range::new(
            intended_position + scroll_padding,
            intended_position + scroll_padding + snapport_size,
        );
        let mut backward = area_range;
        let mut middle = area_range;
        let mut forward = area_range;
        let two_axis = self.axis == ScrollSnapAxis::Both;
        for intruder in &self.areas {
            if intruder.align_on(axis) == SnapAlign::None {
                continue;
            }
            let intruder_range = intruder.rect.range(axis);
            let intruder_cross = intruder.rect.range(axis.cross());
            let cross_gap = (intruder_cross.start - area_cross_range.end)
                .max(area_cross_range.start - intruder_cross.end);
            let cross_disjoint = if two_axis {
                cross_gap >= 0.
            } else {
                cross_gap >= cross_snapport_size
            };
            if intruder_range.start >= area_range.end
                || intruder_range.end <= area_range.start
                || cross_disjoint
            {
                continue;
            }
            if intruder_range.start <= area_range.start && intruder_range.end >= area_range.end {
                // A superset of the area does not intrude.
                continue;
            }
            if intruder_range.end < preferred_snapport.start {
                backward.start = backward.start.max(intruder_range.end);
            } else {
                backward.end = backward.end.min(intruder_range.start);
            }
            if intruder_range.start > preferred_snapport.end {
                forward.end = forward.end.min(intruder_range.start);
            } else {
                forward.start = forward.start.max(intruder_range.end);
            }
            if intruder_range.contains(&preferred_snapport)
                || preferred_snapport.contains(&intruder_range)
            {
                middle = Range::new(0., 0.);
            } else if intruder_range.start <= preferred_snapport.start {
                middle.start = middle.start.max(intruder_range.end);
            } else {
                middle.end = middle.end.min(intruder_range.start);
            }
        }
        let dodge = |range: Range| {
            search_result_for_dodging_range(
                area_range,
                range,
                aligned_candidate,
                intended_position,
                scroll_padding,
                snapport_size,
                alignment,
            )
        };
        if let Some(middle) = dodge(middle) {
            return Some(middle);
        }
        match (dodge(backward), dodge(forward)) {
            (None, forward) => forward,
            (backward, None) => backward,
            (Some(backward), Some(forward)) => {
                let backward_distance = (backward.snap_offset - intended_position).abs();
                let forward_distance = (forward.snap_offset - intended_position).abs();
                Some(if backward_distance < forward_distance {
                    backward
                } else {
                    forward
                })
            }
        }
    }

    /// `UpdateSearchAlternative`.
    fn update_search_alternative(
        &self,
        current: &mut SearchResult,
        candidate: usize,
        strategy: &SnapStrategy,
    ) {
        let Some(current_area) = current.area else {
            return;
        };
        let cross_axis = current.axis.cross();
        let cross_base = along(strategy.base_position(), cross_axis);
        let current_both = {
            let area = &self.areas[current_area];
            area.align.x != SnapAlign::None && area.align.y != SnapAlign::None
        };
        if current.alternative.is_none() && current_both {
            let aligned = self.search_result(cross_axis, current_area, cross_base, true);
            current.alternative = Some((current_area, aligned.snap_offset));
        }
        let candidate_aligned = self.search_result(cross_axis, candidate, cross_base, true);
        if let Some((alternative, alternative_offset)) = current.alternative {
            let candidate_distance = (cross_base - candidate_aligned.snap_offset).abs();
            let alternative_distance = (cross_base - alternative_offset).abs();
            if candidate_distance > alternative_distance {
                return;
            }
            if candidate_distance == alternative_distance
                && !self.is_descendant(candidate, alternative)
            {
                return;
            }
        }
        current.alternative = Some((candidate, candidate_aligned.snap_offset));
    }

    /// `SelectAlternativeIdForSearchResult`.
    fn select_alternative(
        &self,
        selection: &mut SearchResult,
        cross_selection: Option<&SearchResult>,
        cross_current_position: f32,
        cross_max_position: f32,
    ) {
        let Some((alternative, offset)) = selection.alternative else {
            return;
        };
        let reference = match cross_selection {
            Some(cross) => cross.snap_offset,
            None => cross_current_position.clamp(0., cross_max_position.max(0.)),
        };
        if (reference - offset).abs() <= SNAPPED_TO_TOLERANCE {
            selection.area = Some(alternative);
        }
    }

    /// `SelectAxisToFollowForMutualVisibility`: true for x.
    fn follow_x_for_mutual_visibility(
        &self,
        strategy: &SnapStrategy,
        x: &SearchResult,
        y: &SearchResult,
    ) -> bool {
        if strategy.should_prioritize_snap_targets() {
            if self.targets.x.is_none() {
                return false;
            } else if self.targets.y.is_none() {
                return true;
            }
            let focus = |result: &SearchResult| {
                result
                    .area
                    .is_some_and(|index| self.areas[index].focus_within)
            };
            if focus(x) {
                return true;
            } else if focus(y) {
                return false;
            }
            // The block axis, vertical in GPUI's horizontal writing mode.
            return false;
        }
        (x.snap_offset - strategy.base_position().x).abs()
            <= (y.snap_offset - strategy.base_position().y).abs()
    }
}

/// A scroll container collecting its snap areas while its descendants prepaint (Astryx patch
/// R42): the innermost one prepainting is a snap area's container, as CSS takes the nearest
/// scroll container.
#[derive(Debug)]
pub(crate) struct SnapFrame {
    /// Its content's origin in the window: its box's origin plus its scroll offset, snapped
    /// to device pixels as its children's offset is.
    pub origin: crate::Point<crate::Pixels>,
    /// The element offset around the container, which its children's offset adds to.
    pub element_offset: crate::Point<crate::Pixels>,
    /// Whether it snaps; a scroll container that doesn't still holds its descendants' areas.
    pub collect: bool,
    /// Right to left: `start` and `end` trade places on the horizontal axis.
    pub rtl: bool,
    pub areas: Vec<SnapArea>,
    /// The areas whose descendants are prepainting, innermost last.
    pub open: Vec<usize>,
}

/// A snap area's id when its element has none: its place in tree order, with this bit set.
pub(crate) const UNNAMED_AREA: u64 = 1 << 63;

/// `AdjustForRtlWritingMode`.
pub(crate) fn flip(align: SnapAlign) -> SnapAlign {
    match align {
        SnapAlign::Start => SnapAlign::End,
        SnapAlign::End => SnapAlign::Start,
        other => other,
    }
}

/// `SetOrUpdateResult`.
fn set_or_update_result(
    container: &SnapContainer,
    candidate: SearchResult,
    result: &mut Option<SearchResult>,
) {
    if let Some(existing) = result.as_mut() {
        existing.union(&candidate);
        if candidate
            .area
            .is_some_and(|index| container.areas[index].focus_within)
        {
            existing.area = candidate.area;
        }
    } else {
        *result = Some(candidate);
    }
}

/// `ClosestSearchResult`: `a` wins a tie.
fn closest_search_result(
    reference: Point<f32>,
    axis: SearchAxis,
    a: Option<SearchResult>,
    b: Option<SearchResult>,
) -> Option<SearchResult> {
    let (Some(a), Some(b)) = (a, b) else {
        return a.or(b);
    };
    let reference = along(reference, axis);
    let distance_a = (a.snap_offset - reference).abs();
    let distance_b = (b.snap_offset - reference).abs();
    Some(if distance_a <= distance_b { a } else { b })
}

#[cfg(test)]
mod tests {
    //! Chromium's own expectations, from `cc/input/scroll_snap_data_unittest.cc`.
    use super::*;
    use crate::{
        ScrollSnapAxis as Axis, ScrollSnapStop as Stop, ScrollSnapStrictness as Strictness,
        SnapAlign as A,
    };

    fn container(axis: Axis, rect: (f32, f32, f32, f32), max: (f32, f32)) -> SnapContainer {
        let mut container = SnapContainer::new(
            axis,
            Strictness::Mandatory,
            SnapRect::new(rect.0, rect.1, rect.2, rect.3),
            point(max.0, max.1),
        );
        // Chromium's tests build containers with an unbounded proximity range.
        container.set_proximity_range(point(f32::MAX, f32::MAX));
        container
    }

    /// `SnapAreaData(ScrollSnapAlign(block, inline), rect, stop, focus, id, parent)`.
    fn area(block: A, inline: A, rect: (f32, f32, f32, f32), stop: Stop, id: u64) -> SnapArea {
        SnapArea {
            align: point(inline, block),
            rect: SnapRect::new(rect.0, rect.1, rect.2, rect.3),
            stop,
            focus_within: false,
            id,
            parent_offset: 0,
        }
    }

    fn both(align: A, rect: (f32, f32, f32, f32), id: u64) -> SnapArea {
        area(align, align, rect, Stop::Normal, id)
    }

    fn targets(x: Option<u64>, y: Option<u64>) -> SnapTargets {
        SnapTargets { x, y }
    }

    fn end(x: f32, y: f32) -> SnapStrategy {
        SnapStrategy::end_position(point(x, y), true, true)
    }

    #[test]
    fn alignment_calculations() {
        let mut start = container(Axis::Both, (10., 10., 200., 300.), (600., 800.));
        start.add_area(both(A::Start, (100., 150., 100., 100.), 10));
        let result = start.find_snap_position(&end(0., 0.));
        assert_eq!(result.kind, SnapKind::Aligned);
        assert_eq!(result.position, point(90., 140.));
        assert_eq!(result.targets, targets(Some(10), Some(10)));

        let mut center = container(Axis::Both, (10., 10., 200., 300.), (600., 800.));
        center.add_area(both(A::Center, (100., 150., 100., 100.), 10));
        assert_eq!(
            center.find_snap_position(&end(0., 0.)).position,
            point(40., 40.)
        );

        let mut end_aligned = container(Axis::Both, (10., 10., 200., 200.), (600., 800.));
        end_aligned.add_area(both(A::End, (150., 200., 100., 100.), 10));
        assert_eq!(
            end_aligned.find_snap_position(&end(0., 0.)).position,
            point(40., 90.)
        );
    }

    #[test]
    fn unreachable_snap_positions_are_clamped() {
        let mut container = container(Axis::Both, (0., 0., 200., 200.), (100., 100.));
        container.add_area(area(
            A::End,
            A::Start,
            (200., 0., 100., 100.),
            Stop::Normal,
            10,
        ));
        let result = container.find_snap_position(&end(50., 50.));
        assert_eq!(result.kind, SnapKind::Aligned);
        assert_eq!(result.position, point(100., 0.));
        assert_eq!(result.targets, targets(Some(10), Some(10)));
    }

    #[test]
    fn finds_closest_snap_position_independently() {
        let mut container = container(Axis::Both, (0., 0., 200., 200.), (600., 800.));
        container.add_area(area(
            A::None,
            A::Start,
            (80., 0., 150., 150.),
            Stop::Normal,
            10,
        ));
        container.add_area(area(
            A::Start,
            A::None,
            (0., 70., 150., 150.),
            Stop::Normal,
            20,
        ));
        container.add_area(both(A::Start, (50., 150., 150., 150.), 30));
        let result = container.find_snap_position(&end(100., 100.));
        assert_eq!(result.position, point(80., 70.));
        assert_eq!(result.targets, targets(Some(10), Some(20)));
        // FindsClosestSnapPositionOnAxisValueBoth.
        let result = container.find_snap_position(&end(40., 120.));
        assert_eq!(result.position, point(50., 150.));
        assert_eq!(result.targets, targets(Some(30), Some(30)));
    }

    #[test]
    fn aligned_areas_use_tree_order_and_prefer_descendants() {
        let mut siblings = container(Axis::Y, (0., 0., 300., 300.), (0., 800.));
        siblings.add_area(both(A::Start, (0., 100., 200., 100.), 10));
        siblings.add_area(both(A::Start, (0., 100., 100., 100.), 20));
        let strategy = SnapStrategy::end_position(point(0., 100.), false, true);
        let result = siblings.find_snap_position(&strategy);
        assert_eq!(result.position.y, 100.);
        assert_eq!(result.targets.y, Some(10));

        let mut nested = container(Axis::Y, (0., 0., 300., 300.), (0., 800.));
        nested.add_area(both(A::Start, (0., 100., 200., 100.), 10));
        let mut sibling = both(A::None, (0., 100., 175., 100.), 15);
        sibling.parent_offset = 1;
        nested.add_area(sibling);
        let mut intermediate = both(A::None, (0., 100., 150., 100.), 20);
        intermediate.parent_offset = 2;
        nested.add_area(intermediate);
        let mut descendant = both(A::Start, (0., 100., 100., 100.), 30);
        descendant.parent_offset = 1;
        nested.add_area(descendant);
        let result = nested.find_snap_position(&strategy);
        assert_eq!(result.position.y, 100.);
        assert_eq!(result.targets.y, Some(30));
    }

    #[test]
    fn invisible_and_distant_areas_do_not_snap() {
        let mut container_a = container(Axis::Both, (0., 0., 200., 200.), (600., 800.));
        container_a.add_area(area(
            A::None,
            A::Start,
            (300., 400., 100., 100.),
            Stop::Normal,
            10,
        ));
        container_a.add_area(area(
            A::Start,
            A::None,
            (400., 300., 100., 100.),
            Stop::Normal,
            20,
        ));
        let result = container_a.find_snap_position(&end(0., 0.));
        assert_eq!(result.kind, SnapKind::None);
        assert_eq!(result.targets, SnapTargets::default());

        let mut container_b = container(Axis::Both, (0., 0., 200., 200.), (600., 800.));
        container_b.set_proximity_range(point(50., 50.));
        container_b.add_area(both(A::Start, (80., 160., 100., 100.), 10));
        let result = container_b.find_snap_position(&end(100., 100.));
        assert_eq!(result.kind, SnapKind::Aligned);
        assert_eq!(result.position, point(80., 100.));
        assert_eq!(result.targets, targets(Some(10), None));
    }

    #[test]
    fn mandatory_stays_or_goes_back_without_an_area_ahead() {
        let mut snap = container(Axis::Both, (0., 0., 200., 200.), (2000., 2000.));
        snap.add_area(both(A::Start, (600., 0., 100., 100.), 10));
        let direction = SnapStrategy::direction(point(600., 0.), point(5., 0.), false);
        let result = snap.find_snap_position(&direction);
        assert_eq!(result.kind, SnapKind::Aligned);
        assert_eq!(result.position, point(600., 0.));
        assert_eq!(result.targets, targets(Some(10), None));
        let displacement = SnapStrategy::displacement(point(600., 0.), point(15., 15.), false);
        let result = snap.find_snap_position(&displacement);
        assert_eq!(result.position, point(600., 0.));
        assert_eq!(result.targets, targets(Some(10), Some(10)));

        let backward = SnapStrategy::direction(point(650., 0.), point(5., 0.), false);
        assert_eq!(snap.find_snap_position(&backward).position, point(600., 0.));
        let backward = SnapStrategy::displacement(point(650., 10.), point(15., 15.), false);
        assert_eq!(snap.find_snap_position(&backward).position, point(600., 0.));

        // Proximity never goes back.
        snap.set_strictness(Strictness::Proximity);
        assert_eq!(snap.find_snap_position(&direction).kind, SnapKind::None);
        let result = snap.find_snap_position(&displacement);
        assert_eq!(result.kind, SnapKind::None);
        assert_eq!(result.targets, SnapTargets::default());
        assert_eq!(snap.find_snap_position(&backward).kind, SnapKind::None);
    }

    #[test]
    fn snap_stop_always_is_not_passed() {
        let mut snap = container(Axis::Both, (0., 0., 200., 200.), (2000., 2000.));
        snap.add_area(area(
            A::Start,
            A::Start,
            (200., 0., 100., 100.),
            Stop::Always,
            10,
        ));
        snap.add_area(area(
            A::Start,
            A::Start,
            (400., 0., 100., 100.),
            Stop::Always,
            20,
        ));
        snap.add_area(both(A::Start, (600., 0., 100., 100.), 30));
        let fling = SnapStrategy::displacement(point(0., 0.), point(600., 0.), false);
        let result = snap.find_snap_position(&fling);
        assert_eq!(result.kind, SnapKind::Aligned);
        assert_eq!(result.position, point(200., 0.));
        assert_eq!(result.targets, targets(Some(10), None));

        let mut covering = container(Axis::Both, (0., 0., 200., 200.), (600., 800.));
        covering.add_area(area(
            A::Start,
            A::Start,
            (100., 0., 100., 100.),
            Stop::Always,
            10,
        ));
        covering.add_area(both(A::Start, (250., 0., 600., 600.), 20));
        let fling = SnapStrategy::displacement(point(0., 0.), point(300., 0.), false);
        let result = covering.find_snap_position(&fling);
        assert_eq!(result.position, point(100., 0.));
        assert_eq!(result.targets, targets(Some(10), None));
    }

    #[test]
    fn a_target_element_wins_after_layout() {
        let mut snap = container(Axis::Both, (0., 0., 200., 300.), (600., 800.));
        snap.add_area(both(A::Start, (100., 0., 1., 1.), 10));
        snap.add_area(both(A::Start, (200., 100., 1., 1.), 20));
        snap.add_area(both(A::Start, (300., 50., 1., 1.), 30));
        snap.set_targets(targets(Some(20), None));
        let result = snap.find_snap_position(&SnapStrategy::target_element(point(0., 0.)));
        assert_eq!(result.kind, SnapKind::Aligned);
        assert_eq!(result.position, point(200., 50.));
        assert_eq!(result.targets, targets(Some(20), Some(30)));
    }

    #[test]
    fn areas_larger_than_the_snapport_are_covered() {
        let mut snap = container(Axis::Y, (0., 0., 200., 200.), (0., 2000.));
        snap.add_area(both(A::Start, (0., 50., 200., 1000.), 10));
        let result = snap.find_snap_position(&SnapStrategy::displacement(
            point(0., 100.),
            point(0., 300.),
            false,
        ));
        assert_eq!(result.kind, SnapKind::Covered);
        assert_eq!(result.position, point(0., 400.));
        assert_eq!(result.covered_x, None);
        assert_eq!(result.covered_y, Some(Range::new(50., 850.)));
        let result = snap.find_snap_position(&SnapStrategy::displacement(
            point(0., 100.),
            point(0., -100.),
            false,
        ));
        assert_eq!(result.kind, SnapKind::Aligned);
        assert_eq!(result.position, point(0., 50.));
        assert_eq!(result.covered_y, None);
    }

    #[test]
    fn covering_dodges_overlapping_areas() {
        let mut snap = container(Axis::Y, (0., 0., 200., 200.), (0., 4800.));
        snap.add_area(both(A::Start, (0., 50., 200., 4900.), 10));
        snap.add_area(both(A::Start, (0., 2000., 200., 300.), 20));
        snap.add_area(both(A::Start, (0., 2300., 200., 300.), 30));
        let check = |current: f32, delta: f32, kind, position, covered: Option<(f32, f32)>| {
            let result = snap.find_snap_position(&SnapStrategy::displacement(
                point(0., current),
                point(0., delta),
                false,
            ));
            assert_eq!(result.kind, kind, "{current} by {delta}");
            assert_eq!(result.position.y, position, "{current} by {delta}");
            assert_eq!(
                result.covered_y,
                covered.map(|(start, end)| Range::new(start, end)),
                "{current} by {delta}"
            );
        };
        check(100., 300., SnapKind::Covered, 400., Some((50., 1800.)));
        check(100., -100., SnapKind::Aligned, 50., None);
        check(1600., 290., SnapKind::Covered, 1800., Some((50., 1800.)));
        check(1600., 310., SnapKind::Aligned, 2000., None);
        check(2000., -150., SnapKind::Covered, 1800., Some((50., 1800.)));
        check(1600., 601., SnapKind::Aligned, 2300., None);
        check(2300., 50., SnapKind::Covered, 2350., Some((2300., 2400.)));
        check(2301., 200., SnapKind::Covered, 2600., Some((2600., 4750.)));
        check(2700., -300., SnapKind::Covered, 2400., Some((2300., 2400.)));
    }

    #[test]
    fn page_steps_follow_scroll_utils() {
        // 87.5% of the length off macOS, where pages overlap by at most 40 px.
        if cfg!(target_os = "macos") {
            assert_eq!(page_step(200.), 175.);
            assert_eq!(page_step(1000.), 960.);
        } else {
            assert_eq!(page_step(200.), 175.);
            assert_eq!(page_step(1000.), 875.);
        }
        assert_eq!(min_page_snap(200.), 80.);
        assert_eq!(max_page_snap(200.), 200.);
    }
}
