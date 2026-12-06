//! Local Sprint acceptance input, scoped to one synthetic Reader window.
//! The driver dispatches into GPUI without posting events to WindowServer.
use crate::*;
use anyhow::{ensure, Context as _, Result};
use objc2::{
    msg_send,
    runtime::{AnyObject, Bool},
};
use objc2_foundation::{NSPoint, NSRect, NSSize};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use serde_json::{json, Value};
use std::{fs, os::unix::fs::PermissionsExt, sync::OnceLock, time::Instant};

static ROOT: OnceLock<PathBuf> = OnceLock::new();

// CGWindowLevel.h. Order the fixture above the wallpaper but below the
// desktop icons and all ordinary app windows.
const DESKTOP_ICON_WINDOW_LEVEL: i32 = 18;
#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGWindowLevelForKey(key: i32) -> i32;
}

pub(crate) fn initialize() -> Result<()> {
    let Some(root) = std::env::var_os("OKILUM_M4_VISUAL_FIXTURE") else {
        return Ok(());
    };
    let root = PathBuf::from(root).canonicalize()?;
    let profile = root.join("state");
    ensure!(
        std::env::args_os().len() == 1
            && root.parent() == Some(std::env::temp_dir().canonicalize()?.as_path())
            && root
                .file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with("okilum-visual-"))
            && fs::metadata(&root)?.permissions().mode() & 0o077 == 0
            && reader_history::isolated_state_directory().as_deref() == Some(profile.as_path())
            && fs::canonicalize(&profile)? == profile
            && fs::canonicalize(root.join("OrchardVault"))? == root.join("OrchardVault"),
        "Visual acceptance requires its own temporary profile and fixture"
    );
    ROOT.set(root)
        .map_err(|_| anyhow::anyhow!("Duplicate visual fixture"))?;
    Ok(())
}

pub(crate) fn fixture() -> Option<(PathBuf, String)> {
    ROOT.get()
        .map(|root| (root.join("OrchardVault"), "VisualFixture.md".into()))
}

pub(crate) fn active() -> bool {
    ROOT.get().is_some()
}

pub(crate) fn accessory() -> Result<()> {
    // SAFETY: GPUI has created NSApp and this runs on its UI thread.
    // Accessory policy keeps this isolated process out of the Dock.
    unsafe {
        let app: *mut AnyObject = msg_send![objc2::class!(NSApplication), sharedApplication];
        let app = app
            .as_ref()
            .context("No NSApplication for visual fixture")?;
        let active: Bool = msg_send![app, isActive];
        ensure!(
            !active.as_bool(),
            "LaunchServices activated the visual fixture"
        );
        let changed: Bool = msg_send![app, setActivationPolicy: 1isize];
        ensure!(
            changed.as_bool(),
            "Could not select accessory activation policy"
        );
    }
    Ok(())
}

/// The normal Reader titlebar, layout and rendering are kept. This test window
/// never takes key status, receives physical clicks or covers another window.
pub(crate) fn prepare(options: &mut WindowOptions) {
    options.show = false;
    options.focus = false;
}

fn show_at_desktop_level(window: &mut Window) -> Result<isize> {
    let raw = HasWindowHandle::window_handle(window)?.as_raw();
    let RawWindowHandle::AppKit(appkit) = raw else {
        anyhow::bail!("No AppKit Reader window");
    };
    // SAFETY: GPUI owns the NSView and NSWindow through this synchronous
    // main-thread call. No native pointer is retained.
    unsafe {
        let native: *mut AnyObject =
            msg_send![&*appkit.ns_view.as_ptr().cast::<AnyObject>(), window];
        let native = native.as_ref().context("Missing NSWindow")?;
        let bounds: NSRect = msg_send![native, frame];
        let frame = NSRect::new(
            NSPoint::new(bounds.origin.x, bounds.origin.y),
            NSSize::new(1200., 720.),
        );
        let _: () = msg_send![native, setFrame: frame, display: Bool::NO];
        let _: () = msg_send![native, setIgnoresMouseEvents: Bool::YES];
        let level = CGWindowLevelForKey(DESKTOP_ICON_WINDOW_LEVEL) as isize - 1;
        let _: () = msg_send![native, setLevel: level];
        // AppKit explicitly preserves the key and main window with this API.
        let _: () = msg_send![native, orderFrontRegardless];
        let key: Bool = msg_send![native, isKeyWindow];
        ensure!(!key.as_bool(), "The visual fixture unexpectedly became key");
        let id: isize = msg_send![native, windowNumber];
        ensure!(id > 0, "WindowServer did not assign a Reader window number");
        Ok(id)
    }
}

fn command(
    request: &Value,
    reader: &Entity<Reader>,
    window: &mut Window,
    cx: &mut App,
) -> Result<Value> {
    const FIELD: &str = "kind";
    match request[FIELD].as_str().context("Missing input command")? {
        "state" => {}
        "edit" => reader.update(cx, |reader, cx| reader.toggle_source(window, cx)),
        "notes" => updater::whats_new::show_current(window, cx),
        "caret" => {
            let marker = request["marker"].as_str().context("Missing caret marker")?;
            let editor = reader
                .read(cx)
                .pane
                .editing
                .as_ref()
                .context("Editor did not open")?
                .input()
                .clone();
            let text = editor.read(cx).value().to_string();
            let offset = text.find(marker).context("Caret marker was not found")? + marker.len();
            editor.update(cx, |editor, cx| {
                editor.set_selected_range(offset..offset, cx)
            });
        }
        "key" => {
            let key = request["key"].as_str().context("Missing key")?;
            ensure!(
                matches!(key, "up" | "down" | "escape" | "x" | "n" | "e" | "d" | "l"),
                "Unsupported test key"
            );
            window.dispatch_keystroke(
                Keystroke::parse(key).map_err(|e| anyhow::anyhow!("{e:?}"))?,
                cx,
            );
        }
        "move" | "click" => {
            let x = request["x"].as_f64().context("Missing x")?;
            let y = request["y"].as_f64().context("Missing y")?;
            ensure!(
                (0.0..1200.0).contains(&x) && (0.0..720.0).contains(&y),
                "Input outside Reader"
            );
            let position = point(px(x as f32), px(y as f32));
            window.dispatch_event(
                PlatformInput::MouseMove(MouseMoveEvent {
                    position,
                    ..Default::default()
                }),
                cx,
            );
            if request[FIELD] == "click" {
                window.dispatch_event(
                    PlatformInput::MouseDown(MouseDownEvent {
                        button: MouseButton::Left,
                        position,
                        click_count: 1,
                        ..Default::default()
                    }),
                    cx,
                );
                window.dispatch_event(
                    PlatformInput::MouseUp(MouseUpEvent {
                        button: MouseButton::Left,
                        position,
                        click_count: 1,
                        ..Default::default()
                    }),
                    cx,
                );
            }
        }
        _ => anyhow::bail!("Unsupported visual fixture command"),
    }
    window.refresh();
    Ok(reader
        .read(cx)
        .pane
        .editing
        .as_ref()
        .map_or(Value::Null, |editing| {
            let input = editing.input().read(cx);
            json!({"text": input.value().to_string(), "line": input.cursor_position().line})
        }))
}

pub(crate) fn attach(handle: AnyWindowHandle, cx: &mut App) -> Result<()> {
    let root = ROOT.get().context("Missing visual fixture")?.clone();
    let driver: libc::pid_t = std::env::var("OKILUM_M4_VISUAL_PARENT_PID")?.parse()?;
    ensure!(driver > 1, "Invalid visual fixture driver PID");
    let id = handle.update(cx, |_, window, _| show_at_desktop_level(window))??;
    fs::write(root.join("window"), id.to_string())?;
    cx.spawn(async move |cx| {
        let deadline = Instant::now() + Duration::from_secs(165);
        let mut index = 0;
        loop {
            cx.background_executor()
                .timer(Duration::from_millis(25))
                .await;
            // SAFETY: a positive, validated PID queried with signal 0 never
            // delivers a signal. Exit promptly when the driver disappears.
            if Instant::now() >= deadline || unsafe { libc::kill(driver, 0) } != 0 {
                cx.update(|cx| cx.quit());
                break;
            }
            let path = root.join(format!("input-{index}.json"));
            let Ok(bytes) = fs::read(path) else { continue };
            let result = (|| -> Result<Value> {
                ensure!(bytes.len() <= 4096, "Visual fixture command is too large");
                let request: Value = serde_json::from_slice(&bytes)?;
                handle.update(cx, |_, window, cx| {
                    let reader = reader_open::readers(cx)
                        .into_iter()
                        .find(|reader| {
                            let reader = reader.read(cx);
                            reader.reader_window == handle
                                && reader.vault_root == root.join("OrchardVault")
                        })
                        .context("Visual fixture Reader is not ready")?;
                    command(&request, &reader, window, cx)
                })?
            })();
            let reply = match result {
                Ok(editor) => json!({"editor": editor}),
                Err(error) => json!({"error": format!("{error:#}")}),
            };
            let tmp = root.join("output.tmp");
            if fs::write(&tmp, reply.to_string())
                .and_then(|_| fs::rename(tmp, root.join(format!("output-{index}.json"))))
                .is_err()
            {
                cx.update(|cx| cx.quit());
                break;
            }
            index += 1;
        }
    })
    .detach();
    Ok(())
}
