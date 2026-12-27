//! Glyphs look the same whether Windows rasterized them together or one by one.

use std::{borrow::Cow, thread};

use anyhow::{Context as _, Result};
use gpui::{
    Bounds, DevicePixels, FontId, FontRun, LineLayout, PlatformTextSystem, RenderGlyphParams, Size,
    font, point, px,
};

use windows::Win32::Graphics::DirectWrite::{
    DWRITE_TEXTURE_ALIASED_1x1, DWRITE_TEXTURE_CLEARTYPE_3x1,
};

use super::{DirectWriteTextSystem, LINE_SCRATCH, has_paint_graphs};

fn lay_out(
    system: &DirectWriteTextSystem,
    font_id: FontId,
    font_size: f32,
    text: &str,
) -> LineLayout {
    let len = text.len();
    system.layout_line(text, px(font_size), &[FontRun { font_id, len }])
}

fn requests(line: &LineLayout, scale_factor: f32) -> Vec<RenderGlyphParams> {
    let glyphs = line.runs.iter().flat_map(|run| {
        run.glyphs.iter().map(|glyph| RenderGlyphParams {
            font_id: run.font_id,
            glyph_id: glyph.id,
            font_size: line.font_size,
            subpixel_variant: point(0, 0),
            scale_factor,
            is_emoji: glyph.is_emoji,
            subpixel_rendering: false,
            dilation: 0,
        })
    });
    glyphs.collect()
}

type Picture = (Bounds<DevicePixels>, Option<(Size<DevicePixels>, Vec<u8>)>);

fn draw(system: &DirectWriteTextSystem, params: &RenderGlyphParams) -> Result<Picture> {
    let bounds = system.glyph_raster_bounds(params)?;
    let pixels = if bounds.is_empty() {
        None
    } else {
        Some(system.rasterize_glyph(params, bounds)?)
    };
    Ok((bounds, pixels))
}

/// The bounds of all pictures in the run for the glyph of `params`, or `None` without a run.
fn batch_bounds(
    system: &DirectWriteTextSystem,
    params: &RenderGlyphParams,
) -> Result<Option<Bounds<DevicePixels>>> {
    let state = system.state.read();
    let Some(run) = state.rasterize_batch(&system.components, params)? else {
        return Ok(None);
    };
    let texture = if params.subpixel_rendering && !params.is_emoji {
        DWRITE_TEXTURE_CLEARTYPE_3x1
    } else {
        DWRITE_TEXTURE_ALIASED_1x1
    };
    // SAFETY: the run is a live COM object.
    let rect = unsafe { run.GetAlphaTextureBounds(texture)? };
    Ok(Some(Bounds::from_corners(
        point(rect.left.into(), rect.top.into()),
        point(rect.right.into(), rect.bottom.into()),
    )))
}

/// The bounds of the glyphs when each of them is drawn.
fn joined_bounds(
    system: &DirectWriteTextSystem,
    glyphs: &[RenderGlyphParams],
) -> Result<Bounds<DevicePixels>> {
    let mut joined: Option<Bounds<DevicePixels>> = None;
    for params in glyphs {
        let bounds = system.glyph_raster_bounds(params)?;
        if !bounds.is_empty() {
            joined = Some(joined.map_or(bounds, |joined| joined.union(&bounds)));
        }
    }
    joined.context("nothing was drawn")
}

/// Draws the text with batches in one system and glyph by glyph in another one, and returns the
/// number of glyphs. Each system has a copy of the font in memory, so the font cache of Windows
/// can't give one the pictures of the other.
fn compare(family: &'static str, font_file: &[u8], font_size: f32, text: &str) -> Result<usize> {
    let line = |system: &DirectWriteTextSystem| -> Result<Vec<RenderGlyphParams>> {
        system.add_fonts(vec![Cow::Owned(font_file.to_vec())])?;
        let font_id = system.font_id(&font(family))?;
        let mut line = requests(&lay_out(system, font_id, font_size, text), 1.0);
        line.retain(|params| params.font_id == font_id);
        for (ix, params) in line.iter_mut().enumerate() {
            if !params.is_emoji {
                params.subpixel_variant.x = (ix / 7 % 4) as u8;
                params.subpixel_rendering = ix / 100 % 2 == 1;
            }
        }
        Ok(line)
    };
    let batched = DirectWriteTextSystem::new()?;
    let alone = DirectWriteTextSystem::new()?;
    let (line, line_alone) = (line(&batched)?, line(&alone)?);
    assert_eq!(line.len(), line_alone.len());
    let mut runs = 0;
    for (params, params_alone) in line.iter().zip(&line_alone) {
        // A picture that was already asked for gets no run.
        alone.state.read().glyph_batches.lock().take(params_alone);
        runs += usize::from(batch_bounds(&batched, params)?.is_some());
        let expected = draw(&alone, params_alone)?;
        assert_eq!(draw(&batched, params)?, expected, "{family} {params:?}");
    }
    let drawn = line.len();
    assert!(runs > 0 && runs < drawn, "{runs} runs for {drawn} glyphs");
    Ok(drawn)
}

fn windows_font(file: &str) -> Result<Vec<u8>> {
    let folder = std::env::var("SystemRoot").context("no folder of Windows")?;
    Ok(std::fs::read(format!("{folder}\\Fonts\\{file}"))?)
}

/// The emoji font of Windows with only its flat layers, as Windows 10 has it. DirectWrite doesn't
/// draw the paint graphs that it has on Windows 11.
fn emoji_font_with_layers() -> Result<Vec<u8>> {
    let mut font = windows_font("seguiemj.ttf")?;
    let count = usize::from(u16::from_be_bytes([font[4], font[5]]));
    let colr = font[12..]
        .chunks_exact(16)
        .take(count)
        .find(|record| record.starts_with(b"COLR"))
        .context("no color glyphs")?;
    let offset = u32::from_be_bytes([colr[8], colr[9], colr[10], colr[11]]) as usize;
    font[offset..offset + 2].fill(0);
    Ok(font)
}

#[test]
fn every_emoji_looks_the_same_alone_and_in_a_batch() -> Result<()> {
    let ranges = [
        '\u{1f300}'..='\u{1f64f}',
        '\u{1f680}'..='\u{1f6ff}',
        '\u{1f7e0}'..='\u{1f7eb}',
        '\u{1f900}'..='\u{1f9ff}',
        '\u{1fa70}'..='\u{1faff}',
    ];
    let mut emoji: String = ranges.into_iter().flatten().collect();
    for symbol in "0123456789#*".chars() {
        emoji.extend([symbol, '\u{fe0f}', '\u{20e3}']);
    }
    for symbol in "❤☺✌☀☁✈⚽⛄♻⚠✂✔✖©®™ℹ↔▶◀".chars() {
        emoji.extend([symbol, '\u{fe0f}']);
    }
    emoji.push_str("👍🏻👍🏽👍🏿👨‍👩‍👧‍👦👩🏽‍🚀🧑‍🤝‍🧑🏳️‍🌈🏴‍☠️❤️‍🔥👁️‍🗨️🐻‍❄️");
    let segoe = emoji_font_with_layers()?;
    for font_size in [14.0, 21.0, 33.7, 60.0] {
        let drawn = compare("Segoe UI Emoji", &segoe, font_size, &emoji)?;
        assert!(drawn > 1000, "only {drawn} emoji were drawn");
    }
    Ok(())
}

#[test]
fn text_looks_the_same_alone_and_in_a_batch() -> Result<()> {
    let letters: String = ('!'..='~').chain('¡'..='ſ').chain('Ѐ'..='ӿ').collect();
    let plex = include_bytes!("../../../../assets/fonts/ibm-plex-sans/IBMPlexSans-Regular.ttf");
    let lilex = include_bytes!("../../../../assets/fonts/lilex/Lilex-Regular.ttf");
    for font_size in [13.0, 21.0, 36.4, 90.0] {
        for (family, font_file) in [("IBM Plex Sans", &plex[..]), ("Lilex", &lilex[..])] {
            compare(family, font_file, font_size, &letters)?;
        }
        for (family, file) in [
            ("Arial", "arial.ttf"),
            ("Segoe UI", "segoeui.ttf"),
            ("Times New Roman", "times.ttf"),
        ] {
            let drawn = compare(family, &windows_font(file)?, font_size, &letters)?;
            assert!(drawn > 400, "only {drawn} glyphs of {family} were drawn");
        }
    }
    Ok(())
}

#[test]
fn a_line_is_rasterized_in_one_run() -> Result<()> {
    let system = DirectWriteTextSystem::new()?;
    let font_id = system.font_id(&font("Segoe UI"))?;
    let mut glyphs = requests(&lay_out(&system, font_id, 17.0, "a'_|W a"), 1.0);
    for subpixel_rendering in [false, true] {
        for params in &mut glyphs {
            params.subpixel_rendering = subpixel_rendering;
        }
        let batch = batch_bounds(&system, &glyphs[0])?;
        for params in &glyphs {
            assert_eq!(batch_bounds(&system, params)?, None);
        }
        assert_eq!(batch, Some(joined_bounds(&system, &glyphs)?));
    }
    // Another position needs other pictures, from this glyph on.
    for params in &mut glyphs {
        params.subpixel_variant.x = 3;
    }
    let batch = batch_bounds(&system, &glyphs[2])?;
    assert_eq!(batch, Some(joined_bounds(&system, &glyphs[2..5])?));
    Ok(())
}

#[test]
fn the_glyphs_of_every_new_line_are_remembered() -> Result<()> {
    let system = DirectWriteTextSystem::new()?;
    let font_id = system.font_id(&font("Segoe UI"))?;
    // English is shaped word by word, Russian is not shaped, Chinese is in another font. The
    // fourth line has a known and a new word, and the last one a line break and an emoji.
    for (text, count) in [
        ("fjord", 5),
        ("жук", 3),
        ("天地", 2),
        ("fjord why", 4),
        ("abc\ndeq 😀", 6),
    ] {
        let known = system.state.read().glyph_batches.lock().waiting_len();
        for _ in 0..2 {
            lay_out(&system, font_id, 18.0, text);
            let waiting = system.state.read().glyph_batches.lock().waiting_len();
            assert_eq!(waiting - known, count, "{text}");
        }
    }
    Ok(())
}

#[test]
fn lines_of_known_words_are_skipped() -> Result<()> {
    let system = DirectWriteTextSystem::new()?;
    let font_id = system.font_id(&font("Segoe UI"))?;
    let has_new_text = |text: &str| {
        lay_out(&system, font_id, 18.0, text);
        let scratch = LINE_SCRATCH.take();
        let has_new_text = scratch.plain_text.has_new_text;
        LINE_SCRATCH.set(scratch);
        has_new_text
    };
    // DirectWrite lays out the first line of a font.
    assert!(has_new_text("Vote"));
    let waiting = || system.state.read().glyph_batches.lock().waiting_len();
    for (text, count) in [("Vote Away", 5), ("Vote Away Today", 2)] {
        let known = waiting();
        assert!(has_new_text(text), "{text}");
        assert_eq!(waiting() - known, count, "{text}");
        // A word is known once it has come up twice.
        has_new_text(text);
        assert!(!has_new_text(text), "{text}");
    }
    assert!(has_new_text("Vote Away\nVote 😀"));
    Ok(())
}

#[test]
fn all_layers_of_emoji_are_rasterized_in_one_run() -> Result<()> {
    let system = DirectWriteTextSystem::new()?;
    system.add_fonts(vec![Cow::Owned(emoji_font_with_layers()?)])?;
    let font_id = system.font_id(&font("Segoe UI Emoji"))?;
    // The layers of one emoji, and of emoji with different shapes.
    for text in ["😀", "➖📏🗼🍕"] {
        let mut glyphs = requests(&lay_out(&system, font_id, 28.0, text), 1.0);
        // It makes no difference for emoji.
        glyphs[0].subpixel_rendering = text == "😀";
        let batch = batch_bounds(&system, &glyphs[0])?;
        for params in &glyphs {
            assert_eq!(batch_bounds(&system, params)?, None);
            params_have_layers(&system, params)?;
        }
        glyphs[0].subpixel_rendering = false;
        assert_eq!(batch, Some(joined_bounds(&system, &glyphs)?), "{text}");
    }
    Ok(())
}

#[test]
fn emoji_with_paint_graphs_get_no_batch() -> Result<()> {
    let system = DirectWriteTextSystem::new()?;
    system.add_fonts(vec![Cow::Owned(windows_font("seguiemj.ttf")?)])?;
    let font_id = system.font_id(&font("Segoe UI Emoji"))?;
    // Before Windows 11, the font has only flat layers.
    if has_paint_graphs(&system.state.read().fonts[font_id.0].font_face) {
        for params in requests(&lay_out(&system, font_id, 28.0, "➖📏🗼🍕"), 1.0) {
            assert_eq!(batch_bounds(&system, &params)?, None);
        }
    }
    Ok(())
}

fn params_have_layers(system: &DirectWriteTextSystem, params: &RenderGlyphParams) -> Result<()> {
    let state = system.state.read();
    let layers = state.color_layers(&system.components, params)?;
    anyhow::ensure!(!layers.is_empty(), "{params:?} has no layers");
    Ok(())
}

#[test]
fn drawing_a_glyph_rasterizes_its_batch() -> Result<()> {
    let system = DirectWriteTextSystem::new()?;
    system.add_fonts(vec![Cow::Owned(emoji_font_with_layers()?)])?;
    for (family, text) in [("Segoe UI", "xyz"), ("Segoe UI Emoji", "😀🍕")] {
        let font_id = system.font_id(&font(family))?;
        let glyphs = requests(&lay_out(&system, font_id, 19.0, text), 1.5);
        system.glyph_raster_bounds(&glyphs[0])?;
        let last = &glyphs[glyphs.len() - 1];
        let known = system.state.read().glyph_batches.lock().take(last);
        assert!(known.is_empty(), "{text}");
    }
    Ok(())
}

#[test]
fn emoji_without_layers_are_drawn() -> Result<()> {
    let system = DirectWriteTextSystem::new()?;
    let font_id = system.font_id(&font("Segoe UI"))?;
    let mut params = requests(&lay_out(&system, font_id, 16.0, "W"), 1.0).remove(0);
    params.is_emoji = true;
    assert_eq!(batch_bounds(&system, &params)?, None);
    assert!(draw(&system, &params)?.1.is_some());
    // Glyphs that the font doesn't have fail or are empty. The emoji after them are drawn.
    for glyph_id in [65_535, 70_000] {
        params.glyph_id.0 = glyph_id;
        let _ = draw(&system, &params);
    }
    let emoji = requests(&lay_out(&system, font_id, 16.0, "🍕"), 1.0).remove(0);
    assert!(draw(&system, &emoji)?.1.is_some());
    Ok(())
}

#[test]
fn lines_are_laid_out_while_glyphs_are_drawn() -> Result<()> {
    const TEXT: &str = "Hello 😀🚀";
    let draw_line = |system: &DirectWriteTextSystem, font_id| {
        let line = lay_out(system, font_id, 15.0, TEXT);
        let glyphs = requests(&line, 1.0).into_iter();
        glyphs
            .map(|params| draw(system, &params))
            .collect::<Result<Vec<_>>>()
    };
    let system = DirectWriteTextSystem::new()?;
    let font_id = system.font_id(&font("Segoe UI"))?;
    let expected = draw_line(&system, font_id)?;
    let system = DirectWriteTextSystem::new()?;
    let font_id = system.font_id(&font("Segoe UI"))?;
    thread::scope(|scope| {
        for thread in 0..3 {
            let system = &system;
            scope.spawn(move || {
                for ix in 0..200 {
                    lay_out(system, font_id, 15.0, &format!("{thread} {ix} 🍕🐶"));
                }
            });
        }
        for _ in 0..50 {
            assert_eq!(draw_line(&system, font_id).unwrap(), expected);
        }
    });
    Ok(())
}
