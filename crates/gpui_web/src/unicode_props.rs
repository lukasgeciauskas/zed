//! Astryx patch R74: the few Unicode properties gpui_web's text asks about a character: its
//! emoji properties, whether it is a Han ideograph, and whether its script joins its letters.
//!
//! A browser holds every Unicode table already, behind its `RegExp`'s `\p{…}` classes, so a
//! browser build asks the page and carries no table of its own: unicode-properties' emoji and
//! category tables and unicode-script's tables leave the module (about 70 KB raw in the LAM ASM
//! example's main module). Each character is asked once and remembered. Natively (gpui_web's
//! tests) the crates answer, so the classification built on these properties is tested on the
//! same logic. The browser's tables are its own Unicode version (Unicode 16 in the browsers of
//! 2026); an emoji newer than a browser's tables is text to it, as it would be to its fonts.

/// What gpui_web asks of a character.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct CharProps(u8);

impl CharProps {
    /// `Emoji`.
    const EMOJI: u8 = 1;
    /// `Emoji_Presentation`.
    const EMOJI_PRESENTATION: u8 = 1 << 1;
    /// `Emoji_Modifier_Base`.
    const EMOJI_MODIFIER_BASE: u8 = 1 << 2;
    /// `Emoji_Modifier` (the skin tones).
    const EMOJI_MODIFIER: u8 = 1 << 3;
    /// `Emoji_Component`.
    const EMOJI_COMPONENT: u8 = 1 << 4;
    /// `Script=Han` and `General_Category=Other_Letter`: an ideograph, not a radical or mark.
    const HAN_LETTER: u8 = 1 << 5;
    /// A script Chromium calls cursive (`IsCursiveScript`): Arabic, Syriac, N'Ko, Mandaic,
    /// Mongolian, Phags-pa and Hanifi Rohingya.
    const JOINS: u8 = 1 << 6;

    /// The properties of `c`.
    pub(crate) fn of(c: char) -> Self {
        if c.is_ascii() {
            // ASCII's only property here: the digits, `#` and `*` are emoji components
            // (keycaps).
            return Self(if matches!(c, '0'..='9' | '#' | '*') {
                Self::EMOJI | Self::EMOJI_COMPONENT
            } else {
                0
            });
        }
        imp::of(c)
    }

    fn has(self, flag: u8) -> bool {
        self.0 & flag != 0
    }

    pub(crate) fn is_emoji(self) -> bool {
        self.has(Self::EMOJI)
    }

    pub(crate) fn is_emoji_presentation(self) -> bool {
        self.has(Self::EMOJI_PRESENTATION)
    }

    pub(crate) fn is_emoji_modifier_base(self) -> bool {
        self.has(Self::EMOJI_MODIFIER_BASE)
    }

    pub(crate) fn is_emoji_modifier(self) -> bool {
        self.has(Self::EMOJI_MODIFIER)
    }

    /// `Emoji` and `Emoji_Component` both, as unicode-properties' `is_emoji_component`.
    pub(crate) fn is_emoji_component(self) -> bool {
        self.has(Self::EMOJI) && self.has(Self::EMOJI_COMPONENT)
    }

    pub(crate) fn is_han_letter(self) -> bool {
        self.has(Self::HAN_LETTER)
    }

    #[cfg_attr(
        not(any(test, all(target_family = "wasm", feature = "browser-text"))),
        allow(dead_code)
    )]
    pub(crate) fn joins(self) -> bool {
        self.has(Self::JOINS)
    }
}

/// A regional indicator (U+1F1E6 to U+1F1FF), two of which make a flag.
pub(crate) fn is_regional_indicator(c: char) -> bool {
    matches!(c, '\u{1f1e6}'..='\u{1f1ff}')
}

/// The page's `RegExp`: one class a property, tested on the character alone.
#[cfg(target_family = "wasm")]
mod imp {
    use std::cell::RefCell;
    use std::collections::HashMap;

    use super::CharProps;

    /// Each property's class, with the bit it sets.
    const CLASSES: [(u8, &str); 7] = [
        (CharProps::EMOJI, r"^\p{Emoji}$"),
        (CharProps::EMOJI_PRESENTATION, r"^\p{Emoji_Presentation}$"),
        (CharProps::EMOJI_MODIFIER_BASE, r"^\p{Emoji_Modifier_Base}$"),
        (CharProps::EMOJI_MODIFIER, r"^\p{Emoji_Modifier}$"),
        (CharProps::EMOJI_COMPONENT, r"^\p{Emoji_Component}$"),
        (CharProps::HAN_LETTER, r"^(?=\p{Script=Han})\p{Lo}$"),
        (
            CharProps::JOINS,
            r"^[\p{Script=Arabic}\p{Script=Syriac}\p{Script=Nko}\p{Script=Mandaic}\p{Script=Mongolian}\p{Script=Phags_Pa}\p{Script=Hanifi_Rohingya}]$",
        ),
    ];

    thread_local! {
        static PATTERNS: Vec<(u8, js_sys::RegExp)> = CLASSES
            .iter()
            .map(|(flag, source)| (*flag, js_sys::RegExp::new(source, "u")))
            .collect();
        static KNOWN: RefCell<HashMap<char, CharProps>> = RefCell::default();
    }

    pub(super) fn of(c: char) -> CharProps {
        if let Some(known) = KNOWN.with(|known| known.borrow().get(&c).copied()) {
            return known;
        }
        let text = c.to_string();
        let props = PATTERNS.with(|patterns| {
            CharProps(
                patterns
                    .iter()
                    .filter(|(_, pattern)| pattern.test(&text))
                    .fold(0, |bits, (flag, _)| bits | flag),
            )
        });
        KNOWN.with(|known| known.borrow_mut().insert(c, props));
        props
    }
}

/// The tables of unicode-properties and unicode-script.
#[cfg(not(target_family = "wasm"))]
mod imp {
    use unicode_properties::{EmojiStatus, GeneralCategory, UnicodeEmoji, UnicodeGeneralCategory};
    use unicode_script::{Script, UnicodeScript};

    use super::CharProps;

    pub(super) fn of(c: char) -> CharProps {
        let status = c.emoji_status();
        let mut bits = 0;
        let mut set = |flag: u8, on: bool| {
            if on {
                bits |= flag;
            }
        };
        set(CharProps::EMOJI, c.is_emoji_char());
        set(
            CharProps::EMOJI_PRESENTATION,
            matches!(
                status,
                EmojiStatus::EmojiPresentation
                    | EmojiStatus::EmojiPresentationAndModifierBase
                    | EmojiStatus::EmojiPresentationAndEmojiComponent
                    | EmojiStatus::EmojiPresentationAndModifierAndEmojiComponent
            ),
        );
        set(
            CharProps::EMOJI_MODIFIER_BASE,
            matches!(
                status,
                EmojiStatus::EmojiModifierBase | EmojiStatus::EmojiPresentationAndModifierBase
            ),
        );
        set(
            CharProps::EMOJI_MODIFIER,
            status == EmojiStatus::EmojiPresentationAndModifierAndEmojiComponent,
        );
        set(
            CharProps::EMOJI_COMPONENT,
            c.is_emoji_component() || matches!(status, EmojiStatus::NonEmojiButEmojiComponent),
        );
        set(
            CharProps::HAN_LETTER,
            c.script() == Script::Han && c.general_category() == GeneralCategory::OtherLetter,
        );
        set(
            CharProps::JOINS,
            matches!(
                c.script(),
                Script::Arabic
                    | Script::Syriac
                    | Script::Nko
                    | Script::Mandaic
                    | Script::Mongolian
                    | Script::Phags_Pa
                    | Script::Hanifi_Rohingya
            ),
        );
        CharProps(bits)
    }
}

#[cfg(test)]
mod tests {
    use super::{CharProps, is_regional_indicator};

    #[test]
    fn properties_of_a_few_characters() {
        let smile = CharProps::of('😀');
        assert!(smile.is_emoji() && smile.is_emoji_presentation() && !smile.is_emoji_component());
        let web = CharProps::of('🕸');
        assert!(web.is_emoji() && !web.is_emoji_presentation());
        assert!(CharProps::of('👍').is_emoji_modifier_base());
        let tone = CharProps::of('🏽');
        assert!(tone.is_emoji_modifier() && tone.is_emoji_component());
        assert!(CharProps::of('1').is_emoji_component());
        assert!(!CharProps::of('a').is_emoji());
        assert!(CharProps::of('漢').is_han_letter());
        assert!(
            !CharProps::of('⺀').is_han_letter(),
            "a radical is no ideograph"
        );
        assert!(CharProps::of('ش').joins() && CharProps::of('ᠠ').joins());
        assert!(!CharProps::of('ש').joins() && !CharProps::of('a').joins());
        assert!(is_regional_indicator('🇯') && !is_regional_indicator('A'));
    }
}
