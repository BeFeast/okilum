use gpui::{font, point, px, FontRun, PlatformTextSystem, RenderGlyphParams};
use std::{borrow::Cow, sync::Arc};

fn fixture() -> Arc<dyn PlatformTextSystem> {
    fixture_with_emoji(include_bytes!(
        "../../../../okilum-shell/tests/fixtures/fonts/noto-color-emoji-cbdt.ttf"
    ))
}

fn fixture_with_emoji(emoji: &'static [u8]) -> Arc<dyn PlatformTextSystem> {
    let system = gpui_wgpu::CosmicTextSystem::new_without_system_fonts("Noto Sans");
    system
        .add_fonts(vec![
            Cow::Borrowed(include_bytes!(
                "../../../../okilum-shell/assets/brand/fonts/noto-sans-400.ttf"
            )),
            Cow::Borrowed(include_bytes!(
                "../../../../okilum-shell/assets/brand/fonts/cascadia-code-400.ttf"
            )),
            Cow::Borrowed(emoji),
        ])
        .unwrap();
    Arc::new(system)
}

#[test]
fn color_font_without_brain_still_resolves_its_available_emoji() {
    let inner = fixture_with_emoji(include_bytes!(
        "../../../../okilum-shell/tests/fixtures/fonts/noto-color-emoji-no-brain-cbdt.ttf"
    ));
    let body = inner.font_id(&font("Noto Sans")).unwrap();
    let line = inner.layout_line(
        "🐕",
        px(18.),
        &[FontRun {
            len: "🐕".len(),
            font_id: body,
        }],
    );
    let fallback = line
        .runs
        .iter()
        .find(|run| {
            run.glyphs
                .iter()
                .any(|glyph| glyph.id.0 != 0 && glyph.is_emoji)
        })
        .expect("positive control: the real CBDT face supplies dog fallback");
    assert!(inner.glyph_for_char(fallback.font_id, '🧠').is_none());
    assert!(inner.glyph_for_char(fallback.font_id, '😀').is_none());
    assert!(inner.glyph_for_char(fallback.font_id, 'm').is_none());

    let system = super::super::text_platform::shaper(inner);
    let emoji = system
        .font_id(&font("Noto Color Emoji"))
        .expect("one unavailable probe glyph must not disable the color font");
    assert!(system.glyph_for_char(emoji, '🐕').is_some());
    assert_eq!(system.font_id(&font("Noto Color Emoji")).unwrap(), emoji);
}

#[test]
fn ubuntu_cbdt_font_is_reachable_through_platform_fallback() {
    let system = fixture();
    assert!(system
        .all_font_names()
        .iter()
        .any(|name| name == "Noto Color Emoji"));
    let body = system.font_id(&font("Noto Sans")).unwrap();
    assert!(
        system.glyph_for_char(body, 'm').is_some(),
        "real Latin font control"
    );
    let line = system.layout_line(
        "🧠",
        px(18.),
        &[FontRun {
            len: "🧠".len(),
            font_id: body,
        }],
    );
    let glyphs: Vec<_> = line.runs.iter().flat_map(|run| &run.glyphs).collect();
    assert!(!glyphs.is_empty(), "real shaping produced glyphs");
    assert!(
        glyphs.iter().all(|glyph| glyph.id.0 != 0 && glyph.is_emoji),
        "CBDT fallback exists"
    );
}

#[test]
fn ubuntu_cbdt_emoji_shape_and_raster_in_note_and_code_runs() {
    for family in ["Noto Sans", "Cascadia Code"] {
        // Isolate the font database: the test cannot borrow a successful
        // lookup or installed font from a previous test or the host OS.
        let system = super::super::text_platform::shaper(fixture());
        let body = system.font_id(&font(family)).unwrap();
        let emoji = system
            .font_id(&font("Noto Color Emoji"))
            .expect("named emoji font remains available");
        assert_eq!(system.font_id(&font("Noto Color Emoji")).unwrap(), emoji);
        assert!(
            system
                .all_font_names()
                .iter()
                .any(|name| name == "Noto Color Emoji"),
            "lookup must not remove the face"
        );
        assert!(
            system.glyph_for_char(emoji, 'm').is_none(),
            "stock emoji face has no Latin m"
        );
        for sample in ["✅", "❌", "🐕", "🧠", "👩‍💻"] {
            let prefix = if family == "Noto Sans" {
                "Note: "
            } else {
                "// code: "
            };
            let text = format!("{prefix}{sample} tail");
            let runs = [
                FontRun {
                    len: prefix.len(),
                    font_id: body,
                },
                FontRun {
                    len: sample.len(),
                    font_id: emoji,
                },
                FontRun {
                    len: " tail".len(),
                    font_id: body,
                },
            ];
            let layout = system.layout_line(&text, px(18.), &runs);
            assert_eq!(layout.len, text.len(), "source bytes remain exact");
            let glyphs: Vec<_> = layout
                .runs
                .iter()
                .flat_map(|run| {
                    run.glyphs
                        .iter()
                        .filter(|glyph| {
                            (prefix.len()..prefix.len() + sample.len()).contains(&glyph.index)
                        })
                        .map(move |glyph| (run.font_id, glyph))
                })
                .collect();
            assert!(!glyphs.is_empty(), "{family}: {sample} was shaped");
            for (font_id, glyph) in glyphs {
                assert!(
                    glyph.id.0 != 0 && glyph.is_emoji,
                    "{family}: {sample} uses the color face"
                );
                let params = RenderGlyphParams {
                    font_id,
                    glyph_id: glyph.id,
                    font_size: px(18.),
                    subpixel_variant: point(0, 0),
                    scale_factor: 1.,
                    is_emoji: glyph.is_emoji,
                    subpixel_rendering: false,
                    dilation: 0,
                };
                let bounds = system.glyph_raster_bounds(&params).unwrap();
                let (size, pixels) = system.rasterize_glyph(&params, bounds).unwrap();
                assert!(size.width.0 > 0 && size.height.0 > 0);
                assert_eq!(
                    pixels.len(),
                    size.width.0 as usize * size.height.0 as usize * 4
                );
                assert!(
                    pixels
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .any(|pixel| pixel[3] > 0
                            && (pixel[0] != pixel[1] || pixel[1] != pixel[2])),
                    "{family}: {sample} has actual color pixels, not a mask/tofu"
                );
            }
        }
    }
}

#[test]
fn missing_emoji_face_does_not_poison_a_later_font_addition() {
    let inner = gpui_wgpu::CosmicTextSystem::new_without_system_fonts("Noto Sans");
    inner
        .add_fonts(vec![Cow::Borrowed(include_bytes!(
            "../../../../okilum-shell/assets/brand/fonts/noto-sans-400.ttf"
        ))])
        .unwrap();
    let system = super::super::text_platform::shaper(Arc::new(inner));
    let body = system.font_id(&font("Noto Sans")).unwrap();
    assert!(
        system.glyph_for_char(body, 'm').is_some(),
        "ordinary text still resolves"
    );
    assert!(system.font_id(&font("Noto Color Emoji")).is_err());
    system
        .add_fonts(vec![Cow::Borrowed(include_bytes!(
            "../../../../okilum-shell/tests/fixtures/fonts/noto-color-emoji-cbdt.ttf"
        ))])
        .unwrap();
    let emoji = system.font_id(&font("Noto Color Emoji")).unwrap();
    assert!(
        system.glyph_for_char(emoji, '🧠').is_some(),
        "font addition resets the negative lookup cache"
    );
}
