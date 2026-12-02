//! The visible Manager is the retained native ProjectView on every desktop OS.
use super::*;

impl Reader {
    pub(super) fn render_manager_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        if let Some(manager) = self.render_t3_dashboard_manager(cx) {
            return manager;
        }
        match (&self.project, self.project_open) {
            (Some(project), true) => div().size_full().child(project.clone()).into_any_element(),
            (None, true) => div().p_4().child("Loading manager…").into_any_element(),
            (_, false) => div().p_4().child("Manager unavailable.").into_any_element(),
        }
    }
}
