//! Exercise the private MRU state machine without exposing its session internals.
use super::*;

pub const HOLD_DELAY: Duration = super::HOLD_DELAY;

fn document(path: &str) -> RecentDocument {
    RecentDocument {
        root: "/vault".into(),
        path: path.into(),
        title: Vault::title_of(path),
        draft_name: None,
        single_file: false,
    }
}

#[derive(Default)]
pub struct Switcher(super::Switcher);

impl Switcher {
    pub fn with_gallery() -> Self {
        Self(super::Switcher {
            gallery_open: true,
            ..Default::default()
        })
    }
    pub fn remember(&mut self, path: &str) {
        self.0.state.remember(document(path));
    }
    pub fn begin_history(&mut self, current: &str) {
        self.0.begin(
            self.0
                .state
                .candidates_for(Path::new("/vault"), false, false, None, |_| true),
            Some((Path::new("/vault"), current)),
            1,
        );
    }
    pub fn begin(&mut self, paths: &[&str], current: &str) {
        self.0.begin(
            paths.iter().map(|p| document(p)).collect(),
            Some((Path::new("/vault"), current)),
            1,
        );
    }
    pub fn step(&mut self, delta: isize) {
        self.0.step(delta);
    }
    pub fn selected(&self) -> &str {
        &self.0.state.candidates()[self.0.state.selected()].path
    }
    pub fn take(&mut self) -> Option<String> {
        self.0.take().map(|doc| doc.path)
    }
    pub fn open(&self) -> bool {
        self.0.open()
    }
    pub fn cancel(&mut self) {
        self.0.cancel();
    }
}

impl super::Switcher {
    pub(crate) fn gallery_open(&self) -> bool {
        self.gallery_open
    }
    pub(crate) fn gallery_view(&self) -> Entity<gallery::Gallery> {
        self.gallery.as_ref().unwrap().view.clone()
    }
    pub(crate) fn gallery_input(&self) -> Entity<InputState> {
        self.gallery.as_ref().unwrap().input.clone()
    }
}
