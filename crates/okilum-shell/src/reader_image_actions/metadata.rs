//! Hover details for a rendered local image (#1622). The tooltip shows the
//! captured image's vault-relative path at once; its file size and pixel
//! dimensions are read off the UI thread from that exact path, from the image
//! header only, and kept only while that tooltip lives. A result is accepted
//! only for the same note/generation and the same file revision it was read
//! from. Remote, missing, ambiguous, outside-vault and iCloud placeholder
//! images are never read, fetched or downloaded on hover.
use super::*;
use gpui_component::ActiveTheme as _;
pub(super) use okilum_shell_viewers::reader_image_metadata::{
    lookup, size_label, Facts, State, HINT, LOADING, UNAVAILABLE,
};

/// One hovered image. It lives exactly as long as its tooltip.
pub struct Hover {
    pub target: Target,
    /// `None` when this image is never read on hover.
    pub state: Option<State>,
    _task: Option<Task<()>>,
}

impl Hover {
    fn new(target: Target, reader: WeakEntity<Reader>, cx: &mut Context<Self>) -> Self {
        let readable = target.url.is_some() && target.local.is_some() && !target.placeholder;
        let task = target
            .relative
            .clone()
            .filter(|_| readable)
            .map(|relative| {
                let root = target.root.clone();
                let captured = target.clone();
                #[cfg(all(feature = "reader-test-support", not(test)))]
                let hold = fixture::take_hold(cx);
                #[cfg(any(not(feature = "reader-test-support"), test))]
                let hold = None;
                cx.spawn(async move |this, cx| {
                    let state = cx
                        .background_executor()
                        .spawn(lookup(root, relative, hold))
                        .await;
                    let current = reader
                        .read_with(cx, |reader, _| captured.matches(reader))
                        .unwrap_or(false);
                    let _ = this.update(cx, |hover, cx| {
                        // A result read for another note, vault or generation
                        // is dropped; only its honest absence remains.
                        hover.state = Some(if current { state } else { State::Unavailable });
                        cx.notify();
                    });
                })
            });
        Self {
            state: task.as_ref().map(|_| State::Loading),
            target,
            _task: task,
        }
    }

    /// Tooltip lines, the first one primary and the rest secondary.
    pub fn lines(&self) -> Vec<String> {
        let target = &self.target;
        let Some(relative) = target.relative.as_ref() else {
            return vec![target.notice().unwrap_or(HINT).to_owned()];
        };
        if let Some(notice) = target.notice() {
            return vec![relative.clone(), notice.to_owned()];
        }
        let details = match self.state {
            Some(State::Loading) => LOADING.to_owned(),
            Some(State::Ready(Facts {
                bytes,
                pixels: Some((width, height)),
            })) => format!("{} · {width} × {height} px", size_label(bytes)),
            Some(State::Ready(Facts {
                bytes,
                pixels: None,
            })) if target.is_image() => format!("{} · dimensions unavailable", size_label(bytes)),
            Some(State::Ready(Facts {
                bytes,
                pixels: None,
            })) => size_label(bytes),
            Some(State::Unavailable) | None => UNAVAILABLE.to_owned(),
        };
        vec![relative.clone(), details, HINT.to_owned()]
    }
}

/// Builds the tooltip for a rendered image. Called by GPUI once per shown
/// tooltip, never per frame.
pub(super) fn tooltip(
    reader: WeakEntity<Reader>,
    target: Target,
    window: &mut Window,
    cx: &mut App,
) -> AnyView {
    let hover = cx.new(|cx| Hover::new(target, reader, cx));
    #[cfg(all(feature = "reader-test-support", not(test)))]
    fixture::record(&hover, cx);
    gpui_component::tooltip::Tooltip::element(move |_, cx| {
        let muted = cx.theme().muted_foreground;
        let mut lines = hover.read(cx).lines().into_iter();
        let mut content = div()
            .debug_selector(|| "image-tooltip".into())
            .flex()
            .flex_col();
        if let Some(first) = lines.next() {
            content = content.child(first);
        }
        for line in lines {
            content = content.child(div().text_color(muted).child(line));
        }
        content
    })
    .build(window, cx)
}

#[cfg(all(feature = "reader-test-support", not(test)))]
pub mod fixture {
    pub use super::Hover;
    use super::*;
    use futures::channel::oneshot;
    use gpui::VisualTestContext;

    // Only the test that arms this app captures tooltip entities.
    #[derive(Default)]
    struct Capture {
        armed: bool,
        hover: Option<Entity<Hover>>,
        hold: Option<oneshot::Receiver<()>>,
    }
    impl Global for Capture {}

    pub fn arm(visual: &mut VisualTestContext) {
        visual.update(|_, cx| {
            let capture = cx.default_global::<Capture>();
            capture.hover = None;
            capture.armed = true;
        });
    }

    pub(super) fn record(hover: &Entity<Hover>, cx: &mut App) {
        if cx.try_global::<Capture>().is_some_and(|c| c.armed) {
            cx.global_mut::<Capture>().hover = Some(hover.clone());
        }
    }

    pub fn take(visual: &mut VisualTestContext) -> Option<Entity<Hover>> {
        visual.update(|_, cx| {
            let capture = cx.global_mut::<Capture>();
            capture.armed = false;
            capture.hover.take()
        })
    }

    pub fn hold(visual: &mut VisualTestContext) -> oneshot::Sender<()> {
        let (release, hold) = oneshot::channel();
        visual.update(|_, cx| cx.default_global::<Capture>().hold = Some(hold));
        release
    }

    pub(crate) fn build(
        reader: WeakEntity<Reader>,
        target: Target,
        window: &mut Window,
        cx: &mut App,
    ) {
        let _ = tooltip(reader, target, window, cx);
    }

    pub(super) fn take_hold(cx: &mut App) -> Option<oneshot::Receiver<()>> {
        cx.has_global::<Capture>()
            .then(|| cx.global_mut::<Capture>().hold.take())
            .flatten()
    }
}
