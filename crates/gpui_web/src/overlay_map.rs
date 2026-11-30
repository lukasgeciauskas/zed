//! Platform elements over the canvas, the half with no DOM in it (Astryx patches R45 and
//! R46), so it is tested natively: where an element shows once its clip and what is painted
//! over it are taken away, as a CSS `clip-path`, and how a credential field's `<input>` is
//! written.

use gpui::{Bounds, CredentialPurpose, Pixels, point, px, size};

/// What remains of `clip` once each of `covered` is taken away, as rectangles that don't
/// overlap.
pub(crate) fn visible_rects(
    clip: Bounds<Pixels>,
    covered: &[Bounds<Pixels>],
) -> Vec<Bounds<Pixels>> {
    let mut visible = if is_empty(&clip) {
        Vec::new()
    } else {
        vec![clip]
    };
    for cover in covered {
        let mut next = Vec::with_capacity(visible.len() + 3);
        for rect in visible {
            subtract(rect, cover, &mut next);
        }
        visible = next;
        if visible.is_empty() {
            break;
        }
    }
    visible
}

fn is_empty(rect: &Bounds<Pixels>) -> bool {
    rect.size.width <= px(0.) || rect.size.height <= px(0.)
}

/// Pushes what remains of `rect` without `cover`: up to four bands, above, below, left and
/// right of the part they share.
fn subtract(rect: Bounds<Pixels>, cover: &Bounds<Pixels>, out: &mut Vec<Bounds<Pixels>>) {
    let shared = rect.intersect(cover);
    if is_empty(&shared) {
        out.push(rect);
        return;
    }
    let (left, top) = (rect.origin.x, rect.origin.y);
    let (right, bottom) = (rect.bottom_right().x, rect.bottom_right().y);
    let (shared_left, shared_top) = (shared.origin.x, shared.origin.y);
    let (shared_right, shared_bottom) = (shared.bottom_right().x, shared.bottom_right().y);
    let mut push = |x0: Pixels, y0: Pixels, x1: Pixels, y1: Pixels| {
        let band = Bounds::new(point(x0, y0), size(x1 - x0, y1 - y0));
        if !is_empty(&band) {
            out.push(band);
        }
    };
    push(left, top, right, shared_top);
    push(left, shared_bottom, right, bottom);
    push(left, shared_top, shared_left, shared_bottom);
    push(shared_right, shared_top, right, shared_bottom);
}

/// How an element at `bounds` is clipped to show only `visible`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Clip {
    /// It shows whole.
    None,
    /// It shows nowhere.
    Hidden,
    /// A CSS `clip-path` value, in the element's own coordinates.
    Path(String),
}

/// The clip that shows only `visible` of an element at `bounds`.
pub(crate) fn clip(bounds: Bounds<Pixels>, visible: &[Bounds<Pixels>]) -> Clip {
    if visible.is_empty() {
        return Clip::Hidden;
    }
    if visible.len() == 1 && visible[0] == bounds {
        return Clip::None;
    }
    let mut path = String::from("path('");
    for rect in visible {
        let x = f32::from(rect.origin.x - bounds.origin.x);
        let y = f32::from(rect.origin.y - bounds.origin.y);
        let (w, h) = (f32::from(rect.size.width), f32::from(rect.size.height));
        path.push_str(&format!("M{x} {y}h{w}v{h}h{}z", -w));
    }
    path.push_str("')");
    Clip::Path(path)
}

/// The attributes of a credential field's `<input>` (R45), besides its value: its type,
/// `autocomplete` and `name` (password managers read both), its keyboard, and no help a
/// GPUI field doesn't give (spelling, capitals, corrections).
pub(crate) fn credential_attributes(
    purpose: CredentialPurpose,
) -> Vec<(&'static str, &'static str)> {
    let mut attributes = vec![
        ("type", purpose.input_type()),
        ("autocomplete", purpose.autocomplete()),
        ("name", purpose.autocomplete()),
        ("spellcheck", "false"),
        ("autocapitalize", "off"),
        ("autocorrect", "off"),
    ];
    if let Some(mode) = purpose.input_mode() {
        attributes.push(("inputmode", mode));
    }
    attributes
}

/// The CSS for the elements over the canvas: the accessibility mirror (R44), whose
/// elements are there for assistive technology and show nothing, and the platform elements
/// (R45, R46), whose credential fields show nothing of their own either: the GPUI field under
/// them paints the text, the caret and the selection. Browsers paint an autofilled field's
/// background with `!important`, which only a transition long enough to never end keeps away.
pub(crate) const STYLE_SHEET: &str = "\
.gpui-a11y{position:fixed;margin:0;padding:0;border:0;overflow:clip;pointer-events:none;\
color:transparent;z-index:0;contain:layout style}\
.gpui-a11y *{position:absolute;box-sizing:border-box;margin:0;padding:0;border:0;\
outline:none;background:none;color:transparent;white-space:pre;overflow:visible;\
font:12px/1 sans-serif}\
.gpui-a11y *::selection{background:transparent}\
.gpui-overlays{position:fixed;margin:0;padding:0;border:0;overflow:clip;pointer-events:none;\
z-index:1}\
.gpui-overlays form{position:absolute;left:0;top:0;width:0;height:0;margin:0;padding:0;\
border:0;overflow:visible}\
.gpui-overlays [data-gpui-host]{position:absolute;box-sizing:border-box;margin:0;padding:0;\
border:0;pointer-events:auto}\
.gpui-overlays input[data-gpui-credential]{position:absolute;box-sizing:border-box;margin:0;\
padding:0 2px;border:0;outline:none;background:transparent;color:transparent;\
-webkit-text-fill-color:transparent;caret-color:transparent;box-shadow:none;\
appearance:none;-webkit-appearance:none;font-size:16px;pointer-events:auto}\
.gpui-overlays input[data-gpui-credential]::selection{background:transparent}\
.gpui-overlays input[data-gpui-credential]::placeholder{color:transparent}\
.gpui-overlays input[data-gpui-credential]::-ms-reveal,\
.gpui-overlays input[data-gpui-credential]::-ms-clear{display:none}\
.gpui-overlays input[data-gpui-credential]:-webkit-autofill,\
.gpui-overlays input[data-gpui-credential]:autofill{-webkit-text-fill-color:transparent;\
transition:background-color 600000s 0s,color 600000s 0s}\
";

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: f32, y: f32, w: f32, h: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(x), px(y)), size(px(w), px(h)))
    }

    fn area(rects: &[Bounds<Pixels>]) -> f32 {
        rects
            .iter()
            .map(|r| f32::from(r.size.width) * f32::from(r.size.height))
            .sum()
    }

    #[test]
    fn uncovered_shows_whole() {
        let bounds = rect(10., 60., 100., 65.);
        let visible = visible_rects(bounds, &[]);
        assert_eq!(visible, [bounds]);
        assert_eq!(clip(bounds, &visible), Clip::None);
    }

    #[test]
    fn a_clip_and_a_cover_cut_it() {
        let bounds = rect(10., 60., 100., 65.);
        let clipped = rect(10., 60., 100., 40.);
        let visible = visible_rects(clipped, &[]);
        assert_eq!(
            clip(bounds, &visible),
            Clip::Path("path('M0 0h100v40h-100z')".into())
        );
        // A popover over its right part.
        let visible = visible_rects(clipped, &[rect(60., 70., 50., 30.)]);
        assert_eq!(area(&visible), 100. * 40. - 50. * 30.);
        for (i, a) in visible.iter().enumerate() {
            for b in &visible[i + 1..] {
                assert!(is_empty(&a.intersect(b)), "{a:?} and {b:?} overlap");
            }
        }
        let Clip::Path(path) = clip(bounds, &visible) else {
            panic!("a path");
        };
        assert!(path.starts_with("path('M0 0h100v10h-100z"), "{path}");
    }

    #[test]
    fn overlapping_covers_and_everything_covered() {
        let clip_rect = rect(0., 0., 100., 100.);
        let visible = visible_rects(
            clip_rect,
            &[rect(0., 0., 60., 60.), rect(40., 40., 60., 60.)],
        );
        assert_eq!(area(&visible), 10000. - 3600. - 3600. + 400.);
        let visible = visible_rects(clip_rect, &[rect(-5., -5., 200., 200.)]);
        assert!(visible.is_empty());
        assert_eq!(clip(clip_rect, &visible), Clip::Hidden);
        // Clipped away whole.
        assert!(visible_rects(rect(0., 0., 0., 10.), &[]).is_empty());
    }

    #[test]
    fn the_style_sheet_shows_nothing_of_its_own() {
        for rule in [
            // The mirror: there for assistive technology, never painted or hit.
            ".gpui-a11y{position:fixed",
            "pointer-events:none;\ncolor:transparent",
            "overflow:clip",
            // Credential inputs: hit, focused and filled, painted by the GPUI field.
            "-webkit-text-fill-color:transparent;caret-color:transparent",
            "pointer-events:auto}",
            "transition:background-color 600000s",
        ] {
            assert!(
                STYLE_SHEET
                    .replace('\n', "")
                    .contains(&rule.replace('\n', "")),
                "{rule}"
            );
        }
    }

    #[test]
    fn credential_inputs() {
        assert_eq!(
            credential_attributes(CredentialPurpose::CurrentPassword),
            [
                ("type", "password"),
                ("autocomplete", "current-password"),
                ("name", "current-password"),
                ("spellcheck", "false"),
                ("autocapitalize", "off"),
                ("autocorrect", "off"),
            ]
        );
        let code = credential_attributes(CredentialPurpose::OneTimeCode);
        assert!(code.contains(&("inputmode", "numeric")));
        assert!(code.contains(&("autocomplete", "one-time-code")));
        let email = credential_attributes(CredentialPurpose::EmailUsername);
        assert!(email.contains(&("type", "email")));
        assert!(email.contains(&("autocomplete", "username")));
    }
}
