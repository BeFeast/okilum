//! Adapter bridging `paste_jobs::Target` into `okilum_shell_platform::reader_paste_upload` (epic #3241).
use super::paste_jobs::Target;
use super::*;
pub(super) use okilum_shell_platform::reader_paste_upload::Pending;
use okilum_shell_platform::reader_paste_upload::UploadTarget;
use std::ops::Range;
use std::path::PathBuf;

fn upload_target(target: Target) -> UploadTarget {
    let root = target.root().to_path_buf();
    let decision = target.upload_decision();
    UploadTarget {
        root,
        decision,
        live_editor: Box::new(move |cx| target.live(cx)),
        progress_toast: super::paste_jobs::progress_toast,
    }
}

pub(super) fn start(
    target: Target,
    input: &Entity<EditorState>,
    span: Range<usize>,
    paths: &[PathBuf],
    window: &mut Window,
    cx: &mut App,
) {
    okilum_shell_platform::reader_paste_upload::start(
        upload_target(target),
        input,
        span,
        paths,
        window,
        cx,
    );
}

pub(super) fn track(
    target: Target,
    input: &Entity<EditorState>,
    span: Range<usize>,
    paths: &[PathBuf],
    window: &mut Window,
    cx: &mut App,
) -> Option<Pending> {
    okilum_shell_platform::reader_paste_upload::track(
        upload_target(target),
        input,
        span,
        paths,
        window,
        cx,
    )
}

#[cfg(test)]
mod tests {
    use crate::note_upload::TrackedLink;
    use ::core::prelude::v1::test;
    use okilum_shell_platform::reader_paste_upload::by_file;
    use std::path::PathBuf;

    #[test]
    fn each_file_uploads_once_in_link_order() {
        let link = |path: &str| TrackedLink {
            path: PathBuf::from(path),
            link: String::new(),
            range: None,
            revision: 0,
        };
        let links = vec![link("/v/b.png"), link("/v/a.png"), link("/v/b.png")];
        assert_eq!(
            by_file(&links),
            vec![PathBuf::from("/v/b.png"), PathBuf::from("/v/a.png")]
        );
    }
}
