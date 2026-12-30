use super::*;

pub(super) struct State<O> {
    root: Option<PathBuf>,
    pub(super) outcome: Option<O>,
    load: Option<Task<()>>,
}

impl<O> Default for State<O> {
    fn default() -> Self {
        Self {
            root: None,
            outcome: None,
            load: None,
        }
    }
}

impl<O: Send + 'static> State<O> {
    pub(super) fn sync<H: Host>(
        &mut self,
        root: Option<&Path>,
        changed: bool,
        load: fn(&Path) -> O,
        state: fn(&mut H) -> &mut Self,
        cx: &mut Context<H>,
    ) {
        if self.root.as_deref() == root && (root.is_none() || !changed) {
            return;
        }
        // A re-read keeps the last content until the new one arrives (#4233).
        if self.root.as_deref() != root {
            self.outcome = None;
        }
        self.root = root.map(Path::to_path_buf);
        self.load = self.root.clone().map(|root| {
            cx.spawn(async move |this, cx| {
                let source = root.clone();
                let outcome = cx
                    .background_executor()
                    .spawn(async move { load(&source) })
                    .await;
                let _ = this.update(cx, |this, cx| {
                    let state = state(this);
                    if state.root.as_deref() == Some(root.as_path()) {
                        state.outcome = Some(outcome);
                        cx.notify();
                    }
                });
            })
        });
        cx.notify();
    }
}

pub(super) fn status(
    message: impl Into<SharedString>,
    palette: &okilum_shell_kit::brand::Palette,
) -> gpui::Div {
    div()
        .min_w_0()
        .text_sm()
        .text_ellipsis()
        .text_color(palette.text_muted)
        .child(message.into())
}

pub(super) fn open_note<H: Host>(
    host: &mut H,
    path: &str,
    unavailable: &'static str,
    window: &mut Window,
    cx: &mut Context<H>,
) {
    let root = host.vault_root();
    let available = root
        .canonicalize()
        .ok()
        .zip(root.join(path).canonicalize().ok())
        .is_some_and(|(root, note)| note.starts_with(root) && note.is_file());
    if available {
        host.open_dashboard_note_at_top(path, window, cx);
    } else {
        host.set_link_notice(unavailable.into());
        cx.notify();
    }
}
