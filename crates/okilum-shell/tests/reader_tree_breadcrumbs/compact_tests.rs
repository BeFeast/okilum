//! Moved from `okilum-shell/src/reader_tree_breadcrumbs.rs` (#3241).
use ::core::prelude::v1::test;
use okilum_shell_kit::reader_tree_breadcrumbs::compact;

#[test]
fn narrow_breadcrumbs_keep_both_ends_and_every_middle_destination() {
    let (visible, hidden) = compact(&[60., 60., 60., 60., 60.], 220.);
    assert_eq!(visible, [0, 4]);
    assert_eq!(hidden, [1, 2, 3]);
    let (visible, hidden) = compact(&[60.; 5], 500.);
    assert_eq!(visible, [0, 1, 2, 3, 4]);
    assert!(hidden.is_empty());
}
