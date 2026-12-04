//! AppKit frame/state adapter for GPUI 0.3.3. Never used by Linux or Windows.
use super::Frame;
use gpui::{point, px, size, Bounds, Pixels, WindowBounds};

/// AppKit frames are logical points, not backing pixels. Preserve fractional
/// normal frames exactly; only shrink/move when the current work area requires it.
pub(super) fn normal_bounds(frame: &Frame, visible: Bounds<Pixels>) -> Bounds<Pixels> {
    let saved = Bounds::new(
        point(px(frame.x), px(frame.y)),
        size(px(frame.width), px(frame.height)),
    );
    // Fill/drag-to-fill need not set isZoomed. Normalize the saved outer frame
    // before clamping, including older JSON with maximized:false.
    if fills_visible(saved, visible) {
        return visible;
    }
    let width = px(frame.width).min(visible.size.width);
    let height = px(frame.height).min(visible.size.height);
    Bounds::new(
        point(
            px(frame.x).clamp(visible.left(), visible.right() - width),
            px(frame.y).clamp(visible.top(), visible.bottom() - height),
        ),
        size(width, height),
    )
}

fn plan(frame: &Frame, visible: Bounds<Pixels>) -> WindowBounds {
    let normal = normal_bounds(frame, visible);
    if frame.fullscreen {
        WindowBounds::Fullscreen(normal)
    } else if frame.maximized {
        WindowBounds::Maximized(normal)
    } else {
        WindowBounds::Windowed(normal)
    }
}

/// GPUI's Mac backend reports the current zoomed frame as Windowed. Retain the
/// last normal frame separately from the native mode so unzoom still works.
pub(super) fn capture(mut current: Frame, previous: Option<&Frame>) -> Frame {
    if current.fullscreen || current.maximized {
        if let Some(previous) = previous.filter(|frame| frame.valid()) {
            current.x = previous.x;
            current.y = previous.y;
            current.width = previous.width;
            current.height = previous.height;
            if current.fullscreen {
                current.maximized = previous.maximized;
            }
        }
    }
    current
}

// The same screen-local, top-left point space as GPUI MacDisplay::visible_bounds.
// AppKit uses global, bottom-left coordinates. Never involve backingScaleFactor.
fn from_appkit(frame: Bounds<Pixels>, screen: Bounds<Pixels>) -> Bounds<Pixels> {
    Bounds::new(
        point(
            frame.left() - screen.left(),
            screen.bottom() - frame.bottom(),
        ),
        frame.size,
    )
}

fn to_appkit(frame: Bounds<Pixels>, screen: Bounds<Pixels>) -> Bounds<Pixels> {
    Bounds::new(
        point(
            screen.left() + frame.left(),
            screen.bottom() - frame.bottom(),
        ),
        frame.size,
    )
}

/// The content size GPUI creates the window with: the size it will have once
/// `restore` has applied the saved mode (full screen is entered later).
pub(super) fn initial_bounds(frame: &Frame, visible: Bounds<Pixels>) -> Bounds<Pixels> {
    if frame.fullscreen {
        normal_bounds(frame, visible)
    } else {
        zoom_bounds(frame, visible)
    }
}

fn zoom_bounds(frame: &Frame, visible: Bounds<Pixels>) -> Bounds<Pixels> {
    if frame.maximized {
        visible
    } else {
        normal_bounds(frame, visible)
    }
}

fn maximized(
    zoomed: bool,
    fullscreen: bool,
    frame: Bounds<Pixels>,
    visible: Bounds<Pixels>,
) -> bool {
    !fullscreen && (zoomed || fills_visible(frame, visible))
}

pub(super) fn restore_ready(target: &Frame, current: &Frame) -> bool {
    target.fullscreen == current.fullscreen
        && (target.fullscreen || target.maximized == current.maximized)
}

fn fills_visible(frame: Bounds<Pixels>, visible: Bounds<Pixels>) -> bool {
    // Fill/tiling and fractional display coordinates may differ by a few logical
    // points. Compare all four edges: half/quarter tiles and the old 20 pt
    // right/bottom gap must remain ordinary geometry, never guessed as Fill.
    [
        frame.left() - visible.left(),
        frame.top() - visible.top(),
        frame.right() - visible.right(),
        frame.bottom() - visible.bottom(),
    ]
    .iter()
    .all(|delta| f32::from(*delta).abs() <= 3.)
}

#[cfg(target_os = "macos")]
pub(super) use native::{
    enter_fullscreen_if_needed, hide_app_if_inactive, is_visible, order_behind, order_front,
    order_front_regardless, prime, restore, snapshot, window_number,
};

#[cfg(target_os = "macos")]
mod native {
    use super::*;
    use gpui::{App, DisplayId, Window};
    use objc2::{
        msg_send,
        runtime::{AnyObject, Bool},
    };
    use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    fn with_window<T>(window: &Window, f: impl FnOnce(&AnyObject) -> T) -> Option<T> {
        let RawWindowHandle::AppKit(handle) = HasWindowHandle::window_handle(window).ok()?.as_raw()
        else {
            return None;
        };
        // SAFETY: synchronous access on GPUI's UI thread. The live handle owns
        // the NSView/NSWindow throughout this call; no pointer escapes.
        unsafe {
            let native: *mut AnyObject =
                msg_send![&*handle.ns_view.as_ptr().cast::<AnyObject>(), window];
            native.as_ref().map(f)
        }
    }

    fn screen_id(screen: &AnyObject) -> DisplayId {
        // SAFETY: NSScreen's deviceDescription exposes the CGDirectDisplayID.
        unsafe {
            let description: *mut AnyObject = msg_send![screen, deviceDescription];
            let key = NSString::from_str("NSScreenNumber");
            let number: *mut AnyObject = msg_send![&*description, objectForKey: &*key];
            let number: u64 = msg_send![&*number, unsignedLongLongValue];
            DisplayId::new(number)
        }
    }

    fn with_screen<T>(id: DisplayId, f: impl FnOnce(&AnyObject) -> T) -> Option<T> {
        // SAFETY: enumerate AppKit's live NSScreens synchronously on the UI
        // thread. The autoreleased array/screens remain alive for this call.
        unsafe {
            let screens: *mut AnyObject = msg_send![objc2::class!(NSScreen), screens];
            let screens = screens.as_ref()?;
            let count: usize = msg_send![screens, count];
            for index in 0..count {
                let screen: *mut AnyObject = msg_send![screens, objectAtIndex: index];
                if let Some(screen) = screen.as_ref().filter(|screen| screen_id(screen) == id) {
                    return Some(f(screen));
                }
            }
            None
        }
    }

    fn bounds(rect: NSRect) -> Bounds<Pixels> {
        Bounds::new(
            point(px(rect.origin.x as f32), px(rect.origin.y as f32)),
            size(px(rect.size.width as f32), px(rect.size.height as f32)),
        )
    }

    fn rect(bounds: Bounds<Pixels>) -> NSRect {
        NSRect::new(
            NSPoint::new(
                f32::from(bounds.left()) as f64,
                f32::from(bounds.top()) as f64,
            ),
            NSSize::new(
                f32::from(bounds.size.width) as f64,
                f32::from(bounds.size.height) as f64,
            ),
        )
    }

    /// Whether AppKit has ordered the window in.
    pub(crate) fn is_visible(window: &Window) -> bool {
        // SAFETY: UI-thread message to the live NSWindow; BOOL return.
        with_window(window, |native| unsafe {
            let visible: Bool = msg_send![native, isVisible];
            visible.as_bool()
        })
        .unwrap_or(true)
    }

    /// Before a hidden window is ordered in: the theme background behind its
    /// first frame instead of GPUI's opaque black, and no open animation.
    pub(crate) fn prime(window: &Window, background: gpui::Rgba) {
        // SAFETY: UI-thread messages to the live NSWindow. The autoreleased
        // NSColor is retained by the window before this call returns.
        let _ = with_window(window, |native| unsafe {
            let color: *mut AnyObject = msg_send![
                objc2::class!(NSColor),
                colorWithSRGBRed: background.r as f64,
                green: background.g as f64,
                blue: background.b as f64,
                alpha: 1.0_f64
            ];
            if let Some(color) = color.as_ref() {
                let _: () = msg_send![native, setBackgroundColor: color];
            }
            // NSWindowAnimationBehaviorNone.
            let _: () = msg_send![native, setAnimationBehavior: 2_isize];
        });
    }

    pub(crate) fn order_front(window: &Window) {
        // SAFETY: UI-thread message to the live NSWindow.
        let _ = with_window(window, |native| unsafe {
            let _: () = msg_send![native, makeKeyAndOrderFront: std::ptr::null::<AnyObject>()];
        });
    }

    /// Visible, but neither key nor in front of the window that has the keyboard.
    pub(crate) fn order_front_regardless(window: &Window) {
        // SAFETY: UI-thread messages to the live NSWindow and NSApplication;
        // the autoreleased window array lives for this call.
        let first = with_window(window, |native| unsafe {
            let app: *mut AnyObject = msg_send![objc2::class!(NSApplication), sharedApplication];
            let Some(app) = app.as_ref() else {
                return true;
            };
            let windows: *mut AnyObject = msg_send![app, orderedWindows];
            let Some(windows) = windows.as_ref() else {
                return true;
            };
            let count: usize = msg_send![windows, count];
            !(0..count).any(|index| {
                let other: *mut AnyObject = msg_send![windows, objectAtIndex: index];
                other.as_ref().is_some_and(|other| {
                    let visible: Bool = msg_send![other, isVisible];
                    !std::ptr::eq(other, native) && visible.as_bool()
                })
            })
        })
        .unwrap_or(true);
        if first {
            order_front(window);
        } else {
            // Another window of the app is on screen, key or not (activation
            // is asynchronous): never take the keyboard or the front from it.
            order_behind(window, None);
        }
    }

    /// AppKit's window number, for ordering another window relative to it.
    pub(crate) fn window_number(window: &Window) -> Option<isize> {
        // SAFETY: UI-thread message to the live NSWindow; NSInteger return.
        with_window(window, |native| unsafe { msg_send![native, windowNumber] })
    }

    /// Visible and never key: just below the window that has the keyboard,
    /// else below `front`, else at the back. A restored window opened after
    /// the front one stays behind it, even when the app is not active.
    pub(crate) fn order_behind(window: &Window, front: Option<isize>) {
        // SAFETY: UI-thread messages to the live NSWindow and NSApplication.
        let _ = with_window(window, |native| unsafe {
            let app: *mut AnyObject = msg_send![objc2::class!(NSApplication), sharedApplication];
            let key: *mut AnyObject = match app.as_ref() {
                Some(app) => msg_send![app, keyWindow],
                None => std::ptr::null_mut(),
            };
            let own: isize = msg_send![native, windowNumber];
            let key = key
                .as_ref()
                .map(|key| -> isize { msg_send![key, windowNumber] })
                .filter(|number| *number != own);
            match key.or(front).filter(|number| *number != own) {
                // NSWindowBelow.
                Some(number) => {
                    let _: () = msg_send![native, orderWindow: -1_isize, relativeTo: number];
                }
                None => {
                    let _: () = msg_send![native, orderBack: std::ptr::null::<AnyObject>()];
                }
            }
        });
    }

    pub(crate) fn snapshot(window: &Window, cx: &App) -> Option<Frame> {
        // SAFETY: AppKit object methods on the UI thread; NSRect/Bool match the
        // native method signatures. No global display or Retina pixel conversion.
        with_window(window, |native| unsafe {
            let screen: *mut AnyObject = msg_send![native, screen];
            let screen = screen.as_ref()?;
            let display = cx
                .displays()
                .into_iter()
                .find(|display| display.id() == screen_id(screen))
                .and_then(|display| display.uuid().ok())
                .map(|uuid| uuid.to_string());
            let screen_frame: NSRect = msg_send![screen, frame];
            let visible: NSRect = msg_send![screen, visibleFrame];
            let outer: NSRect = msg_send![native, frame];
            let zoomed: Bool = msg_send![native, isZoomed];
            let fullscreen = window.is_fullscreen();
            let outer = from_appkit(bounds(outer), bounds(screen_frame));
            let visible = from_appkit(bounds(visible), bounds(screen_frame));
            Some(Frame {
                x: outer.left().into(),
                y: outer.top().into(),
                width: outer.size.width.into(),
                height: outer.size.height.into(),
                display,
                fullscreen,
                maximized: maximized(zoomed.as_bool(), fullscreen, outer, visible),
            })
        })
        .flatten()
    }

    pub(crate) fn hide_app_if_inactive(window: &Window) {
        // Only touch AppKit when backed by a real native NSWindow (never in
        // headless TestPlatform unit tests).
        let _ = with_window(window, |_| unsafe {
            let app: *mut AnyObject = msg_send![objc2::class!(NSApplication), sharedApplication];
            let Some(app) = app.as_ref() else {
                return;
            };
            let active: Bool = msg_send![app, isActive];
            let hidden: Bool = msg_send![app, isHidden];
            if !active.as_bool() && !hidden.as_bool() {
                let _: () = msg_send![app, hide: std::ptr::null::<AnyObject>()];
            }
        });
    }

    pub(crate) fn enter_fullscreen_if_needed(window: &Window) {
        if !window.is_fullscreen() {
            let _ = with_window(window, |native| unsafe {
                let _: () = msg_send![native, toggleFullScreen: std::ptr::null::<AnyObject>()];
            });
        }
    }

    pub(crate) fn restore(frame: &Frame, enter_fullscreen: bool, window: &Window, cx: &App) {
        let display = cx
            .displays()
            .into_iter()
            .find(|display| {
                frame.display.as_ref().is_some_and(|saved| {
                    display
                        .uuid()
                        .ok()
                        .is_some_and(|uuid| uuid.to_string() == *saved)
                })
            })
            .or_else(|| cx.primary_display());
        let Some(display) = display else { return };
        let state = plan(frame, display.visible_bounds());
        // SAFETY: synchronous UI-thread messages to the live NSWindow. Set the
        // *outer* frame, avoiding GPUI's content-rect initialization and incorrect
        // secondary-screen y conversion. Zoom first gives AppKit its normal frame;
        // then fill the current visibleFrame, including changed Dock/menu insets.
        let _ = with_window(window, |native| {
            with_screen(display.id(), |screen| unsafe {
                let screen_frame: NSRect = msg_send![screen, frame];
                let normal = rect(to_appkit(state.get_bounds(), bounds(screen_frame)));
                let _: () = msg_send![native, setFrame: normal, display: Bool::YES];
                if frame.maximized {
                    let zoomed: Bool = msg_send![native, isZoomed];
                    if !zoomed.as_bool() {
                        let _: () = msg_send![native, zoom: std::ptr::null::<AnyObject>()];
                    }
                    let visible: NSRect = msg_send![screen, visibleFrame];
                    let screen = bounds(screen_frame);
                    let visible = from_appkit(bounds(visible), screen);
                    let zoomed = rect(to_appkit(zoom_bounds(frame, visible), screen));
                    let _: () = msg_send![native, setFrame: zoomed, display: Bool::YES];
                }
                if enter_fullscreen
                    && matches!(state, WindowBounds::Fullscreen(_))
                    && !window.is_fullscreen()
                {
                    let _: () = msg_send![native, toggleFullScreen: std::ptr::null::<AnyObject>()];
                }
            })
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn normal() -> Frame {
        Frame {
            x: 81.5,
            y: 62.5,
            width: 1100.5,
            height: 700.5,
            display: Some("retina".into()),
            fullscreen: false,
            maximized: false,
        }
    }
    fn visible() -> Bounds<Pixels> {
        Bounds::new(point(px(0.), px(30.)), size(px(1600.), px(830.)))
    }

    #[test]
    fn a_window_is_created_at_the_size_its_restored_mode_shows() {
        let windowed = normal();
        assert_eq!(
            initial_bounds(&windowed, visible()),
            normal_bounds(&windowed, visible())
        );
        let zoomed = Frame {
            maximized: true,
            ..normal()
        };
        assert_eq!(initial_bounds(&zoomed, visible()), visible());
        let fullscreen = Frame {
            fullscreen: true,
            maximized: true,
            ..normal()
        };
        assert_eq!(
            initial_bounds(&fullscreen, visible()),
            normal_bounds(&fullscreen, visible())
        );
    }

    #[test]
    fn zoom_and_fullscreen_roundtrip_preserves_the_normal_frame_and_mode() {
        let normal = normal();
        for (fullscreen, maximized) in [(false, true), (true, false)] {
            let zoomed = capture(
                Frame {
                    x: 0.,
                    y: 30.,
                    width: 1600.,
                    height: 830.,
                    fullscreen,
                    maximized,
                    ..normal.clone()
                },
                Some(&normal),
            );
            assert_eq!(
                (zoomed.x, zoomed.y, zoomed.width, zoomed.height),
                (normal.x, normal.y, normal.width, normal.height)
            );
            let saved: Frame =
                serde_json::from_slice(&serde_json::to_vec(&zoomed).unwrap()).unwrap();
            assert_eq!(saved.fullscreen, fullscreen);
            assert_eq!(saved.maximized, maximized);
            let restored = plan(&saved, visible());
            assert_eq!(restored.get_bounds(), normal_bounds(&normal, visible()));
            assert_eq!(matches!(restored, WindowBounds::Fullscreen(_)), fullscreen);
            assert_eq!(matches!(restored, WindowBounds::Maximized(_)), maximized);
            // Repeated zoomed snapshots must not overwrite normal geometry.
            assert_eq!(capture(zoomed.clone(), Some(&saved)), saved);
        }
        let resized = Frame {
            x: 90.,
            width: 950.,
            ..normal.clone()
        };
        assert_eq!(capture(resized.clone(), Some(&normal)), resized);
        assert!(matches!(
            plan(&resized, visible()),
            WindowBounds::Windowed(_)
        ));
        let fullscreen = capture(
            Frame {
                fullscreen: true,
                ..normal.clone()
            },
            Some(&Frame {
                maximized: true,
                ..normal
            }),
        );
        assert!(fullscreen.fullscreen && fullscreen.maximized);
    }

    #[test]
    fn native_zoom_is_preserved_even_when_standard_frame_differs_from_visible_frame() {
        let standard = Bounds::new(point(px(0.), px(30.)), size(px(1580.), px(810.)));
        assert_ne!(
            standard.size,
            visible().size,
            "old GPUI maximized detection returned false"
        );
        assert!(maximized(true, false, standard, visible()));
        assert!(!maximized(false, false, standard, visible()));
        assert!(maximized(false, false, visible(), visible()), "native Fill");
        assert!(
            !maximized(true, true, visible(), visible()),
            "fullscreen is separate"
        );
    }

    #[test]
    fn non_zoomed_fill_and_legacy_near_fill_restore_exact_visible_frame() {
        let visible = Bounds::new(point(px(0.), px(30.)), size(px(1600.), px(870.)));
        for (x, y, width, height) in [
            (0., 30., 1600., 870.),
            (2., 32., 1596., 866.),
            (-0.5, 29.5, 1601., 871.),
        ] {
            let frame = Frame {
                x,
                y,
                width,
                height,
                ..normal()
            };
            assert!(!frame.maximized, "Fill does not require native Zoom");
            let saved: Frame =
                serde_json::from_slice(&serde_json::to_vec(&frame).unwrap()).unwrap();
            assert!(maximized(
                false,
                false,
                Bounds::new(point(px(x), px(y)), size(px(width), px(height))),
                visible
            ));
            assert_eq!(plan(&saved, visible).get_bounds(), visible);
            assert_eq!(zoom_bounds(&saved, visible), visible);
        }
    }

    #[test]
    fn twenty_point_zoom_gap_is_replaced_but_an_ordinary_frame_is_exact() {
        // #2717: AppKit's standard Zoom frame after opening a saved full-size
        // window was 1580x850, not NSScreen.visibleFrame's 1600x870.
        let visible = Bounds::new(point(px(0.), px(30.)), size(px(1600.), px(870.)));
        let frame = Frame {
            x: 0.,
            y: 30.,
            width: 1580.,
            height: 850.,
            ..normal()
        };
        let ordinary = Bounds::new(point(px(0.), px(30.)), size(px(1580.), px(850.)));
        assert!(!maximized(false, false, ordinary, visible));
        assert!(maximized(true, false, ordinary, visible));
        assert_eq!(zoom_bounds(&frame, visible), ordinary);
        let zoomed = Frame {
            maximized: true,
            ..frame
        };
        let saved: Frame = serde_json::from_slice(&serde_json::to_vec(&zoomed).unwrap()).unwrap();
        assert_eq!(zoom_bounds(&saved, visible), visible);
        let screen = Bounds::new(point(px(0.), px(0.)), size(px(1600.), px(900.)));
        assert_eq!(
            to_appkit(zoom_bounds(&saved, visible), screen),
            Bounds::new(point(px(0.), px(0.)), size(px(1600.), px(870.)))
        );
    }

    #[test]
    fn half_tiles_and_normal_windows_keep_every_logical_point() {
        let visible = Bounds::new(point(px(0.), px(30.)), size(px(1600.), px(870.)));
        for bounds in [
            Bounds::new(point(px(0.), px(30.)), size(px(800.), px(870.))),
            Bounds::new(point(px(800.), px(30.)), size(px(800.), px(870.))),
            Bounds::new(point(px(0.), px(30.)), size(px(1600.), px(435.))),
            Bounds::new(point(px(4.), px(34.)), size(px(1592.), px(862.))),
            Bounds::new(point(px(81.5), px(62.5)), size(px(1100.5), px(700.5))),
        ] {
            assert!(!maximized(false, false, bounds, visible));
            let frame = Frame {
                x: bounds.left().into(),
                y: bounds.top().into(),
                width: bounds.size.width.into(),
                height: bounds.size.height.into(),
                ..normal()
            };
            assert_eq!(zoom_bounds(&frame, visible), bounds);
        }
    }

    #[test]
    fn fullscreen_restore_waits_for_the_native_transition_without_losing_intent() {
        let target = Frame {
            fullscreen: true,
            ..normal()
        };
        assert!(!restore_ready(&target, &normal()));
        assert!(restore_ready(&target, &target));
        let zoomed = Frame {
            maximized: true,
            ..normal()
        };
        assert!(!restore_ready(&zoomed, &normal()));
        assert!(restore_ready(&zoomed, &zoomed));
    }

    #[test]
    fn normal_frame_is_exact_in_logical_points_even_below_default_minimum() {
        let frame = Frame {
            width: 500.5,
            height: 300.5,
            ..normal()
        };
        assert_eq!(
            normal_bounds(&frame, visible()),
            Bounds::new(point(px(81.5), px(62.5)), size(px(500.5), px(300.5)))
        );
    }

    #[test]
    fn changed_visible_frame_clamps_normal_but_zoom_fills_the_new_work_area() {
        let screen = Bounds::new(point(px(60.), px(24.)), size(px(1220.), px(700.)));
        let frame = Frame {
            x: -200.,
            y: 1200.,
            width: 1800.,
            height: 900.,
            ..normal()
        };
        assert_eq!(normal_bounds(&frame, screen), screen);
        let frame = Frame {
            x: 1100.,
            y: 700.,
            width: 700.,
            height: 450.,
            ..normal()
        };
        assert_eq!(
            normal_bounds(&frame, screen),
            Bounds::new(point(px(580.), px(274.)), size(px(700.), px(450.)))
        );
        assert_eq!(
            zoom_bounds(
                &Frame {
                    maximized: true,
                    ..frame.clone()
                },
                screen
            ),
            screen
        );
        assert_eq!(zoom_bounds(&frame, screen), normal_bounds(&frame, screen));
        assert!(fills_visible(screen, screen));
        assert!(!fills_visible(
            Bounds::new(
                screen.origin,
                size(screen.size.width - px(20.), screen.size.height - px(20.))
            ),
            screen
        ));
    }

    #[test]
    fn appkit_coordinates_roundtrip_on_retina_and_displays_above_and_left() {
        let local = normal_bounds(&normal(), visible());
        for screen in [
            Bounds::new(point(px(0.), px(0.)), size(px(1600.), px(900.))),
            Bounds::new(point(px(-1600.), px(900.)), size(px(1600.), px(900.))),
            Bounds::new(point(px(1600.), px(-900.)), size(px(1600.), px(900.))),
        ] {
            assert_eq!(from_appkit(to_appkit(local, screen), screen), local);
            let work = to_appkit(visible(), screen);
            assert_eq!(work.size, visible().size, "never scale points by Retina 2x");
            assert_eq!(from_appkit(work, screen), visible());
        }
    }
}
