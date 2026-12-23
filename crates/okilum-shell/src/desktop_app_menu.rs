//! App actions shared by the Reader More menu on every platform.
#[cfg(all(unix, feature = "brain"))]
use crate::brain::app_quit::Quit;
#[cfg(not(all(unix, feature = "brain")))]
use crate::reader_app_menu::Quit;
use okilum_shell_kit::command_menu::{Command, Row};

#[cfg(all(not(windows), not(target_os = "macos")))]
const UPDATE_NOTICE: &str = "Updates come with system updates";
#[cfg(windows)]
const UPDATE_NOTICE: &str = "Windows updates are not available yet — download the new ZIP";

pub(super) fn append(rows: &mut Vec<Row>) {
    rows.extend([
        Command::new("About Okilum", show_about)
            .words("version")
            .into(),
        Command::new("Copy version info", |window, cx| {
            crate::version_info::copy(cx);
            crate::reader_toast::transient("Version info copied", window, cx);
        })
        .words("build")
        .into(),
    ]);
    #[cfg(windows)]
    rows.push(if crate::updater::available() {
        Command::new(crate::updater::action_label(), |_, cx| {
            crate::updater::activate(cx)
        })
        .words("update")
        .into()
    } else {
        Row::Note(UPDATE_NOTICE.into())
    });
    #[cfg(all(not(windows), not(target_os = "macos")))]
    rows.push(Row::Note(UPDATE_NOTICE.into()));
    rows.push(
        Command::action("Quit Okilum", Quit)
            .words("exit close")
            .into(),
    );
}

use crate::about::show_about;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::*;
    use ::core::prelude::v1::test;

    struct MoreMenuHarness {
        reader: Entity<Reader>,
        tooltip: Entity<gpui_base::TooltipOverlay>,
    }

    impl Render for MoreMenuHarness {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .child(reader_more_menu(
                    PathBuf::new(),
                    String::new(),
                    false,
                    Some(self.reader.read(cx).window_mode_label()),
                    self.reader.downgrade(),
                    cx,
                ))
                .child(self.tooltip.clone())
        }
    }

    #[gpui::test]
    fn more_button_is_visible_and_opens_and_dismisses_its_menu(cx: &mut TestAppContext) {
        cx.update(crate::test_init);
        let (_, visual) = cx.add_window_view(|window, cx| {
            let reader = cx.new(|cx| Reader::new(Opts::default(), window, cx));
            let tooltip = cx.new(|_| gpui_base::TooltipOverlay::new());
            let menu = cx.new(|_| MoreMenuHarness { reader, tooltip });
            Root::new(menu, window, cx)
        });
        visual.run_until_parked();
        let menu_active = |visual: &mut VisualTestContext| {
            visual.update(|window, cx| {
                window.is_action_available(&okilum_shell_kit::command_menu::MenuDismiss, cx)
            })
        };
        assert!(!menu_active(visual), "Closed-state positive control");
        let trigger = visual
            .debug_bounds("reader-more")
            .expect("More button rendered");
        assert_eq!(trigger.size, size(px(28.), px(28.)));
        visual.simulate_click(trigger.center(), Modifiers::default());
        visual.run_until_parked();
        assert!(menu_active(visual), "Click must focus the open menu");
        visual.simulate_keystrokes("escape");
        visual.run_until_parked();
        assert!(!menu_active(visual), "Escape must dismiss the menu");
    }

    /// #3107: groups open with the arrows; typing finds a command in any
    /// group and Enter runs it and closes the menu.
    #[gpui::test]
    fn more_menu_opens_groups_and_runs_a_found_command(cx: &mut TestAppContext) {
        let state = tempfile::tempdir().unwrap();
        cx.update(|cx| {
            crate::test_init(cx);
            reader_ui_state::install(state.path(), cx);
        });
        let (_, visual) = cx.add_window_view(|window, cx| {
            let reader = cx.new(|cx| Reader::new(Opts::default(), window, cx));
            let tooltip = cx.new(|_| gpui_base::TooltipOverlay::new());
            let menu = cx.new(|_| MoreMenuHarness { reader, tooltip });
            Root::new(menu, window, cx)
        });
        visual.run_until_parked();
        let trigger = visual.debug_bounds("reader-more").unwrap();
        visual.simulate_click(trigger.center(), Modifiers::default());
        visual.run_until_parked();
        for group in ["New", "Open", "Go to", "View", "Recover"] {
            let selector: &'static str = format!("reader-more-group-{group}").leak();
            assert!(visual.debug_bounds(selector).is_some(), "{group}");
        }
        assert!(visual.debug_bounds("reader-more-New").is_none());
        visual.simulate_keystrokes("down right");
        visual.run_until_parked();
        assert!(visual.debug_bounds("reader-more-New").is_some());
        visual.simulate_keystrokes("left");
        visual.simulate_input("wrap long");
        visual.run_until_parked();
        assert!(visual.debug_bounds("reader-more-result-0").is_some());
        assert!(visual.debug_bounds("reader-more-result-1").is_none());
        let before = visual.update(|_, cx| reader_ui_state::code_soft_wrap(cx));
        visual.simulate_keystrokes("enter");
        visual.run_until_parked();
        assert_eq!(
            visual.update(|_, cx| reader_ui_state::code_soft_wrap(cx)),
            !before
        );
        assert!(visual.debug_bounds("reader-more-menu").is_none());
    }

    /// #3107: in a low window (UI zoom 200%) the selected command of a group
    /// stays inside the window, and so do the last rows of the menu.
    #[gpui::test]
    fn more_menu_keeps_the_selection_visible_in_a_low_window(cx: &mut TestAppContext) {
        cx.update(crate::test_init);
        let (_, visual) = cx.add_window_view(|window, cx| {
            let reader = cx.new(|cx| Reader::new(Opts::default(), window, cx));
            let tooltip = cx.new(|_| gpui_base::TooltipOverlay::new());
            let menu = cx.new(|_| MoreMenuHarness { reader, tooltip });
            Root::new(menu, window, cx)
        });
        visual.simulate_resize(size(px(900.), px(240.)));
        visual.run_until_parked();
        let trigger = visual.debug_bounds("reader-more").unwrap();
        visual.simulate_click(trigger.center(), Modifiers::default());
        visual.run_until_parked();
        let settle = |visual: &mut VisualTestContext| {
            for _ in 0..3 {
                visual.update(|window, cx| {
                    window.refresh();
                    window.draw(cx).clear(cx);
                });
                visual.run_until_parked();
            }
        };
        let bottom = |visual: &mut VisualTestContext, selector: &'static str| {
            visual.debug_bounds(selector).unwrap().bottom()
        };
        // View › Dark, the last command of the longest group.
        visual.simulate_keystrokes("down down down down");
        settle(visual);
        visual.simulate_keystrokes("right");
        settle(visual);
        assert!(
            bottom(visual, "reader-more-View-8") > px(240.),
            "positive control: the group does not fit"
        );
        visual.simulate_keystrokes("up");
        settle(visual);
        assert!(bottom(visual, "reader-more-View-8") <= px(240.));
        // Quit Okilum, the last row of the menu itself.
        visual.simulate_keystrokes("left");
        visual.simulate_keystrokes("up up up up");
        settle(visual);
        let quit = more_menu_last_row(visual);
        assert!(quit.bottom() <= px(240.), "{quit:?}");
    }

    /// The menu wraps from its first row to its last.
    fn more_menu_last_row(visual: &mut VisualTestContext) -> Bounds<Pixels> {
        (0..30)
            .rev()
            .find_map(|index| {
                let selector: &'static str = format!("reader-more-item-{index}").leak();
                visual.debug_bounds(selector)
            })
            .unwrap()
    }

    struct TooltipSentinel;

    impl Render for TooltipSentinel {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().debug_selector(|| "menu-tooltip".into()).size(px(20.))
        }
    }

    #[gpui::test]
    fn open_more_menu_suppresses_visible_and_delayed_tooltips(cx: &mut TestAppContext) {
        cx.update(crate::test_init);
        let tooltip = cx.new(|_| gpui_base::TooltipOverlay::new());
        let (_, visual) = cx.add_window_view(|window, cx| {
            let reader = cx.new(|cx| Reader::new(Opts::default(), window, cx));
            let menu = cx.new(|_| MoreMenuHarness {
                reader,
                tooltip: tooltip.clone(),
            });
            Root::new(menu, window, cx)
        });
        visual.run_until_parked();
        let trigger = visual.debug_bounds("reader-more").unwrap();
        let request = |visual: &mut VisualTestContext| {
            visual.update(|window, cx| {
                tooltip.update(cx, |overlay, cx| {
                    overlay.request_show(
                        gpui_base::TooltipRequest::new(trigger, |_, cx| {
                            cx.new(|_| TooltipSentinel).into()
                        }),
                        window,
                        cx,
                    );
                })
            });
        };
        let settle = |visual: &mut VisualTestContext| {
            visual.run_until_parked();
            visual.executor().advance_clock(Duration::from_millis(600));
            visual.run_until_parked();
        };
        request(visual);
        settle(visual);
        assert!(
            visual.debug_bounds("menu-tooltip").is_some(),
            "Visible-tooltip positive control"
        );
        visual.simulate_click(trigger.center(), Modifiers::default());
        settle(visual);
        assert!(visual.update(|window, cx| window
            .is_action_available(&okilum_shell_kit::command_menu::MenuDismiss, cx)));
        assert!(
            visual.debug_bounds("menu-tooltip").is_none(),
            "Open menu removes existing tooltip"
        );
        request(visual);
        settle(visual);
        assert!(
            visual.debug_bounds("menu-tooltip").is_none(),
            "Open menu rejects new tooltip requests"
        );
        visual.simulate_keystrokes("escape");
        settle(visual);
        request(visual);
        visual.run_until_parked();
        visual.simulate_click(trigger.center(), Modifiers::default());
        settle(visual);
        assert!(
            visual.debug_bounds("menu-tooltip").is_none(),
            "Opening cancels pending hover delay"
        );
        visual.simulate_keystrokes("escape");
        settle(visual);
        request(visual);
        settle(visual);
        assert!(
            visual.debug_bounds("menu-tooltip").is_some(),
            "Tooltips recover after dismissal"
        );
    }

    #[gpui::test]
    fn about_opens_settings_and_closes_without_covering_reader(cx: &mut TestAppContext) {
        cx.update(|cx| {
            crate::test_init(cx);
            reader_settings::install(cx);
        });
        let (_, visual) = cx.add_window_view(|window, cx| {
            let reader = cx.new(|cx| Reader::new(Opts::default(), window, cx));
            Root::new(reader, window, cx)
        });
        visual.run_until_parked();
        visual.update(show_about);
        visual.run_until_parked();
        assert!(visual.debug_bounds("desktop-about").is_none());
        let settings_window = visual.update(|reader_window, cx| {
            assert_eq!(cx.windows().len(), 2);
            cx.windows()
                .into_iter()
                .find(|window| window.window_id() != reader_window.window_handle().window_id())
                .expect("About opens a separate Settings window")
        });
        let settings = gpui::VisualTestContext::from_window(settings_window, visual);
        let settings = settings.into_mut();
        settings.run_until_parked();
        assert!(settings.debug_bounds("desktop-about").is_some());
        settings.simulate_keystrokes("secondary-w");
        settings.run_until_parked();
        visual.update(|_, cx| assert_eq!(cx.windows().len(), 1));
        assert!(visual.debug_bounds("desktop-about").is_none());
    }
}
