//! Forced colors (Astryx patch R25): CSS's forced colors mode, as a browser draws a page
//! under a Windows contrast theme.
//!
//! While a window has a forced palette ([`Window::set_forced_colors`], or the app's
//! [`App::set_forced_colors`] for every window), each color an element paints is forced
//! at paint time, property by property, as Chromium forces CSS properties
//! (`StyleAdjuster::AdjustForForcedColorsMode`, the `-internal-forced-*` properties and
//! `html/resources/forced_colors.css`):
//!
//! - **Text** (`color`): the element's color while it is a system color, else the
//!   inherited forced text color: `CanvasText`, or what a native element's
//!   [`ForcedColorRole`] sets (`ButtonText` in a button, `LinkText` in a link).
//! - **Backgrounds** (`background-color`): the element's forced background (`Canvas`,
//!   `ButtonFace` on a button) with the alpha of the color the element wrote, so a
//!   transparent or faint fill stays as see-through as it was.
//! - **Gradients and patterns** (background images that are not `url()`s): dropped.
//! - **Borders**: the element's forced border color (its forced text color, or the role's:
//!   `ButtonBorder` on a button), opaque, even where the authored border was transparent.
//! - **SVG fills, paths, underlines and strikethroughs** (`fill`, `stroke` and
//!   `text-decoration-color`, which follow `currentColor`): the forced text color.
//! - **Box shadows**: dropped. **Images and emoji**: unchanged.
//!
//! What an element writes as a system color in its `@media (forced-colors: active)` rule
//! ([`Styled::forced_bg`](crate::Styled::forced_bg), `forced_border_color`,
//! `forced_text_color`) is painted from the palette and never forced, and a text color a
//! descendant inherits from it stays that system color. An element opts out of forcing,
//! with its subtree, through [`ForcedColorAdjust::None`] (`forced-color-adjust: none`).
//!
//! GPUI has no cascade, so two rules approximate the browser's:
//!
//! - A text color an element sets that equals the color it inherits counts as inherited,
//!   not as a new authored color: what an element repeats from its parent keeps the
//!   parent's forced color, where a browser would force a repeated non-system color to
//!   the inherited forced text color.
//! - A glyph whose color differs from its element's text color (an explicitly colored
//!   run) is an authored non-system color, forced to the inherited forced text color.
//! - A quad, path or glyph painted outside an element's own style (a `canvas`, a custom
//!   element) is forced as part of the nearest element whose style was painted.

use crate::{Background, BackgroundTag, Hsla, Style};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// One CSS system color (CSS Color 4, "System Colors"), by its keyword.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub enum SystemColor {
    /// `AccentColor`: the background of accented user interface controls.
    AccentColor,
    /// `AccentColorText`: text on `AccentColor`.
    AccentColorText,
    /// `ActiveText`: text of an active link.
    ActiveText,
    /// `ButtonBorder`: the border of a button.
    ButtonBorder,
    /// `ButtonFace`: the face of a button.
    ButtonFace,
    /// `ButtonText`: text on a button.
    ButtonText,
    /// `Canvas`: the background of the page.
    Canvas,
    /// `CanvasText`: text on `Canvas`.
    CanvasText,
    /// `Field`: the background of an input field.
    Field,
    /// `FieldText`: text in an input field.
    FieldText,
    /// `GrayText`: disabled text.
    GrayText,
    /// `Highlight`: the background of selected text and items.
    Highlight,
    /// `HighlightText`: text on `Highlight`.
    HighlightText,
    /// `LinkText`: text of an unvisited link.
    LinkText,
    /// `Mark`: the background of marked text.
    Mark,
    /// `MarkText`: text on `Mark`.
    MarkText,
    /// `SelectedItem`: the background of a selected item, such as a checked checkbox.
    SelectedItem,
    /// `SelectedItemText`: text on `SelectedItem`.
    SelectedItemText,
    /// `VisitedText`: text of a visited link.
    VisitedText,
}

impl SystemColor {
    /// Every system color, in CSS's alphabetical order.
    pub const ALL: [SystemColor; 19] = [
        SystemColor::AccentColor,
        SystemColor::AccentColorText,
        SystemColor::ActiveText,
        SystemColor::ButtonBorder,
        SystemColor::ButtonFace,
        SystemColor::ButtonText,
        SystemColor::Canvas,
        SystemColor::CanvasText,
        SystemColor::Field,
        SystemColor::FieldText,
        SystemColor::GrayText,
        SystemColor::Highlight,
        SystemColor::HighlightText,
        SystemColor::LinkText,
        SystemColor::Mark,
        SystemColor::MarkText,
        SystemColor::SelectedItem,
        SystemColor::SelectedItemText,
        SystemColor::VisitedText,
    ];

    /// The CSS keyword, as stylesheets write it: `CanvasText`.
    pub fn css_name(self) -> &'static str {
        match self {
            SystemColor::AccentColor => "AccentColor",
            SystemColor::AccentColorText => "AccentColorText",
            SystemColor::ActiveText => "ActiveText",
            SystemColor::ButtonBorder => "ButtonBorder",
            SystemColor::ButtonFace => "ButtonFace",
            SystemColor::ButtonText => "ButtonText",
            SystemColor::Canvas => "Canvas",
            SystemColor::CanvasText => "CanvasText",
            SystemColor::Field => "Field",
            SystemColor::FieldText => "FieldText",
            SystemColor::GrayText => "GrayText",
            SystemColor::Highlight => "Highlight",
            SystemColor::HighlightText => "HighlightText",
            SystemColor::LinkText => "LinkText",
            SystemColor::Mark => "Mark",
            SystemColor::MarkText => "MarkText",
            SystemColor::SelectedItem => "SelectedItem",
            SystemColor::SelectedItemText => "SelectedItemText",
            SystemColor::VisitedText => "VisitedText",
        }
    }

    /// The system color a CSS keyword names, ignoring ASCII case as CSS does.
    pub fn from_css_name(name: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|color| color.css_name().eq_ignore_ascii_case(name.trim()))
    }

    fn index(self) -> usize {
        self as usize
    }
}

/// A forced palette: the color of every CSS system color while forced colors are on.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ForcedColors {
    colors: [Hsla; 19],
}

impl ForcedColors {
    /// A palette whose colors `color` gives, keyword by keyword.
    pub fn from_fn(mut color: impl FnMut(SystemColor) -> Hsla) -> Self {
        let mut colors = [Hsla::default(); 19];
        for system in SystemColor::ALL {
            colors[system.index()] = color(system);
        }
        ForcedColors { colors }
    }

    /// The color a keyword names.
    pub fn get(&self, color: SystemColor) -> Hsla {
        self.colors[color.index()]
    }

    /// Sets the color a keyword names.
    pub fn set(&mut self, color: SystemColor, value: Hsla) {
        self.colors[color.index()] = value;
    }
}

/// Whether forced colors force an element's colors, CSS `forced-color-adjust`. It is
/// inherited: an element that sets none takes its parent's.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub enum ForcedColorAdjust {
    /// `auto`: the element's colors are forced.
    #[default]
    Auto,
    /// `none`: the element paints the colors it wrote (system colors its forced-colors
    /// rule wrote still come from the palette).
    None,
    /// `preserve-parent-color`: as `none`, except that a text color the element
    /// inherits is its parent's forced text color.
    PreserveParentColor,
}

/// The forced colors a native HTML element gets from the browser's forced-colors style
/// sheet (Chromium's `html/resources/forced_colors.css`): its forced background, its
/// forced border color, and the forced text color it and its subtree inherit. An
/// element drawn in place of a native one (a button, a text field, a link) takes the
/// role so forced colors paint it as the browser paints that element.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub enum ForcedColorRole {
    /// The page (`:root`): `Canvas`, borders in the text color, `CanvasText`. Resets an
    /// inherited role, for a layer drawn inside a button but shown on the page.
    Canvas,
    /// `button`: `ButtonFace`, `ButtonBorder`, `ButtonText`.
    Button,
    /// `button:hover` and `button:focus`: as `Button`, with a `Highlight` border.
    ButtonHovered,
    /// `button:disabled`: `ButtonFace`, a `GrayText` border, `GrayText`.
    ButtonDisabled,
    /// `input` and `textarea`: `Canvas`, a `ButtonText` border, `CanvasText`.
    Field,
    /// `input:hover`, `input:focus` (and the same on `textarea`): as `Field`, with a
    /// `Highlight` border.
    FieldHovered,
    /// A disabled text field: `ButtonFace`, a `GrayText` border, `GrayText`.
    FieldDisabled,
    /// `select`: `Canvas`, a `CanvasText` border, `CanvasText`.
    Select,
    /// `select:hover` and `select:focus`: as `Select`, with a `Highlight` border.
    SelectHovered,
    /// `select:disabled`: as `Select`, with a `GrayText` border and `GrayText`.
    SelectDisabled,
    /// `a:link` and `details summary`: `LinkText`.
    Link,
    /// `a:visited`: `VisitedText`.
    VisitedLink,
    /// A focused date or time segment (`::-webkit-datetime-edit-*-field:focus`):
    /// `Highlight`, `HighlightText`.
    Highlight,
    /// `mark`: `Mark` (yellow), `MarkText` (black).
    Mark,
    /// `::placeholder`: `GrayText`.
    Placeholder,
    /// `fieldset`: a `CanvasText` border.
    Fieldset,
    /// A meter's bar (`::-webkit-meter-bar`): `ButtonFace`, a `CanvasText` border.
    MeterBar,
    /// A meter's value (`::-webkit-meter-optimum-value`): `Highlight`.
    MeterValue,
    /// A focus ring drawn in place of an outline on a `:focus-visible` element: its
    /// border is `Highlight`, as forced colors draw that outline.
    FocusVisible,
}

/// A role's `-internal-forced-background-color`, `-internal-forced-border-color` and
/// `-internal-forced-color`; `None` keeps the default (`Canvas`, the forced text color,
/// the inherited forced text color).
type InternalColors = (
    Option<SystemColor>,
    Option<SystemColor>,
    Option<SystemColor>,
);

impl ForcedColorRole {
    fn internal_colors(self) -> InternalColors {
        use SystemColor::*;
        match self {
            ForcedColorRole::Canvas => (Some(Canvas), None, Some(CanvasText)),
            ForcedColorRole::Button => (Some(ButtonFace), Some(ButtonBorder), Some(ButtonText)),
            ForcedColorRole::ButtonHovered => (Some(ButtonFace), Some(Highlight), Some(ButtonText)),
            ForcedColorRole::ButtonDisabled => (Some(ButtonFace), Some(GrayText), Some(GrayText)),
            ForcedColorRole::Field => (Some(Canvas), Some(ButtonText), Some(CanvasText)),
            ForcedColorRole::FieldHovered => (Some(Canvas), Some(Highlight), Some(CanvasText)),
            ForcedColorRole::FieldDisabled => (Some(ButtonFace), Some(GrayText), Some(GrayText)),
            ForcedColorRole::Select => (Some(Canvas), Some(CanvasText), Some(CanvasText)),
            ForcedColorRole::SelectHovered => (Some(Canvas), Some(Highlight), Some(CanvasText)),
            ForcedColorRole::SelectDisabled => (Some(Canvas), Some(GrayText), Some(GrayText)),
            ForcedColorRole::Link => (None, None, Some(LinkText)),
            ForcedColorRole::VisitedLink => (None, None, Some(VisitedText)),
            ForcedColorRole::Highlight => (Some(Highlight), None, Some(HighlightText)),
            ForcedColorRole::Mark => (Some(Mark), None, Some(MarkText)),
            ForcedColorRole::Placeholder => (None, None, Some(GrayText)),
            ForcedColorRole::Fieldset => (None, Some(CanvasText), None),
            ForcedColorRole::MeterBar => (Some(ButtonFace), Some(CanvasText), None),
            ForcedColorRole::MeterValue => (Some(Highlight), None, None),
            ForcedColorRole::FocusVisible => (None, Some(Highlight), None),
        }
    }
}

/// A color property, for asking what forced colors paint in its place
/// ([`Window::forced_color`](crate::Window::forced_color)).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ForcedColorProperty {
    /// `color`: a glyph, as a run of the element's text.
    Text,
    /// `background-color`.
    Background,
    /// `border-color` (and `outline-color`).
    Border,
    /// SVG `fill` and `stroke`, `caret-color` and `text-decoration-color`, which follow
    /// `currentColor`.
    Fill,
}

/// What forced colors paint inside one element: the forced values of its color
/// properties, resolved against the palette, with what its subtree inherits. The window
/// keeps one per element while forced colors are on, through prepaint and paint.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ForcedColorScope {
    adjust: ForcedColorAdjust,
    /// `-internal-forced-color`, inherited.
    internal_color: SystemColor,
    /// The element's `color` while it is a system color (its own or inherited).
    system_color: Option<SystemColor>,
    /// The element's text color as written, to tell its own runs from colored ones.
    text_color: Option<Hsla>,
    /// What a run in the element's text color, an SVG fill or a decoration paints;
    /// `None` paints the authored color.
    current: Option<Hsla>,
    /// What a run in another color paints; `None` paints the authored color.
    other_text: Option<Hsla>,
    /// The element's forced background, opaque (painted with an authored alpha).
    background: Hsla,
    /// The element's forced border color.
    border: Hsla,
    /// The background the element's forced-colors rule writes.
    own_background: Option<Hsla>,
    /// The border color the element's forced-colors rule writes.
    own_border: Option<Hsla>,
}

impl ForcedColorScope {
    /// The page's scope: nothing set, `CanvasText` on `Canvas`.
    pub fn root(palette: &ForcedColors) -> Self {
        let text = palette.get(SystemColor::CanvasText);
        ForcedColorScope {
            adjust: ForcedColorAdjust::Auto,
            internal_color: SystemColor::CanvasText,
            system_color: None,
            text_color: None,
            current: Some(text),
            other_text: Some(text),
            background: palette.get(SystemColor::Canvas),
            border: text,
            own_background: None,
            own_border: None,
        }
    }

    /// The scope of an element styled with `style` inside this one.
    pub fn child(&self, style: &Style, palette: &ForcedColors) -> Self {
        self.child_of(
            ScopeStyle {
                adjust: style.forced_color_adjust,
                role: style.forced_color_role,
                text_color: style.text.color,
                forced_text_color: style.forced_text_color,
                forced_background: style.forced_background,
                forced_border_color: style.forced_border_color,
            },
            palette,
        )
    }

    fn child_of(&self, style: ScopeStyle, palette: &ForcedColors) -> Self {
        let adjust = style.adjust.unwrap_or(self.adjust);
        let (role_background, role_border, role_color) = style
            .role
            .map(ForcedColorRole::internal_colors)
            .unwrap_or_default();
        let internal_color = role_color.unwrap_or(self.internal_color);
        let sets_color = style.text_color.is_some_and(|c| Some(c) != self.text_color);
        let text_color = style.text_color.or(self.text_color);
        let system_color = match style.forced_text_color {
            Some(system) => Some(system),
            None if sets_color => None,
            None => self.system_color,
        };
        let (current, other_text) = match adjust {
            ForcedColorAdjust::Auto => (
                Some(palette.get(system_color.unwrap_or(internal_color))),
                Some(palette.get(internal_color)),
            ),
            ForcedColorAdjust::None => (system_color.map(|c| palette.get(c)), None),
            ForcedColorAdjust::PreserveParentColor => {
                let inherits = style.forced_text_color.is_none() && !sets_color;
                let current = if inherits {
                    self.current.or(self.text_color)
                } else {
                    system_color.map(|c| palette.get(c))
                };
                (current, None)
            }
        };
        let forced_current = palette.get(system_color.unwrap_or(internal_color));
        ForcedColorScope {
            adjust,
            internal_color,
            system_color,
            text_color,
            current,
            other_text,
            background: palette.get(role_background.unwrap_or(SystemColor::Canvas)),
            border: role_border.map_or(forced_current, |c| palette.get(c)),
            own_background: style.forced_background.map(|c| palette.get(c)),
            own_border: style.forced_border_color.map(|c| palette.get(c)),
        }
    }

    /// This scope with `adjust` in effect, for painting that opts in or out itself.
    pub fn with_adjust(&self, adjust: ForcedColorAdjust, palette: &ForcedColors) -> Self {
        self.child_of(
            ScopeStyle {
                adjust: Some(adjust),
                ..ScopeStyle::default()
            },
            palette,
        )
    }

    /// The scope's `forced-color-adjust`.
    pub fn adjust(&self) -> ForcedColorAdjust {
        self.adjust
    }

    /// Whether the scope's colors are forced (`forced-color-adjust: auto`).
    pub fn forces(&self) -> bool {
        self.adjust == ForcedColorAdjust::Auto
    }

    /// What a glyph of `color` paints: the element's forced text color for a run in its
    /// text color, the inherited forced text color for another.
    pub fn text(&self, color: Hsla) -> Hsla {
        let forced = if Some(color) == self.text_color {
            self.current
        } else {
            self.other_text
        };
        forced.unwrap_or(color)
    }

    /// What an SVG fill, a path, an underline or a strikethrough of `color` paints.
    pub fn fill(&self, color: Hsla) -> Hsla {
        if self.forces() || Some(color) == self.text_color {
            self.current.unwrap_or(color)
        } else {
            color
        }
    }

    /// What a background paints: the forced background with `background`'s alpha; a
    /// gradient or pattern drops (`None`).
    pub fn background(&self, background: Background) -> Option<Background> {
        if !self.forces() {
            return Some(background);
        }
        match background.tag {
            BackgroundTag::Solid => Some(Background::from(Hsla {
                a: self.background.a * background.solid.a,
                ..self.background
            })),
            BackgroundTag::LinearGradient
            | BackgroundTag::MultiStopGradient
            | BackgroundTag::PatternSlash
            | BackgroundTag::Checkerboard => None,
        }
    }

    /// What a border of `color` paints: the forced border color, opaque.
    pub fn border(&self, color: Hsla) -> Hsla {
        if self.forces() { self.border } else { color }
    }

    /// Whether shadows drop (`box-shadow: none`).
    pub fn drops_shadows(&self) -> bool {
        self.forces()
    }

    /// The element's own background: what its forced-colors rule writes, else
    /// [`Self::background`].
    pub fn own_background(&self, background: Option<Background>) -> Option<Background> {
        match self.own_background {
            Some(color) => Some(color.into()),
            None => background.and_then(|background| self.background(background)),
        }
    }

    /// The element's own border color, painted where it has border widths: what its
    /// forced-colors rule writes, else the forced border color for any border it wrote
    /// (a transparent one included, as browsers show it), else nothing.
    pub fn own_border(&self, color: Option<Hsla>) -> Option<Hsla> {
        match (self.own_border, color) {
            (Some(own), _) => Some(own),
            (None, Some(color)) => Some(self.border(color)),
            (None, None) => None,
        }
    }

    /// What `color` paints as `property`.
    pub fn resolve(&self, property: ForcedColorProperty, color: Hsla) -> Hsla {
        match property {
            ForcedColorProperty::Text => self.text(color),
            ForcedColorProperty::Fill => self.fill(color),
            ForcedColorProperty::Border => self.border(color),
            ForcedColorProperty::Background => self
                .background(color.into())
                .and_then(|background| background.as_solid())
                .unwrap_or(Hsla::transparent_black()),
        }
    }
}

/// What an element passes down to the painting inside it (Astryx patch R25): the forced
/// colors in effect, while they are on, and the inline direction.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct InheritedPaint {
    /// What forced colors paint, while they are on.
    pub forced: Option<ForcedColorScope>,
    /// CSS `direction`.
    pub direction: crate::TextDirection,
}

/// The parts of an element's style a scope reads.
#[derive(Clone, Copy, Default)]
struct ScopeStyle {
    adjust: Option<ForcedColorAdjust>,
    role: Option<ForcedColorRole>,
    text_color: Option<Hsla>,
    forced_text_color: Option<SystemColor>,
    forced_background: Option<SystemColor>,
    forced_border_color: Option<SystemColor>,
}

#[cfg(test)]
mod tests;
