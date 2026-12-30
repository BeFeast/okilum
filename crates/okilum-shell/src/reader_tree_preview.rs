//! Tree-owned file preview. Ordinary activation retains its separate navigation behavior.
use super::*;

use okilum_shell_viewers::reader_quick_look as readonly;

#[cfg(any(test, feature = "reader-test-support"))]
type NativePresenter = Rc<dyn Fn(&Path) -> anyhow::Result<bool>>;

// The native macOS panel is off in tests and in the `reader-test-support`
// library, which keep the in-app preview the Quick Look tests assert (#3988).
#[derive(Default)]
pub(super) struct Session {
    active: bool,
    preview: Option<(String, Entity<readonly::Preview>)>,
    #[cfg(any(test, feature = "reader-test-support"))]
    native_presenter: Option<NativePresenter>,
    #[cfg(all(target_os = "macos", not(any(test, feature = "reader-test-support"))))]
    panel: Option<native::Panel>,
}
impl Session {
    /// A failed system provider must not prevent keyboard-only browsing. Keep
    /// the bounded reader preview for the rest of that browsing session.
    fn show_native(&mut self, path: &Path) -> anyhow::Result<bool> {
        if self.preview.is_some() {
            return Ok(false);
        }
        #[cfg(any(test, feature = "reader-test-support"))]
        if let Some(present) = &self.native_presenter {
            return present(path);
        }
        #[cfg(all(target_os = "macos", not(any(test, feature = "reader-test-support"))))]
        {
            if self.panel.is_none() {
                self.panel = Some(native::Panel::new()?);
            }
            self.panel.as_ref().unwrap().show(path)?;
            Ok(true)
        }
        #[cfg(any(not(target_os = "macos"), test, feature = "reader-test-support"))]
        {
            let _ = path;
            Ok(false)
        }
    }
    #[cfg(all(feature = "reader-test-support", not(test)))]
    pub(super) fn preview_path(&self) -> Option<String> {
        self.preview.as_ref().map(|preview| preview.0.clone())
    }
    pub(super) fn is_open(&self) -> bool {
        #[cfg(all(target_os = "macos", not(any(test, feature = "reader-test-support"))))]
        return self.active
            && (self.preview.is_some() || self.panel.as_ref().is_some_and(native::Panel::is_open));
        #[cfg(any(not(target_os = "macos"), test, feature = "reader-test-support"))]
        self.active
    }
    pub(super) fn close(&mut self) {
        self.active = false;
        self.preview = None;
        #[cfg(all(target_os = "macos", not(any(test, feature = "reader-test-support"))))]
        {
            self.panel = None;
        }
    }
}
impl Reader {
    /// Read-only center surface; the document, editor and navigation stay owned
    /// by their existing controllers. macOS prefers its native Quick Look panel
    /// and uses this surface if the system cannot supply a controller.
    /// `render_tree_quick_look` draws a preview in place of the document.
    pub(super) fn tree_quick_look_shown(&self) -> bool {
        self.tree_preview.preview.is_some()
    }

    pub(super) fn render_tree_quick_look(&self) -> Option<AnyElement> {
        self.tree_preview.preview.as_ref().map(|(_, preview)| {
            div()
                .size_full()
                .min_h_0()
                .child(preview.clone())
                .into_any_element()
        })
    }

    pub(super) fn toggle_tree_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.scroll_tree_open_read(1., cx) {
            return;
        }
        let attachment = self
            .tree
            .cursor_index()
            .is_some_and(|i| self.tree.rows[i].kind == okilum_core::vault::EntryKind::Attachment);
        if !attachment {
            self.tree_preview.close();
            self.tree_key(TreeKey::Open, window, cx);
        } else if self.tree_preview.is_open() {
            self.tree_preview.close();
            cx.notify();
        } else {
            self.preview_tree_selection(window, cx);
        }
    }
    pub(super) fn follow_tree_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.tree_preview.is_open() {
            self.preview_tree_selection(window, cx);
        } else {
            self.tree_preview.close();
        }
    }
    fn preview_tree_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.tree.cursor_index().map(|i| self.tree.rows[i].clone()) else {
            self.tree_preview.close();
            return;
        };
        if row.kind != okilum_core::vault::EntryKind::Attachment {
            self.tree_preview.close();
            return;
        }
        let result = reader_files::checked_path(&self.vault_root, &row.path).and_then(|path| {
            anyhow::ensure!(path.is_file(), "Choose a file to preview");
            let native = match self.tree_preview.show_native(&path) {
                Ok(shown) => shown,
                Err(error) => {
                    diagnostic_error!(
                        "System Quick Look unavailable; using reader preview: {error:#}"
                    );
                    #[cfg(all(
                        target_os = "macos",
                        not(any(test, feature = "reader-test-support"))
                    ))]
                    {
                        self.tree_preview.panel = None;
                    }
                    false
                }
            };
            if !native {
                let root = self.vault_root.clone();
                let rel = row.path.clone();
                let preview = cx.new(|cx| readonly::Preview::new(root, rel, path, window, cx));
                self.tree_preview.preview = Some((row.path.clone(), preview));
            }
            self.tree_preview.active = true;
            Ok(())
        });
        if let Err(error) = result {
            self.tree_preview.close();
            diagnostic_error!("Cannot preview file {}: {error:#}", row.path);
            reader_toast::error(reader_files::preview_error_text(&error), window, cx);
            return;
        }
        // In compact windows this is a browsing session, not a document activation.
        self.tree_focus.focus(window, cx);
        cx.notify();
    }
}

#[cfg(all(target_os = "macos", not(any(test, feature = "reader-test-support"))))]
mod native {
    use super::*;
    use std::{
        ffi::{c_char, c_void, CString},
        os::unix::ffi::OsStrExt,
        ptr::NonNull,
    };
    unsafe extern "C" {
        fn okilum_quicklook_new() -> *mut c_void;
        fn okilum_quicklook_show(panel: *mut c_void, path: *const c_char) -> bool;
        fn okilum_quicklook_visible(panel: *mut c_void) -> bool;
        fn okilum_quicklook_release(panel: *mut c_void);
    }
    // Owned by Reader on the AppKit/GPUI foreground thread. Not Send or Sync.
    pub(super) struct Panel(NonNull<c_void>);
    impl Panel {
        pub(super) fn new() -> anyhow::Result<Self> {
            NonNull::new(unsafe { okilum_quicklook_new() })
                .map(Self)
                .ok_or_else(|| anyhow::anyhow!("Quick Look could not open"))
        }
        pub(super) fn show(&self, path: &Path) -> anyhow::Result<()> {
            let path = CString::new(path.as_os_str().as_bytes())?;
            anyhow::ensure!(
                unsafe { okilum_quicklook_show(self.0.as_ptr(), path.as_ptr()) },
                "Quick Look could not load this file"
            );
            Ok(())
        }
        pub(super) fn is_open(&self) -> bool {
            unsafe { okilum_quicklook_visible(self.0.as_ptr()) }
        }
    }
    impl Drop for Panel {
        fn drop(&mut self) {
            unsafe { okilum_quicklook_release(self.0.as_ptr()) };
        }
    }
}

#[cfg(all(feature = "reader-test-support", not(test)))]
pub mod fixture;
