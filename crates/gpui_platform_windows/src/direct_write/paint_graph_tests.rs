use std::borrow::Cow;
use std::collections::BTreeSet;

use anyhow::{Context as _, Result};
use gpui::{
    DevicePixels, Font, FontRun, FontStyle, FontWeight, GlyphId, PlatformTextSystem as _,
    RenderGlyphParams, point, px,
};

use super::{
    DirectWriteTextSystem, GlyphAnalysis, d2d_color_glyph::trim_transparent_bgra, has_paint_graphs,
};

const COLOR_V1_FONT: &[u8] = include_bytes!("../../../gpui/test_fonts/GpuiTestColorV1.ttf");

fn render_params(
    font_id: gpui::FontId,
    glyph_id: GlyphId,
    font_size: f32,
    scale_factor: f32,
) -> RenderGlyphParams {
    RenderGlyphParams {
        font_id,
        glyph_id,
        font_size: px(font_size),
        subpixel_variant: point(0, 0),
        scale_factor,
        is_emoji: true,
        subpixel_rendering: false,
        dilation: 0,
    }
}

fn distinct_rgba_count(bgra: &[u8]) -> usize {
    let (pixels, _) = bgra.as_chunks::<4>();
    pixels
        .iter()
        .filter(|pixel| pixel[3] > 0)
        .copied()
        .collect::<BTreeSet<_>>()
        .len()
}

fn has_color_variation(bgra: &[u8]) -> bool {
    let (pixels, _) = bgra.as_chunks::<4>();
    pixels
        .iter()
        .any(|&[b, g, r, a]| a > 0 && (r != g || g != b))
}

#[test]
fn colr_v1_solid_glyph_renders_dark_red_across_scales() -> Result<()> {
    let fonts = DirectWriteTextSystem::new()?;
    fonts.add_fonts(vec![Cow::Borrowed(COLOR_V1_FONT)])?;
    let font_id = fonts.font_id(&Font {
        family: "GpuiTestColorV1".into(),
        ..Default::default()
    })?;
    let a_id = fonts
        .glyph_for_char(font_id, 'A')
        .context("missing 'A' in GpuiTestColorV1")?;
    assert!(
        fonts.state.read().fonts[font_id.0]
            .face_info
            .is_color_glyph(a_id)
    );

    // Shaping marks 'A' as emoji.
    let layout = fonts.layout_line(
        "A",
        px(24.0),
        &[FontRun {
            font_id,
            len: "A".len(),
        }],
    );
    let shaped: Vec<_> = layout.runs.iter().flat_map(|r| &r.glyphs).collect();
    assert_eq!(shaped.len(), 1);
    assert!(shaped[0].is_emoji);

    for (font_size, scale_factor) in [(16.0, 1.0), (32.0, 1.0), (24.0, 2.0)] {
        let params = render_params(font_id, a_id, font_size, scale_factor);
        let bounds = fonts.glyph_raster_bounds(&params)?;
        assert!(
            !bounds.is_empty(),
            "empty bounds for 'A' at {font_size}@{scale_factor}"
        );
        {
            let state = fonts.state.read();
            let measured = state.measured.lock();
            assert!(
                matches!(
                    measured.as_ref().map(|entry| &entry.analysis),
                    Some(GlyphAnalysis::ColorBitmap(_))
                ),
                "expected cached ColorBitmap for COLRv1 glyph 'A' at {font_size}@{scale_factor}"
            );
        }
        let (raster_size, pixels) = fonts.rasterize_glyph(&params, bounds)?;
        assert_eq!(raster_size, bounds.size);
        assert_eq!(
            pixels.len(),
            (raster_size.width.0 * raster_size.height.0 * 4) as usize
        );
        // 'A' is solid dark red (1.0 -> 0.5, 0.0, 0.0, 1.0) -> BGRA [0, 0, ~128, 255].
        let (bgra, _) = pixels.as_chunks::<4>();
        let opaque: Vec<_> = bgra.iter().filter(|p| p[3] > 200).collect();
        assert!(
            !opaque.is_empty(),
            "'A' at {font_size}@{scale_factor} has no opaque pixels"
        );
        for pixel in opaque {
            let [b, g, r, _a] = *pixel;
            assert!(
                b <= 4 && g <= 4 && (115..=140).contains(&r),
                "expected dark red BGRA for 'A' at {font_size}@{scale_factor}, got {pixel:?}"
            );
        }
        // Uncached path must match cached path byte-for-byte.
        let uncached = fonts.rasterize_glyph(&params, bounds)?;
        assert_eq!(
            (raster_size, pixels),
            uncached,
            "cached and uncached COLRv1 renders differ at {font_size}@{scale_factor}"
        );
    }
    Ok(())
}

#[test]
fn colr_v1_gradients_composites_and_text_color_render_accurately() -> Result<()> {
    let fonts = DirectWriteTextSystem::new()?;
    fonts.add_fonts(vec![Cow::Borrowed(COLOR_V1_FONT)])?;
    let font_id = fonts.font_id(&Font {
        family: "GpuiTestColorV1".into(),
        ..Default::default()
    })?;

    // Linear gradient ('L'), radial ('R'), sweep ('S'), composite ('C') all combine red and blue.
    for ch in ['L', 'R', 'S', 'C'] {
        let glyph_id = fonts
            .glyph_for_char(font_id, ch)
            .with_context(|| format!("missing {ch:?}"))?;
        let params = render_params(font_id, glyph_id, 24.0, 1.0);
        let bounds = fonts.glyph_raster_bounds(&params)?;
        assert!(!bounds.is_empty(), "empty bounds for {ch:?}");
        let (_, pixels) = fonts.rasterize_glyph(&params, bounds)?;
        let (bgra, _) = pixels.as_chunks::<4>();
        let has_red = bgra
            .iter()
            .any(|&[b, _g, r, a]| a > 200 && r > 180 && b < 80);
        let has_blue = bgra
            .iter()
            .any(|&[b, _g, r, a]| a > 200 && b > 180 && r < 80);
        assert!(
            has_red && has_blue,
            "{ch:?} should contain both red and blue pixels (bounds={bounds:?}, distinct={})",
            distinct_rgba_count(&pixels)
        );
    }

    // 'L' has clipBox (100, 0, 500, 300) in 1000 UPEM -> 400x300 -> at 20px, ~8x6.
    let l_id = fonts.glyph_for_char(font_id, 'L').unwrap();
    let l_params = render_params(font_id, l_id, 20.0, 1.0);
    let l_bounds = fonts.glyph_raster_bounds(&l_params)?;
    assert!(
        (l_bounds.size.width.0 - 8).abs() <= 1 && (l_bounds.size.height.0 - 6).abs() <= 1,
        "'L' clipBox bounds unexpected: {l_bounds:?}"
    );
    assert!(
        l_bounds.origin.y.0 < 0,
        "'L' should lie above baseline: {l_bounds:?}"
    );

    // 'N' is nested translated semi-transparent blue (0.5 alpha).
    let n_id = fonts.glyph_for_char(font_id, 'N').unwrap();
    let n_params = render_params(font_id, n_id, 20.0, 1.0);
    let n_bounds = fonts.glyph_raster_bounds(&n_params)?;
    assert!(!n_bounds.is_empty(), "empty bounds for 'N'");
    let (_, n_pixels) = fonts.rasterize_glyph(&n_params, n_bounds)?;
    let (n_bgra, _) = n_pixels.as_chunks::<4>();
    assert!(
        n_bgra
            .iter()
            .any(|&[b, g, r, a]| b > 200 && g <= 10 && r <= 10 && (100..=155).contains(&a)),
        "'N' should have semi-transparent straight blue pixels"
    );

    // 'T' uses TEXT_COLOR (0xFFFF) with 0.5 alpha -> black with ~128 alpha.
    let t_id = fonts.glyph_for_char(font_id, 'T').unwrap();
    let t_params = render_params(font_id, t_id, 20.0, 1.0);
    let t_bounds = fonts.glyph_raster_bounds(&t_params)?;
    assert!(!t_bounds.is_empty(), "empty bounds for 'T'");
    let (_, t_pixels) = fonts.rasterize_glyph(&t_params, t_bounds)?;
    let (t_bgra, _) = t_pixels.as_chunks::<4>();
    assert!(
        t_bgra
            .iter()
            .any(|&[b, g, r, a]| b <= 4 && g <= 4 && r <= 4 && (100..=155).contains(&a)),
        "'T' should render foreground text color as semi-transparent black"
    );

    // 'E' (no outline), 'H' (huge clipBox), 'O'/'P' (recursive) must not panic or OOM.
    for ch in ['E', 'H', 'O', 'P'] {
        let glyph_id = fonts
            .glyph_for_char(font_id, ch)
            .with_context(|| format!("missing {ch:?}"))?;
        let params = render_params(font_id, glyph_id, 24.0, 1.0);
        let bounds = fonts.glyph_raster_bounds(&params)?;
        if !bounds.is_empty() {
            let _ = fonts.rasterize_glyph(&params, bounds)?;
        }
    }
    Ok(())
}

#[test]
fn segoe_ui_emoji_renders_colr_v1_fluent_shading() -> Result<()> {
    let fonts = DirectWriteTextSystem::new()?;
    let font_id = fonts.font_id(&Font {
        family: "Segoe UI Emoji".into(),
        ..Default::default()
    })?;
    let layout = fonts.layout_line(
        "😀",
        px(32.0),
        &[FontRun {
            font_id,
            len: "😀".len(),
        }],
    );
    let glyph = layout
        .runs
        .iter()
        .flat_map(|run| &run.glyphs)
        .next()
        .context("missing grinning face glyph")?;
    assert!(glyph.is_emoji);

    // Before Windows 11, the font has only flat layers.
    if !has_paint_graphs(&fonts.state.read().fonts[font_id.0].font_face) {
        return Ok(());
    }
    let params = render_params(font_id, glyph.id, 32.0, 1.0);
    let bounds = fonts.glyph_raster_bounds(&params)?;
    assert!(!bounds.is_empty(), "empty bounds for 😀");
    let (_, v1_pixels) = fonts.rasterize_glyph(&params, bounds)?;
    assert!(has_color_variation(&v1_pixels));

    // Fluent 3D gradients produce far more distinct colors than flat COLRv0 layers.
    let v1_colors = distinct_rgba_count(&v1_pixels);
    assert!(
        v1_colors > 40,
        "expected rich COLRv1 gradient shading for 😀, got only {v1_colors} colors"
    );
    Ok(())
}

#[test]
fn paint_graphs_follow_the_scale_factor_and_have_no_border() -> Result<()> {
    let fonts = DirectWriteTextSystem::new()?;
    fonts.add_fonts(vec![Cow::Borrowed(COLOR_V1_FONT)])?;
    let font_id = fonts.font_id(&Font {
        family: "GpuiTestColorV1".into(),
        ..Default::default()
    })?;
    for ch in ['A', 'L', 'R', 'S', 'C', 'N', 'T'] {
        let glyph_id = fonts
            .glyph_for_char(font_id, ch)
            .with_context(|| format!("missing {ch:?}"))?;
        let draw = |font_size, scale_factor| {
            let params = render_params(font_id, glyph_id, font_size, scale_factor);
            let bounds = fonts.glyph_raster_bounds(&params)?;
            anyhow::Ok((bounds, fonts.rasterize_glyph(&params, bounds)?.1))
        };
        let (bounds, pixels) = draw(20.0, 2.0)?;
        assert!(draw(40.0, 1.0)? == (bounds, pixels.clone()), "{ch:?}");

        let width = bounds.size.width.0 as usize;
        let rows: Vec<_> = pixels.as_chunks::<4>().0.chunks_exact(width).collect();
        for row in [rows[0], rows[rows.len() - 1]] {
            assert!(row.iter().any(|pixel| pixel[3] > 0), "{ch:?} {bounds:?}");
        }
        for column in [0, width - 1] {
            assert!(
                rows.iter().any(|row| row[column][3] > 0),
                "{ch:?} {bounds:?}"
            );
        }
    }
    Ok(())
}

/// Direct2D makes every layer of an emoji bolder and slants it if the font does so for text.
#[test]
fn emoji_keep_their_shape_in_bold_and_italic_text() -> Result<()> {
    let fonts = DirectWriteTextSystem::new()?;
    let draw = |weight, style| {
        let font_id = fonts.font_id(&Font {
            family: "Segoe UI".into(),
            weight,
            style,
            ..Default::default()
        })?;
        let text = "a😀";
        let len = text.len();
        let layout = fonts.layout_line(text, px(28.0), &[FontRun { font_id, len }]);
        let emoji = layout.runs.last().context("no emoji")?;
        let has_paint_graphs = {
            let state = fonts.state.read();
            has_paint_graphs(&state.fonts[emoji.font_id.0].font_face)
        };
        let params = render_params(emoji.font_id, emoji.glyphs[0].id, 28.0, 1.0);
        let bounds = fonts.glyph_raster_bounds(&params)?;
        let (_, pixels) = fonts.rasterize_glyph(&params, bounds)?;
        anyhow::Ok(has_paint_graphs.then_some((bounds, pixels)))
    };
    // Before Windows 11, the emoji font has only flat layers.
    let Some(plain) = draw(FontWeight::NORMAL, FontStyle::Normal)? else {
        return Ok(());
    };
    for (weight, style) in [
        (FontWeight::BOLD, FontStyle::Normal),
        (FontWeight::NORMAL, FontStyle::Italic),
        (FontWeight::BOLD, FontStyle::Italic),
    ] {
        assert!(
            draw(weight, style)?.as_ref() == Some(&plain),
            "{weight:?} {style:?}"
        );
    }
    Ok(())
}

#[test]
fn transparent_borders_are_trimmed_without_an_overflow() {
    // Fully transparent buffer trims to None.
    assert!(
        trim_transparent_bgra(point(DevicePixels(0), DevicePixels(0)), 2, 2, vec![0; 16]).is_none()
    );

    // 4x4 buffer with non-zero alpha only at (1, 2) -> (2, 2).
    let mut pbgra = vec![0u8; 4 * 4 * 4];
    pbgra[(2 * 4 + 1) * 4..][..4].copy_from_slice(&[10, 20, 30, 255]);
    pbgra[(2 * 4 + 2) * 4..][..4].copy_from_slice(&[40, 50, 60, 128]);
    let (trimmed_bounds, trimmed_pixels) =
        trim_transparent_bgra(point(DevicePixels(10), DevicePixels(-5)), 4, 4, pbgra).unwrap();
    assert_eq!(
        trimmed_bounds.origin,
        point(DevicePixels(11), DevicePixels(-3))
    );
    assert_eq!(trimmed_bounds.size.width.0, 2);
    assert_eq!(trimmed_bounds.size.height.0, 1);
    assert_eq!(trimmed_pixels, vec![10, 20, 30, 255, 40, 50, 60, 128]);

    // Overflowing origin + offset returns None cleanly.
    let mut single = vec![0u8; 4 * 4];
    single[4..8].copy_from_slice(&[0, 0, 255, 255]);
    assert!(
        trim_transparent_bgra(point(DevicePixels(i32::MAX), DevicePixels(0)), 2, 2, single)
            .is_none()
    );
}
