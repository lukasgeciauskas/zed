//! The text each element paints, read back as the DOM's `innerText` (Astryx patch R41).
//!
//! Each frame records, in paint order, the text each text element paints (a
//! [`TextLayout`](crate::TextLayout)'s whole source text, before wrapping or truncation) and,
//! for each element with an id, which of those runs painted while it painted: its own and
//! its descendants'. [`Window::text_content`] joins an element's runs as `innerText` does,
//! and the accessibility tree names nodes and adds text nodes from them (`window/a11y/text.rs`).
//!
//! How runs join, following the HTML standard's `innerText` as far as GPUI's model allows:
//! - GPUI has no anonymous inline text: each text element is a box of its own, a block or a
//!   flex or grid item (which CSS blockifies), so the text of two text elements is separated
//!   by a line break, as `innerText` separates block-level boxes. One element's text keeps its
//!   own hard line breaks and spaces; soft wraps, truncation and line clamps don't change it.
//! - An element with the paragraph role is set apart by two line breaks, as a `<p>` is.
//! - In a row, each cell after the first (a cell, grid cell, column or row header) starts
//!   with a tab, as `innerText` ends every table cell but a row's last with one.
//! - Where breaks meet, the strongest applies (a tab, then two line breaks, then one), and
//!   none lead or trail.
//! - What isn't painted isn't there (`display: none`, `visibility: hidden`, a list's rows
//!   out of view), as `innerText` skips what isn't rendered; clipped, scrolled-away and
//!   transparent text is, as in a browser. Text inside an inert or `aria_hidden` element is in
//!   `innerText`, but no accessible name or text node reads it.
//! - A deferred draw (a popover) paints after the tree, so its text belongs to the elements it
//!   paints inside, not to the element that deferred it, as a portal's does in the DOM.

use std::ops::Range;

use smallvec::SmallVec;

use crate::{
    Bounds, FocusHandle, FocusId, GlobalElementId, Hsla, Pixels, Point, SharedString, TextAlign,
    TextLayout, Window,
};

/// A text a frame painted, found again in the frames after it (Astryx patch R54): the
/// nearest element with an id that it painted inside, and its place among the text painted
/// inside that element. It stays the same while that element paints the same texts before
/// it, wherever the element moves.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TextRunId {
    scope: u64,
    ordinal: u32,
}

/// A place in painted text (Astryx patch R54): a byte index, on a character boundary, into
/// a text as it is displayed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TextPosition {
    /// The text.
    pub run: TextRunId,
    /// The byte index into it.
    pub index: usize,
}

/// The window's text selection (Astryx patch R54): the text painted inside one element,
/// its area, from an anchor to a focus, in paint order.
#[derive(Clone, Debug, PartialEq)]
pub struct TextSelection {
    area: u64,
    anchor: TextPosition,
    focus: TextPosition,
    /// The anchor and the focus in paint order.
    start: TextPosition,
    end: TextPosition,
    color: Hsla,
}

impl TextSelection {
    /// Where the selection began.
    pub fn anchor(&self) -> TextPosition {
        self.anchor
    }

    /// Where it reaches, which moves as it is extended.
    pub fn focus(&self) -> TextPosition {
        self.focus
    }

    /// Whether it selects nothing: its anchor is its focus.
    pub fn is_collapsed(&self) -> bool {
        self.anchor == self.focus
    }

    /// Whether `area` is the element it was made in.
    pub fn is_in(&self, area: &GlobalElementId) -> bool {
        self.area == area.accesskit_node_id().0
    }
}

/// Where painting stands relative to the selection, in paint order.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum SelectionState {
    #[default]
    Before,
    Inside,
    After,
}

/// What a frame knows of the selection while it paints.
#[derive(Default)]
struct SelectionPaint {
    /// The span of the selection's area, while it paints.
    area_span: Option<usize>,
    state: SelectionState,
    began_inside: bool,
    saw_start: bool,
    saw_end: bool,
    /// An end was met where the state did not expect it: text painted before it has the
    /// wrong highlight, and the next frame knows better.
    late: bool,
}

/// What separates a run from the text painted before it. Ordered by strength: where
/// boundaries meet, the strongest applies.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum TextBreak {
    /// Nothing: the text continues the line.
    #[default]
    None,
    /// One line break, between block-level boxes.
    Line,
    /// Two line breaks, around a paragraph.
    Paragraph,
    /// A tab, between the cells of a row.
    Tab,
}

impl TextBreak {
    fn as_str(self) -> &'static str {
        match self {
            TextBreak::None => "",
            TextBreak::Line => "\n",
            TextBreak::Paragraph => "\n\n",
            TextBreak::Tab => "\t",
        }
    }
}

/// A piece of text an element painted.
#[derive(Clone)]
pub(crate) struct PaintedText {
    /// Which text it is, from one frame to the next (R54).
    pub(crate) id: TextRunId,
    /// How a text element laid it out, for hit testing; `None` for text an element painted
    /// itself.
    pub(crate) layout: Option<TextLayout>,
    /// The alignment it painted with.
    pub(crate) align: TextAlign,
    /// What it was clipped to.
    pub(crate) mask: Bounds<Pixels>,
    /// Whether a text selection can hold it.
    pub(crate) selectable: bool,
    /// The table row it painted inside (a number no other row has had), or 0.
    pub(crate) row: u64,
    pub(crate) text: SharedString,
    /// What separates it from the run before.
    pub(crate) before: TextBreak,
    /// Where it painted, in window coordinates.
    pub(crate) bounds: Bounds<Pixels>,
    /// Painted inside an inert or `aria_hidden` element: in `innerText`, but read by no
    /// accessible name or text node.
    pub(crate) hidden: bool,
}

/// The runs an element painted, its own and its descendants'.
#[derive(Clone, Debug)]
pub(crate) struct TextSpan {
    /// The hash of the element's global id, which is its AccessKit node id; `None` for an
    /// element without an id that is found by its focus handle.
    pub(crate) key: Option<u64>,
    /// Its runs.
    pub(crate) runs: Range<usize>,
    /// Its descendants' spans are those after it, up to this one.
    pub(crate) spans_end: usize,
}

/// Another name an element's span is found by.
#[derive(Clone, Debug)]
pub(crate) enum TextAlias {
    /// The name `aria_id` gives it (Astryx patch R15).
    Name(SharedString),
    /// The focus handle it tracks.
    Focus(FocusId),
}

/// The text a frame painted.
#[derive(Default)]
pub(crate) struct FrameText {
    pub(crate) runs: Vec<PaintedText>,
    pub(crate) spans: Vec<TextSpan>,
    pub(crate) aliases: Vec<(TextAlias, usize)>,
    /// Where the elements that keep their text out of selections painted (R54).
    pub(crate) unselectable: Vec<UnselectableRegion>,
}

/// The box of an element whose text selections leave out: a control, or one with
/// `user_select(false)`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct UnselectableRegion {
    /// What of it was not clipped away.
    visible: Bounds<Pixels>,
    /// How many runs the frame had painted when it began to paint: it is inside the spans
    /// whose runs reach around this.
    at_run: usize,
}

/// Where a frame's text record stands, for a cached view's paint range.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct FrameTextIndex {
    runs: usize,
    spans: usize,
    aliases: usize,
    unselectable: usize,
}

impl FrameText {
    pub(crate) fn clear(&mut self) {
        self.runs.clear();
        self.spans.clear();
        self.aliases.clear();
        self.unselectable.clear();
    }

    pub(crate) fn index(&self) -> FrameTextIndex {
        FrameTextIndex {
            runs: self.runs.len(),
            spans: self.spans.len(),
            aliases: self.aliases.len(),
            unselectable: self.unselectable.len(),
        }
    }

    /// Copies what a cached view recorded between `range` in `previous`, whose paint this
    /// frame reuses. `pending` is the break before its first run.
    fn reuse(
        &mut self,
        previous: &FrameText,
        range: Range<FrameTextIndex>,
        pending: &mut TextBreak,
    ) {
        let (Some(runs), Some(spans), Some(aliases)) = (
            previous.runs.get(range.start.runs..range.end.runs),
            previous.spans.get(range.start.spans..range.end.spans),
            previous.aliases.get(range.start.aliases..range.end.aliases),
        ) else {
            return;
        };
        let (run_base, span_base) = (self.runs.len(), self.spans.len());
        let run = |index: usize| index - range.start.runs + run_base;
        if let Some(regions) = previous
            .unselectable
            .get(range.start.unselectable..range.end.unselectable)
        {
            self.unselectable
                .extend(regions.iter().map(|region| UnselectableRegion {
                    visible: region.visible,
                    at_run: run(region.at_run),
                }));
        }
        let span = |index: usize| index - range.start.spans + span_base;
        for (index, painted) in runs.iter().enumerate() {
            let mut painted = painted.clone();
            if index == 0 {
                painted.before = painted.before.max(*pending);
                *pending = TextBreak::None;
            }
            self.runs.push(painted);
        }
        self.spans.extend(spans.iter().map(|recorded| TextSpan {
            key: recorded.key,
            runs: run(recorded.runs.start)..run(recorded.runs.end),
            spans_end: span(recorded.spans_end),
        }));
        self.aliases.extend(
            aliases
                .iter()
                .map(|(alias, index)| (alias.clone(), span(*index))),
        );
    }

    /// The last span of the element whose global id hashes to `key`.
    pub(crate) fn span_with_key(&self, key: u64) -> Option<&TextSpan> {
        self.spans.iter().rev().find(|span| span.key == Some(key))
    }

    fn span_with_alias(&self, matches: impl Fn(&TextAlias) -> bool) -> Option<&TextSpan> {
        self.aliases
            .iter()
            .rev()
            .find(|(alias, _)| matches(alias))
            .and_then(|(_, index)| self.spans.get(*index))
    }

    /// A span's runs joined as `innerText` joins its boxes.
    pub(crate) fn inner_text(&self, span: &TextSpan) -> String {
        let mut text = String::new();
        let mut pending = TextBreak::None;
        for run in &self.runs[span.runs.clone()] {
            pending = pending.max(run.before);
            if run.text.is_empty() {
                continue;
            }
            if !text.is_empty() {
                text.push_str(pending.as_str());
            }
            text.push_str(&run.text);
            pending = TextBreak::None;
        }
        text
    }
}

/// What the window keeps while a frame records its text.
#[derive(Default)]
pub(crate) struct TextRecorder {
    /// The break the next run takes, from the boundaries met since the last.
    pending: TextBreak,
    /// The spans of the elements painting now, innermost last.
    open: Vec<usize>,
    /// For each row painting now, whether a cell has started in it.
    rows: SmallVec<[bool; 4]>,
    /// The rows painting now, by number, and the last number given.
    row_numbers: SmallVec<[u64; 4]>,
    last_row: u64,
    /// Whether the text painting now is kept out of text selections (R54).
    unselectable: bool,
    /// The window's text selection, which outlives the frame.
    selection: Option<TextSelection>,
    /// The last frame painted its whole area inside the selection, both ends out of sight.
    covering: bool,
    paint: SelectionPaint,
}

impl TextRecorder {
    /// The part of the run painting now that the selection covers, moving on from one end
    /// of the selection to the other as their runs paint.
    fn selected_range(&mut self, id: TextRunId, len: usize) -> Option<Range<usize>> {
        let selection = self.selection.as_ref()?;
        let paint = &mut self.paint;
        paint.area_span?;
        let (is_start, is_end) = (id == selection.start.run, id == selection.end.run);
        let (start, end) = (selection.start.index, selection.end.index);
        paint.saw_start |= is_start;
        paint.saw_end |= is_end;
        let range = match paint.state {
            SelectionState::Before | SelectionState::Inside if is_start && is_end => {
                paint.late |= paint.state == SelectionState::Inside;
                paint.state = SelectionState::After;
                start..end
            }
            SelectionState::Before if is_start => {
                paint.state = SelectionState::Inside;
                start..len
            }
            SelectionState::Before if is_end => {
                // The start was not painted before it, so it is further up than this
                // frame thought.
                paint.late = true;
                paint.state = SelectionState::After;
                0..end
            }
            SelectionState::Inside if is_start => {
                paint.late = true;
                start..len
            }
            SelectionState::Inside if is_end => {
                paint.state = SelectionState::After;
                0..end
            }
            SelectionState::Inside => 0..len,
            SelectionState::Before | SelectionState::After => return None,
        };
        let range = range.start.min(len)..range.end.min(len);
        (!range.is_empty()).then_some(range)
    }
}

/// Whether a role is a control's, whose text a text selection leaves out as a browser
/// leaves out a button's: it is pressed, not read.
fn is_control(role: accesskit::Role) -> bool {
    use accesskit::Role;
    matches!(
        role,
        Role::Button
            | Role::DefaultButton
            | Role::MenuItem
            | Role::MenuItemCheckBox
            | Role::MenuItemRadio
            | Role::Tab
            | Role::Switch
            | Role::CheckBox
            | Role::RadioButton
            | Role::ComboBox
            | Role::EditableComboBox
            | Role::ListBoxOption
            | Role::MenuListOption
            | Role::Slider
            | Role::SpinButton
            | Role::ScrollBar
            | Role::TextInput
            | Role::MultilineTextInput
            | Role::SearchInput
            | Role::PasswordInput
            | Role::DateInput
            | Role::DateTimeInput
            | Role::TimeInput
            | Role::EmailInput
            | Role::NumberInput
            | Role::PhoneNumberInput
            | Role::UrlInput
    )
}

/// The longest prefix two strings share, in bytes, on a character boundary of both.
fn common_prefix(a: &str, b: &str) -> usize {
    a.char_indices()
        .zip(b.chars())
        .find(|((_, left), right)| left != right)
        .map_or(a.len().min(b.len()), |((index, _), _)| index)
}

/// The largest character boundary of `text` at or before `index`.
fn floor_boundary(text: &str, index: usize) -> usize {
    let mut index = index.min(text.len());
    while !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

impl PaintedText {
    /// The part of the run, by byte indices into the text as displayed, as it is copied: a
    /// selection that reaches the end of a truncated text takes the whole text's end, as a
    /// browser copies what an ellipsis hides.
    fn copied(&self, range: Range<usize>) -> String {
        let Some(displayed) = self.layout.as_ref().and_then(TextLayout::displayed_text) else {
            return self.text.to_string();
        };
        let start = floor_boundary(&displayed, range.start);
        let end = floor_boundary(&displayed, range.end).max(start);
        if displayed == self.text.as_ref() {
            return displayed[start..end].to_string();
        }
        let shared = common_prefix(&displayed, &self.text);
        if end >= displayed.len() && start <= shared {
            self.text[start..].to_string()
        } else {
            displayed[start..end].to_string()
        }
    }

    /// The part of its bounds that was not clipped away.
    fn visible(&self) -> Bounds<Pixels> {
        self.bounds.intersect(&self.mask)
    }

    /// The place in it closest to a position in the window.
    fn position_closest_to(&self, position: Point<Pixels>) -> Option<TextPosition> {
        let index = self
            .layout
            .as_ref()?
            .closest_index_for_point(position, self.align)?;
        Some(TextPosition {
            run: self.id,
            index,
        })
    }
}

/// What an element's role adds to the text around it, undone when it is painted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TextRole {
    Other,
    Paragraph,
    Row,
}

impl Window {
    /// The text the element with this global id painted in the last frame, its own and its
    /// descendants', joined as the DOM's `innerText` joins it (Astryx patch R41): each text
    /// element's whole text (before wrapping or truncation) in paint order, a line break
    /// between two text elements, two around a paragraph, a tab between a row's cells.
    /// `None` when no element with this id painted in the last frame; empty when it painted
    /// no text. A custom element gets its id in `Element::paint`; see also
    /// [`Self::text_content_by_aria_id`] and [`FocusHandle::text_content`].
    pub fn text_content(&self, id: &GlobalElementId) -> Option<String> {
        let text = &self.rendered_frame.text;
        text.span_with_key(id.accesskit_node_id().0)
            .map(|span| text.inner_text(span))
    }

    /// [`Self::text_content`] of the element that `aria_id(name)` names, as
    /// `document.getElementById(name).innerText` (Astryx patch R41).
    pub fn text_content_by_aria_id(&self, name: &str) -> Option<String> {
        let text = &self.rendered_frame.text;
        text.span_with_alias(|alias| matches!(alias, TextAlias::Name(own) if own == name))
            .map(|span| text.inner_text(span))
    }

    /// Records text that an element paints itself rather than through a text element (one
    /// that paints shaped lines), so that [`Self::text_content`], accessible names and the
    /// accessibility tree read it as a text element's (Astryx patch R41). Call it in paint,
    /// once for each block of text, with its whole text and the bounds it paints in.
    pub fn record_text_content(&mut self, text: impl Into<SharedString>, bounds: Bounds<Pixels>) {
        self.record_text_run(text.into(), bounds, None, TextAlign::Left);
    }

    /// Records the text a text element paints, with its layout, and returns the part of it
    /// (byte indices into the text as displayed) that the window's text selection covers,
    /// with the color to paint behind it (Astryx patch R54).
    pub(crate) fn record_text_run(
        &mut self,
        text: SharedString,
        bounds: Bounds<Pixels>,
        layout: Option<&TextLayout>,
        align: TextAlign,
    ) -> Option<(Range<usize>, Hsla)> {
        if text.is_empty() {
            return None;
        }
        let hidden = self.inert_depth > 0 || self.aria_hidden_depth > 0;
        let before = self.text_recorder.pending.max(TextBreak::Line);
        self.text_recorder.pending = TextBreak::None;
        let mask = self.content_mask().bounds;
        let frame = &mut self.next_frame.text;
        // The nearest element with an id that is painting, and how much text it has
        // painted so far.
        let (scope, base) = self
            .text_recorder
            .open
            .iter()
            .rev()
            .find_map(|index| {
                let span = &frame.spans[*index];
                span.key.map(|key| (key, span.runs.start))
            })
            .unwrap_or((0, 0));
        let id = TextRunId {
            scope,
            ordinal: (frame.runs.len() - base) as u32,
        };
        let selectable = layout.is_some() && !self.text_recorder.unselectable;
        let row = self.text_recorder.row_numbers.last().copied().unwrap_or(0);
        let displayed = layout.map_or(0, TextLayout::len);
        frame.runs.push(PaintedText {
            id,
            layout: layout.cloned(),
            align,
            mask,
            selectable,
            row,
            text,
            before,
            bounds,
            hidden,
        });
        if !selectable {
            return None;
        }
        let range = self.text_recorder.selected_range(id, displayed)?;
        let color = self.text_recorder.selection.as_ref()?.color;
        Some((range, color))
    }

    pub(crate) fn reset_text_recorder(&mut self) {
        self.text_recorder.pending = TextBreak::None;
        self.text_recorder.open.clear();
        self.text_recorder.rows.clear();
        self.text_recorder.row_numbers.clear();
        self.text_recorder.unselectable = false;
        self.text_recorder.paint = SelectionPaint::default();
    }

    /// Keeps the text an element paints out of text selections, or lets it back in
    /// (`user_select`); with neither, a control's text is out and other text is as its
    /// parent's. Returns what [`Self::leave_user_select`] takes.
    pub(crate) fn enter_user_select(
        &mut self,
        user_select: Option<bool>,
        role: Option<accesskit::Role>,
        bounds: Bounds<Pixels>,
    ) -> bool {
        let previous = self.text_recorder.unselectable;
        let unselectable = match user_select {
            Some(selectable) => !selectable,
            None => previous || role.is_some_and(is_control),
        };
        self.text_recorder.unselectable = unselectable;
        if unselectable && !previous {
            let visible = bounds.intersect(&self.content_mask().bounds);
            let frame = &mut self.next_frame.text;
            frame.unselectable.push(UnselectableRegion {
                visible,
                at_run: frame.runs.len(),
            });
        }
        previous
    }

    /// Whether a press at `position` is on an element inside `area` that keeps its text out
    /// of selections: a control (a button, a tab, a text field) or one with
    /// `user_select(false)` (Astryx patch R54). A browser leaves the selection alone when
    /// such an element is pressed, and drops it for a press anywhere else.
    pub fn is_unselectable_at(&self, area: &GlobalElementId, position: Point<Pixels>) -> bool {
        let text = &self.rendered_frame.text;
        let Some(span) = text.span_with_key(area.accesskit_node_id().0) else {
            return false;
        };
        text.unselectable.iter().any(|region| {
            (span.runs.start..=span.runs.end).contains(&region.at_run)
                && region.visible.contains(&position)
        })
    }

    /// Undoes [`Self::enter_user_select`].
    pub(crate) fn leave_user_select(&mut self, previous: bool) {
        self.text_recorder.unselectable = previous;
    }

    /// The selectable text painted in the last frame inside the element `area` whose
    /// characters `position` is on, and the place in it closest to the position (Astryx
    /// patch R54). Where two texts overlap, the one painted last. `None` where the position
    /// is on no selectable text of the area, such as the empty end of a line: use it to
    /// tell whether the pointer is over text.
    pub fn text_position_at(
        &self,
        area: &GlobalElementId,
        position: Point<Pixels>,
    ) -> Option<TextPosition> {
        let text = &self.rendered_frame.text;
        let span = text.span_with_key(area.accesskit_node_id().0)?;
        text.runs[span.runs.clone()]
            .iter()
            .rev()
            .filter(|run| {
                run.selectable
                    && run.visible().contains(&position)
                    && run
                        .layout
                        .as_ref()
                        .is_some_and(|layout| layout.has_characters_at(position, run.align))
            })
            .find_map(|run| run.position_closest_to(position))
    }

    /// The place closest to `position` in the selectable text painted in the last frame
    /// inside the element `area` (Astryx patch R54): on the text at the position's height
    /// that is nearest sideways, or else on the nearest above or below. `None` when the area
    /// painted no selectable text. Use it to extend a selection while the pointer drags.
    pub fn closest_text_position(
        &self,
        area: &GlobalElementId,
        position: Point<Pixels>,
    ) -> Option<TextPosition> {
        let text = &self.rendered_frame.text;
        let span = text.span_with_key(area.accesskit_node_id().0)?;
        let distance = |low: Pixels, high: Pixels, at: Pixels| {
            if at < low {
                low - at
            } else if at > high {
                at - high
            } else {
                Pixels::ZERO
            }
        };
        let mut best: Option<(Pixels, Pixels, &PaintedText)> = None;
        for run in &text.runs[span.runs.clone()] {
            let visible = run.visible();
            if !run.selectable || visible.size.width <= Pixels::ZERO {
                continue;
            }
            if visible.size.height <= Pixels::ZERO {
                continue;
            }
            let vertical = distance(visible.top(), visible.bottom(), position.y);
            let sideways = distance(visible.left(), visible.right(), position.x);
            let nearer = best.is_none_or(|(best_vertical, best_sideways, _)| {
                (vertical, sideways) <= (best_vertical, best_sideways)
            });
            if nearer {
                best = Some((vertical, sideways, run));
            }
        }
        best.and_then(|(_, _, run)| run.position_closest_to(position))
    }

    /// Selects the text painted inside the element `area` from `anchor` to `focus`
    /// (Astryx patch R54), places [`Self::text_position_at`] or
    /// [`Self::closest_text_position`] gave for that area. From the next frame each text
    /// element paints `color` behind the part of its text that is selected, and
    /// [`Self::selected_text`] reads it. A window has one text selection: this replaces it.
    pub fn select_text(
        &mut self,
        area: &GlobalElementId,
        anchor: TextPosition,
        focus: TextPosition,
        color: Hsla,
    ) {
        let area = area.accesskit_node_id().0;
        let text = &self.rendered_frame.text;
        let order = |position: &TextPosition| {
            let span = text.span_with_key(area)?;
            text.runs[span.runs.clone()]
                .iter()
                .position(|run| run.id == position.run)
                .map(|run| (run, position.index))
        };
        let previous = self.text_recorder.selection.as_ref();
        let anchor_first = match (order(&anchor), order(&focus)) {
            (Some(anchor), Some(focus)) => anchor <= focus,
            // An end that is not painted keeps the side it was on.
            _ => previous.is_none_or(|previous| {
                previous.anchor != anchor || previous.start == previous.anchor
            }),
        };
        let (start, end) = if anchor_first {
            (anchor, focus)
        } else {
            (focus, anchor)
        };
        let selection = TextSelection {
            area,
            anchor,
            focus,
            start,
            end,
            color,
        };
        if self.text_recorder.selection.as_ref() != Some(&selection) {
            self.text_recorder.selection = Some(selection);
            self.text_recorder.covering = false;
            self.refresh();
        }
    }

    /// The first and the last place of the selectable text painted in the last frame inside
    /// the element `area` (Astryx patch R54): what "select all" selects. `None` when it
    /// painted none.
    pub fn text_range(&self, area: &GlobalElementId) -> Option<(TextPosition, TextPosition)> {
        let text = &self.rendered_frame.text;
        let span = text.span_with_key(area.accesskit_node_id().0)?;
        let mut selectable = text.runs[span.runs.clone()]
            .iter()
            .filter(|run| run.selectable);
        let first = selectable.next()?;
        let last = selectable.next_back().unwrap_or(first);
        Some((
            TextPosition {
                run: first.id,
                index: 0,
            },
            TextPosition {
                run: last.id,
                index: last.layout.as_ref().map_or(0, TextLayout::len),
            },
        ))
    }

    /// Which of two places comes first in the text painted in the last frame inside the
    /// element `area`, in paint order (Astryx patch R54). `None` when one of them was not
    /// painted.
    pub fn compare_text_positions(
        &self,
        area: &GlobalElementId,
        a: TextPosition,
        b: TextPosition,
    ) -> Option<std::cmp::Ordering> {
        let text = &self.rendered_frame.text;
        let span = text.span_with_key(area.accesskit_node_id().0)?;
        let runs = &text.runs[span.runs.clone()];
        let place = |position: TextPosition| {
            runs.iter()
                .position(|run| run.id == position.run)
                .map(|run| (run, position.index))
        };
        Some(place(a)?.cmp(&place(b)?))
    }

    /// Removes the window's text selection (Astryx patch R54).
    pub fn clear_text_selection(&mut self) {
        if self.text_recorder.selection.take().is_some() {
            self.text_recorder.covering = false;
            self.refresh();
        }
    }

    /// The window's text selection (Astryx patch R54).
    pub fn text_selection(&self) -> Option<&TextSelection> {
        self.text_recorder.selection.as_ref()
    }

    /// The text the window's selection covers, as it was painted in the last frame and as
    /// a browser copies it (Astryx patch R54): each text's selected part in paint order,
    /// joined as [`Self::text_content`] joins text (a line break between two texts, a tab
    /// between a row's cells) except that two texts in one cell of a row are a space apart,
    /// and without the text of controls. A selection that reaches the
    /// end of a truncated text takes all of it. `None` without a selection, or when none of
    /// it is painted.
    pub fn selected_text(&self) -> Option<String> {
        let selection = self.text_recorder.selection.as_ref()?;
        let text = &self.rendered_frame.text;
        let span = text.span_with_key(selection.area)?;
        let runs = &text.runs[span.runs.clone()];
        let start = runs.iter().position(|run| run.id == selection.start.run);
        let end = runs.iter().rposition(|run| run.id == selection.end.run);
        // An end that is not painted is above or below everything that is.
        let (first, last) = match (start, end) {
            (Some(start), Some(end)) => (start, end),
            (Some(start), None) => (start, runs.len().checked_sub(1)?),
            (None, Some(end)) => (0, end),
            (None, None) if self.text_recorder.covering => (0, runs.len().checked_sub(1)?),
            (None, None) => return None,
        };
        let mut copied = String::new();
        let mut pending = TextBreak::None;
        let mut copied_row = 0;
        for (index, run) in runs.iter().enumerate().take(last + 1).skip(first) {
            pending = pending.max(run.before);
            if !run.selectable {
                continue;
            }
            let from = if Some(index) == start {
                selection.start.index
            } else {
                0
            };
            let to = if Some(index) == end {
                selection.end.index
            } else {
                usize::MAX
            };
            let piece = run.copied(from..to);
            if piece.is_empty() {
                continue;
            }
            if !copied.is_empty() {
                // Two texts of one cell stay on their row's line, a space apart, so that
                // a row is one line with a tab between its cells wherever it is pasted.
                let in_a_cell = pending == TextBreak::Line && run.row != 0 && run.row == copied_row;
                copied.push_str(if in_a_cell { " " } else { pending.as_str() });
            }
            copied.push_str(&piece);
            copied_row = run.row;
            pending = TextBreak::None;
        }
        (!copied.is_empty()).then_some(copied)
    }

    /// The text at a place, as it is displayed (Astryx patch R54): what a double click's
    /// word is looked for in. `None` when it was not painted in the last frame.
    pub fn painted_text(&self, run: TextRunId) -> Option<String> {
        self.rendered_frame
            .text
            .runs
            .iter()
            .rev()
            .find(|painted| painted.id == run)
            .and_then(|painted| painted.layout.as_ref()?.displayed_text())
    }

    pub(crate) fn text_index(&self) -> FrameTextIndex {
        self.next_frame.text.index()
    }

    /// Moves the text recorded since `from` by `delta` (Astryx patch R75: a kept view's replay
    /// moved by a scroll).
    pub(crate) fn translate_text_since(&mut self, from: FrameTextIndex, delta: Point<Pixels>) {
        let text = &mut self.next_frame.text;
        for run in text.runs.iter_mut().skip(from.runs) {
            run.bounds.origin = run.bounds.origin + delta;
            run.mask.origin = run.mask.origin + delta;
        }
        for region in text.unselectable.iter_mut().skip(from.unselectable) {
            region.visible.origin = region.visible.origin + delta;
        }
    }

    /// Copies a cached view's text record from the last frame.
    pub(crate) fn reuse_text(&mut self, range: Range<FrameTextIndex>) {
        let first = self.next_frame.text.runs.len();
        self.next_frame.text.reuse(
            &self.rendered_frame.text,
            range,
            &mut self.text_recorder.pending,
        );
        // The reused paint holds its highlights already; the selection only moves on past
        // them (R54).
        if self.text_recorder.selection.is_some() && self.text_recorder.paint.area_span.is_some() {
            for index in first..self.next_frame.text.runs.len() {
                let run = &self.next_frame.text.runs[index];
                if run.selectable {
                    let (id, len) = (run.id, run.layout.as_ref().map_or(0, TextLayout::len));
                    self.text_recorder.selected_range(id, len);
                }
            }
        }
    }

    /// Starts the span of an element that paints now.
    pub(crate) fn open_text_span(&mut self, key: Option<u64>) -> usize {
        let text = &mut self.next_frame.text;
        let index = text.spans.len();
        let start = text.runs.len();
        text.spans.push(TextSpan {
            key,
            runs: start..start,
            spans_end: index + 1,
        });
        self.text_recorder.open.push(index);
        self.enter_selection_area(key, index);
        index
    }

    /// Starts the selection's state where its area starts to paint (R54): before the
    /// selection when its start was painted in the last frame, inside it when only its end
    /// was (the start is further up), and as the last frame left it when neither was.
    fn enter_selection_area(&mut self, key: Option<u64>, span: usize) {
        let recorder = &mut self.text_recorder;
        let Some(selection) = recorder.selection.as_ref() else {
            return;
        };
        if recorder.paint.area_span.is_some() || key != Some(selection.area) {
            return;
        }
        let previous = &self.rendered_frame.text;
        let painted = |position: &TextPosition| {
            previous.span_with_key(selection.area).is_some_and(|span| {
                previous.runs[span.runs.clone()]
                    .iter()
                    .any(|run| run.id == position.run)
            })
        };
        let inside = if painted(&selection.start) {
            false
        } else {
            painted(&selection.end) || recorder.covering
        };
        recorder.paint = SelectionPaint {
            area_span: Some(span),
            state: if inside {
                SelectionState::Inside
            } else {
                SelectionState::Before
            },
            began_inside: inside,
            ..SelectionPaint::default()
        };
    }

    /// Ends the selection's state where its area is painted.
    fn leave_selection_area(&mut self, span: usize) {
        let recorder = &mut self.text_recorder;
        if recorder.paint.area_span != Some(span) {
            return;
        }
        let paint = std::mem::take(&mut recorder.paint);
        if paint.saw_start || paint.saw_end {
            recorder.covering = false;
        } else if paint.began_inside {
            recorder.covering = true;
        }
        if paint.late {
            // Text painted before the end it met has the highlight of a state that was
            // wrong; the next frame starts from what this one painted.
            self.on_next_frame(|window, _| window.refresh());
        }
    }

    /// Ends the span [`Self::open_text_span`] started.
    pub(crate) fn close_text_span(&mut self, index: usize) {
        let top = self.text_recorder.open.pop();
        debug_assert_eq!(top, Some(index), "text spans close in the order they open");
        self.leave_selection_area(index);
        let text = &mut self.next_frame.text;
        let (runs_end, spans_end) = (text.runs.len(), text.spans.len());
        if let Some(span) = text.spans.get_mut(index) {
            span.runs.end = runs_end;
            span.spans_end = spans_end;
        }
    }

    /// Lets the element painting now be found by its `aria_id` name and its focus handle.
    /// An element with an id has its span already; one without gets a span of its own, which
    /// the caller closes after painting it.
    pub(crate) fn alias_text_span(
        &mut self,
        global_id: Option<&GlobalElementId>,
        name: Option<&SharedString>,
        focus: Option<FocusId>,
    ) -> Option<usize> {
        if name.is_none() && focus.is_none() {
            return None;
        }
        let key = global_id.map(|id| id.accesskit_node_id().0);
        let own = self
            .text_recorder
            .open
            .last()
            .copied()
            .filter(|top| key.is_some() && self.next_frame.text.spans[*top].key == key);
        let (span, opened) = match own {
            Some(span) => (span, None),
            None => {
                let span = self.open_text_span(None);
                (span, Some(span))
            }
        };
        let aliases = &mut self.next_frame.text.aliases;
        if let Some(name) = name {
            aliases.push((TextAlias::Name(name.clone()), span));
        }
        if let Some(focus) = focus {
            aliases.push((TextAlias::Focus(focus), span));
        }
        opened
    }

    /// Adds the breaks an element's role sets around its text as it starts to paint.
    pub(crate) fn enter_text_role(&mut self, role: Option<accesskit::Role>) -> TextRole {
        use accesskit::Role;
        let recorder = &mut self.text_recorder;
        match role {
            Some(Role::Paragraph) => {
                recorder.pending = recorder.pending.max(TextBreak::Paragraph);
                TextRole::Paragraph
            }
            Some(Role::Row | Role::LayoutTableRow) => {
                recorder.pending = recorder.pending.max(TextBreak::Line);
                recorder.rows.push(false);
                recorder.last_row += 1;
                recorder.row_numbers.push(recorder.last_row);
                TextRole::Row
            }
            Some(
                Role::Cell
                | Role::GridCell
                | Role::ColumnHeader
                | Role::RowHeader
                | Role::LayoutTableCell,
            ) => {
                if let Some(started) = recorder.rows.last_mut() {
                    if *started {
                        recorder.pending = recorder.pending.max(TextBreak::Tab);
                    }
                    *started = true;
                }
                TextRole::Other
            }
            _ => TextRole::Other,
        }
    }

    /// Adds the breaks an element's role sets after its text.
    pub(crate) fn leave_text_role(&mut self, role: TextRole) {
        let recorder = &mut self.text_recorder;
        match role {
            TextRole::Paragraph => recorder.pending = recorder.pending.max(TextBreak::Paragraph),
            TextRole::Row => {
                recorder.rows.pop();
                recorder.row_numbers.pop();
                recorder.pending = recorder.pending.max(TextBreak::Line);
            }
            TextRole::Other => {}
        }
    }
}

impl FocusHandle {
    /// [`Window::text_content`] of the element tracking this handle in the window's last
    /// frame (Astryx patch R41). `None` when no element tracked it.
    pub fn text_content(&self, window: &Window) -> Option<String> {
        let text = &window.rendered_frame.text;
        text.span_with_alias(|alias| matches!(alias, TextAlias::Focus(id) if *id == self.id))
            .map(|span| text.inner_text(span))
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, rc::Rc};

    use accesskit::{Node, NodeId, Role, TreeUpdate};

    use super::TextPosition;
    use crate::{
        App, AppContext as _, Bounds, Context, Element, ElementId, Entity, FocusHandle,
        GlobalElementId, InspectorElementId, InteractiveElement as _, IntoElement, LayoutId,
        ParentElement as _, Pixels, Render, StatefulInteractiveElement as _, Style,
        StyleRefinement, Styled as _, TestAppContext, VisualTestContext, Window, deferred, div, px,
    };

    fn row(id: &'static str, cells: [&'static str; 3]) -> impl IntoElement {
        div().id(id).role(Role::Row).flex().flex_row().children(
            cells
                .into_iter()
                .map(|cell| div().id(cell).role(Role::Cell).child(div().child(cell))),
        )
    }

    /// An element that paints its text itself and reports it.
    struct Probe {
        seen: Rc<RefCell<Option<GlobalElementId>>>,
    }

    impl Element for Probe {
        type RequestLayoutState = ();
        type PrepaintState = ();

        fn id(&self) -> Option<ElementId> {
            Some("probe".into())
        }

        fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
            None
        }

        fn request_layout(
            &mut self,
            _: Option<&GlobalElementId>,
            _: Option<&InspectorElementId>,
            window: &mut Window,
            cx: &mut App,
        ) -> (LayoutId, ()) {
            let mut style = Style::default();
            style.size.width = px(100.).into();
            style.size.height = px(20.).into();
            (window.request_layout(style, None, cx), ())
        }

        fn prepaint(
            &mut self,
            _: Option<&GlobalElementId>,
            _: Option<&InspectorElementId>,
            _: Bounds<Pixels>,
            _: &mut (),
            _: &mut Window,
            _: &mut App,
        ) {
        }

        fn paint(
            &mut self,
            id: Option<&GlobalElementId>,
            _: Option<&InspectorElementId>,
            bounds: Bounds<Pixels>,
            _: &mut (),
            _: &mut (),
            window: &mut Window,
            _: &mut App,
        ) {
            *self.seen.borrow_mut() = id.cloned();
            window.record_text_content("painted by hand", bounds);
        }
    }

    struct Content {
        focus: FocusHandle,
        probe: Rc<RefCell<Option<GlobalElementId>>>,
    }

    impl Render for Content {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .id("root")
                .aria_id("root")
                .flex()
                .flex_col()
                .child(
                    div()
                        .id("line")
                        .aria_id("line")
                        .flex()
                        .flex_row()
                        .child("Total: ")
                        .child("3"),
                )
                .child(
                    div()
                        .id("para")
                        .role(Role::Paragraph)
                        .aria_id("para")
                        .child("First line\nsecond line"),
                )
                .child("after")
                .child(
                    div()
                        .id("table")
                        .aria_id("table")
                        .child(row("r1", ["a", "b", "c"]))
                        .child(row("r2", ["d", "e", "f"])),
                )
                .child(
                    div().w(px(40.)).child(
                        div()
                            .id("cut")
                            .aria_id("cut")
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .child("A long title that does not fit"),
                    ),
                )
                .child(
                    div()
                        .id("hidden")
                        .aria_id("hidden")
                        .child("shown")
                        .child(div().hidden().child("not displayed"))
                        .child(div().invisible().child("invisible"))
                        .child(div().aria_hidden(true).child("aria hidden")),
                )
                .child(
                    div()
                        .id("anchor")
                        .aria_id("anchor")
                        .child("trigger")
                        .child(deferred(div().child("popup"))),
                )
                .child(div().track_focus(&self.focus).child("focused"))
                .child(div().id("empty").aria_id("empty"))
                .child(Probe {
                    seen: self.probe.clone(),
                })
        }
    }

    fn draw(cx: &mut VisualTestContext) {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
    }

    /// An element with an id around a child, which reports its global id: a selection's area.
    struct Area {
        child: crate::AnyElement,
        seen: Rc<RefCell<Option<GlobalElementId>>>,
    }

    impl Element for Area {
        type RequestLayoutState = ();
        type PrepaintState = ();

        fn id(&self) -> Option<ElementId> {
            Some("area".into())
        }

        fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
            None
        }

        fn request_layout(
            &mut self,
            _: Option<&GlobalElementId>,
            _: Option<&InspectorElementId>,
            window: &mut Window,
            cx: &mut App,
        ) -> (LayoutId, ()) {
            (self.child.request_layout(window, cx), ())
        }

        fn prepaint(
            &mut self,
            _: Option<&GlobalElementId>,
            _: Option<&InspectorElementId>,
            _: Bounds<Pixels>,
            _: &mut (),
            window: &mut Window,
            cx: &mut App,
        ) {
            self.child.prepaint(window, cx);
        }

        fn paint(
            &mut self,
            id: Option<&GlobalElementId>,
            _: Option<&InspectorElementId>,
            _: Bounds<Pixels>,
            _: &mut (),
            _: &mut (),
            window: &mut Window,
            cx: &mut App,
        ) {
            *self.seen.borrow_mut() = id.cloned();
            self.child.paint(window, cx);
        }
    }

    #[derive(Default)]
    struct Selectable {
        area: Rc<RefCell<Option<GlobalElementId>>>,
        shifted: Rc<std::cell::Cell<bool>>,
        without_intro: Rc<std::cell::Cell<bool>>,
    }

    impl Render for Selectable {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let mut content = div().flex().flex_col().w(px(400.));
            if self.shifted.get() {
                content = content.pt(px(30.));
            }
            if !self.without_intro.get() {
                content = content.child(div().id("intro").child("Hello world"));
            }
            let content = content
                .child(div().id("press").role(Role::Button).child("Press"))
                .child(
                    div()
                        .id("table")
                        .child(row("r1", ["a", "b", "c"]))
                        .child(row("r2", ["d", "e", "f"])),
                )
                .child(
                    div()
                        .id("amount")
                        .w(px(200.))
                        .text_right()
                        .child(crate::StyledText::new("12.50").in_box()),
                )
                .child(
                    div().w(px(40.)).child(
                        div()
                            .id("cut")
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .child("A long title that does not fit"),
                    ),
                )
                .child(div().id("off").user_select(false).child("not for copying"))
                .child(
                    div()
                        .id("named")
                        .role(Role::Row)
                        .flex()
                        .flex_row()
                        .children([
                            div()
                                .id("who")
                                .role(Role::Cell)
                                .flex()
                                .flex_row()
                                .child("ACC-1")
                                .child("LIVE"),
                            div().id("what").role(Role::Cell).child("9.50"),
                        ]),
                )
                .child(
                    div()
                        .id("on")
                        .role(Role::Button)
                        .child(div().user_select(true).child("a button to read")),
                );
            Area {
                child: content.into_any_element(),
                seen: self.area.clone(),
            }
        }
    }

    const HIGHLIGHT: crate::Hsla = crate::Hsla {
        h: 0.6,
        s: 1.,
        l: 0.5,
        a: 0.31,
    };

    /// Where a text painted in the last frame.
    fn painted(window: &Window, text: &str) -> Bounds<Pixels> {
        window
            .rendered_frame
            .text
            .runs
            .iter()
            .find(|run| run.text.as_ref() == text)
            .unwrap_or_else(|| panic!("{text:?} was painted"))
            .bounds
    }

    /// The first and the last place of a text painted in the last frame.
    fn ends(window: &Window, _: &GlobalElementId, text: &str) -> (TextPosition, TextPosition) {
        let run = window
            .rendered_frame
            .text
            .runs
            .iter()
            .find(|run| run.text.as_ref() == text)
            .unwrap_or_else(|| panic!("{text:?} was painted"));
        let len = run.layout.as_ref().expect("a text element's").len();
        let at = |index| TextPosition { run: run.id, index };
        (at(0), at(len))
    }

    /// The boxes painted in the selection's color, in window pixels.
    fn highlights(window: &Window) -> Vec<Bounds<Pixels>> {
        let scale = window.scale_factor();
        window
            .rendered_frame
            .scene
            .quads
            .iter()
            .filter(|quad| quad.background.solid == HIGHLIGHT)
            .map(|quad| quad.bounds.map(|value| px(value.0 / scale)))
            .collect()
    }

    // Astryx patch R54: a selection covers text in paint order, is painted behind it and is
    // copied as innerText joins it.
    #[crate::test]
    fn a_text_selection_is_painted_and_copied(cx: &mut TestAppContext) {
        let seen = Rc::new(RefCell::new(None));
        let (_, cx) = cx.add_window_view(|_, _| Selectable {
            area: seen.clone(),
            ..Selectable::default()
        });
        draw(cx);
        let area = seen.borrow().clone().expect("the area painted");

        // One text, from its first place to its last.
        cx.update(|window, _| {
            let (start, end) = ends(window, &area, "Hello world");
            assert_eq!((start.index, end.index), (0, 11));
            assert_eq!(start.run, end.run);
            assert_eq!(
                window.painted_text(start.run).as_deref(),
                Some("Hello world")
            );
            window.select_text(&area, start, end, HIGHLIGHT);
        });
        cx.run_until_parked();
        cx.update(|window, _| {
            assert_eq!(window.selected_text().as_deref(), Some("Hello world"));
            let boxes = highlights(window);
            assert_eq!(boxes.len(), 1, "{boxes:?}");
            let text = painted(window, "Hello world");
            assert!(
                (boxes[0].left() - text.left()).abs() < px(1.),
                "{boxes:?} {text:?}"
            );
            assert!(boxes[0].size.width > px(20.));
        });

        // From the middle of one text across a button and a row into the next row: the
        // button's text is left out, cells are a tab apart and rows a line.
        let select_across = |window: &mut Window, backwards: bool| {
            let (intro, _) = ends(window, &area, "Hello world");
            let (_, e) = ends(window, &area, "e");
            let start = TextPosition {
                run: intro.run,
                index: 6,
            };
            if backwards {
                window.select_text(&area, e, start, HIGHLIGHT);
            } else {
                window.select_text(&area, start, e, HIGHLIGHT);
            }
        };
        for backwards in [false, true] {
            cx.update(|window, _| select_across(window, backwards));
            cx.run_until_parked();
            cx.update(|window, _| {
                assert_eq!(
                    window.selected_text().as_deref(),
                    Some("world\na\tb\tc\nd\te"),
                    "backwards: {backwards}"
                );
                // "world", then a, b, c, d and e: the button has none.
                assert_eq!(highlights(window).len(), 6, "backwards: {backwards}");
            });
        }

        // A press on a control's text or on text kept out begins no selection; text let
        // back in inside a control does.
        cx.update(|window, _| {
            // A text's characters start at its box's start (the texts here are not
            // aligned), a little in from its top left corner.
            let on = |window: &Window, text: &str| {
                let corner = painted(window, text).origin;
                window.text_position_at(&area, corner + crate::point(px(4.), px(4.)))
            };
            assert!(on(window, "Hello world").is_some());
            assert_eq!(on(window, "Press"), None);
            // A press on the control is known for one; a press on text or beside it is not.
            let inside = |text: &str| painted(window, text).origin + crate::point(px(4.), px(4.));
            assert!(window.is_unselectable_at(&area, inside("Press")));
            assert!(window.is_unselectable_at(&area, inside("not for copying")));
            assert!(!window.is_unselectable_at(&area, inside("Hello world")));
            assert!(!window.is_unselectable_at(&area, crate::point(px(700.), px(500.))));
            assert_eq!(on(window, "not for copying"), None);
            assert!(on(window, "a button to read").is_some());
            assert_eq!(
                window.text_position_at(&area, crate::point(px(390.), px(3.))),
                None,
                "beside the text, on none"
            );
        });

        // A selection that reaches a truncated text's end copies all of it.
        cx.update(|window, _| {
            let (start, end) = ends(window, &area, "A long title that does not fit");
            assert!(end.index < 30, "it is displayed cut: {end:?}");
            window.select_text(&area, start, end, HIGHLIGHT);
        });
        cx.run_until_parked();
        cx.update(|window, _| {
            assert_eq!(
                window.selected_text().as_deref(),
                Some("A long title that does not fit")
            );
        });

        // Text aligned in a box wider than it is highlighted where it is painted.
        cx.update(|window, _| {
            let (start, end) = ends(window, &area, "12.50");
            assert_eq!((start.index, end.index), (0, 5));
            window.select_text(&area, start, end, HIGHLIGHT);
        });
        cx.run_until_parked();
        cx.update(|window, _| {
            let boxes = highlights(window);
            let text = painted(window, "12.50");
            assert_eq!(boxes.len(), 1);
            assert_eq!(text.size.width, px(200.));
            assert!(
                (boxes[0].right() - text.right()).abs() < px(1.),
                "{boxes:?}"
            );
            assert!(boxes[0].left() > text.left() + px(100.), "{boxes:?}");
            // And found there: the middle of the box is left of the number.
            let middle = window.closest_text_position(&area, text.center()).unwrap();
            assert_eq!(middle.index, 0);
            assert_eq!(window.selected_text().as_deref(), Some("12.50"));
        });

        // Everything the area holds that can be selected.
        cx.update(|window, _| {
            let (first, last) = window.text_range(&area).expect("the area has text");
            window.select_text(&area, first, last, HIGHLIGHT);
        });
        cx.run_until_parked();
        cx.update(|window, _| {
            assert_eq!(
                window.selected_text().as_deref(),
                Some(
                    "Hello world\na\tb\tc\nd\te\tf\n12.50\n\
                     A long title that does not fit\nACC-1 LIVE\t9.50\na button to read"
                ),
                "two texts of one cell are a space apart"
            );
        });

        cx.update(|window, _| window.clear_text_selection());
        cx.run_until_parked();
        cx.update(|window, _| {
            assert_eq!(window.selected_text(), None);
            assert!(highlights(window).is_empty());
            assert!(window.text_selection().is_none());
        });
    }

    // Astryx patch R54: a selection is of texts, not of places: it moves with them, and an
    // end that stops being painted is taken to be above what is.
    #[crate::test]
    fn a_text_selection_follows_its_text(cx: &mut TestAppContext) {
        let seen = Rc::new(RefCell::new(None));
        let shifted = Rc::new(std::cell::Cell::new(false));
        let without_intro = Rc::new(std::cell::Cell::new(false));
        let (_, cx) = cx.add_window_view(|_, _| Selectable {
            area: seen.clone(),
            shifted: shifted.clone(),
            without_intro: without_intro.clone(),
        });
        draw(cx);
        let area = seen.borrow().clone().expect("the area painted");
        cx.update(|window, _| {
            let (intro, _) = ends(window, &area, "Hello world");
            let (_, b) = ends(window, &area, "b");
            let start = TextPosition {
                run: intro.run,
                index: 6,
            };
            use std::cmp::Ordering;
            assert_eq!(
                window.compare_text_positions(&area, start, b),
                Some(Ordering::Less)
            );
            assert_eq!(
                window.compare_text_positions(&area, b, intro),
                Some(Ordering::Greater)
            );
            assert_eq!(
                window.compare_text_positions(&area, b, b),
                Some(Ordering::Equal)
            );
            window.select_text(&area, start, b, HIGHLIGHT);
            assert!(window.text_selection().is_some_and(|selection| {
                selection.is_in(&area) && !selection.is_collapsed() && selection.anchor() == start
            }));
        });
        cx.run_until_parked();
        let (before, top) = cx.update(|window, _| {
            assert_eq!(window.selected_text().as_deref(), Some("world\na\tb"));
            let boxes = highlights(window);
            (
                boxes.len(),
                boxes.iter().map(|b| b.top()).fold(px(1e6), Pixels::min),
            )
        });
        assert_eq!(before, 3);

        // The page moves under the selection.
        shifted.set(true);
        draw(cx);
        cx.update(|window, _| {
            assert_eq!(window.selected_text().as_deref(), Some("world\na\tb"));
            let boxes = highlights(window);
            assert_eq!(boxes.len(), 3);
            let moved = boxes.iter().map(|b| b.top()).fold(px(1e6), Pixels::min);
            assert_eq!(moved, top + px(30.));
        });

        // The text its start is in is no longer painted: what is painted up to its end
        // stays selected. The frame that finds this out asks for the next, which paints it.
        without_intro.set(true);
        draw(cx);
        cx.update(|window, cx| window.simulate_next_frame(cx));
        cx.run_until_parked();
        cx.update(|window, _| {
            assert_eq!(window.selected_text().as_deref(), Some("a\tb"));
            assert_eq!(highlights(window).len(), 2);
        });

        // And it is painted again.
        without_intro.set(false);
        draw(cx);
        cx.run_until_parked();
        cx.update(|window, _| {
            assert_eq!(window.selected_text().as_deref(), Some("world\na\tb"));
            assert_eq!(highlights(window).len(), 3);
        });
    }

    // Astryx patch R41: an element's text in paint order, joined as innerText joins it.
    #[crate::test]
    fn text_content_joins_an_elements_text_as_inner_text(cx: &mut TestAppContext) {
        let probe = Rc::new(RefCell::new(None));
        let (view, cx) = cx.add_window_view(|_, cx| Content {
            focus: cx.focus_handle(),
            probe: probe.clone(),
        });
        draw(cx);
        let by_name = |cx: &mut VisualTestContext, name: &str| {
            cx.update(|window, _| window.text_content_by_aria_id(name))
        };
        // Two text elements are two boxes; a paragraph is set apart by two breaks.
        assert_eq!(by_name(cx, "line").as_deref(), Some("Total: \n3"));
        assert_eq!(
            by_name(cx, "para").as_deref(),
            Some("First line\nsecond line"),
            "one element's own line breaks stay"
        );
        // A tab between a row's cells, a line break between rows.
        assert_eq!(by_name(cx, "table").as_deref(), Some("a\tb\tc\nd\te\tf"));
        assert_eq!(
            by_name(cx, "cut").as_deref(),
            Some("A long title that does not fit"),
            "the whole text, not the truncated line"
        );
        assert_eq!(
            by_name(cx, "hidden").as_deref(),
            Some("shown\naria hidden"),
            "what isn't painted isn't there; aria-hidden text is, as in innerText"
        );
        assert_eq!(
            by_name(cx, "anchor").as_deref(),
            Some("trigger"),
            "a deferred draw paints elsewhere, as a portal does"
        );
        assert_eq!(by_name(cx, "empty").as_deref(), Some(""));
        assert_eq!(by_name(cx, "nothing by this name"), None);
        assert_eq!(
            by_name(cx, "root").as_deref(),
            Some(
                "Total: \n3\n\nFirst line\nsecond line\n\nafter\na\tb\tc\nd\te\tf\n\
                 A long title that does not fit\nshown\naria hidden\ntrigger\nfocused\n\
                 painted by hand"
            )
        );
        // By focus handle, for an element without an id.
        let focus = view.read_with(cx, |view, _| view.focus.clone());
        assert_eq!(
            cx.update(|window, _| focus.text_content(window)).as_deref(),
            Some("focused")
        );
        // By global id, for an element that paints its text itself.
        let id = probe.borrow().clone().expect("the probe painted");
        assert_eq!(
            cx.update(|window, _| window.text_content(&id)).as_deref(),
            Some("painted by hand")
        );
    }

    struct Inner {
        renders: Rc<RefCell<usize>>,
    }

    impl Render for Inner {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            *self.renders.borrow_mut() += 1;
            div().id("inner").aria_id("inner").child("cached text")
        }
    }

    struct Outer {
        inner: Entity<Inner>,
        count: usize,
    }

    impl Render for Outer {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .id("outer")
                .aria_id("outer")
                .size_full()
                .child(format!("count {}", self.count))
                .child(
                    crate::AnyView::from(self.inner.clone())
                        .cached(StyleRefinement::default().w(px(200.)).h(px(40.))),
                )
        }
    }

    // Astryx patch R41: a cached view whose paint a frame reuses keeps its text.
    #[crate::test]
    fn a_reused_view_keeps_its_text(cx: &mut TestAppContext) {
        let renders = Rc::new(RefCell::new(0));
        let (outer, cx) = cx.add_window_view(|_, cx| Outer {
            inner: cx.new(|_| Inner {
                renders: renders.clone(),
            }),
            count: 0,
        });
        cx.run_until_parked();
        let read = |cx: &mut VisualTestContext| {
            cx.update(|window, _| window.text_content_by_aria_id("outer"))
        };
        assert_eq!(read(cx).as_deref(), Some("count 0\ncached text"));
        let renders_before = *renders.borrow();
        outer.update(cx, |outer, cx| {
            outer.count = 1;
            cx.notify();
        });
        cx.run_until_parked();
        assert_eq!(
            *renders.borrow(),
            renders_before,
            "the inner view was reused"
        );
        assert_eq!(read(cx).as_deref(), Some("count 1\ncached text"));
        assert_eq!(
            cx.update(|window, _| window.text_content_by_aria_id("inner"))
                .as_deref(),
            Some("cached text")
        );
    }

    fn tree(cx: &mut VisualTestContext) -> TreeUpdate {
        assert!(cx.activate_accessibility());
        draw(cx);
        cx.accessibility_tree().expect("a tree")
    }

    fn node(tree: &TreeUpdate, id: NodeId) -> &Node {
        &tree
            .nodes
            .iter()
            .find(|(own, _)| *own == id)
            .expect("a node by this id")
            .1
    }

    fn find<'a>(tree: &'a TreeUpdate, role: Role, label: &str) -> (NodeId, &'a Node) {
        tree.nodes
            .iter()
            .find(|(_, node)| node.role() == role && node.label() == Some(label))
            .map(|(id, node)| (*id, node))
            .unwrap_or_else(|| panic!("no {role:?} named {label:?}"))
    }

    /// Each child's text: a text node's value, else its role.
    fn children(tree: &TreeUpdate, of: &Node) -> Vec<String> {
        of.children()
            .iter()
            .map(|id| {
                let child = node(tree, *id);
                match (child.role(), child.value()) {
                    (Role::Label, Some(value)) => value.to_string(),
                    (role, _) => format!("{role:?}"),
                }
            })
            .collect()
    }

    struct Named;

    impl Render for Named {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .child(
                    div()
                        .id("save")
                        .role(Role::Button)
                        .child("Save")
                        .child(div().aria_hidden(true).child("Ctrl+S")),
                )
                .child(
                    div()
                        .id("close")
                        .role(Role::Button)
                        .aria_label("Close")
                        .child("X"),
                )
                .child(
                    div()
                        .id("delete")
                        .role(Role::Button)
                        .child(div().id("icon").role(Role::Image).aria_label("Delete"))
                        .child("draft"),
                )
                .child(
                    div()
                        .id("docs")
                        .role(Role::Link)
                        .child("Read")
                        .child(div().child("the docs")),
                )
                .child(
                    div()
                        .id("heading")
                        .role(Role::Heading)
                        .aria_label("Explicit heading")
                        .child("Painted heading"),
                )
                .child(div().id("plain").role(Role::Group).child("Not named"))
                .child(div().id("caption").role(Role::Label).child("Email"))
                .child(
                    div()
                        .id("labelled")
                        .role(Role::Label)
                        .aria_label("Explicit")
                        .child("Visible"),
                )
        }
    }

    // Astryx patch R41: a role that takes its name from its contents takes the text painted
    // inside it; explicit names stay.
    #[crate::test]
    fn names_come_from_contents(cx: &mut TestAppContext) {
        let (_, cx) = cx.add_window_view(|_, _| Named);
        let tree = tree(cx);
        let (_, save) = find(&tree, Role::Button, "Save");
        assert!(
            save.children().is_empty(),
            "a button's children are presentational: no text nodes"
        );
        find(&tree, Role::Button, "Close");
        find(&tree, Role::Button, "Delete draft");
        let (_, docs) = find(&tree, Role::Link, "Read the docs");
        assert_eq!(children(&tree, docs), ["Read", "the docs"]);
        let (_, heading) = find(&tree, Role::Heading, "Explicit heading");
        assert_eq!(children(&tree, heading), ["Painted heading"]);
        let (_, plain) = tree
            .nodes
            .iter()
            .find(|(_, node)| node.role() == Role::Group)
            .expect("the group");
        assert_eq!(
            plain.label(),
            None,
            "a group takes no name from its contents"
        );
        assert_eq!(children(&tree, plain), ["Not named"]);
        let caption = tree
            .nodes
            .iter()
            .find(|(_, node)| node.role() == Role::Label && node.value() == Some("Email"))
            .map(|(_, node)| node)
            .expect("a label takes its text as its value");
        assert_eq!(caption.label(), None);
        assert!(
            caption.children().is_empty(),
            "a label with a value holds its text"
        );
        let (_, labelled) = find(&tree, Role::Label, "Explicit");
        assert_eq!(labelled.value(), None, "an explicit label stays alone");
        assert_eq!(children(&tree, labelled), ["Visible"]);
        assert!(
            !tree
                .nodes
                .iter()
                .any(|(_, node)| node.value() == Some("Ctrl+S") || node.value() == Some("X")),
            "hidden text and a named button's text make no nodes"
        );
    }

    struct Related;

    impl Render for Related {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .child(
                    div()
                        .id("dialog")
                        .role(Role::Dialog)
                        .aria_labelled_by(["title"])
                        .aria_described_by(["body"])
                        .child(
                            div()
                                .id("title")
                                .role(Role::Group)
                                .aria_id("title")
                                .child("Settings"),
                        )
                        .child(
                            div()
                                .id("body")
                                .role(Role::Paragraph)
                                .aria_id("body")
                                .child("Changes save at once"),
                        ),
                )
                .child(
                    div()
                        .id("list")
                        .role(Role::List)
                        .aria_labelled_by(["fruit", "vegetables"]),
                )
                .child(
                    div()
                        .id("fruit")
                        .role(Role::Group)
                        .aria_id("fruit")
                        .aria_label("Fruit")
                        .child("ignored, the label names it"),
                )
                .child(
                    div()
                        .id("vegetables")
                        .role(Role::Group)
                        .aria_id("vegetables")
                        .child("and vegetables"),
                )
                .child(
                    div()
                        .id("kept")
                        .role(Role::Dialog)
                        .aria_label("Kept")
                        .aria_labelled_by(["title"])
                        .aria_description("Own description")
                        .aria_described_by(["body"]),
                )
        }
    }

    // Astryx patch R41: a node labelled or described by others takes their text, each read
    // by its own label or else its contents; explicit names and descriptions stay.
    #[crate::test]
    fn relations_read_their_targets_text(cx: &mut TestAppContext) {
        let (_, cx) = cx.add_window_view(|_, _| Related);
        let tree = tree(cx);
        let (_, dialog) = find(&tree, Role::Dialog, "Settings");
        assert_eq!(dialog.description(), Some("Changes save at once"));
        assert_eq!(
            node(&tree, dialog.labelled_by()[0]).label(),
            None,
            "the target keeps its own name: a group has none from its contents"
        );
        find(&tree, Role::List, "Fruit and vegetables");
        let (_, kept) = find(&tree, Role::Dialog, "Kept");
        assert_eq!(kept.description(), Some("Own description"));
    }

    struct Page {
        text: &'static str,
    }

    impl Render for Page {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().child("Top").child(
                div()
                    .id("page")
                    .role(Role::Group)
                    .aria_label("Page")
                    .child(self.text)
                    .child(div().id("go").role(Role::Button).child("Go"))
                    .child(div().child("Outro"))
                    .child(div().inert(true).child("Inert"))
                    .child("   ")
                    .child(
                        div()
                            .id("row")
                            .role(Role::Row)
                            .child(div().id("a").role(Role::Cell).child("A"))
                            .child(div().id("b").role(Role::Cell).child("B")),
                    ),
            )
        }
    }

    // Astryx patch R41: static text becomes text nodes, among its node's children in paint
    // order, with ids that stay while their element's text keeps its order.
    #[crate::test]
    fn static_text_becomes_text_nodes(cx: &mut TestAppContext) {
        let (page, cx) = cx.add_window_view(|_, _| Page { text: "Intro" });
        let tree = tree(cx);
        let root = node(&tree, NodeId(0));
        assert_eq!(children(&tree, root), ["Top", "Group"]);
        let (_, group) = find(&tree, Role::Group, "Page");
        assert_eq!(children(&tree, group), ["Intro", "Button", "Outro", "Row"]);
        let (_, row) = find(&tree, Role::Row, "A B");
        assert_eq!(children(&tree, row), ["Cell", "Cell"]);
        let (_, cell) = find(&tree, Role::Cell, "A");
        assert_eq!(children(&tree, cell), ["A"]);
        let id_of = |tree: &TreeUpdate, text: &str| {
            tree.nodes
                .iter()
                .find(|(_, node)| node.role() == Role::Label && node.value() == Some(text))
                .map(|(id, _)| *id)
        };
        let outro = id_of(&tree, "Outro").expect("the outro's node");
        page.update(cx, |page, cx| {
            page.text = "Introduction";
            cx.notify();
        });
        let next = tree_again(cx);
        assert_eq!(
            id_of(&next, "Outro"),
            Some(outro),
            "text nodes keep their ids"
        );
        assert!(id_of(&next, "Introduction").is_some());
        assert_eq!(id_of(&next, "Intro"), None);
    }

    fn tree_again(cx: &mut VisualTestContext) -> TreeUpdate {
        draw(cx);
        cx.accessibility_tree().expect("a tree")
    }
}
