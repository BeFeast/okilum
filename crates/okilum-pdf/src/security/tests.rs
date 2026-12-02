use super::*;
use crate::fixture::assert_readable_everywhere;
use crate::spikes::encrypted_matrix;
use std::fs;

#[test]
fn unlock_matrix_publishes_unencrypted_copies_with_the_same_ink() {
    let files = encrypted_matrix();
    let root = fs::canonicalize(files.path()).unwrap();
    let user = SecretString::from("user123");
    let owner = SecretString::from("owner123");
    for variant in ['a', 'b', 'c', 'd', 'e', 'f'] {
        let path = root.join(format!("{variant}.pdf"));
        let bytes = fs::read(&path).unwrap();
        let password = if variant == 'b' { &owner } else { &user };

        let mut decrypted = lopdf::Document::load_mem_with_options(
            &bytes,
            lopdf::LoadOptions::with_password(password.expose_secret()),
        )
        .unwrap_or_else(|error| panic!("{variant}: lopdf decrypt: {error}"));
        assert!(
            decrypted.was_encrypted(),
            "{variant}: lopdf did not decrypt the source"
        );
        let mut reference = Vec::new();
        decrypted.save_to(&mut reference).unwrap();
        let before = assert_readable_everywhere(&reference);

        let result = save_unlocked_copy(&path, &bytes, Some(password))
            .unwrap_or_else(|error| panic!("{variant}: {error}"));
        assert_eq!(result.path, root.join(format!("{variant} (unlocked).pdf")));
        assert!(result.displaced_backup.is_none());
        let saved = fs::read(&result.path).unwrap();
        let parsed = lopdf::Document::load_mem(&saved).unwrap();
        assert!(!parsed.trailer.has(b"Encrypt") && !parsed.was_encrypted());
        assert_eq!(assert_readable_everywhere(&saved), before, "{variant}");
        assert_eq!(
            PdfDocument::open(saved, None)
                .unwrap()
                .find_on_page(0, "sample", 10)
                .len(),
            1,
            "{variant}"
        );
        assert_eq!(
            fs::read(path).unwrap(),
            bytes,
            "{variant}: original changed"
        );
    }
}

#[test]
fn unlock_rejected_credentials_write_nothing() {
    let files = encrypted_matrix();
    let root = fs::canonicalize(files.path()).unwrap();
    let wrong = SecretString::from("wrong");
    let empty = SecretString::from("");
    let entries = fs::read_dir(&root).unwrap().count();
    let a = root.join("a.pdf");
    let encrypted = fs::read(&a).unwrap();
    assert!(matches!(
        save_unlocked_copy(&a, &encrypted, Some(&wrong)),
        Err(UnlockError::Open(OpenError::WrongPassword))
    ));
    assert!(matches!(
        save_unlocked_copy(&a, &encrypted, None),
        Err(UnlockError::Open(OpenError::NeedsPassword))
    ));

    let b = root.join("b.pdf");
    let restricted = fs::read(&b).unwrap();
    for password in [None, Some(&empty)] {
        assert!(matches!(
            save_unlocked_copy(&b, &restricted, password),
            Err(UnlockError::OwnerPasswordRequired)
        ));
    }
    assert!(matches!(
        save_unlocked_copy(&b, &restricted, Some(&wrong)),
        Err(UnlockError::Open(OpenError::WrongPassword))
    ));
    assert_eq!(fs::read_dir(&root).unwrap().count(), entries);
    assert_eq!(fs::read(a).unwrap(), encrypted);
    assert_eq!(fs::read(b).unwrap(), restricted);
}

#[test]
fn unlock_collision_keeps_the_existing_copy() {
    let files = encrypted_matrix();
    let root = fs::canonicalize(files.path()).unwrap();
    let source = root.join("a.pdf");
    let occupied = root.join("a (unlocked).pdf");
    fs::write(&occupied, b"existing").unwrap();
    let bytes = fs::read(&source).unwrap();
    let password = SecretString::from("user123");
    let result = save_unlocked_copy(&source, &bytes, Some(&password)).unwrap();
    assert_eq!(result.path, root.join("a (unlocked) 2.pdf"));
    assert_eq!(fs::read(occupied).unwrap(), b"existing");
    assert_eq!(fs::read(source).unwrap(), bytes);
}

#[test]
fn confirmed_unlock_never_publishes_under_an_unconfirmed_name() {
    let files = encrypted_matrix();
    let root = fs::canonicalize(files.path()).unwrap();
    let source = root.join("a.pdf");
    let bytes = fs::read(&source).unwrap();
    let password = SecretString::from("user123");
    let preview = OutputTarget::tagged_next_to(&source, "unlocked").unwrap();
    let confirmed = preview.preview_path(&source).unwrap();
    let filename = confirmed.file_name().unwrap().to_str().unwrap();

    fs::write(&confirmed, b"racing creator").unwrap();
    assert!(save_unlocked_copy_at(&source, filename, &bytes, Some(&password)).is_err());
    assert_eq!(fs::read(&confirmed).unwrap(), b"racing creator");
    let next = root.join("a (unlocked) 2.pdf");
    assert!(!next.exists());

    assert_eq!(preview.preview_path(&source).unwrap(), next);
    let filename = next.file_name().unwrap().to_str().unwrap();
    let saved = save_unlocked_copy_at(&source, filename, &bytes, Some(&password)).unwrap();
    assert_eq!(saved.path, next);
    assert!(PdfDocument::open(fs::read(next).unwrap(), None)
        .unwrap()
        .encryption()
        .is_none());
    assert_eq!(fs::read(source).unwrap(), bytes);
}
