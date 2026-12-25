use super::*;
pub(crate) use okilum_shell_project::project::links::*;

impl Reader {
    pub(super) fn connect_manager_links(
        &mut self,
        manager: &Entity<ProjectView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.subscribe_in(
            manager,
            window,
            |this, manager, request: &OpenFile, window, cx| {
                if this.project.as_ref() != Some(manager)
                    || this.project_navigation.active.as_ref().map(|p| &p.folder)
                        != Some(&request.area)
                {
                    return;
                }
                let target = this.vault_root.canonicalize().ok().and_then(|vault| {
                    request
                        .path
                        .strip_prefix(vault)
                        .ok()
                        .map(okilum_core::vault::note_path)
                });
                let Some(relative) = target else {
                    this.link_notice = Some("This chat file is outside the current vault.".into());
                    cx.notify();
                    return;
                };
                let line = request
                    .fragment
                    .as_deref()
                    .and_then(|s| s.strip_prefix('L'))
                    .and_then(|s| s.parse::<u32>().ok())
                    .filter(|n| *n > 0);
                this.open_note_landing(
                    &relative,
                    None,
                    if line.is_some() {
                        None
                    } else {
                        request.fragment.as_deref()
                    },
                    line.map(prepared_links::Landing::Line),
                    window,
                    cx,
                );
            },
        )
        .detach();
    }
}
