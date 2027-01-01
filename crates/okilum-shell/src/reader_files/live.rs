//! Selection-owned native notifications, separate from Markdown indexing.
use super::*;
use okilum_shell_platform::reader_file_watch::watch_preview;

impl Reader {
    pub(super) fn observe_preview_file(
        &self,
        preview: &mut FilePreview,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !preview.image
            && !reader_pdf::is_pdf(&preview.rel)
            && !reader_canvas::eligible(&preview.path)
            && !reader_url::eligible(&preview.rel)
            && !reader_shortcut::eligible(&preview.rel)
        {
            return;
        }
        if preview.image {
            preview.image_cache = Some(RetainAllImageCache::new(cx));
        }
        // Watch the containing directory: watching the file itself loses the
        // subscription when an editor or Syncthing replaces its inode.
        let selected = self.vault_root.join(&preview.rel);
        let (send, receive) = async_channel::bounded(1);
        let watch = watch_preview(&selected, move || {
            let _ = send.try_send(());
        });
        let watcher = match watch {
            Ok(watcher) => watcher,
            Err(error) => {
                reader_toast::error(
                    format!("Automatic preview updates unavailable: {error}"),
                    window,
                    cx,
                );
                return;
            }
        };
        let root = self.vault_root.clone();
        let rel = preview.rel.clone();
        let identity = preview.live_identity.clone();
        preview._live = Some(cx.spawn_in(window, async move |this, cx| {
            // Dropping the selection cancels this task and releases the OS watch.
            let _watcher = watcher;
            while receive.recv().await.is_ok() {
                loop {
                    cx.background_executor()
                        .timer(okilum_core::watch::QUIET_WINDOW)
                        .await;
                    if receive.try_recv().is_err() {
                        break;
                    }
                }
                let (root, rel) = (root.clone(), rel.clone());
                let fresh = cx
                    .background_executor()
                    .spawn(async move { PreviewMetadata::load(&root, &rel) })
                    .await;
                if this
                    .update_in(cx, |this, window, cx| {
                        if this
                            .pane
                            .file_preview
                            .as_ref()
                            .is_some_and(|p| Arc::ptr_eq(&p.live_identity, &identity))
                        {
                            this.refresh_preview_file(fresh, window, cx);
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        }));
    }

    fn refresh_preview_file(
        &mut self,
        fresh: anyhow::Result<PreviewMetadata>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(preview) = self.pane.file_preview.as_mut() else {
            return;
        };
        if let Some(cache) = &preview.image_cache {
            cache.update(cx, |cache, cx| cache.clear(window, cx));
        }
        #[cfg(any(target_os = "macos", target_os = "linux", windows))]
        cx.remove_asset::<heic::HeicImage>(&preview.path);
        match fresh {
            Ok(fresh) => {
                preview.path = fresh.path;
                preview.details = fresh.details;
                preview.unavailable = None;
                if let Some(pdf) = &preview.pdf {
                    pdf.update(cx, |pdf, cx| pdf.reload(preview.path.clone(), cx));
                }
                if let Some(canvas) = &preview.canvas {
                    canvas.update(cx, |canvas, cx| canvas.reload(cx));
                }
                if let Some(url) = &preview.url {
                    let path = preview.path.clone();
                    let details = preview.details.clone();
                    url.update(cx, |url, cx| url.reload(path, details, cx));
                }
                if let Some(shortcut) = &preview.shortcut {
                    let path = preview.path.clone();
                    let details = preview.details.clone();
                    shortcut.update(cx, |view, cx| view.reload(path, details, cx));
                }
                #[cfg(target_os = "macos")]
                if preview.thumbnail.is_some() {
                    preview.thumbnail = Some(cx.new(|cx| {
                        reader_thumbnail::Thumbnail::new(
                            self.vault_root.clone(),
                            preview.rel.clone(),
                            cx,
                        )
                    }));
                }
            }
            Err(_) => {
                // Do not retain a stale page/image or load a redirected target.
                if let Some(pdf) = &preview.pdf {
                    pdf.update(cx, |pdf, cx| pdf.source_unavailable(window, cx));
                }
                preview.unavailable = Some("This file couldn’t be read. The preview will update when it becomes available.".into());
            }
        }
        cx.notify();
    }
}
