//! Exercise the interaction between the gallery and the MRU gesture without exposing its session internals.
use super::*;

pub const HOLD_DELAY: Duration = super::HOLD_DELAY;

#[derive(Default)]
pub struct Switcher(super::Switcher);

impl Switcher {
    pub fn with_gallery() -> Self {
        Self(super::Switcher {
            gallery_open: true,
            ..Default::default()
        })
    }
    pub fn step(&mut self, delta: isize) {
        self.0.step(delta);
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
