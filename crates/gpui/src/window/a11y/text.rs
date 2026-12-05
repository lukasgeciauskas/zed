//! Names and text nodes from the text a frame painted (Astryx patch R41).
//!
//! Browsers name a node whose role takes its name from its contents (a button, a link, a
//! heading, a cell) by the text inside it, read `aria-labelledby` targets' text, and expose
//! every text node. GPUI builds its tree in prepaint from elements with an id and a role; when
//! the frame's tree is finished, this pass adds what the frame's painted text says
//! ([`FrameText`]):
//! - A node with no label that others label (`aria_labelled_by`) takes their text: each
//!   target's own label, else the text painted inside it, joined by spaces (accname's step
//!   2B). A node with no description that others describe takes theirs the same way.
//! - A node with no label whose role takes its name from its contents takes the text painted
//!   inside it, whitespace collapsed, a descendant node's own label standing in for that
//!   node's text and hidden text skipped (accname's steps 2C and 2F).
//! - A `Label` node with neither label nor value takes the text inside it as its value, as a
//!   `text!` element sets its own.
//! - Each text element painted where no node holds its text becomes a `Label` node with the
//!   text as its value, a child of the nearest node it painted inside (or the window's), among
//!   that node's children in paint order. Nodes whose children are presentational (a button,
//!   a checkbox, a tab, an option, an image, a slider) and nodes that hold their text
//!   themselves (a label with a value, a text field) take no text nodes; nor does blank or
//!   hidden text. A text node's id is derived from the nearest element with an id it painted
//!   inside and its place among that element's text, so it stays the same while that element's
//!   text keeps its order.
//!
//! A label, value or description set explicitly is never changed.

use std::hash::{Hash, Hasher};

use accesskit::{Node, NodeId, Rect, Role, TreeUpdate};
use gpui_util::collections::{FxHashMap, FxHashSet};

use super::ROOT_NODE_ID;
use crate::text_content::{FrameText, PaintedText};

/// Whether a role takes its name from its contents (WAI-ARIA's "name from: contents").
pub(crate) fn names_from_contents(role: Role) -> bool {
    matches!(
        role,
        Role::Button
            | Role::DefaultButton
            | Role::CheckBox
            | Role::RadioButton
            | Role::Switch
            | Role::Link
            | Role::MenuItem
            | Role::MenuItemCheckBox
            | Role::MenuItemRadio
            | Role::ListBoxOption
            | Role::MenuListOption
            | Role::Tab
            | Role::TreeItem
            | Role::Tooltip
            | Role::Cell
            | Role::GridCell
            | Role::ColumnHeader
            | Role::RowHeader
            | Role::Row
            | Role::Heading
            | Role::DisclosureTriangle
            | Role::Comment
            | Role::DocBackLink
            | Role::DocBiblioRef
            | Role::DocGlossRef
            | Role::DocNoteRef
    )
}

/// Whether a node's text is its own, so no text node goes inside it: its children are
/// presentational (WAI-ARIA's "children presentational: true"), or it is a text field.
fn holds_its_text(node: &Node) -> bool {
    match node.role() {
        Role::Label => node.value().is_some(),
        role => matches!(
            role,
            Role::Button
                | Role::DefaultButton
                | Role::CheckBox
                | Role::RadioButton
                | Role::Switch
                | Role::Tab
                | Role::ListBoxOption
                | Role::MenuListOption
                | Role::MenuItemCheckBox
                | Role::MenuItemRadio
                | Role::Image
                | Role::Meter
                | Role::ProgressIndicator
                | Role::ScrollBar
                | Role::Splitter
                | Role::Slider
                | Role::SpinButton
                | Role::Math
                | Role::DocPageBreak
                | Role::GraphicsSymbol
                | Role::TextRun
                | Role::LineBreak
                | Role::ListMarker
                | Role::Caret
                | Role::TextInput
                | Role::MultilineTextInput
                | Role::SearchInput
                | Role::DateInput
                | Role::DateTimeInput
                | Role::WeekInput
                | Role::MonthInput
                | Role::TimeInput
                | Role::EmailInput
                | Role::NumberInput
                | Role::PasswordInput
                | Role::PhoneNumberInput
                | Role::UrlInput
                | Role::EditableComboBox
                | Role::ColorWell
                | Role::Terminal
        ),
    }
}

/// Appends `text`'s words to `name`, one space between words: a name is a flat string.
fn push_words(name: &mut String, text: &str) {
    for word in text.split_whitespace() {
        if !name.is_empty() {
            name.push(' ');
        }
        name.push_str(word);
    }
}

fn push_runs(name: &mut String, runs: &[PaintedText]) {
    for run in runs.iter().filter(|run| !run.hidden) {
        push_words(name, &run.text);
    }
}

fn text_node_id(anchor: u64, ordinal: u32) -> NodeId {
    let mut hasher = std::hash::DefaultHasher::default();
    "gpui text node".hash(&mut hasher);
    anchor.hash(&mut hasher);
    ordinal.hash(&mut hasher);
    NodeId(hasher.finish())
}

enum Change {
    Label(String),
    Value(String),
    Description(String),
}

/// Adds names, values, descriptions and text nodes to a finished tree.
pub(crate) fn apply(update: &mut TreeUpdate, text: &FrameText, scale_factor: f32) {
    let nodes = &mut update.nodes;
    let index: FxHashMap<NodeId, usize> = nodes
        .iter()
        .enumerate()
        .map(|(ix, (id, _))| (*id, ix))
        .collect();
    // The span each node painted: the last its element recorded.
    let mut span_of: FxHashMap<NodeId, usize> = FxHashMap::default();
    for (ix, span) in text.spans.iter().enumerate() {
        if let Some(key) = span.key
            && index.contains_key(&NodeId(key))
        {
            span_of.insert(NodeId(key), ix);
        }
    }

    // Names, values and descriptions, worked out on the tree as built, then set.
    let mut changes = Vec::new();
    {
        let nodes = &*nodes;
        let own_label = |key: Option<u64>| {
            key.and_then(|key| index.get(&NodeId(key)))
                .and_then(|ix| nodes[*ix].1.label())
        };
        // The text inside a span, with each descendant node's own label standing in for
        // its text.
        let contents = |span_ix: usize| {
            let mut name = String::new();
            let span = &text.spans[span_ix];
            let mut position = span.runs.start;
            let mut inner_ix = span_ix + 1;
            while inner_ix < span.spans_end {
                let inner = &text.spans[inner_ix];
                if let Some(label) = own_label(inner.key) {
                    push_runs(&mut name, &text.runs[position..inner.runs.start]);
                    push_words(&mut name, label);
                    position = inner.runs.end;
                    inner_ix = inner.spans_end;
                } else {
                    inner_ix += 1;
                }
            }
            push_runs(&mut name, &text.runs[position..span.runs.end]);
            name
        };
        // A relation's target read as accname reads it: its own label, else its contents.
        let read_target = |id: &NodeId| -> Option<String> {
            let node = &nodes[*index.get(id)?].1;
            if let Some(label) = node.label() {
                return Some(label.to_string());
            }
            let from_contents = span_of.get(id).map(|span| contents(*span));
            from_contents
                .filter(|text| !text.is_empty())
                .or_else(|| node.value().map(|value| value.to_string()))
        };
        let read_targets = |ids: &[NodeId]| {
            let mut text = String::new();
            for id in ids {
                if let Some(target) = read_target(id) {
                    push_words(&mut text, &target);
                }
            }
            text
        };
        for (ix, (id, node)) in nodes.iter().enumerate() {
            if node.label().is_none() {
                let mut name = read_targets(node.labelled_by());
                if name.is_empty()
                    && names_from_contents(node.role())
                    && let Some(span) = span_of.get(id)
                {
                    name = contents(*span);
                }
                if !name.is_empty() {
                    changes.push((ix, Change::Label(name)));
                } else if node.role() == Role::Label
                    && node.value().is_none()
                    && let Some(span) = span_of.get(id)
                {
                    let value = contents(*span);
                    if !value.is_empty() {
                        changes.push((ix, Change::Value(value)));
                    }
                }
            }
            if node.description().is_none() && !node.described_by().is_empty() {
                let description = read_targets(node.described_by());
                if !description.is_empty() {
                    changes.push((ix, Change::Description(description)));
                }
            }
        }
    }
    for (ix, change) in changes {
        let node = &mut nodes[ix].1;
        match change {
            Change::Label(label) => node.set_label(label),
            Change::Value(value) => node.set_value(value),
            Change::Description(description) => node.set_description(description),
        }
    }

    // Text nodes: each run goes inside the innermost node it painted in.
    let Some(&root_ix) = index.get(&ROOT_NODE_ID) else {
        return;
    };
    struct Open {
        span: usize,
        node: Option<usize>,
        /// It, or a node around it, holds its text.
        quiet: bool,
    }
    let mut seen: FxHashSet<NodeId> = index.keys().copied().collect();
    let mut stack: Vec<Open> = Vec::new();
    let mut next_span = 0;
    let mut ordinals = vec![0u32; text.spans.len()];
    let mut root_ordinal = 0u32;
    let mut text_nodes: Vec<(NodeId, Node)> = Vec::new();
    // For each node taking text nodes, where each paints: (run, text node).
    let mut placed: FxHashMap<usize, Vec<(usize, NodeId)>> = FxHashMap::default();
    for (run_ix, run) in text.runs.iter().enumerate() {
        while next_span < text.spans.len() && text.spans[next_span].runs.start <= run_ix {
            while stack
                .last()
                .is_some_and(|open| next_span >= text.spans[open.span].spans_end)
            {
                stack.pop();
            }
            let span = &text.spans[next_span];
            let node = span
                .key
                .and_then(|key| index.get(&NodeId(key)).copied())
                .filter(|ix| span_of.get(&nodes[*ix].0) == Some(&next_span));
            let quiet = stack.last().is_some_and(|open| open.quiet)
                || node.is_some_and(|ix| holds_its_text(&nodes[ix].1));
            stack.push(Open {
                span: next_span,
                node,
                quiet,
            });
            next_span += 1;
        }
        while stack
            .last()
            .is_some_and(|open| text.spans[open.span].runs.end <= run_ix)
        {
            stack.pop();
        }
        if run.hidden || run.text.trim().is_empty() || stack.last().is_some_and(|open| open.quiet) {
            continue;
        }
        let parent = stack
            .iter()
            .rev()
            .find_map(|open| open.node)
            .unwrap_or(root_ix);
        let anchor = stack
            .iter()
            .rev()
            .find_map(|open| text.spans[open.span].key.map(|key| (open.span, key)));
        let id = match anchor {
            Some((span, key)) => {
                ordinals[span] += 1;
                text_node_id(key, ordinals[span])
            }
            None => {
                root_ordinal += 1;
                text_node_id(ROOT_NODE_ID.0, root_ordinal)
            }
        };
        if !seen.insert(id) {
            continue;
        }
        let mut node = Node::new(Role::Label);
        node.set_value(run.text.to_string());
        let bounds = run.bounds;
        node.set_bounds(Rect {
            x0: (bounds.origin.x.0 * scale_factor) as f64,
            y0: (bounds.origin.y.0 * scale_factor) as f64,
            x1: ((bounds.origin.x.0 + bounds.size.width.0) * scale_factor) as f64,
            y1: ((bounds.origin.y.0 + bounds.size.height.0) * scale_factor) as f64,
        });
        text_nodes.push((id, node));
        placed.entry(parent).or_default().push((run_ix, id));
    }
    // Each among its parent's children in paint order: before the first child painted
    // after it.
    for (parent, texts) in placed {
        let node = &mut nodes[parent].1;
        let mut children = Vec::with_capacity(node.children().len() + texts.len());
        let mut texts = texts.into_iter().peekable();
        for child in node.children() {
            if let Some(span) = span_of.get(child) {
                let start = text.spans[*span].runs.start;
                while let Some((_, id)) = texts.next_if(|(run, _)| *run < start) {
                    children.push(id);
                }
            }
            children.push(*child);
        }
        children.extend(texts.map(|(_, id)| id));
        node.set_children(children);
    }
    nodes.extend(text_nodes);
}
