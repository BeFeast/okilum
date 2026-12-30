//! Shell-backed version line tests (`tests/reader.rs`, `mod version_info`) (#3241).
use ::core::prelude::v1::test;
use okilum_shell::reader_harness::{
    architecture_label, package, package_part, platform, report, report_with,
};
#[test]
fn report_is_one_line_with_every_part() {
    let arch = architecture_label();
    let line = report();
    assert!(!line.contains('\n'), "{line}");
    assert!(line.starts_with("Okilum "), "{line}");
    for part in [" (build ", " — ", " — source "] {
        assert!(line.contains(part), "{part}: {line}");
    }
    assert!(line.contains(arch), "{line}");
    assert!(platform().ends_with(arch));
}

/// Mac and Linux have no Velopack package version of their own (#1319).
#[test]
fn a_package_apart_from_the_build_is_named() {
    if !cfg!(windows) {
        assert_eq!(package(), None);
        assert_eq!(package_part(), "");
        let line = report_with(package().as_deref(), "Development");
        let build = env!("OKILUM_BUILD_VERSION");
        assert!(
            line.contains(&format!(" (build {build}, development) — ")),
            "{line}"
        );
    }
}
