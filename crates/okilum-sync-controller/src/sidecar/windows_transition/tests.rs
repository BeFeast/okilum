use super::*;
use std::collections::BTreeMap;

const OLD_PUBLISHER: &str = "CN=Old Publisher,O=Old,C=IL";
const NEW_PUBLISHER: &str = "CN=New Publisher,O=New,C=IL";
const OLD_ISSUERS: [&str; 2] = ["CN=Old Issuing CA,C=PL", "CN=Old Root CA,C=PL"];
const NEW_ISSUERS: [&str; 2] = ["CN=New Issuing CA,C=US", "CN=New Root CA,C=US"];

fn signer(subject: &str, issuers: &[&str]) -> Signer {
    Signer::new(
        subject.into(),
        issuers.iter().map(|name| name.to_string()).collect(),
    )
    .unwrap()
}
fn chain(subject: &str, issuers: &[&str]) -> Vec<String> {
    std::iter::once(subject)
        .chain(issuers.iter().copied())
        .map(String::from)
        .collect()
}

/// (a) The incoming app authenticates the outgoing helper only inside an
/// explicitly configured transition; the incoming helper always verifies.
#[test]
fn transition_signers_accept_the_outgoing_helper_only_when_configured() -> Result<()> {
    let old_helper = chain(OLD_PUBLISHER, &OLD_ISSUERS);
    let new_helper = chain(NEW_PUBLISHER, &NEW_ISSUERS);
    // Control: the incoming build alone rejects the outgoing helper (the bug).
    let single = Signers::new(signer(NEW_PUBLISHER, &NEW_ISSUERS), None)?;
    assert!(single.accepts(&new_helper));
    assert!(!single.accepts(&old_helper));

    let incoming = Signers::new(
        signer(NEW_PUBLISHER, &NEW_ISSUERS),
        Some(signer(OLD_PUBLISHER, &OLD_ISSUERS)),
    )?;
    assert!(incoming.accepts(&new_helper));
    assert!(incoming.accepts(&old_helper));
    // The outgoing release, configured with the incoming side, accepts the
    // incoming app as a Stop client.
    let outgoing = Signers::new(
        signer(OLD_PUBLISHER, &OLD_ISSUERS),
        Some(signer(NEW_PUBLISHER, &NEW_ISSUERS)),
    )?;
    assert!(outgoing.accepts(&new_helper) && outgoing.accepts(&old_helper));
    // Issuer-chain transition with the same publisher name.
    let reissued = Signers::new(
        signer(NEW_PUBLISHER, &NEW_ISSUERS),
        Some(signer(NEW_PUBLISHER, &OLD_ISSUERS)),
    )?;
    assert!(reissued.accepts(&chain(NEW_PUBLISHER, &OLD_ISSUERS)));
    assert!(!reissued.accepts(&old_helper));
    Ok(())
}

/// (c) No mixed chain, foreign publisher or truncated chain passes either side.
#[test]
fn transition_signers_fail_closed_for_every_other_chain() -> Result<()> {
    let signers = Signers::new(
        signer(NEW_PUBLISHER, &NEW_ISSUERS),
        Some(signer(OLD_PUBLISHER, &OLD_ISSUERS)),
    )?;
    for actual in [
        chain(OLD_PUBLISHER, &NEW_ISSUERS),
        chain(NEW_PUBLISHER, &OLD_ISSUERS),
        chain("CN=Other Publisher", &NEW_ISSUERS),
        chain(OLD_PUBLISHER, &OLD_ISSUERS[..1]),
        chain(NEW_PUBLISHER, &[NEW_ISSUERS[1], NEW_ISSUERS[0]]),
        vec![],
    ] {
        assert!(!signers.accepts(&actual), "{actual:?} must be rejected");
    }
    assert!(Signers::new(
        signer(NEW_PUBLISHER, &NEW_ISSUERS),
        Some(signer(NEW_PUBLISHER, &NEW_ISSUERS))
    )
    .is_err());
    assert!(Signer::new(String::new(), vec!["CN=CA".into()]).is_err());
    assert!(Signer::new(NEW_PUBLISHER.into(), vec![]).is_err());
    Ok(())
}

#[test]
fn transition_config_needs_both_halves() -> Result<()> {
    assert_eq!(transition_config(None, None)?, None);
    assert_eq!(transition_config(Some(""), Some(" "))?, None);
    assert_eq!(
        transition_config(Some(OLD_PUBLISHER), Some("[\"CN=CA\"]"))?,
        Some((OLD_PUBLISHER, "[\"CN=CA\"]"))
    );
    assert!(transition_config(Some(OLD_PUBLISHER), None).is_err());
    assert!(transition_config(Some(OLD_PUBLISHER), Some("")).is_err());
    assert!(transition_config(None, Some("[\"CN=CA\"]")).is_err());
    Ok(())
}

fn hash16() -> String {
    "ab".repeat(32)
}

fn prepared_state() -> Result<(tempfile::TempDir, PathBuf, Selection)> {
    let temporary = tempfile::tempdir()?;
    let state = temporary.path().join("state");
    let version = format!("v2.1.6-{}", &hash16()[..16]);
    let runtime = state.join("runtime").join(&version).join("syncthing.exe");
    std::fs::create_dir_all(runtime.parent().unwrap())?;
    std::fs::write(&runtime, b"retained runtime")?;
    std::fs::create_dir_all(state.join("config"))?;
    for (name, bytes) in [
        ("config.xml", &b"<configuration/>"[..]),
        ("cert.pem", b"cert"),
        ("key.pem", b"key"),
    ] {
        std::fs::write(state.join("config").join(name), bytes)?;
    }
    let selection = Selection::new(&version, &hash16(), &runtime)?;
    Ok((temporary, state, selection))
}

fn tree(root: &Path) -> Result<BTreeMap<PathBuf, Option<Vec<u8>>>> {
    let mut entries = BTreeMap::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        for entry in std::fs::read_dir(&directory)? {
            let path = entry?.path();
            if path.is_dir() {
                entries.insert(path.clone(), None);
                pending.push(path);
            } else {
                entries.insert(path.clone(), Some(std::fs::read(&path)?));
            }
        }
    }
    Ok(entries)
}

/// (b, d) After a bundled runtime version change, preparation reads the
/// retained runtime through its selection receipt, so the launch reference,
/// device identity and configuration stay bound to the same files. The old
/// code recomputed `runtime/<new CLIENT_VERSION>-<old digest>` and failed.
#[test]
fn retained_runtime_is_read_through_its_receipt_after_a_runtime_version_change() -> Result<()> {
    let (_temporary, state, selection) = prepared_state()?;
    let before = tree(&state)?;
    let recomputed = state
        .join("runtime")
        .join(format!("v2.2.0-{}", &hash16()[..16]))
        .join("syncthing.exe");
    for ready in [true, false] {
        let source = runtime_source(&state, ready, &hash16(), Some(&selection), "v2.2.0")?;
        assert_eq!(
            source,
            RuntimeSource::Receipt {
                version: selection.version().into(),
                executable: selection.resolve(&state)?,
            }
        );
        assert_ne!(source.executable(), recomputed);
        assert_eq!(source.version(), format!("v2.1.6-{}", &hash16()[..16]));
    }
    assert_eq!(before, tree(&state)?, "identity, config or runtime changed");
    // Not yet selected: stage the bundled runtime under the current version.
    assert_eq!(
        runtime_source(&state, false, &hash16(), None, "v2.2.0")?,
        RuntimeSource::Stage {
            version: format!("v2.2.0-{}", &hash16()[..16]),
            executable: recomputed,
        }
    );
    Ok(())
}

/// (c) A missing, mismatched or misplaced receipt is recovery, not a guess.
#[test]
fn runtime_receipt_mismatch_fails_closed() -> Result<()> {
    let (temporary, state, selection) = prepared_state()?;
    let other = "cd".repeat(32);
    assert!(runtime_source(&state, true, &other, Some(&selection), "v2.1.6").is_err());
    assert!(runtime_source(&state, false, &other, Some(&selection), "v2.1.6").is_err());
    assert!(runtime_source(&state, true, &hash16(), None, "v2.1.6").is_err());
    assert!(runtime_source(&state, true, "not-a-digest", Some(&selection), "v2.1.6").is_err());
    let outside = Selection::new(
        selection.version(),
        &hash16(),
        &temporary.path().join("syncthing.exe"),
    )?;
    assert!(runtime_source(&state, true, &hash16(), Some(&outside), "v2.1.6").is_err());
    let nested = Selection::new(
        selection.version(),
        &hash16(),
        &state
            .join("runtime")
            .join(selection.version())
            .join("nested")
            .join("syncthing.exe"),
    )?;
    assert!(runtime_source(&state, true, &hash16(), Some(&nested), "v2.1.6").is_err());
    let renamed = Selection::new(
        selection.version(),
        &hash16(),
        &state
            .join("runtime")
            .join(selection.version())
            .join("okilum.exe"),
    )?;
    assert!(runtime_source(&state, true, &hash16(), Some(&renamed), "v2.1.6").is_err());
    Ok(())
}

/// Minimal x64 PE with an Authenticode table at `body_size`.
fn image(body_size: usize, fill: u8) -> Vec<u8> {
    let certificate_size = 64;
    let mut bytes = vec![fill; body_size + certificate_size];
    bytes[..2].copy_from_slice(b"MZ");
    let pe = 0x80;
    bytes[0x3c..0x40].copy_from_slice(&(pe as u32).to_le_bytes());
    bytes[pe..pe + 4].copy_from_slice(b"PE\0\0");
    bytes[pe + 4..pe + 6].copy_from_slice(&0x8664u16.to_le_bytes());
    bytes[pe + 20..pe + 22].copy_from_slice(&240u16.to_le_bytes());
    let optional = pe + 24;
    bytes[optional..optional + 2].copy_from_slice(&0x20bu16.to_le_bytes());
    bytes[optional + 64..optional + 68].copy_from_slice(&[1, 2, 3, 4]);
    bytes[optional + 144..optional + 148].copy_from_slice(&(body_size as u32).to_le_bytes());
    bytes[optional + 148..optional + 152].copy_from_slice(&(certificate_size as u32).to_le_bytes());
    bytes
}
fn pin(version: &'static str, bytes: &[u8], body_size: usize) -> RuntimePin {
    let mut body = bytes[..body_size].to_vec();
    let optional = 0x80 + 24;
    body[optional + 64..optional + 68].fill(0);
    body[optional + 144..optional + 152].fill(0);
    RuntimePin {
        version,
        body_size,
        body_hash: Box::leak(format!("{:x}", Sha256::digest(&body)).into_boxed_str()),
    }
}

/// (b, c) After a runtime bump the outgoing body pin still verifies the
/// retained runtime; any other body or layout is refused.
#[test]
fn runtime_pins_accept_the_outgoing_body_only_as_a_listed_transition() -> Result<()> {
    let old = image(4096, 0x11);
    let new = image(8192, 0x22);
    let old_pin = pin("v2.1.6", &old, 4096);
    let new_pin = pin("v2.2.0", &new, 8192);
    let (matched, packaged) = pinned_runtime(new.clone(), &[new_pin])?;
    assert_eq!(matched, new_pin);
    assert_eq!(packaged, format!("{:x}", Sha256::digest(&new)));
    // Control: the incoming pin alone rejects the retained runtime (the bug).
    assert!(pinned_runtime(old.clone(), &[new_pin]).is_err());
    let (matched, packaged) = pinned_runtime(old.clone(), &[new_pin, old_pin])?;
    assert_eq!(matched, old_pin);
    // The packaged digest is what the selection receipt recorded.
    assert_eq!(packaged, format!("{:x}", Sha256::digest(&old)));
    // Re-signing changes neither checksum nor certificate bytes' pin.
    let mut resigned = old.clone();
    let tail = resigned.len() - 1;
    resigned[tail] ^= 0xff;
    resigned[0x80 + 24 + 64] ^= 0xff;
    assert_eq!(pinned_runtime(resigned, &[new_pin, old_pin])?.0, old_pin);
    // Tampered body, wrong layout, foreign image: refused under both pins.
    let mut tampered = old.clone();
    tampered[2048] ^= 1;
    assert!(pinned_runtime(tampered, &[new_pin, old_pin]).is_err());
    let mut layout = old.clone();
    layout.push(0);
    assert!(pinned_runtime(layout, &[new_pin, old_pin]).is_err());
    let mut foreign = old;
    foreign[0] = b'X';
    assert!(pinned_runtime(foreign, &[new_pin, old_pin]).is_err());
    assert!(pinned_runtime(image(6000, 0x33), &[new_pin, old_pin]).is_err());
    Ok(())
}

/// Review r1: PE FileAlignment padding lets two releases share a body size.
/// The retained runtime must match its own (size, hash) pin even when a newer
/// pin with the same size is listed first.
#[test]
fn runtime_pins_sharing_a_body_size_match_on_the_body_hash() -> Result<()> {
    let old = image(4096, 0x11);
    let new = image(4096, 0x22);
    let old_pin = pin("v2.1.6", &old, 4096);
    let new_pin = pin("v2.2.0", &new, 4096);
    assert_ne!(old_pin.body_hash, new_pin.body_hash);
    assert_eq!(pinned_runtime(old.clone(), &[new_pin, old_pin])?.0, old_pin);
    assert_eq!(pinned_runtime(new.clone(), &[new_pin, old_pin])?.0, new_pin);
    assert!(pinned_runtime(old.clone(), &[new_pin]).is_err());
    let mut tampered = old;
    tampered[2048] ^= 1;
    assert!(pinned_runtime(tampered, &[new_pin, old_pin]).is_err());
    Ok(())
}

#[test]
fn bundled_runtime_pin_is_the_client_version() {
    assert_eq!(RUNTIME_PINS[0].version, crate::daemon::CLIENT_VERSION);
    assert_eq!(smallest_runtime_body(RUNTIME_PINS), 27_432_960);
    let mut versions: Vec<_> = RUNTIME_PINS.iter().map(|pin| pin.version).collect();
    versions.sort_unstable();
    versions.dedup();
    assert_eq!(versions.len(), RUNTIME_PINS.len());
}
