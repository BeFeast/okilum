//! Startup repair of Okilum-owned Explorer and `okilum:` registrations (#3318).
//!
//! Velopack install and update hooks still write these keys. A moved install
//! tree, a hook that only logged a `reg.exe` failure, or a second Windows
//! account on a shared install never ran that hook. A normal start of a
//! confirmed install rewrites the same owned HKCU values for the current user.
//! Portable copies, loose executables and other packages are left untouched,
//! including any foreign values that share a key with Okilum.
#![cfg_attr(not(windows), allow(dead_code))]

use std::path::Path;

use crate::{folder_registration, link_registration, markdown_registration};

/// NuGet identity of the Windows installer. A tree with another id is not ours.
pub const PACKAGE_ID: &str = "BeFeast.Okilum";

/// `current/sq.version` larger than this is not a Velopack manifest.
const MANIFEST_LIMIT: u64 = 64 * 1024;

/// Whether this process may rewrite shell registration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartupRepair {
    /// Confirmed Velopack install of [`PACKAGE_ID`], and not a portable copy.
    Restore,
    /// Portable, uninstalled, foreign or incomplete. Issue no registry commands.
    Skip,
}

/// Facts read from the install root. Tests build this directly.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstallWitness {
    /// `<root>\Update.exe` exists and is a file.
    pub update_exe: bool,
    /// `<root>\.portable` exists and is a file (Velopack's portable marker).
    pub portable_marker: bool,
    /// Contents of `<root>\current\sq.version` when that file is small enough.
    pub manifest: Option<String>,
}

impl InstallWitness {
    pub fn absent() -> Self {
        Self {
            update_exe: false,
            portable_marker: false,
            manifest: None,
        }
    }
}

/// Velopack fast hooks exit after registration or removal. Debug mode returns
/// into `main` instead; uninstall must not be undone by a repair.
pub fn startup_restore_allowed<I, S>(args: I) -> bool
where
    I: IntoIterator<Item = S>,
    S: AsRef<std::ffi::OsStr>,
{
    let Some(first) = args.into_iter().next() else {
        return true;
    };
    // A non-UTF-8 argument is not a Velopack hook. `args()` would panic here.
    let Some(text) = first.as_ref().to_str() else {
        return true;
    };
    !matches!(
        text.to_ascii_lowercase().as_str(),
        "--veloapp-install" | "--veloapp-updated" | "--veloapp-obsolete" | "--veloapp-uninstall"
    )
}

/// `Restore` only for `<root>\current\<mainExe>` beside `Update.exe` and
/// `sq.version`, with no `.portable` marker.
pub fn startup_repair(executable: &Path, witness: &InstallWitness) -> StartupRepair {
    let parts = path_parts(executable);
    let (Some(file_name), Some(directory)) = (parts.last(), parts.iter().rev().nth(1)) else {
        return StartupRepair::Skip;
    };
    if !directory.eq_ignore_ascii_case("current") || witness.portable_marker || !witness.update_exe
    {
        return StartupRepair::Skip;
    }
    let Some(manifest) = witness.manifest.as_deref() else {
        return StartupRepair::Skip;
    };
    if !xml_text(manifest, "id").is_some_and(|id| id == PACKAGE_ID)
        || !xml_text(manifest, "mainExe").is_some_and(|main| main.eq_ignore_ascii_case(file_name))
    {
        return StartupRepair::Skip;
    }
    StartupRepair::Restore
}

/// Commands for one startup. Empty when [`startup_repair`] is [`StartupRepair::Skip`],
/// so a portable or uninstalled launch neither writes nor deletes keys.
pub fn commands_for_startup(executable: &Path, witness: &InstallWitness) -> Vec<Vec<String>> {
    if startup_repair(executable, witness) == StartupRepair::Restore {
        repair_commands(executable)
    } else {
        Vec::new()
    }
}

/// Owned HKCU writes for Open With, folder and file verbs, and `okilum:` links.
pub fn repair_commands(executable: &Path) -> Vec<Vec<String>> {
    let mut commands = markdown_registration::install_commands(executable);
    commands.extend(folder_registration::install_commands(executable));
    commands.extend(link_registration::install_commands(executable));
    commands
}

/// Read only `Update.exe`, `.portable` and `current\sq.version` next to an
/// executable that already lives in a `current` directory.
pub fn read_install_witness(executable: &Path) -> InstallWitness {
    let parts = path_parts(executable);
    if parts.len() < 2 || !parts[parts.len() - 2].eq_ignore_ascii_case("current") {
        return InstallWitness::absent();
    }
    let Some(current) = executable.parent() else {
        return InstallWitness::absent();
    };
    let Some(root) = current.parent() else {
        return InstallWitness::absent();
    };
    InstallWitness {
        update_exe: root.join("Update.exe").is_file(),
        portable_marker: root.join(".portable").is_file(),
        manifest: read_manifest(&current.join("sq.version")),
    }
}

fn read_manifest(path: &Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MANIFEST_LIMIT {
        return None;
    }
    std::fs::read_to_string(path).ok()
}

/// Split on both separators so Linux tests see a Windows install path the way
/// Windows `Path` does. Empty UNC prefixes are dropped.
fn path_parts(path: &Path) -> Vec<String> {
    path.to_string_lossy()
        .split(|character| character == '\\' || character == '/')
        .filter(|part| !part.is_empty())
        .map(str::to_owned)
        .collect()
}

fn xml_text<'a>(manifest: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = manifest.find(&open)? + open.len();
    let rest = manifest.get(start..)?;
    let end = rest.find(&close)?;
    let text = rest[..end].trim();
    if text.is_empty() || text.contains('<') || text.contains('>') {
        return None;
    }
    Some(text)
}

#[cfg(windows)]
fn registry(args: &[String]) {
    use std::os::windows::process::CommandExt;
    use std::process::Stdio;
    match std::process::Command::new("reg.exe")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW: also runs after every update.
        .status()
    {
        Ok(status) if status.success() => {}
        result => diagnostic_error!("Shell integration registration: {result:?}"),
    }
}

/// After Velopack's own startup returns. Fast hooks exit inside `VelopackApp::run`,
/// so this does not run in the install, update or uninstall hook process.
#[cfg(windows)]
pub fn restore_on_startup() {
    if !startup_restore_allowed(std::env::args_os().skip(1)) {
        return;
    }
    let Ok(executable) = std::env::current_exe() else {
        diagnostic_error!("Shell integration: current executable is unknown");
        return;
    };
    for args in commands_for_startup(&executable, &read_install_witness(&executable)) {
        registry(&args);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    const OLD: &str = r"C:\Program Files\Okilum\current\okilum.exe";
    const MOVED: &str = r"D:\Apps\Okilum\current\okilum.exe";

    fn manifest(id: &str, main_exe: &str) -> String {
        format!(
            "<package><metadata><id>{id}</id><version>0.1.1</version><mainExe>{main_exe}</mainExe></metadata></package>"
        )
    }

    fn installed(exe: &str) -> (PathBuf, InstallWitness) {
        (
            PathBuf::from(exe),
            InstallWitness {
                update_exe: true,
                portable_marker: false,
                manifest: Some(manifest(PACKAGE_ID, "okilum.exe")),
            },
        )
    }

    fn parse_add(command: &[String]) -> (String, String, String) {
        assert_eq!(command[0], "add", "{command:?}");
        let key = command[1].clone();
        let mut name = None;
        let mut data = None;
        let mut index = 2;
        while index < command.len() {
            match command[index].as_str() {
                "/ve" => {
                    name = Some(String::new());
                    index += 1;
                }
                "/v" => {
                    name = Some(command[index + 1].clone());
                    index += 2;
                }
                "/t" => {
                    assert_eq!(command[index + 1], "REG_SZ");
                    index += 2;
                }
                "/d" => {
                    data = Some(command[index + 1].clone());
                    index += 2;
                }
                "/f" => index += 1,
                other => panic!("unexpected reg argument {other} in {command:?}"),
            }
        }
        (key, name.expect("value"), data.expect("data"))
    }

    fn apply(
        registry: &mut BTreeMap<(String, String), String>,
        commands: &[Vec<String>],
        skip: Option<usize>,
    ) {
        for (index, command) in commands.iter().enumerate() {
            if Some(index) == skip {
                continue;
            }
            let (key, name, data) = parse_add(command);
            registry.insert((key, name), data);
        }
    }

    #[test]
    fn velopack_fast_hooks_do_not_repair_after_they_return() {
        assert!(startup_restore_allowed(std::iter::empty::<&str>()));
        assert!(startup_restore_allowed(["--vault", r"D:\Notes"]));
        assert!(startup_restore_allowed(["okilum://v/Notes/Plan.md"]));
        for hook in [
            "--veloapp-install",
            "--veloapp-updated",
            "--veloapp-obsolete",
            "--VELOAPP-UNINSTALL",
        ] {
            assert!(
                !startup_restore_allowed([hook, "0.1.1"]),
                "{hook} must not rewrite keys on the way back into main"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_argv_allows_restore_and_velopack_hooks_still_block_it() {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;

        let non_utf8 = OsString::from_vec(vec![0xff, 0xfe]);
        assert!(startup_restore_allowed([non_utf8]));
        assert!(!startup_restore_allowed([OsString::from(
            "--veloapp-install"
        )]));
        assert!(!startup_restore_allowed([OsString::from(
            "--VELOAPP-UNINSTALL"
        )]));
    }

    #[test]
    fn only_a_confirmed_install_is_restored() {
        let (exe, witness) = installed(OLD);
        assert_eq!(startup_repair(&exe, &witness), StartupRepair::Restore);

        let mut portable = witness.clone();
        portable.portable_marker = true;
        assert_eq!(startup_repair(&exe, &portable), StartupRepair::Skip);

        let mut no_helper = witness.clone();
        no_helper.update_exe = false;
        assert_eq!(startup_repair(&exe, &no_helper), StartupRepair::Skip);

        let mut no_manifest = witness.clone();
        no_manifest.manifest = None;
        assert_eq!(startup_repair(&exe, &no_manifest), StartupRepair::Skip);

        let mut foreign = witness.clone();
        foreign.manifest = Some(manifest("Other.App", "okilum.exe"));
        assert_eq!(startup_repair(&exe, &foreign), StartupRepair::Skip);

        let mut supervisor = witness.clone();
        supervisor.manifest = Some(manifest(PACKAGE_ID, "okilum-sync-supervisor.exe"));
        assert_eq!(startup_repair(&exe, &supervisor), StartupRepair::Skip);

        let loose = PathBuf::from(r"C:\Users\Dana\Desktop\okilum.exe");
        assert_eq!(startup_repair(&loose, &witness), StartupRepair::Skip);
        assert!(commands_for_startup(&loose, &witness).is_empty());
        assert!(commands_for_startup(&exe, &portable).is_empty());
    }

    #[test]
    fn moved_tree_and_second_account_rewrite_only_owned_hkcu_values() {
        let (old_exe, witness) = installed(OLD);
        let moved = PathBuf::from(MOVED);
        let stale = commands_for_startup(&old_exe, &witness);
        let repaired = commands_for_startup(&moved, &witness);
        assert_eq!(stale.len(), 18);
        assert_eq!(repaired.len(), 18);
        assert!(repaired.iter().all(|command| command[0] == "add"));
        assert!(repaired
            .iter()
            .all(|command| command[1].starts_with(r"HKCU\")));
        assert!(repaired
            .iter()
            .all(|command| !command.iter().any(|arg| arg.eq_ignore_ascii_case("delete"))));

        let mut registry = BTreeMap::new();
        registry.insert(
            (
                r"HKCU\Software\Classes\.md\OpenWithProgids".into(),
                "Some.Other.Editor".into(),
            ),
            String::new(),
        );
        registry.insert(
            (
                r"HKCU\Software\Classes\Directory\shell\Foreign.Verb".into(),
                String::new(),
            ),
            "Foreign".into(),
        );
        registry.insert(
            (r"HKLM\Software\Classes\okilum".into(), String::new()),
            "foreign hive".into(),
        );
        apply(&mut registry, &stale, None);
        assert!(registry.values().any(|data| data.contains(OLD)));
        apply(&mut registry, &repaired, None);
        let mut again = registry.clone();
        apply(&mut again, &repaired, None);
        assert_eq!(again, registry, "a second startup writes the same values");
        assert!(registry.values().all(|data| !data.contains(OLD)));
        assert!(registry.values().any(|data| data.contains(MOVED)));
        assert_eq!(
            registry.get(&(
                r"HKCU\Software\Classes\.md\OpenWithProgids".into(),
                "Some.Other.Editor".into()
            )),
            Some(&String::new())
        );
        assert_eq!(
            registry.get(&(
                r"HKCU\Software\Classes\Directory\shell\Foreign.Verb".into(),
                String::new()
            )),
            Some(&"Foreign".to_owned())
        );
        assert_eq!(
            registry.get(&(r"HKLM\Software\Classes\okilum".into(), String::new())),
            Some(&"foreign hive".to_owned())
        );
        let open_with: Vec<_> = repaired
            .iter()
            .filter(|command| command[1] == r"HKCU\Software\Classes\.md\OpenWithProgids")
            .collect();
        assert_eq!(open_with.len(), 1);
        assert!(open_with[0]
            .windows(2)
            .any(|pair| pair[0] == "/v" && pair[1] == "BeFeast.Okilum.Markdown"));
    }

    #[test]
    fn a_later_startup_fills_the_value_a_partial_reg_failure_skipped() {
        let (exe, witness) = installed(MOVED);
        let commands = commands_for_startup(&exe, &witness);
        let mut partial = BTreeMap::new();
        apply(&mut partial, &commands, Some(4));
        let mut complete = BTreeMap::new();
        apply(&mut complete, &commands, None);
        assert_ne!(partial, complete);
        apply(&mut partial, &commands, None);
        assert_eq!(partial, complete);
        assert!(complete.values().any(|data| data.contains(MOVED)));
    }

    #[test]
    fn witness_reads_only_a_current_directory_install() {
        let root =
            std::env::temp_dir().join(format!("okilum-shell-integration-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let current = root.join("current");
        std::fs::create_dir_all(&current).unwrap();
        let exe = current.join("okilum.exe");
        std::fs::write(&exe, b"").unwrap();
        std::fs::write(root.join("Update.exe"), b"").unwrap();
        std::fs::write(
            current.join("sq.version"),
            manifest(PACKAGE_ID, "okilum.exe"),
        )
        .unwrap();
        // A directory is not Velopack's file marker.
        std::fs::create_dir(root.join(".portable")).unwrap();
        let witness = read_install_witness(&exe);
        assert!(witness.update_exe);
        assert!(!witness.portable_marker);
        assert_eq!(startup_repair(&exe, &witness), StartupRepair::Restore);

        std::fs::remove_dir(root.join(".portable")).unwrap();
        std::fs::write(root.join(".portable"), b"").unwrap();
        let portable = read_install_witness(&exe);
        assert!(portable.portable_marker);
        assert!(commands_for_startup(&exe, &portable).is_empty());

        std::fs::remove_file(root.join(".portable")).unwrap();
        let huge = current.join("sq.version");
        std::fs::write(&huge, vec![b'x'; (MANIFEST_LIMIT as usize) + 1]).unwrap();
        assert!(read_install_witness(&exe).manifest.is_none());
        assert_eq!(
            startup_repair(&exe, &read_install_witness(&exe)),
            StartupRepair::Skip
        );

        let loose = root.join("okilum.exe");
        std::fs::write(&loose, b"").unwrap();
        assert_eq!(read_install_witness(&loose), InstallWitness::absent());
        let _ = std::fs::remove_dir_all(&root);
    }
}
