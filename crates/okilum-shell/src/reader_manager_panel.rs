//! The visible Manager is the retained native ProjectView on every desktop OS.
use super::*;

impl Reader {
    pub(super) fn render_manager_panel(&self) -> AnyElement {
        if let Some(manager) = self.render_t3_dashboard_manager() {
            return manager;
        }
        match &self.project {
            Some(project) => div().size_full().child(project.clone()).into_any_element(),
            None => div().p_4().child("Loading manager…").into_any_element(),
        }
    }
}
