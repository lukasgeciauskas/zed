//! Astryx patch R61: the browser text system's pseudo-glyph ids, in a bounded table.
//!
//! A pseudo-glyph names a cluster's text drawn in a font and a direction (and in color, for an
//! emoji). GPUI keeps an id it was given in its atlas and its raster bounds (keyed by font, id,
//! size and subpixel offset) for the life of the window, and in its line layouts for as long
//! as they are kept, so an id never names other text later, and `rasterize_glyph` must find
//! the text of every id a kept layout can hold:
//! - A cluster of one character (almost every cluster) is its own id: the character with its
//!   direction and color in the bits above it. Nothing is stored for it.
//! - Other text (a character with marks, a word of a joining script, a ligature or a run of code
//!   symbols drawn whole, an emoji sequence) takes the next id of a counter that never goes
//!   back, and is kept in a table. When the table outgrows its capacity, the entries least
//!   recently used are forgotten, down to half the capacity, at the start of a frame
//!   (`PlatformTextSystem::forget_unused_glyphs`): GPUI then drops them from its raster bounds
//!   and the window's atlas and lays every line out again, as when fonts are added, so no
//!   layout holds a forgotten id. Entries the last frame used are never forgotten, so a page
//!   that shows more than the capacity holds them all rather than lay out every frame again.

use gpui::{FontId, GlyphId};
use std::{borrow::Cow, collections::HashMap};

/// The id of a cluster drawn by another one's image: it keeps its place and draws nothing.
pub(crate) const EMPTY_GLYPH: GlyphId = GlyphId(u32::MAX);

/// Bits of a one-character id above its character (at most U+10FFFF, 21 bits).
const RTL_BIT: u32 = 1 << 21;
const COLOR_BIT: u32 = 1 << 22;
/// The first id of the table, above every one-character id.
const FIRST_TABLE_ID: u32 = 1 << 23;
/// Past this the counter starts over at the next collection, which then forgets the whole
/// table (the ids left below `EMPTY_GLYPH` serve until then).
const LAST_TABLE_ID: u32 = u32::MAX - (1 << 20);

/// A pseudo-glyph's text, direction and color.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct GlyphText<'a> {
    pub(crate) text: Cow<'a, str>,
    pub(crate) rtl: bool,
    pub(crate) color: bool,
}

struct Entry {
    font: FontId,
    text: Box<str>,
    rtl: bool,
    color: bool,
    /// The frame that last used it.
    used: u64,
}

pub(crate) struct GlyphTable {
    capacity: usize,
    entries: HashMap<u32, Entry>,
    ids: HashMap<(FontId, bool, bool), HashMap<Box<str>, u32>>,
    next_id: u32,
    /// Counts the frames GPUI started (`collect` calls).
    frame: u64,
    restart: bool,
}

impl GlyphTable {
    pub(crate) fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(2),
            entries: HashMap::new(),
            ids: HashMap::new(),
            next_id: FIRST_TABLE_ID,
            frame: 0,
            restart: false,
        }
    }

    /// The id of `text` drawn in `font`.
    pub(crate) fn intern(&mut self, font: FontId, text: &str, rtl: bool, color: bool) -> GlyphId {
        let mut chars = text.chars();
        if let (Some(character), None) = (chars.next(), chars.next()) {
            let mut id = u32::from(character);
            if rtl {
                id |= RTL_BIT;
            }
            if color {
                id |= COLOR_BIT;
            }
            return GlyphId(id);
        }
        let frame = self.frame;
        let ids = self.ids.entry((font, rtl, color)).or_default();
        if let Some(id) = ids.get(text) {
            if let Some(entry) = self.entries.get_mut(id) {
                entry.used = frame;
            }
            return GlyphId(*id);
        }
        let id = self.next_id;
        self.next_id += 1;
        if self.next_id >= LAST_TABLE_ID {
            self.restart = true;
        }
        ids.insert(text.into(), id);
        self.entries.insert(
            id,
            Entry {
                font,
                text: text.into(),
                rtl,
                color,
                used: frame,
            },
        );
        GlyphId(id)
    }

    /// What `glyph` draws in `font`, or `None` for an id this table never gave for that font
    /// (or has forgotten, which GPUI was told).
    pub(crate) fn get(&mut self, font: FontId, glyph: GlyphId) -> Option<GlyphText<'_>> {
        if glyph == EMPTY_GLYPH {
            return None;
        }
        if glyph.0 < FIRST_TABLE_ID {
            let character = char::from_u32(glyph.0 & (RTL_BIT - 1))?;
            return Some(GlyphText {
                text: Cow::Owned(character.to_string()),
                rtl: glyph.0 & RTL_BIT != 0,
                color: glyph.0 & COLOR_BIT != 0,
            });
        }
        let frame = self.frame;
        let entry = self
            .entries
            .get_mut(&glyph.0)
            .filter(|entry| entry.font == font)?;
        entry.used = frame;
        Some(GlyphText {
            text: Cow::Borrowed(&entry.text),
            rtl: entry.rtl,
            color: entry.color,
        })
    }

    /// Entries kept (texts of more than one character).
    #[cfg(any(test, feature = "browser-text-stats"))]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    /// Starts a frame, and forgets the entries used least recently when the table has outgrown
    /// its capacity (down to half of it, never one the last frame used): what it forgot.
    pub(crate) fn collect(&mut self) -> Vec<(FontId, GlyphId)> {
        let last_frame = self.frame;
        self.frame += 1;
        if self.entries.len() <= self.capacity && !self.restart {
            return Vec::new();
        }
        let mut forgotten: Vec<(u64, u32)> = if self.restart {
            self.entries
                .iter()
                .map(|(id, entry)| (entry.used, *id))
                .collect()
        } else {
            let mut candidates: Vec<(u64, u32)> = self
                .entries
                .iter()
                .filter(|(_, entry)| entry.used < last_frame)
                .map(|(id, entry)| (entry.used, *id))
                .collect();
            candidates.sort_unstable();
            let excess = self.entries.len().saturating_sub(self.capacity / 2);
            candidates.truncate(excess);
            candidates
        };
        if self.restart {
            self.restart = false;
            self.next_id = FIRST_TABLE_ID;
        }
        forgotten.sort_unstable_by_key(|(_, id)| *id);
        forgotten
            .into_iter()
            .filter_map(|(_, id)| {
                let entry = self.entries.remove(&id)?;
                if let Some(ids) = self.ids.get_mut(&(entry.font, entry.rtl, entry.color)) {
                    ids.remove(&entry.text);
                }
                Some((entry.font, GlyphId(id)))
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_character_ids_name_their_character() {
        let mut table = GlyphTable::new(4);
        let a = table.intern(FontId(0), "a", false, false);
        assert_eq!(a, GlyphId('a' as u32));
        let alef = table.intern(FontId(0), "\u{5d0}", true, false);
        let smile = table.intern(FontId(1), "\u{1f600}", false, true);
        assert_ne!(alef, table.intern(FontId(0), "\u{5d0}", false, false));
        assert_eq!(
            table.get(FontId(7), alef),
            Some(GlyphText {
                text: "\u{5d0}".into(),
                rtl: true,
                color: false
            })
        );
        assert_eq!(table.get(FontId(1), smile).unwrap().text, "\u{1f600}");
        assert!(table.get(FontId(1), smile).unwrap().color);
        assert_eq!(table.len(), 0);
        assert_eq!(table.get(FontId(0), EMPTY_GLYPH), None);
    }

    #[test]
    fn longer_texts_take_new_ids_per_font_and_direction() {
        let mut table = GlyphTable::new(8);
        let fi = table.intern(FontId(0), "fi", false, false);
        assert!(fi.0 >= FIRST_TABLE_ID);
        assert_eq!(table.intern(FontId(0), "fi", false, false), fi);
        assert_ne!(table.intern(FontId(1), "fi", false, false), fi);
        assert_ne!(table.intern(FontId(0), "fi", true, false), fi);
        assert_eq!(table.get(FontId(0), fi).unwrap().text, "fi");
        assert_eq!(table.get(FontId(1), fi), None, "an id is its font's");
        assert_eq!(table.len(), 3);
    }

    #[test]
    fn collecting_forgets_the_least_recently_used_and_never_reuses_an_id() {
        let mut table = GlyphTable::new(4);
        let mut ids = Vec::new();
        for n in 0..4 {
            ids.push(table.intern(FontId(0), &format!("w{n}"), false, false));
            assert!(table.collect().is_empty());
        }
        ids.push(table.intern(FontId(0), "w4", false, false));
        ids.push(table.intern(FontId(0), "w5", false, false));
        // Six entries in a table of four: forgotten down to two, the oldest first, never the
        // ones the last frame used.
        let forgotten = table.collect();
        assert_eq!(
            forgotten,
            ids[..4]
                .iter()
                .map(|id| (FontId(0), *id))
                .collect::<Vec<_>>()
        );
        assert_eq!(table.len(), 2);
        assert_eq!(table.get(FontId(0), ids[0]), None);
        assert_eq!(table.get(FontId(0), ids[5]).unwrap().text, "w5");
        // A forgotten text comes back under a new id.
        let again = table.intern(FontId(0), "w0", false, false);
        assert!(!ids.contains(&again));
    }

    #[test]
    fn the_last_frames_entries_stay_even_over_capacity() {
        let mut table = GlyphTable::new(2);
        table.collect();
        let ids: Vec<GlyphId> = (0..5)
            .map(|n| table.intern(FontId(0), &format!("x{n}"), false, false))
            .collect();
        assert!(table.collect().is_empty());
        assert_eq!(table.len(), 5);
        for id in &ids {
            assert!(table.get(FontId(0), *id).is_some());
        }
    }
}
