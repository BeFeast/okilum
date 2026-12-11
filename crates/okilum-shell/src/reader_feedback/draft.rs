//! Okilum's authored draft fields and recovery of a selected video.
use super::Video;
use anyhow::{Context, Result};
use oklabs_feedback_client::{Draft, Outbox};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Contents {
    pub text: String,
    pub feature: bool,
    pub include_log: bool,
    pub video: Option<Video>,
}

pub(crate) type Saved = Draft<Contents>;
pub(crate) type Store = Outbox;

fn restore_video(saved: &mut Saved) -> Result<()> {
    if let Some(video) = &mut saved.contents.video {
        video.mime = super::video_mime(&video.path)
            .context("Unsupported saved video type; its selection has been kept.")?;
    }
    Ok(())
}

pub(crate) fn load(directory: PathBuf) -> Result<(Store, Saved)> {
    let (store, mut saved) = Store::load(directory)?;
    restore_video(&mut saved)?;
    Ok((store, saved))
}

pub(crate) fn discover(root: &Path) -> Result<oklabs_feedback_client::Discovered<Contents>> {
    oklabs_feedback_client::discover(root, restore_video)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, io::Read};
    fn saved() -> Saved {
        Saved {
            version: 1,
            contents: Contents {
                text: "Authored Ελληνικά draft".into(),
                feature: true,
                include_log: true,
                video: None,
            },
            screenshot: None,
            status: "Sending: delivery may have happened. Check before retrying.".into(),
            sent: false,
            delivery: Default::default(),
        }
    }
    #[test]
    fn restart_recovers_exact_authored_state_and_refuses_stale_writer() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("draft");
        let mut store = Store::new(path.clone());
        store
            .save(saved(), Some(b"original screenshot bytes"))
            .unwrap();
        let (mut stale, _) = load(path.clone()).unwrap();
        let (mut reopened, recovered) = load(path.clone()).unwrap();
        assert_eq!(recovered.contents.text, saved().contents.text);
        assert!(recovered.contents.feature && recovered.contents.include_log);
        assert!(recovered.status.contains("Check before retrying"));
        assert_eq!(
            reopened.screenshot(&recovered).unwrap().unwrap(),
            b"original screenshot bytes"
        );
        reopened
            .save(recovered.clone(), Some(b"replacement screenshot"))
            .unwrap();
        assert!(stale.save(saved(), None).is_err());
        fs::write(path.join(".interrupted-unpublished"), b"partial").unwrap();
        assert_eq!(
            load(path.clone()).unwrap().1.contents.text,
            saved().contents.text
        );
        assert_eq!(discover(dir.path()).unwrap().0.len(), 1);
        let (mut store, mut recovered) = load(path).unwrap();
        recovered.sent = true;
        store.save(recovered, None).unwrap();
        assert!(discover(dir.path()).unwrap().0.is_empty());
    }
    #[test]
    fn corrupt_selected_screenshot_is_visible_and_never_substituted() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::new(dir.path().join("draft"));
        store.save(saved(), Some(b"approved")).unwrap();
        let (store, saved) = load(store.directory).unwrap();
        fs::write(
            store.directory.join(saved.screenshot.as_ref().unwrap()),
            b"replaced",
        )
        .unwrap();
        assert!(store.screenshot(&saved).is_err());
    }
    #[test]
    fn restarted_selection_refuses_same_size_changed_bytes_and_reselection_recovers() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("recording.webm");
        fs::write(&path, b"original").unwrap();
        let selected = super::super::video_file(&path).unwrap();
        let modified = fs::metadata(&path).unwrap().modified().unwrap();
        let mut state = saved();
        state.contents.video = Some(selected.clone());
        let mut store = Store::new(dir.path().join("authored-draft"));
        store.save(state, None).unwrap();
        let directory = store.directory.clone();
        drop(store);
        fs::write(&path, b"replaced").unwrap();
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(modified))
            .unwrap();
        let (_, recovered) = load(directory).unwrap();
        let recovered = recovered.contents.video.unwrap();
        assert_eq!(
            recovered, selected,
            "restart retains the exact original selection"
        );
        assert!(super::super::selected_video_snapshot(&recovered).is_err());
        let explicitly_reselected = super::super::video_file(&path).unwrap();
        let mut frozen = super::super::selected_video_snapshot(&explicitly_reselected).unwrap();
        fs::write(&path, b"mutated!").unwrap();
        let mut bytes = Vec::new();
        frozen.read_to_end(&mut bytes).unwrap();
        assert_eq!(
            bytes, b"replaced",
            "source mutation cannot replace approved upload bytes"
        );
    }
    #[test]
    fn byte_identical_replacement_is_a_new_selection() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("recording.mov");
        fs::write(&path, b"original bytes").unwrap();
        let selected = super::super::video_file(&path).unwrap();
        let replacement = dir.path().join("replacement.mov");
        fs::write(&replacement, b"original bytes").unwrap();
        fs::rename(&replacement, &path).unwrap();
        assert_ne!(super::super::video_file(&path).unwrap(), selected);
        assert!(super::super::selected_video_snapshot(&selected).is_err());
    }
    #[test]
    fn corrupt_committed_draft_does_not_hide_healthy_recovery() {
        let dir = tempfile::tempdir().unwrap();
        let mut healthy = Store::new(dir.path().join("healthy"));
        healthy.save(saved(), None).unwrap();
        fs::create_dir(dir.path().join("corrupt")).unwrap();
        fs::write(dir.path().join("corrupt/1.json"), b"broken").unwrap();
        fs::create_dir(dir.path().join("unpublished")).unwrap();
        let (drafts, errors) = discover(dir.path()).unwrap();
        assert_eq!(drafts.len(), 1);
        assert_eq!(errors.len(), 1);
        assert!(dir.path().join("corrupt/1.json").exists());
    }
}
