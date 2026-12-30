//! Brand themes as the Reader draws them: `reader_text_style` lives in the
//! text crate and the Reader's test globals in the app crate, so these brand
//! tests moved here from `okilum_shell_kit::brand::tests` (#3233) and run
//! against the `reader-test-support` library (#4001).
// `gpui::test` expands to `#[test]`; without this the glob import makes it recurse.
use ::core::prelude::v1::test;
use gpui::*;
use gpui_component::text::TextView;
use gpui_component::{ActiveTheme as _, Theme, ThemeMode};
use okilum_shell::document_link_landing_fixture::test_init;
use okilum_shell_kit::brand::{
    apply_theme, palette, reader_palette_for_theme, syntax_theme, theme_palette, ThemeChoice,
    ThemeId,
};
use okilum_shell_text::markdown_style::reader_text_style;

#[gpui::test]
fn issue3156_theme_switch_swaps_the_live_syntax_palette(cx: &mut gpui::TestAppContext) {
    cx.update(test_init);
    cx.update(|cx| {
        for mode in [ThemeMode::Dark, ThemeMode::Light] {
            Theme::change(mode, None, cx);
            let dark = mode == ThemeMode::Dark;
            // The picker sets the choice and re-applies, without
            // `Theme::change`, so the palette must also reset on the way back.
            for theme in [
                ThemeId::Obsidianite,
                ThemeId::Graphite,
                ThemeId::Obsidianite,
            ] {
                cx.set_global(ThemeChoice(theme));
                apply_theme(cx);
                let live = Theme::global(cx).highlight_theme.clone();
                assert!(
                    std::sync::Arc::ptr_eq(&live, &syntax_theme(theme, dark)),
                    "{} {mode:?}",
                    theme.key()
                );
                assert!(std::sync::Arc::ptr_eq(
                    &reader_text_style(Theme::global(cx)).highlight_theme,
                    &live
                ));
            }
        }
    });
}

#[gpui::test]
fn selected_theme_drives_palette_and_native_tokens(cx: &mut gpui::TestAppContext) {
    cx.update(test_init);
    cx.update(|cx| {
        for theme in [
            ThemeId::Nord,
            ThemeId::HighContrast,
            ThemeId::Okilum,
            ThemeId::Obsidianite,
        ] {
            for mode in [ThemeMode::Light, ThemeMode::Dark] {
                cx.set_global(ThemeChoice(theme));
                Theme::change(mode, None, cx);
                apply_theme(cx);
                let expected = theme_palette(theme, mode == ThemeMode::Dark);
                let p = palette(cx);
                assert_eq!(p.surface, expected.surface);
                let t = Theme::global(cx);
                assert_eq!(t.background, expected.canvas);
                assert_eq!(t.tokens.button_primary.color, expected.accent);
                assert_eq!(t.danger_foreground, expected.on_status);
                // #3147: Reader headings follow the theme's heading colour.
                let heading = reader_palette_for_theme(t).heading;
                assert_ne!(heading, expected.text);
                // #3153: per level, with `heading` as the fallback.
                let levels = reader_palette_for_theme(t).headings;
                assert_eq!(reader_text_style(t).heading_colors, levels.map(Some));
                // #3154: the Reader draws the theme's decoration slots, and
                // `<mark>` takes the theme's highlight (C3).
                let reader = reader_palette_for_theme(t);
                assert_eq!(
                    reader_text_style(t).decorations,
                    gpui_base::text::TextDecorations {
                        highlight: Some(reader.highlight),
                        ..reader.decorations
                    }
                );
            }
        }
    });
}

#[gpui::test]
fn issue3483_obsidianite_blockquote_lead_mark_never_appears_in_copy(cx: &mut gpui::TestAppContext) {
    struct QuoteHarness {
        text: Entity<gpui_component::text::TextViewState>,
        format: gpui_component::text::SelectionFormat,
    }
    impl Render for QuoteHarness {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(
                TextView::new(&self.text)
                    .w_full()
                    .style(reader_text_style(cx.theme()))
                    .selectable(true)
                    .selection_format(self.format),
            )
        }
    }

    cx.update(test_init);
    cx.update(|cx| {
        cx.set_global(ThemeChoice(ThemeId::Obsidianite));
        Theme::change(ThemeMode::Dark, None, cx);
        apply_theme(cx);
        reader_palette_for_theme(Theme::global(cx))
            .decorations
            .blockquote
            .and_then(|q| q.lead_mark)
            .expect("Obsidianite fills blockquote.leadMark");
    });

    for format in [
        gpui_component::text::SelectionFormat::Plain,
        gpui_component::text::SelectionFormat::Source,
    ] {
        let (view, visual) = cx.add_window_view(|_, cx| QuoteHarness {
            text: cx.new(|cx| {
                gpui_component::text::TextViewState::markdown(
                    "> First paragraph\n>\n> Second paragraph\n",
                    cx,
                )
            }),
            format,
        });
        visual.run_until_parked();
        view.update(visual, |v, cx| {
            v.text.update(cx, |s, cx| s.select_all(cx));
        });
        visual.run_until_parked();
        let copied = view.read_with(visual, |v, cx| v.text.read(cx).selected_text());
        assert!(copied.contains("First paragraph"), "{format:?}: {copied:?}");
        assert!(
            copied.contains("Second paragraph"),
            "{format:?}: {copied:?}"
        );
        assert!(
            !copied.contains("!!"),
            "copied quote must never contain lead mark ({format:?}): {copied:?}"
        );
    }
}
