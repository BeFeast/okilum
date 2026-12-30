use okilum_shell::reader_open_fixture::*;
use std::path::{Path, PathBuf};

#[test]
fn gui_flags_still_parse_as_a_launch() {
    let parsed = parse_args(
        ["--vault", "/notes", "--query", "fox", "--jump"].map(std::ffi::OsString::from),
        Opts::default(),
    );
    let Ok(Command::Launch(opts)) = parsed else {
        panic!("expected a launch");
    };
    assert_eq!(opts.vault.as_deref(), Some(Path::new("/notes")));
    assert_eq!(opts.query.as_deref(), Some("fox"));
    assert!(opts.jump);
}

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!("okilum-open-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(p.join("notes space")).unwrap();
        std::fs::write(
            p.join("notes space/Заметка.md"),
            "# Landing\n\n[sibling](same.md)\n",
        )
        .unwrap();
        std::fs::write(p.join("notes space/same.md"), "sibling").unwrap();
        std::fs::write(p.join("same.md"), "root collision").unwrap();
        Self(p)
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
/// #1129: a second vault opened in an isolated instance (QA, a portable copy) must not go to
/// the user's shared cache, whose retention would evict the user's own Reader caches.
#[test]
fn an_isolated_instance_keeps_every_vault_cache_and_its_retention_to_itself() {
    use okilum_shell_platform::reader_cache::Lease;
    let temp = tempfile::tempdir().unwrap();
    let state = temp.path().join("qa-state");
    let shared = temp.path().join("user-cache");
    let vault = |name: &str| {
        let root = temp.path().join(name);
        std::fs::create_dir_all(&root).unwrap();
        root
    };
    let intent = |root: &Path| OpenIntent {
        root: root.to_path_buf(),
        single_file: false,
        note: None,
        created_note: false,
    };

    // Not isolated: the OS cache (positive control that the two scopes differ).
    let os_base = cache_base_with(None).unwrap();
    assert!(!os_base.starts_with(&state));
    // Isolated: every vault, whichever window opens it, resolves under the state directory.
    let isolated = cache_base_with(Some(state.clone())).unwrap();
    assert_eq!(isolated, state.join("cache"));
    let (a, b) = (vault("vault-a"), vault("vault-b"));
    for root in [&a, &b] {
        let path = intent(root).cache_path(&isolated);
        assert!(
            path.starts_with(state.join("cache/okilum/reader")),
            "{path:?}"
        );
        assert_ne!(path, intent(root).cache_path(&os_base));
    }

    // Retention orders caches by the modification time of their `.usage/<hash>.opened`
    // marker. Set explicit times instead of waiting for the clock to tick: how far apart two
    // writes land depends on the filesystem's timestamp granularity and on how loaded the
    // machine is, and a test that relies on it fails now and then (#1171).
    let opened_at = |path: &Path, seconds: u64| {
        let name = path.file_name().unwrap().to_str().unwrap().to_owned();
        let marker = path
            .parent()
            .unwrap()
            .join(".usage")
            .join(format!("{name}.opened"));
        std::fs::OpenOptions::new()
            .write(true)
            .open(marker)
            .unwrap()
            .set_modified(
                std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(seconds),
            )
            .unwrap();
    };
    // The user's own Reader holds three registered vault caches in the shared base.
    let mut theirs = Vec::new();
    for n in 0..3u64 {
        let root = vault(&format!("theirs-{n}"));
        let path = intent(&root).cache_path(&shared);
        let lease = Lease::acquire(path.clone(), &root).unwrap();
        lease.mark_published().unwrap();
        opened_at(&path, 1_000 + n);
        std::fs::write(path.join("reader-startup.json"), "derived cache").unwrap();
        theirs.push(path);
    }
    // The isolated instance opens four vaults, the first the least recently opened;
    // retention (three kept) must evict exactly that one, among its own caches.
    let mut evicted = Vec::new();
    let mut mine = Vec::new();
    for n in 0..4u64 {
        let root = vault(&format!("mine-{n}"));
        let path = intent(&root).cache_path(&isolated);
        let lease = Lease::acquire(path.clone(), &root).unwrap();
        lease.mark_published().unwrap();
        opened_at(&path, 2_000 + n);
        evicted.extend(lease.prune().unwrap().removed);
        mine.push(path);
    }
    assert_eq!(
        evicted,
        [mine[0].clone()],
        "positive control: retention ran, and evicted the oldest of its own caches"
    );
    assert!(evicted[0].starts_with(state.join("cache")), "{evicted:?}");
    for path in theirs {
        assert!(
            path.join("reader-startup.json").is_file(),
            "the user's cache {path:?} is untouched"
        );
    }
}

#[test]
fn exact_file_and_root_precedence_do_not_select_namesake() {
    let f = Fixture::new();
    let file = f.0.join("notes space/Заметка.md");
    let before = std::fs::read(&file).unwrap();
    let alone = OpenIntent::validate(&file, None, None).unwrap();
    // Validation resolves temporary directory aliases before choosing the root.
    assert_eq!(alone.root, f.0.join("notes space").canonicalize().unwrap());
    assert_eq!(alone.note.as_deref(), Some("Заметка.md"));
    std::fs::create_dir(f.0.join(".obsidian")).unwrap();
    let hinted = OpenIntent::validate(&file, None, None).unwrap();
    assert_eq!(hinted, alone);
    assert!(hinted.single_file);
    let explicit = OpenIntent::validate(&file, Some(&alone.root), Some(&f.0)).unwrap();
    assert!(!explicit.single_file);
    assert_eq!(explicit.root, alone.root);
    assert_eq!(
        OpenIntent::validate(&file, None, Some(&alone.root)).unwrap(),
        explicit
    );
    assert_eq!(std::fs::read(file).unwrap(), before);
    assert!(!f.0.join(".okilum-index").exists());
    assert!(!hinted
        .cache_path(&std::env::temp_dir().join("cache"))
        .starts_with(f.0.canonicalize().unwrap()));
}
#[test]
fn refusals_have_successful_exact_open_positive_control() {
    let f = Fixture::new();
    let file = f.0.join("same.md");
    assert_eq!(
        OpenIntent::validate(&file, Some(&f.0), None)
            .unwrap()
            .note
            .as_deref(),
        Some("same.md")
    );
    assert!(
        OpenIntent::validate(&file, Some(&f.0.join("notes space")), None)
            .unwrap_err()
            .to_string()
            .contains("outside")
    );
    assert!(OpenIntent::validate(&f.0.join("absent.md"), None, None).is_err());
    std::fs::write(f.0.join("other.txt"), "text").unwrap();
    assert!(OpenIntent::validate(&f.0.join("other.txt"), None, None).is_ok());
    std::fs::write(f.0.join("other.bin"), "text").unwrap();
    assert!(OpenIntent::validate(&f.0.join("other.bin"), None, None).is_err());
    assert!(OpenIntent::validate(&f.0.join("notes space"), Some(&f.0), None).is_err());
    // The temporary directory may use a different spelling than the opener.
    assert_eq!(
        OpenIntent::validate(&f.0, None, None).unwrap().root,
        f.0.canonicalize().unwrap()
    );
}
#[test]
fn damaged_text_documents_open_but_unsupported_files_stay_rejected() {
    let f = Fixture::new();
    let names = ["service.log", "events.JSONL", "events.ndjson", "app.logfmt"];
    for name in names {
        // Logs and damaged Markdown both admit a read-only display.
        std::fs::write(f.0.join(name), b"{\"level\":\"info\"}\n\xff\xfe\n").unwrap();
        let intent = OpenIntent::validate(&f.0.join(name), None, None).unwrap();
        assert!(intent.single_file, "{name}");
        assert_eq!(intent.note.as_deref(), Some(name));
        assert_eq!(intent.root, f.0.canonicalize().unwrap());
    }
    std::fs::write(f.0.join("binary.md"), b"\xff\xfe").unwrap();
    assert_eq!(
        OpenIntent::validate(&f.0.join("binary.md"), None, None)
            .unwrap()
            .note
            .as_deref(),
        Some("binary.md")
    );
    assert_eq!(std::fs::read(f.0.join("binary.md")).unwrap(), [0xff, 0xfe]);
    // Code files open directly since #998; other kinds stay rejected.
    std::fs::write(f.0.join("data.json"), b"{}").unwrap();
    assert!(
        OpenIntent::validate(&f.0.join("data.json"), None, None)
            .unwrap()
            .single_file
    );
    std::fs::write(f.0.join("archive.zip"), b"PK").unwrap();
    assert!(OpenIntent::validate(&f.0.join("archive.zip"), None, None)
        .unwrap_err()
        .to_string()
        .contains("code or log file"));
    assert!(OpenIntent::validate(&f.0.join("absent.log"), None, None).is_err());
}
#[test]
fn any_file_opens_inside_an_explicit_vault() {
    // `--vault <v> --note x.zip` opens like a click in the file tree (#1080).
    let f = Fixture::new();
    for name in ["archive.zip", "scan.pdf", "photo.png"] {
        std::fs::write(f.0.join(name), b"PK").unwrap();
        let intent = OpenIntent::validate(&f.0.join(name), Some(&f.0), None).unwrap();
        assert!(!intent.single_file, "{name}");
        assert_eq!(intent.note.as_deref(), Some(name));
    }
    assert!(OpenIntent::validate(&f.0.join("absent.zip"), Some(&f.0), None).is_err());
}
