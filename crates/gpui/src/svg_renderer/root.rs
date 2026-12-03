//! The size usvg gives an SVG document, read from its root element's `width`, `height` and
//! `viewBox` alone, and the pixel size a rasterization targets (Astryx patch R58).
//!
//! A browser build draws SVG with the page's engine (`super::web`), and the page takes an
//! `<img>`'s natural size from the same attributes, but it rounds that size to whole pixels and
//! gives a document with no `width` or `height` 300 by 150 where usvg gives it its `viewBox`.
//! These rules keep the browser's pictures the size of the native ones; native tests check them
//! against usvg and resvg.

use super::SvgSize;
use std::{borrow::Cow, ops::Range};

/// usvg's size for a length given as a percentage with no `viewBox` to take it of
/// (`usvg::Options::default_size`).
const DEFAULT_SIZE: f32 = 100.;

/// usvg's resolution for absolute units (`usvg::Options::dpi`).
const DPI: f32 = 96.;

/// The largest width or height a rasterization is given, as natively (zed#56466).
const MAX_SIZE: f32 = 8192.;

/// A length as svgtypes reads it: its number, kept in `f64` as usvg keeps it until it converts.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Length {
    /// In pixels: a number with no unit, `px`, or an absolute unit.
    Px(f32),
    /// A percentage.
    Percent(f64),
    /// `em` or `ex`, which depend on the document's font size.
    FontRelative,
}

/// A `width` or `height` attribute of the root.
#[derive(Clone, Debug)]
struct SizeAttribute {
    /// The attribute, from its name to its closing quote.
    span: Range<usize>,
    /// Its value, or `None` when usvg could not read it (and takes the default, `100%`).
    length: Option<Length>,
}

/// What the root `<svg>` start tag says about the document's size.
#[derive(Clone, Debug)]
pub(crate) struct SvgRoot {
    /// Where the element's name ends, where attributes can be added.
    name_end: usize,
    width: Option<SizeAttribute>,
    height: Option<SizeAttribute>,
    /// The `viewBox`'s width and height, when it has a valid one.
    view_box: Option<(f32, f32)>,
}

impl SvgRoot {
    /// Reads the root element's start tag, or `None` when the document's root is not an
    /// `<svg>` element (usvg rejects such a document too).
    pub(crate) fn parse(bytes: &[u8]) -> Option<Self> {
        let (name_end, attributes) = root_start_tag(bytes)?;
        let mut root = Self {
            name_end,
            width: None,
            height: None,
            view_box: None,
        };
        for attribute in attributes {
            let name = &bytes[attribute.name.clone()];
            let value = std::str::from_utf8(&bytes[attribute.value.clone()]).ok();
            match name {
                b"width" | b"height" => {
                    let size = SizeAttribute {
                        span: attribute.span,
                        length: value.and_then(parse_length),
                    };
                    if name == b"width" {
                        root.width = Some(size);
                    } else {
                        root.height = Some(size);
                    }
                }
                b"viewBox" => root.view_box = value.and_then(parse_view_box),
                _ => {}
            }
        }
        Some(root)
    }

    /// The document's size as usvg resolves it (`resolve_svg_size`), or `None` when a
    /// length is in `em` or `ex`. It may be zero or negative, which usvg rejects.
    pub(crate) fn size(&self) -> Option<(f32, f32)> {
        let width = self.width.as_ref().and_then(|attribute| attribute.length);
        let height = self.height.as_ref().and_then(|attribute| attribute.length);
        // Each as usvg computes it, to the bit (a missing length is `100%`): a percentage of
        // the viewBox, else of the default size, which `convert_percent` multiplies first.
        let length = |length: Option<Length>, view_box: Option<f32>| match length {
            None => Some(view_box.unwrap_or(DEFAULT_SIZE)),
            Some(Length::Percent(percent)) => Some(match view_box {
                Some(view_box) => view_box * (percent as f32 / 100.),
                None => DEFAULT_SIZE * percent as f32 / 100.,
            }),
            Some(Length::Px(px)) => Some(px),
            Some(Length::FontRelative) => None,
        };
        let Some((view_box_width, view_box_height)) = self.view_box else {
            return Some((length(width, None)?, length(height, None)?));
        };
        let w = length(width, Some(view_box_width))?;
        let h = length(height, Some(view_box_height))?;
        // With only one of the two, the other follows the viewBox's aspect ratio.
        Some(match (width, height) {
            (Some(_), None) => (w, view_box_height * w / view_box_width),
            (None, Some(_)) => (view_box_width * h / view_box_height, h),
            _ => (w, h),
        })
    }

    /// The document with `width` and `height` in pixels on its root (`size`), when either
    /// was missing or not in absolute units, so that a browser's natural size for it is the
    /// one usvg finds.
    pub(crate) fn with_size<'a>(
        &self,
        bytes: &'a [u8],
        (width, height): (f32, f32),
    ) -> Cow<'a, [u8]> {
        let absolute = |attribute: &Option<SizeAttribute>| {
            matches!(
                attribute,
                Some(SizeAttribute {
                    length: Some(Length::Px(_)),
                    ..
                })
            )
        };
        if absolute(&self.width) && absolute(&self.height) {
            return Cow::Borrowed(bytes);
        }
        let mut removed = [&self.width, &self.height]
            .into_iter()
            .flatten()
            .map(|attribute| attribute.span.clone())
            .collect::<Vec<_>>();
        removed.sort_by_key(|span| span.start);

        let added = format!(" width=\"{width}\" height=\"{height}\"");
        let mut out = Vec::with_capacity(bytes.len() + added.len());
        out.extend_from_slice(&bytes[..self.name_end]);
        out.extend_from_slice(added.as_bytes());
        let mut at = self.name_end;
        for span in removed {
            out.extend_from_slice(&bytes[at..span.start]);
            at = span.end;
        }
        out.extend_from_slice(&bytes[at..]);
        Cow::Owned(out)
    }
}

/// The width and height a rasterization of a document of `svg_size` is drawn at: native
/// `rasterize_tree`'s rule. The picture's pixels are these truncated to whole numbers.
pub(crate) fn raster_size((svg_width, svg_height): (f32, f32), size: SvgSize) -> (f32, f32) {
    let (mut width, mut height) = match size {
        SvgSize::Size(size) => {
            let scale = i32::from(size.width) as f32 / svg_width;
            (svg_width * scale, svg_height * scale)
        }
        SvgSize::ExactSize(size) => (i32::from(size.width) as f32, i32::from(size.height) as f32),
        SvgSize::ScaleFactor(scale) => (svg_width * scale, svg_height * scale),
    };
    if width > MAX_SIZE {
        log::warn!("Attempted to render pixmap where width ({width}) > MAX_SIZE ({MAX_SIZE})");
    }
    if height > MAX_SIZE {
        log::warn!("Attempted to render pixmap where height ({height}) > MAX_SIZE ({MAX_SIZE})");
    }
    let scale = (MAX_SIZE / width).min(MAX_SIZE / height).min(1.0);
    width *= scale;
    height *= scale;
    (width, height)
}

struct Attribute {
    span: Range<usize>,
    name: Range<usize>,
    value: Range<usize>,
}

/// The root element's start tag: where its name ends and its attributes. Skips an XML
/// declaration, processing instructions, comments and a doctype before it.
fn root_start_tag(bytes: &[u8]) -> Option<(usize, Vec<Attribute>)> {
    let mut at = 0;
    loop {
        at += bytes[at..].iter().position(|&byte| byte == b'<')?;
        let rest = &bytes[at..];
        if rest.starts_with(b"<?") {
            at += find(rest, b"?>")? + 2;
        } else if rest.starts_with(b"<!--") {
            at += find(rest, b"-->")? + 3;
        } else if rest.starts_with(b"<!") {
            at += doctype_end(rest)?;
        } else {
            break;
        }
    }
    let name_start = at + 1;
    let name_end = name_start
        + bytes[name_start..]
            .iter()
            .position(|&byte| byte.is_ascii_whitespace() || byte == b'>' || byte == b'/')?;
    let name = &bytes[name_start..name_end];
    if name != b"svg" && !name.ends_with(b":svg") {
        return None;
    }

    let mut attributes = Vec::new();
    let mut at = name_end;
    loop {
        while bytes.get(at)?.is_ascii_whitespace() {
            at += 1;
        }
        if matches!(bytes[at], b'>' | b'/') {
            return Some((name_end, attributes));
        }
        let start = at;
        while !matches!(bytes.get(at)?, b'=' | b'>' | b'/') && !bytes[at].is_ascii_whitespace() {
            at += 1;
        }
        let name = start..at;
        while bytes.get(at)?.is_ascii_whitespace() {
            at += 1;
        }
        if bytes[at] != b'=' {
            // Not well-formed XML; the browser and usvg reject it alike.
            return None;
        }
        at += 1;
        while bytes.get(at)?.is_ascii_whitespace() {
            at += 1;
        }
        let quote = *bytes.get(at)?;
        if quote != b'"' && quote != b'\'' {
            return None;
        }
        let value_start = at + 1;
        let value_end = value_start
            + bytes[value_start..]
                .iter()
                .position(|&byte| byte == quote)?;
        at = value_end + 1;
        attributes.push(Attribute {
            span: start..at,
            name,
            value: value_start..value_end,
        });
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// The length of a `<!DOCTYPE …>`, whose internal subset (`[…]`) may hold `>`.
fn doctype_end(rest: &[u8]) -> Option<usize> {
    let mut in_subset = false;
    for (index, &byte) in rest.iter().enumerate() {
        match byte {
            b'[' => in_subset = true,
            b']' => in_subset = false,
            b'>' if !in_subset => return Some(index + 1),
            _ => {}
        }
    }
    None
}

/// An SVG length as svgtypes reads it (spaces before it, none after, the unit right after the
/// number), converted as usvg converts it.
fn parse_length(value: &str) -> Option<Length> {
    let value = value.trim_start_matches(SPACES);
    let number_end = number_len(value)?;
    let number: f64 = value[..number_end]
        .parse()
        .ok()
        .filter(|n: &f64| n.is_finite())?;
    let n = number as f32;
    Some(match &value[number_end..] {
        "" | "px" => Length::Px(n),
        "%" => Length::Percent(number),
        "in" => Length::Px(n * DPI),
        "cm" => Length::Px(n * DPI / 2.54),
        "mm" => Length::Px(n * DPI / 25.4),
        "pt" => Length::Px(n * DPI / 72.),
        "pc" => Length::Px(n * DPI / 6.),
        "em" | "ex" => Length::FontRelative,
        _ => return None,
    })
}

/// What svgtypes skips as spaces.
const SPACES: [char; 4] = [' ', '\t', '\n', '\r'];

/// A `viewBox`'s width and height; `None` unless it starts with four numbers and has a
/// positive size, as svgtypes and usvg take it.
fn parse_view_box(value: &str) -> Option<(f32, f32)> {
    let mut numbers = value
        .split(|c: char| SPACES.contains(&c) || c == ',')
        .filter(|part| !part.is_empty())
        .map(|part| part.parse::<f64>().ok().filter(|n| n.is_finite()));
    let (_, _, width, height) = (
        numbers.next()??,
        numbers.next()??,
        numbers.next()??,
        numbers.next()??,
    );
    (width > 0. && height > 0.).then_some((width as f32, height as f32))
}

/// The length of the number at the start of `text`: a sign, digits with an optional
/// fraction, and an exponent where `e` is followed by digits (so `2em` is 2 and `em`).
fn number_len(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut at = usize::from(matches!(bytes.first(), Some(b'+' | b'-')));
    let digits = |at: &mut usize| {
        let start = *at;
        while bytes.get(*at).is_some_and(u8::is_ascii_digit) {
            *at += 1;
        }
        *at - start
    };
    let mut count = digits(&mut at);
    if bytes.get(at) == Some(&b'.') {
        at += 1;
        count += digits(&mut at);
    }
    if count == 0 {
        return None;
    }
    if matches!(bytes.get(at), Some(b'e' | b'E')) {
        let mut exponent = at + 1;
        if matches!(bytes.get(exponent), Some(b'+' | b'-')) {
            exponent += 1;
        }
        if digits(&mut exponent) > 0 {
            at = exponent;
        }
    }
    Some(at)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DevicePixels, Size, SvgRenderer};
    use std::sync::Arc;

    /// Documents whose root gives its size in every way usvg reads.
    const DOCUMENTS: &[&str] = &[
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24"/>"#,
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 12"/>"#,
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0,0,30.5,10"/>"#,
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="48" viewBox="0 0 24 12"/>"#,
        r#"<svg xmlns="http://www.w3.org/2000/svg" height="36" viewBox="0 0 24 12"/>"#,
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="50%" height="25%" viewBox="0 0 40 20"/>"#,
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="50%" height="20"/>"#,
        r#"<svg xmlns="http://www.w3.org/2000/svg"/>"#,
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="24pt" height="12pt"/>"#,
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="1in" height="2.54cm"/>"#,
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="10mm" height="2pc"/>"#,
        r#"<svg xmlns="http://www.w3.org/2000/svg" width=" 10.5px" height='7.25'/>"#,
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="10 px" height="12px " viewBox="0 0 5 3"/>"#,
        r#"<svg xmlns="http://www.w3.org/2000/svg" width=".5e1" height="5." viewBox="0 0 5 3"/>"#,
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="1e1" height="2.5E+1"/>"#,
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="oops" height="16" viewBox="0 0 8 4"/>"#,
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 0 4"/>"#,
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!-- A comment with <svg width="1"> in it. -->
<!DOCTYPE svg PUBLIC "-//W3C//DTD SVG 1.1//EN" "http://www.w3.org/Graphics/SVG/1.1/DTD/svg11.dtd" [
  <!ENTITY e "<svg>">
]>
<svg
  xmlns="http://www.w3.org/2000/svg"
  viewBox = "0 0 64 32" ><rect width="1" height="1"/></svg>"#,
    ];

    fn usvg_size(document: &str) -> (f32, f32) {
        let tree = usvg::Tree::from_str(document, &usvg::Options::default()).unwrap();
        (tree.size().width(), tree.size().height())
    }

    #[test]
    fn root_size_is_usvgs() {
        for document in DOCUMENTS {
            let root = SvgRoot::parse(document.as_bytes()).unwrap();
            assert_eq!(root.size(), Some(usvg_size(document)), "{document}");
        }
    }

    #[test]
    fn a_document_given_its_size_keeps_it() {
        for document in DOCUMENTS {
            let root = SvgRoot::parse(document.as_bytes()).unwrap();
            let size = root.size().unwrap();
            let sized = root.with_size(document.as_bytes(), size);
            let sized = std::str::from_utf8(&sized).unwrap();
            assert_eq!(usvg_size(sized), size, "{sized}");
            let root = SvgRoot::parse(sized.as_bytes()).unwrap();
            assert!(
                matches!(
                    root.width.and_then(|width| width.length),
                    Some(Length::Px(_))
                ) && matches!(
                    root.height.and_then(|height| height.length),
                    Some(Length::Px(_))
                ),
                "{sized}"
            );
        }
        let absolute = DOCUMENTS[0].as_bytes();
        let root = SvgRoot::parse(absolute).unwrap();
        assert!(matches!(
            root.with_size(absolute, (24., 24.)),
            Cow::Borrowed(_)
        ));
    }

    #[test]
    fn font_relative_sizes_and_other_roots_are_not_read() {
        let em = r#"<svg xmlns="http://www.w3.org/2000/svg" width="2em" height="1em"/>"#;
        assert_eq!(SvgRoot::parse(em.as_bytes()).unwrap().size(), None);
        for document in [
            "",
            "<html><svg/></html>",
            "<svg",
            r#"<svg width=12>"#,
            "<!-- <svg> -->",
        ] {
            assert!(
                SvgRoot::parse(document.as_bytes()).is_none_or(|root| root.size().is_none()),
                "{document}"
            );
        }
        let prefixed = r#"<svg:svg xmlns:svg="http://www.w3.org/2000/svg" width="3" height="4"/>"#;
        assert_eq!(
            SvgRoot::parse(prefixed.as_bytes()).unwrap().size(),
            Some((3., 4.))
        );
    }

    #[test]
    fn raster_size_is_natives() -> anyhow::Result<()> {
        let renderer = SvgRenderer::new(Arc::new(()));
        let device = |width, height| Size::new(DevicePixels(width), DevicePixels(height));
        let sizes = [
            SvgSize::Size(device(24, 24)),
            SvgSize::Size(device(17, 3)),
            SvgSize::ExactSize(device(40, 10)),
            SvgSize::ScaleFactor(1.),
            SvgSize::ScaleFactor(1.37),
            SvgSize::ScaleFactor(500.),
        ];
        for document in DOCUMENTS {
            let svg = renderer.parse_svg(document.as_bytes())?;
            let svg_size = SvgRoot::parse(document.as_bytes()).unwrap().size().unwrap();
            for size in sizes {
                let image = renderer.render_parsed(&svg, size)?;
                // render_parsed draws a scale factor at SMOOTH_SVG_SCALE_FACTOR times.
                let size = match size {
                    SvgSize::ScaleFactor(scale) => {
                        SvgSize::ScaleFactor(scale * super::super::SMOOTH_SVG_SCALE_FACTOR)
                    }
                    size => size,
                };
                let (width, height) = raster_size(svg_size, size);
                assert_eq!(
                    image.size(0),
                    device(width as i32, height as i32),
                    "{document}"
                );
            }
        }
        Ok(())
    }
}
