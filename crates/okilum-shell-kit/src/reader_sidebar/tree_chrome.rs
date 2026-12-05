use crate::prelude::*;

/// The inline create row's «in: …» (#1512): the tree's root is «/» (the
/// vault root, or the project's folder inside a project), any other folder
/// its name; the tooltip says it in full.
#[cfg(any(unix, windows))]
pub fn creation_destination(scope: &str, folder: &str) -> (SharedString, SharedString) {
    if folder == scope || folder.is_empty() {
        let tooltip = if scope.is_empty() || folder.is_empty() {
            "Vault root"
        } else {
            "Project root"
        };
        return ("in: /".into(), tooltip.into());
    }
    let name = folder.rsplit('/').next().unwrap_or(folder);
    let mut label: String = name.chars().take(12).collect();
    if name.chars().count() > 12 {
        label.push('…');
    }
    (format!("in: {label}").into(), folder.to_owned().into())
}

/// Every sidebar tree row, inline create and rename rows included.
pub const TREE_ROW_HEIGHT: f32 = 28.;

pub fn tree_row_base(id: SharedString) -> Stateful<Div> {
    h_flex()
        .id(id)
        .w_full()
        .h(px(TREE_ROW_HEIGHT))
        .gap(px(6.))
        .pr_2()
        .rounded(px(6.))
        .whitespace_nowrap()
}
