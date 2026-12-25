//! Okilum's authored draft fields and recovery of a selected video and images.
use super::{Submission, Video, MAX_IMAGE};
use anyhow::{ensure, Context, Result};
use oklabs_feedback_client::{Draft, Outbox};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};

#[derive(Clone, Serialize, Deserialize)]
pub struct Contents {
    pub text: String,
    pub feature: bool,
    pub include_log: bool,
    /// `None` only in drafts of older builds; `load` fills it in.
    #[serde(
        default,
        deserialize_with = "super::submission::optional",
        skip_serializing_if = "Option::is_none"
    )]
    pub submission: Option<Submission>,
    pub video: Option<Video>,
    /// Content-addressed `<sha256>.png` filenames for multi-image drafts (#3801).
    /// Empty for legacy v1 single-screenshot drafts (which fall back to `Draft::screenshot`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<String>,
}

pub type Saved = Draft<Contents>;
pub type Store = Outbox;

/// Failure while restoring one persisted image, retaining the corrupted
/// filename so the UI keeps the draft blocked until explicitly removed.
#[derive(Debug)]
pub struct ImageLoadError {
    pub filename: String,
    pub message: String,
}

fn valid_png_name(name: &str) -> bool {
    name.len() == 68
        && name.ends_with(".png")
        && name.as_bytes()[..64].iter().all(|b| b.is_ascii_hexdigit())
}

fn read_bounded_png(path: &Path) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(MAX_IMAGE as u64 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= MAX_IMAGE,
        "Feedback recovery image exceeds its limit."
    );
    Ok(bytes)
}

/// Publish all individual attached images content-addressed into `store.directory`
/// and save the draft revision (with `composed_screenshot` as `Draft::screenshot`).
pub fn save_with_images(
    store: &mut Store,
    saved: Saved,
    images: &[&[u8]],
    composed_screenshot: Option<&[u8]>,
    begin_send: bool,
) -> Result<()> {
    store.checkpoint(
        saved,
        composed_screenshot,
        begin_send,
        images,
        |contents, names| {
            contents.images = names;
        },
    )
}

/// Load all persisted images for a draft. Supports multi-image drafts via
/// `contents.images` and falls back to `saved.screenshot` for legacy drafts.
pub fn load_images(
    store: &Store,
    saved: &Saved,
) -> std::result::Result<Vec<Vec<u8>>, ImageLoadError> {
    if !saved.contents.images.is_empty() {
        let mut loaded = Vec::with_capacity(saved.contents.images.len());
        for name in &saved.contents.images {
            if !valid_png_name(name) {
                return Err(ImageLoadError {
                    filename: name.clone(),
                    message: "Invalid saved screenshot identity.".into(),
                });
            }
            let bytes =
                read_bounded_png(&store.directory.join(name)).map_err(|error| ImageLoadError {
                    filename: name.clone(),
                    message: error.to_string(),
                })?;
            if format!("{:x}.png", Sha256::digest(&bytes)) != *name {
                return Err(ImageLoadError {
                    filename: name.clone(),
                    message: "Saved Feedback screenshot changed; its files have been kept.".into(),
                });
            }
            loaded.push(bytes);
        }
        return Ok(loaded);
    }
    match store.screenshot(saved) {
        Ok(Some(bytes)) => Ok(vec![bytes]),
        Ok(None) => Ok(Vec::new()),
        Err(error) => Err(ImageLoadError {
            filename: saved.screenshot.clone().unwrap_or_default(),
            message: error.to_string(),
        }),
    }
}

fn restore_video(saved: &mut Saved) -> Result<()> {
    if let Some(video) = &mut saved.contents.video {
        video.mime = super::video_mime(&video.path)
            .context("Unsupported saved video type; its selection has been kept.")?;
    }
    Ok(())
}

pub fn load(directory: PathBuf) -> Result<(Store, Saved)> {
    let (store, mut saved) = Store::load(directory)?;
    restore_video(&mut saved)?;
    saved
        .contents
        .submission
        .get_or_insert_with(|| Submission::of_older_draft(&store.directory));
    Ok((store, saved))
}

pub fn discover(root: &Path) -> Result<oklabs_feedback_client::Discovered<Contents>> {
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
                submission: None,
                video: None,
                images: Vec::new(),
            },
            screenshot: None,
            status: "Sending: delivery may have happened. Check before retrying.".into(),
            sent: false,
            delivery: Default::default(),
        }
    }
    #[test]
    fn restart_keeps_the_id_and_what_the_first_attempt_sent() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("87a84a24-6a4a-48c8-b5ba-34352eea1ea8");
        let log = root.path().join("source.log");
        fs::write(&log, "original entry\n").unwrap();
        let read = |limit, pin: Option<&_>| super::super::read_log_selection(&log, limit, pin);
        let (text, pin) = read(64, None).unwrap();
        let mut draft = saved();
        let mut submission = Submission::new();
        submission.meta = Some(super::super::tests::meta());
        submission.log = Some(pin);
        let id = submission.report_id().unwrap();
        draft.contents.submission = Some(submission);
        Store::new(path.clone()).begin_send(draft, None).unwrap();
        assert!(!fs::read_to_string(path.join("1.json"))
            .unwrap()
            .contains("original entry"));
        fs::write(&log, "original entry\nadded after sending\n").unwrap();
        let recovered = load(path).unwrap().1.contents.submission.unwrap();
        assert!(recovered.report_id().unwrap() == id);
        assert_eq!(
            serde_json::to_string(&recovered.meta).unwrap(),
            serde_json::to_string(&Some(super::super::tests::meta())).unwrap()
        );
        let pin = recovered.log.as_ref();
        assert_eq!(read(64, pin).unwrap().0, text);
        // A new limit, a replaced or a truncated log: the current tail.
        assert_eq!(read(30, pin).unwrap().0, "added after sending");
        for current in ["other contents here", "short"] {
            fs::write(&log, current).unwrap();
            assert_eq!(read(64, pin).unwrap().0, current);
        }
    }
    #[test]
    fn a_draft_of_another_build_keeps_its_text_and_one_id() {
        let root = tempfile::tempdir().unwrap();
        let name = "87a84a24-6a4a-48c8-b5ba-34352eea1ea8";
        let path = root.path().join(name);
        Store::new(path.clone()).begin_send(saved(), None).unwrap();
        let file = path.join("1.json");
        let mut json: serde_json::Value =
            serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        assert!(
            json.get("submission").is_none(),
            "as an older build saves it"
        );
        let id = |path: &Path| {
            let saved = load(path.to_owned()).unwrap().1;
            assert_eq!(saved.contents.text, super::tests::saved().contents.text);
            saved.contents.submission.unwrap().report_id().unwrap()
        };
        let folder = oklabs_feedback_client::ReportId::parse(name).unwrap();
        assert!(id(&path) == folder);
        let own = "0f4cf1a5-8a5e-4c0e-9d0a-5f0a4a6c2f11";
        json["submission"] = serde_json::json!({"id": own, "log": 7, "meta": {"later": true}});
        fs::write(&file, json.to_string()).unwrap();
        assert!(id(&path) == oklabs_feedback_client::ReportId::parse(own).unwrap());
        // A UUID that is not random (version 1) could never be sent.
        let version_1 = "0f4cf1a5-8a5e-1c0e-9d0a-5f0a4a6c2f11";
        for unreadable in ["unreadable".into(), serde_json::json!({"id": version_1})] {
            json["submission"] = unreadable;
            fs::write(&file, json.to_string()).unwrap();
            assert!(id(&path) == folder);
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
    #[test]
    fn multi_image_draft_roundtrip_and_corrupt_image_detection() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("multi-draft");
        let mut store = Store::new(path.clone());
        let img1 = b"first-image-bytes".as_slice();
        let img2 = b"second-image-bytes".as_slice();
        let img3 = b"third-image-bytes".as_slice();
        let composed = b"composed-grid-bytes".as_slice();
        save_with_images(
            &mut store,
            saved(),
            &[img1, img2, img3],
            Some(composed),
            false,
        )
        .unwrap();

        let (reopened, recovered) = load(path.clone()).unwrap();
        assert_eq!(recovered.contents.images.len(), 3);
        let loaded = load_images(&reopened, &recovered).unwrap();
        assert_eq!(loaded, vec![img1.to_vec(), img2.to_vec(), img3.to_vec()]);
        assert_eq!(reopened.screenshot(&recovered).unwrap().unwrap(), composed);

        // Tampering with one of the saved images fails cleanly with its identity.
        let second_name = recovered.contents.images[1].clone();
        fs::write(reopened.directory.join(&second_name), b"tampered").unwrap();
        let err = load_images(&reopened, &recovered).unwrap_err();
        assert_eq!(err.filename, second_name);
    }

    #[test]
    fn checkpoint_prunes_only_superseded_images_and_revisions() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("feedback-drafts/draft");
        let mut store = Store::new(path.clone());
        for n in 1..=4u8 {
            save_with_images(
                &mut store,
                saved(),
                &[&[n], b"shared"],
                Some(&[n, n]),
                false,
            )
            .unwrap();
        }
        assert!(!path.join("1.json").exists());
        assert!(!path.join("2.json").exists());
        for n in 3..=4u8 {
            let revision: Saved =
                serde_json::from_slice(&fs::read(path.join(format!("{n}.json"))).unwrap()).unwrap();
            assert_eq!(
                load_images(&store, &revision).unwrap(),
                [vec![n], b"shared".to_vec()]
            );
            assert_eq!(store.screenshot(&revision).unwrap().unwrap(), vec![n, n]);
        }
        assert_eq!(fs::read_dir(&path).unwrap().count(), 7); // 2 revisions + 5 images
        fs::write(path.join("3.json"), b"broken").unwrap();
        save_with_images(&mut store, saved(), &[], None, false).unwrap();
        assert_eq!(fs::read(path.join("3.json")).unwrap(), b"broken");
        assert_eq!(fs::read_dir(&path).unwrap().count(), 8);
    }

    #[cfg(unix)]
    #[test]
    fn unreadable_directory_does_not_abort_recovery() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let inaccessible = dir.path().join("inaccessible");
        fs::create_dir(&inaccessible).unwrap();
        Store::new(dir.path().join("healthy"))
            .save(saved(), None)
            .unwrap();
        fs::set_permissions(&inaccessible, fs::Permissions::from_mode(0o000)).unwrap();
        let denied = fs::read_dir(&inaccessible).is_err();
        let result = discover(dir.path());
        fs::set_permissions(&inaccessible, fs::Permissions::from_mode(0o700)).unwrap();
        let (drafts, errors) = result.unwrap();
        assert_eq!(drafts.len(), 1);
        // Privileged test runners can traverse mode 000 directories.
        assert_eq!(errors.len(), usize::from(denied));
    }
}
