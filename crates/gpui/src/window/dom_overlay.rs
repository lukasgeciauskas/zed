//! Platform elements over the window (Astryx patches R45 and R46).
//!
//! On the web, a few things must be real DOM elements rather than pixels on the canvas:
//! credential fields, so the browser and password managers fill and save them (R45), and
//! widgets an app embeds, such as Cloudflare Turnstile or the browser's colour picker (R46).
//! Elements report them while they paint ([`Window::paint_credential_field`],
//! [`Window::paint_dom_host`], the [`dom_host`](crate::dom_host) element); at the end of
//! the frame the window works out what was painted over each one and gives the platform the
//! list when it changes. Platforms without DOM overlays get nothing and draw nothing.

use crate::{App, Bounds, FocusHandle, Pixels, SharedString, Window};
use gpui_util::collections::FxHashMap;
use std::{
    hash::{Hash, Hasher},
    ops::Range,
    rc::Rc,
};

/// What a credential field holds, which picks the `type` and `autocomplete` of the real
/// field the web shows (Astryx patch R45).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CredentialPurpose {
    /// A user name: `<input type="text" autocomplete="username">`.
    Username,
    /// A user name that is an email address, as most sign-ins have:
    /// `<input type="email" autocomplete="username">`.
    EmailUsername,
    /// An email address that is not a sign-in name (a sign-up's contact address):
    /// `<input type="email" autocomplete="email">`.
    Email,
    /// The password of an account: `<input type="password" autocomplete="current-password">`.
    CurrentPassword,
    /// A new password (a sign-up or a password change), which password managers offer to
    /// generate and save: `<input type="password" autocomplete="new-password">`.
    NewPassword,
    /// A one-time code from a text message, an email or an authenticator app:
    /// `<input type="text" inputmode="numeric" autocomplete="one-time-code">`.
    OneTimeCode,
}

impl CredentialPurpose {
    /// The HTML `autocomplete` token.
    pub fn autocomplete(self) -> &'static str {
        match self {
            Self::Username | Self::EmailUsername => "username",
            Self::Email => "email",
            Self::CurrentPassword => "current-password",
            Self::NewPassword => "new-password",
            Self::OneTimeCode => "one-time-code",
        }
    }

    /// The HTML input `type`.
    pub fn input_type(self) -> &'static str {
        match self {
            Self::Username | Self::OneTimeCode => "text",
            Self::EmailUsername | Self::Email => "email",
            Self::CurrentPassword | Self::NewPassword => "password",
        }
    }

    /// The HTML `inputmode`, where the type alone doesn't pick the keyboard.
    pub fn input_mode(self) -> Option<&'static str> {
        match self {
            Self::OneTimeCode => Some("numeric"),
            _ => None,
        }
    }

    /// Whether the field holds a secret, which is never shown or read aloud.
    pub fn is_secret(self) -> bool {
        matches!(self, Self::CurrentPassword | Self::NewPassword)
    }
}

/// What a credential field's real field changed to on its own: the browser's or a password
/// manager's autofill, a paste, a soft keyboard or an IME (Astryx patch R45). Offsets are in
/// UTF-16 code units, as the platform's text input protocol counts them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CredentialInput {
    /// The field's whole text.
    pub value: String,
    /// The selection, or the caret when empty.
    pub selection: Range<usize>,
}

/// A text field that the web shows as a real credential field, an `<input>` with
/// `autocomplete` inside a `<form>` laid over the field, so browsers and password managers
/// fill it, offer to save it and generate passwords for it (Astryx patch R45). Report it with
/// [`Window::paint_credential_field`] while the field paints, every frame; elsewhere it does
/// nothing.
///
/// The text field stays the editor: keys typed into the real field go to it as they would
/// through the platform's text input, and the real field shows its text and selection. What
/// the real field changes on its own (autofill, a paste, a soft keyboard, an IME) comes back
/// through `on_input`. Focus follows both ways: a click or a screen reader in the real field
/// focuses `focus_handle`, and focusing it focuses the real field.
#[derive(Clone)]
pub struct CredentialField {
    /// What it holds.
    pub purpose: CredentialPurpose,
    /// The form it belongs to: fields with the same form share a `<form>`, as a sign-in's
    /// user name and password must for a password manager to fill and save them together.
    pub form: SharedString,
    /// The field's text.
    pub value: SharedString,
    /// The selection in `value` (UTF-16 code units), the caret when empty.
    pub selection: Range<usize>,
    /// The field's focus handle.
    pub focus_handle: FocusHandle,
    /// The field's accessible name, when no accessibility node names it.
    pub label: Option<SharedString>,
    /// Whether the field is disabled.
    pub disabled: bool,
    /// Called with what the real field changed to on its own.
    pub on_input: Rc<dyn Fn(&CredentialInput, &mut Window, &mut App)>,
}

impl CredentialField {
    /// A credential field of `purpose` holding `value`, in the form `"default"`.
    pub fn new(
        purpose: CredentialPurpose,
        focus_handle: FocusHandle,
        value: impl Into<SharedString>,
        on_input: impl Fn(&CredentialInput, &mut Window, &mut App) + 'static,
    ) -> Self {
        let value = value.into();
        let end = value.encode_utf16().count();
        Self {
            purpose,
            form: "default".into(),
            value,
            selection: end..end,
            focus_handle,
            label: None,
            disabled: false,
            on_input: Rc::new(on_input),
        }
    }

    /// The form it belongs to.
    pub fn form(mut self, form: impl Into<SharedString>) -> Self {
        self.form = form.into();
        self
    }

    /// The selection in its text, in UTF-16 code units.
    pub fn selection(mut self, selection: Range<usize>) -> Self {
        self.selection = selection;
        self
    }

    /// Its accessible name, when no accessibility node names it.
    pub fn label(mut self, label: impl Into<SharedString>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// Whether it is disabled.
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
}

/// Identifies a [`DomOverlay`] across frames (Astryx patches R45 and R46).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct DomOverlayId(pub u64);

/// What a [`DomOverlay`] shows (Astryx patches R45 and R46).
#[derive(Clone, Debug, PartialEq)]
pub enum DomOverlayKind {
    /// The DOM element the app registered under `name` (R46).
    Host {
        /// The name the app registered its element under.
        name: SharedString,
    },
    /// A credential field (R45).
    Credential {
        /// What it holds.
        purpose: CredentialPurpose,
        /// The form it belongs to.
        form: SharedString,
        /// Its text.
        value: SharedString,
        /// The selection in its text (UTF-16 code units).
        selection: Range<usize>,
        /// Its accessible name, when no accessibility node names it.
        label: Option<SharedString>,
        /// Whether it is disabled.
        disabled: bool,
    },
}

/// A platform element shown over the window at an element's bounds this frame (Astryx
/// patches R45 and R46). Coordinates are the window's, in logical pixels.
#[derive(Clone, Debug, PartialEq)]
pub struct DomOverlay {
    /// Its identity across frames.
    pub id: DomOverlayId,
    /// What it shows.
    pub kind: DomOverlayKind,
    /// The element's bounds.
    pub bounds: Bounds<Pixels>,
    /// The part of `bounds` inside the element's content mask (its scrolling and clipping
    /// ancestors); empty when none of it is.
    pub clip: Bounds<Pixels>,
    /// The parts of `clip` that the frame painted over after the element: a popover, a
    /// dialog's backdrop, a scrollbar. The platform element shows only where none of these
    /// are, so layers drawn above it stay above it.
    pub covered: Vec<Bounds<Pixels>>,
    /// The opacity the element painted with.
    pub opacity: f32,
    /// Whether the element's focus handle is focused.
    pub focused: bool,
    /// The element's accessibility node, so the platform can put its element in the
    /// accessibility tree there (`aria-owns` on the web).
    pub a11y_node: Option<u64>,
}

/// What happened in a platform element, from the platform (Astryx patches R45 and R46).
#[derive(Clone, Debug, PartialEq)]
pub enum DomOverlayEvent {
    /// It took the focus (a click, a screen reader): the element's focus handle is focused.
    Focus(DomOverlayId),
    /// A credential field's real field changed on its own.
    Input {
        /// The field.
        id: DomOverlayId,
        /// What it changed to.
        input: CredentialInput,
    },
}

/// The most overlay rectangles kept as covering one element; beyond it they merge into
/// their union.
const MAX_COVERED: usize = 16;

/// An overlay painted this frame, with what the window needs to finish it.
pub(crate) struct DomOverlayEntry {
    pub(crate) overlay: DomOverlay,
    /// Where the scene stood when it painted: what is painted after it covers it.
    pub(crate) scene_index: usize,
    pub(crate) focus: Option<FocusHandle>,
    pub(crate) on_input: Option<Rc<dyn Fn(&CredentialInput, &mut Window, &mut App)>>,
}

impl Clone for DomOverlayEntry {
    fn clone(&self) -> Self {
        Self {
            overlay: self.overlay.clone(),
            scene_index: self.scene_index,
            focus: self.focus.clone(),
            on_input: self.on_input.clone(),
        }
    }
}

/// The window's overlay state between frames.
#[derive(Default)]
pub(crate) struct DomOverlays {
    /// What the platform was last given.
    pub(crate) sent: Vec<DomOverlay>,
    /// The focus handle and input listener of each overlay the last frame painted.
    listeners: FxHashMap<
        DomOverlayId,
        (
            Option<FocusHandle>,
            Option<Rc<dyn Fn(&CredentialInput, &mut Window, &mut App)>>,
        ),
    >,
}

fn overlay_id(kind: &str, key: impl Hash) -> DomOverlayId {
    let mut hasher = std::hash::DefaultHasher::default();
    kind.hash(&mut hasher);
    key.hash(&mut hasher);
    DomOverlayId(hasher.finish())
}

/// The id of the credential field tracking `focus_handle`.
pub fn credential_overlay_id(focus_handle: &FocusHandle) -> DomOverlayId {
    overlay_id("credential", focus_handle.id)
}

/// The id of the DOM host named `name`.
pub fn dom_host_overlay_id(name: &str) -> DomOverlayId {
    overlay_id("host", name)
}

/// Adds `rect` to `covered`, merging everything into its union past [`MAX_COVERED`].
fn add_covered(covered: &mut Vec<Bounds<Pixels>>, rect: Bounds<Pixels>) {
    if covered.iter().any(|existing| contains(existing, &rect)) {
        return;
    }
    covered.retain(|existing| !contains(&rect, existing));
    covered.push(rect);
    if covered.len() > MAX_COVERED {
        let union = covered
            .iter()
            .skip(1)
            .fold(covered[0], |union, rect| union.union(rect));
        covered.clear();
        covered.push(union);
    }
}

fn contains(outer: &Bounds<Pixels>, inner: &Bounds<Pixels>) -> bool {
    inner.origin.x >= outer.origin.x
        && inner.origin.y >= outer.origin.y
        && inner.bottom_right().x <= outer.bottom_right().x
        && inner.bottom_right().y <= outer.bottom_right().y
}

fn is_empty(bounds: &Bounds<Pixels>) -> bool {
    bounds.size.width <= Pixels::ZERO || bounds.size.height <= Pixels::ZERO
}

impl Window {
    /// Whether the platform shows platform elements over the window (Astryx patches R45 and
    /// R46): true on the web, false elsewhere, where an app shows another path (a GPUI
    /// colour picker in place of the browser's, no bot check).
    pub fn supports_dom_overlays(&self) -> bool {
        self.platform_window.supports_dom_overlays()
    }

    /// Reports a credential field painted at `bounds` this frame (Astryx patch R45). Call
    /// it from the field's paint, every frame it shows; see [`CredentialField`]. It does
    /// nothing where the platform has no DOM overlays.
    pub fn paint_credential_field(&mut self, bounds: Bounds<Pixels>, field: CredentialField) {
        self.invalidator.debug_assert_paint();
        if !self.dom_overlays_supported {
            return;
        }
        let id = credential_overlay_id(&field.focus_handle);
        let focused = field.focus_handle.is_focused(self);
        let kind = DomOverlayKind::Credential {
            purpose: field.purpose,
            form: field.form,
            value: field.value,
            selection: field.selection,
            label: field.label,
            disabled: field.disabled,
        };
        self.push_dom_overlay(
            id,
            kind,
            bounds,
            focused,
            None,
            Some(field.focus_handle),
            Some(field.on_input),
        );
    }

    /// Reports a DOM host named `name` painted at `bounds` this frame (Astryx patch R46): on
    /// the web, the element the app registered under that name (`gpui_web::dom_host`) shows
    /// there. The [`dom_host`](crate::dom_host) element calls it; an element painting its own
    /// can too. `focus` is focused when the DOM element takes the focus, and focusing it
    /// focuses the DOM element; `a11y_node` is the element's accessibility node, where the DOM
    /// element joins the accessibility tree. It does nothing where the platform has no DOM
    /// overlays.
    pub fn paint_dom_host(
        &mut self,
        bounds: Bounds<Pixels>,
        name: impl Into<SharedString>,
        focus: Option<&FocusHandle>,
        a11y_node: Option<u64>,
    ) {
        self.invalidator.debug_assert_paint();
        if !self.dom_overlays_supported {
            return;
        }
        let name = name.into();
        let id = dom_host_overlay_id(&name);
        // Painted more than once in a frame, it shows where it was painted first.
        if self
            .next_frame
            .dom_overlays
            .iter()
            .any(|entry| entry.overlay.id == id)
        {
            return;
        }
        let focused = focus.is_some_and(|focus| focus.is_focused(self));
        self.push_dom_overlay(
            id,
            DomOverlayKind::Host { name },
            bounds,
            focused,
            a11y_node,
            focus.cloned(),
            None,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn push_dom_overlay(
        &mut self,
        id: DomOverlayId,
        kind: DomOverlayKind,
        bounds: Bounds<Pixels>,
        focused: bool,
        a11y_node: Option<u64>,
        focus: Option<FocusHandle>,
        on_input: Option<Rc<dyn Fn(&CredentialInput, &mut Window, &mut App)>>,
    ) {
        let clip = bounds.intersect(&self.content_mask().bounds);
        let overlay = DomOverlay {
            id,
            kind,
            bounds,
            clip,
            covered: Vec::new(),
            opacity: self.element_opacity(),
            focused,
            a11y_node,
        };
        let scene_index = self.next_frame.scene.len();
        self.next_frame.dom_overlays.push(DomOverlayEntry {
            overlay,
            scene_index,
            focus,
            on_input,
        });
    }

    /// Finishes the frame's overlays and gives them to the platform when they changed.
    pub(crate) fn send_dom_overlays(&mut self) {
        if !self.dom_overlays_supported {
            return;
        }
        let scale_factor = self.scale_factor();
        let mut overlays = Vec::with_capacity(self.next_frame.dom_overlays.len());
        let mut listeners = FxHashMap::default();
        // A credential field's accessibility node is the one tracking its focus handle.
        let focus_nodes: FxHashMap<crate::FocusId, u64> = if self.a11y.is_active() {
            self.a11y
                .focus_ids
                .iter()
                .map(|(node, focus)| (*focus, node.0))
                .collect()
        } else {
            FxHashMap::default()
        };
        let mut seen = gpui_util::collections::FxHashSet::default();
        for entry in &self.next_frame.dom_overlays {
            if !seen.insert(entry.overlay.id) {
                continue;
            }
            let mut overlay = entry.overlay.clone();
            if overlay.a11y_node.is_none()
                && let Some(focus) = &entry.focus
            {
                overlay.a11y_node = focus_nodes.get(&focus.id).copied();
            }
            if !is_empty(&overlay.clip) {
                for primitive in self
                    .next_frame
                    .scene
                    .primitives_from(entry.scene_index.min(self.next_frame.scene.len()))
                {
                    let Some(painted) = primitive.covering_bounds() else {
                        continue;
                    };
                    let painted = Bounds {
                        origin: crate::point(
                            Pixels(painted.origin.x.0 / scale_factor),
                            Pixels(painted.origin.y.0 / scale_factor),
                        ),
                        size: crate::size(
                            Pixels(painted.size.width.0 / scale_factor),
                            Pixels(painted.size.height.0 / scale_factor),
                        ),
                    };
                    let covered = painted.intersect(&overlay.clip);
                    if !is_empty(&covered) {
                        add_covered(&mut overlay.covered, covered);
                    }
                }
            }
            listeners.insert(overlay.id, (entry.focus.clone(), entry.on_input.clone()));
            overlays.push(overlay);
        }
        self.dom_overlay_state.listeners = listeners;
        if overlays != self.dom_overlay_state.sent {
            self.dom_overlay_state.sent = overlays.clone();
            self.platform_window.update_dom_overlays(overlays);
        }
    }

    /// Handles what the platform reports from a platform element.
    pub(crate) fn handle_dom_overlay_event(&mut self, event: DomOverlayEvent, cx: &mut App) {
        match event {
            DomOverlayEvent::Focus(id) => {
                let focus = self
                    .dom_overlay_state
                    .listeners
                    .get(&id)
                    .and_then(|(focus, _)| focus.clone());
                if let Some(focus) = focus
                    && !focus.is_focused(self)
                {
                    self.focus(&focus, cx);
                }
            }
            DomOverlayEvent::Input { id, input } => {
                let listener = self
                    .dom_overlay_state
                    .listeners
                    .get(&id)
                    .and_then(|(_, listener)| listener.clone());
                if let Some(listener) = listener {
                    listener(&input, self, cx);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{point, px, size};

    fn rect(x: f32, y: f32, w: f32, h: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(x), px(y)), size(px(w), px(h)))
    }

    #[test]
    fn purposes_map_to_html() {
        use CredentialPurpose::*;
        let html: Vec<_> = [
            Username,
            EmailUsername,
            Email,
            CurrentPassword,
            NewPassword,
            OneTimeCode,
        ]
        .into_iter()
        .map(|p| {
            (
                p.input_type(),
                p.autocomplete(),
                p.input_mode(),
                p.is_secret(),
            )
        })
        .collect();
        assert_eq!(
            html,
            [
                ("text", "username", None, false),
                ("email", "username", None, false),
                ("email", "email", None, false),
                ("password", "current-password", None, true),
                ("password", "new-password", None, true),
                ("text", "one-time-code", Some("numeric"), false),
            ]
        );
    }

    #[test]
    fn covered_rects_merge() {
        let mut covered = Vec::new();
        add_covered(&mut covered, rect(0., 0., 10., 10.));
        // Inside one already there: nothing new.
        add_covered(&mut covered, rect(2., 2., 3., 3.));
        assert_eq!(covered, [rect(0., 0., 10., 10.)]);
        // Containing one there: it replaces it.
        add_covered(&mut covered, rect(0., 0., 20., 10.));
        assert_eq!(covered, [rect(0., 0., 20., 10.)]);
        // Past the limit, the union.
        for i in 0..MAX_COVERED {
            add_covered(&mut covered, rect(30. + i as f32 * 2., 0., 1., 1.));
        }
        assert_eq!(covered.len(), 1);
        assert_eq!(covered[0].origin, point(px(0.), px(0.)));
        assert_eq!(covered[0].size.height, px(10.));
    }

    #[test]
    fn ids_differ_by_kind_and_key() {
        assert_ne!(dom_host_overlay_id("a"), dom_host_overlay_id("b"));
        assert_eq!(dom_host_overlay_id("a"), dom_host_overlay_id("a"));
        assert_ne!(overlay_id("host", "a"), overlay_id("credential", "a"));
    }
}
