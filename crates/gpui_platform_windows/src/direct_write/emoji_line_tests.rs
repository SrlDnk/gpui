use std::{borrow::Cow, sync::atomic::Ordering};

use anyhow::Result;
use gpui::{Font, FontId, FontRun, FontWeight, LineLayout, PlatformTextSystem as _, px};

use super::{DirectWriteTextSystem, LineScratch, has_emoji_presentation};

/// Emoji that Segoe UI Emoji draws with one glyph, and some that it draws with several.
const EMOJI: [&str; 24] = [
    "😀",
    "🎉",
    "👍🏽",
    "❤\u{fe0f}",
    "⭐",
    "☀\u{fe0f}",
    "👨‍👩‍👧",
    "👩🏽‍💻",
    "🏳\u{fe0f}‍🌈",
    "🇺🇦",
    "⌚",
    "✅",
    "🫠",
    "👋",
    "🧑🏻‍🤝‍🧑🏿",
    "㊗\u{fe0f}",
    "©\u{fe0f}",
    "😂",
    "🙏",
    "🔥",
    "1\u{fe0f}\u{20e3}",
    "☺",
    "✂\u{fe0e}",
    "🏴\u{e0067}\u{e0062}\u{e0065}\u{e006e}\u{e0067}\u{e007f}",
];

const PARTS: [&str; 26] = [
    "Привет",
    "Hello",
    "AVATAR",
    "Т",
    "To",
    "office",
    "да",
    "ГА",
    "10:30",
    "«Yes»",
    "Łódź",
    "x",
    "",
    " ",
    "  ",
    ", ",
    ". ",
    "! ",
    "\u{a0}",
    " — ",
    ")",
    "(",
    "-",
    "…",
    "№5 ",
    "'",
];

/// Repeatable random numbers.
struct Random(u64);

impl Random {
    fn below(&mut self, end: usize) -> usize {
        self.0 = self.0.wrapping_mul(0x5851_F42D_4C95_7F2D).wrapping_add(1);
        (self.0 >> 33) as usize % end
    }
}

fn text_system() -> Result<(DirectWriteTextSystem, Vec<FontId>)> {
    let fonts = DirectWriteTextSystem::new()?;
    fonts.add_fonts(vec![Cow::Borrowed(include_bytes!(
        "../../../../assets/fonts/lilex/Lilex-Regular.ttf"
    ))])?;
    let bold = Font {
        weight: FontWeight::BOLD,
        ..gpui::font("Segoe UI")
    };
    let font_ids = ["Segoe UI", "Arial", "Consolas", "Lilex", "Times New Roman"]
        .map(gpui::font)
        .iter()
        .chain([&bold])
        .map(|font| fonts.font_id(font))
        .collect::<Result<Vec<_>>>()?;
    for &font_id in &font_ids {
        // DirectWrite serves the emoji font, and each font has drawn text of its own.
        for text in EMOJI.into_iter().chain(["a"]) {
            let len = text.len();
            fonts.layout_line(text, px(14.0), &[FontRun { font_id, len }]);
        }
        let state = fonts.state.read();
        assert!(
            state.fonts[font_id.0]
                .draws_own_face
                .load(Ordering::Relaxed)
        );
    }
    Ok((fonts, font_ids))
}

/// Lays a line out with a text layout, and from known words and emoji.
fn layouts(
    fonts: &DirectWriteTextSystem,
    text: &str,
    font_size: f32,
    font_runs: &[FontRun],
) -> Result<(LineLayout, Option<LineLayout>)> {
    let state = fonts.state.read();
    let components = &fonts.components;
    let mut scratch = LineScratch::default();
    let font_size = px(font_size);
    let expected = state.layout_text(components, &mut scratch, text, font_size, font_runs, None)?;
    let plain = state.layout_plain_text(components, &mut scratch, text, font_size, font_runs);
    Ok((expected, plain))
}

fn assert_equal(expected: &LineLayout, plain: Option<LineLayout>, text: &str, runs: &[FontRun]) {
    let plain = plain.unwrap_or_else(|| panic!("{text:?} isn't plain"));
    assert_eq!(
        format!("{plain:?}"),
        format!("{expected:?}"),
        "{text:?}, {runs:?}"
    );
}

#[test]
fn random_lines_with_emoji_match_the_lines_of_a_text_layout() -> Result<()> {
    let count = 4_000;
    let (fonts, font_ids) = text_system()?;
    let mut random = Random(1);
    let mut plain_lines = 0;
    for _ in 0..count {
        let mut text = String::new();
        let mut font_runs = Vec::new();
        let is_styled = random.below(2) == 0;
        let first_font = font_ids[random.below(font_ids.len())];
        let mut run = FontRun {
            font_id: first_font,
            len: 0,
        };
        for _ in 0..=random.below(8) {
            let parts = if random.below(3) == 0 {
                &EMOJI[..]
            } else {
                &PARTS
            };
            let part = parts[random.below(parts.len())];
            text.push_str(part);
            run.len += part.len();
            if is_styled && random.below(4) == 0 {
                font_runs.push(run);
                run = FontRun {
                    font_id: font_ids[random.below(font_ids.len())],
                    len: 0,
                };
            }
        }
        font_runs.push(run);
        let font_size = [14.0, 13.0, 11.5, 28.0][random.below(4)];
        let (expected, plain) = layouts(&fonts, &text, font_size, &font_runs)?;
        if plain.is_some() {
            plain_lines += 1;
            assert_equal(&expected, plain, &text, &font_runs);
        }
    }
    assert!(
        plain_lines * 5 > count * 2,
        "only {plain_lines} of {count} lines were plain"
    );
    Ok(())
}

#[test]
fn text_after_emoji_takes_the_script_that_directwrite_gives_it() -> Result<()> {
    let (fonts, font_ids) = text_system()?;
    for emoji in [
        "😀",
        "⭐",
        "⭐✅",
        "⭐😀",
        "😀⭐",
        "😀⭐😀",
        "❤\u{fe0f}⭐",
        "⭐👍🏽",
    ] {
        for text in [
            format!("ТА{emoji}, AV"),
            format!("AV {emoji} «ТА»"),
            format!("{emoji}(10:30) ТА{emoji}. AV"),
        ] {
            for &font_id in &font_ids {
                let len = text.len();
                let font_runs = [FontRun { font_id, len }];
                let (expected, plain) = layouts(&fonts, &text, 14.0, &font_runs)?;
                assert_equal(&expected, plain, &text, &font_runs);
            }
        }
    }
    Ok(())
}

#[test]
fn every_emoji_between_words_matches_a_text_layout() -> Result<()> {
    let (fonts, font_ids) = text_system()?;
    let mut plain_lines = 0;
    for character in ('\u{203c}'..='\u{3300}').chain('\u{1f000}'..='\u{1faff}') {
        for emoji in [
            format!("{character}"),
            format!("{character}\u{fe0f}"),
            format!("{character}\u{1f3fd}"),
            format!("👩\u{200d}{character}"),
        ] {
            if !has_emoji_presentation(&emoji) {
                continue;
            }
            let text = format!("ТА{emoji}, AV");
            let font_runs = [FontRun {
                font_id: font_ids[1],
                len: text.len(),
            }];
            let (expected, plain) = layouts(&fonts, &text, 14.0, &font_runs)?;
            if plain.is_some() {
                plain_lines += 1;
                assert_equal(&expected, plain, &text, &font_runs);
            }
        }
    }
    assert!(plain_lines > 2_500, "only {plain_lines} lines were plain");
    Ok(())
}

#[test]
fn known_words_and_emoji_are_not_new_text() -> Result<()> {
    let (fonts, font_ids) = text_system()?;
    let font_id = font_ids[1];
    let state = fonts.state.read();
    let mut scratch = LineScratch::default();
    let mut is_new = |text: &str| {
        scratch.plain_text.has_new_text = false;
        scratch.text.clear();
        let len = text.len();
        let font_runs = [FontRun { font_id, len }];
        let layout = state.layout_line(&fonts.components, &mut scratch, text, px(17.0), &font_runs);
        assert!(layout.is_ok_and(|layout| layout.width > px(0.0)));
        // Only a text layout fills this text.
        let has_text_layout = !scratch.text.is_empty();
        assert!(scratch.plain_text.has_new_text || !has_text_layout);
        scratch.plain_text.has_new_text
    };
    assert!(is_new("To me 🎉"));
    is_new("To me 🎉");
    is_new("To me 🎉");
    assert!(!is_new("To me 🎉"));
    assert!(is_new("To me 🔥"));
    assert!(!is_new("To me 🔥🎉"));
    Ok(())
}

#[test]
fn other_clusters_use_a_text_layout() -> Result<()> {
    let (fonts, font_ids) = text_system()?;
    let font_id = font_ids[0];
    for cluster in [
        "©\u{fe0f}",
        "1\u{fe0f}\u{20e3}",
        "✂\u{fe0e}",
        "☺",
        "→",
        "🇺",
        "🇺🇦",
        "😀\u{301}",
        "\u{fe0f}",
        "🏴\u{e0067}\u{e0062}\u{e0065}\u{e006e}\u{e0067}\u{e007f}",
        "今",
        "ש",
    ] {
        let text = format!("Да 😀 {cluster}");
        let len = text.len();
        for _ in 0..2 {
            let (_, plain) = layouts(&fonts, &text, 14.0, &[FontRun { font_id, len }])?;
            assert!(plain.is_none(), "{text:?}");
        }
    }
    // An emoji in two styles.
    let text = "Да 👍🏽";
    let start = text.len() - "🏽".len();
    let font_runs = [(font_id, start), (font_ids[1], text.len() - start)];
    let font_runs = font_runs.map(|(font_id, len)| FontRun { font_id, len });
    let (_, plain) = layouts(&fonts, text, 14.0, &font_runs)?;
    assert!(plain.is_none());
    Ok(())
}

#[test]
fn text_in_the_emoji_font_uses_a_text_layout() -> Result<()> {
    let fonts = DirectWriteTextSystem::new()?;
    let font_id = fonts.font_id(&gpui::font("Segoe UI Emoji"))?;
    let len = "a1 😀".len();
    for _ in 0..2 {
        fonts.layout_line("a1 😀", px(14.0), &[FontRun { font_id, len }]);
        let (_, plain) = layouts(&fonts, "a1 😀", 14.0, &[FontRun { font_id, len }])?;
        assert!(plain.is_none());
    }
    Ok(())
}
