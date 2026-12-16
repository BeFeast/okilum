//! Transient toast naming each executed keyboard shortcut (#3750).
//!
//! Opt-in via Settings → Keyboard Shortcuts («Show a toast for keyboard shortcuts»).
//! Observes resolved GPUI keystrokes so only bound actions triggered from the
//! keyboard toast, never menu clicks, programmatic dispatches, or plain typing.

use std::collections::HashMap;
use std::time::Duration;

use gpui::{
    div, Action, Anchor, AnyElement, App, AppContext as _, FontWeight, Global,
    InteractiveElement as _, IntoElement as _, KeyContext, Keystroke, KeystrokeEvent,
    ParentElement as _, Styled as _, Subscription, Window, WindowId,
};
use gpui_component::notification::{Notification, NotificationDelivery};
use gpui_component::switch::Switch;
use gpui_component::{h_flex, v_flex, ActiveTheme as _, Root, WindowExt as _};
use okilum_shell_kit::{brand, reader_ui_state};

use crate::platform::labels::Os;

/// Auto-hide lifetime for a shortcut toast.
pub const TOAST_DURATION: Duration = Duration::from_millis(1500);

/// Preference label in Settings → Keyboard Shortcuts.
pub const SETTING_LABEL: &str = "Show a toast for keyboard shortcuts";

/// Preference help text in Settings → Keyboard Shortcuts.
pub const SETTING_HELP: &str =
    "Briefly display the pressed shortcut and action name when a key chord runs.";

/// Marker type for `Notification::id::<ShortcutToast>()`, so repeated presses
/// replace the current toast in place instead of stacking.
struct ShortcutToast;

/// Last shortcut toast shown in a window (used for inspection and tests).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShownShortcut {
    pub chord: String,
    pub label: String,
}

struct ShortcutToastState {
    action_label: fn(&str) -> String,
    generations: HashMap<WindowId, u64>,
    last_shown: HashMap<WindowId, ShownShortcut>,
    _observer: Subscription,
}

impl Global for ShortcutToastState {}

/// Install the app-wide keystroke observer for shortcut toasts.
///
/// `action_label` resolves an action's registered name to the human-readable
/// display name shown in the Keyboard shortcuts list (`reader_shortcuts::action_label`).
pub fn install(action_label: fn(&str) -> String, cx: &mut App) {
    let observer = cx.observe_keystrokes(handle_keystroke);
    cx.set_global(ShortcutToastState {
        action_label,
        generations: HashMap::new(),
        last_shown: HashMap::new(),
        _observer: observer,
    });
}

/// Platform-formatted key chord for `keystroke` (e.g. `⇧⌘L` on macOS,
/// `Ctrl+Shift+L` on Linux and Windows).
pub fn format_chord(keystroke: &Keystroke, os: Os) -> String {
    let gpui_os = match os {
        Os::Mac => gpui::OperatingSystem::Mac,
        Os::Linux => gpui::OperatingSystem::Linux,
        Os::Windows => gpui::OperatingSystem::Windows,
    };
    os.shortcut(&keystroke.unparse(gpui_os))
}

/// Display name for `action`, reusing the keyboard shortcut catalog lookup.
pub fn display_label(action: &dyn Action, lookup: fn(&str) -> String) -> String {
    if action.as_any().is::<gpui_component::input::Enter>() {
        return "Confirm input with Ctrl/Cmd".into();
    }
    lookup(action.name())
}

fn has_chord_modifier(keystroke: &Keystroke) -> bool {
    keystroke.modifiers.control || keystroke.modifiers.alt || keystroke.modifiers.platform
}

fn is_function_key(key: &str) -> bool {
    key.strip_prefix('f')
        .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
}

fn is_plain_editing_action(action: &dyn Action) -> bool {
    if let Some(enter) = action
        .as_any()
        .downcast_ref::<gpui_component::input::Enter>()
    {
        return !enter.secondary;
    }
    let name = action.name();
    if name == "input::SelectAll" {
        return false;
    }
    name.starts_with("input::Move")
        || name.starts_with("input::Select")
        || name.starts_with("input::Delete")
        || matches!(
            name,
            "input::Backspace"
                | "input::Indent"
                | "input::Outdent"
                | "input::IndentInline"
                | "input::OutdentInline"
                | "input::Escape"
        )
}

/// Whether a resolved keystroke should show a shortcut toast.
///
/// Typing text, unmodified navigation/confirmation keys (both inside and
/// outside text inputs), and editor caret/word-selection/deletion editing
/// actions do not count as shortcuts.
pub fn should_toast_keystroke(
    keystroke: &Keystroke,
    action: Option<&dyn Action>,
    _context_stack: &[KeyContext],
) -> bool {
    let Some(action) = action else {
        return false;
    };
    if gpui::is_no_action(action) || gpui::is_unbind(action) {
        return false;
    }
    if is_plain_editing_action(action) {
        return false;
    }
    has_chord_modifier(keystroke) || is_function_key(&keystroke.key)
}

fn handle_keystroke(event: &KeystrokeEvent, window: &mut Window, cx: &mut App) {
    if !reader_ui_state::shortcut_toast(cx) {
        return;
    }
    if !should_toast_keystroke(
        &event.keystroke,
        event.action.as_deref(),
        &event.context_stack,
    ) {
        return;
    }
    let Some(action) = event.action.as_deref() else {
        return;
    };
    if window.root::<Root>().flatten().is_none() {
        return;
    }
    let Some(lookup) = cx
        .try_global::<ShortcutToastState>()
        .map(|state| state.action_label)
    else {
        return;
    };

    let chord = format_chord(&event.keystroke, Os::CURRENT);
    let label = display_label(action, lookup);
    show_toast(chord, label, window, cx);
}

fn show_toast(chord: String, label: String, window: &mut Window, cx: &mut App) {
    let handle = window.window_handle();
    let window_id = handle.window_id();
    let generation = {
        let state = cx.global_mut::<ShortcutToastState>();
        let next = state
            .generations
            .get(&window_id)
            .copied()
            .unwrap_or(0)
            .wrapping_add(1);
        state.generations.insert(window_id, next);
        state.last_shown.insert(
            window_id,
            ShownShortcut {
                chord: chord.clone(),
                label: label.clone(),
            },
        );
        next
    };

    // Single content element (no separate title/message) and InApp-only delivery
    // avoid duplicate text nodes or OS notification-center announcements.
    window.push_notification(
        Notification::new()
            .id::<ShortcutToast>()
            .delivery(NotificationDelivery::InApp)
            .placement(Anchor::BottomRight)
            .py_2()
            .autohide(false)
            .content(move |_, _, cx| {
                h_flex()
                    .debug_selector(|| "shortcut-toast".into())
                    .items_center()
                    .gap_2()
                    .text_sm()
                    .child(
                        div()
                            .px_1p5()
                            .py_0p5()
                            .rounded_sm()
                            .border_1()
                            .border_color(cx.theme().border)
                            .bg(cx.theme().secondary)
                            .font_weight(FontWeight::MEDIUM)
                            .child(chord.clone()),
                    )
                    .child(div().child(label.clone()))
                    .into_any_element()
            }),
        cx,
    );

    cx.spawn(async move |cx| {
        cx.background_executor().timer(TOAST_DURATION).await;
        let _ = cx.update_window(handle, |_, window, cx| {
            let current = cx
                .try_global::<ShortcutToastState>()
                .and_then(|state| state.generations.get(&window_id).copied());
            if current == Some(generation) && window.root::<Root>().flatten().is_some() {
                window.remove_notification::<ShortcutToast>(cx);
            }
        });
    })
    .detach();
}

/// Last shortcut toast recorded for `window_id`, if any.
pub fn last_shown(window_id: WindowId, cx: &App) -> Option<ShownShortcut> {
    cx.try_global::<ShortcutToastState>()
        .and_then(|state| state.last_shown.get(&window_id).cloned())
}

/// Toggle row rendered in Settings → Keyboard Shortcuts.
pub fn settings_row(cx: &App) -> AnyElement {
    h_flex()
        .w_full()
        .justify_between()
        .gap_4()
        .py_2()
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_1()
                .child(SETTING_LABEL)
                .child(
                    div()
                        .debug_selector(|| format!("setting-help-{SETTING_LABEL}"))
                        .text_sm()
                        .text_color(brand::palette(cx).text_muted)
                        .child(SETTING_HELP),
                ),
        )
        .child(
            div()
                .flex_none()
                .debug_selector(|| "settings-shortcut-toast-control".into())
                .child(
                    Switch::new("settings-shortcut-toast")
                        .accessibility_label(SETTING_LABEL)
                        .checked(reader_ui_state::shortcut_toast(cx))
                        .on_click(|value, _, cx| reader_ui_state::set_shortcut_toast(*value, cx)),
                ),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{
        actions, Context, Entity, FocusHandle, Focusable, IntoElement, Render, TestAppContext,
        VisualTestContext,
    };
    use gpui_component::input::{Input, InputState};
    use std::cell::Cell;
    use std::rc::Rc;

    actions!(shortcut_toast_test, [FirstAction, SecondAction, NavAction]);

    fn test_action_label(action: &str) -> String {
        match action {
            "shortcut_toast_test::FirstAction" => "First test action".into(),
            "shortcut_toast_test::SecondAction" => "Second test action".into(),
            "shortcut_toast_test::NavAction" => "Navigate row".into(),
            other => other.rsplit("::").next().unwrap_or(other).into(),
        }
    }

    struct TestView {
        focus: FocusHandle,
        input: Entity<InputState>,
        first_runs: Rc<Cell<usize>>,
        second_runs: Rc<Cell<usize>>,
        nav_runs: Rc<Cell<usize>>,
    }

    impl Focusable for TestView {
        fn focus_handle(&self, _: &App) -> FocusHandle {
            self.focus.clone()
        }
    }

    impl Render for TestView {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            let first_runs = self.first_runs.clone();
            let second_runs = self.second_runs.clone();
            let nav_runs = self.nav_runs.clone();
            div()
                .key_context("ShortcutToastTest")
                .track_focus(&self.focus)
                .on_action(move |_: &FirstAction, _, _| {
                    first_runs.set(first_runs.get() + 1);
                })
                .on_action(move |_: &SecondAction, _, _| {
                    second_runs.set(second_runs.get() + 1);
                })
                .on_action(move |_: &NavAction, _, _| {
                    nav_runs.set(nav_runs.get() + 1);
                })
                .child(Input::new(&self.input))
        }
    }

    struct TestHarness {
        _state_dir: tempfile::TempDir,
        visual: VisualTestContext,
        window: gpui::WindowHandle<Root>,
        view: Entity<TestView>,
        first_runs: Rc<Cell<usize>>,
        second_runs: Rc<Cell<usize>>,
        nav_runs: Rc<Cell<usize>>,
    }

    fn setup_window(cx: &mut TestAppContext) -> TestHarness {
        let dir = tempfile::tempdir().unwrap();
        let state_dir = dir.path().to_path_buf();
        cx.update(|cx| {
            gpui_component::init(cx);
            reader_ui_state::install(&state_dir, cx);
            install(test_action_label, cx);
            cx.bind_keys([
                gpui::key_binding("ctrl-shift-l", FirstAction, None),
                gpui::key_binding("ctrl-shift-k", SecondAction, None),
                gpui::key_binding("f2", SecondAction, None),
                gpui::key_binding("down", NavAction, Some("ShortcutToastTest")),
                gpui::key_binding("j", NavAction, Some("ShortcutToastTest")),
                gpui::key_binding("enter", NavAction, Some("ShortcutToastTest")),
            ]);
        });
        let first_runs = Rc::new(Cell::new(0));
        let second_runs = Rc::new(Cell::new(0));
        let nav_runs = Rc::new(Cell::new(0));
        let f_runs = first_runs.clone();
        let s_runs = second_runs.clone();
        let n_runs = nav_runs.clone();
        let mut view_entity = None;
        let window = cx.add_window(|window, cx| {
            let view = cx.new(|cx| TestView {
                focus: cx.focus_handle(),
                input: cx.new(|cx| InputState::new(window, cx)),
                first_runs: f_runs,
                second_runs: s_runs,
                nav_runs: n_runs,
            });
            view_entity = Some(view.clone());
            Root::new(view, window, cx)
        });
        let view = view_entity.unwrap();
        let mut visual = VisualTestContext::from_window(window.into(), cx);
        visual.update(|window, cx| {
            let focus = view.read(cx).focus.clone();
            window.focus(&focus, cx);
        });
        visual.run_until_parked();
        TestHarness {
            _state_dir: dir,
            visual,
            window,
            view,
            first_runs,
            second_runs,
            nav_runs,
        }
    }

    #[gpui::test]
    fn preference_is_off_by_default(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        cx.update(|cx| {
            reader_ui_state::install(dir.path(), cx);
            assert!(!reader_ui_state::shortcut_toast(cx));
        });
    }

    #[gpui::test]
    fn chord_shows_toast_only_when_preference_is_on(cx: &mut TestAppContext) {
        let mut h = setup_window(cx);
        let window_id = h.window.window_id();

        // Off by default: action runs, no toast appears.
        h.visual.simulate_keystrokes("ctrl-shift-l");
        assert_eq!(h.first_runs.get(), 1);
        h.visual.update(|window, cx| {
            assert!(window.notifications(cx).is_empty());
            assert!(last_shown(window_id, cx).is_none());
        });

        // Turn preference on: chord shows toast with formatted chord and action name.
        h.visual
            .update(|_, cx| reader_ui_state::set_shortcut_toast(true, cx));
        h.visual.simulate_keystrokes("ctrl-shift-l");
        assert_eq!(h.first_runs.get(), 2);
        h.visual.update(|window, cx| {
            assert_eq!(window.notifications(cx).len(), 1);
            let shown = last_shown(window_id, cx).expect("shortcut toast recorded");
            assert_eq!(shown.chord, Os::CURRENT.shortcut("ctrl-shift-l"));
            assert_eq!(shown.label, "First test action");
            // Toast must not steal focus.
            assert!(h.view.read(cx).focus.is_focused(window));
        });
    }

    #[gpui::test]
    fn repeat_press_replaces_toast_and_auto_hides(cx: &mut TestAppContext) {
        let mut h = setup_window(cx);
        let window_id = h.window.window_id();
        h.visual
            .update(|_, cx| reader_ui_state::set_shortcut_toast(true, cx));

        h.visual.simulate_keystrokes("ctrl-shift-l");
        assert_eq!(h.first_runs.get(), 1);
        h.visual.update(|window, cx| {
            assert_eq!(window.notifications(cx).len(), 1);
            assert_eq!(
                last_shown(window_id, cx).unwrap().label,
                "First test action"
            );
        });

        // Advance partway, then press another shortcut: replaces instead of stacking
        // and resets the 1.5 s auto-hide timer.
        h.visual
            .background_executor
            .advance_clock(Duration::from_millis(900));
        h.visual.simulate_keystrokes("ctrl-shift-k");
        assert_eq!(h.second_runs.get(), 1);
        h.visual.update(|window, cx| {
            assert_eq!(window.notifications(cx).len(), 1);
            assert_eq!(
                last_shown(window_id, cx).unwrap().label,
                "Second test action"
            );
        });

        // Old timer (at 1500ms from first press) must NOT dismiss the replacement.
        h.visual
            .background_executor
            .advance_clock(Duration::from_millis(800));
        h.visual.run_until_parked();
        h.visual.update(|window, cx| {
            assert_eq!(window.notifications(cx).len(), 1);
        });

        // After 1.5s from the second press (plus exit transition), toast disappears.
        h.visual
            .background_executor
            .advance_clock(Duration::from_millis(1200));
        h.visual.run_until_parked();
        h.visual.update(|window, cx| {
            assert!(window.notifications(cx).is_empty());
        });
    }

    #[gpui::test]
    fn plain_typing_and_editing_keys_never_toast(cx: &mut TestAppContext) {
        let mut h = setup_window(cx);
        let window_id = h.window.window_id();
        h.visual.update(|window, cx| {
            reader_ui_state::set_shortcut_toast(true, cx);
            let input_focus = h.view.read(cx).input.read(cx).focus_handle(cx);
            window.focus(&input_focus, cx);
        });
        h.visual.run_until_parked();

        // Plain typing, arrows, and editing keys inside Input must never toast.
        h.visual.simulate_keystrokes("h e l l o space w o r l d");
        h.visual
            .simulate_keystrokes("left right up down backspace enter");

        // Modified word-navigation, word-selection, and word-deletion editing
        // chords inside Input must also never toast (exercises `is_plain_editing_action`).
        #[cfg(target_os = "macos")]
        let editing_chords = "alt-left alt-shift-right alt-backspace";
        #[cfg(not(target_os = "macos"))]
        let editing_chords = "ctrl-left ctrl-shift-right ctrl-backspace";
        h.visual.simulate_keystrokes(editing_chords);

        h.visual.update(|window, cx| {
            assert!(
                window.notifications(cx).is_empty(),
                "plain typing or editing keys must not show a shortcut toast"
            );
            assert!(last_shown(window_id, cx).is_none());
        });

        // Positive control: a bound shortcut chord while focused in Input DOES toast.
        h.visual.simulate_keystrokes("ctrl-shift-l");
        assert_eq!(h.first_runs.get(), 1);
        h.visual.update(|window, cx| {
            assert_eq!(window.notifications(cx).len(), 1);
            assert_eq!(
                last_shown(window_id, cx).unwrap().label,
                "First test action"
            );
        });
    }

    #[gpui::test]
    fn unmodified_navigation_keys_outside_input_never_toast(cx: &mut TestAppContext) {
        let mut h = setup_window(cx);
        let window_id = h.window.window_id();
        h.visual
            .update(|_, cx| reader_ui_state::set_shortcut_toast(true, cx));

        // Unmodified navigation/confirmation keys outside Input run their actions
        // without spamming shortcut toasts.
        h.visual.simulate_keystrokes("down j enter");
        assert_eq!(h.nav_runs.get(), 3);
        h.visual.update(|window, cx| {
            assert!(window.notifications(cx).is_empty());
            assert!(last_shown(window_id, cx).is_none());
        });

        // Positive control: function keys still toast.
        h.visual.simulate_keystrokes("f2");
        assert_eq!(h.second_runs.get(), 1);
        h.visual.update(|window, cx| {
            assert_eq!(window.notifications(cx).len(), 1);
            assert_eq!(
                last_shown(window_id, cx).unwrap().label,
                "Second test action"
            );
        });
    }

    #[test]
    fn platform_chord_formatting_matches_os_conventions() {
        let mac_chord = Keystroke::parse("cmd-shift-l").unwrap();
        assert_eq!(format_chord(&mac_chord, Os::Mac), "⇧⌘L");

        let linux_chord = Keystroke::parse("ctrl-shift-l").unwrap();
        assert_eq!(format_chord(&linux_chord, Os::Linux), "Ctrl+Shift+L");
        assert_eq!(format_chord(&linux_chord, Os::Windows), "Ctrl+Shift+L");
    }
}
