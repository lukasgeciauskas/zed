//! The accessibility tree as ARIA DOM, the half with no DOM in it (Astryx patch R44), so it
//! is tested natively: which element, role, name, states, values and relations each
//! AccessKit node becomes, and where it is placed.
//!
//! The roles follow Chromium's, which AccessKit's are modelled on: the ARIA role a browser
//! maps to each (Blink's `ax_object.cc` role table, in reverse), and none for roles ARIA
//! has no word for, which are generic containers (`Pane`, `LayoutTable`) or are
//! written as their text. The states are WAI-ARIA 1.2's, plus `aria-description` (1.3).

use accesskit::{
    Action, AriaCurrent, AutoComplete, HasPopup, Invalid, Live, Node, NodeId, Orientation, Rect,
    Role, SortDirection, Toggled,
};

/// The prefix of each mirrored element's `id`: relations name nodes by it.
pub(crate) const ID_PREFIX: &str = "gpui-a11y-";

/// The `id` of a node's element.
pub(crate) fn dom_id(id: NodeId) -> String {
    format!("{ID_PREFIX}{}", id.0)
}

/// The node an element's `id` names.
pub(crate) fn node_id_of(dom_id: &str) -> Option<NodeId> {
    dom_id.strip_prefix(ID_PREFIX)?.parse().ok().map(NodeId)
}

/// A rectangle in CSS pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct CssRect {
    pub(crate) left: f64,
    pub(crate) top: f64,
    pub(crate) width: f64,
    pub(crate) height: f64,
}

impl CssRect {
    /// AccessKit bounds (device pixels, the window's) in CSS pixels.
    pub(crate) fn from_bounds(bounds: Rect, scale_factor: f64) -> Self {
        let scale = if scale_factor > 0. { scale_factor } else { 1. };
        Self {
            left: bounds.x0 / scale,
            top: bounds.y0 / scale,
            width: (bounds.x1 - bounds.x0).max(0.) / scale,
            height: (bounds.y1 - bounds.y0).max(0.) / scale,
        }
    }

    /// This rectangle from an origin: an absolutely positioned child of an element at
    /// `origin`.
    pub(crate) fn relative_to(self, origin: (f64, f64)) -> Self {
        Self {
            left: self.left - origin.0,
            top: self.top - origin.1,
            ..self
        }
    }
}

/// How a node is written as a DOM element.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Mirrored {
    /// `div`, or `span` for text.
    pub(crate) tag: &'static str,
    /// Its attributes, in a fixed order, without `id`, `style` and `tabindex`.
    pub(crate) attributes: Vec<(&'static str, String)>,
    /// The text it holds, before its children.
    pub(crate) text: Option<String>,
    /// Whether it can take the focus (`tabindex="-1"`): the node supports `Focus`.
    pub(crate) focusable: bool,
}

/// The ARIA role a node of `role` is written with, or none for a generic element (a
/// `div` without a role) and for text.
pub(crate) fn aria_role(role: Role) -> Option<&'static str> {
    use Role::*;
    Some(match role {
        Cell => "cell",
        Image | Canvas | SvgRoot => "img",
        Link => "link",
        Row => "row",
        ListItem => "listitem",
        TreeItem => "treeitem",
        ListBoxOption | MenuListOption => "option",
        MenuItem => "menuitem",
        Paragraph => "paragraph",
        CheckBox => "checkbox",
        RadioButton => "radio",
        TextInput | MultilineTextInput | DateInput | DateTimeInput | WeekInput | MonthInput
        | TimeInput | EmailInput | PasswordInput | PhoneNumberInput | UrlInput => "textbox",
        Button | DefaultButton | DisclosureTriangle => "button",
        RowHeader => "rowheader",
        ColumnHeader => "columnheader",
        RowGroup => "rowgroup",
        List | DescriptionList => "list",
        Table => "table",
        Switch => "switch",
        Menu => "menu",
        SearchInput => "searchbox",
        NumberInput | SpinButton => "spinbutton",
        Alert => "alert",
        AlertDialog => "alertdialog",
        Application => "application",
        Article => "article",
        Banner => "banner",
        Blockquote => "blockquote",
        Caption | FigureCaption => "caption",
        Code => "code",
        ComboBox | EditableComboBox => "combobox",
        Complementary => "complementary",
        Comment => "comment",
        ContentDeletion => "deletion",
        ContentInsertion => "insertion",
        ContentInfo => "contentinfo",
        Definition => "definition",
        Details | Group | Audio | Video => "group",
        Dialog => "dialog",
        Document => "document",
        Emphasis => "emphasis",
        Feed => "feed",
        Figure => "figure",
        Form => "form",
        Grid | ListGrid => "grid",
        GridCell => "gridcell",
        Heading => "heading",
        ListBox | MenuListPopup => "listbox",
        Log => "log",
        Main => "main",
        Mark => "mark",
        Marquee => "marquee",
        Math => "math",
        MenuBar => "menubar",
        MenuItemCheckBox => "menuitemcheckbox",
        MenuItemRadio => "menuitemradio",
        Meter => "meter",
        Navigation => "navigation",
        Note => "note",
        ProgressIndicator => "progressbar",
        RadioGroup => "radiogroup",
        Region => "region",
        ScrollBar => "scrollbar",
        Search => "search",
        Slider => "slider",
        Splitter => "separator",
        Status => "status",
        Strong => "strong",
        Suggestion => "suggestion",
        Tab => "tab",
        TabList => "tablist",
        TabPanel => "tabpanel",
        Term => "term",
        Time => "time",
        Timer => "timer",
        Toolbar => "toolbar",
        Tooltip => "tooltip",
        Tree => "tree",
        TreeGrid => "treegrid",
        Terminal => "log",
        GraphicsDocument => "graphics-document",
        GraphicsObject => "graphics-object",
        GraphicsSymbol => "graphics-symbol",
        DocAbstract => "doc-abstract",
        DocAcknowledgements => "doc-acknowledgments",
        DocAfterword => "doc-afterword",
        DocAppendix => "doc-appendix",
        DocBackLink => "doc-backlink",
        DocBiblioEntry => "doc-biblioentry",
        DocBibliography => "doc-bibliography",
        DocBiblioRef => "doc-biblioref",
        DocChapter => "doc-chapter",
        DocColophon => "doc-colophon",
        DocConclusion => "doc-conclusion",
        DocCover => "doc-cover",
        DocCredit => "doc-credit",
        DocCredits => "doc-credits",
        DocDedication => "doc-dedication",
        DocEndnote => "doc-endnote",
        DocEndnotes => "doc-endnotes",
        DocEpigraph => "doc-epigraph",
        DocEpilogue => "doc-epilogue",
        DocErrata => "doc-errata",
        DocExample => "doc-example",
        DocFootnote => "doc-footnote",
        DocForeword => "doc-foreword",
        DocGlossary => "doc-glossary",
        DocGlossRef => "doc-glossref",
        DocIndex => "doc-index",
        DocIntroduction => "doc-introduction",
        DocNoteRef => "doc-noteref",
        DocNotice => "doc-notice",
        DocPageBreak => "doc-pagebreak",
        DocPageFooter => "doc-pagefooter",
        DocPageHeader => "doc-pageheader",
        DocPageList => "doc-pagelist",
        DocPart => "doc-part",
        DocPreface => "doc-preface",
        DocPrologue => "doc-prologue",
        DocPullquote => "doc-pullquote",
        DocQna => "doc-qna",
        DocSubtitle => "doc-subtitle",
        DocTip => "doc-tip",
        DocToc => "doc-toc",
        // A named section is a region landmark, as `<section>` is.
        Section => "region",
        // Generic: ARIA has no word for them, or they are what their text says.
        Unknown
        | TextRun
        | Label
        | ListMarker
        | GenericContainer
        | Pane
        | LayoutTableCell
        | LayoutTableRow
        | LayoutTable
        | Abbr
        | Caret
        | ColorWell
        | EmbeddedObject
        | Footer
        | Header
        | Iframe
        | IframePresentational
        | ImeCandidate
        | Keyboard
        | Legend
        | LineBreak
        | PluginObject
        | RootWebArea
        | Ruby
        | RubyAnnotation
        | ScrollView
        | SectionFooter
        | SectionHeader
        | TitleBar
        | WebView
        | Window
        | PdfActionableHighlight
        | PdfRoot => return None,
    })
}

/// Whether focus on a node of `role` belongs in a text field: the platform's text input
/// (the hidden textarea IMEs edit) keeps the focus there rather than the mirrored element.
pub(crate) fn is_text_field(role: Role) -> bool {
    use Role::*;
    matches!(
        role,
        TextInput
            | MultilineTextInput
            | SearchInput
            | DateInput
            | DateTimeInput
            | WeekInput
            | MonthInput
            | TimeInput
            | EmailInput
            | NumberInput
            | PasswordInput
            | PhoneNumberInput
            | UrlInput
            | EditableComboBox
    )
}

/// Whether a node of `role` is text, written as a `span` holding it with no role: a
/// text run or a label (Astryx patch R41's text nodes are labels holding their text as
/// their value).
fn is_text(role: Role) -> bool {
    matches!(role, Role::Label | Role::TextRun | Role::ListMarker)
}

/// Whether a node of `role` takes a numeric value (`aria-valuenow`).
fn is_range(role: Role) -> bool {
    use Role::*;
    matches!(
        role,
        Slider | ProgressIndicator | Meter | ScrollBar | SpinButton | NumberInput | Splitter
    )
}

/// Whether a node of `role` shows its value as its text, as a text field or a combobox does.
fn value_is_text(role: Role) -> bool {
    is_text_field(role) || matches!(role, Role::ComboBox)
}

/// Whether a toggled node of `role` is pressed (`aria-pressed`) rather than checked.
fn toggles_pressed(role: Role) -> bool {
    matches!(role, Role::Button | Role::DefaultButton)
}

fn ids(ids: &[NodeId]) -> Option<String> {
    (!ids.is_empty()).then(|| {
        ids.iter()
            .map(|id| dom_id(*id))
            .collect::<Vec<_>>()
            .join(" ")
    })
}

fn number(value: f64) -> String {
    if value.fract() == 0. && value.abs() < 1e15 {
        format!("{}", value as i64)
    } else {
        format!("{value}")
    }
}

/// How `node` is written as a DOM element. `owns` are the `id`s of elements outside the
/// mirror that belong under it in the accessibility tree (`aria-owns`): a platform
/// element shown at its bounds (Astryx patches R45 and R46). A node a credential field's
/// real `<input>` stands in for (`stand_in`) is written as a generic element owning it,
/// its name and states on the input instead.
pub(crate) fn mirror(node: &Node, owns: &[String], stand_in: bool) -> Mirrored {
    let role = node.role();
    let mut attributes: Vec<(&'static str, String)> = Vec::new();
    let mut add = |name: &'static str, value: Option<String>| {
        if let Some(value) = value {
            attributes.push((name, value));
        }
    };
    let mut owned: Vec<String> = node.owns().iter().map(|id| dom_id(*id)).collect();
    owned.extend(owns.iter().cloned());
    let owned = (!owned.is_empty()).then(|| owned.join(" "));

    if stand_in {
        add("aria-owns", owned);
        return Mirrored {
            tag: "div",
            attributes,
            text: None,
            focusable: false,
        };
    }

    if is_text(role) && node.children().is_empty() {
        // Text: what it says, with no role (a label's name is its text).
        let text = node.value().or(node.label()).map(str::to_string);
        add("lang", node.language().map(str::to_string));
        add("aria-hidden", node.is_hidden().then(|| "true".into()));
        return Mirrored {
            tag: "span",
            attributes,
            text,
            focusable: false,
        };
    }

    add("role", aria_role(role).map(str::to_string));
    // A section is a landmark only when named, as `<section>` is.
    if role == Role::Section && node.label().is_none() && node.labelled_by().is_empty() {
        attributes.clear();
    }
    let mut add = |name: &'static str, value: Option<String>| {
        if let Some(value) = value {
            attributes.push((name, value));
        }
    };
    add(
        "aria-roledescription",
        node.role_description().map(str::to_string),
    );
    add("aria-label", node.label().map(str::to_string));
    add("aria-labelledby", ids(node.labelled_by()));
    add("aria-description", node.description().map(str::to_string));
    add("aria-describedby", ids(node.described_by()));
    add("aria-controls", ids(node.controls()));
    add("aria-owns", owned);
    add("aria-flowto", ids(node.flow_to()));
    add("aria-details", ids(node.details()));
    add("aria-errormessage", node.error_message().map(dom_id));
    add(
        "aria-activedescendant",
        node.active_descendant().map(dom_id),
    );
    add("aria-level", node.level().map(|level| level.to_string()));
    add(
        "aria-posinset",
        node.position_in_set().map(|p| p.to_string()),
    );
    add("aria-setsize", node.size_of_set().map(|s| s.to_string()));
    add("aria-rowcount", node.row_count().map(|c| c.to_string()));
    add("aria-colcount", node.column_count().map(|c| c.to_string()));
    // AccessKit counts rows and columns from 0, ARIA from 1.
    add(
        "aria-rowindex",
        node.row_index().map(|i| (i + 1).to_string()),
    );
    add(
        "aria-colindex",
        node.column_index().map(|i| (i + 1).to_string()),
    );
    add("aria-rowspan", node.row_span().map(|s| s.to_string()));
    add("aria-colspan", node.column_span().map(|s| s.to_string()));
    add(
        "aria-expanded",
        node.is_expanded().map(|expanded| expanded.to_string()),
    );
    add(
        "aria-selected",
        node.is_selected().map(|selected| selected.to_string()),
    );
    if let Some(toggled) = node.toggled() {
        let value = match toggled {
            Toggled::True => "true",
            Toggled::False => "false",
            Toggled::Mixed => "mixed",
        };
        let name = if toggles_pressed(role) {
            "aria-pressed"
        } else {
            "aria-checked"
        };
        add(name, Some(value.into()));
    }
    add(
        "aria-current",
        node.aria_current().and_then(|current| {
            Some(
                match current {
                    AriaCurrent::False => return None,
                    AriaCurrent::True => "true",
                    AriaCurrent::Page => "page",
                    AriaCurrent::Step => "step",
                    AriaCurrent::Location => "location",
                    AriaCurrent::Date => "date",
                    AriaCurrent::Time => "time",
                }
                .into(),
            )
        }),
    );
    add("aria-disabled", node.is_disabled().then(|| "true".into()));
    add("aria-readonly", node.is_read_only().then(|| "true".into()));
    add("aria-required", node.is_required().then(|| "true".into()));
    add(
        "aria-invalid",
        node.invalid().map(|invalid| {
            match invalid {
                Invalid::True => "true",
                Invalid::Grammar => "grammar",
                Invalid::Spelling => "spelling",
            }
            .into()
        }),
    );
    add("aria-busy", node.is_busy().then(|| "true".into()));
    add("aria-modal", node.is_modal().then(|| "true".into()));
    add(
        "aria-multiselectable",
        node.is_multiselectable().then(|| "true".into()),
    );
    add(
        "aria-multiline",
        (role == Role::MultilineTextInput).then(|| "true".into()),
    );
    add("aria-hidden", node.is_hidden().then(|| "true".into()));
    add(
        "aria-haspopup",
        node.has_popup().map(|popup| {
            match popup {
                HasPopup::Menu => "menu",
                HasPopup::Listbox => "listbox",
                HasPopup::Tree => "tree",
                HasPopup::Grid => "grid",
                HasPopup::Dialog => "dialog",
            }
            .into()
        }),
    );
    add(
        "aria-autocomplete",
        node.auto_complete().map(|complete| {
            match complete {
                AutoComplete::Inline => "inline",
                AutoComplete::List => "list",
                AutoComplete::Both => "both",
            }
            .into()
        }),
    );
    add(
        "aria-sort",
        node.sort_direction().map(|sort| {
            match sort {
                SortDirection::Ascending => "ascending",
                SortDirection::Descending => "descending",
                SortDirection::Other => "other",
            }
            .into()
        }),
    );
    add(
        "aria-orientation",
        node.orientation().map(|orientation| {
            match orientation {
                Orientation::Horizontal => "horizontal",
                Orientation::Vertical => "vertical",
            }
            .into()
        }),
    );
    add("aria-placeholder", node.placeholder().map(str::to_string));
    add(
        "aria-keyshortcuts",
        node.keyboard_shortcut().map(str::to_string),
    );
    if is_range(role) {
        add("aria-valuenow", node.numeric_value().map(number));
        add("aria-valuemin", node.min_numeric_value().map(number));
        add("aria-valuemax", node.max_numeric_value().map(number));
        add("aria-valuetext", node.value().map(str::to_string));
    }
    add(
        "aria-live",
        node.live().map(|live| {
            match live {
                Live::Off => "off",
                Live::Polite => "polite",
                Live::Assertive => "assertive",
            }
            .into()
        }),
    );
    add("aria-atomic", node.is_live_atomic().then(|| "true".into()));
    add("lang", node.language().map(str::to_string));

    // A field shows its text as its value; a password never.
    let text = if value_is_text(role) {
        node.value().map(|value| {
            if role == Role::PasswordInput {
                "\u{2022}".repeat(value.chars().count())
            } else {
                value.to_string()
            }
        })
    } else {
        None
    };
    Mirrored {
        tag: "div",
        attributes,
        text,
        focusable: node.supports_action(Action::Focus),
    }
}

/// The ARIA a real field takes from the node it stands for: the platform's text input (the
/// hidden textarea IMEs edit) while a text field has the focus, or a credential field's
/// `<input>` (Astryx patch R45). Its role, when it has to say more than "text field",
/// its name and description, relations and states.
pub(crate) fn field_attributes(node: &Node, native_textbox: bool) -> Vec<(&'static str, String)> {
    let role = node.role();
    let mut attributes = Vec::new();
    let mut add = |name: &'static str, value: Option<String>| {
        if let Some(value) = value {
            attributes.push((name, value));
        }
    };
    let role_name = match role {
        Role::SearchInput => Some("searchbox"),
        Role::NumberInput | Role::SpinButton => Some("spinbutton"),
        Role::ComboBox | Role::EditableComboBox => Some("combobox"),
        _ => None,
    };
    if !native_textbox || role_name.is_some() {
        add("role", role_name.or(aria_role(role)).map(str::to_string));
    }
    add("aria-label", node.label().map(str::to_string));
    add("aria-labelledby", ids(node.labelled_by()));
    add("aria-description", node.description().map(str::to_string));
    add("aria-describedby", ids(node.described_by()));
    add("aria-controls", ids(node.controls()));
    add(
        "aria-activedescendant",
        node.active_descendant().map(dom_id),
    );
    add("aria-errormessage", node.error_message().map(dom_id));
    add(
        "aria-expanded",
        node.is_expanded().map(|expanded| expanded.to_string()),
    );
    add(
        "aria-haspopup",
        node.has_popup().map(|popup| {
            match popup {
                HasPopup::Menu => "menu",
                HasPopup::Listbox => "listbox",
                HasPopup::Tree => "tree",
                HasPopup::Grid => "grid",
                HasPopup::Dialog => "dialog",
            }
            .into()
        }),
    );
    add(
        "aria-autocomplete",
        node.auto_complete().map(|complete| {
            match complete {
                AutoComplete::Inline => "inline",
                AutoComplete::List => "list",
                AutoComplete::Both => "both",
            }
            .into()
        }),
    );
    add("aria-disabled", node.is_disabled().then(|| "true".into()));
    add("aria-readonly", node.is_read_only().then(|| "true".into()));
    add("aria-required", node.is_required().then(|| "true".into()));
    add(
        "aria-invalid",
        node.invalid().map(|invalid| {
            match invalid {
                Invalid::True => "true",
                Invalid::Grammar => "grammar",
                Invalid::Spelling => "spelling",
            }
            .into()
        }),
    );
    add(
        "aria-multiline",
        Some((role == Role::MultilineTextInput).to_string()),
    );
    add("aria-placeholder", node.placeholder().map(str::to_string));
    add(
        "aria-keyshortcuts",
        node.keyboard_shortcut().map(str::to_string),
    );
    add(
        "aria-roledescription",
        node.role_description().map(str::to_string),
    );
    if is_range(role) {
        add("aria-valuenow", node.numeric_value().map(number));
        add("aria-valuemin", node.min_numeric_value().map(number));
        add("aria-valuemax", node.max_numeric_value().map(number));
    }
    attributes
}

/// Every attribute [`field_attributes`] can set (the tests hold it to that).
#[cfg(test)]
pub(crate) const FIELD_ATTRIBUTES: &[&str] = &[
    "role",
    "aria-label",
    "aria-labelledby",
    "aria-description",
    "aria-describedby",
    "aria-controls",
    "aria-activedescendant",
    "aria-errormessage",
    "aria-expanded",
    "aria-haspopup",
    "aria-autocomplete",
    "aria-disabled",
    "aria-readonly",
    "aria-required",
    "aria-invalid",
    "aria-multiline",
    "aria-placeholder",
    "aria-keyshortcuts",
    "aria-roledescription",
    "aria-valuenow",
    "aria-valuemin",
    "aria-valuemax",
];

/// The changes from `old` attributes to `new`: each to set, then each to remove.
pub(crate) fn attribute_changes<'a>(
    old: &'a [(&'static str, String)],
    new: &'a [(&'static str, String)],
) -> (Vec<(&'static str, &'a str)>, Vec<&'static str>) {
    let set = new
        .iter()
        .filter(|(name, value)| {
            old.iter()
                .find(|(old_name, _)| old_name == name)
                .is_none_or(|(_, old_value)| old_value != value)
        })
        .map(|(name, value)| (*name, value.as_str()))
        .collect();
    let remove = old
        .iter()
        .filter(|(name, _)| !new.iter().any(|(new_name, _)| new_name == name))
        .map(|(name, _)| *name)
        .collect();
    (set, remove)
}

/// Merges an update's nodes into `nodes` with AccessKit's semantics (a node in the update
/// replaces the one with its id; the rest stay), keeping `claims` the nodes that name an
/// active descendant, and says whether the tree's shape may have changed: a node is new or
/// its children changed. While it has not (a scroll's frames move the same nodes), the
/// root reaches what it reached before (`reachable`), so the mirror need not work it out
/// again.
pub(crate) fn merge<S: std::hash::BuildHasher>(
    nodes: &mut std::collections::HashMap<NodeId, Node, S>,
    claims: &mut std::collections::HashSet<NodeId, S>,
    update: impl IntoIterator<Item = (NodeId, Node)>,
) -> bool {
    use std::collections::hash_map::Entry;
    let mut reshaped = false;
    for (id, node) in update {
        let claims_now = node.active_descendant().is_some();
        let claimed = match nodes.entry(id) {
            Entry::Occupied(mut was) => {
                reshaped |= was.get().children() != node.children();
                was.insert(node).active_descendant().is_some()
            }
            Entry::Vacant(slot) => {
                reshaped = true;
                slot.insert(node);
                false
            }
        };
        if claims_now && !claimed {
            claims.insert(id);
        } else if claimed && !claims_now {
            claims.remove(&id);
        }
    }
    reshaped
}

/// The nodes `root` reaches through the children of `nodes`, itself included.
pub(crate) fn reachable<S: std::hash::BuildHasher + Default>(
    root: NodeId,
    nodes: &std::collections::HashMap<NodeId, Node, S>,
) -> std::collections::HashSet<NodeId, S> {
    let mut reached =
        std::collections::HashSet::with_capacity_and_hasher(nodes.len(), S::default());
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        if !reached.insert(id) {
            continue;
        }
        if let Some(node) = nodes.get(&id) {
            stack.extend(node.children().iter().copied());
        }
    }
    reached
}

/// The element that takes the platform's focus for a tree whose focus is `focus`: the node
/// whose active descendant it is, when one names it (the container keeps the focus and
/// points at it with `aria-activedescendant`), else `focus` itself.
pub(crate) fn focus_owner<'a>(
    focus: NodeId,
    nodes: impl IntoIterator<Item = (&'a NodeId, &'a Node)>,
) -> NodeId {
    nodes
        .into_iter()
        .find(|(id, node)| **id != focus && node.active_descendant() == Some(focus))
        .map(|(id, _)| *id)
        .unwrap_or(focus)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A random tree of up to `size` nodes under node 0, each with bounds, some naming an
    /// active descendant.
    fn random_tree(seed: &mut u64, size: u64) -> Vec<(NodeId, Node)> {
        let mut next = move || {
            *seed ^= *seed << 13;
            *seed ^= *seed >> 7;
            *seed ^= *seed << 17;
            *seed
        };
        let count = 1 + next() % size;
        let mut children: Vec<Vec<NodeId>> = vec![Vec::new(); count as usize];
        for id in 1..count {
            let parent = next() % id;
            children[parent as usize].push(NodeId(id));
        }
        (0..count)
            .map(|id| {
                let mut node = Node::new(if id == 0 {
                    Role::Window
                } else {
                    Role::GenericContainer
                });
                node.set_children(children[id as usize].clone());
                let y = (next() % 1000) as f64;
                node.set_bounds(Rect::new(0., y, 100., y + 20.));
                if next() % 7 == 0 {
                    node.set_active_descendant(NodeId(next() % count));
                }
                (NodeId(id), node)
            })
            .collect()
    }

    /// The mirror's bookkeeping across updates (Astryx patch R81): `merge` says the shape is
    /// kept only when the root reaches what it reached and nothing else is held (so the
    /// mirror's pass over every node can be skipped), and `claims` is always the nodes that
    /// name an active descendant, so the focus's owner found among them is the one found
    /// among every node.
    #[test]
    fn a_kept_shape_reaches_what_it_reached_and_claims_follow_the_nodes() {
        use std::collections::{HashMap, HashSet};
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut kept_shapes = 0;
        for round in 0..400 {
            let mut nodes: HashMap<NodeId, Node> = HashMap::new();
            let mut claims: HashSet<NodeId> = HashSet::new();
            assert!(
                merge(&mut nodes, &mut claims, random_tree(&mut seed, 60)),
                "the first tree is new"
            );
            let root = NodeId(0);
            let before = reachable(root, &nodes);
            nodes.retain(|id, _| before.contains(id));
            claims.retain(|id| before.contains(id));
            // The next frame: the same tree moved (a scroll), or a new one.
            let next = if round % 2 == 0 {
                nodes
                    .iter()
                    .map(|(id, node)| {
                        let mut node = node.clone();
                        if let Some(b) = node.bounds() {
                            node.set_bounds(Rect::new(b.x0, b.y0 - 48., b.x1, b.y1 - 48.));
                        }
                        (*id, node)
                    })
                    .collect()
            } else {
                random_tree(&mut seed, 60)
            };
            let reshaped = merge(&mut nodes, &mut claims, next);
            let after = reachable(root, &nodes);
            if !reshaped {
                kept_shapes += 1;
                assert_eq!(after, before, "the root reaches what it reached");
                assert!(
                    nodes.keys().all(|id| after.contains(id)),
                    "nothing else is held"
                );
            }
            let named: HashSet<NodeId> = nodes
                .iter()
                .filter(|(_, node)| node.active_descendant().is_some())
                .map(|(id, _)| *id)
                .collect();
            assert_eq!(
                claims, named,
                "claims are the nodes naming an active descendant"
            );
            for focus in nodes.keys() {
                let among_claims = focus_owner(
                    *focus,
                    claims.iter().filter_map(|id| nodes.get_key_value(id)),
                );
                let among_all = focus_owner(*focus, nodes.iter());
                let owners = nodes
                    .iter()
                    .filter(|(id, node)| *id != focus && node.active_descendant() == Some(*focus))
                    .count();
                if owners <= 1 {
                    assert_eq!(among_claims, among_all);
                }
            }
        }
        assert!(
            kept_shapes >= 150,
            "the moved trees keep their shape: {kept_shapes}"
        );
    }

    #[test]
    fn a_new_node_or_new_children_change_the_shape() {
        use std::collections::{HashMap, HashSet};
        let tree = |kids: &[u64]| {
            let mut root = Node::new(Role::Window);
            root.set_children(kids.iter().map(|k| NodeId(*k)).collect::<Vec<_>>());
            let mut nodes = vec![(NodeId(0), root)];
            nodes.extend(kids.iter().map(|k| (NodeId(*k), Node::new(Role::Button))));
            nodes
        };
        let mut nodes: HashMap<NodeId, Node> = HashMap::new();
        let mut claims: HashSet<NodeId> = HashSet::new();
        assert!(merge(&mut nodes, &mut claims, tree(&[1, 2])));
        assert!(
            !merge(&mut nodes, &mut claims, tree(&[1, 2])),
            "the same tree"
        );
        assert!(
            merge(&mut nodes, &mut claims, tree(&[2, 1])),
            "children reordered"
        );
        assert!(
            merge(&mut nodes, &mut claims, tree(&[2, 1, 3])),
            "a new node"
        );
        assert!(
            merge(&mut nodes, &mut claims, tree(&[2, 1])),
            "a child gone"
        );
    }

    fn attribute<'a>(mirrored: &'a Mirrored, name: &str) -> Option<&'a str> {
        mirrored
            .attributes
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, value)| value.as_str())
    }

    #[test]
    fn roles_map_to_aria() {
        for (role, aria) in [
            (Role::Button, Some("button")),
            (Role::CheckBox, Some("checkbox")),
            (Role::Switch, Some("switch")),
            (Role::TextInput, Some("textbox")),
            (Role::PasswordInput, Some("textbox")),
            (Role::SearchInput, Some("searchbox")),
            (Role::ComboBox, Some("combobox")),
            (Role::ListBoxOption, Some("option")),
            (Role::MenuItemCheckBox, Some("menuitemcheckbox")),
            (Role::TabPanel, Some("tabpanel")),
            (Role::ProgressIndicator, Some("progressbar")),
            (Role::Splitter, Some("separator")),
            (Role::Navigation, Some("navigation")),
            (Role::DocAcknowledgements, Some("doc-acknowledgments")),
            (Role::GenericContainer, None),
            (Role::Window, None),
            (Role::Label, None),
        ] {
            assert_eq!(aria_role(role), aria, "{role:?}");
        }
    }

    #[test]
    fn every_role_maps_to_a_valid_aria_role_or_none() {
        // The roles WAI-ARIA 1.2, DPUB-ARIA and Graphics-ARIA define (and Chrome's
        // `comment`/`suggestion`/`mark`).
        let valid = [
            "alert",
            "alertdialog",
            "application",
            "article",
            "banner",
            "blockquote",
            "button",
            "caption",
            "cell",
            "checkbox",
            "code",
            "columnheader",
            "combobox",
            "comment",
            "complementary",
            "contentinfo",
            "definition",
            "deletion",
            "dialog",
            "document",
            "emphasis",
            "feed",
            "figure",
            "form",
            "grid",
            "gridcell",
            "group",
            "heading",
            "img",
            "insertion",
            "link",
            "list",
            "listbox",
            "listitem",
            "log",
            "main",
            "mark",
            "marquee",
            "math",
            "menu",
            "menubar",
            "menuitem",
            "menuitemcheckbox",
            "menuitemradio",
            "meter",
            "navigation",
            "note",
            "option",
            "paragraph",
            "progressbar",
            "radio",
            "radiogroup",
            "region",
            "row",
            "rowgroup",
            "rowheader",
            "scrollbar",
            "search",
            "searchbox",
            "separator",
            "slider",
            "spinbutton",
            "status",
            "strong",
            "suggestion",
            "switch",
            "tab",
            "table",
            "tablist",
            "tabpanel",
            "term",
            "textbox",
            "time",
            "timer",
            "toolbar",
            "tooltip",
            "tree",
            "treegrid",
            "treeitem",
            "graphics-document",
            "graphics-object",
            "graphics-symbol",
        ];
        let mut role = 0u8;
        while let Some(r) = Role::n(role) {
            if let Some(aria) = aria_role(r) {
                assert!(
                    valid.contains(&aria) || aria.starts_with("doc-"),
                    "{r:?} maps to {aria}"
                );
            }
            role += 1;
        }
        assert!(role > 150, "every role was visited");
    }

    #[test]
    fn names_states_and_relations() {
        let mut node = Node::new(Role::CheckBox);
        node.set_label("Remember me");
        node.set_description("On this device only");
        node.set_toggled(Toggled::Mixed);
        node.set_disabled();
        node.set_required();
        node.set_invalid(Invalid::True);
        node.set_controls(vec![NodeId(7), NodeId(8)]);
        node.set_labelled_by(vec![NodeId(9)]);
        node.set_described_by(vec![NodeId(10)]);
        node.add_action(Action::Focus);
        let mirrored = mirror(&node, &[], false);
        assert_eq!(mirrored.tag, "div");
        assert!(mirrored.focusable);
        assert_eq!(attribute(&mirrored, "role"), Some("checkbox"));
        assert_eq!(attribute(&mirrored, "aria-label"), Some("Remember me"));
        assert_eq!(
            attribute(&mirrored, "aria-description"),
            Some("On this device only")
        );
        assert_eq!(attribute(&mirrored, "aria-checked"), Some("mixed"));
        assert_eq!(attribute(&mirrored, "aria-disabled"), Some("true"));
        assert_eq!(attribute(&mirrored, "aria-required"), Some("true"));
        assert_eq!(attribute(&mirrored, "aria-invalid"), Some("true"));
        assert_eq!(
            attribute(&mirrored, "aria-controls"),
            Some("gpui-a11y-7 gpui-a11y-8")
        );
        assert_eq!(attribute(&mirrored, "aria-labelledby"), Some("gpui-a11y-9"));
        assert_eq!(
            attribute(&mirrored, "aria-describedby"),
            Some("gpui-a11y-10")
        );
        assert_eq!(attribute(&mirrored, "aria-pressed"), None);

        // A toggle button is pressed, not checked.
        let mut button = Node::new(Role::Button);
        button.set_toggled(Toggled::True);
        button.set_expanded(false);
        button.set_has_popup(HasPopup::Menu);
        button.set_aria_current(AriaCurrent::Page);
        let mirrored = mirror(&button, &[], false);
        assert_eq!(attribute(&mirrored, "aria-pressed"), Some("true"));
        assert_eq!(attribute(&mirrored, "aria-checked"), None);
        assert_eq!(attribute(&mirrored, "aria-expanded"), Some("false"));
        assert_eq!(attribute(&mirrored, "aria-haspopup"), Some("menu"));
        assert_eq!(attribute(&mirrored, "aria-current"), Some("page"));
        assert!(!mirrored.focusable, "no Focus action, no tabindex");

        let mut tab = Node::new(Role::Tab);
        tab.set_selected(true);
        tab.set_aria_current(AriaCurrent::False);
        let mirrored = mirror(&tab, &[], false);
        assert_eq!(attribute(&mirrored, "aria-selected"), Some("true"));
        assert_eq!(attribute(&mirrored, "aria-current"), None);
    }

    #[test]
    fn values_and_ranges() {
        let mut slider = Node::new(Role::Slider);
        slider.set_numeric_value(25.);
        slider.set_min_numeric_value(0.);
        slider.set_max_numeric_value(100.5);
        slider.set_value("25 percent");
        slider.set_orientation(Orientation::Horizontal);
        let mirrored = mirror(&slider, &[], false);
        assert_eq!(attribute(&mirrored, "aria-valuenow"), Some("25"));
        assert_eq!(attribute(&mirrored, "aria-valuemin"), Some("0"));
        assert_eq!(attribute(&mirrored, "aria-valuemax"), Some("100.5"));
        assert_eq!(attribute(&mirrored, "aria-valuetext"), Some("25 percent"));
        assert_eq!(attribute(&mirrored, "aria-orientation"), Some("horizontal"));
        assert_eq!(mirrored.text, None);

        let mut field = Node::new(Role::TextInput);
        field.set_value("alice@example.com");
        field.set_placeholder("Email");
        assert_eq!(
            mirror(&field, &[], false).text.as_deref(),
            Some("alice@example.com")
        );
        let mut password = Node::new(Role::PasswordInput);
        password.set_value("hunter2");
        assert_eq!(
            mirror(&password, &[], false).text.as_deref(),
            Some("\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}"),
            "a password is never in the page"
        );
        let mut multiline = Node::new(Role::MultilineTextInput);
        multiline.set_value("a\nb");
        let mirrored = mirror(&multiline, &[], false);
        assert_eq!(attribute(&mirrored, "aria-multiline"), Some("true"));
        assert_eq!(attribute(&mirrored, "role"), Some("textbox"));

        // A heading's level; a cell's place, counted from 1.
        let mut heading = Node::new(Role::Heading);
        heading.set_level(2);
        assert_eq!(
            attribute(&mirror(&heading, &[], false), "aria-level"),
            Some("2")
        );
        let mut cell = Node::new(Role::Cell);
        cell.set_row_index(0);
        cell.set_column_index(3);
        let mirrored = mirror(&cell, &[], false);
        assert_eq!(attribute(&mirrored, "aria-rowindex"), Some("1"));
        assert_eq!(attribute(&mirrored, "aria-colindex"), Some("4"));
        let mut option = Node::new(Role::ListBoxOption);
        option.set_position_in_set(2);
        option.set_size_of_set(5);
        let mirrored = mirror(&option, &[], false);
        assert_eq!(attribute(&mirrored, "aria-posinset"), Some("2"));
        assert_eq!(attribute(&mirrored, "aria-setsize"), Some("5"));
    }

    #[test]
    fn text_and_live_regions() {
        let mut text = Node::new(Role::Label);
        text.set_value("Saved 3 items");
        let mirrored = mirror(&text, &[], false);
        assert_eq!(mirrored.tag, "span");
        assert_eq!(mirrored.text.as_deref(), Some("Saved 3 items"));
        assert!(mirrored.attributes.is_empty(), "text has no role");

        let mut log = Node::new(Role::Log);
        log.set_live(Live::Polite);
        log.set_live_atomic();
        let mirrored = mirror(&log, &[], false);
        assert_eq!(attribute(&mirrored, "role"), Some("log"));
        assert_eq!(attribute(&mirrored, "aria-live"), Some("polite"));
        assert_eq!(attribute(&mirrored, "aria-atomic"), Some("true"));

        let mut status = Node::new(Role::GenericContainer);
        status.set_live(Live::Assertive);
        let mirrored = mirror(&status, &[], false);
        assert_eq!(attribute(&mirrored, "role"), None);
        assert_eq!(attribute(&mirrored, "aria-live"), Some("assertive"));

        // A section is a region only when named.
        assert!(
            mirror(&Node::new(Role::Section), &[], false)
                .attributes
                .is_empty()
        );
        let mut named = Node::new(Role::Section);
        named.set_label("Charts");
        assert_eq!(
            attribute(&mirror(&named, &[], false), "role"),
            Some("region")
        );
    }

    #[test]
    fn owned_elements_and_stand_ins() {
        let mut field = Node::new(Role::PasswordInput);
        field.set_label("Password");
        field.set_required();
        field.add_action(Action::Focus);
        let owns = ["gpui-overlay-1".to_string()];
        let mirrored = mirror(&field, &owns, true);
        assert_eq!(
            mirrored.attributes,
            [("aria-owns", "gpui-overlay-1".to_string())],
            "a stand-in only owns the real field"
        );
        assert!(!mirrored.focusable);

        let mut host = Node::new(Role::GenericContainer);
        host.set_owns(vec![NodeId(3)]);
        let mirrored = mirror(&host, &owns, false);
        assert_eq!(
            attribute(&mirrored, "aria-owns"),
            Some("gpui-a11y-3 gpui-overlay-1")
        );

        let attributes = field_attributes(&field, false);
        assert!(attributes.contains(&("role", "textbox".into())));
        assert!(attributes.contains(&("aria-label", "Password".into())));
        assert!(attributes.contains(&("aria-required", "true".into())));
        assert!(attributes.contains(&("aria-multiline", "false".into())));
        // The hidden textarea is a text box already.
        let native = field_attributes(&field, true);
        assert!(!native.iter().any(|(name, _)| *name == "role"));
        let mut combobox = Node::new(Role::EditableComboBox);
        combobox.set_expanded(true);
        combobox.set_active_descendant(NodeId(12));
        let native = field_attributes(&combobox, true);
        assert!(native.contains(&("role", "combobox".into())));
        assert!(native.contains(&("aria-expanded", "true".into())));
        assert!(native.contains(&("aria-activedescendant", "gpui-a11y-12".into())));
        for (name, _) in native.iter().chain(&attributes) {
            assert!(FIELD_ATTRIBUTES.contains(name), "{name} is cleared too");
        }
    }

    #[test]
    fn attribute_changes_set_and_remove() {
        let old = vec![
            ("role", "button".to_string()),
            ("aria-label", "Save".to_string()),
            ("aria-pressed", "false".to_string()),
        ];
        let new = vec![
            ("role", "button".to_string()),
            ("aria-label", "Saved".to_string()),
            ("aria-disabled", "true".to_string()),
        ];
        let (set, remove) = attribute_changes(&old, &new);
        assert_eq!(set, [("aria-label", "Saved"), ("aria-disabled", "true")]);
        assert_eq!(remove, ["aria-pressed"]);
        let (set, remove) = attribute_changes(&new, &new);
        assert!(set.is_empty() && remove.is_empty());
    }

    #[test]
    fn rects_and_ids() {
        let rect = CssRect::from_bounds(
            Rect {
                x0: 20.,
                y0: 40.,
                x1: 220.,
                y1: 104.,
            },
            2.,
        );
        assert_eq!(
            rect,
            CssRect {
                left: 10.,
                top: 20.,
                width: 100.,
                height: 32.
            }
        );
        assert_eq!(
            rect.relative_to((4., 5.)),
            CssRect {
                left: 6.,
                top: 15.,
                width: 100.,
                height: 32.
            }
        );
        assert_eq!(dom_id(NodeId(42)), "gpui-a11y-42");
        assert_eq!(node_id_of("gpui-a11y-42"), Some(NodeId(42)));
        assert_eq!(node_id_of("gpui-overlay-42"), None);
    }

    #[test]
    fn the_focus_stays_on_the_owner_of_an_active_descendant() {
        let mut listbox = Node::new(Role::ComboBox);
        listbox.set_active_descendant(NodeId(3));
        let option = Node::new(Role::ListBoxOption);
        let nodes = [(NodeId(1), listbox), (NodeId(3), option)];
        let iter = || nodes.iter().map(|(id, node)| (id, node));
        assert_eq!(focus_owner(NodeId(3), iter()), NodeId(1));
        assert_eq!(focus_owner(NodeId(1), iter()), NodeId(1));
    }
}
