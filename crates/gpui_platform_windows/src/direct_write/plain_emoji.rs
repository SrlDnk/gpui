//! Remembers the glyph of each emoji, so that a line of plain text with emoji is laid out from
//! known words and emoji.

use std::ops::Range;

use gpui::{FontId, FontRun, GlyphId, LineLayout, Pixels, Point, px};
use gpui_util::{ResultExt as _, collections::FxHashMap};
use smallvec::SmallVec;
use unicode_segmentation::UnicodeSegmentation as _;

use super::{
    DirectWriteComponents, DirectWriteState, LineScratch, has_emoji_presentation,
    is_emoji_by_default, plain_text,
};

const MAX_KNOWN_EMOJI: usize = 4096;
/// In UTF-8. The longest emoji of Unicode have 35 bytes.
const MAX_EMOJI_LEN: usize = 64;

/// The emoji that came up in text in one font.
#[derive(Default)]
pub(super) struct KnownEmoji {
    /// By the bits of the font size, because the advances are in pixels. An emoji that isn't drawn
    /// with one glyph in color has `None`.
    sizes: FxHashMap<u32, FxHashMap<Box<str>, Option<EmojiGlyph>>>,
    len: usize,
}

#[derive(Clone, Copy)]
pub(super) struct EmojiGlyph {
    pub(super) font_id: FontId,
    pub(super) id: GlyphId,
    /// Relative to the pen.
    pub(super) offset: Point<Pixels>,
    pub(super) advance: f32,
}

impl EmojiGlyph {
    fn from_layout(layout: &LineLayout) -> Option<Self> {
        let [run] = layout.runs.as_slice() else {
            return None;
        };
        let mut glyphs = run.glyphs.iter();
        let glyph = glyphs.next().filter(|glyph| glyph.is_emoji)?;
        glyphs.next().is_none().then_some(Self {
            font_id: run.font_id,
            id: glyph.id,
            offset: glyph.position,
            advance: layout.width.as_f32(),
        })
    }
}

impl KnownEmoji {
    fn get(&self, font_size: f32, emoji: &str) -> Option<Option<EmojiGlyph>> {
        self.sizes.get(&font_size.to_bits())?.get(emoji).copied()
    }

    fn insert(&mut self, font_size: f32, emoji: &str, glyph: Option<EmojiGlyph>) {
        if self.len >= MAX_KNOWN_EMOJI {
            self.sizes.clear();
            self.len = 0;
        }
        self.len += 1;
        let emoji_of_size = self.sizes.entry(font_size.to_bits()).or_default();
        emoji_of_size.insert(emoji.into(), glyph);
    }
}

/// The emoji of a line by their UTF-8 ranges.
pub(super) type EmojiRanges = SmallVec<[Range<usize>; 4]>;

/// Finds the emoji of a line. Returns `None` if the line also has other characters that aren't
/// plain.
#[cold]
pub(super) fn emoji_in_plain_text(text: &str) -> Option<EmojiRanges> {
    let mut emoji = EmojiRanges::new();
    let mut end = 0;
    while let Some(plain) = text[end..].find(|character| !plain_text::is_plain(character)) {
        let start = end + plain;
        // Splitting text into graphemes takes long, and most other lines end here.
        if !may_start_emoji(&text[start..]) {
            return None;
        }
        let cluster = text[start..].graphemes(true).next()?;
        // A skin tone belongs to the character before it.
        if !has_emoji_presentation(cluster)
            || cluster.starts_with(is_skin_tone)
            || cluster.len() > MAX_EMOJI_LEN
        {
            return None;
        }
        end = start + cluster.len();
        emoji.push(start..end);
    }
    Some(emoji)
}

fn may_start_emoji(text: &str) -> bool {
    let mut characters = text.chars();
    characters.next().is_some_and(is_emoji_by_default)
        || characters
            .next()
            .is_some_and(|next| next == '\u{FE0F}' || is_skin_tone(next))
}

fn is_skin_tone(character: char) -> bool {
    matches!(character, '\u{1F3FB}'..='\u{1F3FF}')
}

impl DirectWriteState {
    /// Returns the glyph that a text layout gives an emoji, if it is only one.
    pub(super) fn emoji_glyph(
        &self,
        components: &DirectWriteComponents,
        scratch: &mut LineScratch,
        emoji: &str,
        font_size: f32,
        font_id: FontId,
    ) -> Option<EmojiGlyph> {
        let known = &self.fonts[font_id.0].known_emoji;
        if let Some(glyph) = known.lock().get(font_size, emoji) {
            return glyph;
        }
        let font_runs = [FontRun {
            font_id,
            len: emoji.len(),
        }];
        let layout = self
            .layout_text(components, scratch, emoji, px(font_size), &font_runs, None)
            .log_err()?;
        // DirectWrite puts emoji whose fallback font is left to it into glyph runs of their own.
        let named = self.name_fallback_fonts(components, emoji, &font_runs);
        let glyph = EmojiGlyph::from_layout(&layout)
            .filter(|glyph| named.emoji_are_in_color && glyph.font_id != font_id);
        // A font that DirectWrite serves for the first time gets its id only after this line.
        if glyph.is_some_and(|glyph| glyph.font_id.0 >= self.fonts.len()) {
            return None;
        }
        known.lock().insert(font_size, emoji, glyph);
        scratch.plain_text.has_new_text = true;
        glyph
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_emoji_are_bounded() {
        let mut known = KnownEmoji::default();
        for size in 0..2 {
            for index in 0..MAX_KNOWN_EMOJI {
                known.insert(size as f32, &index.to_string(), None);
                assert!(matches!(
                    known.get(size as f32, &index.to_string()),
                    Some(None)
                ));
                let kept = known.sizes.values().map(FxHashMap::len).sum::<usize>();
                assert!(kept == known.len && kept <= MAX_KNOWN_EMOJI);
            }
        }
        assert!(known.get(0.0, "1").is_none());
    }

    #[test]
    fn emoji_are_found_in_plain_text() {
        let found = |text: &str| emoji_in_plain_text(text).map(|emoji| emoji.to_vec());
        assert_eq!(found("Да 😀, 👍🏽!"), Some(vec![5..9, 11..19]));
        assert_eq!(found("❤\u{fe0f}⭐"), Some(vec![0..6, 6..9]));
        for text in [
            "Да → 😀",
            "Да 😀 →",
            "1\u{fe0f}\u{20e3}",
            "e\u{301}😀",
            "❤",
            "Да🏽",
            "⭐\u{fe0e}",
            "→\u{fe0f}",
        ] {
            assert_eq!(found(text), None, "{text:?}");
        }
        let joined = |count| ["😀"; 12][..count].join("\u{200d}");
        assert_eq!(found(&joined(9)), Some(vec![0..60]));
        assert_eq!(found(&joined(10)), None);
    }
}
