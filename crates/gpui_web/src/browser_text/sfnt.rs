//! Astryx patch R59: what the browser text system reads from a font file itself. The page draws
//! the glyphs, but GPUI asks for a face by family, weight and style, and lays lines out with
//! the face's metrics; both come from a few fixed-offset fields of the `name`, `OS/2`,
//! `head`, `hhea` and `post` tables, read as fontdb and swash read them, so a face matches
//! and a line's baseline sits where the cosmic-text system puts them.

/// A face's style, from `OS/2`'s `fsSelection` (fontdb's reading).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub(crate) enum FaceStyle {
    Normal,
    Italic,
    Oblique,
}

impl FaceStyle {
    /// The CSS keyword.
    #[cfg_attr(not(target_family = "wasm"), allow(dead_code))]
    pub(crate) fn css(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Italic => "italic",
            Self::Oblique => "oblique",
        }
    }
}

/// A face's line metrics in font units, as swash's `Metrics` reads them: the typographic
/// ascender, descender and line gap when `OS/2` asks for them (`USE_TYPO_METRICS`), else
/// `hhea`'s; the underline from `post`; cap and x height from `OS/2` version 2 or later.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct FaceMetrics {
    pub(crate) units_per_em: u16,
    /// Above the baseline, positive.
    pub(crate) ascent: f32,
    /// Below the baseline, positive.
    pub(crate) descent: f32,
    pub(crate) line_gap: f32,
    pub(crate) underline_position: f32,
    pub(crate) underline_thickness: f32,
    pub(crate) cap_height: f32,
    pub(crate) x_height: f32,
    pub(crate) max_advance: f32,
}

/// One face of a font file.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct FaceInfo {
    /// The typographic family (name 16) or else the family (name 1), in English where the
    /// file has it, as fontdb's first family.
    pub(crate) family: String,
    /// `OS/2`'s `usWeightClass`, 400 without the table.
    pub(crate) weight: u16,
    pub(crate) style: FaceStyle,
    /// `post`'s `isFixedPitch`.
    pub(crate) monospace: bool,
    pub(crate) metrics: FaceMetrics,
}

/// Reads the first face of a TrueType or OpenType file (or of a collection: the face a
/// `FontFace` made from the same bytes draws). `None` when the file has no `head` or no name.
pub(crate) fn read_face(data: &[u8]) -> Option<FaceInfo> {
    let start = if data.get(0..4)? == b"ttcf" {
        usize::try_from(u32_at(data, 12)?).ok()?
    } else {
        0
    };
    let table = |tag: &[u8; 4]| table(data, start, tag);
    let head = table(b"head")?;
    let units_per_em = u16_at(head, 18)?;
    let mac_style = u16_at(head, 44).unwrap_or(0);

    let mut metrics = FaceMetrics {
        units_per_em,
        ..FaceMetrics::default()
    };
    let mut weight = 400;
    let mut style = if mac_style & 2 != 0 {
        FaceStyle::Italic
    } else {
        FaceStyle::Normal
    };
    let mut have_line_metrics = false;
    if let Some(os2) = table(b"OS/2") {
        let version = u16_at(os2, 0).unwrap_or(0);
        weight = u16_at(os2, 4).filter(|weight| *weight > 0).unwrap_or(400);
        let selection = u16_at(os2, 62).unwrap_or(0);
        style = if selection & 1 != 0 {
            FaceStyle::Italic
        } else if selection & (1 << 9) != 0 {
            FaceStyle::Oblique
        } else {
            FaceStyle::Normal
        };
        metrics.underline_thickness = f32::from(i16_at(os2, 26).unwrap_or(0));
        if version >= 2 {
            metrics.x_height = f32::from(i16_at(os2, 86).unwrap_or(0));
            metrics.cap_height = f32::from(i16_at(os2, 88).unwrap_or(0));
        }
        if selection & (1 << 7) != 0
            && let (Some(ascent), Some(descent), Some(gap)) =
                (i16_at(os2, 68), i16_at(os2, 70), i16_at(os2, 72))
        {
            metrics.ascent = f32::from(ascent);
            metrics.descent = -f32::from(descent);
            metrics.line_gap = f32::from(gap);
            have_line_metrics = ascent != 0;
        }
    }
    if let Some(hhea) = table(b"hhea") {
        metrics.max_advance = f32::from(u16_at(hhea, 10).unwrap_or(0));
        if !have_line_metrics {
            metrics.ascent = f32::from(i16_at(hhea, 4).unwrap_or(0));
            metrics.descent = -f32::from(i16_at(hhea, 6).unwrap_or(0));
            metrics.line_gap = f32::from(i16_at(hhea, 8).unwrap_or(0));
        }
    }
    let mut monospace = false;
    if let Some(post) = table(b"post") {
        metrics.underline_position = f32::from(i16_at(post, 8).unwrap_or(0));
        metrics.underline_thickness = f32::from(i16_at(post, 10).unwrap_or(0));
        monospace = u32_at(post, 12).is_some_and(|pitch| pitch != 0);
    }
    let names = table(b"name")?;
    let family = name(names, 16).or_else(|| name(names, 1))?;
    Some(FaceInfo {
        family,
        weight,
        style,
        monospace,
        metrics,
    })
}

fn table<'a>(data: &'a [u8], start: usize, tag: &[u8; 4]) -> Option<&'a [u8]> {
    let count = usize::from(u16_at(data, start + 4)?);
    (0..count).find_map(|index| {
        let record = start + 12 + index * 16;
        if data.get(record..record + 4)? != tag {
            return None;
        }
        let offset = usize::try_from(u32_at(data, record + 8)?).ok()?;
        let length = usize::try_from(u32_at(data, record + 12)?).ok()?;
        data.get(offset..offset.checked_add(length)?)
    })
}

/// A name record's string: Windows' English first, then any Windows language, then
/// Unicode's, then Macintosh Roman's (read as Latin-1, which agrees with it for ASCII).
fn name(table: &[u8], id: u16) -> Option<String> {
    let count = usize::from(u16_at(table, 2)?);
    let strings = usize::from(u16_at(table, 4)?);
    let mut best: Option<(u8, String)> = None;
    for index in 0..count {
        let record = 6 + index * 12;
        let (Some(platform), Some(encoding), Some(language), Some(name_id)) = (
            u16_at(table, record),
            u16_at(table, record + 2),
            u16_at(table, record + 4),
            u16_at(table, record + 6),
        ) else {
            break;
        };
        if name_id != id {
            continue;
        }
        let rank = match (platform, encoding, language) {
            (3, 1 | 10, 0x409) => 0,
            (3, 1 | 10, _) => 1,
            (0, _, _) => 2,
            (1, 0, 0) => 3,
            _ => continue,
        };
        if best.as_ref().is_some_and(|(best, _)| *best <= rank) {
            continue;
        }
        let length = usize::from(u16_at(table, record + 8)?);
        let offset = strings + usize::from(u16_at(table, record + 10)?);
        let bytes = table.get(offset..offset + length)?;
        let text = if platform == 1 {
            bytes.iter().map(|byte| char::from(*byte)).collect()
        } else {
            let units = bytes
                .chunks_exact(2)
                .map(|pair| u16::from_be_bytes([pair[0], pair[1]]));
            char::decode_utf16(units)
                .map(|unit| unit.unwrap_or(char::REPLACEMENT_CHARACTER))
                .collect::<String>()
        };
        if !text.trim().is_empty() {
            best = Some((rank, text));
        }
    }
    best.map(|(_, text)| text)
}

fn u16_at(data: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(data.get(at..at + 2)?.try_into().ok()?))
}

fn i16_at(data: &[u8], at: usize) -> Option<i16> {
    Some(i16::from_be_bytes(data.get(at..at + 2)?.try_into().ok()?))
}

fn u32_at(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(data.get(at..at + 4)?.try_into().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn font(path: &str) -> Vec<u8> {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../assets/fonts")
            .join(path);
        std::fs::read(&path).unwrap_or_else(|error| panic!("reading {}: {error}", path.display()))
    }

    // GPUI's `NoopTextSystem` carries IBM Plex Sans Regular's metrics; the reader must agree
    // (all but the bounding box, whose width swash takes from `hhea`'s widest advance).
    #[test]
    fn reads_ibm_plex_sans_as_swash_does() {
        let face = read_face(&font("ibm-plex-sans/IBMPlexSans-Regular.ttf")).expect("a face");
        assert_eq!(face.family, "IBM Plex Sans");
        assert_eq!(
            (face.weight, face.style, face.monospace),
            (400, FaceStyle::Normal, false)
        );
        let metrics = face.metrics;
        assert_eq!(metrics.units_per_em, 1000);
        assert_eq!(
            (metrics.ascent, metrics.descent, metrics.line_gap),
            (1025., 275., 0.)
        );
        assert_eq!(
            (metrics.underline_position, metrics.underline_thickness),
            (-95., 60.)
        );
        assert_eq!((metrics.cap_height, metrics.x_height), (698., 516.));
        assert_eq!(metrics.max_advance, 1306.);
    }

    #[test]
    fn reads_weight_style_and_pitch() {
        let semibold_italic =
            read_face(&font("ibm-plex-sans/IBMPlexSans-SemiBoldItalic.ttf")).expect("a face");
        assert_eq!(semibold_italic.family, "IBM Plex Sans");
        assert_eq!(
            (semibold_italic.weight, semibold_italic.style),
            (600, FaceStyle::Italic)
        );
        let mono = read_face(&font("lilex/Lilex-Bold.ttf")).expect("a face");
        assert_eq!(mono.family, "Lilex");
        assert_eq!((mono.weight, mono.monospace), (700, true));
    }

    #[test]
    fn rejects_what_is_not_a_font() {
        assert_eq!(read_face(b""), None);
        assert_eq!(read_face(b"not a font at all, only text"), None);
        let mut truncated = font("lilex/Lilex-Regular.ttf");
        truncated.truncate(200);
        assert_eq!(read_face(&truncated), None);
    }
}
