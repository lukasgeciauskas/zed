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

use crate::{Bounds, FocusHandle, FocusId, GlobalElementId, Pixels, SharedString, Window};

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
#[derive(Clone, Debug)]
pub(crate) struct PaintedText {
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
}

/// Where a frame's text record stands, for a cached view's paint range.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct FrameTextIndex {
    runs: usize,
    spans: usize,
    aliases: usize,
}

impl FrameText {
    pub(crate) fn clear(&mut self) {
        self.runs.clear();
        self.spans.clear();
        self.aliases.clear();
    }

    pub(crate) fn index(&self) -> FrameTextIndex {
        FrameTextIndex {
            runs: self.runs.len(),
            spans: self.spans.len(),
            aliases: self.aliases.len(),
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
        let text = text.into();
        if text.is_empty() {
            return;
        }
        let hidden = self.inert_depth > 0 || self.aria_hidden_depth > 0;
        let before = self.text_recorder.pending.max(TextBreak::Line);
        self.text_recorder.pending = TextBreak::None;
        self.next_frame.text.runs.push(PaintedText {
            text,
            before,
            bounds,
            hidden,
        });
    }

    pub(crate) fn reset_text_recorder(&mut self) {
        self.text_recorder.pending = TextBreak::None;
        self.text_recorder.open.clear();
        self.text_recorder.rows.clear();
    }

    pub(crate) fn text_index(&self) -> FrameTextIndex {
        self.next_frame.text.index()
    }

    /// Copies a cached view's text record from the last frame.
    pub(crate) fn reuse_text(&mut self, range: Range<FrameTextIndex>) {
        self.next_frame.text.reuse(
            &self.rendered_frame.text,
            range,
            &mut self.text_recorder.pending,
        );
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
        index
    }

    /// Ends the span [`Self::open_text_span`] started.
    pub(crate) fn close_text_span(&mut self, index: usize) {
        let top = self.text_recorder.open.pop();
        debug_assert_eq!(top, Some(index), "text spans close in the order they open");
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
